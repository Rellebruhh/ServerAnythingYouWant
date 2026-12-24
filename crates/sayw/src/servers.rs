//! The commands that run, list and stop servers.

use std::{error::Error, path::Path};

use sayw_core::{
    budget::Promised,
    scan::{self, Device},
};
use sayw_runtime::{
    always_on,
    container::Progress,
    host::{self, HostError},
    public_link,
    server::{Server, ServerName, Workload},
    unit::{State, Status},
};

use crate::{
    link::Devices,
    manager::{Listed, Manager, ManagerError, Reach, Wanted, promised},
    ram::at_most,
    terminal::wait_for,
};

/// What to print, or what went wrong.
pub type Answer = Result<String, Box<dyn Error>>;

/// Adds what to type next, if there is something to type.
pub fn with_hint(error: ManagerError) -> Box<dyn Error> {
    let hint = match &error {
        ManagerError::NameTaken(name) => {
            format!("Choose another name, or remove it first with: sayw remove {name}")
        }
        ManagerError::ChooseRam { .. } => "For example: --ram 128MB".to_owned(),
        ManagerError::ChoosePort(ports) => {
            let port = ports.first().unwrap_or(&8080);
            format!("Choose one, for example: --app-port {port}")
        }
        ManagerError::NotRunning(name) => format!("Start it first with: sayw start {name}"),
        _ => return error.into(),
    };
    format!("{error}. {hint}").into()
}

/// What to say once a server is up. `reach` is for one that the user has made public.
fn started(server: &Server, reach: Option<&Reach>) -> String {
    let note = match server.workload {
        Workload::Site { .. } => "",
        Workload::App { .. } => {
            "\nIt can use the internet, but it can't reach your home network.\n\
             Files the app saves are lost when it stops."
        }
    };
    let public_address = match reach {
        Some(Reach::Public(address)) => format!("\n      https://{address}"),
        _ => String::new(),
    };
    format!(
        "{} is running with up to {} of RAM.\n\n\
         Open  http://{}{public_address}\n\n\
         {}{note}{}",
        server.name,
        at_most(server.ram_bytes),
        server.address(),
        reach.map_or_else(who_can_open, |reach| describe_reach(&server.name, reach)),
        // If systemd can't be asked, the server itself still runs.
        if matches!(always_on::is_on(), Ok(Some(false))) {
            "\nIt stops when you log out, and starts again when you log in. \
             Keep it on with: sayw always-on on"
        } else {
            ""
        }
    )
}

/// Who can open a server that the user has made public.
fn describe_reach(name: &ServerName, reach: &Reach) -> String {
    let publish = format!("sayw publish {name}");
    match reach {
        Reach::Public(_) => {
            format!(
                "Anyone on the internet can open it. Make it private with: sayw unpublish {name}"
            )
        }
        Reach::Connecting => {
            "Its public link is still connecting. Check it with: sayw list".to_owned()
        }
        Reach::NeedsUser => {
            format!("It isn't public right now. Sign in to Tailscale again with: {publish}")
        }
        Reach::Broken(reason) => {
            format!("It isn't public right now: {reason}.\nTry again with: {publish}")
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

/// Creates a server and starts it.
pub fn run(wanted: Wanted) -> Answer {
    let server = Manager::open()?
        .create(wanted, Progress::Shown, |_| {})
        .map_err(with_hint)?;
    Ok(started(&server, None))
}

/// Starts a stopped server again.
pub fn start(name: &ServerName, ram_bytes: Option<u64>) -> Answer {
    let manager = Manager::open()?;
    let server = manager.start(name, ram_bytes, Progress::Shown)?;
    let reach = if server.is_public() {
        Some(wait_for(manager.reach_soon(&server))??)
    } else {
        None
    };
    Ok(started(&server, reach.as_ref()))
}

/// Stops a server and keeps its settings.
pub fn stop(name: &ServerName) -> Answer {
    Manager::open()?.stop(name)?;
    Ok(format!(
        "{name} is stopped. Start it again with: sayw start {name}"
    ))
}

/// Stops a server and forgets its settings.
pub fn remove(name: &ServerName) -> Answer {
    Ok(removed(&Manager::open()?.remove(name)?))
}

/// What is left of a server that was removed.
fn removed(server: &Server) -> String {
    let name = &server.name;
    let left = match &server.workload {
        Workload::Site { folder } => format!("Your website is still in {}", folder.display()),
        Workload::App { image, .. } => format!("The image {image} is still on this device"),
    };
    let had_address = server.public.as_ref().is_some_and(|p| p.address.is_some());
    let at_tailscale = if had_address {
        "\nTo remove it from your Tailscale account too, open\n\
         https://login.tailscale.com/admin/machines"
    } else {
        ""
    };
    format!("{name} is removed. {left}{at_tailscale}")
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
    let manager = Manager::open()?;
    let mut rows = vec![["NAME", "STATUS", "RAM", "ADDRESS"].map(str::to_owned)];
    for listed in manager.servers()? {
        let Listed {
            server,
            status,
            link,
        } = listed;
        let limit = at_most(server.ram_bytes);
        let (state, ram, address) = match status.state {
            State::Running => (
                "running",
                format!("{} of {limit}", at_most(status.ram_used_bytes)),
                format!("http://{}", server.address()),
            ),
            State::Stopped if manager.reason(&server, &status).is_some() => {
                ("didn't start", limit, String::new())
            }
            State::Stopped => ("stopped", limit, String::new()),
            State::RanOutOfRam => ("ran out of RAM", limit, String::new()),
            State::Failed => ("failed", limit, String::new()),
        };
        rows.push([server.name.to_string(), state.to_owned(), ram, address]);
        // One that is running is listed in any case, whatever the settings say.
        if let Some(link) = link
            && (server.is_public() || link.state == State::Running)
        {
            let reach = if status.state == State::Running {
                Some(wait_for(manager.reach(&server))??)
            } else {
                None
            };
            rows.push(link_row(&server, &link, reach.as_ref()));
        }
    }
    if rows.len() == 1 {
        return Ok("There are no servers yet. Start one with: \
                   sayw run my-site FOLDER --ram 128MB"
            .to_owned());
    }
    let lines: Vec<String> = rows
        .iter()
        .map(|[name, state, ram, address]| {
            format!("{name:<32}  {state:<14}  {ram:<18}  {address}")
                .trim_end()
                .to_owned()
        })
        .collect();
    Ok(lines.join("\n"))
}

/// The line about the public link of a server, below the one about the server itself.
/// There is no `reach` while the server isn't running.
fn link_row(server: &Server, link: &Status, reach: Option<&Reach>) -> [String; 4] {
    let limit = at_most(public_link::RAM_BYTES);
    let ram = if link.state == State::Running {
        format!("{} of {limit}", at_most(link.ram_used_bytes))
    } else {
        limit
    };
    let publish = format!("sayw publish {}", server.name);
    let (state, address) = match reach {
        Some(Reach::Public(address)) => ("public", format!("https://{address}")),
        Some(Reach::Connecting) => {
            let last = server.public.as_ref().and_then(|p| p.address.as_ref());
            let last = last.map_or_else(String::new, |address| format!("https://{address}"));
            ("connecting", last)
        }
        Some(Reach::NeedsUser) => ("not public", format!("Sign in again with: {publish}")),
        Some(Reach::Broken(_)) => ("not public", format!("Try again with: {publish}")),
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

    use sayw_runtime::server::{Public, PublicAddress};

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

    /// Nothing on this device knows the way to it any more.
    #[test]
    fn a_removed_server_that_was_public_is_still_known_to_tailscale() {
        let mut server = server();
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
    fn starting_a_public_server_says_who_can_open_it() {
        let text = started(&server(), Some(&public()));
        let expected = "\
my-site is running with up to 128 MB of RAM.

Open  http://my-site.localhost:8300
      https://my-site.tail1234.ts.net

Anyone on the internet can open it. Make it private with: sayw unpublish my-site";
        assert!(text.starts_with(expected), "{text}");
        for (reach, says) in [
            (Reach::Connecting, "still connecting"),
            (Reach::NeedsUser, "again with: sayw publish my-site"),
            (
                Reach::Broken("no image".to_owned()),
                "right now: no image.\nTry again with: sayw publish my-site",
            ),
        ] {
            let text = started(&server(), Some(&reach));
            assert!(text.contains(says), "{text}");
            assert!(!text.contains("https://"), "{text}");
        }
    }

    #[test]
    fn the_list_shows_what_a_public_link_is_doing() {
        let mut link = Status {
            state: State::Running,
            ram_used_bytes: 40 << 20,
            ram_limit_bytes: None,
            control_group: String::new(),
            process: None,
        };
        let mut server = server();
        server.public = Some(Public {
            on: true,
            address: Some(address()),
        });
        let row = |link: &Status, reach: Option<&Reach>| link_row(&server, link, reach);
        assert_eq!(
            row(&link, Some(&public())),
            [
                "",
                "public",
                "40 MB of 256 MB",
                "https://my-site.tail1234.ts.net"
            ]
        );
        let [_, state, _, last] = row(&link, Some(&Reach::Connecting));
        assert_eq!(state, "connecting");
        assert_eq!(last, "https://my-site.tail1234.ts.net");
        link.state = State::Stopped;
        for (reach, says) in [
            (
                Some(Reach::NeedsUser),
                "Sign in again with: sayw publish my-site",
            ),
            (
                Some(Reach::Broken("no image".to_owned())),
                "Try again with: sayw publish my-site",
            ),
            (None, "Public again once the server runs"),
        ] {
            let row = row(&link, reach.as_ref());
            assert_eq!(row, ["", "not public", "256 MB", says]);
        }
    }
}
