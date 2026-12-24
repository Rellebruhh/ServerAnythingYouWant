//! Two devices on a home network of their own, with everything between them recorded.
//! Needs tcpdump, and Podman to lend the test the right to make networks.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use common::{address, pair, result};
use sayw_runtime::{
    server::{Server, Workload},
    store::Store,
};
use tempfile::TempDir;

const SAYW: &str = env!("CARGO_BIN_EXE_sayw");

/// What the website says. Nobody else may see it.
const PAGE: &str = "Dear diary, today I moved out of the cloud.";

/// Whether this process may make networks. If not, runs the test again so that it can.
/// Everything that is started there ends together with the test.
fn is_inside(test: &str) -> bool {
    const INSIDE: &str = "SAYW_TEST_IN_OWN_NETWORK";
    if env::var_os(INSIDE).is_some() {
        return true;
    }
    let status = Command::new("podman")
        .args(["unshare", "unshare", "--net", "--mount", "--pid", "--fork"])
        .args(["--kill-child", "--mount-proc"])
        .arg(env::current_exe().unwrap())
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env(INSIDE, "1")
        .stdin(Stdio::null())
        .status();
    assert!(status.unwrap().success());
    false
}

/// A home network with two devices and a router that never answers.
struct Home {
    laptop: Host,
    phone: Host,
    _running: [Child; 2],
}

/// One device, with a network of its own.
struct Host {
    /// The process whose network it is, unless it is that of this test.
    network: Option<u32>,
    state: TempDir,
    running: TempDir,
    path: OsString,
}

impl Home {
    fn new() -> Self {
        // Its name and the server's are among the things that nobody else may see.
        let elsewhere = Command::new("unshare")
            .args(["--net", "sleep", "infinity"])
            .spawn()
            .unwrap();
        let laptop = Host::new("quiet-laptop", None);
        let phone = Host::new("quiet-phone", Some(elsewhere.id()));
        // Until the other network exists, this would lead back to our own.
        let network = |id: &str| fs::read_link(format!("/proc/{id}/ns/net")).unwrap();
        while network("self") == network(&elsewhere.id().to_string()) {
            thread::sleep(Duration::from_millis(10));
        }
        laptop.ip(&format!(
            "link add wire type veth peer name wire netns {}",
            elsewhere.id()
        ));
        for (host, end) in [(&laptop, 1), (&phone, 2)] {
            host.ip("link set lo up");
            host.ip(&format!("address add 192.168.77.{end}/24 dev wire"));
            host.ip(&format!("address add fd77::{end}/64 dev wire nodad"));
            host.ip("link set wire up");
            host.ip("route add default via 192.168.77.254");
            host.ip("route add default via fd77::254");
        }
        let site = laptop.host_site();
        Self {
            laptop,
            phone,
            _running: [elsewhere, site],
        }
    }
}

impl Home {
    /// Pairs the devices. Returns where the phone finds the website.
    fn pair(&self) -> String {
        pair(
            |args| self.laptop.command(SAYW, args),
            |args| self.phone.command(SAYW, args),
        );
        let started = Instant::now();
        loop {
            let devices = self.phone.run(SAYW, &["devices"]);
            if devices.contains("http://") {
                return address(&devices).to_owned();
            }
            assert!(started.elapsed() < Duration::from_secs(10), "{devices}");
        }
    }
}

impl Host {
    fn new(name: &str, network: Option<u32>) -> Self {
        let state = tempfile::tempdir().unwrap();
        let running = tempfile::tempdir().unwrap();
        let link = state.path().join("sayw/link");
        fs::create_dir_all(&link).unwrap();
        let settings = format!(r#"{{"name": "{name}", "port": 8700}}"#);
        fs::write(link.join("settings.json"), settings).unwrap();
        for (tool, script) in STAND_INS {
            let tool = running.path().join(tool);
            fs::write(&tool, script).unwrap();
            fs::set_permissions(&tool, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut path = OsString::from(running.path());
        path.push(":");
        path.push(env::var_os("PATH").unwrap());
        Self {
            network,
            state,
            running,
            path,
        }
    }

    fn command(&self, program: &str, args: &[&str]) -> Command {
        let mut command = Command::new(program);
        if let Some(network) = self.network {
            command = Command::new("nsenter");
            command.args(["--net", "--target", &network.to_string(), "--", program]);
        }
        command
            .args(args)
            .env("PATH", &self.path)
            .env("XDG_STATE_HOME", self.state.path())
            .env("XDG_RUNTIME_DIR", self.running.path())
            .stdin(Stdio::null());
        command
    }

    fn run(&self, program: &str, args: &[&str]) -> String {
        result(self.command(program, args).output().unwrap()).unwrap()
    }

    fn ip(&self, args: &str) {
        self.run("ip", &args.split(' ').collect::<Vec<_>>());
    }

    /// Runs a website as this program does, in a group that says so.
    fn host_site(&self) -> Child {
        let folder = self.state.path().join("site");
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("index.html"), PAGE).unwrap();
        let server = Server {
            name: "secret-diary".parse().unwrap(),
            workload: Workload::Site {
                folder: folder.clone(),
            },
            ram_bytes: 128 << 20,
            port: 8300,
            on: true,
            public: None,
        };
        let servers = Store::open(&self.state.path().join("sayw/servers")).unwrap();
        servers.save(&server).unwrap();
        let folder = folder.to_str().unwrap();
        let options = ["--name", "secret-diary", "--port", "8300", folder];
        let mut site = self.command(SAYW, &[&["internal-site"], &options[..]].concat());
        let site = site.spawn().unwrap();

        self.run("mount", &["-t", "tmpfs", "tmpfs", "/sys/fs/cgroup"]);
        let own = fs::read_to_string("/proc/self/cgroup").unwrap();
        let own = own.trim().strip_prefix("0::/").unwrap();
        let around = Path::new("/sys/fs/cgroup").join(own).join("..");
        let group = around.join("sayw-secret-diary.service");
        fs::create_dir_all(Path::new("/sys/fs/cgroup").join(own)).unwrap();
        fs::create_dir(&group).unwrap();
        fs::write(group.join("cgroup.events"), "populated 1\n").unwrap();
        site
    }
}

/// systemd doesn't run in these networks, so these do the little that is needed.
const STAND_INS: [(&str, &str); 2] = [
    (
        "systemd-run",
        r#"#!/bin/bash
for option in "$@"; do
    case "$option" in
        --unit=*) unit=${option#*=} ;;
        --property=RuntimeDirectory=*) folder=${option##*=} ;;
    esac
done
while [ "$1" != -- ]; do shift; done
shift
export RUNTIME_DIRECTORY=$XDG_RUNTIME_DIR/$folder
mkdir -p "$RUNTIME_DIRECTORY"
"$@" </dev/null >"$XDG_RUNTIME_DIR/log" 2>&1 &
echo $! >"$XDG_RUNTIME_DIR/$unit"
"#,
    ),
    (
        "systemctl",
        r#"#!/bin/bash
file=$XDG_RUNTIME_DIR/${!#}
case "$2" in
    show) kill -0 "$(cat "$file" 2>/dev/null)" 2>/dev/null && echo ActiveState=active ;;
    stop) kill "$(cat "$file")"; rm "$file" ;;
esac
true
"#,
    ),
];

/// Records everything that a device sends and receives, except to itself.
struct Recording {
    folder: TempDir,
    _recorder: Child,
}

impl Recording {
    fn start(host: &Host) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let options = ["-i", "wire", "-n", "-U", "--immediate-mode", "-w", "-"];
        let mut recorder = host
            .command("tcpdump", &options)
            .stdout(File::create(folder.path().join("all")).unwrap())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut said = BufReader::new(recorder.stderr.take().unwrap()).lines();
        assert!(said.any(|line| line.unwrap().contains("listening on")));
        // Otherwise it could wait for someone to read the rest.
        thread::spawn(move || said.count());
        Self {
            folder,
            _recorder: recorder,
        }
    }

    /// What was recorded so far, raw and with one line for each packet.
    fn so_far(&self) -> (Vec<u8>, String) {
        thread::sleep(Duration::from_millis(200));
        // More packets could arrive between reading it once and reading it again.
        let copy = self.folder.path().join("copy");
        fs::copy(self.folder.path().join("all"), &copy).unwrap();
        let lines = Command::new("tcpdump")
            .args(["-nn", "-t", "-r", "-"])
            .stdin(File::open(&copy).unwrap())
            .output()
            .unwrap();
        (fs::read(&copy).unwrap(), result(lines).unwrap())
    }
}

/// What someone who listens in would learn.
fn readable(recording: &[u8]) -> Vec<&'static str> {
    let texts = [PAGE, "GET /", "HTTP/1.1", "quiet-", "secret-diary"];
    let is_in = |text: &&str| {
        let mut parts = recording.windows(text.len());
        parts.any(|part| part == text.as_bytes())
    };
    texts.into_iter().filter(is_in).collect()
}

/// Whether a packet is one that the two devices need.
fn is_needed(packet: &str) -> bool {
    const DEVICES: [&str; 4] = ["192.168.77.1", "192.168.77.2", "fd77::1", "fd77::2"];
    if let Some((ends, _)) = packet.split_once(": UDP, length ") {
        let (_, ends) = ends.split_once(' ').unwrap();
        let (from, to) = ends.split_once(" > ").unwrap();
        let ends = [from, to].map(|end| end.rsplit_once('.').unwrap());
        return ends.iter().all(|(ip, _)| DEVICES.contains(ip))
            && ends
                .iter()
                .any(|(_, port)| port.starts_with("87") && port.len() == 4);
    }
    // One device may call the other a moment before that one is there.
    if packet.contains("unreachable") && packet.contains(" udp port 87") {
        let (_, ends) = packet.split_once(' ').unwrap();
        let (ends, _) = ends.split_once(": ").unwrap();
        let (from, to) = ends.split_once(" > ").unwrap();
        return DEVICES.contains(&from) && DEVICES.contains(&to);
    }
    // Linux asks for the network cards of others, and says that a card has come up.
    let asks_for = packet
        .split_once("who-has ")
        .or_else(|| packet.split_once("who has "));
    if let Some((_, wanted)) = asks_for {
        let wanted = wanted.split([' ', ',']).next().unwrap();
        return DEVICES.contains(&wanted) || wanted.starts_with("fe80::");
    }
    let news = [
        "ARP, Reply",
        "neighbor advertisement",
        "multicast listener report",
        "router solicitation",
    ];
    news.iter().any(|news| packet.contains(news))
}

/// The recordings are only as good as this.
#[test]
fn only_what_the_two_devices_send_each_other_is_needed() {
    for packet in [
        "IP 192.168.77.2.8700 > 192.168.77.1.8700: UDP, length 1200",
        "IP6 fd77::2.8700 > fd77::1.8700: UDP, length 1200",
        "IP 192.168.77.1 > 192.168.77.2: ICMP 192.168.77.1 udp port 8700 unreachable, length 556",
        "IP6 fd77::1 > fd77::2: ICMP6, destination unreachable, unreachable port, fd77::1 udp port 8700, length 564",
        "ARP, Request who-has 192.168.77.1 tell 192.168.77.2, length 28",
    ] {
        assert!(is_needed(packet), "{packet}");
    }
    for packet in [
        "IP 192.168.77.2.8700 > 192.168.77.254.8700: UDP, length 1200",
        "IP 192.168.77.2.40000 > 192.168.77.1.53: UDP, length 40",
        "IP 192.168.77.1 > 192.168.77.254: ICMP 192.168.77.1 udp port 8700 unreachable, length 556",
        "IP 192.168.77.1 > 192.168.77.2: ICMP 192.168.77.1 udp port 53 unreachable, length 68",
        "IP 192.168.77.1 > 192.168.77.2: ICMP echo request, id 1, seq 1, length 64",
        "ARP, Request who-has 192.168.77.254 tell 192.168.77.2, length 28",
    ] {
        assert!(!is_needed(packet), "{packet}");
    }
}

#[test]
#[ignore = "needs Podman and tcpdump"]
fn others_on_the_network_learn_nothing_and_are_never_contacted() {
    if !is_inside("others_on_the_network_learn_nothing_and_are_never_contacted") {
        return;
    }
    let home = Home::new();
    let recording = Recording::start(&home.laptop);
    let address = home.pair();
    let open = |address: &str| {
        let options = ["-sS", "--max-time", "2", address];
        let page = home.phone.command("curl", &options).output().unwrap();
        String::from_utf8(page.stdout).unwrap()
    };
    assert_eq!(open(&address), PAGE);
    let (raw, packets) = recording.so_far();
    assert!(packets.lines().count() > 50, "{packets}");
    assert_eq!(readable(&raw), Vec::<&str>::new());
    let others: Vec<_> = packets.lines().filter(|p| !is_needed(p)).collect();
    assert_eq!(others, Vec::<&str>::new());

    // The recording would have shown a page that isn't encrypted, and a call elsewhere.
    let plain = TcpListener::bind("192.168.77.1:80").unwrap();
    thread::spawn(move || {
        let (mut visitor, _) = plain.accept().unwrap();
        assert_ne!(visitor.read(&mut [0; 1024]).unwrap(), 0);
        let reply = format!("HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n{PAGE}");
        visitor.write_all(reply.as_bytes()).unwrap();
    });
    assert_eq!(open("192.168.77.1"), PAGE);
    assert_eq!(open("198.51.100.1"), "");
    let (raw, packets) = recording.so_far();
    assert_eq!(readable(&raw), [PAGE, "GET /", "HTTP/1.1"]);
    let others = packets.lines().filter(|p| !is_needed(p));
    let others: Vec<_> = others.collect();
    assert!(others.iter().any(|p| p.contains("192.168.77.254")));
}

/// The numbers in the line that starts with this.
fn numbers(text: &str, start: &str) -> Vec<f64> {
    let line = text.lines().find_map(|line| line.strip_prefix(start));
    let words = line.unwrap().split_whitespace();
    words.filter_map(|word| word.parse().ok()).collect()
}

#[test]
#[ignore = "needs Podman and tcpdump"]
fn small_messages_stay_quick_during_a_large_transfer_on_a_slow_connection() {
    if !is_inside("small_messages_stay_quick_during_a_large_transfer_on_a_slow_connection") {
        return;
    }
    let home = Home::new();
    for host in [&home.laptop, &home.phone] {
        // The buffer holds half a second of data, like that of many routers.
        let slow = "qdisc add dev wire root netem rate 20mbit delay 10ms limit 1000";
        host.run("tc", &slow.split(' ').collect::<Vec<_>>());
    }
    home.pair();
    // The second time, the connection has already carried a large transfer.
    for _ in 0..2 {
        let text = home.phone.run(SAYW, &["bench", "quiet-laptop"]);
        let slowest = |when: &str| *numbers(&text, when).last().unwrap();
        let (idle, busy) = (slowest("Delay when idle"), slowest("Delay when busy"));
        assert!(idle > 20.0 && busy < idle + 50.0, "{text}");
        // 20 Mbit is 2.5 MB.
        assert!(numbers(&text, "Speed")[0] > 1.5, "{text}");
    }
}

/// Routers give devices another address now and then, and cables get pulled.
#[test]
#[ignore = "needs Podman and tcpdump"]
fn a_device_with_a_new_address_is_found_again_at_once() {
    if !is_inside("a_device_with_a_new_address_is_found_again_at_once") {
        return;
    }
    let home = Home::new();
    let address = home.pair();
    let wait_for_page = |after: &str| {
        let started = Instant::now();
        let options = ["-sS", "--max-time", "1", &address];
        loop {
            let page = home.phone.command("curl", &options).output().unwrap();
            if page.stdout == PAGE.as_bytes() {
                break;
            }
            assert!(started.elapsed() < Duration::from_secs(5), "{after}");
            thread::sleep(Duration::from_millis(50));
        }
    };
    wait_for_page("at first");
    let mut last = 2;
    // First only the IPv4 addresses change, then nothing stays as it was.
    for forget in ["-4 address flush dev wire", "address flush dev wire"] {
        for host in [&home.laptop, &home.phone, &home.phone, &home.laptop] {
            last += 1;
            host.ip(forget);
            host.ip(&format!("address add 192.168.77.{last}/24 dev wire"));
            wait_for_page(&format!("address {last}"));
        }
    }
    home.laptop.ip("link set wire down");
    thread::sleep(Duration::from_secs(2));
    home.laptop.ip("link set wire up");
    wait_for_page("a cable that was pulled");
}
