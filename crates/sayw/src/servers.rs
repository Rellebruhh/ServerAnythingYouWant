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
    server::{Server, ServerName, Workload},
    unit::State,
};

use crate::{
    link::Devices,
    manager::{Manager, ManagerError, Wanted},
    ram::at_most,
};

/// What to print, or what went wrong.
pub type Answer = Result<String, Box<dyn Error>>;

/// Adds what to type next, if there is something to type.
fn with_hint(error: ManagerError) -> Box<dyn Error> {
    let hint = match &error {
        ManagerError::NameTaken(name) => {
            format!("Choose another name, or remove it first with: sayw remove {name}")
        }
        ManagerError::ChooseRam { .. } => "For example: --ram 128MB".to_owned(),
        ManagerError::ChoosePort(ports) => {
            let port = ports.first().unwrap_or(&8080);
            format!("Choose one, for example: --app-port {port}")
        }
        _ => return error.into(),
    };
    format!("{error}. {hint}").into()
}

/// What to say once a server is up.
fn started(server: &Server) -> String {
    let note = match server.workload {
        Workload::Site { .. } => "",
        Workload::App { .. } => {
            "\nIt can use the internet, but it can't reach your home network.\n\
             Files the app saves are lost when it stops."
        }
    };
    format!(
        "{} is running with up to {} of RAM.\n\n\
         Open  http://{}\n\n\
         {}{note}{}",
        server.name,
        at_most(server.ram_bytes),
        server.address(),
        who_can_open(),
        // If systemd can't be asked, the server itself still runs.
        if matches!(always_on::is_on(), Ok(Some(false))) {
            "\nIt stops when you log out, and starts again when you log in. \
             Keep it on with: sayw always-on on"
        } else {
            ""
        }
    )
}

/// Also makes sure that paired devices can reach this one.
fn who_can_open() -> String {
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
    Ok(started(&server))
}

/// Starts a stopped server again.
pub fn start(name: &ServerName, ram_bytes: Option<u64>) -> Answer {
    Ok(started(&Manager::open()?.start(name, ram_bytes)?))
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
    Ok(match Manager::open()?.remove(name)?.workload {
        Workload::Site { folder } => {
            format!(
                "{name} is removed. Your website is still in {}",
                folder.display()
            )
        }
        Workload::App { image, .. } => {
            format!("{name} is removed. The image {image} is still on this device")
        }
    })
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
    for (server, status) in manager.servers()? {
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

/// Scans the device. Creates nothing, so it looks for saved servers only if
/// there is already a place for them.
pub fn scan(storage: &Path) -> Result<Device, Box<dyn Error>> {
    let has_servers = host::store_folder().is_some_and(|folder| folder.is_dir());
    let promised = if has_servers {
        host::promised(&Manager::open()?.servers()?)
    } else {
        Promised::default()
    };
    Ok(scan::scan(storage, promised)?)
}
