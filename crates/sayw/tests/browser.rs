//! Uses the dashboard in a real Firefox, like a person would.

#![allow(
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "a failed unwrap or a missing value is a failed test"
)]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

/// With settings of their own, two tests could pick the same port at the same time.
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// Keeps the settings of each test apart from the others and from real ones.
fn settings(test: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(test)
}

fn sayw(settings: &Path, options: &[&str]) -> Command {
    let mut program = Command::new(env!("CARGO_BIN_EXE_sayw"));
    program.args(options).env("XDG_STATE_HOME", settings);
    program
}

/// Firefox without a window, steered through its standard remote control.
struct Browser {
    driver: Child,
    port: u16,
    session: String,
}

impl Browser {
    fn open() -> Self {
        let free = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = free.local_addr().unwrap().port();
        drop(free);
        let mut driver = Command::new("geckodriver");
        driver.args(["--port", &port.to_string()]);
        if let Some(folder) = snap_folder() {
            driver.arg("--profile-root").arg(folder);
        }
        let driver = driver
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let mut browser = Self {
            driver,
            port,
            session: String::new(),
        };
        let started = Instant::now();
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(started.elapsed().as_secs() < 30, "geckodriver didn't start");
            thread::sleep(Duration::from_millis(100));
        }
        let options = json!({ "args": ["-headless"] });
        let options = json!({ "alwaysMatch": { "moz:firefoxOptions": options } });
        let session = browser.send("POST", "/session", &json!({ "capabilities": options }));
        session["sessionId"]
            .as_str()
            .unwrap()
            .clone_into(&mut browser.session);
        browser
    }

    /// Sends a command. Returns the reply's first part and its contents.
    fn try_send(&self, method: &str, path: &str, body: &Value) -> std::io::Result<String> {
        let body = body.to_string();
        let mut stream = TcpStream::connect(("127.0.0.1", self.port))?;
        write!(
            stream,
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\
             Content-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            self.port,
            body.len()
        )?;
        let mut reply = String::new();
        stream.read_to_string(&mut reply)?;
        Ok(reply)
    }

    fn send(&self, method: &str, path: &str, body: &Value) -> Value {
        let reply = self.try_send(method, path, body).unwrap();
        let (head, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("HTTP/1.1 200"), "{method} {path} failed");
        serde_json::from_str::<Value>(body).unwrap()["value"].take()
    }

    fn command(&self, path: &str, body: &Value) -> Value {
        self.send("POST", &format!("/session/{}/{path}", self.session), body)
    }

    fn go_to(&self, address: &str) {
        self.command("url", &json!({ "url": address }));
    }

    /// The value of a script in the page.
    fn ask(&self, script: &str) -> Value {
        let script = format!("return {script};");
        self.command("execute/sync", &json!({ "script": script, "args": [] }))
    }

    /// Finds something by its CSS selector, clicks it and perhaps types.
    fn click(&self, selector: &str, text: &str) {
        let wanted = json!({ "using": "css selector", "value": selector });
        let found = self.command("element", &wanted);
        let id = found.as_object().unwrap().values().next().unwrap();
        let id = id.as_str().unwrap();
        self.command(&format!("element/{id}/click"), &json!({}));
        if !text.is_empty() {
            self.command(&format!("element/{id}/value"), &json!({ "text": text }));
        }
    }

    fn wait_until(&self, condition: &str) {
        let started = Instant::now();
        while self.ask(condition) != true {
            assert!(started.elapsed().as_secs() < 20, "never true: {condition}");
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Waits until the page has this text.
    fn wait_for(&self, text: &str) {
        self.wait_until(&format!(
            "document.body.innerText.includes({})",
            json!(text)
        ));
    }

    /// Waits until the page shows a problem to people who can see it.
    fn wait_for_problem(&self, text: &str) {
        self.wait_until(&format!(
            "{PROBLEMS}.some((text) => text.includes({}))",
            json!(text)
        ));
    }
}

/// What the page says is wrong, without what only screen readers get.
const PROBLEMS: &str = "[...document.querySelectorAll('.problem')]\
                        .filter((problem) => problem.checkVisibility())\
                        .map((problem) => problem.innerText)";

impl Drop for Browser {
    fn drop(&mut self) {
        // This closes Firefox.
        let session = format!("/session/{}", self.session);
        self.try_send("DELETE", &session, &json!({})).ok();
        let kill = format!("kill {}", self.driver.id());
        // A snap may accept signals only from inside.
        let shell = if snap_folder().is_some() {
            Command::new("snap")
                .args(["run", "--shell", "firefox.geckodriver", "-c", &kill])
                .status()
        } else {
            Command::new("sh").args(["-c", &kill]).status()
        };
        if shell.is_ok_and(|status| status.success()) {
            self.driver.wait().ok();
        }
    }
}

/// The one folder that Firefox from a snap can use, if it is a snap.
fn snap_folder() -> Option<PathBuf> {
    let folder = std::env::home_dir()?.join("snap/firefox/common");
    folder.is_dir().then_some(folder)
}

/// A server that is removed again even if the test fails.
struct Server {
    name: String,
    settings: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        sayw(&self.settings, &["remove", &self.name]).output().ok();
    }
}

struct Dashboard(Child);

impl Drop for Dashboard {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

fn open_dashboard(settings: &Path) -> (Dashboard, String) {
    let mut program = sayw(settings, &["open", "--no-browser"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let link = BufReader::new(program.stdout.take().unwrap())
        .lines()
        .map_while(Result::ok)
        .find_map(|line| Some(line.trim().to_owned()).filter(|line| line.starts_with("http")))
        .unwrap();
    (Dashboard(program), link)
}

#[test]
#[ignore = "needs Firefox and geckodriver"]
fn a_person_can_publish_a_website_without_the_terminal() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let outer = tempfile::tempdir().unwrap();
    // A name that would do harm if the page ever treated it as HTML.
    let around = outer
        .path()
        .join("A folder with a longer name than fits on any phone");
    let folder = around.join("Photos <img src=x onerror=alert(1)>");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("index.html"), "<title>Mine</title><p>Hello").unwrap();
    let server = format!("photos-img-src-x-onerror-aler-{}", std::process::id() % 10);

    let settings = settings("publish");
    let _server = Server {
        name: server.clone(),
        settings: settings.clone(),
    };
    let (_dashboard, link) = open_dashboard(&settings);
    let browser = Browser::open();
    browser.go_to(&link);
    browser.wait_for("This device keeps");
    // The link's secret is gone from the address, and no cookie took its place.
    assert_eq!(browser.ask("location.hash + document.cookie"), "");

    // Choose the folder in the chooser, starting from the one around it.
    browser.click("#folder", around.to_str().unwrap());
    browser.click("#browse", "");
    browser.wait_for("Has a page");
    browser.click("#inside button", "");
    browser.wait_for("This folder has a page, so you can use it.");
    browser.click("#use", "");
    assert_eq!(
        browser.ask("document.getElementById('name').value"),
        "photos-img-src-x-onerror-alert-1"
    );
    browser.ask("document.getElementById('name').value = ''");
    browser.click("#name", &server);

    // Give it 64 MB more than the least, then start.
    browser.click("#more", "");
    browser.wait_for(&format!("Give {server} 192 MB."));
    browser.click("#start", "");
    browser.wait_for(&format!("{server} is running."));
    let address = browser.ask("document.querySelector('.open').href");
    let address = address.as_str().unwrap();
    assert!(address.starts_with(&format!("http://{server}.localhost:")));

    // The website opens, and can't do anything to the dashboard.
    let page = link.split('#').next().unwrap();
    browser.go_to(address);
    browser.wait_for("Hello");
    for (path, options) in [
        ("api/state".to_owned(), "{}"),
        // Without asking for permission first, which some requests don't need.
        (
            format!("api/servers/{server}/stop"),
            "{ method: 'POST', mode: 'no-cors' }",
        ),
    ] {
        let script =
            format!("fetch('{page}{path}', {options}).then(() => 'reached', () => 'blocked')");
        assert_eq!(browser.ask(&script), "blocked", "{path}");
    }

    // Back in the same tab the login still works, and the website still runs.
    browser.go_to(page);
    browser.wait_for(&format!("{server} is running."));

    // On a phone nothing sticks out, however long the folder's path is.
    browser.command("window/rect", &json!({ "width": 450, "height": 900 }));
    browser.wait_until("innerWidth < 600");
    assert_eq!(
        browser.ask("document.documentElement.scrollWidth - document.documentElement.clientWidth"),
        0
    );
    browser.command("window/maximize", &json!({}));

    // Switch it off, and start it again with more.
    browser.click(".rocker", "");
    browser.wait_for("Off. It can use up to 192 MB");
    browser.click(".change", "");
    browser.click("#more", "");
    browser.wait_for(&format!("Give {server} 256 MB."));
    let legend = browser.ask("document.getElementById('legend').innerText");
    assert!(
        legend
            .as_str()
            .unwrap()
            .contains(&format!("{server} 256 MB"))
    );
    browser.click("#start-again", "");
    browser.wait_for(&format!("{server} is running."));
    browser.wait_for("of 256 MB");

    browser.click(".remove", "");
    browser.wait_for(&format!("Remove {server}?"));
    browser.click("#confirm-yes", "");
    browser.wait_for("Give your server");
    assert!(folder.join("index.html").exists());

    // Someone who only knows the address gets nothing.
    browser.ask("sessionStorage.clear()");
    browser.go_to(&format!("{page}?again"));
    browser.wait_for("This page is locked.");
    // Another link in the same tab changes only the end of the address. The page
    // still notices, and takes the code off again.
    browser.go_to(&format!("{page}#another-code"));
    browser.wait_until("location.href.endsWith('/')");
    browser.go_to(&format!("{page}#and-another"));
    browser.wait_until("location.href.endsWith('/')");
}

#[test]
#[ignore = "needs Firefox and geckodriver"]
fn problems_are_shown_and_go_away_again() {
    let _turn = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let settings = settings("problems");
    let store = settings.join("sayw/servers");
    let broken = store.join("broken.json");
    fs::create_dir_all(&store).unwrap();
    fs::write(&broken, "{").unwrap();
    let (dashboard, link) = open_dashboard(&settings);
    let browser = Browser::open();
    browser.go_to(&link);
    browser.wait_for("are damaged");
    fs::remove_file(&broken).unwrap();
    browser.wait_for("Give your server 128 MB.");
    assert_eq!(
        browser.ask("document.getElementById('notice').hidden"),
        true
    );

    // A server is removed elsewhere while the page asks whether to remove it.
    let site = tempfile::tempdir().unwrap();
    fs::write(site.path().join("index.html"), "Hello").unwrap();
    let server = Server {
        name: format!("gone-{}", std::process::id()),
        settings: settings.clone(),
    };
    let name = server.name.as_str();
    let folder = site.path().to_str().unwrap();
    let run = sayw(&settings, &["run", name, folder, "--ram", "128MB"]).output();
    assert!(run.unwrap().status.success());
    browser.wait_until("Boolean(document.querySelector('.remove'))");
    browser.click(".remove", "");
    browser.wait_for(&format!("Remove {name}?"));
    let remove = sayw(&settings, &["remove", name]).output();
    assert!(remove.unwrap().status.success());
    browser.wait_until("!document.querySelector('.remove')");
    browser.click("#confirm-yes", "");
    browser.wait_for_problem(&format!("There is no server called {name}."));

    // A device can't be made to run out of RAM safely, so the page gets a changed
    // reply instead.
    browser.ask(
        "(window.real = window.fetch, window.fetch = async (...given) => {
            const reply = await window.real(...given);
            const state = await reply.json();
            const device = { ...state.device, can_host: false, ram_budget: null, problem: 'Too full.' };
            return new Response(JSON.stringify({ ...state, device }), reply);
        }, 0)",
    );
    browser.wait_for_problem("Too full.");
    assert_eq!(
        browser.ask("document.getElementById('start').disabled"),
        true
    );
    browser.ask("(window.fetch = window.real, 0)");
    browser.wait_until(&format!(
        "!{PROBLEMS}.some((text) => text.includes('Too full.'))"
    ));
    browser.wait_until("!document.getElementById('start').disabled");

    drop(dashboard);
    browser.wait_for("The dashboard is closed.");
}
