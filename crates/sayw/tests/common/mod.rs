//! Devices for tests. Each is a settings folder of its own on this computer, and nothing
//! in it can be reached from outside.

#![allow(dead_code, reason = "not every test file needs everything")]

use std::{
    fs::{self, Permissions},
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, TcpStream, UdpSocket},
    os::unix::{fs::PermissionsExt, net::UnixStream, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Output, Stdio},
    sync::{
        Mutex, MutexGuard, PoisonError,
        mpsc::{RecvTimeoutError, Sender, channel},
    },
    thread,
    time::{Duration, Instant},
};

use sayw_net::message;
use sayw_runtime::background::Service;
use serde_json::{Value, json};
use tempfile::TempDir;

/// Holds off servers of other tests until it is dropped. The servers of one user never
/// share a port, but tests are different users on the same computer. So one that stops
/// and starts a server could find its port taken.
pub fn no_other_servers() -> MutexGuard<'static, ()> {
    static STARTING_A_SERVER: Mutex<()> = Mutex::new(());
    STARTING_A_SERVER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// A device that forgets everything at the end of the test.
pub struct Device {
    pub state: TempDir,
    /// The name for its server. It is also the name of a service on this computer.
    pub server: String,
    program: PathBuf,
}

impl Device {
    pub fn new(name: &str) -> Self {
        let state = tempfile::tempdir().unwrap();
        let link = state.path().join("sayw/link");
        fs::create_dir_all(&link).unwrap();
        let port = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = port.local_addr().unwrap().port();
        let settings = format!(r#"{{"name": "{name}", "port": {port}}}"#);
        fs::write(link.join("settings.json"), settings).unwrap();
        let server = format!("{name}-{}-{port}", std::process::id());
        let program = env!("CARGO_BIN_EXE_sayw").into();
        Self {
            state,
            server,
            program,
        }
    }

    /// Gives this device a program of its own, which can be replaced.
    pub fn with_own_program(name: &str) -> Self {
        let mut device = Self::new(name);
        device.program = device.state.path().join("program");
        device.replace_program();
        device
    }

    /// Puts another file in the place of the program, as an upgrade does.
    pub fn replace_program(&self) {
        let new = self.program.with_extension("new");
        // Another process writes it. A test that starts a program at the same time would
        // inherit our open file, and Linux doesn't run a file that is open for writing.
        let copied = Command::new("cp")
            .args([Path::new(env!("CARGO_BIN_EXE_sayw")), &new])
            .status();
        assert!(copied.unwrap().success());
        fs::rename(new, &self.program).unwrap();
    }

    /// The names of all servers that this device has.
    fn servers(&self) -> Vec<String> {
        let files = fs::read_dir(self.state.path().join("sayw/servers"));
        let names = files.into_iter().flatten().filter_map(|file| {
            let name = file.unwrap().file_name().into_string().unwrap();
            Some(name.strip_suffix(".json")?.to_owned())
        });
        names.collect()
    }

    /// Stops everything the way systemd does when the user logs out, or when the device
    /// is turned off.
    pub fn log_out(&self) {
        for name in self.servers() {
            systemctl(&["stop", &format!("sayw-{name}.service")]);
        }
        self.orders().stop().unwrap();
        self.service().stop().unwrap();
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(&self.program);
        command
            .args(args)
            .env("XDG_STATE_HOME", self.state.path())
            .env("SAYW_ONLY_THIS_DEVICE", "1")
            // Whatever goes wrong, no test asks the real Tailscale by mistake.
            .env("SAYW_TAILSCALE_IMAGE", "localhost/no-tailscale")
            .stdin(Stdio::null());
        command
    }

    /// Runs a command. Returns what it printed, as success or failure.
    pub fn sayw(&self, args: &[&str]) -> Result<String, String> {
        result(self.command(args).output().unwrap())
    }

    /// Runs a command that manages another device.
    pub fn sayw_on(&self, device: &str, args: &[&str]) -> Result<String, String> {
        self.sayw(&[args, &["--on", device]].concat())
    }

    /// Gives another device an order the way another program on this one could, without any
    /// checks.
    pub fn order(&self, device: &str, order: &Value) -> UnixStream {
        let mut device_there = UnixStream::connect(self.service().control().unwrap()).unwrap();
        message::write(&mut device_there, &json!({"Manage": device})).unwrap();
        assert_eq!(reply(&mut device_there), "Done");
        message::write(&mut device_there, order).unwrap();
        device_there
    }

    /// Removes a server, and the files that another device has sent for it.
    fn remove(&self, name: &str) -> Result<String, String> {
        let mut command = self.command(&["remove", name]);
        let mut command = Running::new(command.process_group(0));
        // It may have ended already, because there was nothing to ask.
        command.try_type_line(name);
        command.finish()
    }

    /// Writes this device's website, and returns its folder.
    pub fn site(&self, text: &str) -> String {
        let site = self.state.path().join("site");
        fs::create_dir_all(&site).unwrap();
        fs::write(site.join("index.html"), text).unwrap();
        site.into_os_string().into_string().unwrap()
    }

    /// Runs this device's website, and returns where it opens.
    pub fn run_site(&self, text: &str) -> String {
        let options = ["run", &self.server, &self.site(text), "--ram", "128MB"];
        let turn = no_other_servers();
        let started = self.sayw(&options);
        drop(turn);
        address(&started.unwrap()).to_owned()
    }

    /// What keeps it connected to paired devices.
    pub fn service(&self) -> Service {
        Service::link(PathBuf::new(), self.state.path().join("sayw"))
    }

    /// What takes orders from devices that may manage it.
    pub fn orders(&self) -> Service {
        Service::orders(PathBuf::new(), self.state.path().join("sayw"))
    }

    /// Asks about the paired devices until the answer fits.
    pub fn devices_until(&self, fits: impl Fn(&str) -> bool) -> String {
        let started = Instant::now();
        loop {
            let text = self.sayw(&["devices"]).unwrap();
            if fits(&text) {
                return text;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{text}");
            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.orders().stop().ok();
        let remove = |name: String| self.remove(&name).err();
        let errors: Vec<_> = self.servers().into_iter().filter_map(remove).collect();
        self.service().stop().ok();
        // Otherwise something would stay on this computer, and nobody would know. A test that
        // has failed for another reason already says so.
        assert!(errors.is_empty() || thread::panicking(), "{errors:?}");
    }
}

/// Waits until something is the case. There is plenty of time, because a busy disk can hold
/// up everything for many seconds.
pub fn wait_until(what: &str, is_so: impl Fn() -> bool) {
    let started = Instant::now();
    while !is_so() {
        assert!(started.elapsed() < Duration::from_mins(1), "never: {what}");
        thread::sleep(Duration::from_millis(50));
    }
}

pub fn systemctl(args: &[&str]) -> String {
    let output = Command::new("systemctl").arg("--user").args(args).output();
    result(output.unwrap()).unwrap()
}

/// The process that systemd started for a service.
pub fn process_of(service: &str) -> String {
    systemctl(&["show", "--property=MainPID", "--value", service])
}

/// What another device says next.
pub fn reply(device: &mut UnixStream) -> Value {
    message::read(device).unwrap()
}

pub fn result(output: Output) -> Result<String, String> {
    let text = |bytes| String::from_utf8(bytes).unwrap();
    if output.status.success() {
        Ok(text(output.stdout))
    } else {
        Err(text(output.stderr))
    }
}

pub fn address(text: &str) -> &str {
    let (_, rest) = text.split_once("http://").unwrap();
    rest.split_whitespace().next().unwrap()
}

pub fn get(address: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address)?;
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}

/// Asks for a page as another user of this computer. Podman lends us the use of other
/// user numbers, and 0 stands for ourselves.
pub fn get_as(user: u32, address: &str) -> String {
    let (_, port) = address.rsplit_once(':').unwrap();
    let script = format!(
        "exec 3<>/dev/tcp/127.0.0.1/{port}; printf 'GET / HTTP/1.1\\r\\nHost: {address}\\r\\n\
         Connection: close\\r\\n\\r\\n' >&3; cat <&3"
    );
    let output = Command::new("podman")
        .args(["unshare", "setpriv", "--clear-groups"])
        .args([format!("--reuid={user}"), format!("--regid={user}")])
        .args(["bash", "-c", &script])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// A container image that is built from `BusyBox`, not downloaded.
pub struct Image {
    pub name: String,
}

impl Image {
    /// It runs `script`, and says that it listens on port 8080.
    pub fn new(name: &str, script: &str) -> Self {
        Self::with_settings(name, script, &[])
    }

    /// The same, and it has these settings as well.
    pub fn with_settings(name: &str, script: &str, settings: &[&str]) -> Self {
        let files = [
            ("app.sh", script),
            ("www/index.html", "<h1>My app</h1>"),
            ("data/index.html", "from the image\n"),
        ];
        let command = r#"CMD ["/bin/sh", "/app.sh"]"#;
        Self::with(
            name,
            &files,
            &[&[command, "EXPOSE 8080/tcp"], settings].concat(),
        )
    }

    /// It holds these files, which can be run, and has these settings.
    pub fn with(name: &str, contents: &[(&str, &str)], settings: &[&str]) -> Self {
        let name = format!("localhost/{name}");
        let files = tempfile::tempdir().unwrap();
        let path = |file: &str| files.path().join(file);
        fs::create_dir_all(path("bin")).unwrap();
        fs::copy("/usr/bin/busybox", path("bin/busybox")).unwrap();
        for tool in [
            "sh", "nc", "httpd", "sleep", "cp", "ip", "id", "wget", "cat", "mkdir", "touch",
        ] {
            std::os::unix::fs::symlink("busybox", path("bin").join(tool)).unwrap();
        }
        for (file, text) in contents {
            fs::create_dir_all(path(file).parent().unwrap()).unwrap();
            fs::write(path(file), text).unwrap();
            fs::set_permissions(path(file), Permissions::from_mode(0o755)).unwrap();
        }
        let archives = tempfile::tempdir().unwrap();
        let archive = archives.path().join("image.tar");
        let (archive, folder) = (archive.to_str().unwrap(), files.path().to_str().unwrap());
        let run = |program: &str, args: &[&str]| {
            result(Command::new(program).args(args).output().unwrap()).unwrap();
        };
        run("tar", &["-C", folder, "-cf", archive, "."]);
        let settings = settings.iter().flat_map(|setting| ["--change", setting]);
        let import: Vec<_> = ["import"].into_iter().chain(settings).collect();
        run("podman", &[&import[..], &[archive, &name]].concat());
        Self { name }
    }

    /// What identifies its exact contents.
    pub fn id(&self) -> String {
        let options = ["image", "inspect", "--format", "{{.Id}}", &self.name];
        let id = result(Command::new("podman").args(options).output().unwrap());
        id.unwrap().trim().to_owned()
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let mut remove = Command::new("podman");
        remove.args(["image", "rm", "--force", &self.name]);
        remove.output().ok();
    }
}

/// Writes a script that can be run at once. Another process writes it, because a
/// test that starts a program at the same time would inherit our open file, and
/// Linux refuses to run a file that is open for writing.
pub fn write_script(path: &Path, script: &str) {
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

/// Stand-ins for the tools of systemd that keep programs running after their user has
/// logged out. The real setting of this computer stays as it is.
pub struct Login {
    tools: TempDir,
}

impl Login {
    pub fn new() -> Self {
        let tools = tempfile::tempdir().unwrap();
        let systemctl = r#"#!/bin/sh
[ "$*" = "--user is-enabled --quiet sayw.service" ] || exec /usr/bin/systemctl "$@"
[ -e "$TOOLS/installed" ]
"#;
        let loginctl = r#"#!/bin/sh
me=$(id -u)
if [ -e "$TOOLS/refuses" ]; then echo "Access denied" >&2; exit 1; fi
case "$*" in
"show-user $me --property=Linger --value") [ -e "$TOOLS/lingers" ] && echo yes || echo no ;;
"enable-linger $me") touch "$TOOLS/lingers" ;;
"disable-linger $me") rm -f "$TOOLS/lingers" ;;
*) exit 2 ;;
esac
"#;
        write_script(&tools.path().join("systemctl"), systemctl);
        write_script(&tools.path().join("loginctl"), loginctl);
        Self { tools }
    }

    /// Makes a command use the stand-ins.
    pub fn stand_in<'a>(&self, command: &'a mut Command) -> &'a mut Command {
        let tools = self.tools.path();
        command
            .env("TOOLS", tools)
            .env("PATH", format!("{}:/usr/bin:/bin", tools.display()))
    }

    /// From now on, the package is installed.
    pub fn install(&self) {
        fs::write(self.tools.path().join("installed"), "").unwrap();
    }

    /// From now on, this user may not change the setting.
    pub fn refuse(&self) {
        fs::write(self.tools.path().join("refuses"), "").unwrap();
    }

    /// Whether programs of this user keep running.
    pub fn lingers(&self) -> bool {
        self.tools.path().join("lingers").exists()
    }
}

/// Keeps trying devices at home and one on the internet, and prints what it reaches.
const LOOKOUT: &str = r#"#!/bin/sh
try() { if nc -w 2 "$1" 8000 </dev/null >/dev/null 2>&1; then echo "$2=reached"; else echo "$2=blocked"; fi; }
trap 'exit 0' TERM
while :; do
    echo $(try 192.168.77.9 home; try 203.0.113.9 neighbour; try 198.51.100.9 internet)
    sleep 0.2 & wait $!
done
"#;

/// What it prints.
pub const REACHES_NOTHING: &str = "home=blocked neighbour=blocked internet=blocked";
pub const REACHES_INTERNET: &str = "home=blocked neighbour=blocked internet=reached";

/// The kernel's list of routes on a device that isn't connected yet, and what it adds later.
pub const NO_ROUTES: &str =
    "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n";
pub const WAY_OUT: &str = "home 00000000 014DA8C0 0003 0 0 0 00000000 0 0 0\n";

/// The real firewall tool, and one that fails once the network has arrived.
pub const NFT: &str = "#!/bin/sh\nexec /usr/sbin/nft \"$@\"\n";
pub const BROKEN_NFT: &str =
    "#!/bin/sh\n[ -e \"$TOOLS/now\" ] && exit 1\nexec /usr/sbin/nft \"$@\"\n";

/// Runs a container in a network that nobody else is in. Then a network arrives. One of
/// the neighbours there has a private address and one has a public address, and the way
/// to the internet leads past them. Prints what the container sees `BEFORE` and `AFTER`
/// that, which is nothing if it isn't running.
const LATE_NETWORK: &str = r#"
if [ -z "$GROUP" ]; then
    # The container needs a group that holds nothing else.
    group=/sys/fs/cgroup$(cut -d: -f3 /proc/self/cgroup)
    mkdir "$group/test" "$group/container"
    echo $$ > "$group/test/cgroup.procs"
    echo "+cpu +memory +pids" > "$group/cgroup.subtree_control"
    export GROUP=$group/container
    exec podman unshare unshare --net bash -c "$BASH_EXECUTION_STRING" lab "$@"
fi
ip link set lo up
( echo 0 > "$GROUP/cgroup.procs"; exec "$@" ) >&2 &
runner=$!
sees() { kill -0 $runner 2>/dev/null && tail --lines=1 "$TOOLS/log" 2>/dev/null | cut --delimiter=" " --fields=4-; }
until_sees() {
    for _ in {1..600}; do seen=$(sees); [ "$seen" = "$1" ] && break; sleep 0.1; done
    echo "$seen"
}
[ -n "$BEFORE" ] || sleep 2
until_sees "$BEFORE"
unshare --net sleep infinity & other=$!
while [ "$(readlink /proc/self/ns/net)" = "$(readlink /proc/$other/ns/net)" ]; do sleep 0.01; done
there() { nsenter --net --target $other "$@"; }
ip link add home type veth peer name home netns $other
there ip address add 192.168.77.9/24 dev home
there ip address add 203.0.113.9/24 dev home
there ip address add 198.51.100.9/32 dev home
there ip link set home up
there busybox nc -ll -p 8000 -e true &
ip address add 192.168.77.1/24 dev home
ip address add 203.0.113.1/24 dev home
touch "$TOOLS/now"
ip link set home up
ip route add default via 203.0.113.9
until_sees "$AFTER"
# If it isn't meant to see anything, it ends by itself.
[ -z "$AFTER" ] || kill $runner
wait $runner
podman rm --force --ignore --time=0 "$CONTAINER" >&2
podman volume rm --force "$CONTAINER" >&2
"#;

/// Runs a container of this program like that. `command` is what systemd would run, and
/// `prefix` is what comes before its name in the name of the container. `nft` is a script,
/// which can tell that the network is there from a file called `now`.
///
/// Returns what the container saw before and after the network arrived, and what went
/// wrong. It gets some time to see what is expected.
pub fn when_a_network_arrives(
    command: &[&str],
    prefix: &str,
    nft: &str,
    [before, after]: [&str; 2],
) -> (String, String) {
    let tools = tempfile::tempdir().unwrap();
    let folder = tools.path().display();
    write_script(&tools.path().join("nft"), nft);
    let name = format!("late{prefix}{}-{}", nft.len(), std::process::id()).replace('.', "-");
    let files = [
        ("app.sh", LOOKOUT),
        ("usr/local/bin/tailscaled", LOOKOUT),
        ("var/lib/tailscale/.keep", ""),
    ];
    let image = Image::with(&name, &files, &[r#"CMD ["/app.sh"]"#]);
    let mut lab = Command::new("systemd-run");
    lab.args(["--user", "--quiet", "--wait", "--collect", "--pipe"])
        .args(["--property=Delegate=yes", "--expand-environment=no"])
        // When it ends, everything that it has started ends with it.
        .arg("--property=RuntimeMaxSec=180")
        .arg(format!("--setenv=PATH={folder}:/usr/bin:/bin"))
        .arg(format!("--setenv=TOOLS={folder}"))
        .arg(format!("--setenv=CONTAINER={prefix}{name}"))
        .arg(format!("--setenv=BEFORE={before}"))
        .arg(format!("--setenv=AFTER={after}"))
        .args(["--", "bash", "-c", LATE_NETWORK, "lab"])
        .arg(env!("CARGO_BIN_EXE_sayw"))
        .args(command)
        .arg(format!("--image-id={}", image.id()))
        .arg(format!("--log={folder}/log"))
        .arg(&name);
    let output = lab.output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (text(output.stdout), text(output.stderr))
}

/// What an app does to serve a page, and to stop when asked. As a container's first
/// process, a program ignores that request unless it says otherwise.
pub const PAGE: &str = "trap 'exit 0' TERM; httpd -f -p 8080 -h /www & wait";

/// A command that is still running. It is ended after five minutes, because one that waits
/// for something by mistake would never let the test fail.
pub struct Running {
    program: Child,
    output: BufReader<ChildStdout>,
    _is_needed: Sender<()>,
}

impl Running {
    pub fn new(command: &mut Command) -> Self {
        let mut program = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(program.stdout.take().unwrap());
        let (is_needed, needed) = channel();
        let id = program.id().to_string();
        thread::spawn(move || {
            let waited = needed.recv_timeout(Duration::from_mins(5));
            if waited == Err(RecvTimeoutError::Timeout) {
                Command::new("kill").args(["-KILL", &id]).status().ok();
            }
        });
        Self {
            program,
            output,
            _is_needed: is_needed,
        }
    }

    /// Waits for a line that holds this, and returns what comes after it.
    pub fn after(&mut self, text: &str) -> String {
        let mut seen = String::new();
        loop {
            let start = seen.len();
            let length = self.output.read_line(&mut seen).unwrap();
            assert!(length != 0, "no {text:?} in {seen}\n{}", self.errors());
            let line = seen.get(start..).unwrap_or_default();
            if let Some((_, rest)) = line.split_once(text) {
                return rest.trim().to_owned();
            }
        }
    }

    /// What it has complained about, once it has ended.
    fn errors(&mut self) -> String {
        let mut errors = String::new();
        let said = self.program.stderr.as_mut().unwrap();
        said.read_to_string(&mut errors).unwrap();
        errors
    }

    pub fn type_line(&mut self, text: &str) {
        assert!(self.try_type_line(text));
    }

    /// Presses a key, and nothing after it.
    pub fn press(&mut self, key: char) {
        let input = self.program.stdin.as_mut().unwrap();
        write!(input, "{key}").unwrap();
    }

    /// Types something for a program that may have ended. Returns whether that worked.
    pub fn try_type_line(&mut self, text: &str) -> bool {
        let input = self.program.stdin.as_mut().unwrap();
        writeln!(input, "{text}").is_ok()
    }

    pub fn id(&self) -> u32 {
        self.program.id()
    }

    /// The programs that get Ctrl+C from a terminal, if the program has a group of its own.
    pub fn group(&self) -> Vec<u32> {
        let id = self.program.id().to_string();
        let found = Command::new("pgrep").args(["--pgroup", &id]).output();
        let found = String::from_utf8(found.unwrap().stdout).unwrap();
        found.lines().map(|id| id.parse().unwrap()).collect()
    }

    /// Sends a signal to the program and to everything that it has started, as a terminal
    /// does. It has to be in a process group of its own.
    pub fn signal(&self, name: &str) {
        let group = format!("-{}", self.program.id());
        let kill = Command::new("kill")
            .args(["-s", name, "--", &group])
            .status();
        assert!(kill.unwrap().success());
    }

    /// From now on, nobody can type anything.
    pub fn end_input(&mut self) {
        drop(self.program.stdin.take());
    }

    pub fn finish(mut self) -> Result<String, String> {
        let mut rest = String::new();
        self.output.read_to_string(&mut rest).unwrap();
        let mut output = self.program.wait_with_output().unwrap();
        output.stdout = rest.into_bytes();
        result(output)
    }
}

/// What comes before the code and the number that pair two devices, and in the question
/// at the end.
pub const CODE: &str = "sayw pair ";
pub const NUMBER: &str = "type this number: ";
pub const QUESTION: &str = "type yes";

/// Pairs two devices the way a person does. Each turns arguments into a command for that
/// device.
pub fn pair(shows_code: impl Fn(&[&str]) -> Command, uses_code: impl Fn(&[&str]) -> Command) {
    let mut one = Running::new(&mut shows_code(&["pair"]));
    let mut two = Running::new(&mut uses_code(&["pair", &one.after(CODE)]));
    one.type_line(&two.after(NUMBER));
    two.after(QUESTION);
    two.type_line("yes");
    one.finish().unwrap();
    two.finish().unwrap();
}
