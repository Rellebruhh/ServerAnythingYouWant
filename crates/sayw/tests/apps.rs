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

use sayw_runtime::container;

use common::{
    BROKEN_NFT, Image, NFT, PAGE, REACHES_INTERNET, REACHES_NOTHING, Running, address, result,
    wait_until, when_a_network_arrives, write_script,
};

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
        Self::with(name, script, &[])
    }

    /// The same, and its image has these settings as well.
    fn with(name: &str, script: &str, settings: &[&str]) -> Self {
        let app = format!("test-{name}-{}", std::process::id());
        let image = Image::with_settings(&app, script, settings);
        Self { app, image }
    }

    fn command(args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sayw"));
        command.args(args).env("XDG_STATE_HOME", SETTINGS);
        command
    }

    fn sayw(args: &[&str]) -> Result<String, String> {
        result(Self::command(args).output().unwrap())
    }

    fn run(&self) -> Result<String, String> {
        self.run_keeping(&[])
    }

    /// Runs the app, which keeps these folders besides those that its image declares.
    fn run_keeping(&self, folders: &[&str]) -> Result<String, String> {
        let image = &self.image.name;
        let run = ["run", &self.app, "--app", image, "--ram", "256MB"];
        let keep = folders.iter().flat_map(|folder| ["--keep", folder]);
        Self::sayw(&run.into_iter().chain(keep).collect::<Vec<_>>())
    }

    /// Which numbers of this account the users in its container have.
    fn numbers(&self) -> String {
        let name = format!("sayw-{}", self.app);
        let options = ["inspect", "--format={{json .HostConfig.IDMappings}}", &name];
        text(&run("podman", &options))
    }

    /// Removes the app. If it has files, this types something to answer the question.
    fn remove(&self, typed: &str) -> Result<String, String> {
        let mut remove = Running::new(&mut Self::command(&["remove", &self.app]));
        // It may have ended already, because there was nothing to ask.
        remove.try_type_line(typed);
        remove.finish()
    }

    /// Gives its image another version. The earlier one stays, under another name. Both are
    /// deleted together with the result.
    fn new_version(&self, script: &str, settings: &[&str]) -> [Image; 2] {
        let earlier = Image {
            name: format!("{}-earlier", self.image.name),
        };
        text(&run("podman", &["tag", &self.image.name, &earlier.name]));
        [earlier, Image::with_settings(&self.app, script, settings)]
    }

    fn update(&self, options: &[&str]) -> Result<String, String> {
        Self::sayw(&[&["update", &self.app], options].concat())
    }

    /// The volumes with its files.
    fn volumes(&self) -> String {
        let filter = format!("--filter=name=sayw.files-{}", self.app);
        text(&run("podman", &["volume", "ls", "--quiet", &filter]))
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
        let error = self.remove(&self.app).err().unwrap_or_default();
        // Many tests have removed it already.
        let is_gone = error.is_empty() || error.contains("no server called");
        assert!(is_gone || thread::panicking(), "{error}");
    }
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
    let says = format!("Starting {}. This can take a few minutes.\n", user.app);
    assert!(started.starts_with(&says), "{started}");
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

/// Homes use private addresses, which are always blocked. Some offices and schools don't.
#[test]
#[ignore = "needs Podman"]
fn an_app_cannot_reach_a_network_that_the_device_joins_later() {
    let app = ["internal-app", "--port=8080", "--app-port=8080"];
    let arrives = |nft, seen| when_a_network_arrives(&app, "sayw-", nft, seen);
    let seen = [REACHES_NOTHING, REACHES_INTERNET];
    let (saw, errors) = arrives(NFT, seen);
    assert_eq!(saw.lines().collect::<Vec<_>>(), seen, "{errors}");

    // If the network can't be blocked, the app has to go.
    let seen = [REACHES_NOTHING, ""];
    let (saw, errors) = arrives(BROKEN_NFT, seen);
    assert_eq!(saw.lines().collect::<Vec<_>>(), seen, "{errors}");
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

/// Notes each start in two folders, and shows the first one.
const NOTES: &str = r"
echo started >> /data/index.html || exit 1
echo started >> /new/place/index.html || exit 1
trap 'exit 0' TERM
httpd -f -p 8080 -h /data & wait
";

#[test]
#[ignore = "needs Podman"]
fn an_app_keeps_its_files_until_the_user_deletes_them() {
    let user = User::with("notes", NOTES, &["VOLUME /data"]);
    // The image doesn't declare the second folder, and doesn't even have it.
    let first_start = || user.run_keeping(&["/new/place", "/data"]).unwrap();
    let text_after = first_start();
    let says = "It keeps its files in /data, /new/place.";
    assert!(text_after.contains(says), "{text_after}");
    let page = get(address(&text_after)).unwrap();
    assert!(page.ends_with("from the image\nstarted\n"));
    let notes = || {
        let container = format!("sayw-{}", user.app);
        ["/data/index.html", "/new/place/index.html"]
            .map(|file| text(&run("podman", &["exec", &container, "cat", file])))
    };
    let started = |times| {
        let notes = "started\n".repeat(times);
        [format!("from the image\n{notes}"), notes]
    };
    assert_eq!(notes(), started(1));

    User::sayw(&["stop", &user.app]).unwrap();
    // They belong to other users if they come from a copy that another device has made.
    for volume in user.volumes().lines() {
        let about = ["volume", "inspect", "--format={{.Mountpoint}}", volume];
        let folder = text(&run("podman", &about));
        let give_away = ["unshare", "chown", "--recursive", "7:7", folder.trim()];
        assert!(run("podman", &give_away).status.success());
    }
    User::sayw(&["start", &user.app]).unwrap();
    assert_eq!(notes(), started(2));
    let service = format!("sayw-{}.service", user.app);
    let crash = ["--user", "kill", "--signal=KILL", &service];
    assert!(run("systemctl", &crash).status.success());
    wait_until("it has failed", || user.listed().contains("failed "));
    User::sayw(&["start", &user.app]).unwrap();
    assert_eq!(notes(), started(3));

    for typed in ["", "yes"] {
        let error = user.remove(typed).unwrap_err();
        assert!(error.contains("is still there"), "{error}");
    }
    assert_eq!(notes(), started(3));
    // Another app's name may begin with the name of this one, and users make copies.
    let others = ["-2.1", ".backup"].map(|end| format!("sayw.files-{}{end}", user.app));
    for volume in &others {
        text(&run("podman", &["volume", "create", volume]));
    }
    let removed = user.remove(&user.app).unwrap();
    let says = "Its files on this device are deleted";
    assert!(removed.contains(says), "{removed}");
    assert_eq!(user.volumes().lines().collect::<Vec<_>>(), others);
    text(&run("podman", &["volume", "rm", &others[0], &others[1]]));
    // Whoever takes the name next gets nothing of it.
    first_start();
    assert_eq!(notes(), started(1));
}

/// The way that the README describes.
#[test]
#[ignore = "needs Podman"]
fn a_copy_of_the_files_of_an_app_can_be_brought_back() {
    let script = "echo started >> /data/index.html; trap 'exit 0' TERM
                  httpd -f -p 8080 -h /data & wait";
    let user = User::with("copied", script, &["VOLUME /data"]);
    let folder = tempfile::tempdir().unwrap();
    let copy = folder.path().join("copy.tar");
    let copy = copy.to_str().unwrap();
    let volume = format!("sayw.files-{}.1", user.app);
    let podman = |args: &[&str]| {
        let output = run("podman", &[&["volume"], args].concat());
        assert!(output.status.success(), "{}", text(&output));
    };
    let start = || User::sayw(&["start", &user.app]).unwrap();
    let stop = || User::sayw(&["stop", &user.app]).unwrap();

    user.run().unwrap();
    stop();
    podman(&["export", &volume, "--output", copy]);
    start();
    stop();
    podman(&["rm", &volume]);
    podman(&["create", &volume]);
    podman(&["import", &volume, copy]);
    let page = get(address(&start())).unwrap();
    // The second start came after the copy.
    assert!(page.ends_with("from the image\nstarted\nstarted\n"));
}

/// Notes each start with this word, and shows all of them.
fn noting(word: &str) -> String {
    format!(
        "echo {word} >> /data/index.html || exit 1
         trap 'exit 0' TERM
         httpd -f -p 8080 -h /data & wait"
    )
}

#[test]
#[ignore = "needs Podman"]
fn an_app_gets_a_new_version_and_keeps_its_files() {
    let user = User::with("updated", &noting("one"), &["VOLUME /data"]);
    let first = user.run().unwrap();
    let is_up_to_date = || {
        let text = user.update(&[]).unwrap();
        assert!(text.contains("is up to date"), "{text}");
    };
    is_up_to_date();
    let page = || get(address(&first)).unwrap();
    assert!(page().ends_with("from the image\none\n"), "it didn't stop");

    let settings = ["VOLUME /also", "VOLUME /data"];
    let _versions = user.new_version(&noting("two"), &settings);
    let text = user.update(&[]).unwrap();
    let says = format!("Updating {}. This can take a few minutes.\n", user.app);
    assert!(text.starts_with(&says), "{text}");
    assert!(text.contains("is updated"), "{text}");
    // The first folder keeps its place, because its files are there.
    assert!(text.contains("keeps its files in /data, /also."), "{text}");
    assert_eq!(address(&text), address(&first));
    assert!(page().ends_with("from the image\none\ntwo\n"));
    is_up_to_date();

    User::sayw(&["stop", &user.app]).unwrap();
    let text = user.update(&["--keep", "/extra"]).unwrap();
    let hint = format!("It is stopped. Start it with: sayw start {}", user.app);
    assert!(text.contains(&hint), "{text}");
    let text = User::sayw(&["start", &user.app]).unwrap();
    assert!(text.contains("in /data, /also, /extra."), "{text}");
    assert!(page().ends_with("from the image\none\ntwo\ntwo\n"));
}

/// Otherwise an update could take an app away.
#[test]
#[ignore = "needs Podman"]
fn an_app_goes_back_if_its_new_version_does_not_work() {
    let user = User::with("undone", &noting("one"), &["VOLUME /data"]);
    let text = user.run().unwrap();
    let broken = "echo 'this version is broken' >&2; exit 3";
    let settings = ["VOLUME /data", "VOLUME /more"];
    let _versions = user.new_version(broken, &settings);
    let error = user.update(&[]).unwrap_err();
    assert!(error.contains("this version is broken"), "{error}");
    assert!(error.contains("It runs its old version again"), "{error}");
    let page = get(address(&text)).unwrap();
    assert!(page.ends_with("from the image\none\none\n"));
    // What the new version has made for itself is worth nothing.
    let volume = format!("sayw.files-{}.1", user.app);
    assert_eq!(user.volumes().trim(), volume);
}

/// Its image may listen on another port by now, or have another name.
#[test]
#[ignore = "needs Podman"]
fn an_app_can_be_changed_without_losing_its_files() {
    let user = User::with("changed", &noting("one"), &["VOLUME /data"]);
    let text = user.run().unwrap();
    let other = User::with("other", &noting("two").replace("8080", "3000"), &[]);
    let change = ["--app", &other.image.name, "--app-port", "3000"];
    let updated = user.update(&change).unwrap();
    assert_eq!(address(&updated), address(&text));
    let page = get(address(&text)).unwrap();
    assert!(page.ends_with("from the image\none\ntwo\n"));
}

/// Each update would take up more of the disk otherwise.
#[test]
#[ignore = "needs Podman"]
fn an_old_version_is_deleted_unless_something_needs_it() {
    let name = format!("test-old-{}", std::process::id());
    let image = Image::new(&name, PAGE);
    let id = image.id();
    let is_left = || {
        container::remove_unnamed(&id).ok();
        run("podman", &["image", "exists", &id]).status.success()
    };
    assert!(is_left(), "it has a name");
    text(&run(
        "podman",
        &["create", "--name", &name, "--pull=never", &id],
    ));
    text(&run("podman", &["untag", &image.name]));
    assert!(is_left(), "a container uses it");
    text(&run("podman", &["rm", &name]));
    assert!(!is_left());
}

/// Its image may ask for something that can't be kept.
#[test]
#[ignore = "needs Podman"]
fn what_an_app_does_not_keep_takes_up_no_space() {
    let user = User::with("odd", PAGE, &[r#"VOLUME ["/my data"]"#]);
    let started = user.run().unwrap();
    assert!(started.contains("lost when it stops"), "{started}");
    let name = format!("sayw-{}", user.app);
    let mounts = [
        "inspect",
        "--format={{range .Mounts}}{{.Name}}{{end}}",
        &name,
    ];
    let volume = text(&run("podman", &mounts));
    let exists = || {
        run("podman", &["volume", "exists", volume.trim()])
            .status
            .success()
    };
    assert!(exists(), "{volume}");
    User::sayw(&["stop", &user.app]).unwrap();
    assert!(!exists(), "{volume}");
}

/// They may belong to an app whose settings were lost.
#[test]
#[ignore = "needs Podman"]
fn files_of_an_earlier_app_are_neither_used_nor_deleted() {
    let user = User::with("again", NOTES, &["VOLUME /data"]);
    let volume = format!("sayw.files-{}.1", user.app);
    text(&run("podman", &["volume", "create", &volume]));
    let error = user.run().unwrap_err();
    let hint = format!("podman volume rm {volume}");
    assert!(error.contains(&hint), "{error}");
    assert_eq!(user.volumes().trim(), volume);
    run("podman", &["volume", "rm", &volume]);
}

/// Most systems let only "root" use low ports, and many images are made for port 80.
#[test]
#[ignore = "needs Podman"]
fn an_app_can_listen_on_any_port_of_its_own() {
    for runs_as in ["0", "65534"] {
        let settings = format!("USER {runs_as}");
        let page = PAGE.replace("8080", "80");
        let user = User::with(&format!("low-{runs_as}"), &page, &[&settings]);
        let image = &user.image.name;
        let run = ["run", &user.app, "--app", image, "--app-port", "80"];
        let started = User::sayw(&[&run[..], &["--ram", "256MB"]].concat()).unwrap();
        let page = get(address(&started)).unwrap();
        assert!(page.ends_with("<h1>My app</h1>"));
    }
}

/// Nothing uses the result, and checking would keep small devices busy.
#[test]
#[ignore = "needs Podman"]
fn the_health_check_of_an_image_is_left_out() {
    let user = User::new("healthy", PAGE);
    let image = &user.image.name;
    let folder = tempfile::tempdir().unwrap();
    let recipe = format!("FROM {image}\nHEALTHCHECK CMD [\"/bin/id\"]\n");
    fs::write(folder.path().join("Containerfile"), recipe).unwrap();
    let folder = folder.path().to_str().unwrap();
    let build = ["build", "--quiet", "--pull=never", "--format=docker"];
    text(&run(
        "podman",
        &[&build[..], &["--tag", image, folder]].concat(),
    ));
    let about = ["image", "inspect", "--format={{json .HealthCheck}}", image];
    let check = text(&run("podman", &about));
    assert!(check.contains("/bin/id"), "{check}");

    user.run().unwrap();
    let name = format!("sayw-{}", user.app);
    let about = ["inspect", "--format={{json .Config.Healthcheck}}", &name];
    let check = text(&run("podman", &about));
    assert!(!check.contains("/bin/id"), "{check}");
}

/// Shows how it was started.
const REPORT: &str = r#"
mkdir /tmp/www
{
    echo "title: $TITLE"
    echo "key: $KEY"
    echo "user: $(id -u):$(id -g)"
    echo "told: $*"
    if touch /run/app.pid; then echo running; fi
    if touch /run/own/app.pid; then echo noted; fi
    if touch /data/new; then cat /data/index.html; fi
} > /tmp/www/index.html 2>/dev/null
trap 'exit 0' TERM
httpd -f -p 8080 -h /tmp/www & wait
"#;

/// What everyone on this device can see of all programs that are running.
fn command_lines() -> String {
    let programs = fs::read_dir("/proc").unwrap().flatten();
    let lines = programs.filter_map(|program| fs::read(program.path().join("cmdline")).ok());
    let lines = lines.map(|line| String::from_utf8_lossy(&line).into_owned());
    lines.collect()
}

/// Many apps need a password, or another user, or a folder for files that nobody has to keep.
#[test]
#[ignore = "needs Podman"]
fn an_app_runs_the_way_its_user_wants() {
    let app = format!("test-told-{}", std::process::id());
    let files = [
        ("app.sh", REPORT),
        ("data/index.html", "from the image\n"),
        ("run/own/old", ""),
    ];
    let settings = [
        r#"ENTRYPOINT ["/bin/sh", "/app.sh"]"#,
        r#"CMD ["usual"]"#,
        "EXPOSE 8080/tcp",
    ];
    let image = Image::with(&app, &files, &settings);
    let user = User { app, image };
    let shows = |text: &str, wanted: &str| get(address(text)).unwrap().ends_with(wanted);
    let usual = "title: \nkey: \nuser: 0:0\ntold: usual\nrunning\n";
    assert!(shows(&user.run().unwrap(), usual));
    User::sayw(&["remove", &user.app]).unwrap();

    let key = format!("unseen-{}", std::process::id());
    let image = user.image.name.as_str();
    let run = ["run", &user.app, "--app", image, "--ram", "256MB"];
    let options = [
        "--temp",
        "/data",
        "--temp",
        "/run/own",
        "--user",
        "20000:30000",
    ];
    let settings = ["--set", r#"TITLE=My "app" $HOME"#, "--set", "KEY"];
    let told = ["--", "serve", "--fast"];
    let run = [&run[..], &options, &settings, &told].concat();
    let mut run = Running::new(&mut User::command(&run));
    run.type_line(&key);
    let text = run.finish().unwrap();
    let rest = "user: 20000:30000\ntold: serve --fast\nrunning\nnoted\nfrom the image\n";
    let all = format!("title: My \"app\" $HOME\nkey: {key}\n{rest}");
    assert!(shows(&text, &all));
    assert!(!command_lines().contains(&key));
    // It has a share of its own, so that others can run next to it.
    assert!(user.numbers().contains("20000:"), "{}", user.numbers());
    User::sayw(&["stop", &user.app]).unwrap();
    assert!(shows(&User::sayw(&["start", &user.app]).unwrap(), &all));

    let text = user
        .update(&["--set", "TITLE=New", "--unset", "KEY"])
        .unwrap();
    assert!(shows(&text, &format!("title: New\nkey: \n{rest}")));
}

/// Many images are made for a user with a high number. They must neither fail nor keep
/// other apps from running.
#[test]
#[ignore = "needs Podman"]
fn apps_run_next_to_each_other_whatever_their_users_are() {
    let common = "nobody:x:65534:65534::/:/bin/sh\nnonroot:x:65532:65532::/:/bin/sh\n";
    let script = "{ id -u; id -g; } > /tmp/index.html; trap 'exit 0' TERM
                  httpd -f -p 8080 -h /tmp & wait";
    let running = [
        ("nobody", common, "nobody", "65534\n65534\n"),
        ("nonroot", common, "65532:65532", "65532\n65532\n"),
        ("number", common, "20000:30000", "20000\n30000\n"),
        ("root", common, "0", "0\n0\n"),
        // Only the image itself knows the numbers of this one.
        (
            "named",
            "app:x:20000:30000::/:/bin/sh\n",
            "app",
            "20000\n30000\n",
        ),
    ]
    .map(|(name, users, runs_as, numbers)| {
        let app = format!("test-{name}-{}", std::process::id());
        let settings = [
            r#"CMD ["/bin/sh", "/app.sh"]"#,
            "EXPOSE 8080/tcp",
            &format!("USER {runs_as}"),
        ];
        let files = [("app.sh", script), ("etc/passwd", users)];
        let image = Image::with(&app, &files, &settings);
        let user = User { app, image };
        let started = user.run().unwrap();
        (user, address(&started).to_owned(), numbers)
    });
    for (user, address, numbers) in &running {
        let page = get(address).unwrap();
        assert!(
            page.ends_with(&format!("\r\n\r\n{numbers}")),
            "{}",
            user.app
        );
    }
}

/// Each time that an app gets other user numbers, a copy of its image stays on the disk.
#[test]
#[ignore = "needs Podman"]
fn an_app_always_gets_the_same_user_numbers() {
    let [first, second] = ["first", "second"].map(|name| User::new(name, PAGE));
    first.run().unwrap();
    second.run().unwrap();
    let before = second.numbers();
    assert!(before.contains("UidMap"), "{before}");
    assert_ne!(first.numbers(), before);
    for user in [&first, &second] {
        User::sayw(&["stop", &user.app]).unwrap();
    }
    User::sayw(&["start", &second.app]).unwrap();
    assert_eq!(second.numbers(), before);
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
    // If both began at the same moment, the start could just as well be the later one.
    for step in 1..=12 {
        let delay = Duration::from_millis(step * 100);
        thread::scope(|scope| {
            scope.spawn(|| User::sayw(&["start", &user.app]).ok());
            thread::sleep(delay);
            let begun = Instant::now();
            User::sayw(&["stop", &user.app]).unwrap();
            // Then systemd would have ended it by force.
            assert!(begun.elapsed() < Duration::from_secs(20), "{delay:?}");
        });
        assert!(get(address).is_err(), "stopped after {delay:?}");
    }
    User::sayw(&["remove", &user.app]).unwrap();
    assert_eq!(user.containers(), "");
}

#[test]
#[ignore = "needs Podman"]
fn an_app_that_fails_says_why() {
    let script = "echo 'the database is missing' >&2; exit 3";
    let user = User::with("broken", script, &["VOLUME /data"]);
    let error = user.run().unwrap_err();
    assert!(error.contains("the database is missing"), "{error}");
    assert_eq!(user.containers(), "");
    assert_eq!(
        user.volumes(),
        "",
        "it never ran, so nothing is worth keeping"
    );
}

#[test]
#[ignore = "needs Podman"]
fn an_app_that_fails_says_what_it_may_need() {
    let user = User::new("writes", "touch /data/new || exit 3");
    let error = user.run().unwrap_err();
    assert!(error.contains("Read-only file system"), "{error}");
    assert!(error.contains("--keep FOLDER"), "{error}");
    // As if it had nothing to do, or only wanted to explain how to use it.
    let user = User::new("done", "echo 'say what to do'");
    let error = user.run().unwrap_err();
    assert!(error.contains("it stopped by itself"), "{error}");
    assert!(error.contains("say what to do"), "{error}");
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
