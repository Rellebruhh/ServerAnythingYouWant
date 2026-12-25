//! Runs real websites with the `sayw` program. Needs a systemd user session.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use sayw_core::files;
use tempfile::TempDir;
use tokio::{
    io::AsyncWriteExt,
    net::TcpSocket,
    time::{sleep, timeout},
};

/// Shared, so that servers starting at the same time wait for each other.
const SETTINGS: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/websites");

/// A user with one website folder.
struct User {
    settings: PathBuf,
    _outer: TempDir,
    site: PathBuf,
    server: String,
}

impl User {
    fn new(server: &str) -> Self {
        let outer = tempfile::tempdir().unwrap();
        // Characters that mean something to shells and to systemd.
        let site = outer.path().join("--my 100%h $HOME; \"site\"");
        fs::create_dir(&site).unwrap();
        fs::write(site.join("index.html"), "<h1>My site</h1>").unwrap();
        fs::write(site.join(".env"), "PRIVATE").unwrap();
        Self {
            settings: SETTINGS.into(),
            _outer: outer,
            site,
            server: format!("test-{server}-{}", std::process::id()),
        }
    }

    /// Runs a command. Returns what it printed, as success or failure.
    fn sayw(&self, args: &[&str]) -> Result<String, String> {
        let output = Command::new(env!("CARGO_BIN_EXE_sayw"))
            .args(args)
            .env("XDG_STATE_HOME", &self.settings)
            .output()
            .unwrap();
        let text = |bytes| String::from_utf8(bytes).unwrap();
        if output.status.success() {
            Ok(text(output.stdout))
        } else {
            Err(text(output.stderr))
        }
    }

    fn folder(&self) -> &str {
        self.site.to_str().unwrap()
    }

    /// The row about this user's server.
    fn listed(&self) -> String {
        let list = self.sayw(&["list"]).unwrap();
        list.lines()
            .find(|line| line.starts_with(&self.server))
            .unwrap_or_default()
            .to_owned()
    }
}

impl Drop for User {
    fn drop(&mut self) {
        self.sayw(&["remove", &self.server]).ok();
    }
}

fn address(text: &str) -> &str {
    let (_, rest) = text.split_once("http://").unwrap();
    rest.split_whitespace().next().unwrap()
}

fn get(address: &str, path: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address)?;
    write!(
        stream,
        "GET {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}

#[test]
fn a_website_can_be_run_listed_stopped_started_and_removed() {
    let user = User::new("site");
    let name = user.server.as_str();
    let text = user
        .sayw(&["run", name, user.folder(), "--ram", "128MB"])
        .unwrap();
    let address = address(&text).to_owned();
    assert!(address.starts_with(&format!("{name}.localhost:")), "{text}");
    assert!(get(&address, "/").unwrap().ends_with("<h1>My site</h1>"));
    assert!(!get(&address, "/.env").unwrap().contains("PRIVATE"));
    let row = user.listed();
    assert!(
        row.contains("running") && row.contains("of 128 MB") && row.contains(&address),
        "{row}"
    );

    let error = user
        .sayw(&["run", name, user.folder(), "--ram", "128MB"])
        .unwrap_err();
    assert!(error.contains("already a server called"), "{error}");
    let error = user.sayw(&["start", name]).unwrap_err();
    assert!(error.contains("already running"), "{error}");

    user.sayw(&["stop", name]).unwrap();
    assert!(get(&address, "/").is_err());
    assert!(user.listed().contains("stopped"), "{}", user.listed());

    let text = user.sayw(&["start", name]).unwrap();
    assert!(text.contains(&address), "{text}");
    assert!(get(&address, "/").is_ok());

    // Removing a running server stops it, and leaves the website alone.
    user.sayw(&["remove", name]).unwrap();
    assert!(get(&address, "/").is_err());
    assert_eq!(user.listed(), "");
    assert!(user.site.join("index.html").exists());
    let error = user.sayw(&["stop", name]).unwrap_err();
    assert!(error.contains("no server called"), "{error}");
}

/// Whatever visitors don't take stays in the site's RAM.
#[tokio::test]
async fn a_crowd_that_takes_nothing_cannot_bring_a_website_down() {
    let user = User::new("crowd");
    let name = user.server.as_str();
    // They take no space on the disk.
    for (file, size) in [("film.mp4", 1 << 30), ("photo.jpg", 40 << 10)] {
        let file = fs::File::create(user.site.join(file)).unwrap();
        file.set_len(size).unwrap();
    }
    let text = user
        .sayw(&["run", name, user.folder(), "--ram", "128MB"])
        .unwrap();
    let address = address(&text);
    let mut doors = address.to_socket_addrs().unwrap();
    let door = doors.find(SocketAddr::is_ipv4).unwrap();
    let send = async |most: usize, request: &str| {
        let (mut crowd, mut refusals) = (Vec::new(), 0);
        while crowd.len() < most && refusals < 4 {
            let visitor = TcpSocket::new_v4().unwrap();
            // Their own network layer takes next to nothing either.
            visitor.set_recv_buffer_size(2048).unwrap();
            let arrival = timeout(Duration::from_millis(500), visitor.connect(door));
            let Ok(visitor) = arrival.await else {
                // The queue is full, maybe only for a moment.
                refusals += 1;
                continue;
            };
            refusals = 0;
            let mut visitor = visitor.unwrap();
            let request = format!("GET {request}\r\nHost: {address}\r\n\r\n");
            visitor.write_all(request.as_bytes()).await.unwrap();
            crowd.push(visitor);
        }
        crowd
    };

    let crowd = send(250, "/film.mp4 HTTP/1.1").await;
    sleep(Duration::from_secs(3)).await;
    assert!(user.listed().contains("running"), "{}", user.listed());
    assert!(get(address, "/").unwrap().ends_with("<h1>My site</h1>"));
    drop(crowd);

    // The site itself has nothing left to send to these, but the kernel has.
    let crowd = send(900, "/photo.jpg HTTP/1.1\r\nConnection: close").await;
    assert!(crowd.len() < 900, "everyone gets in, however many come");
    assert!(user.listed().contains("running"), "{}", user.listed());
    drop(crowd);
    assert!(get(address, "/").unwrap().ends_with("<h1>My site</h1>"));
}

#[test]
fn a_stopped_server_can_get_another_amount_of_ram() {
    let user = User::new("more");
    let name = user.server.as_str();
    user.sayw(&["run", name, user.folder(), "--ram", "128MB"])
        .unwrap();
    user.sayw(&["stop", name]).unwrap();

    let error = user.sayw(&["start", name, "--ram", "9000GB"]).unwrap_err();
    assert!(error.contains("can safely give up to"), "{error}");
    assert!(user.listed().contains("128 MB"), "{}", user.listed());

    user.sayw(&["start", name, "--ram", "192MB"]).unwrap();
    assert!(user.listed().contains("of 192 MB"), "{}", user.listed());
    user.sayw(&["stop", name]).unwrap();
    user.sayw(&["start", name]).unwrap();
    assert!(user.listed().contains("of 192 MB"), "{}", user.listed());
}

/// Nobody would notice a server that runs without being listed.
fn assert_not_hidden(user: &User) {
    let service = format!("sayw-{}.service", user.server);
    let systemctl = |action| {
        let mut command = Command::new("systemctl");
        command.args(["--user", action, "--quiet", &service]);
        command.status().unwrap().success()
    };
    let is_hidden = systemctl("is-active") && user.listed().is_empty();
    if is_hidden {
        systemctl("stop");
    }
    assert!(!is_hidden, "it runs without being listed");
}

#[test]
fn a_server_removed_while_it_starts_does_not_keep_running() {
    let user = User::new("race");
    let name = user.server.as_str();
    for step in 0..12 {
        user.sayw(&["run", name, user.folder(), "--ram", "128MB"])
            .unwrap();
        user.sayw(&["stop", name]).unwrap();
        thread::scope(|scope| {
            scope.spawn(|| user.sayw(&["start", name]).ok());
            thread::sleep(Duration::from_millis(step * 10));
            user.sayw(&["remove", name]).unwrap();
        });
        assert_not_hidden(&user);
        assert_eq!(user.listed(), "");
    }
}

#[test]
fn a_server_stays_listed_if_removing_it_is_interrupted() {
    let user = User::new("interrupted");
    let name = user.server.as_str();
    for step in 0..12 {
        user.sayw(&["remove", name]).ok();
        user.sayw(&["run", name, user.folder(), "--ram", "128MB"])
            .unwrap();
        let mut remove = Command::new(env!("CARGO_BIN_EXE_sayw"))
            .args(["remove", name])
            .env("XDG_STATE_HOME", &user.settings)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        thread::sleep(Duration::from_millis(step * 5));
        remove.kill().unwrap();
        remove.wait().unwrap();
        assert_not_hidden(&user);
    }
}

/// An app can take minutes to start, and the others wait for that.
#[test]
fn a_command_says_that_it_waits_for_another_one() {
    let settings = tempfile::tempdir().unwrap();
    let mut user = User::new("waits");
    user.listed();
    // Servers of different users could choose the same port at the same moment.
    let others = files::lock(&user.settings.join("sayw/servers")).unwrap();
    user.settings = settings.path().to_path_buf();
    let name = user.server.as_str();
    let text = user.sayw(&["run", name, user.folder(), "--ram", "128MB"]);
    assert!(!text.unwrap().contains("Waiting"));
    drop(others);

    let other = files::lock(&settings.path().join("sayw/servers")).unwrap();
    let stopped = thread::scope(|scope| {
        let stopping = scope.spawn(|| user.sayw(&["stop", name]));
        thread::sleep(Duration::from_secs(4));
        // It has stopped all the same.
        assert!(user.listed().contains("stopped"), "{}", user.listed());
        assert!(!stopping.is_finished());
        drop(other);
        stopping.join().unwrap().unwrap()
    });
    let says = "Waiting for another command to finish.\n";
    assert!(stopped.starts_with(says), "{stopped}");
    user.sayw(&["remove", name]).unwrap();
}

/// Both may have to wait for a third command. Then the later one may get its turn first.
#[test]
fn a_server_stays_off_if_its_user_stopped_it_last() {
    let user = User::new("last");
    let name = user.server.as_str();
    user.sayw(&["run", name, user.folder(), "--ram", "128MB"])
        .unwrap();
    user.sayw(&["stop", name]).unwrap();

    let other = files::lock(&user.settings.join("sayw/servers")).unwrap();
    let mut start = Command::new(env!("CARGO_BIN_EXE_sayw"))
        .args(["start", name])
        .env("XDG_STATE_HOME", &user.settings)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let mut said = String::new();
    let mut output = BufReader::new(start.stdout.take().unwrap());
    output.read_line(&mut said).unwrap();
    assert!(said.starts_with("Waiting"), "{said}");
    let signal = |signal: &str| {
        let kill = Command::new("kill")
            .args([signal, &start.id().to_string()])
            .status();
        assert!(kill.unwrap().success());
    };
    // As if the other one were quicker.
    signal("-STOP");
    drop(other);
    user.sayw(&["stop", name]).unwrap();
    signal("-CONT");
    output.read_to_string(&mut said).unwrap();
    let mut error = String::new();
    let mut errors = start.stderr.take().unwrap();
    errors.read_to_string(&mut error).unwrap();
    assert!(!start.wait().unwrap().success(), "{said}");
    assert!(error.contains("in the meantime"), "{error}");
    assert!(user.listed().contains("stopped"), "{}", user.listed());
    // Now it's the last wish.
    user.sayw(&["start", name]).unwrap();
}

#[test]
fn servers_started_at_the_same_time_do_not_clash() {
    let user = User::new("many");
    let names: Vec<_> = (0..4).map(|n| format!("{}-{n}", user.server)).collect();
    let user = &user;
    let results: Vec<_> = thread::scope(|scope| {
        let mut started = Vec::new();
        for name in &names {
            let run = ["run", name, user.folder(), "--ram", "128MB"];
            started.push(scope.spawn(move || user.sayw(&run)));
        }
        started
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .collect()
    });
    for name in &names {
        user.sayw(&["remove", name]).ok();
    }
    let mut addresses: Vec<_> = results
        .iter()
        .map(|result| address(result.as_ref().unwrap()))
        .collect();
    addresses.sort_unstable();
    addresses.dedup();
    assert_eq!(addresses.len(), 4, "{addresses:?}");
}

#[test]
fn the_user_must_choose_an_amount_of_ram_the_device_can_give() {
    let user = User::new("ram");
    let run = |ram: &[&str]| {
        let args = [&["run", &user.server, user.folder()], ram].concat();
        user.sayw(&args).unwrap_err()
    };
    let error = run(&[]);
    assert!(
        error.contains("--ram") && error.contains("128 MB to "),
        "{error}"
    );
    assert!(run(&["--ram", "9000GB"]).contains("can safely give up to"));
    assert!(run(&["--ram", "64MB"]).contains("at least 128 MB"));
    assert!(run(&["--ram", "512"]).contains("MB or GB"));
    assert_eq!(user.listed(), "", "a refused server must not be saved");
}

/// An app without its password would be worse than none.
#[test]
fn a_setting_needs_a_value() {
    let user = User::new("told");
    let app = ["run", &user.server, "--app", "localhost/nothing"];
    // Nobody is there to type it.
    let error = user
        .sayw(&[&app[..], &["--set", "KEY"]].concat())
        .unwrap_err();
    assert!(error.contains("no value for KEY"), "{error}");
    let site = ["run", &user.server, user.folder(), "--set", "KEY=1"];
    let error = user.sayw(&site).unwrap_err();
    assert!(error.contains("cannot be used with"), "{error}");
}

#[test]
fn a_home_folder_is_never_shared() {
    let user = User::new("home");
    let home = std::env::home_dir().unwrap();
    for folder in [home.as_path(), Path::new("/etc")] {
        let folder = folder.to_str().unwrap();
        let error = user
            .sayw(&["run", &user.server, folder, "--ram", "128MB"])
            .unwrap_err();
        assert!(error.contains("holds more than a website"), "{error}");
    }
    let error = user
        .sayw(&["run", "../evil", user.folder(), "--ram", "128MB"])
        .unwrap_err();
    assert!(error.contains("lowercase letters"), "{error}");
}

#[test]
fn the_website_server_gives_up_its_rights_before_answering() {
    let user = User::new("rights");
    // Without systemd's own limits, so that only the program's own count. A port
    // may be taken in the meantime, and then the server ends and we try another.
    let status = (0..20).find_map(|_| {
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let mut server = Command::new(env!("CARGO_BIN_EXE_sayw"))
            .args([
                "internal-site",
                "--name=rights",
                &format!("--port={port}"),
                "--",
                user.folder(),
            ])
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        while server.try_wait().unwrap().is_none() {
            if get(&format!("127.0.0.1:{port}"), "/").is_ok() {
                let status = fs::read_to_string(format!("/proc/{}/status", server.id())).unwrap();
                server.kill().unwrap();
                server.wait().unwrap();
                return Some(status);
            }
            thread::sleep(Duration::from_millis(20));
        }
        None
    });
    // 2 means that the kernel filters what the program may ask for.
    let status = status.unwrap();
    assert!(status.contains("\nSeccomp:\t2\n"), "{status}");
}

#[test]
fn scanning_creates_nothing() {
    let empty = tempfile::tempdir().unwrap();
    let mut user = User::new("scan");
    user.settings = empty.path().to_path_buf();
    user.sayw(&["scan"]).unwrap();
    assert_eq!(fs::read_dir(empty.path()).unwrap().count(), 0);
    let list = user.sayw(&["list"]).unwrap();
    assert!(list.contains("no servers yet"), "{list}");
}
