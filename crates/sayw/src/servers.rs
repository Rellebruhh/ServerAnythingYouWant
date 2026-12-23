//! The commands that run, list and stop servers.

use std::{error::Error, path::Path, time::Duration};

use sayw_core::{
    budget::{Promised, RamBudget},
    scan::{self, Device},
};
use sayw_runtime::{
    host::{self, Host},
    server::{Server, ServerName, Workload},
    site::SiteFolder,
    store::Store,
    unit::State,
};

use crate::{ram::at_most, report};

/// How long a server may take to answer for the first time.
const PATIENCE: Duration = Duration::from_secs(15);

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
            .start(server, PATIENCE)
            .map_err(|error| format!("couldn't start {name}: {error}"))?;
        Ok(format!(
            "{name} is running with up to {} of RAM.\n\n\
             Open  http://127.0.0.1:{}\n\n\
             Only this device can open it.",
            at_most(server.ram_bytes),
            server.port
        ))
    }
}

/// Creates a server for a website folder and starts it.
pub fn run(name: ServerName, folder: &Path, ram: Option<u64>) -> Answer {
    let servers = Servers::open()?;
    if servers.store.load(&name)?.is_some() {
        return Err(format!(
            "there is already a server called {name}. Choose another name, or remove it \
             first with: sayw remove {name}"
        )
        .into());
    }
    let folder = SiteFolder::open(folder)?.path().to_path_buf();
    let ram_bytes = servers.check_ram(ram)?;
    let port = host::free_port(&servers.store.list()?).ok_or("no port is free for a new server")?;
    let server = Server {
        name,
        workload: Workload::Site { folder },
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

/// Starts a stopped server again with the same settings.
pub fn start(name: &ServerName) -> Answer {
    let servers = Servers::open()?;
    let server = servers.find(name)?;
    if servers.host.status(name)?.state == State::Running {
        return Err(format!("{name} is already running").into());
    }
    let Workload::Site { folder } = &server.workload;
    SiteFolder::open(folder)?;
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
    let Workload::Site { folder } = servers.find(name)?.workload;
    servers.host.forget(name)?;
    servers.store.remove(name)?;
    Ok(format!(
        "{name} is removed. Your website is still in {}",
        folder.display()
    ))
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
