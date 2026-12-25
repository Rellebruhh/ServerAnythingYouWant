//! Makes real websites public with the `sayw` program. Tailscale itself is a stand-in,
//! because the real one needs a person with an account. It runs in the same container,
//! behind the same firewall.
//!
//! Needs a systemd user session, Podman 5, nftables and a static `BusyBox`, so it runs
//! only when asked: `cargo test --test public -- --ignored`.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    fs,
    net::{Ipv4Addr, TcpListener},
    os::unix::process::CommandExt,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use common::{
    BROKEN_NFT, Device, Image, NFT, NO_ROUTES, PAGE, REACHES_INTERNET, Running, WAY_OUT, address,
    get, no_other_servers, process_of, reply, result, systemctl, wait_until,
    when_a_network_arrives,
};
use sayw_runtime::{server::Server, store::Store};
use serde_json::json;

/// What comes before the pages of Tailscale that the user has to visit.
const SIGN_IN: &str = "https://login.tailscale.com/a/";
const APPROVE: &str = "https://login.tailscale.com/admin/";
const ALLOW: &str = "https://login.tailscale.com/f/";

/// Knows the same options as the real daemon, and saves the same kind of things. What the
/// user does on Tailscale's website is a file that a test creates.
const TAILSCALED: &str = r#"#!/bin/sh
for option in "$@"; do
    case "$option" in
    --tun=userspace-networking) userspace=yes ;;
    --statedir=*) state=${option#*=} ;;
    --no-logs-no-support) ;;
    *) echo "flag provided but not defined: $option" >&2; exit 2 ;;
    esac
done
if [ "$userspace" != yes ]; then
    echo "is Tailscale running as root? /dev/net/tun does not exist" >&2
    exit 1
fi
mkdir -p /run/tailscale "$state" || exit 1
touch "$state/tailscaled.state" || exit 1
echo "$state" > /run/tailscale/tailscaled.sock
echo "stand-in for Tailscale is running"
trap '[ ! -e "$state/slow" ] || sleep 3; [ ! -e "$state/stuck" ] || sleep 1000; exit 0' TERM
while :; do sleep 1000 & wait; done
"#;

/// Answers in the same way as the real command, as far as this program uses it.
const TAILSCALE: &str = r#"#!/bin/sh
running=/run/tailscale
if [ ! -e $running/tailscaled.sock ]; then
    echo "failed to connect to local tailscaled; it doesn't appear to be running" >&2
    exit 1
fi
state=$(cat $running/tailscaled.sock)
has() { [ -e "$state/$1" ]; }
backend() {
    if has offline; then echo Starting
    elif ! has signed-in; then echo NeedsLogin
    elif has must-approve && ! has approved; then echo NeedsMachineAuth
    else echo Running; fi
}
wait_for() { until has "$1"; do sleep 0.1; done; }
address=$(cat "$state/name" 2>/dev/null).tail1234.ts.net
page=https://login.tailscale.com

# As if the disk were busy, but only once.
if has busy; then busybox rm "$state/busy"; sleep 12; fi

# What someone could do who has broken into it.
has silent && sleep 1000
has noisy && busybox yes "$(busybox seq 1000)"

case "$*" in
"status --json --peers=false")
    has expired && key=true || key=false
    [ -e $running/asked ] && link=$page/a/0123456789ab
    [ "$(backend)" = Running ] && link= && name=$address.
    echo "{\"Version\": \"stand-in\", \"BackendState\": \"$(backend)\", \"HaveNodeKey\": $key,"
    echo "\"AuthURL\": \"$link\", \"Self\": {\"DNSName\": \"$name\"}, \"Health\": []}"
    ;;
"up "*)
    shift
    for option in "$@"; do
        case "$option" in
        --hostname=*) echo "${option#*=}" > "$state/name" ;;
        --accept-dns=false | --accept-routes=false) ;;
        --force-reauth) again=yes ;;
        *) echo "flag provided but not defined: $option" >&2; exit 2 ;;
        esac
    done
    if has expired && [ "$again" != yes ]; then
        echo "the sign-in has expired, so this needs --force-reauth" >&2
        exit 1
    fi
    touch $running/asked
    wait_for signed-in
    has must-approve && wait_for approved
    exit 0
    ;;
"funnel status --json")
    cat "$state/serving" 2>/dev/null || echo null
    ;;
"funnel --bg --yes --https=443 http://127.0.0.1:"*)
    if has forbidden; then
        echo 'Funnel not available; "funnel" node attribute not set.' >&2
        exit 1
    fi
    if ! has funnel-allowed; then
        printf '\nFunnel is not enabled on your tailnet.\nTo enable, visit:\n'
        printf '\n         %s/f/funnel?node=nSTANDIN\n\n' $page
        has does-not-wait && exit 0
        wait_for funnel-allowed
        echo Success.
    fi
    echo "{\"TCP\": {\"443\": {\"HTTPS\": true}}, \"Web\": {\"$address:443\": {\"Handlers\":
        {\"/\": {\"Proxy\": \"$5\"}}}}, \"AllowFunnel\": {\"$address:443\": true}}" > "$state/serving"
    printf 'Available on the internet:\n\nhttps://%s/\n|-- proxy %s\n' "$address" "$5"
    ;;
*)
    echo "the stand-in doesn't know this: $*" >&2
    exit 2
    ;;
esac
"#;

/// A device that uses the stand-in.
struct Publisher {
    device: Device,
    tailscale: Image,
}

impl Publisher {
    fn new(name: &str) -> Self {
        Self::with(Device::new(name))
    }

    fn with(device: Device) -> Self {
        let files = [
            ("usr/local/bin/tailscaled", TAILSCALED),
            ("usr/local/bin/tailscale", TAILSCALE),
            ("var/lib/tailscale/.keep", ""),
        ];
        let search = "ENV PATH=/usr/local/bin:/bin";
        let tailscale = Image::with(&format!("tailscale-{}", device.server), &files, &[search]);
        Self { device, tailscale }
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.device.command(args);
        command.env("SAYW_TAILSCALE_IMAGE", &self.tailscale.name);
        command
    }

    fn sayw(&self, args: &[&str]) -> Result<String, String> {
        result(self.command(args).output().unwrap())
    }

    /// Does something with the server. It has to work.
    fn server(&self, what: &str) -> String {
        self.sayw(&[what, &self.device.server]).unwrap()
    }

    /// Asks for the server to be public, and confirms it.
    fn begin(&self) -> Running {
        let mut publish = self.command(&["publish", &self.device.server]);
        // Like a command in a terminal, so that Ctrl+C can be pressed.
        let mut publish = Running::new(publish.process_group(0));
        publish.type_line(&self.device.server);
        publish
    }

    /// Makes the server public, and returns where.
    fn publish(&self) -> String {
        let mut publish = self.begin();
        publish.after(SIGN_IN);
        self.on_website("signed-in");
        publish.after(ALLOW);
        self.on_website("funnel-allowed");
        let address = publish.after("https://");
        publish.finish().unwrap();
        address
    }

    /// The name of the container of the public link, and of the place for its key.
    fn container(&self) -> String {
        format!("sayw.public-{}", self.device.server)
    }

    fn service(&self) -> String {
        format!("{}.service", self.container())
    }

    /// Whether anything is left of the public link, apart from its key.
    fn has_link(&self) -> bool {
        let state = systemctl(&["show", "--property=ActiveState", "--value", &self.service()]);
        state != "inactive\n" || podman(&["container", "exists", &self.container()]).is_ok()
    }

    fn has_key(&self) -> bool {
        podman(&["volume", "exists", &self.container()]).is_ok()
    }

    /// Runs something in the container of the public link.
    fn inside(&self, args: &[&str]) -> Result<String, String> {
        podman(&[&["exec", &self.container()], args].concat())
    }

    /// Does something on Tailscale's website.
    fn on_website(&self, what: &str) {
        let file = format!("/var/lib/tailscale/{what}");
        self.inside(&["touch", &file]).unwrap();
    }

    /// Takes that back.
    fn forget(&self, what: &str) -> Result<String, String> {
        let file = format!("/var/lib/tailscale/{what}");
        self.inside(&["busybox", "rm", &file])
    }

    /// What a visitor gets, the way that Tailscale passes it on.
    fn visit(&self) -> Result<String, String> {
        let serving = self.inside(&["tailscale", "funnel", "status", "--json"])?;
        let (_, server) = serving.split_once(r#""Proxy": ""#).ok_or("not public")?;
        let (server, _) = server.split_once('"').unwrap();
        let host = format!("Host: {}.tail1234.ts.net", self.device.server);
        self.inside(&[
            "wget", "-T", "5", "-q", "-O", "-", "--header", &host, server,
        ])
    }

    /// Ends the server without a warning.
    fn crash(&self) {
        let server = process_of(&format!("sayw-{}.service", self.device.server));
        let kill = Command::new("kill").args(["-KILL", server.trim()]).status();
        assert!(kill.unwrap().success());
    }

    /// The line about the public link in the list of servers.
    fn row(&self) -> String {
        let list = self.sayw(&["list"]).unwrap();
        let mut rows = list.lines();
        rows.find(|row| row.starts_with(&self.device.server));
        let row = rows.next().filter(|row| row.starts_with(' '));
        row.unwrap_or_default().to_owned()
    }

    /// Waits until the list says that the server is public at this address.
    fn wait_until_public(&self, address: &str) {
        let started = Instant::now();
        loop {
            let row = self.row();
            if row.trim_start().starts_with("public ") {
                assert!(row.contains(&format!("https://{address}")), "{row}");
                return;
            }
            assert!(started.elapsed() < Duration::from_mins(1), "{row}");
            thread::sleep(Duration::from_millis(100));
        }
    }
}

/// A laptop, and a board whose servers it can make public.
struct Managed {
    laptop: Device,
    board: Publisher,
}

impl Managed {
    fn new() -> Self {
        let (laptop, board) = (Device::new("laptop"), Publisher::new("board"));
        common::pair(|args| laptop.command(args), |args| board.command(args));
        board.sayw(&["grant", "laptop"]).unwrap();
        laptop.devices_until(|text| text.contains("is connected"));
        // Otherwise it would ask the real Tailscale.
        let orders = board.device.orders().unit();
        let settings = systemctl(&["show", "--property=Environment", "--value", &orders]);
        assert!(settings.contains(&board.tailscale.name), "{settings}");
        Self { laptop, board }
    }

    /// Asks on the laptop for the server on the board to be public, and confirms it.
    fn begin(&self) -> Running {
        let name = &self.board.device.server;
        let mut publish = self.laptop.command(&["publish", name, "--on", "board"]);
        let mut publish = Running::new(publish.process_group(0));
        publish.type_line(name);
        publish
    }
}

fn podman(args: &[&str]) -> Result<String, String> {
    result(Command::new("podman").args(args).output().unwrap())
}

#[test]
#[ignore = "needs Podman"]
fn a_server_is_public_once_the_user_has_confirmed_and_signed_in() {
    let user = Publisher::new("open");
    let name = user.device.server.as_str();
    let address = user.device.run_site("hello, world");
    assert_eq!(user.row(), "", "it starts private");

    let mut publish = user.begin();
    publish.after(SIGN_IN);
    user.on_website("signed-in");
    publish.after(ALLOW);
    assert!(user.visit().is_err(), "the user hasn't allowed it yet");
    user.on_website("funnel-allowed");
    let public = publish.after("https://");
    assert_eq!(public, format!("{name}.tail1234.ts.net"));
    publish.finish().unwrap();

    assert_eq!(user.visit().unwrap(), "hello, world");
    let row = user.row();
    let is_public = row.contains("public") && row.contains(&format!("https://{public}"));
    assert!(is_public && row.contains("of 256 MB"), "{row}");
    // This device still finds it in the same place.
    assert!(get(&address).unwrap().ends_with("hello, world"));

    // Nothing is left to confirm or to do.
    let again = user.server("publish");
    assert!(again.contains(&format!("https://{public}")), "{again}");
    assert!(!again.contains("Type"), "{again}");
}

/// A board has no screen, so its user signs in on another device.
#[test]
#[ignore = "needs Podman"]
fn a_server_on_another_device_can_be_public_too() {
    let devices = Managed::new();
    let (laptop, board) = (&devices.laptop, &devices.board);
    let name = board.device.server.as_str();
    board.device.run_site("hello from the board");
    let mut publish = devices.begin();
    publish.after(SIGN_IN);
    board.on_website("signed-in");
    publish.after(ALLOW);
    assert!(board.visit().is_err(), "the user hasn't allowed it yet");
    board.on_website("funnel-allowed");
    let public = publish.after("https://");
    assert_eq!(public, format!("{name}.tail1234.ts.net"));
    let text = publish.finish().unwrap();
    let hint = format!("sayw unpublish {name} --on board");
    assert!(text.contains(&hint), "{text}");
    assert_eq!(board.visit().unwrap(), "hello from the board");
    let list = laptop.sayw_on("board", &["list"]).unwrap();
    assert!(list.contains(&format!("https://{public}")), "{list}");

    // Nothing is left to confirm or to do.
    let again = laptop.sayw_on("board", &["publish", name]).unwrap();
    assert!(again.contains(&format!("https://{public}")), "{again}");
    assert!(!again.contains("Type"), "{again}");

    let text = laptop.sayw_on("board", &["unpublish", name]).unwrap();
    assert!(text.contains("private again. Every device"), "{text}");
    assert!(!board.has_link());
    assert_eq!(board.row(), "");
    let text = laptop.sayw_on("board", &["unpublish", name]).unwrap();
    assert!(text.contains("private already"), "{text}");
}

/// Nobody would be there to notice that it has become public.
#[test]
#[ignore = "needs Podman"]
fn a_server_stays_private_if_its_user_can_not_sign_in_any_more() {
    let devices = Managed::new();
    let board = &devices.board;
    board.device.run_site("not yet");
    let begin = || {
        let mut publish = devices.begin();
        publish.after(SIGN_IN);
        assert!(board.has_link());
        publish
    };
    let it_is_private = || {
        wait_until("the link has ended", || !board.has_link());
        wait_until("it is private", || board.row().is_empty());
    };
    let publish = begin();
    publish.signal("INT");
    publish.finish().unwrap_err();
    it_is_private();

    // What takes the orders on the board ends, for example because there is a newer version.
    let publish = begin();
    board.device.orders().stop().unwrap();
    it_is_private();
    let error = publish.finish().unwrap_err();
    assert!(error.contains("takes no more orders"), "{error}");
    board.sayw(&["devices"]).unwrap();

    // The board's user doesn't want it to be managed any more.
    let publish = begin();
    board.sayw(&["revoke", "laptop"]).unwrap();
    it_is_private();
    publish.finish().unwrap_err();
}

/// A connection can also break off at the very end. Whoever believes that a server is still
/// private wouldn't take it back.
#[test]
#[ignore = "needs Podman"]
fn a_server_is_public_only_if_its_user_learns_of_it() {
    let devices = Managed::new();
    let (laptop, board) = (&devices.laptop, &devices.board);
    let name = board.device.server.as_str();
    board.device.run_site("hello");
    let mut publish = devices.begin();
    publish.after(SIGN_IN);
    board.on_website("signed-in");
    publish.after(ALLOW);
    board.on_website("funnel-allowed");
    publish.finish().unwrap();

    let publish = json!({"Publish": {"name": name, "is_confirmed": true}});
    let hang_up_at_the_end = || {
        let mut connection = laptop.order("board", &publish);
        assert_eq!(reply(&mut connection), json!({"Step": "Starting"}));
        let address = format!("{name}.tail1234.ts.net");
        assert_eq!(reply(&mut connection), json!({"IsPublic": address}));
        assert!(board.has_link());
        drop(connection);
        // This finishes the order first.
        board.device.orders().stop().unwrap();
    };
    hang_up_at_the_end();
    assert!(board.has_link(), "it was public before");

    // On a slow device, Tailscale may take too long to end.
    board.on_website("stuck");
    board.server("unpublish");
    board.sayw(&["devices"]).unwrap();
    hang_up_at_the_end();
    assert!(!board.has_link());
    assert_eq!(board.row(), "");
}

/// Saving something can take many seconds on an SD card. The user waits anyway, and can give
/// up at any time.
#[test]
#[ignore = "needs Podman"]
fn a_slow_device_has_time_to_get_there() {
    let user = Publisher::new("slow");
    user.device.run_site("no hurry");
    let mut publish = user.begin();
    publish.after(SIGN_IN);
    user.on_website("busy");
    thread::sleep(Duration::from_secs(13));
    user.on_website("signed-in");
    publish.after(ALLOW);
    user.on_website("busy");
    user.on_website("funnel-allowed");
    publish.after("https://");
    publish.finish().unwrap();
}

#[test]
#[ignore = "needs Podman"]
fn a_server_stays_private_unless_its_name_is_typed() {
    let user = Publisher::new("careful");
    user.device.run_site("for me only");
    for typed in ["", "yes", "careful"] {
        let mut publish = Running::new(&mut user.command(&["publish", &user.device.server]));
        publish.after("Anyone on the internet");
        publish.type_line(typed);
        let error = publish.finish().unwrap_err();
        assert!(error.contains("still private"), "{error}");
    }
    // Nobody is there to confirm it.
    let error = user.sayw(&["publish", &user.device.server]).unwrap_err();
    assert!(error.contains("still private"), "{error}");
    assert_eq!(user.row(), "");
    assert!(!user.has_link() && !user.has_key());
}

#[test]
#[ignore = "needs Podman"]
fn whoever_gives_up_gets_a_private_server_back() {
    let user = Publisher::new("undecided");
    let address = user.device.run_site("not yet");
    for signal in ["INT", "TERM", "HUP"] {
        let mut publish = user.begin();
        publish.after(SIGN_IN);
        assert!(user.has_link());
        publish.signal(signal);
        let error = publish.finish().unwrap_err();
        assert!(error.contains("couldn't make"), "{signal}: {error}");
        assert_eq!(user.row(), "", "{signal}");
        assert!(!user.has_link(), "{signal}");
    }
    // Also after the sign-in, which then counts for the next time.
    let mut publish = user.begin();
    publish.after(SIGN_IN);
    user.on_website("signed-in");
    publish.after(ALLOW);
    publish.signal("INT");
    publish.finish().unwrap_err();
    assert_eq!(user.row(), "");
    assert!(!user.has_link());
    assert!(get(&address).unwrap().ends_with("not yet"));

    let mut publish = user.begin();
    let next = publish.after("https://login.tailscale.com");
    assert!(next.starts_with("/f/"), "{next}");
    user.on_website("funnel-allowed");
    publish.after("https://");
    publish.finish().unwrap();
    assert_eq!(user.visit().unwrap(), "not yet");
}

/// Pressing Ctrl+C again must not end the program while it tidies up.
#[test]
#[ignore = "needs Podman"]
fn whoever_gives_up_twice_gets_a_private_server_too() {
    let user = Publisher::new("nervous");
    user.device.run_site("never mind");
    let mut publish = user.begin();
    publish.after(SIGN_IN);
    // Otherwise it could end first, which would look like a problem of Tailscale.
    assert_eq!(publish.group(), [publish.id()], "a helper gets Ctrl+C too");
    user.on_website("slow");
    for _ in 0..3 {
        publish.signal("INT");
        thread::sleep(Duration::from_millis(500));
    }
    let error = publish.finish().unwrap_err();
    assert!(error.contains("you cancelled it"), "{error}");
    assert_eq!(user.row(), "");
    assert!(!user.has_link());
}

#[test]
#[ignore = "needs Podman"]
fn it_is_public_whenever_its_server_runs() {
    let user = Publisher::new("steady");
    user.device.run_site("here I am");
    let public = user.publish();
    let _turn = no_other_servers();
    let start_again = || {
        user.server("stop");
        assert!(!user.has_link());
        let row = user.row();
        assert!(row.contains("not public"), "{row}");
        user.server("start")
    };
    // While the disk is busy, it may take longer than the command waits.
    let mut starts = (0..5).map(|_| start_again());
    let started = starts.find(|text| !text.contains("still connecting"));
    let started = started.unwrap();
    let address = format!("https://{public}");
    let everyone = started.contains(&address) && started.contains("Anyone on the internet");
    assert!(everyone, "{started}");
    assert_eq!(user.visit().unwrap(), "here I am");

    user.device.log_out();
    assert!(!user.has_link());
    user.sayw(&["internal-resume"]).unwrap();
    user.wait_until_public(&public);
    assert_eq!(user.visit().unwrap(), "here I am");
    let link = process_of(&user.service());
    user.sayw(&["internal-resume"]).unwrap();
    assert_eq!(process_of(&user.service()), link, "it was running already");
}

/// An app can take minutes to start. And before that, it waits for the network.
#[test]
#[ignore = "needs Podman"]
fn a_public_website_does_not_wait_for_apps() {
    let user = Publisher::new("prompt");
    user.device.run_site("at once");
    let public = user.publish();
    let app = format!("{}-app", user.device.server);
    let image = Image::new(&app, PAGE);
    let _turn = no_other_servers();
    let options = ["run", &app, "--app", &image.name, "--ram", "256MB"];
    let text = user.sayw(&options).unwrap();
    let app = address(&text);
    user.device.log_out();

    let routes = user.device.state.path().join("routes");
    fs::write(&routes, NO_ROUTES).unwrap();
    let options = ["internal-resume", "--routes", routes.to_str().unwrap()];
    let resume = Running::new(&mut user.command(&options));
    user.wait_until_public(&public);
    assert!(get(app).is_err(), "it has waited for the app");
    assert_eq!(user.visit().unwrap(), "at once");
    fs::write(&routes, format!("{NO_ROUTES}{WAY_OUT}")).unwrap();
    resume.finish().unwrap();
    assert!(get(app).unwrap().ends_with("<h1>My app</h1>"));
}

#[test]
#[ignore = "needs Podman"]
fn a_private_server_keeps_running_and_can_be_public_at_the_same_address() {
    let user = Publisher::new("shy");
    let address = user.device.run_site("just us");
    let public = user.publish();
    let text = user.server("unpublish");
    assert!(text.contains("private again"), "{text}");
    assert!(!user.has_link());
    assert_eq!(user.row(), "");
    assert!(get(&address).unwrap().ends_with("just us"));
    let text = user.server("unpublish");
    assert!(text.contains("private already"), "{text}");

    // It stays private when it starts again.
    let _turn = no_other_servers();
    user.server("stop");
    let started = user.server("start");
    assert!(!started.contains("https://"), "{started}");
    user.device.log_out();
    user.sayw(&["internal-resume"]).unwrap();
    assert!(!user.has_link());

    let mut publish = user.begin();
    assert_eq!(publish.after("https://"), public, "no sign-in is needed");
    publish.finish().unwrap();
    assert_eq!(user.visit().unwrap(), "just us");
}

/// Otherwise it would be public again after the next login.
#[test]
#[ignore = "needs Podman"]
fn a_server_stays_private_even_if_the_command_is_closed_halfway() {
    let user = Publisher::new("hasty");
    user.device.run_site("enough");
    user.publish();
    user.on_website("slow");
    let mut unpublish = user.command(&["unpublish", &user.device.server]);
    let unpublish = Running::new(unpublish.process_group(0));
    thread::sleep(Duration::from_secs(1));
    assert!(user.has_link(), "it takes longer to stop");
    unpublish.signal("KILL");
    unpublish.finish().unwrap_err();

    wait_until("the link has ended", || !user.has_link());
    user.sayw(&["internal-resume"]).unwrap();
    assert!(!user.has_link());
    assert_eq!(user.row(), "");
}

/// Whoever has the key could answer in the name of the server.
#[test]
#[ignore = "needs Podman"]
fn a_removed_server_leaves_no_key_behind() {
    let user = Publisher::new("gone");
    user.device.run_site("bye");
    user.publish();
    assert!(user.has_key());
    user.server("remove");
    assert!(!user.has_link() && !user.has_key());

    // Also if it was private in the end.
    let _turn = no_other_servers();
    let site = user.device.site("bye again");
    let options = ["run", &user.device.server, &site, "--ram", "128MB"];
    user.sayw(&options).unwrap();
    user.publish();
    user.server("unpublish");
    assert!(user.has_key());
    user.server("remove");
    assert!(!user.has_key());
}

/// Another program could take the port of a server that has stopped.
#[test]
#[ignore = "needs Podman"]
fn a_server_that_crashes_takes_its_link_along() {
    let user = Publisher::new("crash");
    user.device.run_site("oops");
    user.publish();
    user.crash();
    wait_until("the link has ended", || !user.has_link());
    let row = user.row();
    assert!(row.contains("not public"), "{row}");
}

/// On a slow device, Tailscale may take too long to end.
#[test]
#[ignore = "needs Podman"]
fn a_server_starts_again_although_its_link_had_to_be_killed() {
    let user = Publisher::new("stuck");
    user.device.run_site("here again");
    let public = user.publish();
    user.on_website("stuck");
    let _turn = no_other_servers();
    user.server("stop");
    user.server("start");
    user.wait_until_public(&public);
    assert_eq!(user.visit().unwrap(), "here again");

    // The link is still about to end.
    user.crash();
    user.server("start");
    user.wait_until_public(&public);
    assert_eq!(user.visit().unwrap(), "here again");
}

#[test]
#[ignore = "needs Podman"]
fn a_link_that_crashes_comes_back_and_its_server_never_stops() {
    let user = Publisher::new("stable");
    let address = user.device.run_site("still up");
    let public = user.publish();
    let server = process_of(&format!("sayw-{}.service", user.device.server));
    // The second time, it eats all RAM that it may have.
    for crash in [
        &["kill", "--signal=KILL", &user.container()][..],
        &["exec", &user.container(), "busybox", "tail", "/dev/zero"],
    ] {
        user.on_website("offline");
        let link = process_of(&user.service());
        podman(crash).ok();
        let runs_again = || ![&link, "0\n"].contains(&process_of(&user.service()).as_str());
        wait_until("it runs again", runs_again);
        // Why it ended is not a problem any more.
        let row = user.row();
        assert!(row.contains("connecting"), "{crash:?}: {row}");
        wait_until("it is online", || user.forget("offline").is_ok());
        user.wait_until_public(&public);
        assert_eq!(user.visit().unwrap(), "still up");
        assert!(get(&address).unwrap().ends_with("still up"));
    }
    // It waits longer before each attempt, so the first one has to work.
    let attempts = systemctl(&["show", "--property=NRestarts", "--value", &user.service()]);
    assert_eq!(attempts, "2\n");
    assert_eq!(
        process_of(&format!("sayw-{}.service", user.device.server)),
        server
    );
}

/// If everything is killed at once, the link itself can't tidy up any more.
#[test]
#[ignore = "needs Podman"]
fn a_crashed_link_leaves_nothing_behind() {
    let user = Publisher::new("broken");
    user.device.run_site("in pieces");
    user.publish();
    systemctl(&["kill", "--signal=KILL", &user.service()]);
    user.server("unpublish");
    assert!(!user.has_link());
}

#[test]
#[ignore = "needs Podman"]
fn a_link_is_held_to_its_limits_and_has_no_rights() {
    let user = Publisher::new("limited");
    user.device.run_site("small");
    user.publish();
    let group = systemctl(&[
        "show",
        "--property=ControlGroup",
        "--value",
        &user.service(),
    ]);
    let group = group.trim();
    let limit = |file: &str| fs::read_to_string(format!("/sys/fs/cgroup{group}/{file}")).unwrap();
    assert_eq!(limit("memory.max"), "268435456\n");
    assert_eq!(limit("memory.swap.max"), "0\n");

    let process = podman(&["inspect", "--format={{.State.Pid}}", &user.container()]).unwrap();
    let process = process.trim();
    let its_group = fs::read_to_string(format!("/proc/{process}/cgroup")).unwrap();
    assert!(its_group.contains(&format!("{group}/")), "{its_group}");
    let status = fs::read_to_string(format!("/proc/{process}/status")).unwrap();
    for line in [
        "CapEff:\t0000000000000000",
        "CapPrm:\t0000000000000000",
        "CapBnd:\t0000000000000000",
        "NoNewPrivs:\t1",
        "Seccomp:\t2",
    ] {
        assert!(
            status.lines().any(|found| found == line),
            "{line}: {status}"
        );
    }
    let me = std::os::unix::fs::MetadataExt::uid(&fs::metadata("/proc/self").unwrap());
    assert!(!status.contains(&format!("Uid:\t{me}\t")), "{status}");
    // It can't leave a program behind in the only place that it can write to.
    let program = "/var/lib/tailscale/busybox";
    user.inside(&["cp", "/bin/busybox", program]).unwrap();
    let error = user.inside(&[program, "id"]).unwrap_err();
    assert!(error.contains("ermission denied"), "{error}");
    user.inside(&["touch", "/program"]).unwrap_err();
}

/// Someone may have broken into it, and its answers go to commands without such limits.
#[test]
#[ignore = "needs Podman"]
fn a_link_can_neither_hold_up_commands_nor_fill_the_ram() {
    let user = Publisher::new("hostile");
    user.device.run_site("still calm");
    user.publish();
    for trick in ["silent", "noisy"] {
        user.on_website(trick);
        let list = user.command(&["list"]);
        // This device survives it if the test fails.
        let mut limited = Command::new("systemd-run");
        limited
            .args(["--user", "--scope", "--quiet", "--property=MemoryMax=100M"])
            .args(["--property=MemorySwapMax=0", "--"])
            .arg(list.get_program())
            .args(list.get_args());
        for (name, value) in list.get_envs() {
            limited.env(name, value.unwrap());
        }
        let started = Instant::now();
        let list = Running::new(&mut limited).finish().unwrap();
        assert!(started.elapsed() < Duration::from_mins(1), "{trick}");
        assert!(list.contains("connecting"), "{trick}: {list}");
        user.forget(trick).unwrap();
    }
}

/// The one port that it needs leads to its server, and no other one leads anywhere.
#[test]
#[ignore = "needs Podman"]
fn a_link_reaches_nothing_else_on_this_device() {
    let user = Publisher::new("curious");
    let address = user.device.run_site("the only one");
    let (_, own) = address.split_once(':').unwrap();
    let other = TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0)).unwrap();
    let port = other.local_addr().unwrap().port().to_string();
    thread::spawn(move || other.incoming().for_each(drop));
    user.publish();
    let reaches = |ip: &str, port: &str| {
        let answer = user.inside(&["nc", "-w", "5", ip, port]);
        answer.is_ok()
    };
    assert!(reaches("127.0.0.1", own));
    assert!(!reaches("127.0.0.1", &port), "another program");
    for port in [own, &port] {
        assert!(!reaches("169.254.1.2", port), "around its own port");
    }
    // Without the firewall it would reach them, so this does test something.
    let options = ["run", "--rm", "--network=pasta", &user.tailscale.name];
    let nc = ["nc", "-w", "5", "169.254.1.2", &port];
    podman(&[&options[..], &nc].concat()).unwrap();
}

#[test]
#[ignore = "needs Podman"]
fn a_link_waits_for_the_network_and_never_reaches_the_home() {
    let link = ["internal-public", "--port=8300"];
    let arrives = |nft, seen| when_a_network_arrives(&link, "sayw.public-", nft, seen);
    let seen = ["", REACHES_INTERNET];
    let (saw, errors) = arrives(NFT, seen);
    assert_eq!(saw.lines().collect::<Vec<_>>(), seen, "{errors}");

    let (saw, errors) = arrives(BROKEN_NFT, ["", ""]);
    assert_eq!(saw.lines().collect::<Vec<_>>(), ["", ""], "{errors}");
    assert!(
        errors.contains("couldn't be cut off from your home network"),
        "{errors}"
    );
}

#[test]
#[ignore = "needs Podman"]
fn problems_at_tailscale_are_explained() {
    let user = Publisher::new("refused");
    user.device.run_site("no way");
    // The account doesn't let anyone make servers public.
    let mut publish = user.begin();
    publish.after(SIGN_IN);
    user.on_website("forbidden");
    user.on_website("signed-in");
    let error = publish.finish().unwrap_err();
    assert!(error.contains("node attribute not set"), "{error}");
    assert_eq!(user.row(), "");
    assert!(!user.has_link());
}

/// The user, or a mistake in the website, can stop it from elsewhere.
#[test]
#[ignore = "needs Podman"]
fn a_server_that_stops_during_the_sign_in_stays_private() {
    let user = Publisher::new("leaving");
    user.device.run_site("changed my mind");
    let mut publish = user.begin();
    publish.after(SIGN_IN);
    let _turn = no_other_servers();
    user.server("stop");
    let error = publish.finish().unwrap_err();
    assert!(error.contains("isn't running"), "{error}");
    assert!(!user.has_link());
    let started = user.server("start");
    assert!(!started.contains("public"), "{started}");
}

/// Someone may do both at nearly the same time, such as in two terminals.
#[test]
#[ignore = "needs Podman"]
fn a_server_that_was_made_private_meanwhile_is_not_called_public() {
    let user = Publisher::new("between");
    user.device.run_site("yes and no");
    let mut publish = user.begin();
    publish.after(SIGN_IN);
    user.on_website("signed-in");
    publish.after(ALLOW);

    // The other command is a moment faster, and hasn't ended the link yet.
    let store = Store::<Server>::open(&user.device.state.path().join("sayw/servers")).unwrap();
    let lock = store.lock().unwrap();
    user.on_website("funnel-allowed");
    let mut server = store.load(&user.device.server.parse().unwrap()).unwrap();
    let server = server.as_mut().unwrap();
    server.public.as_mut().unwrap().on = false;
    store.save(server).unwrap();
    drop(lock);
    let error = publish.finish().unwrap_err();
    assert!(error.contains("made it private again"), "{error}");
    assert!(!user.has_link());
}

/// What the user has confirmed may no longer be true then. And the other command may have made
/// sure that the server is private.
#[test]
#[ignore = "needs Podman"]
fn a_server_stays_private_if_another_command_was_faster() {
    let user = Publisher::new("overtaken");
    user.device.run_site("first one wins");
    let mut publish = Running::new(&mut user.command(&["publish", &user.device.server]));
    publish.after("Anyone on the internet");
    assert!(user.server("unpublish").contains("private already"));
    publish.type_line(&user.device.server);
    let error = publish.finish().unwrap_err();
    assert!(error.contains("in the meantime"), "{error}");
    assert_eq!(user.row(), "");
    assert!(!user.has_link());
    // Nothing else is in the way.
    user.publish();
}

/// The disk may be full, but the link has to go in any case.
#[test]
#[ignore = "needs Podman"]
fn a_link_ends_even_if_the_settings_cannot_be_saved() {
    let user = Publisher::new("full");
    user.device.run_site("no room");
    user.publish();
    // Settings are written here first.
    let new = format!("sayw/servers/{}.new", user.device.server);
    let new = user.device.state.path().join(new);
    fs::create_dir(&new).unwrap();
    let error = user.sayw(&["unpublish", &user.device.server]).unwrap_err();
    fs::remove_dir(&new).unwrap();
    assert!(error.contains("couldn't use"), "{error}");
    assert!(!user.has_link());
}

/// Some accounts are set up like this. The last step may also end without waiting.
#[test]
#[ignore = "needs Podman"]
fn a_link_may_need_approval_first() {
    let user = Publisher::new("approved");
    user.device.run_site("may I?");
    let mut publish = user.begin();
    publish.after(SIGN_IN);
    user.on_website("must-approve");
    user.on_website("does-not-wait");
    user.on_website("signed-in");
    publish.after(APPROVE);
    user.on_website("approved");
    publish.after(ALLOW);
    assert!(user.visit().is_err());
    user.on_website("funnel-allowed");
    publish.after("https://");
    publish.finish().unwrap();
    assert_eq!(user.visit().unwrap(), "may I?");
}

#[test]
#[ignore = "needs Podman"]
fn an_expired_sign_in_can_be_renewed() {
    let user = Publisher::new("renewed");
    user.device.run_site("long time no see");
    let public = user.publish();
    user.on_website("expired");
    let sign_in = "/var/lib/tailscale/signed-in";
    user.inside(&["busybox", "rm", sign_in]).unwrap();
    let row = user.row();
    let hint = format!("sayw publish {}", user.device.server);
    assert!(row.contains("not public") && row.contains(&hint), "{row}");

    // The user has confirmed it before.
    let mut publish = Running::new(&mut user.command(&["publish", &user.device.server]));
    publish.after(SIGN_IN);
    user.on_website("signed-in");
    assert_eq!(publish.after("https://"), public);
    publish.finish().unwrap();
    assert_eq!(user.visit().unwrap(), "long time no see");
}

#[test]
#[ignore = "needs Podman"]
fn an_app_can_be_public_too() {
    let user = Publisher::new("app");
    let name = user.device.server.as_str();
    // The user nobody, whose high number must leave some for the link.
    let image = Image::with_settings(&format!("{name}-app"), PAGE, &["USER 65534"]);
    let turn = no_other_servers();
    let options = ["run", name, "--app", &image.name, "--ram", "256MB"];
    let started = user.sayw(&options).unwrap();
    drop(turn);
    let public = user.publish();
    assert_eq!(user.visit().unwrap(), "<h1>My app</h1>");
    assert!(get(address(&started)).unwrap().ends_with("<h1>My app</h1>"));

    let _turn = no_other_servers();
    let link = process_of(&user.service());
    let updated = user.sayw(&["update", name, "--keep", "/extra"]).unwrap();
    assert!(updated.contains(&format!("https://{public}")), "{updated}");
    assert_ne!(process_of(&user.service()), link);
    user.wait_until_public(&public);
    assert_eq!(user.visit().unwrap(), "<h1>My app</h1>");
}

#[test]
#[ignore = "needs Podman"]
fn a_link_moves_to_a_newer_program_although_its_app_does_not() {
    let user = Publisher::with(Device::with_own_program("newer"));
    let name = user.device.server.as_str();
    let image = Image::new(&format!("{name}-app"), PAGE);
    let _turn = no_other_servers();
    let options = ["run", name, "--app", &image.name, "--ram", "256MB"];
    user.sayw(&options).unwrap();
    let public = user.publish();
    let app = || process_of(&format!("sayw-{name}.service"));
    let before = (app(), process_of(&user.service()));
    user.device.replace_program();
    user.sayw(&["internal-resume"]).unwrap();
    assert_eq!(app(), before.0, "it would lose its files");
    assert_ne!(process_of(&user.service()), before.1);
    user.wait_until_public(&public);
    assert_eq!(user.visit().unwrap(), "<h1>My app</h1>");
}

#[test]
#[ignore = "needs Podman"]
fn only_a_running_server_can_be_public() {
    let user = Publisher::new("asleep");
    let error = user.sayw(&["publish", "nobody"]).unwrap_err();
    assert!(error.contains("no server called nobody"), "{error}");
    let error = user.sayw(&["unpublish", "nobody"]).unwrap_err();
    assert!(error.contains("no server called nobody"), "{error}");
    user.device.run_site("zzz");
    user.server("stop");
    let error = user.sayw(&["publish", &user.device.server]).unwrap_err();
    let hint = format!("sayw start {}", user.device.server);
    assert!(error.contains(&hint), "{error}");
}

/// The server itself works without Tailscale, so it starts in any case.
#[test]
#[ignore = "needs Podman"]
fn a_server_starts_even_if_its_link_cannot() {
    let user = Publisher::new("partly");
    let address = user.device.run_site("half of it");
    let public = user.publish();
    let _turn = no_other_servers();
    let without = |args: &[&str]| {
        let mut command = user.command(args);
        command.env("SAYW_TAILSCALE_IMAGE", "localhost/no-such-image");
        result(command.output().unwrap())
    };
    user.server("stop");
    let started = without(&["start", &user.device.server]).unwrap();
    assert!(started.contains("isn't public"), "{started}");
    assert!(started.contains("no-such-image"), "{started}");
    assert!(get(&address).unwrap().ends_with("half of it"));
    assert!(!user.has_link());

    user.device.log_out();
    let error = without(&["internal-resume"]).unwrap_err();
    assert!(error.contains("no-such-image"), "{error}");
    assert!(get(&address).unwrap().ends_with("half of it"));
    let row = user.row();
    assert!(row.contains("not public"), "{row}");

    // The next chance.
    user.sayw(&["internal-resume"]).unwrap();
    user.wait_until_public(&public);

    // And what the advice says, which works at once.
    user.server("stop");
    let started = without(&["start", &user.device.server]).unwrap();
    let advice = format!("sayw publish {}", user.device.server);
    assert!(started.contains(&advice), "{started}");
    let again = user.server("publish");
    assert!(again.contains(&format!("https://{public}")), "{again}");
}
