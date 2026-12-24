//! Sets up boards with the `sayw` program. Needs a systemd user session.
//!
//! The board is this same computer. It has no commands but harmless ones and stand-ins for
//! those that change something, so nothing here can touch the real system.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    env, fs,
    io::{Read, Write},
    net::TcpListener,
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use common::{Device, Running, result, write_script};
use tempfile::TempDir;

/// What a board has besides the stand-ins. None of these changes anything by itself.
const HARMLESS: [&str; 17] = [
    "cat", "cut", "echo", "env", "find", "grep", "head", "id", "mktemp", "od", "rm", "sed", "sh",
    "sleep", "touch", "tr", "wc",
];

/// Lets the board's own user in over USB, as Android's tool does for an Arduino UNO Q. It
/// talks to the board through a helper in the background.
const ADB: &str = r#"#!/bin/sh
echo "adb $*" >> "$BOARD/adb"
[ "$1" = -L ] || { echo "it would use any helper" >&2; exit 2; }
helper=$2
shift 2
case "$*" in
"server nodaemon")
    echo $$ > "$BOARD/helper"
    exec perl -MIO::Socket::UNIX -e '
        my $door = IO::Socket::UNIX->new(Local => shift, Listen => 5) or die "$!\n";
        sleep 600' "${helper#localfilesystem:}"
    ;;
kill-server)
    kill "$(cat "$BOARD/helper")"
    exit
    ;;
esac
[ "$1 $2" = "-s UNOQ1234" ] || { echo "error: device '$2' not found" >&2; exit 1; }
shift 2
[ ! -e "$BOARD/unplugged" ] || { cat "$BOARD/unplugged" >&2; exit 1; }
case "$1" in
get-state) [ ! -e "$BOARD/state" ] && echo device || cat "$BOARD/state" ;;
shell)
    [ "$2" = -T ] || exit 2
    shift 2
    if [ -e "$BOARD/loses-the-end" ]; then
        head -c 1000 | "$BOARD/sign-in" "$*"
    else
        exec "$BOARD/sign-in" "$*"
    fi
    ;;
*) exit 2 ;;
esac
"#;

/// Lets the same user in over the network.
const SSH: &str = r#"#!/bin/sh
echo "ssh $*" >> "$BOARD/ssh"
for last in "$@"; do :; done
case " $* " in
*" -O exit "*) exit 0 ;;
*" -N "*)
    [ "$last" = pi@board.local ] && exit 0
    echo "ssh: Could not resolve hostname $last" >&2
    exit 255
    ;;
esac
exec "$BOARD/sign-in" "$last"
"#;

/// Runs a line the way the board's shell does.
const SIGN_IN: &str = r#"#!/bin/sh
echo "$1" >> "$BOARD/lines"
echo "Welcome back!"
exec env -i BOARD="$BOARD" PATH="$BOARD/tools" TMPDIR="$BOARD/tmp" \
    NETWORKS="$BOARD/networks" sh -c "$1"
"#;

/// The stand-ins on the board. What they know about it is in files.
const TOOLS: [(&str, &str); 12] = [
    (
        "apt-get",
        r#"[ -n "$ADMIN" ] || { echo "E: are you root?" >&2; exit 100; }
echo "apt-get $*" >> "$BOARD/changes"
[ -e "$BOARD/network" ] || { echo "E: no network" >&2; exit 100; }
if [ -e "$BOARD/is-busy" ]; then
    rm "$BOARD/is-busy"
    echo "E: Could not get lock /var/lib/dpkg/lock-frontend. It is held by process 7 (apt-get)" >&2
    exit 100
fi
for last in "$@"; do :; done
case "$last" in
update) ;;
/*.deb)
    if [ -e "$BOARD/is-full" ]; then
        printf 'Reading package lists...\nE: You do not have enough free space.\n' >&2
        exit 100
    fi
    if [ -e "$BOARD/was-interrupted" ]; then
        echo "E: dpkg was interrupted, you must manually run 'dpkg --configure -a'" >&2
        exit 100
    fi
    cat "$last" > "$BOARD/installed"
    ;;
*) exit 100 ;;
esac"#,
    ),
    (
        "arduino-passwd",
        r#"[ -n "$ADMIN" ] || exit 1
cat > "$BOARD/password"
rm "$BOARD/must-choose-a-password""#,
    ),
    (
        "dpkg",
        r#"case "$*" in
--print-architecture) cat "$BOARD/architecture" ;;
"--configure --pending") [ -n "$ADMIN" ] && rm -f "$BOARD/was-interrupted" ;;
*) exit 2 ;;
esac"#,
    ),
    (
        "dpkg-deb",
        r#"[ "$1" = --field ] || exit 2
grep --text -m 3 -E "^(Package|Version|Architecture): " "$2" ||
    { echo "dpkg-deb: error: '$2' is not a Debian format archive" >&2; exit 2; }"#,
    ),
    (
        "dpkg-query",
        r#"[ -e "$BOARD/installed" ] || { echo "dpkg-query: no packages found" >&2; exit 1; }
echo "installed $(sed -n 's/^Version: //p' "$BOARD/installed")""#,
    ),
    (
        "ip",
        r#"[ ! -e "$BOARD/network" ] || echo "default via 192.168.1.1 dev wlan0""#,
    ),
    (
        "loginctl",
        r#"case "$1" in
show-user) [ -e "$BOARD/lingers" ] && echo yes || exit 1 ;;
enable-linger) [ -n "$ADMIN" ] && touch "$BOARD/lingers" ;;
*) exit 2 ;;
esac"#,
    ),
    (
        "nmcli",
        r#"[ -n "$ADMIN" ] || { echo "Error: not authorized" >&2; exit 4; }
echo "nmcli $*" >> "$BOARD/changes"
case "$*" in
"radio wifi on") ;;
*"device wifi list"*) cat "$BOARD/nearby" ;;
"connection load $NETWORKS/"*) [ -f "$3" ] && echo "$3" > "$BOARD/loaded" ;;
*"connection "*" uuid "*)
    network=$(cat "$BOARD/loaded")
    for last in "$@"; do :; done
    grep -qx "uuid=$last" "$network" || { echo "Error: unknown connection '$last'." >&2; exit 10; }
    case "$*" in
    *"connection up"*) ;;
    "connection delete"*) rm "$network"; exit ;;
    *) exit 2 ;;
    esac
    if grep -q "^key-mgmt=" "$network" && ! grep -qxF 'psk=\sright\\password' "$network"; then
        echo "Error: Connection activation failed: Secrets were required, but not provided." >&2
        exit 4
    fi
    touch "$BOARD/network"
    ;;
*) exit 2 ;;
esac"#,
    ),
    (
        "passwd",
        r#"[ "$*" = --status ] || exit 2
[ -e "$BOARD/must-choose-a-password" ] &&
    echo "arduino NP 1970-01-01 0 99999 7 -1" || echo "arduino P 2026-12-01 0 99999 7 -1""#,
    ),
    (
        "sudo",
        r#"asks=yes reads=no
while :; do
    case "$1" in
    -n) asks=no ;;
    -S) reads=yes ;;
    -k) rm -f "$BOARD/sudo-remembers" ;;
    -p) shift ;;
    --) shift; break ;;
    *) break ;;
    esac
    shift
done
if [ ! -e "$BOARD/sudo-is-free" ] && [ ! -e "$BOARD/sudo-remembers" ] &&
    [ "$1" != arduino-passwd ]; then
    [ $asks = yes ] || { echo "sudo: a password is required" >&2; exit 1; }
    [ $reads = yes ] || { echo "sudo: a terminal is required" >&2; exit 1; }
    IFS= read -r password
    if [ -e "$BOARD/must-choose-a-password" ] || [ "$password" != "$(cat "$BOARD/password")" ]; then
        echo "Sorry, try again." >&2
        exit 1
    fi
    touch "$BOARD/sudo-remembers"
fi
exec env ADMIN=yes "$@""#,
    ),
    (
        "systemctl",
        r#"[ "$1" = --user ] || exit 2
exec /usr/bin/systemctl "$@""#,
    ),
    ("timedatectl", "echo yes"),
];

/// A board that is on the desk, but nothing more.
struct Board {
    device: Device,
    /// Its programs, and files that say what it is like.
    folder: TempDir,
    /// What the other device sees of it.
    outside: TempDir,
}

impl Board {
    /// One that was signed in to before, and has a network.
    fn new() -> Self {
        let device = Device::new("board");
        let (folder, outside) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let tools = folder.path().join("tools");
        fs::create_dir(&tools).unwrap();
        fs::create_dir(folder.path().join("tmp")).unwrap();
        fs::create_dir(folder.path().join("networks")).unwrap();
        for tool in HARMLESS {
            symlink(Path::new("/usr/bin").join(tool), tools.join(tool)).unwrap();
        }
        for (tool, script) in TOOLS {
            write_script(&tools.join(tool), &format!("#!/bin/sh\n{script}\n"));
        }
        let state = device.state.path().display();
        let sayw = format!(
            "#!/bin/sh\n[ -e \"$BOARD/installed\" ] || exit 127\n\
             export XDG_STATE_HOME={state} SAYW_ONLY_THIS_DEVICE=1 PATH=/usr/bin:/bin\n\
             exec {} \"$@\"\n",
            env!("CARGO_BIN_EXE_sayw")
        );
        write_script(&tools.join("sayw"), &sayw);
        write_script(&folder.path().join("sign-in"), SIGN_IN);
        write_script(&outside.path().join("adb"), ADB);
        write_script(&outside.path().join("ssh"), SSH);
        fs::create_dir(outside.path().join("usb")).unwrap();
        let board = Self {
            device,
            folder,
            outside,
        };
        board.note("architecture", "arm64\n");
        board.note("password", "board password\n");
        board.note("network", "");
        board
    }

    /// An Arduino UNO Q that was never used, on USB.
    fn unused_uno_q() -> Self {
        let board = Self::new();
        board.plug_in("1-3", "UNOQ1234");
        board.note("must-choose-a-password", "");
        fs::remove_file(board.folder.path().join("network")).unwrap();
        board.note(
            "nearby",
            "87:WPA2:Home\n64:WPA2 WPA3:Caf\u{e9}\\: upstairs\n64::Guests\n50:WPA2 802.1X:Office\n\
             41:WPA2:\n33:WPA2:Home\n",
        );
        board
    }

    /// Shows the board to the other device the way Linux does.
    fn plug_in(&self, port: &str, serial: &str) {
        let folder = self.outside.path().join("usb").join(port);
        fs::create_dir(&folder).unwrap();
        for (name, value) in [
            ("idVendor", "2341"),
            ("idProduct", "0078"),
            ("serial", serial),
        ] {
            fs::write(folder.join(name), format!("{value}\n")).unwrap();
        }
    }

    fn note(&self, name: &str, text: &str) {
        fs::write(self.folder.path().join(name), text).unwrap();
    }

    /// What is written down about the board.
    fn knows(&self, name: &str) -> Option<Vec<u8>> {
        fs::read(self.folder.path().join(name)).ok()
    }

    fn text(&self, name: &str) -> String {
        String::from_utf8(self.knows(name).unwrap()).unwrap()
    }

    /// The first line of each command that Android's tool was given.
    fn uses_of_adb(&self) -> Vec<String> {
        let used = self.text("adb");
        let first = used.lines().filter(|line| line.starts_with("adb "));
        first.map(str::to_owned).collect()
    }

    /// Something that only looks like a package, with bytes that no text has.
    fn package(&self, version: &str, architecture: &str) -> PathBuf {
        let path = self.outside.path().join(format!("{version}.deb"));
        let about = format!("Package: sayw\nVersion: {version}\nArchitecture: {architecture}\n");
        let odd = (0..=255).cycle().take(300_000);
        fs::write(&path, about.bytes().chain(odd).collect::<Vec<u8>>()).unwrap();
        path
    }

    /// Sets it up from another device.
    fn setup(&self, from: &Device, args: &[&str]) -> Command {
        let mut command = from.command(&["setup"]);
        let outside = self.outside.path();
        command
            .args(args)
            .arg("--usb")
            .arg(outside.join("usb"))
            .env("BOARD", self.folder.path())
            // Nobody listens there, whatever runs on this computer.
            .env("ANDROID_ADB_SERVER_PORT", "1")
            .env("PATH", format!("{}:/usr/bin:/bin", outside.display()));
        command
    }
}

#[test]
fn a_new_board_is_ready_after_a_few_questions() {
    let (laptop, board) = (Device::new("laptop"), Board::unused_uno_q());
    let package = board.package("1.0", "arm64");
    let mut setup = board.setup(&laptop, &["--package", package.to_str().unwrap()]);
    let mut setup = Running::new(&mut setup);
    setup.after("Found an Arduino UNO Q");

    setup.after("New password");
    setup.type_line("too few");
    setup.after("at least 8");
    setup.type_line("a new password");
    setup.after("Repeat");
    setup.type_line("a now password");
    setup.after("differ");
    setup.type_line("a new password");
    setup.after("Repeat");
    setup.type_line("a new password");

    // Each network once, the strongest first, and none that asks for more than a password.
    assert_eq!(setup.after("  1  "), "Home");
    assert_eq!(setup.after("  2  "), "Caf\u{e9}: upstairs");
    assert_eq!(setup.after("  3  "), "Guests (no password)");
    setup.after("Type the number");
    setup.type_line("7");
    setup.after("Type the number");
    setup.type_line("2");
    setup.after("Password of Caf\u{e9}: upstairs");
    setup.type_line(" right password");
    setup.after("couldn't connect");
    setup.after("Type the number");
    setup.type_line("2");
    setup.after("Password of Caf\u{e9}: upstairs");
    // A space at the beginning and a backslash mean something else in some places.
    setup.type_line(" right\\password");
    setup.after("Installing sayw 1.0");
    let text = setup.finish().unwrap();
    assert!(text.contains("board is ready"), "{text}");
    assert!(text.contains("give a server up to"), "{text}");
    assert!(text.contains("--on board"), "{text}");

    assert_eq!(board.text("password"), "a new password\n");
    // What was tried with a wrong password would only get in the way.
    let networks = fs::read_dir(board.folder.path().join("networks")).unwrap();
    let networks: Vec<_> = networks.map(|network| network.unwrap()).collect();
    assert_eq!(networks.len(), 1);
    // It has the password, so nobody else may read it.
    let mode = networks[0].metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let network = fs::read_to_string(networks[0].path()).unwrap();
    for line in [
        "type=wifi",
        "id=Caf\u{e9}: upstairs",
        "ssid=67;97;102;195;169;58;32;117;112;115;116;97;105;114;115;",
        "key-mgmt=wpa-psk",
    ] {
        assert!(network.lines().any(|found| found == line), "{line}");
    }
    assert_eq!(board.knows("installed"), Some(fs::read(package).unwrap()));
    assert!(board.knows("lingers").is_some());
    let text = laptop.sayw_on("board", &["list"]).unwrap();
    assert!(text.contains("no servers"), "{text}");
    let text = board.device.sayw(&["devices"]).unwrap();
    assert!(text.contains("sayw revoke laptop"), "{text}");
    // Everyone on either device can see how a program was started.
    for seen in ["adb", "lines", "changes"] {
        let seen = board.text(seen);
        assert!(
            !seen.contains("new password") && !seen.contains("right"),
            "{seen}"
        );
    }
    // Others on the laptop could use the board through a helper that they can reach, or
    // pretend to be one.
    let used = board.uses_of_adb();
    let ours = |used: &String| used.starts_with("adb -L localfilesystem:/");
    assert!(used.iter().all(ours), "{used:?}");
    let helper = format!("/proc/{}", board.text("helper").trim());
    assert!(!Path::new(&helper).exists(), "it is still running");
}

/// Only one helper can have the board. Arduino's own app leaves one running, for example.
#[test]
fn it_uses_a_helper_that_already_runs() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    let package = board.package("1.0", "arm64");
    fs::copy(&package, board.folder.path().join("installed")).unwrap();
    board.note("lingers", "");
    board.plug_in("1-3", "UNOQ1234");
    let helper = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = helper.local_addr().unwrap().port();
    thread::spawn(move || {
        for client in helper.incoming() {
            let mut client = client.unwrap();
            let mut question = [0; 16];
            client.read_exact(&mut question).unwrap();
            assert_eq!(&question, b"000chost:version");
            client.write_all(b"OKAY00040029").unwrap();
        }
    });
    let mut setup = board.setup(&laptop, &[]);
    setup.env("ANDROID_ADB_SERVER_PORT", port.to_string());
    let text = result(setup.output().unwrap()).unwrap();
    assert!(text.contains("board is ready"), "{text}");
    let used = board.uses_of_adb();
    let theirs = format!("adb -L tcp:127.0.0.1:{port} -s ");
    assert!(
        used.iter().all(|used| used.starts_with(&theirs)),
        "{used:?}"
    );
}

#[test]
fn an_open_network_needs_no_password() {
    let (laptop, board) = (Device::new("laptop"), Board::unused_uno_q());
    fs::remove_file(board.folder.path().join("must-choose-a-password")).unwrap();
    let package = board.package("1.0", "arm64");
    let mut setup = board.setup(&laptop, &["--package", package.to_str().unwrap()]);
    let mut setup = Running::new(&mut setup);
    setup.after("Password of");
    setup.type_line("board password");
    assert_eq!(setup.after("  3  "), "Guests (no password)");
    setup.after("Type the number");
    // Nothing is found by this, so it looks again.
    setup.type_line("");
    setup.after("Type the number");
    setup.type_line("3");
    assert_eq!(setup.after("Connecting the board to "), "Guests.");
    setup.after("It is connected");
    let text = setup.finish().unwrap();
    assert!(text.contains("board is ready"), "{text}");
}

/// It may have moved to another home, for example.
#[test]
fn a_board_without_a_network_gets_one() {
    let (laptop, board) = (Device::new("laptop"), Board::unused_uno_q());
    fs::remove_file(board.folder.path().join("must-choose-a-password")).unwrap();
    board.note("sudo-is-free", "");
    board.note("lingers", "");
    let package = board.package("1.0", "arm64");
    fs::copy(&package, board.folder.path().join("installed")).unwrap();
    let mut setup = Running::new(&mut board.setup(&laptop, &[]));
    setup.after("Type the number");
    // Nobody is there.
    setup.end_input();
    let error = setup.finish().unwrap_err();
    assert!(error.contains("isn't connected to a network"), "{error}");

    let mut setup = Running::new(&mut board.setup(&laptop, &[]));
    setup.after("Type the number");
    setup.type_line("3");
    let text = setup.finish().unwrap();
    assert!(text.contains("board is ready"), "{text}");
    assert!(board.knows("network").is_some());
}

#[test]
fn a_board_with_everything_is_only_paired() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    let package = board.package("1.0", "arm64");
    fs::copy(&package, board.folder.path().join("installed")).unwrap();
    board.note("lingers", "");
    let options = ["pi@board.local", "--package", package.to_str().unwrap()];
    // Nothing is asked, so nobody has to type anything.
    for args in [&options[..1], &options] {
        let output = board.setup(&laptop, args).output().unwrap();
        let text = result(output).unwrap();
        assert!(text.contains("board is ready"), "{text}");
        assert!(!text.contains("Installing"), "{text}");
    }
    assert_eq!(board.knows("changes"), None);
    // Nobody else can sign in with the connection of the setup afterwards.
    let last = board.text("ssh");
    let last = last.lines().next_back().unwrap();
    assert!(last.ends_with(" -O exit -- pi@board.local"), "{last}");
    let text = laptop.sayw(&["devices"]).unwrap();
    assert_eq!(text.matches("is connected").count(), 1, "{text}");
}

/// Nothing is asked and nothing changes if it can't work anyway.
#[test]
fn it_says_what_is_missing_before_it_changes_anything() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    let set_up = |args: &[&str]| result(board.setup(&laptop, args).output().unwrap()).unwrap_err();
    let error = set_up(&[]);
    assert!(error.contains("no Arduino UNO Q"), "{error}");
    let error = set_up(&["pi@elsewhere.local"]);
    assert!(error.contains("Could not resolve hostname"), "{error}");
    let error = set_up(&["-oProxyCommand=x"]);
    assert!(error.contains("sayw"), "{error}");
    let error = set_up(&["a b"]);
    assert!(error.contains("pi@raspberrypi.local"), "{error}");

    let on_board = |package: &Path| {
        let package = package.to_str().unwrap();
        set_up(&["pi@board.local", "--package", package])
    };
    board.note("architecture", "");
    let error = set_up(&["pi@board.local"]);
    assert!(error.contains("needs Debian"), "{error}");
    board.note("architecture", "arm64\n");
    let error = set_up(&["pi@board.local"]);
    assert!(error.contains("--package sayw_"), "{error}");
    assert!(error.contains("_arm64.deb"), "{error}");
    let error = on_board(&board.package("1.0", "amd64"));
    assert!(error.contains("is for amd64"), "{error}");
    let odd = board.outside.path().join("notes.txt");
    fs::write(&odd, "something else").unwrap();
    let error = on_board(&odd);
    assert!(error.contains("isn't a package"), "{error}");
    let error = on_board(&board.outside.path().join("nowhere.deb"));
    assert!(error.contains("nowhere.deb"), "{error}");

    board.plug_in("1-3", "UNOQ1234");
    board.plug_in("1-4", "UNOQ5678");
    let error = set_up(&[]);
    assert!(error.contains("several boards"), "{error}");
    fs::remove_file(board.outside.path().join("adb")).unwrap();
    fs::remove_dir_all(board.outside.path().join("usb/1-4")).unwrap();
    let mut setup = board.setup(&laptop, &[]);
    setup.env("PATH", board.outside.path());
    let error = result(setup.output().unwrap()).unwrap_err();
    assert!(error.contains("sudo apt install adb"), "{error}");

    assert_eq!(board.knows("changes"), None);
    assert_eq!(
        laptop.sayw(&["devices"]).unwrap().matches("board").count(),
        0
    );
}

#[test]
fn it_needs_the_password_of_the_board() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    let package = board.package("1.0", "arm64");
    let options = ["pi@board.local", "--package", package.to_str().unwrap()];
    let set_up = || Running::new(&mut board.setup(&laptop, &options));
    let mut setup = set_up();
    for wrong in ["wrong", "board  password", "Board password"] {
        setup.after("Password of");
        setup.type_line(wrong);
        setup.after("isn't the password");
    }
    let error = setup.finish().unwrap_err();
    assert!(error.contains("needs the password"), "{error}");
    let mut setup = set_up();
    setup.after("Password of");
    setup.end_input();
    let error = setup.finish().unwrap_err();
    assert!(error.contains("needs the password"), "{error}");
    assert_eq!(board.knows("changes"), None);

    let mut setup = set_up();
    setup.after("Password of");
    setup.type_line("board password");
    setup.finish().unwrap();
    assert!(board.knows("installed").is_some());
    // Some boards ask for none.
    board.note("sudo-is-free", "");
    fs::remove_file(board.folder.path().join("lingers")).unwrap();
    set_up().finish().unwrap();
    assert!(board.knows("lingers").is_some());
}

#[test]
fn it_can_be_repeated_after_something_went_wrong() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    let package = board.package("1.0", "arm64");
    let options = ["pi@board.local", "--package", package.to_str().unwrap()];
    let set_up = || result(board.setup(&laptop, &options).output().unwrap());
    board.note("sudo-is-free", "");
    board.note("is-full", "");
    let error = set_up().unwrap_err();
    assert!(error.contains("not have enough free space"), "{error}");
    assert!(board.knows("lingers").is_none());
    let folder = board.text("changes");
    let folder = Path::new(folder.trim().rsplit(' ').next().unwrap());
    assert!(folder.ends_with("sayw.deb"), "{}", folder.display());
    assert!(!folder.parent().unwrap().exists(), "nobody needs it now");

    fs::remove_file(board.folder.path().join("is-full")).unwrap();
    // It lost its power while it installed something, and is busy with something else now.
    board.note("was-interrupted", "");
    board.note("is-busy", "");
    let text = set_up().unwrap();
    assert!(text.contains("board is ready"), "{text}");

    // A newer version later on.
    let newer = board.package("1.1", "arm64");
    let options = ["pi@board.local", "--package", newer.to_str().unwrap()];
    let text = result(board.setup(&laptop, &options).output().unwrap()).unwrap();
    assert!(text.contains("Installing sayw 1.1"), "{text}");
    assert_eq!(board.knows("installed"), Some(fs::read(newer).unwrap()));
    // It would rather fail than remove something else from the board.
    let changes = board.text("changes");
    let mut installs = changes.lines().filter(|line| line.contains(" install "));
    assert!(installs.all(|line| line.contains(" --no-remove install ")));
}

#[test]
fn it_notices_when_the_board_is_unplugged() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    board.plug_in("1-3", "UNOQ1234");
    let package = board.package("1.0", "arm64");
    let mut setup = board.setup(&laptop, &["--package", package.to_str().unwrap()]);
    let mut setup = Running::new(&mut setup);
    setup.after("Password of");
    // The last words of the board come this way, too.
    let words = "Bye!\u{1b}[2J\nerror: device 'UNOQ1234' not found\n";
    board.note("unplugged", words);
    setup.type_line("board password");
    let error = setup.finish().unwrap_err();
    assert!(error.contains("connection to the board"), "{error}");
    assert!(error.contains("device 'UNOQ1234' not found"), "{error}");
    assert!(!error.contains('\u{1b}'), "it can control the terminal");
}

#[test]
fn it_notices_when_the_package_does_not_arrive_in_full() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    board.plug_in("1-3", "UNOQ1234");
    board.note("sudo-is-free", "");
    board.note("loses-the-end", "");
    let package = board.package("1.0", "arm64");
    let mut setup = board.setup(&laptop, &["--package", package.to_str().unwrap()]);
    let error = result(setup.output().unwrap()).unwrap_err();
    assert!(error.contains("didn't arrive in full"), "{error}");
    assert_eq!(board.knows("changes"), None);
}

/// Linux lets only the administrator use most of what is connected over USB.
#[test]
fn it_says_how_to_get_access_to_usb() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    board.plug_in("1-3", "UNOQ1234");
    board.note(
        "state",
        "no permissions (missing udev rules? user is in the plugdev group); see \
         [http://developer.android.com/tools/device.html]\n",
    );
    let started = Instant::now();
    let error = result(board.setup(&laptop, &[]).output().unwrap()).unwrap_err();
    assert!(error.contains("isn't allowed to use the board"), "{error}");
    assert!(error.contains("plug it in again"), "{error}");
    // Waiting doesn't change that.
    assert!(started.elapsed() < Duration::from_secs(30));
}

/// The cable can be pulled out, or the user presses Ctrl+C. Nobody can tidy up then.
#[test]
fn the_next_setup_tidies_up_after_an_interrupted_one() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    let package = board.package("1.0", "arm64");
    let options = ["pi@board.local", "--package", package.to_str().unwrap()];
    let mut setup = Running::new(board.setup(&laptop, &options).process_group(0));
    setup.after("Password of");
    let place = env::var("XDG_RUNTIME_DIR").unwrap();
    let place = Path::new(&place).join(format!("sayw-setup-{}", setup.id()));
    assert!(place.exists());
    let on_board = || {
        let left = fs::read_dir(board.folder.path().join("tmp")).unwrap();
        left.count()
    };
    assert_eq!(on_board(), 1, "the package");
    setup.signal("KILL");
    setup.finish().unwrap_err();

    board.note("sudo-is-free", "");
    result(board.setup(&laptop, &options).output().unwrap()).unwrap();
    assert!(!place.exists());
    assert_eq!(on_board(), 0);
}

/// Someone could look over the user's shoulder, or scroll back later.
#[test]
fn a_terminal_does_not_show_passwords() {
    let (laptop, board) = (Device::new("laptop"), Board::new());
    let package = board.package("1.0", "arm64");
    let set_up = |script: &str| {
        // This gives the command a terminal of its own.
        let mut terminal = Command::new("script");
        let setup = board.setup(&laptop, &[]);
        let variables = setup
            .get_envs()
            .filter_map(|(name, value)| Some((name, value?)));
        terminal
            .args(["--quiet", "--return", "--command", script, "/dev/null"])
            .envs(variables)
            .env("SAYW", env!("CARGO_BIN_EXE_sayw"))
            .env("PACKAGE", &package);
        Running::new(&mut terminal)
    };
    let command = r#""$SAYW" setup pi@board.local --package "$PACKAGE""#;
    let mut setup = set_up(command);
    setup.after("Password of");
    setup.type_line("board password");
    let text = setup.finish().unwrap();
    assert!(text.contains("board is ready"), "{text}");
    assert!(!text.contains("board password"), "{text}");

    // Whoever cancels it can see again what they type.
    for forgotten in ["lingers", "sudo-remembers"] {
        fs::remove_file(board.folder.path().join(forgotten)).unwrap();
    }
    let mut setup = set_up(&format!("trap : INT; {command}; echo ended=$?; stty -a"));
    setup.after("Password of");
    setup.type_line("\u{3}");
    assert_eq!(setup.after("ended="), "130");
    let text = setup.finish().unwrap();
    assert!(text.split_whitespace().any(|word| word == "echo"), "{text}");
}
