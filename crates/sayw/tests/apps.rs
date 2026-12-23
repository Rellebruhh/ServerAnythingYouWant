//! Runs real apps in containers with the `sayw` program.
//!
//! Needs a systemd user session, Podman 5, nftables, a static `BusyBox` and the
//! internet, so it runs only when asked: `cargo test --test apps -- --ignored`.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    path::Path,
    process::{Command, Output, Stdio},
    thread,
    time::Duration,
};

fn run(program: &str, args: &[&str]) -> Output {
    Command::new(program).args(args).output().unwrap()
}

fn text(output: &Output) -> String {
    let all = [output.stdout.as_slice(), output.stderr.as_slice()].concat();
    String::from_utf8(all).unwrap()
}

/// Writes a script that can be run at once. Another process writes it, because a
/// test that starts a program at the same time would inherit our open file, and
/// Linux refuses to run a file that is open for writing.
fn write_script(path: &Path, script: &str) {
    let mut writer = Command::new("sh")
        .args(["-c", r#"rm -f "$1" && cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = writer.stdin.take().unwrap();
    input.write_all(script.as_bytes()).unwrap();
    drop(input);
    assert!(writer.wait().unwrap().success());
}

/// Shared, so that apps starting at the same time wait for each other.
const SETTINGS: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/apps");

/// A user who runs one app. The image is built from `BusyBox`, not downloaded.
struct User {
    app: String,
    image: String,
}

impl User {
    /// The app runs `script`, and says that it listens on port 8080.
    fn new(name: &str, script: &str) -> Self {
        let app = format!("test-{name}-{}", std::process::id());
        let image = format!("localhost/{app}");
        let files = tempfile::tempdir().unwrap();
        let path = |file: &str| files.path().join(file);
        fs::create_dir_all(path("bin")).unwrap();
        fs::create_dir_all(path("www")).unwrap();
        fs::copy("/usr/bin/busybox", path("bin/busybox")).unwrap();
        for tool in ["sh", "nc", "httpd", "sleep", "cp", "ip", "id", "wget"] {
            std::os::unix::fs::symlink("busybox", path("bin").join(tool)).unwrap();
        }
        fs::write(path("www/index.html"), "<h1>My app</h1>").unwrap();
        fs::write(path("app.sh"), script).unwrap();
        let archive = path("image.tar");
        let (archive, folder) = (archive.to_str().unwrap(), files.path().to_str().unwrap());
        let packed = run(
            "tar",
            &["-C", folder, "-cf", archive, "bin", "www", "app.sh"],
        );
        assert!(packed.status.success(), "{}", text(&packed));
        let command = r#"CMD ["/bin/sh", "/app.sh"]"#;
        let options = [
            "import",
            "--change",
            command,
            "--change",
            "EXPOSE 8080/tcp",
            archive,
            &image,
        ];
        let imported = run("podman", &options);
        assert!(imported.status.success(), "{}", text(&imported));
        Self { app, image }
    }

    fn sayw(args: &[&str]) -> Result<String, String> {
        let output = Command::new(env!("CARGO_BIN_EXE_sayw"))
            .args(args)
            .env("XDG_STATE_HOME", SETTINGS)
            .output()
            .unwrap();
        if output.status.success() {
            Ok(text(&output))
        } else {
            Err(text(&output))
        }
    }

    fn run(&self) -> Result<String, String> {
        Self::sayw(&["run", &self.app, "--app", &self.image, "--ram", "256MB"])
    }

    fn listed(&self) -> String {
        let list = Self::sayw(&["list"]).unwrap();
        list.lines()
            .find(|line| line.starts_with(&self.app))
            .unwrap_or_default()
            .to_owned()
    }

    /// The containers that exist for this app, running or not.
    fn containers(&self) -> String {
        let filter = format!("name=^sayw-{}$", self.app);
        text(&run(
            "podman",
            &["ps", "--all", "--quiet", "--filter", &filter],
        ))
    }

    fn control_group(&self) -> String {
        let service = format!("sayw-{}.service", self.app);
        let show = [
            "--user",
            "show",
            "--property=ControlGroup",
            "--value",
            &service,
        ];
        text(&run("systemctl", &show)).trim().to_owned()
    }
}

impl Drop for User {
    fn drop(&mut self) {
        Self::sayw(&["remove", &self.app]).ok();
        run("podman", &["image", "rm", "--force", &self.image]);
    }
}

fn address(text: &str) -> &str {
    let (_, rest) = text.split_once("http://").unwrap();
    rest.split_whitespace().next().unwrap()
}

fn get(address: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}

#[test]
#[ignore = "needs Podman"]
fn an_app_runs_inside_its_limits_and_leaves_nothing_behind() {
    let user = User::new("app", PAGE);
    let started = user.run().unwrap();
    let address = address(&started).to_owned();
    assert!(get(&address).unwrap().ends_with("<h1>My app</h1>"));
    assert!(started.contains("lost when it stops"), "{started}");
    let row = user.listed();
    assert!(
        row.contains("running") && row.contains("of 256 MB"),
        "{row}"
    );

    // The app itself must be inside the group that holds the RAM limit.
    let group = user.control_group();
    let limit = |file: &str| fs::read_to_string(format!("/sys/fs/cgroup{group}/{file}")).unwrap();
    assert_eq!(limit("memory.max"), "268435456\n");
    assert_eq!(limit("memory.swap.max"), "0\n");
    let name = format!("sayw-{}", user.app);
    let process = text(&run(
        "podman",
        &["inspect", "--format", "{{.State.Pid}}", &name],
    ));
    let process = process.trim();
    let app_group = fs::read_to_string(format!("/proc/{process}/cgroup")).unwrap();
    assert!(app_group.contains(&format!("{group}/")), "{app_group}");

    // It has no rights, and isn't this user.
    let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    for right in ["CapEff", "CapPrm", "CapBnd"] {
        assert!(
            status.contains(&format!("{right}:\t0000000000000000\n")),
            "{status}"
        );
    }
    assert!(
        status.contains("NoNewPrivs:\t1\n") && status.contains("Seccomp:\t2\n"),
        "{status}"
    );
    let me = fs::metadata("/proc/self").unwrap();
    let my_id = std::os::unix::fs::MetadataExt::uid(&me);
    assert!(!status.contains(&format!("Uid:\t{my_id}\t")), "{status}");

    User::sayw(&["stop", &user.app]).unwrap();
    assert!(get(&address).is_err());
    assert_eq!(user.containers(), "");
    assert!(user.listed().contains("stopped"), "{}", user.listed());

    assert!(
        User::sayw(&["start", &user.app])
            .unwrap()
            .contains(&address)
    );
    assert!(get(&address).is_ok());
    User::sayw(&["remove", &user.app]).unwrap();
    assert!(get(&address).is_err());
    assert_eq!(user.containers(), "");
}

/// Serves a page, and stops when asked. As a container's first process, a program
/// ignores that request unless it says otherwise.
const PAGE: &str = "trap 'exit 0' TERM; httpd -f -p 8080 -h /www & wait";

/// Tries the other addresses, then serves what it found.
const PROBE: &str = r#"
try() { if nc -w 5 "$2" "$3" </dev/null >/dev/null 2>&1; then echo "$1=reached"; else echo "$1=blocked"; fi; }
cp -r /www /tmp/www
{
    try device 169.254.1.2 PORT
    if wget -q -T 5 -O /dev/null http://example.com; then echo internet=reached; else echo internet=blocked; fi
    if ip link set lo down 2>/dev/null; then echo network=changed; else echo network=fixed; fi
} > /tmp/www/index.html
trap 'exit 0' TERM
httpd -f -p 8080 -h /tmp/www & wait
"#;

#[test]
#[ignore = "needs Podman"]
fn an_app_reaches_the_internet_but_not_this_device() {
    let other_server = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = other_server.local_addr().unwrap().port().to_string();
    thread::spawn(move || {
        for connection in other_server.incoming() {
            drop(connection);
        }
    });
    let user = User::new("probe", &PROBE.replace("PORT", &port));

    // Without our rules the app gets through, so the probe does test something.
    let probe = "nc -w 5 169.254.1.2 PORT </dev/null && echo reached".replace("PORT", &port);
    let options = [
        "run",
        "--rm",
        "--network=pasta",
        &user.image,
        "/bin/sh",
        "-c",
        &probe,
    ];
    assert_eq!(text(&run("podman", &options)), "reached\n");

    let started = user.run().unwrap();
    let found = get(address(&started)).unwrap();
    // Only the outcomes are printed if this fails, not the page itself.
    let expected = ["device=blocked", "internet=reached", "network=fixed"];
    assert_eq!(
        expected.map(|line| found.contains(line)),
        [true; 3],
        "{expected:?}"
    );
}

#[test]
#[ignore = "needs Podman"]
fn an_app_that_eats_memory_is_stopped() {
    let user = User::new("hog", "x=aaaaaaaa; while :; do x=$x$x; done");
    let error = user.run().unwrap_err();
    assert!(error.contains("needed more RAM than its limit"), "{error}");
    assert_eq!(user.containers(), "");
    assert_eq!(user.listed(), "");
}

#[test]
#[ignore = "needs Podman"]
fn an_app_that_fails_says_why() {
    let user = User::new("broken", "echo 'the database is missing' >&2; exit 3");
    let error = user.run().unwrap_err();
    assert!(error.contains("the database is missing"), "{error}");
    assert_eq!(user.containers(), "");
}

#[test]
#[ignore = "needs Podman"]
fn an_app_never_starts_if_the_home_network_cannot_be_blocked() {
    let user = User::new("nofirewall", PAGE);
    // A firewall tool that fails, and one that claims success but does nothing.
    for fake in ["exit 1", "exit 0"] {
        let tools = tempfile::tempdir().unwrap();
        let nft = tools.path().join("nft");
        write_script(&nft, &format!("#!/bin/sh\n{fake}\n"));
        let path = format!("--setenv=PATH={}:/usr/bin:/bin", tools.path().display());
        let port = TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let image = run(
            "podman",
            &["image", "inspect", "--format", "{{.Id}}", &user.image],
        );
        let log = tools.path().join("app.log");
        let output = run(
            "systemd-run",
            &[
                "--user",
                "--quiet",
                "--wait",
                "--collect",
                "--pipe",
                "--property=Delegate=yes",
                &path,
                "--",
                env!("CARGO_BIN_EXE_sayw"),
                "internal-app",
                &user.app,
                &format!("--port={port}"),
                "--app-port=8080",
                &format!("--image-id={}", text(&image).trim()),
                &format!("--log={}", log.display()),
            ],
        );
        assert!(!output.status.success());
        assert!(text(&output).contains("home network"), "{}", text(&output));
        assert_eq!(user.containers(), "", "the container must be gone");
    }
}

#[test]
#[ignore = "needs Podman"]
fn a_missing_image_is_explained() {
    let user = User::new("missing", "");
    let args = [
        "run",
        &user.app,
        "--app",
        "localhost/no-such-image",
        "--ram",
        "256MB",
    ];
    let error = User::sayw(&args).unwrap_err();
    assert!(
        error.contains("no image called localhost/no-such-image"),
        "{error}"
    );
    assert_eq!(user.listed(), "");
}
