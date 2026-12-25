//! Runs `sayw` like the app on a phone does, without systemd. All of this also works on Linux.

#![allow(
    clippy::arithmetic_side_effects,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "a panic is a failed test"
)]

use std::{
    env,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use qrcodegen::{QrCode, QrCodeEcc};
use serde_json::{Value, json};
use tempfile::TempDir;

/// The least that a website can have.
const RAM_BYTES: u64 = 128 << 20;

/// The address of the first website, if it is called `my-site`.
const MY_SITE: &str = "my-site.localhost:8300";

/// The program. The app on a phone brings it along, next to these tests.
fn sayw() -> PathBuf {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_sayw"));
    if built.exists() {
        built
    } else {
        env::current_exe().unwrap().with_file_name("libsayw.so")
    }
}

/// Waits until there is something, which has to happen soon.
#[track_caller]
fn eventually<T>(what: impl Fn() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(started.elapsed().as_secs() < 30, "it takes too long");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Waits until this is so, which has to happen soon.
#[track_caller]
fn until(what: impl Fn() -> bool) {
    eventually(|| what().then_some(()));
}

/// Asks a website for its home page. It has this address, and lets visitors in at this file.
fn get(door: &Path, address: &str) -> io::Result<String> {
    let mut visitor = UnixStream::connect(door)?;
    let header = format!("Host: {address}\r\nConnection: close");
    write!(visitor, "GET / HTTP/1.1\r\n{header}\r\n\r\n")?;
    let mut reply = String::new();
    visitor.read_to_string(&mut reply)?;
    Ok(reply)
}

/// A website that runs until this is dropped.
struct Site {
    folder: TempDir,
    program: Child,
}

impl Site {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let site = folder.path().join("site");
        fs::create_dir(&site).unwrap();
        fs::write(site.join("index.html"), "<h1>Home</h1>").unwrap();
        let mut door = OsString::from("--door=");
        door.push(folder.path().join("8300"));
        let program = Command::new(sayw())
            .args(["internal-phone-site", "--name=my-site"])
            .arg("--ram-bytes=134217728")
            .arg(door)
            .arg("--")
            .arg(site)
            .stdin(Stdio::piped())
            .spawn();
        let program = program.unwrap();
        Self { folder, program }
    }

    fn door(&self) -> PathBuf {
        self.folder.path().join("8300")
    }

    /// What the kernel says about the program.
    fn read(&self, file: &str) -> String {
        fs::read_to_string(format!("/proc/{}/{file}", self.program.id())).unwrap()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.program.kill().ok();
        self.program.wait().ok();
    }
}

#[test]
fn a_website_lets_visitors_in_at_a_file_and_ends_with_its_input() {
    let mut site = Site::new();
    let page = eventually(|| get(&site.door(), MY_SITE).ok());
    assert!(page.starts_with("HTTP/1.1 200 "));
    assert!(page.ends_with("<h1>Home</h1>"));
    drop(site.program.stdin.take());
    let started = Instant::now();
    while site.program.try_wait().unwrap().is_none() {
        assert!(started.elapsed().as_secs() < 10, "it goes on");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Nobody else limits it on a phone.
#[test]
fn a_website_limits_itself_before_it_lets_visitors_in() {
    let site = Site::new();
    eventually(|| get(&site.door(), MY_SITE).ok());
    let limits = site.read("limits");
    let limit = |name: &str| -> [Option<u64>; 2] {
        let line = limits.lines().find_map(|line| line.strip_prefix(name));
        let mut numbers = line.unwrap().split_whitespace();
        [(); 2].map(|()| numbers.next().unwrap().parse().ok())
    };
    // The kernel's own part for its visitors is left out.
    let [now, at_most] = limit("Max data size");
    assert_eq!(now, at_most);
    let ram = now.unwrap() >> 20;
    assert!((64..=96).contains(&ram), "{ram} MB");
    assert_eq!(limit("Max file size"), [Some(1 << 20); 2]);
    let status = site.read("status");
    assert!(status.contains("Seccomp:\t2"), "{status}");
    // Kernels before 4.10 don't tell.
    let is_told = status.contains("NoNewPrivs:");
    assert!(!is_told || status.contains("NoNewPrivs:\t1"), "{status}");
    // It can neither connect to anything nor change files. Kernels before 5.9 don't tell.
    let filters = |status: &str| -> Option<u32> {
        let mut lines = status.lines();
        let count = lines.find_map(|line| line.strip_prefix("Seccomp_filters:"))?;
        count.trim().parse().ok()
    };
    let own = filters(&fs::read_to_string("/proc/self/status").unwrap());
    let expected = own.map(|own| own.saturating_add(2));
    assert_eq!(filters(&status), expected);
    // Other apps on the phone come first.
    let how_far_back = |stat: &str| -> i32 {
        let (_, after_name) = stat.rsplit_once(") ").unwrap();
        after_name.split(' ').nth(16).unwrap().parse().unwrap()
    };
    let own = how_far_back(&fs::read_to_string("/proc/self/stat").unwrap());
    assert_eq!(
        how_far_back(&site.read("stat")),
        own.saturating_add(10).min(19)
    );
}

/// Says something to a program: a length, then JSON.
fn say(program: &mut UnixStream, message: &Value) {
    let text = message.to_string();
    let length = u16::try_from(text.len()).unwrap();
    program.write_all(&length.to_be_bytes()).unwrap();
    program.write_all(text.as_bytes()).unwrap();
}

/// Hears what a program says, or `None` if it says nothing more.
fn hear(program: &mut UnixStream) -> Option<Value> {
    let mut length = [0; 2];
    program.read_exact(&mut length).ok()?;
    let mut text = vec![0; u16::from_be_bytes(length).into()];
    program.read_exact(&mut text).unwrap();
    Some(serde_json::from_slice(&text).unwrap())
}

/// Everything that it still says.
fn rest(program: &mut UnixStream) -> Vec<Value> {
    std::iter::from_fn(|| hear(program)).collect()
}

/// The program behind an app, which runs until this is dropped.
struct Behind(Child);

impl Behind {
    /// Starts it like the app does. `folder` holds what the app has saved.
    fn start(folder: &Path, name: &str) -> Self {
        let program = Command::new(sayw())
            .args(["internal-phone", "--name", name, "--"])
            .arg(folder.join("sayw"))
            .env("SAYW_ONLY_THIS_DEVICE", "1")
            .stdin(Stdio::piped())
            .spawn();
        Self(program.unwrap())
    }

    /// Waits until it ends by itself, which has to happen soon.
    fn ends(mut self) {
        drop(self.0.stdin.take());
        let started = Instant::now();
        let end = loop {
            if let Some(end) = self.0.try_wait().unwrap() {
                break end;
            }
            assert!(started.elapsed().as_secs() < 10, "it goes on");
            thread::sleep(Duration::from_millis(20));
        };
        assert!(end.success(), "{end}");
    }
}

impl Drop for Behind {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

/// What the app shows, and does for its user.
struct App {
    folder: TempDir,
}

impl App {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        Self { folder }
    }

    fn start(&self, name: &str) -> Behind {
        Behind::start(self.folder.path(), name)
    }

    /// A file where one of the programs lets others in.
    fn door(&self, name: &str) -> PathBuf {
        self.folder.path().join("sayw/run").join(name)
    }

    /// Asks the program something, and returns the connection to it.
    fn begin(&self, request: &Value) -> UnixStream {
        let mut program = eventually(|| UnixStream::connect(self.door("app")).ok());
        say(&mut program, request);
        program
    }

    /// Asks the program something, and returns all parts of the answer.
    fn ask(&self, request: &Value) -> Vec<Value> {
        rest(&mut self.begin(request))
    }

    /// Asks for something that has to work, and returns the answer without its end.
    fn get(&self, request: &Value) -> Vec<Value> {
        let mut parts = self.ask(request);
        assert_eq!(parts.pop(), Some(json!("Done")), "after {parts:?}");
        parts
    }

    /// Asks for something that can't work, and returns the reason.
    fn problem(&self, request: &Value) -> String {
        let last = self.ask(request).pop().unwrap();
        last["Problem"]["text"].as_str().unwrap().to_owned()
    }

    fn battery(&self, tenths_of_degree: i32) {
        let battery = json!({
            "percent": 80, "is_plugged_in": true, "tenths_of_degree": tenths_of_degree
        });
        assert_eq!(self.get(&json!({ "Battery": battery })), [json!(null); 0]);
    }

    /// Creates a website with this home page.
    fn host(&self, name: &str, page: &str) {
        let done = self.run_site(name, page);
        assert_eq!(done["Done"]["Started"]["name"], name, "{done}");
    }

    /// Tries that, and returns the last part of the answer.
    fn run_site(&self, name: &str, page: &str) -> Value {
        let size = json!({ "files": 1, "bytes": page.len() });
        let order = json!({ "name": name, "ram_bytes": RAM_BYTES, "size": size });
        let mut program = self.begin(&json!({ "Order": { "RunSite": order } }));
        let first = hear(&mut program).unwrap();
        if first != json!("SendFiles") {
            return first;
        }
        let header = json!({ "path": "index.html", "bytes": page.len() });
        say(&mut program, &header);
        program.write_all(page.as_bytes()).unwrap();
        rest(&mut program).pop().unwrap()
    }

    /// The phone, and its servers.
    fn state(&self) -> (Value, Vec<Value>) {
        let mut parts = self.get(&json!("State")).into_iter();
        let phone = parts.next().unwrap()["Phone"].clone();
        (phone, parts.map(|part| part["Server"].clone()).collect())
    }

    /// What a server is doing, and why it isn't running if it should.
    fn server(&self, name: &str) -> (String, Value) {
        let (_, servers) = self.state();
        let server = servers.iter().find(|server| server["name"] == name);
        let server = server.unwrap();
        let condition = server["condition"].as_str().unwrap();
        (condition.to_owned(), server["reason"].clone())
    }

    /// The home page of a server, if it is there.
    fn page(&self, name: &str) -> Option<String> {
        let (_, servers) = self.state();
        let server = servers.iter().find(|server| server["name"] == name)?;
        let address = server["address"].as_str()?;
        let (_, port) = address.rsplit_once(':')?;
        let reply = get(&self.door(port), address).ok()?;
        let (_, page) = reply.split_once("\r\n\r\n")?;
        Some(page.to_owned())
    }

    /// How far the pairing is.
    fn step(&self) -> Value {
        self.get(&json!("Pairing")).pop().unwrap()["Pairing"].clone()
    }

    /// Whether this device is connected.
    fn is_connected(&self, name: &str) -> bool {
        let devices = self.get(&json!("Devices"));
        let is_there =
            |part: &Value| part["Device"]["name"] == name && part["Device"]["state"] == "Connected";
        devices.iter().any(is_there)
    }
}

const COOL: i32 = 300;
const HOT: i32 = 450;
const TOO_HOT: &str = "the battery is too hot. Servers start again below 40 °C";

#[test]
fn servers_on_a_phone_pause_while_the_battery_is_too_hot() {
    let app = App::new();
    let _behind = app.start("Test phone");
    let (phone, servers) = app.state();
    assert_eq!(phone["name"], "test-phone");
    assert_eq!(phone["scan"]["kind"], "phone");
    assert_eq!(phone["scan"]["can_host"], true, "{phone}");
    assert_eq!(phone["pause"], "The state of the battery isn't known yet.");
    assert_eq!(servers, [json!(null); 0]);
    let refused = app.run_site("on", "Home");
    let expected = "couldn't start on: the state of the battery isn't known yet";
    assert_eq!(refused["Problem"]["text"], expected);

    app.battery(COOL);
    for name in ["off", "on"] {
        app.host(name, &format!("Home of {name}"));
    }
    assert_eq!(app.page("on").as_deref(), Some("Home of on"));
    assert_eq!(app.server("on"), ("Running".to_owned(), Value::Null));
    let stop = json!({ "Order": { "Stop": { "name": "off" } } });
    assert_eq!(app.ask(&stop), [json!({ "Done": "Ok" })]);

    app.battery(HOT);
    assert_eq!(app.page("on"), None);
    assert_eq!(app.server("on"), ("Paused".to_owned(), json!(TOO_HOT)));
    assert_eq!(app.server("off"), ("Stopped".to_owned(), Value::Null));
    let start = json!({ "Order": { "Start": { "name": "on", "ram_bytes": null } } });
    assert_eq!(app.problem(&start), format!("couldn't start on: {TOO_HOT}"));
    app.battery(410);
    assert_eq!(app.server("on").0, "Paused");

    app.battery(390);
    until(|| app.page("on").is_some());
    assert_eq!(app.state().0["pause"], Value::Null);
    // It came first, so it would be running by now.
    assert_eq!(app.server("off").0, "Stopped");

    let remove = |may_delete: bool| {
        let remove = json!({ "name": "on", "may_delete": may_delete });
        app.ask(&json!({ "Order": { "Remove": remove } }))
    };
    assert_eq!(remove(false), [json!({ "HoldsFiles": "uploaded" })]);
    assert_eq!(remove(true)[0]["Done"]["Removed"]["name"], "on");
    assert_eq!(app.state().1.len(), 1);
}

/// The app asks before it sends anything, so that there is only one such rule.
#[test]
fn an_app_learns_which_files_visitors_may_see() {
    let app = App::new();
    let _behind = app.start("Test phone");
    let files = [
        ("index.html", true),
        ("css/style.css", true),
        (".well-known/security.txt", true),
        (".env", false),
        ("css/.git", false),
        ("id_rsa", false),
        ("../index.html", false),
        ("", false),
    ];
    let request = json!({ "Publishable": files.map(|(path, _)| path) });
    let expected = json!({ "Publishable": files.map(|(_, may_be_seen)| may_be_seen) });
    assert_eq!(app.get(&request), [expected]);
}

/// The camera sees a code on the screen of a computer.
#[test]
fn an_app_finds_a_pairing_code_in_a_picture() {
    const POINTS: i32 = 5;
    let app = App::new();
    let _behind = app.start("Test phone");
    let find = |width: usize, height: usize, picture: &[u8]| {
        let request = json!({ "FindCode": { "width": width, "height": height } });
        let mut program = app.begin(&request);
        // It may have refused it already.
        program.write_all(picture).ok();
        rest(&mut program)
    };
    app.get(&json!({ "Pair": { "code": null } }));
    let code = eventually(|| app.step()["code"].as_str().map(str::to_owned));
    let drawing = QrCode::encode_text(&code.to_ascii_uppercase(), QrCodeEcc::Low).unwrap();
    let side = (drawing.size() + 8) * POINTS;
    let points = (0..side).flat_map(|row| (0..side).map(move |column| (column, row)));
    let is_dark = |(column, row)| drawing.get_module(column / POINTS - 4, row / POINTS - 4);
    let picture: Vec<u8> = points.map(|p| if is_dark(p) { 30 } else { 220 }).collect();
    let side = usize::try_from(side).unwrap();
    let answer = find(side, side, &picture);
    let found = answer[0]["Code"].as_str().unwrap();
    assert_eq!(found.to_ascii_lowercase(), code);
    assert_eq!(answer[1..], [json!("Done")]);

    let nothing = [json!({ "Code": null }), json!("Done")];
    assert_eq!(find(640, 480, &vec![128; 640 * 480]), nothing);
    let problem = "This picture is too large.";
    let refused = [json!({ "Problem": { "text": problem } })];
    assert_eq!(find(1 << 16, 1 << 16, &[]), refused);
    assert_eq!(find(1 << 12, (1 << 10) + 1, &[]), refused);
}

/// Android may end the app at any time, with or without notice.
#[test]
fn servers_on_a_phone_come_back_together_with_the_app() {
    let app = App::new();
    let behind = app.start("First name");
    app.battery(COOL);
    app.host("my-site", "Home");
    let door = app.door("8300");
    let is_open = || get(&door, MY_SITE).is_ok();
    assert!(is_open());

    // The next one waits, and disturbs nothing.
    let next = app.start("Other name");
    thread::sleep(Duration::from_millis(300));
    assert!(is_open());
    behind.ends();
    until(|| app.state().0["pause"] != Value::Null);
    assert!(!is_open());
    app.battery(COOL);
    until(is_open);
    assert_eq!(app.page("my-site").as_deref(), Some("Home"));
    assert_eq!(app.state().0["name"], "first-name");

    // This kills it. The website notices that by itself.
    drop(next);
    until(|| !is_open());
    let _behind = app.start("First name");
    app.battery(COOL);
    until(is_open);
}

/// Connects to what takes orders on a device, by way of the program that keeps `app` connected
/// to it. Returns the reason if that isn't possible.
fn manage(app: &App, device: &str) -> Result<UnixStream, Value> {
    let mut link = UnixStream::connect(app.door("link")).unwrap();
    say(&mut link, &json!({ "Manage": device }));
    match hear(&mut link).unwrap() {
        Value::String(done) if done == "Done" => Ok(link),
        other => Err(other["NotManaged"].clone()),
    }
}

#[test]
fn a_phone_pairs_step_by_step_and_obeys_only_who_may_manage_it() {
    let [phone, other] = [App::new(), App::new()];
    let _behind = [phone.start("Phone"), other.start("Other")];
    assert_eq!(phone.step(), json!({ "step": "none" }));
    let wrong = json!({ "Pair": { "code": "sayw1nonsense" } });
    assert_ne!(other.problem(&wrong), "");
    let not_asked = "No device is waiting for this any more.";
    assert_eq!(phone.problem(&json!("Agree")), not_asked);

    phone.get(&json!({ "Pair": { "code": null } }));
    let code = eventually(|| phone.step()["code"].as_str().map(str::to_owned));
    other.get(&json!({ "Pair": { "code": code } }));
    until(|| phone.step()["step"] == "asking");
    assert_eq!(phone.step()["name"], "other");
    let mistyped = phone.problem(&json!({ "TypeNumber": "none" }));
    let expected = "That isn't the number that the other device shows.";
    assert_eq!(mistyped, expected);
    let number = eventually(|| other.step()["number"].as_str().map(str::to_owned));
    phone.get(&json!({ "TypeNumber": number }));
    until(|| other.step()["step"] == "confirming");
    other.get(&json!("Agree"));
    for (app, name) in [(&phone, "other"), (&other, "phone")] {
        until(|| app.step() == json!({ "step": "paired", "name": name }));
        until(|| app.is_connected(name));
        app.get(&json!("EndPairing"));
        assert_eq!(app.step()["step"], "none");
        app.get(&json!("NetworkChanged"));
    }

    let is_refused = || manage(&other, "phone").is_err_and(|reason| reason == "NotAllowed");
    assert!(is_refused());
    phone.get(&json!({ "LetManage": { "device": "other", "may": true } }));
    let mut order = eventually(|| manage(&other, "phone").ok());
    phone.battery(COOL);
    phone.host("my-site", "Home");
    say(&mut order, &json!("List"));
    let answer = rest(&mut order);
    assert_eq!(answer[0]["Row"]["name"], "my-site");
    assert_eq!(answer[1..], [json!({ "Done": "Ok" })]);
    // It takes one order after the other, for as long as that is allowed.
    for _ in 0..6 {
        let mut order = eventually(|| manage(&other, "phone").ok());
        say(&mut order, &json!({ "Scan": { "json": false } }));
        let answer = rest(&mut order).pop().unwrap();
        let text = answer["Done"]["Text"].as_str().unwrap().to_owned();
        assert!(text.contains("(phone)"), "{text}");
    }
    // Whoever manages it learns why its servers aren't there.
    phone.battery(HOT);
    let mut order = eventually(|| manage(&other, "phone").ok());
    say(&mut order, &json!("List"));
    let answer = rest(&mut order);
    assert_eq!(answer[0]["Row"]["condition"], "Paused");
    assert_eq!(answer[0]["Row"]["reason"], TOO_HOT);

    // This ends the connection. The phone only says no once there is a new one.
    phone.get(&json!({ "LetManage": { "device": "other", "may": false } }));
    until(is_refused);

    phone.get(&json!({ "Unpair": { "device": "other" } }));
    assert_eq!(phone.get(&json!("Devices")), [json!(null); 0]);
    let forgotten = || other.get(&json!("Devices"))[0]["Device"]["state"] == "Forgotten";
    until(forgotten);
}
