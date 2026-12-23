//! Starts and stops servers on this device.

use std::{
    fmt, fs, io,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Output},
    thread,
    time::{Duration, Instant},
};

use sayw_core::budget::Promised;

use crate::{
    server::{Server, ServerName},
    store::Store,
    unit::{self, State, Status},
};

/// Ports handed out to servers.
const PORTS: std::ops::Range<u16> = 8300..8500;

/// Why a server couldn't be started, checked or stopped.
#[derive(Debug)]
pub enum HostError {
    /// It is running already.
    AlreadyRunning,
    /// Another program uses the server's port.
    PortInUse(u16),
    /// A system tool couldn't be run, or reported a problem.
    System(&'static str, String),
    /// The kernel isn't applying the RAM limit, so the server was stopped.
    LimitNotApplied,
    /// The server ended before it answered.
    Ended(State),
    /// The server ended with an error, and may have said why.
    Failed(Option<String>),
    /// The server is running, but didn't answer in time, so it was stopped.
    NoAnswer,
}

impl fmt::Display for HostError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => f.write_str("it is already running"),
            Self::PortInUse(port) => write!(f, "another program is using port {port}"),
            Self::System(tool, message) => write!(f, "{tool} reported a problem: {message}"),
            Self::LimitNotApplied => f.write_str(
                "this system didn't apply the RAM limit, so the server was stopped to be safe",
            ),
            Self::Ended(State::RanOutOfRam) => {
                f.write_str("it needed more RAM than its limit, so it was stopped")
            }
            Self::Ended(_) | Self::Failed(None) => {
                f.write_str("it stopped by itself while starting")
            }
            Self::Failed(Some(reason)) => write!(f, "{reason}"),
            Self::NoAnswer => f.write_str("it didn't answer in time, so it was stopped"),
        }
    }
}

impl std::error::Error for HostError {}

/// Runs servers as services of the current user.
#[derive(Debug)]
pub struct Host {
    program: PathBuf,
    cpu_cores: usize,
}

impl Host {
    /// `program` is this program, which systemd runs again for each server.
    #[must_use]
    pub fn new(program: PathBuf, cpu_cores: usize) -> Self {
        Self { program, cpu_cores }
    }

    /// Starts a server and waits until it answers. If the RAM limit isn't in
    /// force or the server doesn't answer, it is stopped again.
    ///
    /// # Errors
    ///
    /// Returns an error if the server isn't running safely afterwards.
    pub fn start(&self, server: &Server, patience: Duration) -> Result<(), HostError> {
        if self.status(&server.name)?.state == State::Running {
            return Err(HostError::AlreadyRunning);
        }
        if !is_free(server.port) {
            return Err(HostError::PortInUse(server.port));
        }
        // An earlier failure would block the name.
        self.forget(&server.name)?;

        let options = unit::start_options(server, &self.program, self.cpu_cores);
        succeed(
            "systemd-run",
            Command::new("systemd-run").args(options).output(),
        )?;

        let result = self.check_started(server, patience);
        match result {
            Ok(()) => Ok(()),
            Err(HostError::Ended(State::Failed)) => {
                Err(HostError::Failed(last_words(&server.name)))
            }
            Err(error) => {
                self.stop(&server.name)?;
                Err(error)
            }
        }
    }

    fn check_started(&self, server: &Server, patience: Duration) -> Result<(), HostError> {
        let status = self.status(&server.name)?;
        if status.state != State::Running {
            return Err(HostError::Ended(status.state));
        }
        let group = Path::new("/sys/fs/cgroup").join(status.control_group.trim_start_matches('/'));
        if !is_limited(&group, server.ram_bytes) {
            // It may have ended in the meantime, which removes the group.
            let state = self.status(&server.name)?.state;
            return Err(match state {
                State::Running => HostError::LimitNotApplied,
                ended => HostError::Ended(ended),
            });
        }
        let started = Instant::now();
        loop {
            // Asked before checking the state, so that a reply from another program
            // can't pass for a server that has just ended.
            let has_answered = answers(server.port);
            let state = self.status(&server.name)?.state;
            if state != State::Running {
                return Err(HostError::Ended(state));
            }
            if has_answered {
                return Ok(());
            }
            if started.elapsed() > patience {
                return Err(HostError::NoAnswer);
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Stops a server. Stopping one that isn't running is fine.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't stop it.
    pub fn stop(&self, name: &ServerName) -> Result<(), HostError> {
        if self.status(name)?.state == State::Running {
            run("systemctl", &["--user", "stop", &unit::service_name(name)])?;
        }
        Ok(())
    }

    /// Stops a server and clears any failure that systemd remembers about it.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't stop it.
    pub fn forget(&self, name: &ServerName) -> Result<(), HostError> {
        self.stop(name)?;
        // systemd reports an error if there is nothing to clear.
        run(
            "systemctl",
            &["--user", "reset-failed", &unit::service_name(name)],
        )
        .ok();
        Ok(())
    }

    /// Reports whether a server is running and how much RAM it uses.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't be asked.
    pub fn status(&self, name: &ServerName) -> Result<Status, HostError> {
        let service = unit::service_name(name);
        let properties = "ActiveState,Result,MemoryCurrent,MemoryMax,ControlGroup";
        let output = run(
            "systemctl",
            &["--user", "show", "--property", properties, &service],
        )?;
        Ok(unit::read_status(&output))
    }

    /// Adds up the RAM already promised to running servers.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't be asked.
    pub fn promised(&self, servers: &[Server]) -> Result<Promised, HostError> {
        servers
            .iter()
            .try_fold(Promised::default(), |promised, server| {
                let status = self.status(&server.name)?;
                if status.state != State::Running {
                    return Ok(promised);
                }
                let limit = status.ram_limit_bytes.unwrap_or(server.ram_bytes);
                let unused = limit.saturating_sub(status.ram_used_bytes);
                Ok(Promised {
                    limit_bytes: promised.limit_bytes.saturating_add(limit),
                    unused_bytes: promised.unused_bytes.saturating_add(unused),
                })
            })
    }
}

/// Picks a port that no saved server uses and nothing else is listening on.
#[must_use]
pub fn free_port(servers: &[Server]) -> Option<u16> {
    PORTS
        .into_iter()
        .find(|port| servers.iter().all(|server| server.port != *port) && is_free(*port))
}

fn is_free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// The folder for this user's saved servers.
#[must_use]
pub fn store_folder() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    state
        .filter(|folder| folder.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".local/state")))
        .map(|folder| folder.join("sayw/servers"))
}

/// Opens this user's saved servers.
///
/// # Errors
///
/// Returns an error if there is no home folder or it can't be used.
pub fn open_store() -> Result<Store, Box<dyn std::error::Error>> {
    let folder = store_folder().ok_or("couldn't find your home folder")?;
    Ok(Store::open(&folder)?)
}

/// The last line a server wrote before it failed, if the system log has it.
fn last_words(name: &ServerName) -> Option<String> {
    let service = unit::service_name(name);
    let show = [
        "--user",
        "show",
        "--property=InvocationID",
        "--value",
        &service,
    ];
    // Names this one run, so that an older failure isn't reported again.
    let run_id = run("systemctl", &show).ok()?;
    let this_run = format!("_SYSTEMD_INVOCATION_ID={}", run_id.trim());
    let log = ["--user", "--quiet", "--output=cat", "--lines=1", &this_run];
    // The log can lag a moment behind.
    let line = (0..5).find_map(|_| {
        let line = run("journalctl", &log).ok()?;
        if line.trim().is_empty() {
            thread::sleep(Duration::from_millis(50));
            return None;
        }
        Some(line)
    })?;
    let line: String = line.trim().chars().filter(|c| !c.is_control()).collect();
    Some(line.strip_prefix("sayw: ").unwrap_or(&line).to_owned())
}

/// Checks what the kernel enforces, not what was asked for.
fn is_limited(group: &Path, ram_bytes: u64) -> bool {
    let holds = |file: &str, expected: u64| {
        fs::read_to_string(group.join(file)).is_ok_and(|value| value.trim().parse() == Ok(expected))
    };
    // Kernels built without swap have no swap limit to check.
    let no_swap = holds("memory.swap.max", 0) || !group.join("memory.swap.max").exists();
    holds("memory.max", ram_bytes) && no_swap
}

/// Whether something replies to a web request on this port.
fn answers(port: u16) -> bool {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let wait = Duration::from_secs(1);
    let ask = || -> io::Result<usize> {
        let mut stream = TcpStream::connect_timeout(&address, wait)?;
        stream.set_read_timeout(Some(wait))?;
        write!(
            stream,
            "HEAD / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
        )?;
        stream.read(&mut [0; 16])
    };
    ask().is_ok_and(|bytes| bytes > 0)
}

fn run(tool: &'static str, options: &[&str]) -> Result<String, HostError> {
    succeed(tool, Command::new(tool).args(options).output())
}

fn succeed(tool: &'static str, output: io::Result<Output>) -> Result<String, HostError> {
    let output = output.map_err(|error| HostError::System(tool, error.to_string()))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(HostError::System(tool, message))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Workload;

    #[test]
    fn a_port_is_never_shared() {
        let first = free_port(&[]).unwrap();
        let _in_use = TcpListener::bind((Ipv4Addr::LOCALHOST, first)).unwrap();
        let second = free_port(&[]).unwrap();
        assert_ne!(first, second);
        let saved = Server {
            name: "a".parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/srv/a"),
            },
            ram_bytes: 1,
            port: second,
        };
        let third = free_port(&[saved]).unwrap();
        assert!(third != first && third != second);
    }

    #[test]
    fn a_port_used_by_another_program_is_an_error() {
        // Otherwise that program's answer would look like ours.
        let other = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = other.local_addr().unwrap().port();
        let server = Server {
            name: "port-test".parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/srv/a"),
            },
            ram_bytes: 1 << 27,
            port,
        };
        let host = Host::new(PathBuf::from("/bin/false"), 1);
        let error = host.start(&server, Duration::ZERO).unwrap_err();
        assert!(
            matches!(error, HostError::PortInUse(used) if used == port),
            "{error}"
        );
    }

    #[test]
    fn a_limit_counts_only_if_the_kernel_reports_it() {
        let group = tempfile::tempdir().unwrap();
        let write = |file: &str, value: &str| fs::write(group.path().join(file), value).unwrap();
        assert!(!is_limited(group.path(), 1024), "no limit file");
        write("memory.max", "max\n");
        assert!(!is_limited(group.path(), 1024), "unlimited");
        write("memory.max", "2048\n");
        assert!(!is_limited(group.path(), 1024), "a different limit");
        write("memory.max", "1024\n");
        assert!(is_limited(group.path(), 1024), "no swap support");
        write("memory.swap.max", "max\n");
        assert!(
            !is_limited(group.path(), 1024),
            "swap gets around the limit"
        );
        write("memory.swap.max", "0\n");
        assert!(is_limited(group.path(), 1024));
    }
}
