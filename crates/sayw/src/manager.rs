//! The rules for creating, starting and stopping servers. The command line and the
//! dashboard both go through here, so neither can skip a check.

use std::{
    error::Error,
    fmt,
    path::{Path, PathBuf},
    time::Duration,
};

use sayw_core::{
    budget::RamBudget,
    scan::{self, Device},
};
use sayw_runtime::{
    container::{self, ContainerError, Progress},
    host::{self, Host, HostError},
    network,
    server::{ImageName, Server, ServerName, Workload},
    site::{SiteError, SiteFolder},
    store::Store,
    unit::{State, Status},
};

use crate::{ram::at_most, report};

/// How long a server may take to answer for the first time.
const fn patience(workload: &Workload) -> Duration {
    match workload {
        Workload::Site { .. } => Duration::from_secs(15),
        Workload::App { .. } => Duration::from_secs(60),
    }
}

/// How long apps wait for the network after this device has started.
const PATIENCE_FOR_NETWORK: Duration = Duration::from_secs(60);

/// The servers of this user on this device.
pub struct Manager {
    store: Store,
    host: Host,
    folder: PathBuf,
}

/// A server that the user wants.
#[derive(Debug, Clone)]
pub struct Wanted {
    /// Its name.
    pub name: ServerName,
    /// What it should run.
    pub what: What,
    /// The most RAM it may use, if the user has chosen.
    pub ram_bytes: Option<u64>,
}

/// What a server should run.
#[derive(Debug, Clone)]
pub enum What {
    /// A website folder.
    Site(PathBuf),
    /// A container image, and the port it listens on if the user knows it.
    App(ImageName, Option<u16>),
}

/// The slow parts of creating a server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// Its image is being downloaded.
    Downloading,
    /// It is starting.
    Starting,
}

/// Why something couldn't be done.
#[derive(Debug)]
pub enum ManagerError {
    /// The name is in use.
    NameTaken(ServerName),
    /// There is no such server.
    Unknown(ServerName),
    /// It is running already.
    AlreadyRunning(ServerName),
    /// The user hasn't chosen an amount of RAM.
    ChooseRam {
        /// The least that is allowed.
        least: u64,
        /// The most this device can give now.
        most: u64,
    },
    /// The amount is below the minimum.
    TooLittleRam {
        /// The least that is allowed.
        least: u64,
    },
    /// The device can't give this much now.
    TooMuchRam {
        /// What the user chose.
        asked: u64,
        /// The most this device can give now.
        most: u64,
    },
    /// The device can't host anything now.
    CannotHost(Box<Device>),
    /// The image lists no port, or several.
    ChoosePort(Vec<u16>),
    /// Every port for servers is in use.
    NoFreePort,
    /// The website folder can't be used.
    Site(SiteError),
    /// The app's image can't be used.
    App(ContainerError),
    /// It didn't start.
    NotStarted(ServerName, HostError),
    /// Something else went wrong on this device.
    Other(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for ManagerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NameTaken(name) => write!(f, "there is already a server called {name}"),
            Self::Unknown(name) => write!(f, "there is no server called {name}"),
            Self::AlreadyRunning(name) => write!(f, "{name} is already running"),
            Self::ChooseRam { least, most } => write!(
                f,
                "choose how much RAM to give, from {} to {}",
                at_most(*least),
                at_most(*most)
            ),
            Self::TooLittleRam { least } => {
                write!(f, "a server needs at least {} of RAM", at_most(*least))
            }
            Self::TooMuchRam { asked, most } => write!(
                f,
                "{} of RAM is too much right now. This device can safely give up to {}",
                at_most(*asked),
                at_most(*most)
            ),
            Self::CannotHost(device) => f.write_str(&report::advice(device)),
            Self::ChoosePort(ports) if ports.is_empty() => {
                f.write_str("the image doesn't say which port the app uses")
            }
            Self::ChoosePort(ports) => {
                let ports: Vec<_> = ports.iter().map(ToString::to_string).collect();
                write!(f, "the app uses several ports: {}", ports.join(", "))
            }
            Self::NoFreePort => f.write_str("no port is free for a new server"),
            Self::Site(error) => error.fmt(f),
            Self::App(error) => error.fmt(f),
            Self::NotStarted(name, error) => write!(f, "couldn't start {name}: {error}"),
            Self::Other(error) => error.fmt(f),
        }
    }
}

impl Error for ManagerError {}

impl From<SiteError> for ManagerError {
    fn from(error: SiteError) -> Self {
        Self::Site(error)
    }
}

impl From<ContainerError> for ManagerError {
    fn from(error: ContainerError) -> Self {
        Self::App(error)
    }
}

/// Anything that isn't the user's to fix.
fn other(error: impl Into<Box<dyn Error + Send + Sync>>) -> ManagerError {
    ManagerError::Other(error.into())
}

impl Manager {
    /// Finds this user's servers, and creates the place to remember them.
    pub fn open() -> Result<Self, ManagerError> {
        let cpu_cores = std::thread::available_parallelism().map_or(1, usize::from);
        let folder = host::store_folder().ok_or_else(|| other("couldn't find your home folder"))?;
        let program = std::env::current_exe().map_err(other)?;
        Ok(Self {
            store: Store::open(&folder).map_err(other)?,
            host: Host::new(program, cpu_cores, folder.clone()),
            folder,
        })
    }

    /// Every server, and what it is doing.
    pub fn servers(&self) -> Result<Vec<(Server, Status)>, ManagerError> {
        let servers = self.store.list().map_err(other)?;
        servers
            .into_iter()
            .map(|server| {
                let status = self.host.status(&server.name).map_err(other)?;
                Ok((server, status))
            })
            .collect()
    }

    /// Why a server isn't running although the user hasn't stopped it, if we know.
    pub fn reason(&self, server: &Server, status: &Status) -> Option<String> {
        let is_missed = match status.state {
            State::Failed => true,
            State::Stopped => server.on,
            // The state says it all.
            State::Running | State::RanOutOfRam => false,
        };
        is_missed.then(|| self.host.last_words(&server.name))?
    }

    /// Scans the device, given its servers.
    pub fn device(&self, servers: &[(Server, Status)]) -> Result<Device, ManagerError> {
        scan::scan(&self.folder, host::promised(servers)).map_err(other)
    }

    /// Finds one server.
    pub fn find(&self, name: &ServerName) -> Result<Server, ManagerError> {
        let server = self.store.load(name).map_err(other)?;
        server.ok_or_else(|| ManagerError::Unknown(name.clone()))
    }

    fn check_name(&self, name: &ServerName) -> Result<(), ManagerError> {
        match self.store.load(name).map_err(other)? {
            None => Ok(()),
            Some(_) => Err(ManagerError::NameTaken(name.clone())),
        }
    }

    /// Checks the chosen amount against what the device can give at this moment.
    fn check_ram(&self, asked: Option<u64>) -> Result<u64, ManagerError> {
        let device = self.device(&self.servers()?)?;
        let budget = match device.ram_budget {
            Ok(budget) if device.can_host() => budget,
            _ => return Err(ManagerError::CannotHost(Box::new(device))),
        };
        let least = RamBudget::MIN_BYTES;
        let most = budget.max_bytes;
        match asked {
            Some(bytes) if budget.allows(bytes) => Ok(bytes),
            Some(bytes) if bytes < least => Err(ManagerError::TooLittleRam { least }),
            Some(asked) => Err(ManagerError::TooMuchRam { asked, most }),
            None => Err(ManagerError::ChooseRam { least, most }),
        }
    }

    /// Checks everything that can be checked at once, so that mistakes show up
    /// before a long download.
    pub fn check(&self, wanted: &Wanted) -> Result<(), ManagerError> {
        self.check_name(&wanted.name)?;
        self.check_ram(wanted.ram_bytes)?;
        if let What::Site(folder) = &wanted.what {
            SiteFolder::open(folder)?;
        }
        Ok(())
    }

    /// Creates a server and starts it. Nothing is kept if it doesn't start.
    pub fn create(
        &self,
        wanted: Wanted,
        progress: Progress,
        mut on_step: impl FnMut(Step),
    ) -> Result<Server, ManagerError> {
        self.check(&wanted)?;
        let Wanted {
            name,
            what,
            ram_bytes,
        } = wanted;
        let workload = match what {
            What::Site(folder) => Workload::Site {
                folder: SiteFolder::open(&folder)?.path().to_path_buf(),
            },
            What::App(image, app_port) => {
                on_step(Step::Downloading);
                let found = container::fetch(&image, progress)?;
                let app_port = choose_port(app_port, &found.ports)?;
                Workload::App {
                    image,
                    image_id: found.id,
                    app_port,
                }
            }
        };
        on_step(Step::Starting);
        // A download can take a while, so another server may have started since.
        let _lock = self.store.lock().map_err(other)?;
        self.check_name(&name)?;
        let ram_bytes = self.check_ram(ram_bytes)?;
        let saved = self.store.list().map_err(other)?;
        let server = Server {
            name,
            workload,
            ram_bytes,
            port: host::free_port(&saved).ok_or(ManagerError::NoFreePort)?,
            on: true,
        };
        self.store.save(&server).map_err(other)?;
        if let Err(error) = self.launch(&server) {
            self.host.forget(&server.name).map_err(other)?;
            self.store.remove(&server.name).map_err(other)?;
            return Err(error);
        }
        Ok(server)
    }

    fn launch(&self, server: &Server) -> Result<(), ManagerError> {
        self.host
            .start(server, patience(&server.workload))
            .map_err(|error| ManagerError::NotStarted(server.name.clone(), error))
    }

    /// Starts a stopped server again, with another amount of RAM if one is given.
    pub fn start(&self, name: &ServerName, ram_bytes: Option<u64>) -> Result<Server, ManagerError> {
        let _lock = self.store.lock().map_err(other)?;
        let mut server = self.find(name)?;
        if self.host.status(name).map_err(other)?.state == State::Running {
            return Err(ManagerError::AlreadyRunning(name.clone()));
        }
        if let Workload::Site { folder } = &server.workload {
            SiteFolder::open(folder)?;
        }
        server.ram_bytes = self.check_ram(Some(ram_bytes.unwrap_or(server.ram_bytes)))?;
        let was_on = std::mem::replace(&mut server.on, true);
        self.store.save(&server).map_err(other)?;
        if let Err(error) = self.launch(&server) {
            server.on = was_on;
            self.store.save(&server).map_err(other)?;
            return Err(error);
        }
        Ok(server)
    }

    /// Starts every server that the user hasn't stopped, such as after the device was
    /// off. A website moves to this version of the program if it runs an older one.
    ///
    /// Returns what went wrong. One problem doesn't hold up the other servers. `routes`
    /// is where the kernel lists the routes of this device.
    pub fn resume(&self, routes: &Path) -> Result<Vec<String>, ManagerError> {
        let names = self.store.names().map_err(other)?;
        let (apps, sites): (Vec<_>, Vec<_>) = names
            .into_iter()
            .partition(|name| self.is_app_that_is_on(name));
        let mut problems = self.resume_all(&sites);
        if !apps.is_empty() {
            network::wait(routes, PATIENCE_FOR_NETWORK);
        }
        problems.extend(self.resume_all(&apps));
        Ok(problems)
    }

    fn is_app_that_is_on(&self, name: &ServerName) -> bool {
        let server = self.store.load(name).ok().flatten();
        server.is_some_and(|server| server.on && matches!(server.workload, Workload::App { .. }))
    }

    fn resume_all(&self, names: &[ServerName]) -> Vec<String> {
        let mut problems = Vec::new();
        for name in names {
            let reason = match self.resume_one(name) {
                Ok(()) => continue,
                Err(ManagerError::NotStarted(_, error)) => error.to_string(),
                Err(error) => error.to_string(),
            };
            self.host.note(name, &reason);
            problems.push(format!("couldn't start {name}: {reason}"));
        }
        problems
    }

    fn resume_one(&self, name: &ServerName) -> Result<(), ManagerError> {
        let _lock = self.store.lock().map_err(other)?;
        // The user may have removed it in the meantime.
        let Some(server) = self.store.load(name).map_err(other)? else {
            return Ok(());
        };
        let status = self.host.status(name).map_err(other)?;
        let is_running = status.state == State::Running;
        let stays = match &server.workload {
            Workload::Site { .. } => !host::runs_old_program(&status),
            // It would lose the files that it has saved.
            Workload::App { .. } => true,
        };
        if !server.on || (is_running && stays) {
            return Ok(());
        }
        if let Workload::Site { folder } = &server.workload {
            SiteFolder::open(folder)?;
        }
        if is_running {
            self.host.stop(name).map_err(other)?;
        } else {
            self.check_ram(Some(server.ram_bytes))?;
        }
        self.launch(&server)
    }

    /// Stops a server and keeps its settings.
    pub fn stop(&self, name: &ServerName) -> Result<(), ManagerError> {
        self.find(name)?;
        // It stops at once, even if the lock takes a while.
        self.host.stop(name).map_err(other)?;
        let _lock = self.store.lock().map_err(other)?;
        let mut server = self.find(name)?;
        server.on = false;
        self.store.save(&server).map_err(other)?;
        // Another command may have started it in the meantime.
        self.host.stop(name).map_err(other)
    }

    /// Stops a server and forgets its settings.
    pub fn remove(&self, name: &ServerName) -> Result<Server, ManagerError> {
        let server = self.find(name)?;
        // It stops at once, even if the lock takes a while.
        self.host.stop(name).map_err(other)?;
        // Nobody would notice a server that runs without being listed. So nothing can
        // start it from here on, and it leaves the list only after it has stopped.
        let _lock = self.store.lock().map_err(other)?;
        self.host.forget(name).map_err(other)?;
        self.store.remove(name).map_err(other)?;
        Ok(server)
    }
}

/// Uses the port the user gave, or the only one the image declares.
fn choose_port(asked: Option<u16>, declared: &[u16]) -> Result<u16, ManagerError> {
    match (asked, declared) {
        (Some(port), _) => Ok(port),
        (None, [port]) => Ok(*port),
        (None, ports) => Err(ManagerError::ChoosePort(ports.to_vec())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_the_apps_port_only_when_it_is_clear() {
        assert!(matches!(choose_port(Some(3000), &[]), Ok(3000)));
        assert!(matches!(choose_port(Some(3000), &[80, 443]), Ok(3000)));
        assert!(matches!(choose_port(None, &[8080]), Ok(8080)));
        let error = choose_port(None, &[]).unwrap_err().to_string();
        assert!(error.contains("doesn't say which port"), "{error}");
        let error = choose_port(None, &[80, 443]).unwrap_err().to_string();
        assert!(error.contains("80, 443"), "{error}");
    }
}
