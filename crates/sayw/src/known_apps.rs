//! Popular apps that go by a short name, and how to run them here.
//!
//! `tests/known_apps.rs` tries them with the real images.

use std::{error::Error, num::NonZero, str::FromStr};

use sayw_core::{MIB, secret};
use sayw_runtime::{
    options::{AppOptions, Setting},
    server::{AppFolder, ImageName, InvalidImage},
};

use crate::{
    manager::WantedApp,
    ram::{GIB, at_most, typed},
    terminal::{new_password, say},
};

/// How long the password of an app has to be. Some don't take a shorter one.
const MIN_CHARS: usize = 10;

/// A popular app.
#[derive(Debug, PartialEq, Eq)]
pub struct KnownApp {
    /// What the user types.
    pub name: &'static str,
    /// What it is for.
    pub about: &'static str,
    /// Where its makers publish the image, and the version that gets updates.
    image: (&'static str, &'static str),
    port: u16,
    /// An amount of RAM with some room.
    ram_bytes: u64,
    login: Login,
    /// Whether everyone can create an account, once there is one.
    sign_ups: SignUps,
    /// The user of its image, if the usual one needs more rights.
    user: Option<&'static str>,
    /// Folders to keep, besides those that its image declares as volumes.
    keeps: &'static [&'static str],
    /// Other folders that it writes to.
    temp: &'static [&'static str],
    settings: &'static [&'static str],
    /// A setting that has to be a secret of its own.
    secret: Option<&'static str>,
    arguments: &'static [&'static str],
}

/// Who can use an app that has just started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Login {
    /// Everyone who can open it.
    None,
    /// Whoever sets up the first login. It is often the administrator.
    First,
    /// Only the user, who has chosen this password beforehand.
    Password {
        /// The setting for it.
        setting: &'static str,
        /// The name that belongs to it.
        user: Option<&'static str>,
    },
}

/// Whether everyone can create an account in an app.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SignUps {
    /// Only those that the user allows.
    Closed,
    /// Until the app has this setting.
    OpenUntil(&'static str),
    /// Until the user turns it off in the app.
    Open,
}

/// What strangers can do with an app if it is public.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Strangers {
    /// Only the app itself knows.
    Unknown,
    /// Whatever they want, because it comes without a login.
    UseIt,
    /// Set up the first login, if the user hasn't.
    BeFirst,
    /// Create accounts, unless the app gets this setting. Without one, the user can turn that
    /// off in the app.
    SignUp(Option<Setting>),
    /// Nothing without the password that the user has chosen.
    Nothing,
}

const USUAL: KnownApp = KnownApp {
    name: "",
    about: "",
    image: ("", "latest"),
    port: 80,
    ram_bytes: 128 * MIB,
    login: Login::First,
    sign_ups: SignUps::Closed,
    user: None,
    keeps: &[],
    temp: &[],
    settings: &[],
    secret: None,
    arguments: &[],
};

/// All of them, in the order of their names.
///
/// To an app, all visitors look like this device. For strangers on the internet, Tailscale puts
/// their real address into the header `X-Forwarded-For`, whatever they send there themselves.
/// Apps that limit each visitor are told to look there. Otherwise a stranger could use up the
/// attempts of the user, or make up an address for each password that they guess.
pub const KNOWN: &[KnownApp] = &[
    KnownApp {
        name: "actual",
        about: "Budgets and personal finances",
        image: ("docker.io/actualbudget/actual-server", "latest"),
        port: 5006,
        ram_bytes: 512 * MIB,
        keeps: &["/data"],
        ..USUAL
    },
    KnownApp {
        name: "audiobookshelf",
        about: "Audiobooks and podcasts",
        image: ("ghcr.io/advplyr/audiobookshelf", "latest"),
        ram_bytes: 512 * MIB,
        keeps: &["/config", "/metadata", "/audiobooks", "/podcasts"],
        ..USUAL
    },
    KnownApp {
        name: "changedetection",
        about: "Watches web pages for changes",
        image: ("ghcr.io/dgtlmoon/changedetection.io", "latest"),
        port: 5000,
        ram_bytes: 256 * MIB,
        login: Login::None,
        keeps: &["/datastore"],
        ..USUAL
    },
    KnownApp {
        name: "code-server",
        about: "Code editor and terminal in the browser",
        image: ("docker.io/codercom/code-server", "latest"),
        port: 8080,
        ram_bytes: GIB,
        login: Login::Password {
            setting: "PASSWORD",
            user: None,
        },
        keeps: &["/home/coder"],
        ..USUAL
    },
    KnownApp {
        name: "drawio",
        about: "Diagrams and flowcharts",
        image: ("docker.io/jgraph/drawio", "latest"),
        port: 8080,
        ram_bytes: 512 * MIB,
        login: Login::None,
        temp: &["/usr/local/tomcat/logs", "/usr/local/tomcat/work"],
        ..USUAL
    },
    KnownApp {
        name: "excalidraw",
        about: "Whiteboard for sketches",
        image: ("docker.io/excalidraw/excalidraw", "latest"),
        login: Login::None,
        user: Some("101:101"),
        temp: &["/var/cache/nginx"],
        ..USUAL
    },
    KnownApp {
        name: "freshrss",
        about: "News feeds",
        image: ("docker.io/freshrss/freshrss", "latest"),
        ram_bytes: 256 * MIB,
        user: Some("33:33"),
        keeps: &["/var/www/FreshRSS/data", "/var/www/FreshRSS/extensions"],
        temp: &["/run/apache2", "/var/lib/php/sessions", "/var/log/apache2"],
        ..USUAL
    },
    KnownApp {
        name: "gitea",
        about: "Git repositories",
        image: ("docker.io/gitea/gitea", "latest-rootless"),
        port: 3000,
        ram_bytes: 512 * MIB,
        sign_ups: SignUps::OpenUntil("GITEA__service__DISABLE_REGISTRATION=true"),
        // Only its web pages can be reached.
        settings: &["GITEA__server__DISABLE_SSH=true"],
        // With one, it doesn't ask the first visitor which database to use.
        secret: Some("SECRET_KEY"),
        ..USUAL
    },
    KnownApp {
        name: "gotify",
        about: "Messages from your scripts",
        image: ("docker.io/gotify/server", "latest"),
        login: Login::Password {
            setting: "GOTIFY_DEFAULTUSER_PASS",
            user: Some("GOTIFY_DEFAULTUSER_NAME"),
        },
        keeps: &["/app/data"],
        settings: &["GOTIFY_DEFAULTUSER_NAME=admin"],
        ..USUAL
    },
    KnownApp {
        name: "grafana",
        about: "Charts of measurements",
        image: ("docker.io/grafana/grafana", "latest"),
        port: 3000,
        ram_bytes: 512 * MIB,
        login: Login::Password {
            setting: "GF_SECURITY_ADMIN_PASSWORD",
            user: Some("GF_SECURITY_ADMIN_USER"),
        },
        keeps: &["/var/lib/grafana"],
        settings: &["GF_SECURITY_ADMIN_USER=admin"],
        ..USUAL
    },
    KnownApp {
        name: "linkding",
        about: "Bookmarks",
        image: ("docker.io/sissbruecker/linkding", "latest"),
        port: 9090,
        ram_bytes: 256 * MIB,
        login: Login::Password {
            setting: "LD_SUPERUSER_PASSWORD",
            user: Some("LD_SUPERUSER_NAME"),
        },
        user: Some("33:33"),
        keeps: &["/etc/linkding/data"],
        settings: &["LD_SUPERUSER_NAME=admin"],
        ..USUAL
    },
    KnownApp {
        name: "memos",
        about: "Short notes",
        image: ("docker.io/neosmemo/memos", "stable"),
        port: 5230,
        sign_ups: SignUps::Open,
        user: Some("10001:10001"),
        ..USUAL
    },
    KnownApp {
        name: "nextcloud",
        about: "Files, calendars and contacts",
        image: ("docker.io/library/nextcloud", "stable"),
        ram_bytes: GIB,
        login: Login::Password {
            setting: "NEXTCLOUD_ADMIN_PASSWORD",
            user: Some("NEXTCLOUD_ADMIN_USER"),
        },
        user: Some("33:33"),
        settings: &[
            "SQLITE_DATABASE=nextcloud",
            "NEXTCLOUD_ADMIN_USER=admin",
            // Its addresses on the user's devices, and its public one.
            "NEXTCLOUD_TRUSTED_DOMAINS=*.localhost *.ts.net",
            // It has to know that strangers come over HTTPS, and from where. This device has a
            // different address in each home network, but always one of these.
            "TRUSTED_PROXIES=10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 \
             169.254.0.0/16",
            // Its web server would believe any address that strangers make up. To turn that
            // off, it changes files in the folders below.
            "APACHE_DISABLE_REWRITE_IP=1",
        ],
        temp: &["/etc/apache2/conf-enabled", "/var/lib/apache2/conf"],
        ..USUAL
    },
    KnownApp {
        name: "ntfy",
        about: "Notifications for your phone",
        image: ("docker.io/binwiederhier/ntfy", "latest"),
        login: Login::None,
        keeps: &["/var/cache/ntfy", "/etc/ntfy"],
        settings: &["NTFY_BEHIND_PROXY=true"],
        arguments: &["serve"],
        ..USUAL
    },
    KnownApp {
        name: "privatebin",
        about: "Encrypted texts that expire",
        image: ("docker.io/privatebin/nginx-fpm-alpine", "latest"),
        port: 8080,
        login: Login::None,
        ..USUAL
    },
    KnownApp {
        name: "searxng",
        about: "Web search without tracking",
        image: ("docker.io/searxng/searxng", "latest"),
        port: 8080,
        ram_bytes: 256 * MIB,
        login: Login::None,
        ..USUAL
    },
    KnownApp {
        name: "silverbullet",
        about: "Linked notes",
        image: ("ghcr.io/silverbulletmd/silverbullet", "latest"),
        port: 3000,
        ram_bytes: 256 * MIB,
        user: Some("1000:1000"),
        keeps: &["/space"],
        ..USUAL
    },
    KnownApp {
        name: "trilium",
        about: "Large collections of notes",
        image: ("docker.io/triliumnext/trilium", "latest"),
        port: 8080,
        ram_bytes: 256 * MIB,
        user: Some("1000:1000"),
        keeps: &["/home/node/trilium-data"],
        settings: &["TRILIUM_NETWORK_TRUSTEDREVERSEPROXY=uniquelocal"],
        ..USUAL
    },
    KnownApp {
        name: "uptime-kuma",
        about: "Watches whether websites are up",
        image: ("docker.io/louislam/uptime-kuma", "2-rootless"),
        port: 3001,
        ram_bytes: 512 * MIB,
        keeps: &["/app/data"],
        ..USUAL
    },
    KnownApp {
        name: "vaultwarden",
        about: "Passwords, for the Bitwarden apps",
        image: ("docker.io/vaultwarden/server", "latest"),
        ram_bytes: 256 * MIB,
        sign_ups: SignUps::OpenUntil("SIGNUPS_ALLOWED=false"),
        settings: &["IP_HEADER=X-Forwarded-For"],
        ..USUAL
    },
    KnownApp {
        name: "vikunja",
        about: "To-do lists and projects",
        image: ("docker.io/vikunja/vikunja", "latest"),
        port: 3456,
        ram_bytes: 256 * MIB,
        sign_ups: SignUps::OpenUntil("VIKUNJA_SERVICE_ENABLEREGISTRATION=false"),
        keeps: &["/app/vikunja/files", "/db"],
        settings: &[
            // It would need to know its public address.
            "VIKUNJA_CORS_ENABLE=false",
            "VIKUNJA_SERVICE_IPEXTRACTIONMETHOD=xff",
        ],
        // Without one, everyone has to sign in again after each start.
        secret: Some("VIKUNJA_SERVICE_SECRET"),
        ..USUAL
    },
];

/// All of them, for the user.
pub fn list() -> String {
    let row = |name: &str, ram: &str, about: &str| format!("{name:<16}  {ram:<7}  {about}\n");
    let apps = KNOWN.iter();
    let rows = apps.map(|app| row(app.name, &at_most(app.ram_bytes), app.about));
    let rows: String = rows.collect();
    let title = row("NAME", "RAM", "WHAT IT IS");
    format!("{title}{rows}\nRun one with: sayw run my-app --app NAME --ram AMOUNT")
}

/// An app that the user has chosen, by a short name or by the address of its image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub image: ImageName,
    pub known: Option<&'static KnownApp>,
}

impl FromStr for Choice {
    type Err = InvalidImage;

    fn from_str(typed: &str) -> Result<Self, InvalidImage> {
        let (name, version) = match typed.split_once(':') {
            Some((name, version)) => (name, Some(version)),
            None => (typed, None),
        };
        let mut known = KNOWN.iter();
        let Some(app) = known.find(|app| app.name.eq_ignore_ascii_case(name)) else {
            let image = typed.parse()?;
            return Ok(Self { image, known: None });
        };
        let (place, usual) = app.image;
        let version = version.unwrap_or(usual);
        // Anything else would be part of the address.
        if version.is_empty() || version.contains('/') {
            return Err(InvalidImage);
        }
        Ok(Self {
            image: format!("{place}:{version}").parse()?,
            known: Some(app),
        })
    }
}

impl Choice {
    /// What to run. What the user has `said` counts more than what is usual for the app.
    pub fn wanted(
        self,
        port: Option<NonZero<u16>>,
        keeps: Vec<AppFolder>,
        said: AppOptions,
    ) -> Result<WantedApp, Box<dyn Error>> {
        let Some(app) = self.known else {
            return Ok(WantedApp {
                image: self.image,
                port,
                keeps,
                options: said,
            });
        };
        let mut kept = parsed(app.keeps)?;
        kept.extend(keeps);
        let mut options = app.options()?.with(said);
        if let Login::Password { setting, .. } = app.login
            && value(&options, setting).is_none()
        {
            options.settings.push(app.ask_for(setting)?);
        }
        Ok(WantedApp {
            image: self.image,
            port: port.or(NonZero::new(app.port)),
            keeps: kept,
            options,
        })
    }
}

/// Reads texts of the list.
fn parsed<T: FromStr>(texts: &[&str]) -> Result<Vec<T>, T::Err> {
    texts.iter().map(|text| text.parse()).collect()
}

/// What an app has for this setting.
fn value<'a>(options: &'a AppOptions, name: &str) -> Option<&'a str> {
    let mut settings = options.settings.iter();
    settings
        .find(|setting| setting.name() == name)
        .map(Setting::value)
}

impl KnownApp {
    /// What to say if the user hasn't chosen an amount of RAM.
    pub fn choose_ram(&self) -> String {
        let (name, ram) = (self.name, typed(self.ram_bytes));
        format!("choose how much RAM {name} may use, for example: --ram {ram}")
    }

    /// How to run it if the user says nothing about that.
    fn options(&self) -> Result<AppOptions, Box<dyn Error>> {
        let mut settings: Vec<Setting> = parsed(self.settings)?;
        if let Some(name) = self.secret {
            settings.push(format!("{name}={}", secret::text()?).parse()?);
        }
        Ok(AppOptions {
            user: self.user.map(str::parse).transpose()?,
            temp: parsed(self.temp)?,
            settings,
            arguments: self.arguments.iter().map(ToString::to_string).collect(),
        })
    }

    /// Lets the user choose the password for this setting.
    fn ask_for(&self, setting: &str) -> Result<Setting, Box<dyn Error>> {
        say(&format!("Choose a password for {}.", self.name));
        let problem = |password: &str| {
            let is_short = password.chars().count() < MIN_CHARS;
            is_short.then_some("Use at least 10 characters.")
        };
        let password = new_password(problem)?;
        let password = password.ok_or_else(|| format!("{} needs a password", self.name))?;
        Ok(format!("{setting}={password}").parse()?)
    }

    /// What the user should do once it runs with these options.
    pub fn next_step(&self, options: &AppOptions) -> String {
        match self.login {
            Login::None => {
                "It comes without a login, so anyone who can open it can use it.".to_owned()
            }
            Login::First => "Open it now and set up your login, because the first one is often \
                             the administrator."
                .to_owned(),
            Login::Password { user, .. } => {
                let user = user.and_then(|setting| value(options, setting));
                let user = user.map_or_else(String::new, |user| format!(" as {user}"));
                format!("Sign in{user} with the password that you chose.")
            }
        }
    }
}

impl Strangers {
    /// What they can do with the app in this image, if it has these options.
    pub fn new(image: &ImageName, options: &AppOptions) -> Self {
        let place = place(image);
        let Some(app) = KNOWN.iter().find(|app| app.image.0 == place) else {
            return Self::Unknown;
        };
        match (app.login, app.sign_ups) {
            (Login::None, _) => Self::UseIt,
            (Login::Password { setting, .. }, _) => match value(options, setting) {
                // Then it has one that everyone knows, or asks the first visitor for one.
                None | Some("") => Self::Unknown,
                Some(_) => Self::Nothing,
            },
            (Login::First, SignUps::Closed) => Self::BeFirst,
            (Login::First, SignUps::Open) => Self::SignUp(None),
            (Login::First, SignUps::OpenUntil(setting)) => match setting.parse() {
                Ok(setting) if options.settings.contains(&setting) => Self::BeFirst,
                closes => Self::SignUp(closes.ok()),
            },
        }
    }
}

/// Whether this setting is what turns off the sign-ups of an app in the list.
pub fn closes(setting: &Setting) -> bool {
    KNOWN.iter().any(|app| match app.sign_ups {
        SignUps::OpenUntil(closes) => closes.parse().as_ref() == Ok(setting),
        SignUps::Closed | SignUps::Open => false,
    })
}

/// The address of an image without its version.
fn place(image: &ImageName) -> &str {
    let image = image.as_str();
    let image = image.split_once('@').map_or(image, |(image, _)| image);
    match image.rsplit_once(':') {
        // What comes after a port belongs to the address.
        Some((place, version)) if !version.contains('/') => place,
        _ => image,
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use sayw_core::budget::RamBudget;
    use sayw_runtime::server::is_plain;

    use super::*;

    fn choice(typed: &str) -> Choice {
        typed.parse().unwrap()
    }

    fn options(settings: &[&str]) -> AppOptions {
        AppOptions {
            settings: settings.iter().map(|text| text.parse().unwrap()).collect(),
            ..AppOptions::default()
        }
    }

    /// What the program runs if the user says nothing but the name. The password is there, so
    /// that nobody is asked.
    fn usual(app: &KnownApp) -> WantedApp {
        let password = match app.login {
            Login::Password { setting, .. } => options(&[&format!("{setting}=long enough")]),
            _ => AppOptions::default(),
        };
        let wanted = choice(app.name).wanted(None, Vec::new(), password);
        wanted.unwrap()
    }

    #[test]
    fn every_known_app_can_be_run() {
        assert!(KNOWN.len() > 10);
        assert!(KNOWN.is_sorted_by(|one, next| one.name < next.name));
        for app in KNOWN {
            assert!(is_plain(app.name) && app.name.len() <= 16, "{app:?}");
            assert!(app.about.starts_with(char::is_uppercase), "{app:?}");
            assert!(
                !app.about.ends_with('.') && app.about.len() <= 50,
                "{app:?}"
            );
            assert!(app.ram_bytes >= RamBudget::MIN_BYTES, "{app:?}");
            let ram = crate::ram::parse(&typed(app.ram_bytes));
            assert_eq!(ram, Ok(app.ram_bytes), "{app:?}");

            let wanted = usual(app);
            let (place, version) = app.image;
            // Its address is complete, so nothing has to be guessed.
            assert_eq!(wanted.image.as_str(), format!("{place}:{version}"));
            assert_eq!(wanted.port, NonZero::new(app.port), "{app:?}");
            let kept: BTreeSet<_> = wanted.keeps.iter().collect();
            assert!(!kept.iter().any(|folder| folder.is_temporary()), "{app:?}");
            assert!(
                !wanted
                    .options
                    .temp
                    .iter()
                    .any(|folder| kept.contains(folder)),
                "{app:?}"
            );
            assert!(wanted.options.is_short_enough(), "{app:?}");
            if let SignUps::OpenUntil(setting) = app.sign_ups {
                assert!(setting.parse::<Setting>().is_ok(), "{app:?}");
            }
        }
    }

    #[test]
    fn a_popular_app_goes_by_a_short_name() {
        let vaultwarden = KNOWN.iter().find(|app| app.name == "vaultwarden");
        assert!(vaultwarden.is_some());
        for (typed, image) in [
            ("vaultwarden", "docker.io/vaultwarden/server:latest"),
            ("Vaultwarden", "docker.io/vaultwarden/server:latest"),
            ("vaultwarden:1.38.0", "docker.io/vaultwarden/server:1.38.0"),
        ] {
            let choice = choice(typed);
            assert_eq!(choice.image.as_str(), image);
            assert_eq!(choice.known, vaultwarden, "{typed}");
        }
        // Whoever gives an address gets what is there, and nothing else.
        for (typed, image) in [
            ("nginx", "docker.io/library/nginx"),
            (
                "docker.io/vaultwarden/server",
                "docker.io/vaultwarden/server",
            ),
            ("me/vaultwarden", "docker.io/me/vaultwarden"),
        ] {
            let choice = choice(typed);
            assert_eq!(choice.image.as_str(), image);
            assert_eq!(choice.known, None, "{typed}");
        }
        for typed in ["", "vaultwarden:", "vaultwarden:1 2", "vaultwarden:../x"] {
            assert_eq!(typed.parse::<Choice>(), Err(InvalidImage), "{typed:?}");
        }
    }

    #[test]
    fn the_user_can_say_something_else() {
        let nextcloud = usual(choice("nextcloud").known.unwrap());
        assert_eq!(nextcloud.port, NonZero::new(80));
        let said = AppOptions {
            user: Some("1000".parse().unwrap()),
            ..options(&["NEXTCLOUD_ADMIN_USER=me", "NEXTCLOUD_ADMIN_PASSWORD=x"])
        };
        let more = vec!["/more".parse().unwrap()];
        let wanted = choice("nextcloud").wanted(NonZero::new(8080), more, said.clone());
        let wanted = wanted.unwrap();
        assert_eq!(wanted.port, NonZero::new(8080));
        assert!(wanted.keeps.iter().any(|folder| folder.as_str() == "/more"));
        assert_eq!(wanted.options.user, said.user);
        let has = |setting: &Setting| wanted.options.settings.contains(setting);
        assert!(said.settings.iter().all(has));
        // The rest stays.
        let count = wanted.options.settings.len();
        assert_eq!(count, nextcloud.options.settings.len());

        // Nothing is added to an app that isn't known.
        let wanted = choice("nginx").wanted(None, Vec::new(), said.clone());
        let wanted = wanted.unwrap();
        assert_eq!((wanted.port, wanted.options), (None, said));
    }

    #[test]
    fn a_secret_is_different_each_time() {
        let apps = KNOWN.iter().filter(|app| app.secret.is_some());
        assert!(apps.clone().count() > 1);
        for app in apps {
            let name = app.secret.unwrap();
            let secret = || {
                let options = usual(app).options;
                let secret = value(&options, name).unwrap();
                secret.to_owned()
            };
            assert!(secret() != secret(), "{}", app.name);
            assert!(secret().len() > 32, "{}", app.name);
            // The user may have one already.
            let said = options(&[&format!("{name}=mine")]);
            let wanted = choice(app.name).wanted(None, Vec::new(), said).unwrap();
            assert_eq!(value(&wanted.options, name), Some("mine"));
        }
    }

    #[test]
    fn the_user_learns_how_to_sign_in() {
        let next = |name: &str, more: &[&str]| {
            let known = choice(name).known.unwrap();
            known.next_step(&usual(known).options.with(options(more)))
        };
        let vaultwarden = next("vaultwarden", &[]);
        assert!(vaultwarden.contains("set up your login"), "{vaultwarden}");
        let nextcloud = next("nextcloud", &[]);
        assert!(nextcloud.contains("Sign in as admin"), "{nextcloud}");
        let nextcloud = next("nextcloud", &["NEXTCLOUD_ADMIN_USER=me"]);
        assert!(nextcloud.contains("Sign in as me"), "{nextcloud}");
        let code_server = next("code-server", &[]);
        assert!(code_server.contains("Sign in with"), "{code_server}");
        let excalidraw = next("excalidraw", &[]);
        assert!(excalidraw.contains("without a login"), "{excalidraw}");
        for app in KNOWN {
            let next = next(app.name, &[]);
            assert!(!next.contains("long enough"), "{next}");
        }
    }

    #[test]
    fn it_is_known_what_strangers_can_do() {
        let strangers = |image: &str, settings: &[&str]| {
            Strangers::new(&image.parse().unwrap(), &options(settings))
        };
        let closes: Setting = "SIGNUPS_ALLOWED=false".parse().unwrap();
        for image in [
            "docker.io/vaultwarden/server",
            "docker.io/vaultwarden/server:1.38.0",
            "docker.io/vaultwarden/server@sha256:ab12",
            "docker.io/vaultwarden/server:latest@sha256:ab12",
        ] {
            let expected = Strangers::SignUp(Some(closes.clone()));
            assert_eq!(strangers(image, &["OTHER=1"]), expected, "{image}");
            // The same with another value.
            let expected = Strangers::SignUp(Some(closes.clone()));
            assert_eq!(strangers(image, &["SIGNUPS_ALLOWED=true"]), expected);
            // The user may not have created an account before.
            let without = strangers(image, &["SIGNUPS_ALLOWED=false"]);
            assert_eq!(without, Strangers::BeFirst, "{image}");
        }
        let memos = strangers("neosmemo/memos:stable", &[]);
        assert_eq!(memos, Strangers::SignUp(None));
        let uptime = strangers("louislam/uptime-kuma:2", &[]);
        assert_eq!(uptime, Strangers::BeFirst);
        assert_eq!(strangers("excalidraw/excalidraw", &[]), Strangers::UseIt);
        // Without a password from the user, it may have a well-known one, or ask the first
        // visitor for one.
        for (settings, expected) in [
            (
                &["NEXTCLOUD_ADMIN_PASSWORD=long enough"][..],
                Strangers::Nothing,
            ),
            (&["NEXTCLOUD_ADMIN_PASSWORD="], Strangers::Unknown),
            (&[], Strangers::Unknown),
        ] {
            assert_eq!(strangers("nextcloud", settings), expected, "{settings:?}");
        }
        for image in [
            "nginx",
            "docker.io/vaultwarden/server-extra",
            "ghcr.io/vaultwarden/server",
            "localhost:5000/vaultwarden/server",
        ] {
            assert_eq!(strangers(image, &[]), Strangers::Unknown, "{image}");
        }
    }
}
