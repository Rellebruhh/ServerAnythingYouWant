//! Starts and stops servers on this device.

use std::{
    fmt, fs,
    io::{Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    os::unix::{ffi::OsStrExt, net::UnixStream},
    path::{Path, PathBuf},
    sync::Arc,
    thread,
    time::{Duration, Instant},
};

use sayw_core::budget::Promised;

use crate::{
    app, container,
    patience::{Patience, Start},
    phone::Phone,
    public_link::{self, Link},
    runner::{Runner, systemd_run},
    server::{Server, ServerName, Workload},
    tailscale::Tailscale,
    unit::{self, State, Status},
};

/// Ports handed out to servers.
pub const PORTS: std::ops::Range<u16> = 8300..8500;

/// How many characters of what a program said before it failed are worth reading.
const MOST_LAST_WORDS: usize = 500;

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
    /// It may have said why.
    NoAnswer(Option<String>),
    /// Only the package can start servers again.
    NotInstalled,
    /// A phone can't run apps.
    OnlyWebsites,
    /// No server may run now, for this reason.
    Paused(String),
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
            Self::NoAnswer(None) => f.write_str("it didn't answer in time, so it was stopped"),
            Self::NoAnswer(Some(why)) => {
                write!(f, "it didn't answer in time, so it was stopped. {why}")
            }
            Self::NotInstalled => f.write_str(
                "install the package first, because it is what starts your servers again",
            ),
            Self::OnlyWebsites => f.write_str("a phone can only host websites"),
            Self::Paused(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for HostError {}

/// Runs the servers of the current user.
#[derive(Debug)]
pub struct Host {
    program: PathBuf,
    cpu_cores: usize,
    logs: PathBuf,
    runner: Runner,
}

impl Host {
    /// `program` is this program, which systemd runs again for each server. `logs`
    /// is an existing folder for the errors that servers report.
    #[must_use]
    pub fn new(program: PathBuf, cpu_cores: usize, logs: PathBuf) -> Self {
        Self {
            program,
            cpu_cores,
            logs,
            runner: Runner::Systemd,
        }
    }

    /// The same for a phone, where this program looks after the servers by itself.
    #[must_use]
    pub fn on_phone(self, phone: Arc<Phone>) -> Self {
        Self {
            runner: Runner::Phone(phone),
            ..self
        }
    }

    /// Whether this is a phone, which only runs websites.
    #[must_use]
    pub fn is_phone(&self) -> bool {
        self.runner.is_phone()
    }

    /// Why no server may run now, if that is so.
    #[must_use]
    pub fn pause(&self) -> Option<String> {
        match &self.runner {
            Runner::Systemd => None,
            Runner::Phone(phone) => phone.pause(),
        }
    }

    fn log(&self, name: &ServerName) -> PathBuf {
        self.logs.join(format!("{name}.log"))
    }

    /// The reason a server gave before it failed.
    #[must_use]
    pub fn last_words(&self, name: &ServerName) -> Option<String> {
        last_words(&self.log(name))
    }

    /// Remembers why a server couldn't be started, as if it had said so itself.
    pub fn note(&self, name: &ServerName, reason: &str) {
        // Only the explanation is lost if this fails.
        fs::write(self.log(name), format!("sayw: {reason}\n")).ok();
    }

    /// Starts a server and waits until it answers. If the RAM limit isn't in
    /// force or the server doesn't answer, it is stopped again.
    ///
    /// # Errors
    ///
    /// Returns an error if the server isn't running safely afterwards.
    pub fn start(&self, server: &Server, patience: Patience) -> Result<(), HostError> {
        if self.status(&server.name)?.state == State::Running {
            return Err(HostError::AlreadyRunning);
        }
        if !self.is_phone() && !is_free(server.port) {
            return Err(HostError::PortInUse(server.port));
        }
        // An earlier failure would block the name.
        self.forget(server)?;

        let result = match self.run(server) {
            Ok(()) => self.check_started(server, patience),
            // A server may end so soon that systemd calls the start itself a failure,
            // without a reason. What became of the server says more.
            Err(error) => Err(match self.status(&server.name)?.state {
                State::Running | State::Stopped => error,
                ended => HostError::Ended(ended),
            }),
        };
        let Err(error) = result else {
            return Ok(());
        };
        if !matches!(error, HostError::Ended(State::Failed)) {
            self.stop(&server.name)?;
        }
        let explain = || {
            // Only apps have one.
            let why = container::explain(&unit::app_log(&self.log(&server.name)));
            why.map(|why| plain(&why))
        };
        Err(match error {
            HostError::Ended(State::Failed) => HostError::Failed(self.last_words(&server.name)),
            HostError::Ended(State::Stopped) if let Some(reason) = self.pause() => {
                HostError::Paused(reason)
            }
            // The app itself saw no problem.
            HostError::Ended(State::Stopped) => {
                let end = HostError::Failed(None).to_string();
                HostError::Failed(explain().map(|why| format!("{end}. {why}")))
            }
            HostError::NoAnswer(_) => HostError::NoAnswer(explain()),
            error => error,
        })
    }

    fn run(&self, server: &Server) -> Result<(), HostError> {
        let log = self.log(&server.name);
        if let Runner::Phone(phone) = &self.runner {
            return phone.start_server(server, &log);
        }
        let options = unit::start_options(server, &self.program, self.cpu_cores, &log);
        let for_app = match &server.workload {
            Workload::App { options, .. } => options.for_service(),
            Workload::Site { .. } => None,
        };
        systemd_run(options, for_app)
    }

    fn check_started(&self, server: &Server, patience: Patience) -> Result<(), HostError> {
        let status = self.status(&server.name)?;
        if status.state != State::Running {
            return Err(HostError::Ended(status.state));
        }
        let group = control_group(&status);
        // On a phone, a server limits itself before it answers.
        if !self.is_phone() && !is_limited(&group, server.ram_bytes) {
            // It may have ended in the meantime, which removes the group.
            let state = self.status(&server.name)?.state;
            return Err(match state {
                State::Running => HostError::LimitNotApplied,
                ended => HostError::Ended(ended),
            });
        }
        let mut start = Start::new(patience, &group, server.ram_bytes);
        loop {
            // Asked before checking the state, so that a reply from another program
            // can't pass for a server that has just ended.
            let has_answered = self.answers(server.port);
            let state = self.status(&server.name)?.state;
            if state != State::Running {
                return Err(HostError::Ended(state));
            }
            if has_answered {
                return Ok(());
            }
            if !start.may_still_answer() {
                return Err(if start.lacks_ram() {
                    HostError::Ended(State::RanOutOfRam)
                } else {
                    HostError::NoAnswer(None)
                });
            }
            thread::sleep(start.pause());
        }
    }

    /// Tells a server to stop, without waiting for that. [`Self::stop`] says whether it
    /// has worked.
    pub fn begin_to_stop(&self, name: &ServerName) {
        self.runner.begin_to_stop(&unit::service_name(name));
    }

    /// Stops a server. Stopping one that isn't running is fine.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't stop it.
    pub fn stop(&self, name: &ServerName) -> Result<(), HostError> {
        self.runner.stop(&unit::service_name(name))
    }

    /// Stops a server because the user wants that, so it doesn't count as failed any
    /// more.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't stop it.
    pub fn turn_off(&self, server: &Server) -> Result<(), HostError> {
        let name = &server.name;
        self.stop(name)?;
        // Its public link ends together with it, or a little later if it has crashed.
        self.stop_link(name)?;
        if let Workload::App { .. } = server.workload {
            // At worst it takes up space.
            container::remove(&app::container_name(name)).ok();
        }
        // As long as systemd remembers that the link has failed, it couldn't start the server
        // again.
        let (service, link) = (unit::service_name(name), public_link::service_name(name));
        self.runner.clear(&[&service, &link]);
        Ok(())
    }

    /// Stops a server, and clears everything that is left of it.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't stop it.
    pub fn forget(&self, server: &Server) -> Result<(), HostError> {
        self.turn_off(server)?;
        let log = self.log(&server.name);
        fs::remove_file(unit::app_log(&log)).ok();
        fs::remove_file(log).ok();
        Ok(())
    }

    /// Reports whether a server is running and how much RAM it uses.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't be asked.
    pub fn status(&self, name: &ServerName) -> Result<Status, HostError> {
        self.status_with_ram(&unit::service_name(name))
    }

    /// The same, with the RAM that a service really holds.
    fn status_with_ram(&self, service: &str) -> Result<Status, HostError> {
        let mut status = self.runner.status(service)?;
        // Without a group of its own, the figures would be for the whole device.
        let group = control_group(&status);
        if !status.control_group.is_empty()
            && let Some(bytes) = held(&group)
        {
            status.ram_used_bytes = bytes;
        }
        Ok(status)
    }

    fn link_log(&self, name: &ServerName) -> PathBuf {
        self.logs.join(format!("{name}.public.log"))
    }

    /// The reason that a public link gave before it failed.
    #[must_use]
    pub fn link_last_words(&self, name: &ServerName) -> Option<String> {
        last_words(&self.link_log(name))
    }

    /// Remembers why a public link couldn't be started, as if it had said so itself.
    pub fn note_link(&self, name: &ServerName, reason: &str) {
        // Only the explanation is lost if this fails.
        fs::write(self.link_log(name), format!("sayw: {reason}\n")).ok();
    }

    /// Starts the public link of a server that is running, in place of an earlier one.
    /// `image_id` is the exact Tailscale to run.
    ///
    /// # Errors
    ///
    /// Returns an error if the link isn't running inside its limits afterwards.
    pub fn start_link(&self, server: &Server, image_id: &str) -> Result<(), HostError> {
        let name = &server.name;
        self.forget_link(name)?;
        let link = Link {
            name,
            port: server.port,
            image_id,
            log: &self.logs.join(format!("{name}.tailscale.log")),
        };
        let errors = self.link_log(name);
        let options = public_link::start_options(&link, &self.program, self.cpu_cores, &errors);
        systemd_run(options, None)?;
        if is_limited(
            &control_group(&self.link_status(name)?),
            public_link::RAM_BYTES,
        ) {
            return Ok(());
        }
        // It may have failed in the meantime, which removes the group.
        let reason = self.link_last_words(name);
        self.stop_link(name)?;
        Err(match reason {
            Some(reason) => HostError::Failed(Some(reason)),
            None => HostError::LimitNotApplied,
        })
    }

    /// Waits until the Tailscale of a public link takes orders.
    ///
    /// # Errors
    ///
    /// Returns an error if the link has failed, or takes longer than `patience`.
    pub async fn wait_for_link(
        &self,
        name: &ServerName,
        patience: Duration,
    ) -> Result<Tailscale, HostError> {
        let tailscale = Tailscale::new(public_link::container_name(name));
        let started = Instant::now();
        loop {
            let left = patience.saturating_sub(started.elapsed());
            if tailscale.is_ready(left).await {
                return Ok(tailscale);
            }
            let state = self.link_status(name)?.state;
            // It starts again after a failure, but the reason stays.
            let reason = self.link_last_words(name);
            if state != State::Running || reason.is_some() {
                return Err(match state {
                    State::RanOutOfRam => HostError::Ended(state),
                    _ => HostError::Failed(reason),
                });
            }
            if left.is_zero() {
                return Err(HostError::NoAnswer(None));
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Tells the public link of a server to stop, without waiting for that.
    /// [`Self::stop_link`] says whether it has worked.
    pub fn begin_to_stop_link(&self, name: &ServerName) {
        self.runner.begin_to_stop(&public_link::service_name(name));
    }

    /// Stops the public link of a server. The server keeps running. Stopping one that
    /// isn't running is fine.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't stop it.
    pub fn stop_link(&self, name: &ServerName) -> Result<(), HostError> {
        self.runner.stop(&public_link::service_name(name))
    }

    /// Stops a public link and clears what is left of an earlier failure.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't stop it.
    pub fn forget_link(&self, name: &ServerName) -> Result<(), HostError> {
        self.stop_link(name)?;
        // At worst it takes up space.
        container::remove(&public_link::container_name(name)).ok();
        fs::remove_file(self.link_log(name)).ok();
        fs::remove_file(self.logs.join(format!("{name}.tailscale.log"))).ok();
        self.runner.clear(&[&public_link::service_name(name)]);
        Ok(())
    }

    /// Reports whether a public link is running and how much RAM it uses.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't be asked.
    pub fn link_status(&self, name: &ServerName) -> Result<Status, HostError> {
        self.status_with_ram(&public_link::service_name(name))
    }

    /// Whether something replies to a web request where this server lets visitors in.
    fn answers(&self, port: u16) -> bool {
        // Some apps only get ready once the first visitor is there.
        let patience = Some(Duration::from_secs(10));
        if let Runner::Phone(phone) = &self.runner {
            let visitor = UnixStream::connect(phone.door(port));
            let visitor = visitor.and_then(|visitor| {
                visitor.set_read_timeout(patience)?;
                Ok(visitor)
            });
            return visitor.is_ok_and(|visitor| is_answered(visitor, port));
        }
        let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
        let visitor = TcpStream::connect_timeout(&address, Duration::from_secs(1));
        let visitor = visitor.and_then(|visitor| {
            visitor.set_read_timeout(patience)?;
            Ok(visitor)
        });
        visitor.is_ok_and(|visitor| is_answered(visitor, port))
    }
}

/// Whether a service still runs a version of this program that was replaced since.
#[must_use]
pub fn runs_old_program(status: &Status) -> bool {
    let program = status
        .process
        .and_then(|id| fs::read_link(format!("/proc/{id}/exe")).ok());
    // The kernel adds this once the file is gone.
    program.is_some_and(|path| path.as_os_str().as_bytes().ends_with(b" (deleted)"))
}

/// The reason that this program wrote to its log before it failed.
pub(crate) fn last_words(log: &Path) -> Option<String> {
    let log = fs::read(log).ok()?;
    let log = String::from_utf8_lossy(&log);
    let (_, reason) = log.rsplit_once("sayw: ")?;
    let mut reason = plain(reason);
    if let Some((end, _)) = reason.char_indices().nth(MOST_LAST_WORDS) {
        reason.truncate(end);
        reason.push('…');
    }
    Some(reason)
}

/// Puts text on one line, and leaves out anything that a terminal acts on.
#[must_use]
pub fn plain(text: &str) -> String {
    let words = text.split(|c: char| c.is_whitespace() || c.is_control());
    let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
    words.join(" ")
}

/// Adds up the RAM already promised to everything that is running. Each has the limit it
/// was given.
#[must_use]
pub fn promised<'a>(given: impl IntoIterator<Item = (u64, &'a Status)>) -> Promised {
    given
        .into_iter()
        .filter(|(_, status)| status.state == State::Running)
        .fold(Promised::default(), |promised, (limit, status)| {
            let limit = status.ram_limit_bytes.unwrap_or(limit);
            let unused = limit.saturating_sub(status.ram_used_bytes);
            Promised {
                limit_bytes: promised.limit_bytes.saturating_add(limit),
                unused_bytes: promised.unused_bytes.saturating_add(unused),
            }
        })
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
    Some(state_folder()?.join("servers"))
}

/// The folder for everything that is saved for this user.
#[must_use]
pub fn state_folder() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME").map(PathBuf::from);
    state
        .filter(|folder| folder.is_absolute())
        .or_else(|| Some(std::env::home_dir()?.join(".local/state")))
        .map(|folder| folder.join("sayw"))
}

/// The folder where the kernel reports on a server.
fn control_group(status: &Status) -> PathBuf {
    Path::new("/sys/fs/cgroup").join(status.control_group.trim_start_matches('/'))
}

/// RAM that a server really holds. Its group also counts copies of files, which
/// Linux gives back as soon as anything else needs the RAM.
fn held(group: &Path) -> Option<u64> {
    let read = |file: &str| fs::read_to_string(group.join(file)).ok();
    let total: u64 = read("memory.current")?.trim().parse().ok()?;
    let details = read("memory.stat")?;
    let copies = |name: &str| -> Option<u64> {
        let line = details.lines().find_map(|line| line.strip_prefix(name))?;
        line.trim().parse().ok()
    };
    let copies = copies("inactive_file ")?.saturating_add(copies("active_file ")?);
    Some(total.saturating_sub(copies))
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

/// Asks for a page, and returns whether there is any answer.
fn is_answered(mut visitor: impl Read + Write, port: u16) -> bool {
    let request = format!("HEAD / HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    let asked = visitor.write_all(request.as_bytes());
    asked
        .and_then(|()| visitor.read(&mut [0; 16]))
        .is_ok_and(|bytes| bytes > 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Workload;

    /// They are a part of messages, which can't be long. An app can say whatever it wants.
    #[test]
    fn last_words_are_one_short_line() {
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("log");
        let words = |said: &str| {
            fs::write(&log, said).unwrap();
            last_words(&log)
        };
        assert_eq!(words("something else"), None);
        let said = words("sayw: first\nsayw: the folder\n  is\tgone\n");
        assert_eq!(said.unwrap(), "the folder is gone");
        let longest = "é".repeat(MOST_LAST_WORDS);
        assert_eq!(words(&format!("sayw: {longest}\n")), Some(longest.clone()));
        let cut = words(&format!("sayw: {longest}é\n")).unwrap();
        assert_eq!(cut, format!("{longest}…"));
    }

    #[test]
    #[cfg_attr(target_os = "android", ignore = "it has no systemd")]
    fn a_port_is_never_shared() {
        // One test, because a program started at the same time by another test would
        // briefly hold on to the ports tried here.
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
            on: true,
            public: None,
        };
        let third = free_port(&[saved]).unwrap();
        assert!(third != first && third != second);

        // Otherwise that program's answer would look like ours.
        let other_program = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = other_program.local_addr().unwrap().port();
        let server = Server {
            name: "port-test".parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/srv/a"),
            },
            ram_bytes: 1 << 27,
            port,
            on: true,
            public: None,
        };
        let host = Host::new(PathBuf::from("/bin/false"), 1, std::env::temp_dir());
        let error = host.start(&server, Patience::of(Duration::ZERO));
        let error = error.unwrap_err();
        assert!(
            matches!(error, HostError::PortInUse(used) if used == port),
            "{error}"
        );
    }

    #[test]
    fn copies_of_files_do_not_count_as_ram_in_use() {
        let group = tempfile::tempdir().unwrap();
        assert_eq!(held(group.path()), None);
        let write = |file: &str, value: &str| fs::write(group.path().join(file), value).unwrap();
        write("memory.current", "117440512\n");
        write(
            "memory.stat",
            "anon 9437184\nfile 104857600\ninactive_file 73400320\nactive_file 31457280\n",
        );
        assert_eq!(held(group.path()), Some(12_582_912));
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
