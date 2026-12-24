//! Runs real apps in containers with the `sayw` program.
//!
//! Needs a systemd user session, Podman 5, nftables, a static `BusyBox` and the
//! internet, so it runs only when asked: `cargo test --test apps -- --ignored`.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener, TcpStream},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use common::{Image, PAGE, wait_until, write_script};

fn run(program: &str, args: &[&str]) -> Output {
    Command::new(program).args(args).output().unwrap()
}

fn text(output: &Output) -> String {
    let all = [output.stdout.as_slice(), output.stderr.as_slice()].concat();
    String::from_utf8(all).unwrap()
}

/// Shared, so that apps starting at the same time wait for each other.
const SETTINGS: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/apps");

/// A user who runs one app.
struct User {
    app: String,
    image: Image,
}

impl User {
    /// The app runs `script`.
    fn new(name: &str, script: &str) -> Self {
        let app = format!("test-{name}-{}", std::process::id());
        let image = Image::new(&app, script);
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
        let image = &self.image.name;
        Self::sayw(&["run", &self.app, "--app", image, "--ram", "256MB"])
    }

    /// Runs the app with a script instead of one of the system's tools, until it ends. That
    /// takes a minute if nothing ends it.
    fn run_with(&self, tool: &str, script: &str) -> Output {
        let tools = tempfile::tempdir().unwrap();
        write_script(&tools.path().join(tool), script);
        let folder = tools.path().display();
        // It is free again after this line.
        let address = TcpListener::bind("127.0.0.1:0").unwrap().local_addr();
        let port = address.unwrap().port();
        let id = ["image", "inspect", "--format={{.Id}}", &self.image.name];
        let id = text(&run("podman", &id));
        let mut service = Command::new("systemd-run");
        service
            .args(["--user", "--quiet", "--wait", "--collect", "--pipe"])
            .args(["--property=Delegate=yes", "--property=KillMode=mixed"])
            .args(["--property=RuntimeMaxSec=60", "--property=TimeoutStopSec=5"])
            .arg(format!("--setenv=PATH={folder}:/usr/bin:/bin"))
            .args(["--", env!("CARGO_BIN_EXE_sayw"), "internal-app", &self.app])
            .arg(format!("--port={port}"))
            .arg("--app-port=8080")
            .arg(format!("--image-id={}", id.trim()))
            .arg(format!("--log={folder}/app.log"));
        service.output().unwrap()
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
        &user.image.name,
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

/// Keeps trying another device on the local network, and one on the internet.
const LOOKOUT: &str = r#"
try() { if nc -w 2 "$1" 8000 </dev/null >/dev/null 2>&1; then echo "$2=reached"; else echo "$2=blocked"; fi; }
cp -r /www /tmp/www
while :; do
    { try 203.0.113.9 neighbour; try 198.51.100.9 internet; } > /tmp/new
    cp /tmp/new /tmp/www/index.html
    sleep 0.2
done &
trap 'exit 0' TERM
httpd -f -p 8080 -h /tmp/www & wait
"#;

/// Runs an app in a network that nobody else is in. Then a network arrives, where the
/// device's neighbour has a public address, and the way to the internet leads past it.
/// Prints what the app can reach before that, and waits for `AFTER`.
const LATE_NETWORK: &str = r#"
if [ -z "$APP_GROUP" ]; then
    # The app needs a group that holds nothing else.
    group=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)
    mkdir "$group/test" "$group/app"
    echo $$ > "$group/test/cgroup.procs"
    echo "+cpu +memory +pids" > "$group/cgroup.subtree_control"
    export APP_GROUP=$group/app
    exec podman unshare unshare --net bash -c "$BASH_EXECUTION_STRING" lab "$@"
fi
ip link set lo up
( echo 0 > "$APP_GROUP/cgroup.procs"; exec "$@" ) >&2 &
app=$!
sees() { curl --silent --max-time 1 http://127.0.0.1:8080 | tr '\n' ' '; }
until_sees() {
    for _ in {1..600}; do page=$(sees); [ "$page" = "$1" ] && break; sleep 0.1; done
    echo "$page"
}
until_sees "neighbour=blocked internet=blocked "
unshare --net sleep infinity & other=$!
while [ "$(readlink /proc/self/ns/net)" = "$(readlink /proc/$other/ns/net)" ]; do sleep 0.01; done
there() { nsenter --net --target $other "$@"; }
ip link add home type veth peer name home netns $other
there ip address add 203.0.113.9/24 dev home
there ip address add 198.51.100.9/32 dev home
there ip link set home up
there busybox nc -ll -p 8000 -e true &
ip address add 203.0.113.1/24 dev home
touch "$TOOLS/now"
ip link set home up
ip route add default via 203.0.113.9
until_sees "$AFTER"
# If nothing answers any more, the app is ending by itself.
[ -z "$AFTER" ] || kill $app
wait $app
podman rm --force --ignore --time=0 "sayw-$3" >&2
"#;

/// What the app reaches before and after a network arrives, and what went wrong. Then
/// `nft` is a script, which can tell that the network is there from a file called `now`.
fn when_a_network_arrives(nft: &str, after: &str) -> (String, String) {
    let tools = tempfile::tempdir().unwrap();
    let folder = tools.path().display();
    write_script(&tools.path().join("nft"), nft);
    let name = format!("test-late-{}-{}", nft.len(), std::process::id());
    let image = Image::new(&name, LOOKOUT);
    let id = ["image", "inspect", "--format", "{{.Id}}", &image.name];
    let id = text(&run("podman", &id));
    let mut lab = Command::new("systemd-run");
    lab.args(["--user", "--quiet", "--wait", "--collect", "--pipe"])
        .args(["--property=Delegate=yes", "--expand-environment=no"])
        // When it ends, everything that it has started ends with it.
        .arg("--property=RuntimeMaxSec=180")
        .arg(format!("--setenv=PATH={folder}:/usr/bin:/bin"))
        .arg(format!("--setenv=TOOLS={folder}"))
        .arg(format!("--setenv=AFTER={after}"))
        .args(["--", "bash", "-c", LATE_NETWORK, "lab"])
        .args([env!("CARGO_BIN_EXE_sayw"), "internal-app", &name])
        .args(["--port=8080", "--app-port=8080"])
        .arg(format!("--image-id={}", id.trim()))
        .arg(format!("--log={folder}/app.log"));
    let output = lab.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(output.stdout), text(output.stderr))
}

/// Homes use private addresses, which are always blocked. Some offices and schools don't.
#[test]
#[ignore = "needs Podman"]
fn an_app_cannot_reach_a_network_that_the_device_joins_later() {
    let nft = "#!/bin/sh\nexec /usr/sbin/nft \"$@\"\n";
    let after = "neighbour=blocked internet=reached ";
    let (seen, errors) = when_a_network_arrives(nft, after);
    let expected = format!("neighbour=blocked internet=blocked \n{after}\n");
    assert_eq!(seen, expected, "{errors}");

    // If the network can't be blocked, the app has to go.
    let nft = "#!/bin/sh\n[ -e \"$TOOLS/now\" ] && exit 1\nexec /usr/sbin/nft \"$@\"\n";
    let (seen, errors) = when_a_network_arrives(nft, "");
    assert_eq!(seen, "neighbour=blocked internet=blocked \n\n", "{errors}");
    assert!(
        errors.contains("couldn't be cut off from your home network"),
        "{errors}"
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

/// It may have visitors, and something to save.
#[test]
#[ignore = "needs Podman"]
fn an_app_has_time_to_finish() {
    let polite = "trap 'sleep 2; echo goodbye; exit 0' TERM; httpd -f -p 8080 -h /www & wait";
    let user = User::new("polite", polite);
    let started = user.run().unwrap();
    let address = address(&started);
    thread::scope(|scope| {
        let stop = scope.spawn(|| User::sayw(&["stop", &user.app]));
        thread::sleep(Duration::from_secs(1));
        assert!(get(address).is_ok(), "it still answers");
        stop.join().unwrap().unwrap();
    });
    assert!(get(address).is_err());
    assert_eq!(user.containers(), "");
    let log = format!("{SETTINGS}/sayw/servers/{}.app.log", user.app);
    let log = fs::read_to_string(log).unwrap();
    assert!(log.contains("goodbye"), "{log}");
}

/// Then nobody is left who could tidy up.
#[test]
#[ignore = "needs Podman"]
fn a_crashed_app_can_be_started_again_and_removed() {
    let user = User::new("crash", PAGE);
    let started = user.run().unwrap();
    let address = address(&started);
    let service = format!("sayw-{}.service", user.app);
    // Only our program, and everything as if it had run out of RAM.
    for whom in ["--kill-whom=main", "--kill-whom=all"] {
        let crash = ["--user", "kill", "--signal=KILL", whom, &service];
        assert!(run("systemctl", &crash).status.success());
        wait_until("it has failed", || user.listed().contains("failed "));
        assert!(get(address).is_err(), "{whom}");
        User::sayw(&["start", &user.app]).unwrap();
        assert!(get(address).unwrap().ends_with("<h1>My app</h1>"));
    }
    let crash = ["--user", "kill", "--signal=KILL", &service];
    assert!(run("systemctl", &crash).status.success());
    wait_until("it has failed", || user.listed().contains("failed "));
    User::sayw(&["remove", &user.app]).unwrap();
    assert_eq!(user.containers(), "");
}

#[test]
#[ignore = "needs Podman"]
fn an_app_can_be_stopped_at_any_moment_of_its_start() {
    let user = User::new("moody", PAGE);
    let started = user.run().unwrap();
    let address = address(&started);
    User::sayw(&["stop", &user.app]).unwrap();
    for step in 0..12 {
        let delay = Duration::from_millis(step * 100);
        thread::scope(|scope| {
            scope.spawn(|| User::sayw(&["start", &user.app]).ok());
            thread::sleep(delay);
            let begun = Instant::now();
            User::sayw(&["stop", &user.app]).unwrap();
            // After 20 seconds, systemd would end it by force.
            assert!(begun.elapsed() < Duration::from_secs(15), "{delay:?}");
        });
        assert!(get(address).is_err(), "stopped after {delay:?}");
    }
    User::sayw(&["remove", &user.app]).unwrap();
    assert_eq!(user.containers(), "");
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
        let output = user.run_with("nft", &format!("#!/bin/sh\n{fake}\n"));
        assert!(!output.status.success());
        assert!(text(&output).contains("home network"), "{}", text(&output));
        assert_eq!(user.containers(), "", "the container must be gone");
    }
}

/// Otherwise it would start although nobody wants it any more.
#[test]
#[ignore = "needs Podman"]
fn an_app_can_be_stopped_before_it_exists() {
    let user = User::new("early", PAGE);
    let podman = r#"#!/bin/sh
[ "$1" != create ] || { kill $PPID; sleep 1; }
exec /usr/bin/podman "$@"
"#;
    let begun = Instant::now();
    user.run_with("podman", podman);
    assert!(begun.elapsed() < Duration::from_secs(45), "it was running");
    assert_eq!(user.containers(), "");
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
