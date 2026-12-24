//! What the page can ask for, and who may ask.

use std::{
    io,
    net::SocketAddr,
    num::NonZero,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header},
    middleware::{Next, from_fn_with_state},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use sayw_net::{
    code::PairingCode,
    device::DeviceName,
    identity::ThisDevice,
    link::{DeviceState, DeviceStatus},
    pairing::{LIFETIME, Met, Offer, join},
};
use sayw_runtime::{
    always_on,
    container::Progress,
    host::HostError,
    options::AppOptions,
    server::{Server, ServerName, Workload},
    unit::{self, Status},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::task::spawn_blocking;

use super::{
    access::Access,
    folders::{self, Folder},
    jobs::{Busy, Job, Jobs, Now},
    lock,
    pairing::{NotAsking, Pairing, Step, Task},
    same_user::SameUser,
};
use crate::{
    link::{Devices, DevicesError, Question, Verdict},
    manager::{Manager, ManagerError, Wanted, WantedApp, What},
    report,
};

/// The page itself. It is part of the program, so nothing comes from elsewhere.
const FILES: [(&str, &str, &[u8]); 5] = [
    (
        "/",
        "text/html; charset=utf-8",
        include_bytes!("../../../../ui/index.html"),
    ),
    (
        "/style.css",
        "text/css; charset=utf-8",
        include_bytes!("../../../../ui/style.css"),
    ),
    (
        "/app.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../../../ui/app.js"),
    ),
    (
        "/words.js",
        "text/javascript; charset=utf-8",
        include_bytes!("../../../../ui/words.js"),
    ),
    (
        "/icon.svg",
        "image/svg+xml",
        include_bytes!("../../../../ui/icon.svg"),
    ),
];

/// Tells the browser what the page may do, whatever ends up on it.
const PROTECTION: [(HeaderName, &str); 6] = [
    (
        header::CONTENT_SECURITY_POLICY,
        "default-src 'none'; script-src 'self'; style-src 'self'; font-src 'self'; \
         img-src 'self'; connect-src 'self'; base-uri 'none'; form-action 'none'; \
         frame-ancestors 'none'; require-trusted-types-for 'script'; trusted-types 'none'",
    ),
    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    (header::REFERRER_POLICY, "no-referrer"),
    (header::CACHE_CONTROL, "no-store"),
    (
        HeaderName::from_static("cross-origin-opener-policy"),
        "same-origin",
    ),
    (
        HeaderName::from_static("cross-origin-resource-policy"),
        "same-origin",
    ),
];

/// What all requests share.
pub struct Shared {
    manager: Manager,
    devices: Devices,
    /// The only address this dashboard answers to.
    host: String,
    access: Access,
    jobs: Jobs,
    pairing: Pairing,
    last_used: Mutex<Instant>,
}

type Dashboard = State<Arc<Shared>>;

/// Serves the dashboard until it hasn't been used for as long as `idle`.
pub async fn serve(listener: SameUser, shared: Shared, idle: Duration) -> io::Result<()> {
    let shared = Arc::new(shared);
    let private = Router::new()
        .route("/state", get(state))
        .route("/folders", get(look))
        .route("/servers", post(create))
        .route("/servers/{name}", delete(remove))
        .route("/servers/{name}/start", post(start))
        .route("/servers/{name}/stop", post(stop))
        .route("/always-on", get(is_always_on).post(turn_always_on))
        .route("/devices", get(devices))
        .route("/devices/{name}", delete(remove_device))
        .route("/devices/{name}/speed", post(measure))
        .route("/pairing", get(pairing).post(pair).delete(end_pairing))
        .route("/pairing/number", post(type_number))
        .route("/pairing/agreement", post(agree))
        .fallback(async || StatusCode::NOT_FOUND)
        .layer(from_fn_with_state(Arc::clone(&shared), needs_login));
    let app = Router::new()
        .route("/api/login", post(log_in))
        .nest("/api", private)
        .fallback_service(get(file))
        .layer(from_fn_with_state(Arc::clone(&shared), only_own_page))
        .with_state(Arc::clone(&shared));
    tokio::select! {
        result = async { axum::serve(listener, app).await } => result,
        () = shared.unused_for(idle) => Ok(()),
    }
}

/// Refuses requests that other websites send through the user's browser.
async fn only_own_page(State(shared): Dashboard, request: Request, next: Next) -> Response {
    let mut reply = match shared.refuses(request.method(), request.headers()) {
        Some(status) => status.into_response(),
        None => next.run(request).await,
    };
    for (name, value) in PROTECTION {
        let value = HeaderValue::from_static(value);
        reply.headers_mut().insert(name, value);
    }
    reply
}

async fn needs_login(State(shared): Dashboard, request: Request, next: Next) -> Response {
    let token = text(request.headers(), &header::AUTHORIZATION)
        .and_then(|value| value.strip_prefix("Bearer "));
    if !token.is_some_and(|token| shared.access.allows(token)) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    *lock(&shared.last_used) = Instant::now();
    next.run(request).await
}

fn text<'a>(headers: &'a HeaderMap, name: &HeaderName) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

impl Shared {
    /// Prepares a dashboard at this address.
    pub fn new(manager: Manager, devices: Devices, address: SocketAddr, access: Access) -> Self {
        Self {
            manager,
            devices,
            host: address.to_string(),
            access,
            jobs: Jobs::default(),
            pairing: Pairing::default(),
            last_used: Mutex::new(Instant::now()),
        }
    }

    /// Whether a request can't come from the dashboard's own page.
    fn refuses(&self, method: &Method, headers: &HeaderMap) -> Option<StatusCode> {
        // Any website can point its own domain at this device, but the browser then
        // sends that domain along.
        if text(headers, &header::HOST) != Some(self.host.as_str()) {
            return Some(StatusCode::MISDIRECTED_REQUEST);
        }
        // Browsers always say which page a request comes from if it may change
        // something. Hosted servers are on this device too, but on other ports.
        let is_own = match headers.get(header::ORIGIN) {
            Some(origin) => origin
                .to_str()
                .is_ok_and(|origin| origin.strip_prefix("http://") == Some(self.host.as_str())),
            None => method == Method::GET || method == Method::HEAD,
        };
        (!is_own).then_some(StatusCode::FORBIDDEN)
    }

    /// Waits until nobody has used the dashboard for a while.
    async fn unused_for(&self, idle: Duration) {
        loop {
            let left = idle.saturating_sub(lock(&self.last_used).elapsed());
            if left.is_zero() && !self.jobs.any_running() {
                return;
            }
            tokio::time::sleep(left.max(Duration::from_millis(100))).await;
        }
    }

    /// Everything the page shows.
    fn state(&self) -> Result<Value, ManagerError> {
        // Read first. A job that ends in the meantime then shows for one moment too
        // long, instead of its server missing for a moment.
        let mut jobs = self.jobs.all();
        let servers = self.manager.servers()?;
        let device = self.manager.device(&servers)?;
        let mut views: Vec<Value> = servers
            .iter()
            .map(|listed| {
                let job = jobs.remove(&listed.server.name);
                self.view(&listed.server, &listed.status, job)
            })
            .collect();
        views.extend(jobs.iter().filter_map(|(name, job)| {
            let wanted = job.wanted.as_ref()?;
            Some(view_wanted(name, wanted, &job.now))
        }));
        Ok(json!({
            "home": std::env::home_dir(),
            "device": report::json(&device),
            "servers": views,
        }))
    }

    fn view(&self, server: &Server, status: &Status, job: Option<Job>) -> Value {
        let (state, problem) = match job.map(|job| job.now) {
            None => (idle_state(status), self.manager.reason(server, status)),
            Some(Now::Failed(problem)) => (idle_state(status), Some(problem)),
            Some(now) => (busy_state(&now), None),
        };
        let is_running = status.state == unit::State::Running;
        let what = match &server.workload {
            Workload::Site { folder } => json!({ "type": "site", "folder": folder }),
            Workload::App {
                image, app_port, ..
            } => json!({ "type": "app", "image": image, "app_port": app_port }),
        };
        json!({
            "name": server.name,
            "what": what,
            "state": state,
            "problem": problem.as_deref().map(report::sentence),
            "ram_bytes": server.ram_bytes,
            "ram_used_bytes": if is_running { status.ram_used_bytes } else { 0 },
            "address": is_running.then(|| server.address()),
            "deletes": self.manager.files(server),
        })
    }

    /// Pairs with the device that made this code, or makes a code for another one.
    async fn meet(
        self: &Arc<Self>,
        pairing: u64,
        code: Option<PairingCode>,
    ) -> Result<DeviceName, DevicesError> {
        let me = self.devices.this_device()?;
        let met = match code {
            Some(code) => self.meet_host(pairing, &me, &code).await?,
            None => self.meet_guest(pairing, &me).await?,
        };
        let shared = Arc::clone(self);
        let added = spawn_blocking(move || shared.devices.add(met)).await;
        added.map_or_else(
            |error| Err(DevicesError::Other(error.into())),
            |added| Ok(added?.name),
        )
    }

    async fn meet_guest(&self, pairing: u64, me: &ThisDevice) -> Result<Met, DevicesError> {
        let offer = Offer::new(me, self.devices.networks(), LIFETIME).await?;
        let code = offer.code().to_string();
        self.pairing.update(pairing, Step::Offering { code });
        let guest = offer.guest().await?;
        let name = guest.name().clone();
        let asking = Step::Asking { name: name.clone() };
        let task = Task::TypeNumber(Question::new(guest.number()));
        if self.pairing.ask(pairing, asking, task).await != Ok(true) {
            guest.refuse().await;
            return Err(DevicesError::NotAllowed(name));
        }
        self.pairing.update(pairing, Step::Matched { name });
        Ok(guest.allow().await?)
    }

    async fn meet_host(
        &self,
        pairing: u64,
        me: &ThisDevice,
        code: &PairingCode,
    ) -> Result<Met, DevicesError> {
        let host = join(me, code, self.devices.networks()).await?;
        let (name, number) = (host.name().clone(), host.number().to_string());
        let showing = Step::Showing {
            name: name.clone(),
            number: number.clone(),
        };
        self.pairing.update(pairing, showing);
        let invitation = host.agreed().await?;
        let confirming = Step::Confirming {
            name: name.clone(),
            number,
        };
        if self.pairing.ask(pairing, confirming, Task::Agree).await != Ok(true) {
            invitation.refuse().await;
            return Err(DevicesError::NotAllowed(name));
        }
        Ok(invitation.allow().await?)
    }

    /// Does work for a server in the background.
    fn run(
        self: &Arc<Self>,
        name: &ServerName,
        now: Now,
        wanted: Option<Wanted>,
        work: impl FnOnce(&Self) -> Result<(), ManagerError> + Send + 'static,
    ) -> Result<StatusCode, Refusal> {
        self.jobs.begin(name, Job { now, wanted })?;
        let shared = Arc::clone(self);
        let name = name.clone();
        tokio::spawn(async move {
            let worker = Arc::clone(&shared);
            match spawn_blocking(move || work(&worker)).await {
                Ok(Ok(())) => shared.jobs.forget(&name),
                Ok(Err(error)) => shared.jobs.update(&name, Now::Failed(error.to_string())),
                Err(_) => {
                    let problem = "this program made a mistake, so it's unclear whether it worked";
                    shared.jobs.update(&name, Now::Failed(problem.to_owned()));
                }
            }
        });
        Ok(StatusCode::ACCEPTED)
    }
}

const fn idle_state(status: &Status) -> &'static str {
    match status.state {
        unit::State::Running => "running",
        unit::State::Stopped => "stopped",
        unit::State::RanOutOfRam => "ran_out_of_ram",
        unit::State::Failed => "failed",
    }
}

const fn busy_state(now: &Now) -> &'static str {
    match now {
        Now::Downloading => "downloading",
        Now::Starting => "starting",
        Now::Stopping => "stopping",
        Now::Removing => "removing",
        Now::Failed(_) => "failed",
    }
}

/// A server that isn't saved yet, or that never will be.
fn view_wanted(name: &ServerName, wanted: &Wanted, now: &Now) -> Value {
    let what = match &wanted.what {
        What::Site(folder) => json!({ "type": "site", "folder": folder }),
        What::App(app) => json!({ "type": "app", "image": app.image, "app_port": app.port }),
    };
    let (state, problem) = match now {
        Now::Failed(problem) => ("not_created", Some(report::sentence(problem))),
        now => (busy_state(now), None),
    };
    json!({
        "name": name,
        "what": what,
        "state": state,
        "problem": problem,
        "ram_bytes": wanted.ram_bytes,
        "ram_used_bytes": 0,
        "address": null,
        "deletes": null,
    })
}

/// Why a request wasn't carried out.
struct Refusal {
    status: StatusCode,
    error: String,
    /// The field of the form that needs another value.
    field: Option<&'static str>,
}

impl Refusal {
    fn field(field: &'static str, error: &dyn ToString) -> Self {
        Self {
            status: StatusCode::UNPROCESSABLE_ENTITY,
            error: error.to_string(),
            field: Some(field),
        }
    }
}

impl IntoResponse for Refusal {
    fn into_response(self) -> Response {
        let error = report::sentence(&self.error);
        let body = json!({ "error": error, "field": self.field });
        (self.status, Json(body)).into_response()
    }
}

impl From<Busy> for Refusal {
    fn from(_: Busy) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            error: "this server is still busy with something else".to_owned(),
            field: None,
        }
    }
}

impl From<ManagerError> for Refusal {
    fn from(error: ManagerError) -> Self {
        let field = match &error {
            ManagerError::NameTaken(_) | ManagerError::OldFiles(..) => "name",
            ManagerError::Site(_) => "folder",
            ManagerError::App(_) => "image",
            ManagerError::ChoosePort(_) => "app_port",
            ManagerError::ChooseRam { .. }
            | ManagerError::TooLittleRam { .. }
            | ManagerError::TooMuchRam { .. }
            | ManagerError::CannotHost(_) => "ram",
            ManagerError::Unknown(_) => {
                return Self {
                    status: StatusCode::NOT_FOUND,
                    error: error.to_string(),
                    field: None,
                };
            }
            _ => {
                return Self {
                    status: StatusCode::INTERNAL_SERVER_ERROR,
                    error: error.to_string(),
                    field: None,
                };
            }
        };
        Self::field(field, &error)
    }
}

impl From<HostError> for Refusal {
    fn from(error: HostError) -> Self {
        Self {
            status: match error {
                HostError::NotInstalled => StatusCode::CONFLICT,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
            error: error.to_string(),
            field: None,
        }
    }
}

impl From<NotAsking> for Refusal {
    fn from(NotAsking: NotAsking) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            error: "no device is waiting for this any more".to_owned(),
            field: None,
        }
    }
}

impl From<DevicesError> for Refusal {
    fn from(error: DevicesError) -> Self {
        Self {
            status: match error {
                DevicesError::Unknown(_) => StatusCode::NOT_FOUND,
                DevicesError::NotConnected(_) => StatusCode::CONFLICT,
                _ => StatusCode::INTERNAL_SERVER_ERROR,
            },
            error: error.to_string(),
            field: None,
        }
    }
}

/// Runs work that waits for files or other programs.
async fn wait_for<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, Refusal> + Send + 'static,
) -> Result<T, Refusal> {
    spawn_blocking(work).await.unwrap_or_else(|_| {
        Err(Refusal {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            error: "this program made a mistake".to_owned(),
            field: None,
        })
    })
}

async fn file(uri: Uri) -> Response {
    FILES
        .iter()
        .find(|(path, ..)| *path == uri.path())
        .map_or_else(
            || StatusCode::NOT_FOUND.into_response(),
            |(_, kind, contents)| ([(header::CONTENT_TYPE, *kind)], *contents).into_response(),
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    code: String,
}

async fn log_in(State(shared): Dashboard, Json(login): Json<Login>) -> Response {
    shared
        .access
        .log_in(&login.code, Instant::now())
        .map_or_else(
            || StatusCode::UNAUTHORIZED.into_response(),
            |token| Json(json!({ "token": token })).into_response(),
        )
}

async fn state(State(shared): Dashboard) -> Result<Json<Value>, Refusal> {
    wait_for(move || Ok(Json(shared.state()?))).await
}

#[derive(Deserialize)]
struct Look {
    #[serde(default)]
    path: String,
}

async fn look(Query(look): Query<Look>) -> Result<Json<Folder>, Refusal> {
    wait_for(move || {
        folders::full_path(&look.path)
            .and_then(|path| folders::look(&path))
            .map(Json)
            .map_err(|error| Refusal::field("folder", &error))
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewServer {
    name: String,
    ram_bytes: u64,
    what: NewWhat,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum NewWhat {
    Site {
        folder: String,
    },
    App {
        image: String,
        app_port: Option<NonZero<u16>>,
    },
}

impl TryFrom<NewServer> for Wanted {
    type Error = Refusal;

    fn try_from(new: NewServer) -> Result<Self, Refusal> {
        let what = match new.what {
            NewWhat::Site { folder } => {
                let folder: Result<PathBuf, _> = folders::full_path(&folder);
                What::Site(folder.map_err(|error| Refusal::field("folder", &error))?)
            }
            NewWhat::App { image, app_port } => {
                let image = image.trim().parse();
                What::App(WantedApp {
                    image: image.map_err(|error| Refusal::field("image", &error))?,
                    port: app_port,
                    keeps: Vec::new(),
                    options: AppOptions::default(),
                })
            }
        };
        let name = new.name.parse();
        Ok(Self {
            name: name.map_err(|error| Refusal::field("name", &error))?,
            what,
            ram_bytes: Some(new.ram_bytes),
        })
    }
}

async fn create(
    State(shared): Dashboard,
    Json(new): Json<NewServer>,
) -> Result<StatusCode, Refusal> {
    let wanted = Wanted::try_from(new)?;
    let checking = (Arc::clone(&shared), wanted.clone());
    wait_for(move || Ok(checking.0.manager.check(&checking.1)?)).await?;
    let name = wanted.name.clone();
    let now = match wanted.what {
        What::Site(_) => Now::Starting,
        What::App(_) => Now::Downloading,
    };
    shared.run(&name, now, Some(wanted.clone()), move |shared| {
        let name = wanted.name.clone();
        let on_step = |step| {
            shared.jobs.update(&name, Now::from(step));
            Ok(())
        };
        shared.manager.create(wanted, Progress::Hidden, on_step)?;
        Ok(())
    })
}

/// Reads a server's name, and makes sure that there is such a server.
async fn existing(shared: &Arc<Shared>, name: String) -> Result<ServerName, Refusal> {
    let shared = Arc::clone(shared);
    wait_for(move || {
        let name = name.parse().map_err(|error| Refusal {
            status: StatusCode::NOT_FOUND,
            error: format!("{error}"),
            field: None,
        })?;
        shared.manager.find(&name)?;
        Ok(name)
    })
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Start {
    ram_bytes: Option<u64>,
}

async fn start(
    State(shared): Dashboard,
    Path(name): Path<String>,
    Json(Start { ram_bytes }): Json<Start>,
) -> Result<StatusCode, Refusal> {
    let name = existing(&shared, name).await?;
    let server = name.clone();
    shared.run(&name, Now::Starting, None, move |shared| {
        let started = shared.manager.start(&server, ram_bytes, Progress::Hidden);
        started.map(drop)
    })
}

async fn stop(State(shared): Dashboard, Path(name): Path<String>) -> Result<StatusCode, Refusal> {
    let name = existing(&shared, name).await?;
    let server = name.clone();
    shared.run(&name, Now::Stopping, None, move |shared| {
        shared.manager.stop(&server)
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Remove {
    /// Whether the user has agreed that its files are deleted too.
    #[serde(default)]
    may_delete: bool,
}

async fn remove(
    State(shared): Dashboard,
    Path(name): Path<String>,
    Query(Remove { may_delete }): Query<Remove>,
) -> Result<StatusCode, Refusal> {
    // One that never started exists only here.
    let never_started =
        shared.jobs.all().into_iter().find(|(known, job)| {
            known.as_str() == name && job.wanted.is_some() && !job.is_running()
        });
    if let Some((name, _)) = never_started {
        shared.jobs.forget(&name);
        return Ok(StatusCode::ACCEPTED);
    }
    let name = existing(&shared, name).await?;
    let server = name.clone();
    shared.run(&name, Now::Removing, None, move |shared| {
        shared.manager.remove(&server, may_delete).map(drop)
    })
}

/// Whether servers stay on when their user logs out. Nothing if that can't be chosen.
async fn is_always_on() -> Result<Json<Value>, Refusal> {
    wait_for(|| Ok(Json(json!({ "on": always_on::is_on()? })))).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AlwaysOn {
    on: bool,
}

async fn turn_always_on(Json(wanted): Json<AlwaysOn>) -> Result<Json<Value>, Refusal> {
    wait_for(move || Ok(always_on::turn(wanted.on)?)).await?;
    is_always_on().await
}

async fn devices(State(shared): Dashboard) -> Result<Json<Value>, Refusal> {
    wait_for(move || {
        let devices = shared.devices.all()?;
        Ok(Json(json!({
            "this_device": shared.devices.this_device()?.name(),
            "devices": devices.iter().map(view_device).collect::<Vec<_>>(),
        })))
    })
    .await
}

fn view_device(device: &DeviceStatus) -> Value {
    let servers = device.servers.iter().map(|server| {
        let address = |port| device.name.address(&server.name, port);
        json!({
            "name": server.name,
            "is_running": server.is_running,
            "address": server.port.map(address),
        })
    });
    let state = match device.state {
        DeviceState::Connected => "connected",
        DeviceState::NotConnected => "not_connected",
        DeviceState::Forgotten => "forgotten",
    };
    json!({
        "name": device.name,
        "state": state,
        "delay_ms": device.delay.map(milliseconds),
        "servers": servers.collect::<Vec<_>>(),
    })
}

fn milliseconds(time: Duration) -> f64 {
    time.as_secs_f64() * 1000.0
}

/// Does something with a paired device, given its name from the address.
async fn with_device<T: Send + 'static>(
    shared: Arc<Shared>,
    name: String,
    work: impl FnOnce(&Devices, &DeviceName) -> Result<T, DevicesError> + Send + 'static,
) -> Result<T, Refusal> {
    wait_for(move || {
        let name: DeviceName = name.parse().map_err(|error| Refusal {
            status: StatusCode::NOT_FOUND,
            error: format!("{error}"),
            field: None,
        })?;
        Ok(work(&shared.devices, &name)?)
    })
    .await
}

async fn remove_device(
    State(shared): Dashboard,
    Path(name): Path<String>,
) -> Result<Json<Value>, Refusal> {
    with_device(shared, name, Devices::remove).await?;
    Ok(Json(json!({})))
}

async fn measure(
    State(shared): Dashboard,
    Path(name): Path<String>,
) -> Result<Json<Value>, Refusal> {
    let speed = with_device(shared, name, Devices::measure).await?;
    Ok(Json(json!({
        "bytes_per_second": speed.bytes_per_second,
        "idle_ms": milliseconds(speed.idle.typical),
        "idle_slow_ms": milliseconds(speed.idle.slow),
        "busy_ms": milliseconds(speed.busy.typical),
        "busy_slow_ms": milliseconds(speed.busy.slow),
    })))
}

async fn pairing(State(shared): Dashboard) -> Json<Step> {
    Json(shared.pairing.step())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pair {
    /// The code that another device shows. Without it, this device shows one.
    code: Option<String>,
}

async fn pair(State(shared): Dashboard, Json(pair): Json<Pair>) -> Result<StatusCode, Refusal> {
    let code = pair.code.map(|code| code.parse()).transpose();
    let code: Option<PairingCode> = code.map_err(|error| Refusal::field("code", &error))?;
    let worker = Arc::clone(&shared);
    shared.pairing.begin(|pairing| {
        let work = async move {
            let step = match worker.meet(pairing, code).await {
                Ok(name) => Step::Paired { name },
                Err(error) => Step::Failed {
                    problem: report::sentence(&error.to_string()),
                },
            };
            worker.pairing.update(pairing, step);
        };
        tokio::spawn(work).abort_handle()
    });
    Ok(StatusCode::ACCEPTED)
}

async fn end_pairing(State(shared): Dashboard) -> StatusCode {
    shared.pairing.end();
    StatusCode::ACCEPTED
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Typed {
    number: String,
}

async fn type_number(
    State(shared): Dashboard,
    Json(typed): Json<Typed>,
) -> Result<StatusCode, Refusal> {
    // Pressing the button too soon isn't a wrong number.
    if typed.number.trim().is_empty() {
        let error = "type the number that the other device shows";
        return Err(Refusal::field("number", &error));
    }
    match shared.pairing.type_number(&typed.number)? {
        Verdict::TryAgain => {
            let error = "that isn't the number that the other device shows";
            Err(Refusal::field("number", &error))
        }
        // The step says how it goes on.
        Verdict::Allowed | Verdict::Refused => Ok(StatusCode::ACCEPTED),
    }
}

async fn agree(State(shared): Dashboard) -> Result<StatusCode, Refusal> {
    shared.pairing.agree()?;
    Ok(StatusCode::ACCEPTED)
}
