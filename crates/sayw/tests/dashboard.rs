//! Uses and attacks the real dashboard. Needs a systemd user session. Failed tests
//! don't print replies, which could hold anything.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a failed unwrap or a missing value is a failed test"
)]

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpStream,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use common::{Device, Login, get_as, no_other_servers};
use serde_json::{Value, json};
use tempfile::TempDir;

const MIB: u64 = 1024 * 1024;

/// Shared, so that servers starting at the same time wait for each other.
const SETTINGS: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/dashboard");

/// An open dashboard, closed again at the end of the test.
struct Dashboard {
    program: Child,
    port: u16,
    code: String,
}

struct Reply {
    status: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }
}

/// A request, which starts out as the dashboard's own page would send it.
struct Request {
    method: &'static str,
    path: String,
    host: String,
    origin: Option<String>,
    /// Where the browser itself says that the request comes from.
    from: Option<&'static str>,
    token: Option<String>,
    body: Option<String>,
    port: u16,
}

impl Request {
    fn host(mut self, host: &str) -> Self {
        host.clone_into(&mut self.host);
        self
    }

    fn origin(mut self, origin: &str) -> Self {
        self.origin = Some(origin.to_owned());
        self
    }

    fn from(mut self, from: &'static str) -> Self {
        self.from = Some(from);
        self
    }

    fn token(mut self, token: &str) -> Self {
        self.token = Some(token.to_owned());
        self
    }

    fn body(mut self, body: &Value) -> Self {
        self.body = Some(body.to_string());
        self
    }

    fn send(self) -> Reply {
        use std::fmt::Write as _;

        let mut request = format!(
            "{} {} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n",
            self.method, self.path, self.host
        );
        if let Some(origin) = self.origin {
            write!(request, "Origin: {origin}\r\n").unwrap();
        }
        if let Some(from) = self.from {
            write!(request, "Sec-Fetch-Site: {from}\r\n").unwrap();
        }
        if let Some(token) = self.token {
            write!(request, "Authorization: Bearer {token}\r\n").unwrap();
        }
        let body = self.body.unwrap_or_default();
        if !body.is_empty() {
            request += "Content-Type: application/json\r\n";
        }
        write!(request, "Content-Length: {}\r\n\r\n{body}", body.len()).unwrap();
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        Reply {
            status: head.split(' ').nth(1).unwrap().parse().unwrap(),
            head: head.to_ascii_lowercase(),
            body: body.to_owned(),
        }
    }
}

impl Dashboard {
    fn open(options: &[&str]) -> Self {
        let mut program = Command::new(env!("CARGO_BIN_EXE_sayw"));
        program.args(["open", "--no-browser"]).args(options);
        Self::start(program.env("XDG_STATE_HOME", SETTINGS))
    }

    fn start(program: &mut Command) -> Self {
        let mut program = program.stdout(Stdio::piped()).spawn().unwrap();
        let output = BufReader::new(program.stdout.take().unwrap());
        let link = output
            .lines()
            .map_while(Result::ok)
            .find_map(|line| Some(line.split_once("http://127.0.0.1:")?.1.to_owned()))
            .unwrap();
        let (port, code) = link.split_once("/#").unwrap();
        Self {
            program,
            port: port.parse().unwrap(),
            code: code.to_owned(),
        }
    }

    /// A request like those of the dashboard's own page, but not logged in.
    fn request(&self, method: &'static str, path: &str) -> Request {
        let own = format!("127.0.0.1:{}", self.port);
        Request {
            method,
            path: path.to_owned(),
            origin: (method != "GET").then(|| format!("http://{own}")),
            host: own,
            from: None,
            token: None,
            body: None,
            port: self.port,
        }
    }

    fn log_in(&self) -> String {
        let code = json!({ "code": self.code });
        let reply = self.request("POST", "/api/login").body(&code).send();
        assert_eq!(reply.status, 200);
        reply.json()["token"].as_str().unwrap().to_owned()
    }

    /// What the dashboard says about one server, once `done` accepts it.
    fn wait_for(&self, token: &str, name: &str, done: impl Fn(&Value) -> bool) -> Value {
        let started = Instant::now();
        loop {
            let state = self.request("GET", "/api/state").token(token).send().json();
            let server = state["servers"].as_array().unwrap().iter();
            let server = server
                .into_iter()
                .find(|server| server["name"] == name)
                .cloned()
                .unwrap_or_default();
            if done(&server) {
                return server;
            }
            assert!(started.elapsed().as_secs() < 30, "waited too long");
            thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.program.kill().ok();
        self.program.wait().ok();
    }
}

/// A website folder, and a server name that no other test uses.
struct Site {
    folder: TempDir,
    name: String,
}

impl Site {
    fn new(name: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        fs::write(folder.path().join("index.html"), "<h1>Hello</h1>").unwrap();
        Self {
            folder,
            name: format!("test-{name}-{}", std::process::id()),
        }
    }

    fn wanted(&self) -> Value {
        json!({
            "name": self.name,
            "ram_bytes": 128 * MIB,
            "what": { "type": "site", "folder": self.folder.path() },
        })
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        Command::new(env!("CARGO_BIN_EXE_sayw"))
            .args(["remove", &self.name])
            .env("XDG_STATE_HOME", SETTINGS)
            .output()
            .ok();
    }
}

fn page(address: &str) -> std::io::Result<String> {
    let port = address.rsplit(':').next().unwrap();
    let mut stream = TcpStream::connect(format!("127.0.0.1:{port}"))?;
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}

#[test]
fn a_website_can_be_run_and_managed_from_the_dashboard() {
    let _turn = no_other_servers();
    let dashboard = Dashboard::open(&[]);
    let token = dashboard.log_in();
    let site = Site::new("web");
    let name = site.name.as_str();
    let send = |method, path: &str, body: &Value| {
        let request = dashboard.request(method, path).token(&token);
        request.body(body).send()
    };

    let state = dashboard.request("GET", "/api/state").token(&token).send();
    assert_eq!(state.status, 200);
    let device = &state.json()["device"];
    assert_eq!(device["can_host"], true);
    assert!(device["ram"]["total_bytes"].as_u64().unwrap() > 0);
    assert_eq!(device["ram_budget"]["min_bytes"], 128 * MIB);

    let reply = send("POST", "/api/servers", &site.wanted());
    assert_eq!(reply.status, 202);
    let server = dashboard.wait_for(&token, name, |server| server["state"] == "running");
    assert_eq!(server["ram_bytes"], 128 * MIB);
    let address = server["address"].as_str().unwrap().to_owned();
    assert!(address.starts_with(&format!("{name}.localhost:")));
    assert!(page(&address).unwrap().ends_with("<h1>Hello</h1>"));

    let reply = send("POST", "/api/servers", &site.wanted());
    assert_eq!(reply.status, 422);
    assert_eq!(reply.json()["field"], "name");

    let action = |action| format!("/api/servers/{name}/{action}");
    assert_eq!(send("POST", &action("stop"), &json!({})).status, 202);
    dashboard.wait_for(&token, name, |server| server["state"] == "stopped");
    assert!(page(&address).is_err());

    let more = json!({ "ram_bytes": 192 * MIB });
    assert_eq!(send("POST", &action("start"), &more).status, 202);
    let server = dashboard.wait_for(&token, name, |server| server["state"] == "running");
    assert_eq!(server["ram_bytes"], 192 * MIB);

    // Removing a running server stops it, and leaves the website alone.
    let server = format!("/api/servers/{name}");
    assert_eq!(send("DELETE", &server, &json!({})).status, 202);
    dashboard.wait_for(&token, name, Value::is_null);
    assert!(page(&address).is_err());
    assert!(site.folder.path().join("index.html").exists());
    assert_eq!(send("DELETE", &server, &json!({})).status, 404);
}

/// The page asks first, because the files may exist nowhere else.
#[test]
fn a_website_that_another_device_has_sent_is_deleted_only_if_the_page_says_so() {
    let desk = Desk::new("board");
    let name = desk.device.server.as_str();
    let sent = desk.device.state.path().join("sayw/websites");
    let sent = sent.join(name).join("1");
    fs::create_dir_all(&sent).unwrap();
    fs::write(sent.join("index.html"), "from the laptop").unwrap();
    let turn = no_other_servers();
    let run = ["run", name, sent.to_str().unwrap(), "--ram", "128MB"];
    desk.device.sayw(&run).unwrap();
    drop(turn);

    let path = format!("/api/servers/{name}");
    assert_eq!(desk.send("DELETE", &path, &json!({})).status, 202);
    let server = desk.dashboard.wait_for(&desk.token, name, |server| {
        server.is_null() || server["problem"].is_string()
    });
    let problem = server["problem"].as_str().unwrap();
    assert!(problem.contains(&format!("sayw remove {name}")));
    assert_eq!(server["state"], "running");
    assert_eq!(server["deletes"], "uploaded");
    assert!(sent.join("index.html").exists());

    let path = format!("{path}?may_delete=true");
    assert_eq!(desk.send("DELETE", &path, &json!({})).status, 202);
    desk.dashboard.wait_for(&desk.token, name, Value::is_null);
    assert!(!sent.exists());
}

/// A device with an open dashboard.
struct Desk {
    device: Device,
    dashboard: Dashboard,
    token: String,
}

impl Desk {
    fn new(name: &str) -> Self {
        Self::with(name, |command| command)
    }

    /// `prepare` may change how the dashboard is opened.
    fn with(name: &str, prepare: impl Fn(&mut Command) -> &mut Command) -> Self {
        let device = Device::new(name);
        let mut open = device.command(&["open", "--no-browser"]);
        let dashboard = Dashboard::start(prepare(&mut open));
        let token = dashboard.log_in();
        Self {
            device,
            dashboard,
            token,
        }
    }

    fn send(&self, method: &'static str, path: &str, body: &Value) -> Reply {
        let request = self.dashboard.request(method, path).token(&self.token);
        request.body(body).send()
    }

    fn ask(&self, path: &str) -> Value {
        let request = self.dashboard.request("GET", path).token(&self.token);
        request.send().json()
    }

    /// Says yes to pairing. Returns the status.
    fn agree(&self) -> u16 {
        self.send("POST", "/api/pairing/agreement", &json!({}))
            .status
    }

    /// Stops the pairing.
    fn stop_pairing(&self) {
        assert_eq!(self.send("DELETE", "/api/pairing", &json!({})).status, 202);
        assert_eq!(self.ask("/api/pairing"), json!({ "step": "none" }));
    }

    /// Waits until the pairing has come to this step.
    fn step(&self, wanted: &str) -> Value {
        let started = Instant::now();
        loop {
            let now = self.ask("/api/pairing");
            if now["step"] == wanted {
                return now;
            }
            assert!(
                started.elapsed().as_secs() < 20,
                "{wanted}: {}",
                now["step"]
            );
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Waits until the other device is in this state, and returns what is known about it.
    fn other(&self, state: &str) -> Value {
        let started = Instant::now();
        loop {
            let other = self.ask("/api/devices")["devices"][0].take();
            if other["state"] == state {
                return other;
            }
            assert!(
                started.elapsed().as_secs() < 20,
                "{state}: {}",
                other["state"]
            );
            thread::sleep(Duration::from_millis(50));
        }
    }
}

#[test]
fn servers_can_stay_on_when_their_user_logs_out() {
    let login = Login::new();
    let desk = Desk::with("stays", |command| login.stand_in(command));
    let turn = |on: bool| desk.send("POST", "/api/always-on", &json!({ "on": on }));

    // Without the package, nothing would start the servers again.
    assert_eq!(desk.ask("/api/always-on"), json!({ "on": null }));
    assert_eq!(turn(true).status, 409);
    assert!(!login.lingers());

    login.install();
    for on in [true, false] {
        assert_eq!(desk.ask("/api/always-on"), json!({ "on": !on }));
        let reply = turn(on);
        assert_eq!(reply.status, 200);
        assert_eq!(reply.json(), json!({ "on": on }));
        assert_eq!(login.lingers(), on);
    }

    login.refuse();
    let reply = turn(true);
    assert_eq!(reply.status, 500);
    let reply = reply.json();
    assert!(reply["error"].as_str().unwrap().contains("Access denied"));
}

#[test]
fn a_server_that_did_not_come_back_says_why() {
    let desk = Desk::new("absent");
    let device = &desk.device;
    device.run_site("my page");
    device.log_out();
    let site = device.state.path().join("site");
    let (page, elsewhere) = (site.join("index.html"), site.join("old.html"));
    fs::rename(&page, &elsewhere).unwrap();
    device.sayw(&["internal-resume"]).unwrap_err();
    let shown =
        |done: fn(&Value) -> bool| desk.dashboard.wait_for(&desk.token, &device.server, done);
    let server = shown(|server| server["state"] == "stopped");
    assert!(
        server["problem"]
            .as_str()
            .unwrap()
            .contains("no index.html")
    );

    // The user may still decide that it should stay off.
    let stop = format!("/api/servers/{}/stop", device.server);
    assert_eq!(desk.send("POST", &stop, &json!({})).status, 202);
    shown(|server| server["problem"].is_null());
}

#[test]
fn devices_can_be_paired_and_removed_from_their_dashboards() {
    let (laptop, phone) = (Desk::new("laptop"), Desk::new("phone"));
    laptop.device.run_site("on the laptop");
    let known = laptop.ask("/api/devices");
    assert_eq!(known, json!({ "this_device": "laptop", "devices": [] }));
    assert_eq!(laptop.ask("/api/pairing"), json!({ "step": "none" }));

    assert_eq!(laptop.send("POST", "/api/pairing", &json!({})).status, 202);
    let code = laptop.step("offering")["code"].take();
    let using_it = json!({ "code": code });
    assert_eq!(phone.send("POST", "/api/pairing", &using_it).status, 202);
    let shown = phone.step("showing");
    assert_eq!(shown["name"], "laptop");
    assert_eq!(laptop.step("asking")["name"], "phone");

    let type_in = |number: &str| {
        let body = json!({ "number": number });
        laptop.send("POST", "/api/pairing/number", &body)
    };
    // Nothing is counted against someone who presses the button too soon.
    for _ in 0..5 {
        assert_eq!(type_in(" ").status, 422);
    }
    let reply = type_in("no");
    assert_eq!(reply.status, 422);
    let reply = reply.json();
    assert_eq!(reply["field"], "number");
    assert!(
        reply["error"]
            .as_str()
            .unwrap()
            .contains("isn't the number")
    );
    // Only the number counts here.
    assert_eq!(laptop.agree(), 409);
    assert_eq!(laptop.step("asking")["name"], "phone");
    assert_eq!(phone.agree(), 409);
    assert_eq!(type_in(shown["number"].as_str().unwrap()).status, 202);

    // The phone's user has to agree as well, and still sees the number.
    assert_eq!(laptop.step("matched")["name"], "phone");
    let question = phone.step("confirming");
    assert_eq!(question["name"], "laptop");
    assert_eq!(question["number"], shown["number"]);
    assert_eq!(phone.ask("/api/devices")["devices"], json!([]));
    assert_eq!(laptop.agree(), 409);
    assert_eq!(phone.agree(), 202);
    assert_eq!(laptop.step("paired")["name"], "phone");
    assert_eq!(phone.step("paired")["name"], "laptop");
    laptop.stop_pairing();
    phone.stop_pairing();

    laptop.other("connected");
    let other = phone.other("connected");
    assert!(other["delay_ms"].as_f64().unwrap() > 0.0);
    let server = &other["servers"][0];
    assert_eq!(server["name"], laptop.device.server);
    assert_eq!(server["is_running"], true);
    let address = server["address"].as_str().unwrap();
    assert!(address.starts_with(&format!("laptop--{}.localhost:", laptop.device.server)));
    assert!(page(address).unwrap().ends_with("on the laptop"));

    let speed = phone.send("POST", "/api/devices/laptop/speed", &json!({}));
    assert_eq!(speed.status, 200);
    let speed = speed.json();
    for figure in [
        "bytes_per_second",
        "idle_ms",
        "idle_slow_ms",
        "busy_ms",
        "busy_slow_ms",
    ] {
        assert!(speed[figure].as_f64().unwrap() > 0.0, "{figure}");
    }

    let gone = |name: &str| {
        let path = format!("/api/devices/{name}");
        laptop.send("DELETE", &path, &json!({})).status
    };
    assert_eq!(gone("tablet"), 404);
    assert_eq!(gone("phone"), 200);
    assert_eq!(gone("phone"), 404);
    phone.other("forgotten");
    assert!(!page(address).unwrap().contains("on the laptop"));
    assert_eq!(laptop.ask("/api/devices")["devices"], json!([]));
}

/// Two devices that try to pair and don't.
struct Failing {
    laptop: Desk,
    phone: Desk,
}

impl Failing {
    fn new() -> Self {
        let (laptop, phone) = (Desk::new("laptop"), Desk::new("phone"));
        Self { laptop, phone }
    }

    fn start(desk: &Desk, body: &Value) -> Reply {
        desk.send("POST", "/api/pairing", body)
    }

    /// The phone uses the laptop's code. Returns the number that it shows.
    fn introduce(&self) -> Value {
        Self::start(&self.laptop, &json!({}));
        let using_it = json!({ "code": self.laptop.step("offering")["code"] });
        Self::start(&self.phone, &using_it);
        self.laptop.step("asking");
        self.phone.step("showing")["number"].take()
    }

    /// Types a number on the laptop. Returns the status.
    fn type_in(&self, number: &Value) -> u16 {
        let body = json!({ "number": number });
        self.laptop
            .send("POST", "/api/pairing/number", &body)
            .status
    }

    /// Why it didn't work, as a device says it.
    fn problem(desk: &Desk) -> String {
        let problem = desk.step("failed")["problem"].take();
        problem.as_str().unwrap().to_owned()
    }
}

impl Drop for Failing {
    fn drop(&mut self) {
        if !thread::panicking() {
            for desk in [&self.laptop, &self.phone] {
                assert_eq!(desk.ask("/api/devices")["devices"], json!([]));
            }
        }
    }
}

#[test]
fn a_pairing_that_goes_wrong_says_why_and_can_be_tried_again() {
    let pair = Failing::new();
    let (laptop, phone) = (&pair.laptop, &pair.phone);
    let reply = Failing::start(phone, &json!({ "code": "sayw1nonsense" }));
    assert_eq!(reply.status, 422);
    assert_eq!(reply.json()["field"], "code");
    assert_eq!(phone.ask("/api/pairing"), json!({ "step": "none" }));

    // After three wrong numbers the other device is turned away.
    pair.introduce();
    for _ in 0..3 {
        pair.type_in(&json!("12345"));
    }
    assert!(Failing::problem(laptop).contains("Phone isn't paired"));
    assert!(Failing::problem(phone).contains("didn't allow it"));

    // Closing the question is a no as well.
    pair.introduce();
    laptop.stop_pairing();
    assert!(Failing::problem(phone).contains("didn't allow it"));
    assert_eq!(pair.type_in(&json!("0000")), 409);

    // A code that isn't shown any more doesn't work any more.
    Failing::start(laptop, &json!({}));
    let old = json!({ "code": laptop.step("offering")["code"] });
    laptop.stop_pairing();
    Failing::start(phone, &old);
    assert!(Failing::problem(phone).contains("Couldn't reach the other device"));
}

#[test]
fn a_pairing_can_be_stopped_on_either_device() {
    let pair = Failing::new();
    let (laptop, phone) = (&pair.laptop, &pair.phone);
    let ended = "ended too soon";

    // The phone's user stops before anyone has typed the number.
    let number = pair.introduce();
    phone.stop_pairing();
    assert_eq!(pair.type_in(&number), 202);
    assert!(Failing::problem(laptop).contains(ended));

    // Or doesn't agree afterwards.
    let number = pair.introduce();
    pair.type_in(&number);
    phone.step("confirming");
    phone.stop_pairing();
    assert!(Failing::problem(laptop).contains("didn't allow it"));
    assert_eq!(phone.agree(), 409);

    // The laptop's user has typed the number, and then stops after all.
    let number = pair.introduce();
    pair.type_in(&number);
    laptop.step("matched");
    phone.step("confirming");
    laptop.stop_pairing();
    phone.agree();
    assert!(Failing::problem(phone).contains(ended));
}

#[test]
fn nothing_works_without_logging_in() {
    let dashboard = Dashboard::open(&[]);
    dashboard.log_in();
    let site = Site::new("nologin");
    let wrong = "0".repeat(64);
    for (method, path) in [
        ("GET", "/api/state"),
        ("GET", "/api/folders?path=/"),
        ("POST", "/api/servers"),
        ("POST", "/api/servers/a/start"),
        ("POST", "/api/servers/a/stop"),
        ("DELETE", "/api/servers/a"),
        ("GET", "/api/always-on"),
        ("POST", "/api/always-on"),
        ("GET", "/api/devices"),
        ("DELETE", "/api/devices/a"),
        ("POST", "/api/devices/a/speed"),
        ("GET", "/api/pairing"),
        ("POST", "/api/pairing"),
        ("POST", "/api/pairing/number"),
        ("POST", "/api/pairing/agreement"),
        ("DELETE", "/api/pairing"),
        ("GET", "/api/anything-else"),
    ] {
        for token in ["", wrong.as_str(), dashboard.code.as_str()] {
            let request = dashboard.request(method, path).body(&site.wanted());
            let request = if token.is_empty() {
                request
            } else {
                request.token(token)
            };
            assert_eq!(request.send().status, 401, "{method} {path}");
        }
    }
}

#[test]
fn a_link_works_only_once() {
    let dashboard = Dashboard::open(&[]);
    let log_in = |code: &str| {
        let body = json!({ "code": code });
        let reply = dashboard.request("POST", "/api/login").body(&body).send();
        reply.status
    };
    assert_eq!(log_in("guess"), 401);
    assert_eq!(log_in(""), 401);
    assert_eq!(log_in(&dashboard.code), 200);
    assert_eq!(log_in(&dashboard.code), 401);
    assert_ne!(Dashboard::open(&[]).code, dashboard.code);
}

#[test]
fn other_websites_are_refused_even_with_a_stolen_login() {
    let dashboard = Dashboard::open(&[]);
    let token = dashboard.log_in();
    let site = Site::new("forged");
    let own = format!("127.0.0.1:{}", dashboard.port);

    // A website that points its own domain at this device.
    for host in ["evil.example", "evil.example:80", "localhost", ""] {
        for path in ["/", "/app.js", "/api/state"] {
            let request = dashboard.request("GET", path).token(&token).host(host);
            assert_eq!(request.send().status, 421, "{host} {path}");
        }
    }

    // A website that sends requests, including one hosted on this very device.
    for origin in [
        "http://evil.example",
        "http://my-site.localhost:8300",
        "http://127.0.0.1:8300",
        &format!("https://{own}"),
        "null",
    ] {
        for (method, path) in [("POST", "/api/servers"), ("GET", "/api/state")] {
            let request = dashboard.request(method, path).token(&token);
            let reply = request.origin(origin).body(&site.wanted()).send();
            assert_eq!(reply.status, 403, "{origin}");
            assert!(!reply.head.contains("access-control-allow"), "{origin}");
        }
        // What a browser asks before it sends a login along.
        let request = dashboard.request("OPTIONS", "/api/servers").origin(origin);
        let reply = request.send();
        assert_ne!(reply.status, 200, "{origin}");
        assert!(!reply.head.contains("access-control-allow"), "{origin}");
    }
    let mut request = dashboard.request("POST", "/api/servers").token(&token);
    request.origin = None;
    assert_eq!(request.body(&site.wanted()).send().status, 403);
}

/// Some browser extensions change the origin of all requests to this device, for example to
/// reach a program of their own. The page was then blank.
#[test]
fn an_extension_that_changes_origins_neither_blocks_the_page_nor_lets_others_in() {
    let dashboard = Dashboard::open(&[]);
    let changed = "http://127.0.0.1";
    let files = ["/", "/style.css", "/app.js", "/words.js", "/icon.svg"];
    for path in files {
        let request = dashboard.request("GET", path).origin(changed);
        assert_eq!(request.from("same-origin").send().status, 200, "{path}");
        // Old browsers don't say more. The page can then at least say what is wrong.
        let request = dashboard.request("GET", path).origin(changed);
        assert_eq!(request.send().status, 200, "{path}");
    }

    let code = json!({ "code": dashboard.code });
    let log_in = |origin: &str| {
        let request = dashboard.request("POST", "/api/login").origin(origin);
        request.body(&code)
    };
    let own = format!("http://127.0.0.1:{}", dashboard.port);
    // Other websites then have the same origin as the page. The browser knows better.
    for from in ["same-site", "cross-site", "none", "", "anything"] {
        assert_eq!(log_in(changed).from(from).send().status, 403, "{from}");
        assert_eq!(log_in(&own).from(from).send().status, 403, "{from}");
    }
    assert_eq!(log_in(changed).send().status, 403);

    let reply = log_in(changed).from("same-origin").send();
    assert_eq!(reply.status, 200);
    let token = reply.json()["token"].as_str().unwrap().to_owned();
    let state = || {
        let request = dashboard.request("GET", "/api/state").token(&token);
        request.origin(changed)
    };
    assert_eq!(state().from("same-origin").send().status, 200);
    for from in ["same-site", "cross-site", "none"] {
        assert_eq!(state().from(from).send().status, 403, "{from}");
    }
}

#[test]
fn the_page_cannot_be_framed_or_run_foreign_code() {
    let dashboard = Dashboard::open(&[]);
    for path in ["/", "/app.js", "/style.css", "/api/state"] {
        let head = dashboard.request("GET", path).send().head;
        for header in [
            "content-security-policy: default-src 'none'; ",
            "frame-ancestors 'none'",
            "require-trusted-types-for 'script'",
            "x-content-type-options: nosniff",
            "referrer-policy: no-referrer",
            "cross-origin-opener-policy: same-origin",
            "cross-origin-resource-policy: same-origin",
            "cache-control: no-store",
        ] {
            assert!(head.contains(header), "{path} lacks {header}");
        }
        assert!(!head.contains("unsafe"), "{path}");
        assert!(!head.contains("set-cookie"), "{path}");
    }
}

#[test]
fn mistakes_are_explained_next_to_the_field() {
    let dashboard = Dashboard::open(&[]);
    let token = dashboard.log_in();
    let site = Site::new("mistakes");
    let empty = tempfile::tempdir().unwrap();
    let change = |field: &str, value: Value| {
        let mut wanted = site.wanted();
        wanted[field] = value;
        wanted
    };
    let folder = |path: &Path| json!({ "type": "site", "folder": path });
    for (wanted, field, problem) in [
        (change("name", "My Site".into()), "name", "lowercase"),
        (change("ram_bytes", MIB.into()), "ram", "at least 128 MB"),
        (
            change("ram_bytes", (1u64 << 60).into()),
            "ram",
            "can safely give up to",
        ),
        (
            change("what", folder(empty.path())),
            "folder",
            "no index.html",
        ),
        (
            change("what", folder(Path::new("/etc"))),
            "folder",
            "more than a website",
        ),
        (
            change("what", folder(Path::new("my-site"))),
            "folder",
            "full path",
        ),
        (
            change("what", json!({ "type": "app", "image": "--privileged" })),
            "image",
            "isn't an image address",
        ),
    ] {
        let request = dashboard.request("POST", "/api/servers").token(&token);
        let reply = request.body(&wanted).send();
        assert_eq!(reply.status, 422, "{field}");
        let reply = reply.json();
        assert_eq!(reply["field"], field);
        let error = reply["error"].as_str().unwrap();
        assert!(error.contains(problem), "{problem}");
        // Full sentences, unlike in the terminal.
        assert!(!error.starts_with(char::is_lowercase) && error.ends_with('.'));
    }
    for wanted in [json!({}), change("surprise", 1.into())] {
        let request = dashboard.request("POST", "/api/servers").token(&token);
        assert_eq!(request.body(&wanted).send().status, 422);
    }
}

#[test]
fn a_server_that_cannot_start_says_why_until_it_is_dismissed() {
    let dashboard = Dashboard::open(&[]);
    let token = dashboard.log_in();
    let site = Site::new("broken");
    let mut wanted = site.wanted();
    // Fails with or without Podman on the device.
    wanted["what"] = json!({ "type": "app", "image": "localhost/no-such-image", "app_port": 80 });
    let request = dashboard.request("POST", "/api/servers").token(&token);
    assert_eq!(request.body(&wanted).send().status, 202);
    let server = dashboard.wait_for(&token, &site.name, |server| {
        server["state"] == "not_created"
    });
    let problem = server["problem"].as_str().unwrap();
    assert!(problem.ends_with('.'));
    assert_eq!(server["what"]["image"], "localhost/no-such-image");

    let path = format!("/api/servers/{}", site.name);
    let request = dashboard.request("DELETE", &path).token(&token);
    assert_eq!(request.send().status, 202);
    dashboard.wait_for(&token, &site.name, Value::is_null);
}

#[test]
fn folders_can_be_looked_through_without_showing_files() {
    let dashboard = Dashboard::open(&[]);
    let token = dashboard.log_in();
    let outer = tempfile::tempdir().unwrap();
    for folder in ["blog", "Photos", ".hidden", "empty"] {
        fs::create_dir(outer.path().join(folder)).unwrap();
    }
    fs::write(outer.path().join("blog/index.html"), "").unwrap();
    fs::write(outer.path().join("secret.txt"), "").unwrap();
    let look = |path: &str| {
        let path = path.replace('/', "%2F");
        let path = format!("/api/folders?path={path}");
        dashboard.request("GET", &path).token(&token).send()
    };
    let reply = look(outer.path().to_str().unwrap()).json();
    assert_eq!(
        reply["folders"],
        json!([
            { "name": "blog", "has_page": true },
            { "name": "empty", "has_page": false },
            { "name": "Photos", "has_page": false },
        ])
    );
    let problem = reply["problem"].as_str().unwrap();
    assert!(problem.contains("no index.html"));
    assert_eq!(
        reply["parent"],
        outer.path().parent().unwrap().to_str().unwrap()
    );

    let reply = look(outer.path().join("blog").to_str().unwrap()).json();
    assert_eq!(reply["problem"], Value::Null);

    // Without a path it starts in the home folder.
    let home = std::env::home_dir().unwrap();
    assert_eq!(look("").json()["path"], home.to_str().unwrap());
    assert_eq!(look("/no/such/folder").status, 422);
}

#[test]
fn it_closes_by_itself_once_its_page_is_gone() {
    let mut dashboard = Dashboard::open(&["--idle-seconds", "1"]);
    let started = Instant::now();
    while dashboard.program.try_wait().unwrap().is_none() {
        assert!(started.elapsed().as_secs() < 10, "it is still open");
        thread::sleep(Duration::from_millis(50));
    }
    assert!(dashboard.program.wait().unwrap().success());
}

/// Other people with an account on the same device can also reach `127.0.0.1`.
#[test]
#[ignore = "needs Podman"]
fn another_user_of_the_device_gets_no_answer() {
    let dashboard = Dashboard::open(&[]);
    let address = format!("127.0.0.1:{}", dashboard.port);
    assert!(get_as(0, &address).starts_with("HTTP/1.1 200 "));
    assert_eq!(get_as(1000, &address), "");
}
