//! The commands that run, list and stop servers.

use std::{error::Error, path::Path};

use sayw_core::{
    budget::Promised,
    scan::{self, Device},
};
use sayw_net::device::DeviceName;
use sayw_runtime::{
    always_on,
    container::Progress,
    host::{self, HostError},
    public_link,
    server::{AppFolder, ImageName, PublicAddress, Server, ServerName, Workload},
    unit::State,
};
use serde::{Deserialize, Serialize};

use crate::{
    link::Devices,
    manager::{Changes, Files, Listed, Manager, ManagerError, Reach, Step, Wanted, What, promised},
    ram::at_most,
    report,
    terminal::{self, line, say, wait_for},
};

/// What to print, or what went wrong.
pub type Answer = Result<String, Box<dyn Error>>;

/// The device that a command is about, unless it is this one.
pub type Place<'a> = Option<&'a DeviceName>;

/// What the user can do about a problem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Hint {
    /// Remove this server first, or take another name.
    RemoveFirst(ServerName),
    /// Choose an amount of RAM.
    ChooseRam,
    /// Choose a port, such as this one.
    ChoosePort(u16),
    /// Start this server first.
    StartFirst(ServerName),
    /// It is a website, so say where its new files are.
    GiveFolder(ServerName),
}

impl Hint {
    /// What helps against this error, if there is something to type.
    pub fn for_error(error: &ManagerError) -> Option<Self> {
        Some(match error {
            ManagerError::NameTaken(name) => Self::RemoveFirst(name.clone()),
            ManagerError::ChooseRam { .. } => Self::ChooseRam,
            ManagerError::ChoosePort(ports) => Self::ChoosePort(*ports.first().unwrap_or(&8080)),
            ManagerError::NotRunning(name) => Self::StartFirst(name.clone()),
            ManagerError::NotAnApp(name) => Self::GiveFolder(name.clone()),
            _ => return None,
        })
    }

    /// The same in words.
    pub fn text(&self, place: Place) -> String {
        let on = option(place);
        match self {
            Self::RemoveFirst(name) => {
                format!("Choose another name, or remove it first with: sayw remove {name}{on}")
            }
            Self::ChooseRam => "For example: --ram 128MB".to_owned(),
            Self::ChoosePort(port) => format!("Choose one, for example: --app-port {port}"),
            Self::StartFirst(name) => format!("Start it first with: sayw start {name}{on}"),
            Self::GiveFolder(_) if place.is_none() => {
                "A website on this device shows changes in its folder by itself".to_owned()
            }
            Self::GiveFolder(name) => {
                format!("To replace its files, run: sayw update {name} FOLDER{on}")
            }
        }
    }
}

/// What makes a command work on another device.
pub fn option(place: Place) -> String {
    place.map_or_else(String::new, |device| format!(" --on {device}"))
}

/// The place in a sentence.
pub fn there(place: Place) -> String {
    place.map_or_else(String::new, |device| format!(" on {device}"))
}

/// Adds what to type next, if there is something to type.
pub fn with_hint(error: ManagerError) -> Box<dyn Error> {
    match Hint::for_error(&error) {
        Some(hint) => format!("{error}. {}", hint.text(None)).into(),
        None => error.into(),
    }
}

/// A server that has just started.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Started {
    name: ServerName,
    ram_bytes: u64,
    /// The folders that it keeps, if it is an app.
    keeps: Option<Vec<AppFolder>>,
    /// Whether the internet can open it, if the user has made it public.
    reach: Option<Reach>,
    /// Whether it stays on when its user logs out, as far as that is known.
    stays_on: Option<bool>,
}

impl Started {
    /// Describes a server of this device.
    pub fn new(server: &Server, reach: Option<Reach>) -> Self {
        Self {
            name: server.name.clone(),
            ram_bytes: server.ram_bytes,
            keeps: match &server.workload {
                Workload::Site { .. } => None,
                Workload::App { keeps, .. } => Some(keeps.clone()),
            },
            reach,
            // If systemd can't be asked, the server itself still runs.
            stays_on: always_on::is_on().ok().flatten(),
        }
    }

    /// Its name.
    pub fn name(&self) -> &ServerName {
        &self.name
    }

    /// What to say about it. `address` is where this device opens it, and `who` says who
    /// else can.
    pub fn text(&self, address: &str, who: impl FnOnce() -> String, place: Place) -> String {
        let note = self.keeps.as_deref().map_or_else(String::new, about_app);
        let public_address = match &self.reach {
            Some(Reach::Public(address)) => format!("\n      https://{address}"),
            _ => String::new(),
        };
        let who = match &self.reach {
            Some(reach) => describe_reach(&self.name, reach, place),
            None => who(),
        };
        let stops = match (self.stays_on, place) {
            (Some(false), None) => {
                "\nIt stops when you log out, and starts again when you log in. \
                 Keep it on with: sayw always-on on"
                    .to_owned()
            }
            (Some(false), Some(device)) => format!(
                "\nIt stops when you log out on {device}. To keep it on, run this there: \
                 sayw always-on on"
            ),
            _ => String::new(),
        };
        format!(
            "{} is running{} with up to {} of RAM.\n\n\
             Open  http://{address}{public_address}\n\n\
             {who}{note}{stops}",
            self.name,
            there(place),
            at_most(self.ram_bytes),
        )
    }
}

/// What the user should know about an app that keeps these folders.
fn about_app(keeps: &[AppFolder]) -> String {
    let files = if keeps.is_empty() {
        "Files it saves are lost when it stops. To keep a folder, run it with: --keep FOLDER"
            .to_owned()
    } else {
        let folders: Vec<_> = keeps.iter().map(AppFolder::as_str).collect();
        format!(
            "It keeps its files in {}. Other files are lost when it stops.",
            folders.join(", ")
        )
    };
    format!("\nIt can use the internet, but it can't reach your home network.\n{files}")
}

/// Who can open a server that the user has made public.
fn describe_reach(name: &ServerName, reach: &Reach, place: Place) -> String {
    let on = option(place);
    let publish = format!("with: sayw publish {name}{on}");
    match reach {
        Reach::Public(_) => format!(
            "Anyone on the internet can open it. Make it private with: sayw unpublish {name}{on}"
        ),
        Reach::Connecting => {
            format!("Its public link is still connecting. Check it with: sayw list{on}")
        }
        Reach::NeedsUser => {
            format!("It isn't public right now. Sign in to Tailscale again {publish}")
        }
        Reach::Broken(reason) => {
            let reason = terminal::printable(reason);
            format!("It isn't public right now: {reason}.\nTry again {publish}")
        }
    }
}

/// Who can open a private server. Also makes sure that paired devices can reach this one.
pub fn who_can_open() -> String {
    match Devices::open().and_then(|devices| devices.connect()) {
        Ok(0) => "Only this device can open it.".to_owned(),
        Ok(_) => "This device and your paired devices can open it.".to_owned(),
        Err(error) => format!("For now, only this device can open it: {error}."),
    }
}

/// What to say when an app is about to start.
pub fn starting(name: &ServerName, place: Place) -> String {
    let there = there(place);
    format!("Starting {name}{there}. This can take a few minutes.")
}

/// What to say when an app is about to get a new version.
pub fn updating(name: &ServerName, place: Place) -> String {
    let there = there(place);
    format!("Updating {name}{there}. This can take a few minutes.")
}

/// Says something when a server is about to start.
fn before_start(text: String) -> impl FnMut(Step) -> Result<(), ManagerError> {
    move |step| {
        if step == Step::Starting {
            say(&text);
        }
        Ok(())
    }
}

/// Creates a server and starts it.
pub fn run(wanted: Wanted) -> Answer {
    let manager = Manager::open()?;
    let server = match &wanted.what {
        // It starts at once.
        What::Site(_) => manager.create(wanted, Progress::Shown, |_| Ok(())),
        What::App(_) => {
            let on_step = before_start(starting(&wanted.name, None));
            manager.create(wanted, Progress::Shown, on_step)
        }
    };
    let server = server.map_err(with_hint)?;
    Ok(Started::new(&server, None).text(&server.address(), who_can_open, None))
}

/// Starts a stopped server again.
pub fn start(name: &ServerName, ram_bytes: Option<u64>) -> Answer {
    let manager = Manager::open()?;
    let server = manager.start(name, ram_bytes, Progress::Shown)?;
    let reach = reach_soon(&manager, &server)?;
    Ok(Started::new(&server, reach).text(&server.address(), who_can_open, None))
}

/// Gives an app the newest version of its image, and these changes.
pub fn update(name: &ServerName, changes: Changes) -> Answer {
    let manager = Manager::open()?;
    let on_step = before_start(updating(name, None));
    let updated = manager.update_app(name, changes, Progress::Shown, on_step);
    let updated = Updated::new(&manager, updated.map_err(with_hint)?)?;
    updated.text(name, None, |started| {
        let address = manager.find(name)?.address();
        Ok(started.text(&address, who_can_open, None))
    })
}

/// What has become of an update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Updated {
    /// There was nothing new.
    Nothing,
    /// The server is running with it.
    Running(Started),
    /// The server is stopped, and will start with it.
    Stopped,
}

impl Updated {
    /// Describes a server of this device after an update. It comes with whether it is
    /// running, unless there was nothing new.
    pub fn new(manager: &Manager, updated: Option<(Server, bool)>) -> Result<Self, ManagerError> {
        Ok(match updated {
            None => Self::Nothing,
            Some((_, false)) => Self::Stopped,
            Some((server, true)) => {
                let reach = reach_soon(manager, &server)?;
                Self::Running(Started::new(&server, reach))
            }
        })
    }

    /// What to say about it. `describe` says more about a running server.
    pub fn text(
        &self,
        name: &ServerName,
        place: Place,
        describe: impl FnOnce(&Started) -> Answer,
    ) -> Answer {
        Ok(match self {
            Self::Nothing => format!("{name} is up to date{}", there(place)),
            Self::Running(started) => format!("{name} is updated.\n{}", describe(started)?),
            Self::Stopped => format!(
                "{name} is updated. It is stopped. Start it with: sayw start {name}{}",
                option(place)
            ),
        })
    }
}

/// Whether the internet can open a server that has just started, if the user wants that.
pub fn reach_soon(manager: &Manager, server: &Server) -> Result<Option<Reach>, ManagerError> {
    if !server.is_public() {
        return Ok(None);
    }
    let reach = wait_for(manager.reach_soon(server));
    reach
        .map_err(|error| ManagerError::Other(error.into()))?
        .map(Some)
}

/// Stops a server and keeps its settings.
pub fn stop(name: &ServerName) -> Answer {
    Manager::open()?.stop(name)?;
    Ok(stopped(name, None))
}

/// What to say about a server that was stopped.
pub fn stopped(name: &ServerName, place: Place) -> String {
    format!(
        "{name} is stopped{}. Start it again with: sayw start {name}{}",
        there(place),
        option(place)
    )
}

/// Stops a server and forgets its settings.
pub fn remove(name: &ServerName) -> Answer {
    let manager = Manager::open()?;
    let files = manager.files(&manager.find(name)?);
    if let Some(files) = files {
        wait_for(ask_to_delete(name, files, None))??;
    }
    let server = manager.remove(name, files.is_some())?;
    Ok(Removed::new(&server, files.is_some()).text(None))
}

/// Makes sure that the user wants to delete the files of a server.
pub async fn ask_to_delete(
    name: &ServerName,
    files: Files,
    place: Place<'_>,
) -> Result<(), String> {
    let device = place.map_or_else(|| "this device".to_owned(), ToString::to_string);
    let what = match files {
        Files::Uploaded => format!(
            "This deletes the uploaded files of {name} on {device}. The folder that they were \
             uploaded from stays."
        ),
        Files::Saved => {
            format!("This permanently deletes all files that {name} has saved on {device}.")
        }
    };
    say(&format!(
        "{what}\n\nType {name} to continue, or press Enter to cancel:"
    ));
    if line().await.trim() == name.as_str() {
        Ok(())
    } else {
        Err(format!("cancelled. {name} is still there"))
    }
}

/// A server that was removed, and what is left of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removed {
    name: ServerName,
    /// Whether files of it were deleted.
    has_lost_files: bool,
    left: Left,
    /// Whether Tailscale still knows it.
    is_at_tailscale: bool,
}

/// What a removed server leaves on its device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
enum Left {
    /// The user's own folder.
    Folder(String),
    /// The image of the app.
    Image(ImageName),
    /// Nothing.
    Nothing,
}

impl Removed {
    /// Describes a server that was on this device.
    pub fn new(server: &Server, were_files_deleted: bool) -> Self {
        Self {
            name: server.name.clone(),
            has_lost_files: were_files_deleted,
            left: match &server.workload {
                Workload::Site { .. } if were_files_deleted => Left::Nothing,
                Workload::Site { folder } => Left::Folder(folder.display().to_string()),
                Workload::App { image, .. } => Left::Image(image.clone()),
            },
            is_at_tailscale: server.public.as_ref().is_some_and(|p| p.address.is_some()),
        }
    }

    /// What to say about it.
    pub fn text(&self, place: Place) -> String {
        let (name, there) = (&self.name, there(place));
        let device = place.map_or_else(|| "this device".to_owned(), ToString::to_string);
        let files = if self.has_lost_files {
            format!(" Its files on {device} are deleted.")
        } else {
            String::new()
        };
        let left = match &self.left {
            Left::Folder(folder) => {
                let folder = terminal::printable(folder);
                format!(" Your website is still in {folder}{there}")
            }
            Left::Image(image) => format!(" The image {image} is still on {device}"),
            Left::Nothing => String::new(),
        };
        let at_tailscale = if self.is_at_tailscale {
            "\nTo remove it from your Tailscale account too, open\n\
             https://login.tailscale.com/admin/machines"
        } else {
            ""
        };
        format!("{name} is removed.{files}{left}{at_tailscale}")
    }
}

/// Changes whether servers stay on when the user logs out, or only says so.
pub fn always_on(wanted: Option<bool>) -> Answer {
    if let Some(on) = wanted {
        always_on::turn(on)?;
    }
    let text = match always_on::is_on()? {
        Some(true) => {
            "Your servers stay on when you log out. They also start by themselves when this \
             device starts."
        }
        Some(false) => {
            "Your servers stop when you log out, and start again when you log in.\n\
             Keep them on with: sayw always-on on"
        }
        None => return Err(HostError::NotInstalled.into()),
    };
    Ok(text.to_owned())
}

/// Starts everything again that the user hasn't stopped. `routes` is where the kernel
/// lists the routes of this device.
pub fn resume(routes: &Path) -> Answer {
    // Paired devices should find this one again, too. That comes first, because an app
    // may have to wait for the network.
    let connected = Devices::open().and_then(|devices| devices.connect());
    let mut problems = Manager::open()?.resume(routes)?;
    problems.extend(connected.err().map(|error| error.to_string()));
    if problems.is_empty() {
        Ok("Everything that was on is running.".to_owned())
    } else {
        Err(problems.join("\n").into())
    }
}

/// Lists every server.
pub fn list() -> Answer {
    let rows = rows(&Manager::open()?)?;
    Ok(table(&rows, |row| row.address.clone(), None))
}

/// A server in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Row {
    /// Its name.
    pub name: ServerName,
    condition: Condition,
    /// Why it isn't running although it should, if that is known.
    reason: Option<String>,
    ram_used_bytes: u64,
    ram_bytes: u64,
    /// Where its own device opens it.
    address: String,
    /// Its public link, if it has one.
    link: Option<LinkRow>,
}

/// What a server is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum Condition {
    Running,
    /// The device doesn't let any server run now.
    Paused,
    NotStarted,
    Stopped,
    RanOutOfRam,
    Failed,
}

/// A public link in the list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct LinkRow {
    /// `None` if it isn't running.
    ram_used_bytes: Option<u64>,
    /// `None` while the server itself isn't running.
    reach: Option<Reach>,
    /// Where it was the last time.
    last_address: Option<PublicAddress>,
}

/// Every server of this device.
pub fn rows(manager: &Manager) -> Result<Vec<Row>, ManagerError> {
    let is_paused = manager.pause().is_some();
    let row = |listed: Listed| {
        let Listed {
            server,
            status,
            link,
        } = listed;
        // One that is running is listed in any case, whatever the settings say.
        let link = link.filter(|link| server.is_public() || link.state == State::Running);
        let link = link.map(|link| {
            let is_running = status.state == State::Running;
            let reach = is_running.then(|| wait_for(manager.reach(&server)));
            let reach = reach.transpose();
            let reach = reach.map_err(|error| ManagerError::Other(error.into()))?;
            Ok::<_, ManagerError>(LinkRow {
                ram_used_bytes: (link.state == State::Running).then_some(link.ram_used_bytes),
                reach: reach.transpose()?,
                last_address: server.public.as_ref().and_then(|p| p.address.clone()),
            })
        });
        let reason = manager.reason(&server, &status);
        Ok(Row {
            condition: match status.state {
                State::Running => Condition::Running,
                State::Stopped if server.on && is_paused => Condition::Paused,
                State::Stopped if reason.is_some() => Condition::NotStarted,
                State::Stopped => Condition::Stopped,
                State::RanOutOfRam => Condition::RanOutOfRam,
                State::Failed => Condition::Failed,
            },
            reason,
            ram_used_bytes: status.ram_used_bytes,
            ram_bytes: server.ram_bytes,
            address: server.address(),
            link: link.transpose()?,
            name: server.name,
        })
    };
    manager.servers()?.into_iter().map(row).collect()
}

/// The list as text. `address` is where this device opens a server that is running.
pub fn table(rows: &[Row], address: impl Fn(&Row) -> String, place: Place) -> String {
    if rows.is_empty() {
        return format!(
            "There are no servers{} yet. Start one with: sayw run my-site FOLDER --ram 128MB{}",
            there(place),
            option(place)
        );
    }
    let mut lines = vec![["NAME", "STATUS", "RAM", "ADDRESS"].map(str::to_owned)];
    for row in rows {
        let limit = at_most(row.ram_bytes);
        let (ram, address) = if row.condition == Condition::Running {
            let used = at_most(row.ram_used_bytes);
            let address = Some(address(row)).filter(|address| !address.is_empty());
            let address = address.map(|address| format!("http://{address}"));
            (format!("{used} of {limit}"), address.unwrap_or_default())
        } else {
            // It may come from another device.
            let reason = row.reason.as_deref().map(host::plain);
            let reason = reason.map(|reason| report::sentence(&reason));
            (limit, reason.unwrap_or_default())
        };
        let state = match row.condition {
            Condition::Running => "running",
            Condition::Paused => "paused",
            Condition::NotStarted => "didn't start",
            Condition::Stopped => "stopped",
            Condition::RanOutOfRam => "ran out of RAM",
            Condition::Failed => "failed",
        };
        lines.push([row.name.to_string(), state.to_owned(), ram, address]);
        lines.extend(
            row.link
                .as_ref()
                .map(|link| link_row(&row.name, link, place)),
        );
    }
    let lines = lines.iter().map(|[name, state, ram, address]| {
        format!("{name:<32}  {state:<14}  {ram:<18}  {address}")
            .trim_end()
            .to_owned()
    });
    lines.collect::<Vec<_>>().join("\n")
}

/// The line about the public link of a server, below the one about the server itself.
fn link_row(name: &ServerName, link: &LinkRow, place: Place) -> [String; 4] {
    let limit = at_most(public_link::RAM_BYTES);
    let ram = match link.ram_used_bytes {
        Some(used) => format!("{} of {limit}", at_most(used)),
        None => limit,
    };
    let publish = format!("with: sayw publish {name}{}", option(place));
    let (state, address) = match &link.reach {
        Some(Reach::Public(address)) => ("public", format!("https://{address}")),
        Some(Reach::Connecting) => {
            let last = link.last_address.as_ref();
            let last = last.map_or_else(String::new, |address| format!("https://{address}"));
            ("connecting", last)
        }
        Some(Reach::NeedsUser) => ("not public", format!("Sign in again {publish}")),
        Some(Reach::Broken(_)) => ("not public", format!("Try again {publish}")),
        None => ("not public", "Public again once the server runs".to_owned()),
    };
    [String::new(), state.to_owned(), ram, address]
}

/// Scans the device. Creates nothing, so it looks for saved servers only if
/// there is already a place for them.
pub fn scan(storage: &Path) -> Result<Device, Box<dyn Error>> {
    let has_servers = host::store_folder().is_some_and(|folder| folder.is_dir());
    let promised = if has_servers {
        promised(&Manager::open()?.servers()?)
    } else {
        Promised::default()
    };
    Ok(scan::scan(storage, promised)?)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use sayw_runtime::{options::AppOptions, server::Public};

    use super::*;

    fn server() -> Server {
        Server {
            name: "my-site".parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/srv/site"),
            },
            ram_bytes: 128 << 20,
            port: 8300,
            on: true,
            public: None,
        }
    }

    fn address() -> PublicAddress {
        "my-site.tail1234.ts.net".to_owned().try_into().unwrap()
    }

    fn public() -> Reach {
        Reach::Public(address())
    }

    fn started(reach: Option<Reach>) -> Started {
        Started {
            stays_on: None,
            ..Started::new(&server(), reach)
        }
    }

    fn board() -> DeviceName {
        "board".parse().unwrap()
    }

    /// Nothing on this device knows the way to it any more.
    #[test]
    fn a_removed_server_that_was_public_is_still_known_to_tailscale() {
        let mut server = server();
        let removed = |server: &Server| Removed::new(server, false).text(None);
        let private = "my-site is removed. Your website is still in /srv/site";
        assert_eq!(removed(&server), private);
        server.public = Some(Public::default());
        assert_eq!(removed(&server), private, "nobody has signed in");
        server.public = Some(Public {
            on: false,
            address: Some(address()),
        });
        let text = removed(&server);
        assert!(text.ends_with("tailscale.com/admin/machines"), "{text}");
    }

    #[test]
    fn a_removed_server_says_what_is_left_and_where() {
        let mut server = server();
        let removed = |server: &Server, deleted| {
            let removed = Removed::new(server, deleted);
            [removed.text(None), removed.text(Some(&board()))]
        };
        let expected = [
            "my-site is removed. Your website is still in /srv/site",
            "my-site is removed. Your website is still in /srv/site on board",
        ];
        assert_eq!(removed(&server, false), expected);
        let expected = [
            "my-site is removed. Its files on this device are deleted.",
            "my-site is removed. Its files on board are deleted.",
        ];
        assert_eq!(removed(&server, true), expected);
        server.workload = Workload::App {
            image: "ghcr.io/me/app".parse().unwrap(),
            image_id: "ab12".to_owned(),
            app_port: 80,
            keeps: Vec::new(),
            options: AppOptions::default(),
        };
        let expected = [
            "my-site is removed. The image ghcr.io/me/app is still on this device",
            "my-site is removed. The image ghcr.io/me/app is still on board",
        ];
        assert_eq!(removed(&server, false), expected);
        let [here, _] = removed(&server, true);
        let expected = "my-site is removed. Its files on this device are deleted. The image \
                        ghcr.io/me/app is still on this device";
        assert_eq!(here, expected);
    }

    #[test]
    fn starting_a_public_server_says_who_can_open_it() {
        let text = |reach, place| {
            let who = || unreachable!("it isn't private");
            started(Some(reach)).text("my-site.localhost:8300", who, place)
        };
        let expected = "\
my-site is running with up to 128 MB of RAM.

Open  http://my-site.localhost:8300
      https://my-site.tail1234.ts.net

Anyone on the internet can open it. Make it private with: sayw unpublish my-site";
        assert_eq!(text(public(), None), expected);
        for (reach, says) in [
            (Reach::Connecting, "still connecting"),
            (Reach::NeedsUser, "again with: sayw publish my-site"),
            (
                Reach::Broken("no image".to_owned()),
                "right now: no image.\nTry again with: sayw publish my-site",
            ),
        ] {
            let text = text(reach, None);
            assert!(text.contains(says), "{text}");
            assert!(!text.contains("https://"), "{text}");
        }
        let broken = Reach::Broken("no \u{1b}[31mimage".to_owned());
        let text = text(broken, Some(&board()));
        let says = "no [31mimage.\nTry again with: sayw publish my-site --on board";
        assert!(text.ends_with(says), "{text}");
    }

    #[test]
    fn a_server_on_another_device_says_so() {
        let who = || "Everyone here can open it.".to_owned();
        let address = "board--my-site.localhost:8500";
        let mut started = started(None);
        let expected = "\
my-site is running on board with up to 128 MB of RAM.

Open  http://board--my-site.localhost:8500

Everyone here can open it.";
        assert_eq!(started.text(address, who, Some(&board())), expected);
        started.keeps = Some(Vec::new());
        started.stays_on = Some(false);
        let text = started.text(address, who, Some(&board()));
        let says = "\
It can use the internet, but it can't reach your home network.
Files it saves are lost when it stops. To keep a folder, run it with: --keep FOLDER
It stops when you log out on board. To keep it on, run this there: sayw always-on on";
        assert!(text.ends_with(says), "{text}");
    }

    #[test]
    fn an_app_says_which_files_it_keeps() {
        let mut started = started(None);
        let keeps = ["/data", "/config"].map(|folder| folder.parse().unwrap());
        started.keeps = Some(keeps.into());
        let text = started.text("my-app.localhost:8300", || "Only you.".to_owned(), None);
        let says = "\
Only you.
It can use the internet, but it can't reach your home network.
It keeps its files in /data, /config. Other files are lost when it stops.";
        assert!(text.ends_with(says), "{text}");
    }

    #[test]
    fn hints_can_be_typed_where_they_are_shown() {
        let name = || "my-site".parse().unwrap();
        let hint = |error: ManagerError| {
            let hint = Hint::for_error(&error)?;
            Some([hint.text(None), hint.text(Some(&board()))])
        };
        let expected = [
            "Choose another name, or remove it first with: sayw remove my-site",
            "Choose another name, or remove it first with: sayw remove my-site --on board",
        ];
        assert_eq!(hint(ManagerError::NameTaken(name())).unwrap(), expected);
        let expected = [
            "Start it first with: sayw start my-site",
            "Start it first with: sayw start my-site --on board",
        ];
        assert_eq!(hint(ManagerError::NotRunning(name())).unwrap(), expected);
        assert_eq!(hint(ManagerError::Unknown(name())), None);
    }

    fn row(condition: Condition, link: Option<LinkRow>) -> Row {
        Row {
            name: "my-site".parse().unwrap(),
            condition,
            reason: None,
            ram_used_bytes: 40 << 20,
            ram_bytes: 128 << 20,
            address: "my-site.localhost:8300".to_owned(),
            link,
        }
    }

    #[test]
    fn the_list_shows_what_each_server_is_doing() {
        let because = |condition, reason: &str| Row {
            reason: Some(reason.to_owned()),
            ..row(condition, None)
        };
        let rows = [
            row(Condition::Running, None),
            row(Condition::Stopped, None),
            because(Condition::Paused, "the battery is low"),
            // Another device could try to make up a server.
            because(Condition::NotStarted, "no\nindex.html \u{1b}[31m"),
            row(Condition::RanOutOfRam, None),
            row(Condition::Failed, None),
        ];
        let expected = "\
NAME                              STATUS          RAM                 ADDRESS
my-site                           running         40 MB of 128 MB     http://my-site.localhost:8300
my-site                           stopped         128 MB
my-site                           paused          128 MB              The battery is low.
my-site                           didn't start    128 MB              No index.html [31m.
my-site                           ran out of RAM  128 MB
my-site                           failed          128 MB";
        assert_eq!(table(&rows, |row| row.address.clone(), None), expected);
        // No port may be free for it on this device.
        let text = table(&rows[..1], |_| String::new(), Some(&board()));
        assert!(text.ends_with("40 MB of 128 MB"), "{text}");
        for (place, expected) in [
            (
                None,
                "There are no servers yet. Start one with: sayw run my-site FOLDER --ram 128MB",
            ),
            (
                Some(&board()),
                "There are no servers on board yet. Start one with: \
                 sayw run my-site FOLDER --ram 128MB --on board",
            ),
        ] {
            assert_eq!(table(&[], |_| String::new(), place), expected);
        }
    }

    #[test]
    fn the_list_shows_what_a_public_link_is_doing() {
        let name = "my-site".parse().unwrap();
        let link = |reach| LinkRow {
            ram_used_bytes: Some(40 << 20),
            reach,
            last_address: Some(address()),
        };
        assert_eq!(
            link_row(&name, &link(Some(public())), None),
            [
                "",
                "public",
                "40 MB of 256 MB",
                "https://my-site.tail1234.ts.net"
            ]
        );
        let [_, state, _, last] = link_row(&name, &link(Some(Reach::Connecting)), None);
        assert_eq!(state, "connecting");
        assert_eq!(last, "https://my-site.tail1234.ts.net");
        for (reach, place, says) in [
            (
                Some(Reach::NeedsUser),
                None,
                "Sign in again with: sayw publish my-site",
            ),
            (
                Some(Reach::Broken("no image".to_owned())),
                None,
                "Try again with: sayw publish my-site",
            ),
            (
                Some(Reach::NeedsUser),
                Some(&board()),
                "Sign in again with: sayw publish my-site --on board",
            ),
            (None, None, "Public again once the server runs"),
        ] {
            let link = LinkRow {
                ram_used_bytes: None,
                ..link(reach)
            };
            let row = link_row(&name, &link, place);
            assert_eq!(row, ["", "not public", "256 MB", says]);
        }
    }
}
