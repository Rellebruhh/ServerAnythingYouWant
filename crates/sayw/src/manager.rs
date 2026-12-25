//! The rules for creating, starting and stopping servers. The command line and the
//! dashboard both go through here, so neither can skip a check.

use std::{
    cell::LazyCell,
    collections::BTreeMap,
    env,
    error::Error,
    fmt, iter,
    num::NonZero,
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use sayw_core::{
    budget::{Promised, RamBudget},
    files::Lock,
    scan::{self, Device},
};
use sayw_runtime::{
    app,
    container::{self, ContainerError, Progress},
    host::{self, Host, HostError},
    network,
    options::{AppOptions, Setting},
    patience::Patience,
    phone::Phone,
    public_link,
    server::{AppFolder, ImageName, PublicAddress, Server, ServerName, Workload},
    site::{SiteError, SiteFolder},
    store::{Store, StoreError, Version},
    tailscale::{Stage, Tailscale, Task},
    unit::{State, Status},
    upload::{self, UploadError, Uploads},
};
use serde::{Deserialize, Serialize};
use tokio::time::sleep;

use crate::{ram::at_most, report, terminal::say};

/// How long a server may take to answer for the first time.
const fn patience(workload: &Workload) -> Patience {
    match workload {
        Workload::Site { .. } => Patience::of(Duration::from_secs(15)),
        Workload::App { .. } => Patience {
            least: Duration::from_secs(60),
            most: Duration::from_mins(10),
        },
    }
}

/// How long apps wait for the network after this device has started.
const PATIENCE_FOR_NETWORK: Duration = Duration::from_secs(60);

/// How long the Tailscale of a public link may take to start.
const PATIENCE_FOR_LINK: Duration = Duration::from_secs(60);

/// How long to wait for a public link that connects again.
const PATIENCE_FOR_CONNECTION: Duration = Duration::from_secs(15);

/// The servers of this user on this device.
pub struct Manager {
    store: Store,
    host: Host,
    folder: PathBuf,
    uploads: Uploads,
    /// What only the app knows about this device, if it is a phone.
    phone: Option<scan::Phone>,
}

/// A server, and what it is doing.
#[derive(Debug, Clone)]
pub struct Listed {
    /// Its settings.
    pub server: Server,
    /// What it is doing.
    pub status: Status,
    /// What its public link is doing, if it ever had one.
    pub link: Option<Status>,
}

/// A server that can be public, as it was when the user wanted that.
#[derive(Debug)]
pub struct Publishable {
    /// The server.
    pub server: Server,
    version: Option<Version>,
}

/// Whether people on the internet can open a server that the user has made public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reach {
    /// They can, at this address.
    Public(PublicAddress),
    /// Not yet. Its public link is connecting.
    Connecting,
    /// Not before the user has signed in to Tailscale again.
    NeedsUser,
    /// They can't, and this is why.
    Broken(String),
}

/// A server that the user wants.
#[derive(Debug, Clone)]
pub struct Wanted {
    /// Its name.
    pub name: ServerName,
    /// What it should run.
    pub what: What,
    /// The most RAM it may use, if the user has chosen.
    pub ram_bytes: Option<u64>,
}

/// What a server should run.
#[derive(Debug, Clone)]
pub enum What {
    /// A website folder.
    Site(PathBuf),
    /// An app.
    App(WantedApp),
}

/// An app that the user wants.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WantedApp {
    /// Its container image.
    pub image: ImageName,
    /// The port that it listens on, if the user knows it.
    pub port: Option<NonZero<u16>>,
    /// Folders to keep, besides those that the image declares as volumes.
    pub keeps: Vec<AppFolder>,
    /// How to run it, besides what its image says.
    pub options: AppOptions,
}

/// What an app should run with from now on. What is missing stays as it is, but the newest
/// version of the image is used in any case.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Changes {
    /// Another container image.
    pub image: Option<ImageName>,
    /// Another port that it listens on.
    pub port: Option<NonZero<u16>>,
    /// More folders to keep.
    pub keeps: Vec<AppFolder>,
    /// More options. If an old one says something about the same, it doesn't count any more.
    pub options: AppOptions,
    /// The names of settings that it doesn't have any more.
    pub unset: Vec<String>,
}

/// Files of a server that exist nowhere else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Files {
    /// Another device has uploaded them.
    Uploaded,
    /// An app has saved them.
    Saved,
}

/// The slow parts of creating a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Step {
    /// Its image is being downloaded.
    Downloading,
    /// It is starting.
    Starting,
}

/// Why something couldn't be done.
#[derive(Debug)]
pub enum ManagerError {
    /// The name is in use.
    NameTaken(ServerName),
    /// There is no such server.
    Unknown(ServerName),
    /// It is running already.
    AlreadyRunning(ServerName),
    /// It has to run for this.
    NotRunning(ServerName),
    /// A later command wants it to be off.
    StaysOff(ServerName),
    /// The user hasn't chosen an amount of RAM.
    ChooseRam {
        /// The least that is allowed.
        least: u64,
        /// The most this device can give now.
        most: u64,
    },
    /// The amount is below the minimum.
    TooLittleRam {
        /// The least that is allowed.
        least: u64,
    },
    /// The device can't give this much now.
    TooMuchRam {
        /// What the user chose.
        asked: u64,
        /// The most this device can give now.
        most: u64,
    },
    /// The device can't host anything now.
    CannotHost(Box<Device>),
    /// The image lists no port, or several.
    ChoosePort(Vec<u16>),
    /// Every port for servers is in use.
    NoFreePort,
    /// The website folder can't be used.
    Site(SiteError),
    /// The app's image can't be used.
    App(ContainerError),
    /// The website that another device has sent can't be stored.
    Upload(UploadError),
    /// It is an app, and has no files that could be replaced.
    NotAWebsite(ServerName),
    /// It is a website, and has no image.
    NotAnApp(ServerName),
    /// Its files would be deleted, and nobody has asked the user.
    HoldsFiles(ServerName, Files),
    /// An app can only use this folder until it stops.
    OnlyTemporary(AppFolder),
    /// The app has no such setting, but has these.
    NoSetting(ServerName, String, Vec<String>),
    /// What the user says about an app is too long.
    LongOptions,
    /// These volumes still hold the files of an earlier app with this name.
    OldFiles(ServerName, Vec<String>),
    /// Whoever wanted it doesn't any more.
    Cancelled,
    /// It didn't start.
    NotStarted(ServerName, HostError),
    /// It couldn't be made public, and why.
    NotPublic(ServerName, String),
    /// Its public link couldn't be ended.
    StillPublic(ServerName, HostError),
    /// Something else went wrong on this device.
    Other(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for ManagerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NameTaken(name) => write!(f, "there is already a server called {name}"),
            Self::Unknown(name) => write!(f, "there is no server called {name}"),
            Self::AlreadyRunning(name) => write!(f, "{name} is already running"),
            Self::NotRunning(name) => write!(f, "{name} isn't running"),
            Self::StaysOff(name) => write!(
                f,
                "another command has stopped or changed {name} in the meantime, so it stays off"
            ),
            Self::ChooseRam { least, most } => write!(
                f,
                "choose how much RAM to give, from {} to {}",
                at_most(*least),
                at_most(*most)
            ),
            Self::TooLittleRam { least } => {
                write!(f, "a server needs at least {} of RAM", at_most(*least))
            }
            Self::TooMuchRam { asked, most } => write!(
                f,
                "{} of RAM is too much right now. This device can safely give up to {}",
                at_most(*asked),
                at_most(*most)
            ),
            Self::CannotHost(device) => f.write_str(&report::advice(device)),
            Self::ChoosePort(ports) if ports.is_empty() => {
                f.write_str("the image doesn't say which port the app uses")
            }
            Self::ChoosePort(ports) => {
                let ports: Vec<_> = ports.iter().map(ToString::to_string).collect();
                write!(f, "the app uses several ports: {}", ports.join(", "))
            }
            Self::NoFreePort => f.write_str("no port is free for a new server"),
            Self::Site(error) => error.fmt(f),
            Self::App(error) => error.fmt(f),
            Self::Upload(error) => error.fmt(f),
            Self::NotAWebsite(name) => write!(f, "{name} isn't a website"),
            Self::NotAnApp(name) => write!(f, "{name} isn't an app"),
            Self::HoldsFiles(name, files) => {
                let which = match files {
                    Files::Uploaded => "that were uploaded from another device",
                    Files::Saved => "that it has saved",
                };
                write!(
                    f,
                    "this would also delete the files of {name} {which}. To do that, run: sayw \
                     remove {name}"
                )
            }
            Self::OnlyTemporary(folder) => write!(
                f,
                "an app can't keep {folder}, because old files there could confuse it. To let it \
                 write there until it stops, use: --temp {folder}"
            ),
            Self::NoSetting(name, setting, others) => {
                write!(f, "{name} has no setting called {setting}")?;
                if others.is_empty() {
                    return Ok(());
                }
                write!(f, ". It has: {}", others.join(", "))
            }
            Self::LongOptions => {
                f.write_str("the settings and arguments of the app are too long together")
            }
            Self::OldFiles(name, volumes) => write!(
                f,
                "this device still has files of an earlier app called {name}. Choose another \
                 name, or delete them with: podman volume rm {}",
                volumes.join(" ")
            ),
            Self::Cancelled => f.write_str("it was cancelled"),
            Self::NotStarted(name, error) => write!(f, "couldn't start {name}: {error}"),
            Self::NotPublic(name, reason) => write!(f, "couldn't make {name} public: {reason}"),
            Self::StillPublic(name, error) => write!(
                f,
                "{name} may still be public, because its public link couldn't be stopped: {error}"
            ),
            Self::Other(error) => error.fmt(f),
        }
    }
}

impl Error for ManagerError {}

impl From<SiteError> for ManagerError {
    fn from(error: SiteError) -> Self {
        Self::Site(error)
    }
}

impl From<ContainerError> for ManagerError {
    fn from(error: ContainerError) -> Self {
        Self::App(error)
    }
}

impl From<UploadError> for ManagerError {
    fn from(error: UploadError) -> Self {
        Self::Upload(error)
    }
}

/// Anything that isn't the user's to fix.
fn other(error: impl Into<Box<dyn Error + Send + Sync>>) -> ManagerError {
    ManagerError::Other(error.into())
}

impl Manager {
    /// Finds this user's servers, and creates the place to remember them.
    pub fn open() -> Result<Self, ManagerError> {
        let folder = host::state_folder();
        Self::open_in(&folder.ok_or_else(|| other("couldn't find your home folder"))?)
    }

    /// The same, given the folder that holds everything which is saved for the user.
    pub fn open_in(folder: &Path) -> Result<Self, ManagerError> {
        let cpu_cores = std::thread::available_parallelism().map_or(1, usize::from);
        let program = std::env::current_exe().map_err(other)?;
        let uploads = Uploads::new(folder.join(upload::FOLDER));
        let folder = folder.join("servers");
        Ok(Self {
            store: Store::open(&folder).map_err(other)?,
            host: Host::new(program, cpu_cores, folder.clone()),
            folder,
            uploads,
            phone: None,
        })
    }

    /// The same for a phone, where this program looks after the servers by itself. `facts` is
    /// what only the app knows about it.
    pub fn on_phone(
        folder: &Path,
        phone: Arc<Phone>,
        facts: scan::Phone,
    ) -> Result<Self, ManagerError> {
        let manager = Self::open_in(folder)?;
        Ok(Self {
            host: manager.host.on_phone(phone),
            phone: Some(facts),
            ..manager
        })
    }

    /// Why no server may run now, if that is so.
    pub fn pause(&self) -> Option<String> {
        self.host.pause()
    }

    /// The websites that other devices have sent to this one.
    pub fn uploads(&self) -> &Uploads {
        &self.uploads
    }

    /// Waits until no other command is changing servers, and says so if that takes a while. An
    /// app can need minutes to start.
    ///
    /// Commands that wait don't always get their turn in the order in which the user gave them.
    fn lock(&self) -> Result<Lock, ManagerError> {
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(2) {
            if let Some(lock) = self.store.try_lock().map_err(other)? {
                return Ok(lock);
            }
            thread::sleep(Duration::from_millis(50));
        }
        say("Waiting for another command to finish.");
        self.store.lock().map_err(other)
    }

    /// Deletes what is left of websites that didn't arrive in full. Must not be called while
    /// one is arriving.
    pub fn tidy(&self) {
        let lock = self.store.lock();
        // If one of the servers can't be read, its files may still be needed.
        if let (Ok(_lock), Ok(servers)) = (lock, self.store.list()) {
            let folders = servers
                .into_iter()
                .filter_map(|server| match server.workload {
                    Workload::Site { folder } => Some(folder),
                    Workload::App { .. } => None,
                });
            self.uploads.tidy(&folders.collect::<Vec<_>>());
        }
    }

    /// Every server, and what it is doing.
    pub fn servers(&self) -> Result<Vec<Listed>, ManagerError> {
        let servers = self.store.list().map_err(other)?;
        servers
            .into_iter()
            .map(|server| {
                let status = self.host.status(&server.name).map_err(other)?;
                let link = server
                    .public
                    .is_some()
                    .then(|| self.link_status(&server.name))
                    .transpose()?;
                Ok(Listed {
                    server,
                    status,
                    link,
                })
            })
            .collect()
    }

    /// Why a server isn't running although the user hasn't stopped it, if we know.
    pub fn reason(&self, server: &Server, status: &Status) -> Option<String> {
        let last_words = || self.host.last_words(&server.name);
        match status.state {
            State::Failed => last_words(),
            State::Stopped if server.on => self.pause().or_else(last_words),
            // The state says it all.
            State::Stopped | State::Running | State::RanOutOfRam => None,
        }
    }

    /// Scans the device, given its servers.
    pub fn device(&self, servers: &[Listed]) -> Result<Device, ManagerError> {
        let promised = promised(servers);
        let device = match &self.phone {
            None => scan::scan(&self.folder, promised),
            Some(phone) => scan::scan_phone(phone, &self.folder, promised),
        };
        device.map_err(other)
    }

    /// Finds one server.
    pub fn find(&self, name: &ServerName) -> Result<Server, ManagerError> {
        let server = self.store.load(name).map_err(other)?;
        server.ok_or_else(|| ManagerError::Unknown(name.clone()))
    }

    fn check_name(&self, name: &ServerName) -> Result<(), ManagerError> {
        match self.store.load(name).map_err(other)? {
            None => Ok(()),
            Some(_) => Err(ManagerError::NameTaken(name.clone())),
        }
    }

    /// Checks the chosen amount against what the device can give at this moment.
    fn check_ram(&self, asked: Option<u64>) -> Result<u64, ManagerError> {
        let device = self.device(&self.servers()?)?;
        let budget = match device.ram_budget {
            Ok(budget) if device.can_host() => budget,
            _ => return Err(ManagerError::CannotHost(Box::new(device))),
        };
        let least = RamBudget::MIN_BYTES;
        let most = budget.max_bytes;
        match asked {
            Some(bytes) if budget.allows(bytes) => Ok(bytes),
            Some(bytes) if bytes < least => Err(ManagerError::TooLittleRam { least }),
            Some(asked) => Err(ManagerError::TooMuchRam { asked, most }),
            None => Err(ManagerError::ChooseRam { least, most }),
        }
    }

    /// Checks everything that can be checked at once, so that mistakes show up
    /// before a long download.
    pub fn check(&self, wanted: &Wanted) -> Result<(), ManagerError> {
        if self.host.is_phone() && matches!(wanted.what, What::App(_)) {
            let name = wanted.name.clone();
            return Err(ManagerError::NotStarted(name, HostError::OnlyWebsites));
        }
        self.check_new(&wanted.name, wanted.ram_bytes)?;
        match &wanted.what {
            What::Site(folder) => {
                SiteFolder::open(folder)?;
            }
            What::App(app) => {
                check_kept(&app.keeps)?;
                let volumes = app::volumes(&wanted.name)?;
                if !volumes.is_empty() {
                    return Err(ManagerError::OldFiles(wanted.name.clone(), volumes));
                }
            }
        }
        Ok(())
    }

    /// Checks everything except what the server runs.
    pub fn check_new(&self, name: &ServerName, ram_bytes: Option<u64>) -> Result<(), ManagerError> {
        if let Some(reason) = self.pause() {
            return Err(ManagerError::NotStarted(
                name.clone(),
                HostError::Paused(reason),
            ));
        }
        self.check_name(name)?;
        self.check_ram(ram_bytes).map(drop)
    }

    /// Creates a server and starts it. Nothing is kept if it doesn't start. `on_step` learns
    /// what happens next, and can still prevent it.
    pub fn create(
        &self,
        wanted: Wanted,
        progress: Progress,
        mut on_step: impl FnMut(Step) -> Result<(), ManagerError>,
    ) -> Result<Server, ManagerError> {
        self.check(&wanted)?;
        let Wanted {
            name,
            what,
            ram_bytes,
        } = wanted;
        let workload = match what {
            What::Site(folder) => Workload::Site {
                folder: SiteFolder::open(&folder)?.path().to_path_buf(),
            },
            What::App(WantedApp {
                image,
                port,
                keeps,
                mut options,
            }) => {
                if !options.is_short_enough() {
                    return Err(ManagerError::LongOptions);
                }
                on_step(Step::Downloading)?;
                let found = container::fetch(&image, progress)?;
                let app_port = choose_port(port, &found.ports)?;
                Workload::App {
                    image,
                    image_id: found.id,
                    app_port,
                    keeps: sort_folders(Vec::new(), found.folders, keeps, &mut options.temp),
                    options,
                }
            }
        };
        on_step(Step::Starting)?;
        // A download can take a while, so another server may have started since.
        let _lock = self.lock()?;
        self.check_name(&name)?;
        let ram_bytes = self.check_ram(ram_bytes)?;
        let saved = self.store.list().map_err(other)?;
        let server = Server {
            name,
            workload,
            ram_bytes,
            port: host::free_port(&saved).ok_or(ManagerError::NoFreePort)?,
            on: true,
            public: None,
        };
        self.store.save(&server).map_err(other)?;
        if let Err(error) = self.launch(&server) {
            self.host.forget(&server).map_err(other)?;
            if let Workload::App { .. } = &server.workload {
                app::delete_files(&server.name, 0)?;
            }
            self.store.remove(&server.name).map_err(other)?;
            return Err(error);
        }
        Ok(server)
    }

    fn launch(&self, server: &Server) -> Result<(), ManagerError> {
        self.host
            .start(server, patience(&server.workload))
            .map_err(|error| ManagerError::NotStarted(server.name.clone(), error))
    }

    /// Starts a stopped server again, with another amount of RAM if one is given. Its
    /// public link comes back too, if the user wants one. [`Self::reach_soon`] says
    /// whether that has worked.
    pub fn start(
        &self,
        name: &ServerName,
        ram_bytes: Option<u64>,
        progress: Progress,
    ) -> Result<Server, ManagerError> {
        let version = self.store.version(name);
        // Before the lock, because a download takes a while.
        let is_public = self.find(name)?.is_public();
        let tailscale = is_public.then(|| fetch_tailscale(progress));
        let _lock = self.lock()?;
        let mut server = self.find(name)?;
        if self.host.status(name).map_err(other)?.state == State::Running {
            return Err(ManagerError::AlreadyRunning(name.clone()));
        }
        // The user may have stopped it while this was waiting.
        if !server.on && self.store.version(name) != version {
            return Err(ManagerError::StaysOff(name.clone()));
        }
        if let Workload::Site { folder } = &server.workload {
            SiteFolder::open(folder)?;
        }
        server.ram_bytes = self.check_ram(Some(ram_bytes.unwrap_or(server.ram_bytes)))?;
        let was_on = std::mem::replace(&mut server.on, true);
        self.store.save(&server).map_err(other)?;
        if let Err(error) = self.launch(&server) {
            server.on = was_on;
            self.store.save(&server).map_err(other)?;
            return Err(error);
        }
        self.start_wanted_link(&server, tailscale);
        Ok(server)
    }

    /// Starts the public link of a server that has just started, if the user wants one. What
    /// goes wrong is noted for [`Self::reach`]. `tailscale` was fetched beforehand, because
    /// that can take a while.
    fn start_wanted_link(
        &self,
        server: &Server,
        tailscale: Option<Result<String, ContainerError>>,
    ) {
        if server.is_public()
            && let Some(tailscale) = tailscale
        {
            let link = tailscale.map_err(|error| error.to_string());
            let link = link.and_then(|image_id| {
                self.check_ram_for_link()?;
                self.start_link(server, &image_id)
            });
            if let Err(reason) = link {
                self.host.note_link(&server.name, &reason);
            }
        }
    }

    /// Shows the files in another folder from now on. If the website is running, it starts
    /// again, and goes back to the old files if that doesn't work.
    ///
    /// Returns the server, and whether it is running.
    pub fn replace_site(
        &self,
        name: &ServerName,
        folder: &Path,
        progress: Progress,
    ) -> Result<(Server, bool), ManagerError> {
        let folder = SiteFolder::open(folder)?.path().to_path_buf();
        // Before the lock, because a download takes a while.
        let is_public = self.find_site(name)?.0.is_public();
        let tailscale = is_public.then(|| fetch_tailscale(progress));
        let _lock = self.lock()?;
        let (before, old_folder) = self.find_site(name)?;
        let server = Server {
            workload: Workload::Site { folder },
            ..before.clone()
        };
        let is_running =
            self.switch(&before, &server, tailscale, "It shows its old files again")?;
        self.uploads.delete(&old_folder);
        Ok((server, is_running))
    }

    /// Changes what a server runs, and returns whether it is running. If it is, it starts
    /// again. If that doesn't work, it goes back to what it ran `before`, and the error says
    /// so in the words of `undone`. The caller has to hold the lock.
    fn switch(
        &self,
        before: &Server,
        server: &Server,
        tailscale: Option<Result<String, ContainerError>>,
        undone: &str,
    ) -> Result<bool, ManagerError> {
        let name = &server.name;
        let is_running = self.host.status(name).map_err(other)?.state == State::Running;
        self.store.save(server).map_err(other)?;
        if is_running {
            let stopped = self.host.stop(name).map_err(other);
            if let Err(error) = stopped.and_then(|()| self.launch(server)) {
                self.store.save(before).map_err(other)?;
                if let Err(reason) = self.launch(before) {
                    self.note(name, &reason);
                    return Err(error);
                }
                self.start_wanted_link(before, tailscale);
                return Err(other(format!("{error}. {undone}")));
            }
            self.start_wanted_link(server, tailscale);
        }
        Ok(is_running)
    }

    /// Gives an app the newest version of its image, and these changes. If it is running, it
    /// starts again, and goes back to its old version if that doesn't work. Its files stay.
    ///
    /// Returns the server, and whether it is running, unless there was nothing new.
    pub fn update_app(
        &self,
        name: &ServerName,
        changes: Changes,
        progress: Progress,
        mut on_step: impl FnMut(Step) -> Result<(), ManagerError>,
    ) -> Result<Option<(Server, bool)>, ManagerError> {
        check_kept(&changes.keeps)?;
        let server = self.find(name)?;
        let is_public = server.is_public();
        let Workload::App { image, options, .. } = server.workload else {
            return Err(ManagerError::NotAnApp(name.clone()));
        };
        let has: Vec<_> = options.settings.iter().map(Setting::name).collect();
        if let Some(missing) = changes
            .unset
            .iter()
            .find(|name| !has.contains(&name.as_str()))
        {
            let has = has.into_iter().map(str::to_owned).collect();
            return Err(ManagerError::NoSetting(name.clone(), missing.clone(), has));
        }
        on_step(Step::Downloading)?;
        let image = changes.image.unwrap_or(image);
        let found = container::fetch(&image, progress)?;
        // Before the lock, because a download takes a while.
        let tailscale = is_public.then(|| fetch_tailscale(progress));
        on_step(Step::Starting)?;
        let _lock = self.lock()?;
        // Another command may have changed it in the meantime.
        let before = self.find(name)?;
        let Workload::App {
            image: old_image,
            image_id: old_id,
            app_port,
            keeps,
            options,
        } = &before.workload
        else {
            return Err(ManagerError::NotAnApp(name.clone()));
        };
        let kept = keeps.len();
        let mut options = options.clone();
        let is_wanted =
            |setting: &Setting| !changes.unset.iter().any(|name| name == setting.name());
        options.settings.retain(is_wanted);
        let mut options = options.with(changes.options);
        if !options.is_short_enough() {
            return Err(ManagerError::LongOptions);
        }
        let keeps = sort_folders(
            keeps.clone(),
            found.folders,
            changes.keeps,
            &mut options.temp,
        );
        let server = Server {
            workload: Workload::App {
                image,
                image_id: found.id,
                app_port: changes.port.map_or(*app_port, NonZero::get),
                keeps,
                options,
            },
            ..before.clone()
        };
        if server.workload == before.workload {
            return Ok(None);
        }
        let switched = self.switch(&before, &server, tailscale, "It runs its old version again");
        let is_running = switched.inspect_err(|_| {
            // What the new version has saved in new folders is of no use to the old one.
            app::delete_files(name, kept).ok();
        })?;
        // One that is stopped may still turn out not to work.
        if is_running && !is_needed(old_image, old_id, &self.store.list()) {
            // At worst it takes up space.
            container::remove_unnamed(old_id).ok();
        }
        Ok(Some((server, is_running)))
    }

    /// Finds a website, and its folder.
    pub fn find_site(&self, name: &ServerName) -> Result<(Server, PathBuf), ManagerError> {
        let server = self.find(name)?;
        match &server.workload {
            Workload::Site { folder } => {
                let folder = folder.clone();
                Ok((server, folder))
            }
            Workload::App { .. } => Err(ManagerError::NotAWebsite(name.clone())),
        }
    }

    /// Starts every server that the user hasn't stopped, such as after the device was
    /// off, and every public link. Websites and links move to this version of the program
    /// if they run an older one.
    ///
    /// Returns what went wrong. One problem doesn't hold up the other servers. `routes`
    /// is where the kernel lists the routes of this device.
    pub fn resume(&self, routes: &Path) -> Result<Vec<String>, ManagerError> {
        let names = self.store.names().map_err(other)?;
        let links = self.wanted_links(&names);
        let (apps, sites): (Vec<_>, Vec<_>) = names
            .into_iter()
            .partition(|name| self.is_app_that_is_on(name));
        let start = |name: &ServerName| {
            let error = self.resume_one(name).err()?;
            let reason = self.note(name, &error);
            Some(format!("couldn't start {name}: {reason}"))
        };
        let network = LazyCell::new(|| network::wait(routes, PATIENCE_FOR_NETWORK));
        let tailscale = LazyCell::new(|| {
            let tailscale = find_tailscale().or_else(|_| {
                // This version of the program may bring a newer one.
                LazyCell::force(&network);
                fetch_tailscale(Progress::Hidden)
            });
            tailscale.map_err(|error| error.to_string())
        });
        let publish = |name: &ServerName| {
            let was_running = links.get(name)?;
            let started = self.resume_link(name, *was_running, tailscale.as_deref());
            let reason = started.err()?;
            self.host.note_link(name, &reason);
            Some(format!("couldn't make {name} public: {reason}"))
        };

        // An app can take minutes to start, so no website waits for one.
        let mut problems: Vec<_> = sites.iter().filter_map(start).collect();
        problems.extend(sites.iter().filter_map(publish));
        for app in &apps {
            LazyCell::force(&network);
            problems.extend(start(app));
            problems.extend(publish(app));
        }
        Ok(problems)
    }

    fn is_app_that_is_on(&self, name: &ServerName) -> bool {
        let server = self.store.load(name).ok().flatten();
        server.is_some_and(|server| server.on && matches!(server.workload, Workload::App { .. }))
    }

    /// Notes for the list of servers why one of them isn't running. Returns the reason.
    fn note(&self, name: &ServerName, error: &ManagerError) -> String {
        let reason = match error {
            ManagerError::NotStarted(_, error) => error.to_string(),
            error => error.to_string(),
        };
        self.host.note(name, &reason);
        reason
    }

    fn resume_one(&self, name: &ServerName) -> Result<(), ManagerError> {
        let _lock = self.lock()?;
        // The user may have removed it in the meantime.
        let Some(server) = self.store.load(name).map_err(other)? else {
            return Ok(());
        };
        let status = self.host.status(name).map_err(other)?;
        let is_running = status.state == State::Running;
        let stays = match &server.workload {
            Workload::Site { .. } => !host::runs_old_program(&status),
            // It would lose the files that it has saved outside of the folders that it keeps.
            Workload::App { .. } => true,
        };
        if !server.on || (is_running && stays) {
            return Ok(());
        }
        if let Workload::Site { folder } = &server.workload {
            SiteFolder::open(folder)?;
        }
        if is_running {
            self.host.stop(name).map_err(other)?;
        } else {
            self.check_ram(Some(server.ram_bytes))?;
        }
        self.launch(&server)
    }

    /// Servers that the user has made public, and whether their links are running now.
    fn wanted_links(&self, names: &[ServerName]) -> BTreeMap<ServerName, bool> {
        let is_wanted = |name: &&ServerName| {
            let server = self.store.load(name).ok().flatten();
            server.is_some_and(|server| server.on && server.is_public())
        };
        let with_state = |name: &ServerName| {
            let link = self.link_status(name);
            let is_running = link.is_ok_and(|link| link.state == State::Running);
            (name.clone(), is_running)
        };
        names.iter().filter(is_wanted).map(with_state).collect()
    }

    fn resume_link(
        &self,
        name: &ServerName,
        was_running: bool,
        tailscale: Result<&str, &String>,
    ) -> Result<(), String> {
        let _lock = self.lock().map_err(|error| error.to_string())?;
        // The user may have changed their mind in the meantime. And if the server itself
        // has a problem, that was reported already.
        let server = self.store.load(name).ok().flatten();
        let Some(server) = server.filter(Server::is_public) else {
            return Ok(());
        };
        let text = |error: HostError| error.to_string();
        if self.host.status(name).map_err(text)?.state != State::Running {
            return Ok(());
        }
        let link = self.host.link_status(name).map_err(text)?;
        if link.state == State::Running && !host::runs_old_program(&link) {
            return Ok(());
        }
        let image_id = tailscale.map_err(Clone::clone)?;
        if !was_running {
            self.check_ram_for_link()?;
        }
        self.start_link(&server, image_id)
    }

    fn link_status(&self, name: &ServerName) -> Result<Status, ManagerError> {
        self.host.link_status(name).map_err(other)
    }

    fn start_link(&self, server: &Server, image_id: &str) -> Result<(), String> {
        let started = self.host.start_link(server, image_id);
        started.map_err(|error| error.to_string())
    }

    /// Checks whether a server can be made public now.
    pub fn check_public(&self, name: &ServerName) -> Result<Publishable, ManagerError> {
        let version = self.store.version(name);
        let server = self.find(name)?;
        if self.host.is_phone() {
            let reason = "this isn't available on phones yet".to_owned();
            return Err(ManagerError::NotPublic(name.clone(), reason));
        }
        if self.host.status(name).map_err(other)?.state != State::Running {
            return Err(ManagerError::NotRunning(name.clone()));
        }
        if self.link_status(name)?.state != State::Running {
            self.check_ram_for_link()
                .map_err(|reason| ManagerError::NotPublic(name.clone(), reason))?;
        }
        Ok(Publishable { server, version })
    }

    /// Checks whether this device can give a public link its RAM at this moment.
    fn check_ram_for_link(&self) -> Result<(), String> {
        match self.check_ram(Some(public_link::RAM_BYTES)) {
            Ok(_) => Ok(()),
            Err(ManagerError::TooMuchRam { asked, most }) => Err(format!(
                "a public link needs {} of RAM, but this device can safely give only up to {} \
                 right now",
                at_most(asked),
                at_most(most)
            )),
            Err(error) => Err(error.to_string()),
        }
    }

    /// Makes a server public, and returns its address. `image_id` is the Tailscale to use.
    /// `on_task` learns what the user has to do. The reason for giving up comes from
    /// `gives_up`.
    ///
    /// If this fails, the server is private again, unless it was public before.
    pub async fn publish(
        &self,
        wanted: &Publishable,
        image_id: &str,
        on_task: impl FnMut(Task),
        gives_up: impl Future<Output = String>,
    ) -> Result<PublicAddress, ManagerError> {
        let name = &wanted.server.name;
        let (server, was_public) = self.begin_publishing(wanted, image_id)?;
        let result = tokio::select! {
            biased;
            reason = gives_up => Err(ManagerError::NotPublic(name.clone(), reason)),
            result = self.finish_publishing(&server, on_task) => result,
        };
        if result.is_err() && !was_public {
            self.unpublish(name)?;
        }
        result
    }

    /// Starts the public link of a server. Returns whether the user wanted one before.
    fn begin_publishing(
        &self,
        wanted: &Publishable,
        image_id: &str,
    ) -> Result<(Server, bool), ManagerError> {
        let name = &wanted.server.name;
        let _lock = self.lock()?;
        let Publishable {
            mut server,
            version,
        } = self.check_public(name)?;
        // The user may have confirmed something else, or want it to be private by now.
        if !server.is_public() && version != wanted.version {
            let reason = "another command has changed it in the meantime";
            return Err(ManagerError::NotPublic(name.clone(), reason.to_owned()));
        }
        let link = self.link_status(name)?;
        let is_fine = link.state == State::Running && self.host.link_last_words(name).is_none();
        let was_public = server.is_public();
        // Saved first, so that no link can run without being listed.
        server.public.get_or_insert_default().on = true;
        self.store.save(&server).map_err(other)?;
        if !is_fine && let Err(reason) = self.start_link(&server, image_id) {
            if !was_public {
                self.withdraw(&mut server)?;
            }
            return Err(ManagerError::NotPublic(name.clone(), reason));
        }
        Ok((server, was_public))
    }

    async fn finish_publishing(
        &self,
        server: &Server,
        on_task: impl FnMut(Task),
    ) -> Result<PublicAddress, ManagerError> {
        let name = &server.name;
        let not_public = |reason: String| ManagerError::NotPublic(name.clone(), reason);
        let tailscale = self.host.wait_for_link(name, PATIENCE_FOR_LINK).await;
        let tailscale = tailscale.map_err(|error| {
            not_public(match error {
                HostError::NoAnswer(_) => {
                    "Tailscale didn't start in time. Check that this device is connected to the \
                     internet"
                        .to_owned()
                }
                error => error.to_string(),
            })
        })?;
        let address = match tailscale.publish(name, server.port, on_task).await {
            Ok(address) => address,
            Err(error) => {
                // A link ends before its server. Whoever stops the server holds the lock
                // until both have ended.
                let _lock = self.lock()?;
                let state = self.host.status(name).map_err(other)?.state;
                return Err(if state == State::Running {
                    not_public(error.to_string())
                } else {
                    ManagerError::NotRunning(name.clone())
                });
            }
        };
        let _lock = self.lock()?;
        let mut server = self.find(name)?;
        match &mut server.public {
            Some(public) if public.on => public.address = Some(address.clone()),
            _ => {
                let reason = "another command has made it private again";
                return Err(not_public(reason.to_owned()));
            }
        }
        self.store.save(&server).map_err(other)?;
        Ok(address)
    }

    /// Makes a server private again. Returns whether it had a public link.
    pub fn unpublish(&self, name: &ServerName) -> Result<bool, ManagerError> {
        self.find(name)?;
        let link = self.link_status(name);
        let was_running = link.is_ok_and(|link| link.state == State::Running);
        // It begins to stop at once, even if the lock takes a while. And it stays private
        // even if this program is closed before that has worked.
        self.host.begin_to_stop_link(name);
        let _lock = self.lock()?;
        let mut server = self.find(name)?;
        let was_public = server.is_public();
        self.withdraw(&mut server)?;
        Ok(was_running || was_public)
    }

    /// Ends the public link of a server. The key stays, so that the address does too.
    fn withdraw(&self, server: &mut Server) -> Result<(), ManagerError> {
        if let Some(public) = &mut server.public {
            public.on = false;
        }
        let saved = self.store.save(server);
        // In any case.
        let ended = self.host.forget_link(&server.name);
        ended.map_err(|error| ManagerError::StillPublic(server.name.clone(), error))?;
        saved.map_err(other)
    }

    /// Whether people on the internet can open a server that the user has made public.
    pub async fn reach(&self, server: &Server) -> Result<Reach, ManagerError> {
        let name = &server.name;
        let link = self.link_status(name)?;
        if link.process.is_some() {
            let tailscale = Tailscale::new(public_link::container_name(name));
            return Ok(match tailscale.stage(server.port).await {
                Ok(Stage::Public(address)) => Reach::Public(address),
                Ok(Stage::NeedsUser) => Reach::NeedsUser,
                // Why an earlier attempt has failed doesn't matter any more.
                Ok(Stage::Connecting) | Err(_) => Reach::Connecting,
            });
        }
        Ok(match self.host.link_last_words(name) {
            Some(reason) => Reach::Broken(reason),
            // It is about to start again.
            None if link.state == State::Running => Reach::Connecting,
            None => Reach::Broken("its public link has stopped".to_owned()),
        })
    }

    /// The same, but gives a link that has just started a moment to connect.
    pub async fn reach_soon(&self, server: &Server) -> Result<Reach, ManagerError> {
        let started = Instant::now();
        loop {
            let reach = self.reach(server).await?;
            if reach != Reach::Connecting || started.elapsed() > PATIENCE_FOR_CONNECTION {
                return Ok(reach);
            }
            sleep(Duration::from_millis(500)).await;
        }
    }

    /// Stops a server and keeps its settings. Its public link ends with it.
    pub fn stop(&self, name: &ServerName) -> Result<(), ManagerError> {
        self.find(name)?;
        // It begins to stop at once, even if the lock takes a while. And it stays off
        // even if this program is closed before that has worked.
        self.host.begin_to_stop(name);
        let _lock = self.lock()?;
        let mut server = self.find(name)?;
        server.on = false;
        self.store.save(&server).map_err(other)?;
        // Many programs report an error when they are told to stop. That isn't one.
        self.host.turn_off(&server).map_err(other)
    }

    /// The files of a server that are deleted together with it.
    pub fn files(&self, server: &Server) -> Option<Files> {
        match &server.workload {
            Workload::Site { folder } => self.uploads.hold(folder).then_some(Files::Uploaded),
            Workload::App { keeps, .. } => (!keeps.is_empty()).then_some(Files::Saved),
        }
    }

    /// Stops a server and forgets its settings. If it has files that exist nowhere else, they
    /// are deleted, so the user has to agree to that before.
    pub fn remove(&self, name: &ServerName, may_delete: bool) -> Result<Server, ManagerError> {
        let check = |server: &Server| match self.files(server) {
            Some(files) if !may_delete => Err(ManagerError::HoldsFiles(name.clone(), files)),
            _ => Ok(()),
        };
        check(&self.find(name)?)?;
        // It begins to stop at once, even if the lock takes a while.
        self.host.begin_to_stop(name);
        // Nobody would notice a server that runs without being listed. So nothing can
        // start it from here on, and it leaves the list only after it has stopped.
        let _lock = self.lock()?;
        let server = self.find(name)?;
        // Another device may have sent some in the meantime.
        check(&server)?;
        self.host.forget(&server).map_err(other)?;
        if server.public.is_some() {
            self.host.forget_link(name).map_err(other)?;
            // Whoever has it could answer in the name of this server.
            public_link::delete_key(name)?;
        }
        if self.files(&server) == Some(Files::Saved) {
            // While it is still listed, so that the user can try again if this fails.
            app::delete_files(name, 0)?;
        }
        self.store.remove(name).map_err(other)?;
        if let Workload::Site { folder } = &server.workload {
            self.uploads.delete(folder);
        }
        Ok(server)
    }
}

/// Adds up the RAM already promised to servers and their public links.
pub fn promised(servers: &[Listed]) -> Promised {
    host::promised(servers.iter().flat_map(|listed| {
        let link = listed.link.as_ref();
        iter::once((listed.server.ram_bytes, &listed.status))
            .chain(link.map(|link| (public_link::RAM_BYTES, link)))
    }))
}

/// Finds the Tailscale that belongs to this version of the program, or downloads it.
/// Returns what identifies its exact contents.
pub fn fetch_tailscale(progress: Progress) -> Result<String, ContainerError> {
    match find_tailscale() {
        Err(ContainerError::NoImage(image)) => Ok(container::fetch(&image, progress)?.id),
        found => found,
    }
}

/// Whether that is on this device, so that there is nothing to download.
pub fn has_tailscale() -> bool {
    find_tailscale().is_ok()
}

fn find_tailscale() -> Result<String, ContainerError> {
    container::find(&tailscale_image()?)
}

/// The image with Tailscale. Tests use one of their own.
fn tailscale_image() -> Result<ImageName, ContainerError> {
    let image = match env::var("SAYW_TAILSCALE_IMAGE") {
        Ok(image) => image.parse().ok(),
        Err(_) => public_link::image(),
    };
    image.ok_or_else(|| ContainerError::Podman("the image with Tailscale has no name".to_owned()))
}

/// Whether the image of an app's old version has to stay. The user can't download one again
/// that was made on this device.
fn is_needed(image: &ImageName, image_id: &str, servers: &Result<Vec<Server>, StoreError>) -> bool {
    let is_used = |server: &Server| matches!(&server.workload, Workload::App { image_id: used, .. } if used == image_id);
    match servers {
        Ok(servers) => image.is_local() || servers.iter().any(is_used),
        // Damaged settings may belong to an app that uses it.
        Err(_) => true,
    }
}

/// Checks that an app can keep these folders.
fn check_kept(folders: &[AppFolder]) -> Result<(), ManagerError> {
    match folders.iter().find(|folder| folder.is_temporary()) {
        Some(folder) => Err(ManagerError::OnlyTemporary(folder.clone())),
        None => Ok(()),
    }
}

/// The folders in both lists, each only once.
fn with_more(mut folders: Vec<AppFolder>, more: Vec<AppFolder>) -> Vec<AppFolder> {
    for folder in more {
        if !folders.contains(&folder) {
            folders.push(folder);
        }
    }
    folders
}

/// Adds the folders that an image wants to keep, and those that the user `wanted`, to the ones
/// that an app keeps already. What it keeps can't be temporary too.
fn sort_folders(
    kept: Vec<AppFolder>,
    mut image: Vec<AppFolder>,
    wanted: Vec<AppFolder>,
    temp: &mut Vec<AppFolder>,
) -> Vec<AppFolder> {
    image.retain(|folder| !temp.contains(folder));
    let kept = with_more(with_more(kept, image), wanted);
    temp.retain(|folder| !kept.contains(folder));
    kept
}

/// Uses the port the user gave, or the only one the image declares.
fn choose_port(asked: Option<NonZero<u16>>, declared: &[u16]) -> Result<u16, ManagerError> {
    match (asked, declared) {
        (Some(port), _) => Ok(port.get()),
        (None, [port]) => Ok(*port),
        (None, ports) => Err(ManagerError::ChoosePort(ports.to_vec())),
    }
}

#[cfg(test)]
mod tests {
    use sayw_core::budget::DeviceKind;

    use super::*;

    /// Otherwise a device could promise more RAM than it has.
    #[test]
    fn a_public_link_counts_as_promised_ram() {
        let status = |state, ram_used_bytes| Status {
            state,
            ram_used_bytes,
            ram_limit_bytes: None,
            control_group: String::new(),
            process: None,
        };
        let listed = |link| Listed {
            server: Server {
                name: "my-site".parse().unwrap(),
                workload: Workload::Site {
                    folder: PathBuf::from("/srv/site"),
                },
                ram_bytes: 128 << 20,
                port: 8300,
                on: true,
                public: None,
            },
            status: status(State::Running, 8 << 20),
            link,
        };
        let sum = |servers: &[Listed]| {
            let promised = promised(servers);
            (promised.limit_bytes >> 20, promised.unused_bytes >> 20)
        };
        assert_eq!(sum(&[listed(None)]), (128, 120));
        assert_eq!(sum(&[listed(Some(status(State::Stopped, 0)))]), (128, 120));
        let public = listed(Some(status(State::Running, 56 << 20)));
        assert_eq!(sum(std::slice::from_ref(&public)), (384, 320));
        assert_eq!(sum(&[public, listed(None)]), (512, 440));
    }

    /// A phone with one website, which is on.
    fn phone(folder: &Path) -> (Manager, Arc<Phone>, Listed) {
        let phone = Phone::open("/nowhere".into(), folder.join("run")).unwrap();
        let phone = Arc::new(phone);
        let facts = scan::Phone {
            name: "Pixel 8".to_owned(),
            has_ram_limits: true,
        };
        let manager = Manager::on_phone(folder, Arc::clone(&phone), facts).unwrap();
        let server = Server {
            name: "my-site".parse().unwrap(),
            workload: Workload::Site {
                folder: folder.to_path_buf(),
            },
            ram_bytes: 128 << 20,
            port: 8300,
            on: true,
            public: None,
        };
        manager.store.save(&server).unwrap();
        let listed = manager.servers().unwrap().pop().unwrap();
        (manager, phone, listed)
    }

    /// It has neither what runs apps nor what makes servers public. The user should learn that
    /// before anything is downloaded.
    #[test]
    fn a_phone_only_hosts_private_websites() {
        let folder = tempfile::tempdir().unwrap();
        let (manager, _, listed) = phone(folder.path());
        let wanted = Wanted {
            name: "my-app".parse().unwrap(),
            what: What::App(WantedApp {
                image: "localhost/my-app".parse().unwrap(),
                port: None,
                keeps: Vec::new(),
                options: AppOptions::default(),
            }),
            ram_bytes: None,
        };
        let created = manager.create(wanted, Progress::Hidden, |_| Ok(()));
        let error = created.unwrap_err().to_string();
        assert_eq!(
            error,
            "couldn't start my-app: a phone can only host websites"
        );
        let public = manager.check_public(&listed.server.name);
        let error = public.unwrap_err().to_string();
        let expected = "couldn't make my-site public: this isn't available on phones yet";
        assert_eq!(error, expected);
        let device = manager.device(&[]).unwrap();
        assert_eq!(device.name.as_deref(), Some("Pixel 8"));
        assert_eq!(device.kind, DeviceKind::Phone);
    }

    #[test]
    fn while_a_phone_pauses_nothing_new_starts_and_the_reason_is_known() {
        let folder = tempfile::tempdir().unwrap();
        let (manager, phone, listed) = phone(folder.path());
        let Listed { server, status, .. } = listed;
        let check_new = || {
            let checked = manager.check_new(&"new".parse().unwrap(), Some(1));
            checked.unwrap_err().to_string()
        };
        assert!(check_new().contains("at least"), "{}", check_new());
        manager.host.note(&server.name, "no index.html");
        let reason = || manager.reason(&server, &status);
        assert_eq!(reason().as_deref(), Some("no index.html"));

        phone.begin_pause("it is too hot").unwrap();
        assert_eq!(check_new(), "couldn't start new: it is too hot");
        assert_eq!(reason().as_deref(), Some("it is too hot"));
        let mut stopped = server.clone();
        stopped.on = false;
        assert_eq!(
            manager.reason(&stopped, &status),
            None,
            "the user wants that"
        );

        phone.end_pause();
        assert!(check_new().contains("at least"), "{}", check_new());
        assert_eq!(reason().as_deref(), Some("no index.html"));
    }

    /// Only files that no server needs may go, and a server that can't be read may need them.
    #[test]
    fn uploads_go_only_if_every_server_can_be_read() {
        let folder = tempfile::tempdir().unwrap();
        let manager = Manager::open_in(&folder.path().join("sayw")).unwrap();
        let name = "my-site".parse().unwrap();
        let upload = manager.uploads().begin(&name, 0, 0).unwrap();
        let version = upload.path().to_path_buf();
        upload.keep();
        let settings = folder.path().join("sayw/servers/my-site.json");
        std::fs::write(&settings, "{").unwrap();
        manager.tidy();
        assert!(version.exists());

        let server = Server {
            name,
            workload: Workload::Site {
                folder: version.clone(),
            },
            ram_bytes: 128 << 20,
            port: 8300,
            on: true,
            public: None,
        };
        manager.store.save(&server).unwrap();
        manager.tidy();
        assert!(version.exists());
        manager.store.remove(&server.name).unwrap();
        manager.tidy();
        assert!(!version.exists());
    }

    fn app(image_id: &str) -> Server {
        Server {
            name: "my-app".parse().unwrap(),
            workload: Workload::App {
                image: "example.com/app".parse().unwrap(),
                image_id: image_id.to_owned(),
                app_port: 80,
                keeps: Vec::new(),
                options: AppOptions::default(),
            },
            ram_bytes: 1 << 28,
            port: 8300,
            on: false,
            public: None,
        }
    }

    /// Deleting one that is needed would stop an app from starting again.
    #[test]
    fn the_image_of_an_old_version_stays_if_something_needs_it() {
        let is_needed = |image: &str, servers| is_needed(&image.parse().unwrap(), "old", &servers);
        assert!(!is_needed("example.com/app", Ok(vec![app("new")])));
        assert!(is_needed(
            "example.com/app",
            Ok(vec![app("new"), app("old")])
        ));
        assert!(is_needed("localhost/app", Ok(vec![app("new")])));
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path()).unwrap();
        std::fs::write(folder.path().join("damaged.json"), "{").unwrap();
        assert!(is_needed("example.com/app", store.list()));
    }

    fn folders(folders: &[&str]) -> Vec<AppFolder> {
        let folders = folders.iter().map(|folder| folder.parse().unwrap());
        folders.collect()
    }

    #[test]
    fn an_app_keeps_each_folder_only_once() {
        let kept = sort_folders(
            folders(&["/data", "/logs"]),
            folders(&["/a", "/data/"]),
            folders(&["/a", "/b", "/logs"]),
            &mut Vec::new(),
        );
        assert_eq!(kept, folders(&["/data", "/logs", "/a", "/b"]));
    }

    /// Old notes about running programs could keep an app from starting.
    #[test]
    fn an_app_never_keeps_what_is_only_temporary() {
        let folder = tempfile::tempdir().unwrap();
        let manager = Manager::open_in(&folder.path().join("sayw")).unwrap();
        let name: ServerName = "my-app".parse().unwrap();
        let wanted = Wanted {
            name: name.clone(),
            what: What::App(WantedApp {
                image: "localhost/my-app".parse().unwrap(),
                port: None,
                keeps: folders(&["/data", "/run/app"]),
                options: AppOptions::default(),
            }),
            ram_bytes: Some(128 << 20),
        };
        let error = manager.check(&wanted).unwrap_err().to_string();
        assert!(error.starts_with("an app can't keep /run/app"), "{error}");
        let changes = Changes {
            image: None,
            port: None,
            keeps: folders(&["/data", "/run/app"]),
            options: AppOptions::default(),
            unset: Vec::new(),
        };
        let updated = manager.update_app(&name, changes, Progress::Hidden, |_| Ok(()));
        let error = updated.unwrap_err().to_string();
        assert!(error.starts_with("an app can't keep /run/app"), "{error}");
    }

    /// Otherwise someone who mistypes the name could believe that a password is gone.
    #[test]
    fn only_a_setting_that_an_app_has_can_be_taken_back() {
        let folder = tempfile::tempdir().unwrap();
        let manager = Manager::open_in(&folder.path().join("sayw")).unwrap();
        let error = |settings: &[&str]| {
            let settings = settings.iter().map(|text| text.parse().unwrap());
            let options = AppOptions {
                settings: settings.collect(),
                ..AppOptions::default()
            };
            let mut server = app("ab12");
            server.workload = Workload::App {
                image: "localhost/my-app".parse().unwrap(),
                image_id: "ab12".to_owned(),
                app_port: 80,
                keeps: Vec::new(),
                options,
            };
            manager.store.save(&server).unwrap();
            let changes = Changes {
                image: None,
                port: None,
                keeps: Vec::new(),
                options: AppOptions::default(),
                unset: vec!["KEY".to_owned(), "TITEL".to_owned()],
            };
            let updated = manager.update_app(&server.name, changes, Progress::Hidden, |_| Ok(()));
            updated.unwrap_err().to_string()
        };
        assert_eq!(
            error(&["KEY=hidden", "TITLE=My app"]),
            "my-app has no setting called TITEL. It has: KEY, TITLE"
        );
        assert_eq!(error(&[]), "my-app has no setting called KEY");
    }

    /// The user knows better than the image what isn't worth keeping. But what the app has
    /// saved already, or what the user wants to keep, must not get lost by mistake.
    #[test]
    fn a_folder_is_either_kept_or_temporary() {
        let mut temp = folders(&["/saved", "/cache", "/wanted", "/new"]);
        let kept = sort_folders(
            folders(&["/saved"]),
            folders(&["/cache", "/data"]),
            folders(&["/wanted"]),
            &mut temp,
        );
        assert_eq!(kept, folders(&["/saved", "/data", "/wanted"]));
        assert_eq!(temp, folders(&["/cache", "/new"]));
    }

    #[test]
    fn picks_the_apps_port_only_when_it_is_clear() {
        assert!(matches!(choose_port(NonZero::new(3000), &[]), Ok(3000)));
        assert!(matches!(
            choose_port(NonZero::new(3000), &[80, 443]),
            Ok(3000)
        ));
        assert!(matches!(choose_port(None, &[8080]), Ok(8080)));
        let error = choose_port(None, &[]).unwrap_err().to_string();
        assert!(error.contains("doesn't say which port"), "{error}");
        let error = choose_port(None, &[80, 443]).unwrap_err().to_string();
        assert!(error.contains("80, 443"), "{error}");
    }
}
