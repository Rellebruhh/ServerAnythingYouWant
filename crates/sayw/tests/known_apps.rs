//! Popular apps that go by a short name.
//!
//! The tests with their real images need a systemd user session, Podman 5, nftables and curl,
//! and download about 5 GB. So they run only when asked, one app at a time:
//! `cargo test --test known_apps -- --ignored --nocapture --test-threads=1`.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    collections::BTreeSet,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use common::{Running, address, result};

const SETTINGS: &str = concat!(env!("CARGO_TARGET_TMPDIR"), "/known-apps");

fn command(args: &[&str]) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_sayw"));
    command.args(args).env("XDG_STATE_HOME", SETTINGS);
    command
}

fn sayw(args: &[&str]) -> Result<String, String> {
    result(command(args).output().unwrap())
}

/// The names in the list, each with the RAM that it recommends.
fn list() -> Vec<(String, String)> {
    let list = sayw(&["apps"]).unwrap();
    let apps = list.lines().skip(1).take_while(|line| !line.is_empty());
    let apps = apps.map(|line| {
        let mut words = line.split_whitespace().map(str::to_owned);
        let mut next = || words.next().unwrap();
        (next(), format!("{}{}", next(), next()))
    });
    apps.collect()
}

#[test]
fn a_popular_app_only_needs_an_amount_of_ram() {
    let apps = list();
    let vaultwarden = ("vaultwarden".to_owned(), "256MB".to_owned());
    assert!(apps.contains(&vaultwarden), "{apps:?}");
    let error = sayw(&["run", "passwords", "--app", "vaultwarden"]).unwrap_err();
    assert!(error.contains("for example: --ram 256MB"), "{error}");
}

/// Everyone would know a password that is the same everywhere.
#[test]
fn the_user_chooses_the_password_of_an_app() {
    // No device can give that much, so nothing is downloaded.
    let run = ["run", "files", "--app", "nextcloud", "--ram", "9000GB"];
    let mut asking = Running::new(&mut command(&run));
    asking.after("Choose a password for nextcloud.");
    asking.type_line("too short");
    asking.after("Use at least 10 characters.");
    asking.type_line("long enough");
    asking.type_line("long enough, but different");
    asking.after("The two differ.");
    asking.type_line("long enough");
    asking.type_line("long enough");
    let error = asking.finish().unwrap_err();
    assert!(error.contains("RAM"), "{error}");
    assert!(!error.contains("long enough"), "{error}");

    // Nobody is there to type it.
    let error = sayw(&run).unwrap_err();
    assert!(error.contains("nextcloud needs a password"), "{error}");
    let given = ["--set", "NEXTCLOUD_ADMIN_PASSWORD=given"];
    let error = sayw(&[&run[..], &given].concat()).unwrap_err();
    assert!(!error.contains("password"), "{error}");
}

/// A test for each app, and what the title of its first page says.
macro_rules! apps {
    ($($name:ident = $app:literal: $title:literal,)*) => {
        #[test]
        fn every_app_has_a_test() {
            let listed: Vec<_> = list().into_iter().map(|(name, _)| name).collect();
            assert_eq!(listed, [$($app),*]);
        }

        $(
            #[test]
            #[ignore = "downloads the real image"]
            fn $name() {
                works($app, $title);
            }
        )*
    };
}

apps! {
    actual = "actual": "Actual",
    audiobookshelf = "audiobookshelf": "- abs",
    changedetection = "changedetection": "Change Detection",
    code_server = "code-server": "code-server login",
    drawio = "drawio": "Flowchart Maker",
    excalidraw = "excalidraw": "Excalidraw",
    freshrss = "freshrss": "FreshRSS",
    gitea = "gitea": "Gitea",
    gotify = "gotify": "Gotify",
    grafana = "grafana": "Grafana",
    linkding = "linkding": "Linkding",
    memos = "memos": "Memos",
    nextcloud = "nextcloud": "Nextcloud",
    ntfy = "ntfy": "ntfy",
    privatebin = "privatebin": "PrivateBin",
    searxng = "searxng": "SearXNG",
    silverbullet = "silverbullet": "SilverBullet",
    trilium = "trilium": "Trilium",
    uptime_kuma = "uptime-kuma": "Uptime Kuma",
    vaultwarden = "vaultwarden": "Vaultwarden",
    vikunja = "vikunja": "Vikunja",
}

/// One of the apps, running on this device.
struct App {
    /// Its name in the list.
    name: &'static str,
    server: String,
    address: String,
    /// The password that the user has chosen, if it needs one.
    password: String,
    /// The images that were on this device before.
    images: BTreeSet<String>,
}

/// What a browser gets.
struct Page {
    code: String,
    /// Where it ended up, or is sent next.
    url: String,
    text: String,
}

/// Options of curl that make it look like a certain visitor.
type Visitor = Vec<String>;

impl App {
    /// Someone on the internet. They come over HTTPS and through Tailscale, which says so, and
    /// from where.
    fn stranger(&self, address: &str) -> Visitor {
        let host = format!("{}.tail1234.ts.net", self.name);
        let headers = [
            format!("Host: {host}"),
            format!("Origin: https://{host}"),
            format!("X-Forwarded-Host: {host}"),
            "X-Forwarded-Proto: https".to_owned(),
            format!("X-Forwarded-For: {address}"),
        ];
        headers.map(|header| format!("-H{header}")).into()
    }

    fn curl(&self, visitor: &Visitor, more: &[&str], path: &str) -> Page {
        let url = format!("http://{}{path}", self.address);
        let options = ["--silent", "--max-time", "30", "--write-out"];
        let about = "\n%{http_code} %{url_effective} %{redirect_url}";
        let mut curl = Command::new("curl");
        let output = curl.args(options).arg(about).args(visitor).args(more);
        let output = output.arg(url).output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        let (text, about) = text.rsplit_once('\n').unwrap();
        let about: Vec<_> = about.split_whitespace().collect();
        Page {
            code: about.first().copied().unwrap_or_default().to_owned(),
            url: about.last().copied().unwrap_or_default().to_owned(),
            text: text.to_owned(),
        }
    }

    /// Waits until the title of the first page says this. Some apps show another page while
    /// they get ready.
    fn shows(&self, title: &str) {
        let started = Instant::now();
        loop {
            let follow = ["--location", "--max-redirs", "5"];
            let page = self.curl(&Visitor::new(), &follow, "/");
            let shown = page.text.split_once("<title").map(|(_, rest)| rest);
            let shown = shown.and_then(|rest| rest.split_once("</title>"));
            let shown = shown.map(|(title, _)| title.to_lowercase());
            if shown.is_some_and(|shown| shown.contains(&title.to_lowercase())) {
                return;
            }
            let start: String = page.text.chars().take(300).collect();
            assert!(
                started.elapsed() < Duration::from_mins(2),
                "{} shows {} {}: {start}",
                self.name,
                page.code,
                page.url
            );
            thread::sleep(Duration::from_secs(1));
        }
    }

    /// Whether this visitor can sign in with this password, unless there is none to choose.
    fn lets_in(&self, visitor: &Visitor, password: &str) -> Option<bool> {
        let account = format!("admin:{password}");
        let account = ["--user", &account, "--header", "OCS-APIRequest: true"];
        let is_admin = |path: &str| {
            let page = self.curl(visitor, &account, path);
            page.code == "200" && page.text.contains("admin")
        };
        Some(match self.name {
            "code-server" => {
                let form = format!("password={password}");
                let page = self.curl(visitor, &["--data-urlencode", &form], "/login");
                page.code == "302"
            }
            "gotify" => is_admin("/current/user"),
            "grafana" => is_admin("/api/user"),
            "linkding" => {
                let cookies = tempfile::NamedTempFile::new().unwrap();
                let cookies = cookies.path().to_str().unwrap();
                let cookies = ["--cookie", cookies, "--cookie-jar", cookies];
                let page = self.curl(visitor, &cookies, "/login/").text;
                let (_, token) = page.split_once(r#"csrfmiddlewaretoken" value=""#).unwrap();
                let (token, _) = token.split_once('"').unwrap();
                let form = [
                    format!("csrfmiddlewaretoken={token}"),
                    "username=admin".to_owned(),
                    format!("password={password}"),
                ];
                let form = form.iter().flat_map(|field| ["--data-urlencode", field]);
                let form: Vec<_> = cookies.into_iter().chain(form).collect();
                self.curl(visitor, &form, "/login/").code == "302"
            }
            "nextcloud" => is_admin("/ocs/v2.php/cloud/user?format=json"),
            _ => return None,
        })
    }

    /// Changes a setting so that strangers can't create accounts, and checks that.
    fn closes(&self) {
        let json = ["--header", "Content-Type: application/json", "--data"];
        let post = |data, path| {
            self.curl(
                &self.stranger("192.0.2.9"),
                &[&json[..], &[data]].concat(),
                path,
            )
        };
        let (setting, is_closed): (_, &dyn Fn() -> bool) = match self.name {
            "gitea" => ("GITEA__service__DISABLE_REGISTRATION=true", &|| {
                let page = self.curl(&Visitor::new(), &[], "/user/sign_up");
                assert_eq!(page.code, "200");
                !page.text.contains(r#"name="user_name""#)
            }),
            // The first of two steps, so there is no new account.
            "vaultwarden" => ("SIGNUPS_ALLOWED=false", &|| {
                let who = r#"{"email": "stranger@example.com", "name": "x"}"#;
                let path = "/identity/accounts/register/send-verification-email";
                post(who, path).code != "200"
            }),
            // Without a name and a password, there is no new account.
            "vikunja" => ("VIKUNJA_SERVICE_ENABLEREGISTRATION=false", &|| {
                post("{}", "/api/v1/register").code == "404"
            }),
            _ => return,
        };
        assert!(!is_closed(), "{} has no open sign-up", self.name);
        sayw(&["update", &self.server, "--set", setting]).unwrap();
        self.shows(self.name);
        assert!(is_closed(), "strangers can sign up in {}", self.name);
    }

    /// Asks for something that the app counts for each visitor, such as a wrong password. Not
    /// every app does that, or lets us say where the address of the visitor is.
    fn counts(&self, visitor: &Visitor) -> Option<Page> {
        let json = "Content-Type: application/json";
        let wrong = r#"{"username": "stranger", "password": "wrong password"}"#;
        let account = [
            "--user",
            "stranger:wrong password",
            "--header",
            "OCS-APIRequest: true",
        ];
        let (options, path): (&[&str], _) = match self.name {
            "nextcloud" => (&account, "/ocs/v2.php/cloud/user"),
            "ntfy" => (&[], "/test/json?poll=1"),
            "vaultwarden" => {
                let wrong = "grant_type=password&username=stranger@example.com&password=wrong&\
                             scope=api%20offline_access&client_id=web&device_identifier=x&device_name=x&device_type=9";
                (&["--data", wrong], "/identity/connect/token")
            }
            "vikunja" => (&["--header", json, "--data", wrong], "/api/v1/login"),
            _ => return None,
        };
        Some(self.curl(visitor, options, path))
    }

    /// Strangers can't guess passwords without end, and they can't use up the attempts of the
    /// user either.
    fn has_limits(&self) {
        let is_refused = |visitor| Some(self.counts(&visitor)?.code == "429");
        if is_refused(Visitor::new()).is_none() {
            return;
        }
        let guesses = |number: &u8| {
            let mut stranger = self.stranger("192.0.2.1");
            // Some apps believe this from anyone.
            stranger.push(format!("-HX-Real-IP: 198.51.100.{number}"));
            is_refused(stranger) == Some(true)
        };
        let count = (1..=100).position(|number| guesses(&number));
        println!("{} refuses a stranger after {count:?}", self.name);
        assert!(count.is_some_and(|count| count > 1), "{}", self.name);
        for other in [self.stranger("192.0.2.2"), Visitor::new()] {
            assert_eq!(is_refused(other), Some(false), "{}", self.name);
        }
    }
}

impl Drop for App {
    fn drop(&mut self) {
        let mut remove = Running::new(&mut command(&["remove", &self.server]));
        remove.try_type_line(&self.server);
        println!("{}", remove.finish().unwrap_or_else(|error| error));
        // There isn't room for the images of all apps.
        for image in images().difference(&self.images) {
            if let Err(error) = podman(&["image", "rm", image]) {
                println!("{error}");
            }
        }
    }
}

fn podman(args: &[&str]) -> Result<String, String> {
    result(Command::new("podman").args(args).output().unwrap())
}

/// All images on this device.
fn images() -> BTreeSet<String> {
    let list = podman(&["images", "--quiet", "--no-trunc"]).unwrap_or_default();
    list.lines().map(str::to_owned).collect()
}

/// Runs an app with nothing but its name, the way a person would.
fn works(name: &'static str, title: &str) {
    let started = Instant::now();
    let (_, ram) = list().into_iter().find(|(app, _)| app == name).unwrap();
    let mut app = App {
        name,
        server: format!("test-{name}"),
        address: String::new(),
        password: format!("chosen-by-{}", std::process::id()),
        images: images(),
    };
    let run = ["run", &app.server, "--app", name, "--ram", &ram];
    let mut asking = Running::new(&mut command(&run));
    // It asks twice, or not at all.
    for _ in 0..2 {
        asking.try_type_line(&app.password);
    }
    let text = asking.finish().unwrap();
    println!("{text}\n{name} took {:?}", started.elapsed());
    address(&text).clone_into(&mut app.address);
    let hint = text.lines().last().unwrap();
    assert!(hint.contains("login") || hint.contains("Sign in"), "{hint}");

    app.shows(title);
    // Everyone on the internet comes through Tailscale, over HTTPS.
    let stranger = app.stranger("192.0.2.1");
    let page = app.curl(&stranger, &[], "/");
    println!("public: {} {}", page.code, page.url);
    assert!(page.code.starts_with(['2', '3']), "{name}: {}", page.code);
    let insecure = format!("http://{name}.tail1234.ts.net");
    assert!(!page.url.starts_with(&insecure), "{name}: {}", page.url);

    let wrong = format!("not-{}", app.password);
    for visitor in [&Visitor::new(), &stranger] {
        assert_ne!(app.lets_in(visitor, &app.password), Some(false), "{name}");
        assert_ne!(app.lets_in(visitor, &wrong), Some(true), "{name}");
    }

    let list = sayw(&["list"]).unwrap();
    println!("{list}");
    sayw(&["stop", &app.server]).unwrap();
    let started = Instant::now();
    sayw(&["start", &app.server]).unwrap();
    println!("{name} is back after {:?}", started.elapsed());
    app.shows(title);
    let user = Visitor::new();
    assert_ne!(app.lets_in(&user, &app.password), Some(false), "{name}");
    app.has_limits();
    app.closes();
}
