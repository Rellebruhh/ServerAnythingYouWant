//! The commands that run, list and stop servers.

use std::{
    error::Error,
    path::{Path, PathBuf},
    time::Duration,
};

use sayw_core::{
    budget::{Promised, RamBudget},
    scan::{self, Device},
};
use sayw_runtime::{
    app,
    host::{self, Host},
    server::{ImageName, Server, ServerName, Workload},
    site::SiteFolder,
    store::Store,
    unit::State,
};

use crate::{ram::at_most, report};

/// How long a server may take to answer for the first time.
const fn patience(workload: &Workload) -> Duration {
    match workload {
        Workload::Site { .. } => Duration::from_secs(15),
        Workload::App { .. } => Duration::from_secs(60),
    }
}

/// What to print, or what went wrong.
pub type Answer = Result<String, Box<dyn Error>>;

struct Servers {
    store: Store,
    host: Host,
}

impl Servers {
    fn open() -> Result<Self, Box<dyn Error>> {
        let cpu_cores = std::thread::available_parallelism().map_or(1, usize::from);
        let folder = host::store_folder().ok_or("couldn't find your home folder")?;
        Ok(Self {
            store: Store::open(&folder)?,
            host: Host::new(std::env::current_exe()?, cpu_cores, folder),
        })
    }

    fn find(&self, name: &ServerName) -> Result<Server, Box<dyn Error>> {
        self.store
            .load(name)?
            .ok_or_else(|| format!("there is no server called {name}").into())
    }

    fn promised(&self) -> Result<Promised, Box<dyn Error>> {
        Ok(self.host.promised(&self.store.list()?)?)
    }

    fn check_name(&self, name: &ServerName) -> Result<(), Box<dyn Error>> {
        if self.store.load(name)?.is_none() {
            return Ok(());
        }
        Err(format!(
            "there is already a server called {name}. Choose another name, or remove it \
             first with: sayw remove {name}"
        )
        .into())
    }

    /// Checks the chosen amount against what the device can give at this moment.
    fn check_ram(&self, asked: Option<u64>) -> Result<u64, Box<dyn Error>> {
        let folder = host::store_folder().ok_or("couldn't find your home folder")?;
        let device = scan::scan(&folder, self.promised()?)?;
        let budget = match device.ram_budget {
            Ok(budget) if device.can_host() => budget,
            _ => return Err(report::advice(&device).into()),
        };
        let least = at_most(RamBudget::MIN_BYTES);
        let most = at_most(budget.max_bytes);
        match asked {
            Some(bytes) if budget.allows(bytes) => Ok(bytes),
            Some(bytes) if bytes < RamBudget::MIN_BYTES => {
                Err(format!("a server needs at least {least} of RAM").into())
            }
            Some(bytes) => Err(format!(
                "{} of RAM is too much right now. This device can safely give up to {most}",
                at_most(bytes)
            )
            .into()),
            None => Err(format!(
                "choose how much RAM to give, from {least} to {most}. For example: --ram 128MB"
            )
            .into()),
        }
    }

    fn start(&self, server: &Server) -> Answer {
        let name = &server.name;
        self.host
            .start(server, patience(&server.workload))
            .map_err(|error| format!("couldn't start {name}: {error}"))?;
        let note = match server.workload {
            Workload::Site { .. } => "",
            Workload::App { .. } => {
                "\nIt can use the internet, but it can't reach your home network.\n\
                 Files the app saves are lost when it stops."
            }
        };
        Ok(format!(
            "{name} is running with up to {} of RAM.\n\n\
             Open  http://127.0.0.1:{}\n\n\
             Only this device can open it.{note}",
            at_most(server.ram_bytes),
            server.port
        ))
    }
}

/// What the user wants to run.
pub enum Wanted {
    /// A website folder.
    Site(PathBuf),
    /// A container image, and the port it listens on if the user knows it.
    App(ImageName, Option<u16>),
}

/// Creates a server and starts it.
pub fn run(name: ServerName, wanted: Wanted, ram: Option<u64>) -> Answer {
    let servers = Servers::open()?;
    servers.check_name(&name)?;
    let ram_bytes = servers.check_ram(ram)?;
    let workload = match wanted {
        Wanted::Site(folder) => Workload::Site {
            folder: SiteFolder::open(&folder)?.path().to_path_buf(),
        },
        Wanted::App(image, app_port) => {
            let found = app::fetch(&image)?;
            let app_port = choose_port(app_port, &found.ports)?;
            Workload::App {
                image,
                image_id: found.id,
                app_port,
            }
        }
    };
    // A download can take a while, so another server may have started since.
    let _lock = servers.store.lock()?;
    servers.check_name(&name)?;
    servers.check_ram(ram)?;
    let port = host::free_port(&servers.store.list()?).ok_or("no port is free for a new server")?;
    let server = Server {
        name,
        workload,
        ram_bytes,
        port,
    };
    servers.store.save(&server)?;
    let answer = servers.start(&server);
    if answer.is_err() {
        servers.host.forget(&server.name)?;
        servers.store.remove(&server.name)?;
    }
    answer
}

/// Uses the port the user gave, or the only one the image declares.
fn choose_port(asked: Option<u16>, declared: &[u16]) -> Result<u16, String> {
    match (asked, declared) {
        (Some(port), _) => Ok(port),
        (None, [port]) => Ok(*port),
        (None, []) => Err(
            "the image doesn't say which port the app uses. Add it, for example: \
                           --app-port 8080"
                .to_owned(),
        ),
        (None, ports) => {
            let ports: Vec<_> = ports.iter().map(ToString::to_string).collect();
            Err(format!(
                "the app uses several ports. Choose one with --app-port: {}",
                ports.join(", ")
            ))
        }
    }
}

/// Starts a stopped server again with the same settings.
pub fn start(name: &ServerName) -> Answer {
    let servers = Servers::open()?;
    let _lock = servers.store.lock()?;
    let server = servers.find(name)?;
    if servers.host.status(name)?.state == State::Running {
        return Err(format!("{name} is already running").into());
    }
    if let Workload::Site { folder } = &server.workload {
        SiteFolder::open(folder)?;
    }
    servers.check_ram(Some(server.ram_bytes))?;
    servers.start(&server)
}

/// Stops a server and keeps its settings.
pub fn stop(name: &ServerName) -> Answer {
    let servers = Servers::open()?;
    servers.find(name)?;
    servers.host.stop(name)?;
    Ok(format!(
        "{name} is stopped. Start it again with: sayw start {name}"
    ))
}

/// Stops a server and forgets its settings.
pub fn remove(name: &ServerName) -> Answer {
    let servers = Servers::open()?;
    let server = servers.find(name)?;
    servers.host.forget(name)?;
    servers.store.remove(name)?;
    Ok(match server.workload {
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

/// Lists every server.
pub fn list() -> Answer {
    let servers = Servers::open()?;
    let mut rows = vec![["NAME", "STATUS", "RAM", "ADDRESS"].map(str::to_owned)];
    for server in servers.store.list()? {
        let status = servers.host.status(&server.name)?;
        let limit = at_most(server.ram_bytes);
        let (state, ram, address) = match status.state {
            State::Running => (
                "running",
                format!("{} of {limit}", at_most(status.ram_used_bytes)),
                format!("http://127.0.0.1:{}", server.port),
            ),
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
        Servers::open()?.promised()?
    } else {
        Promised::default()
    };
    Ok(scan::scan(storage, promised)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_apps_port_only_when_it_is_clear() {
        assert_eq!(choose_port(Some(3000), &[]), Ok(3000));
        assert_eq!(choose_port(Some(3000), &[80, 443]), Ok(3000));
        assert_eq!(choose_port(None, &[8080]), Ok(8080));
        assert!(choose_port(None, &[]).unwrap_err().contains("--app-port"));
        assert!(
            choose_port(None, &[80, 443])
                .unwrap_err()
                .contains("80, 443")
        );
    }
}
