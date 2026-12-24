//! Runs the program that keeps paired devices connected, as a systemd user service.

use std::{
    ffi::OsString,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::Command,
};

use crate::{
    host::{self, HostError},
    server::ServerName,
    unit::{self, SLICE, State},
};

/// Enough for hundreds of transfers at once.
const RAM_BYTES: u64 = 128 << 20;

/// It only talks to devices and to servers. Once it has started, it gives up more rights
/// by itself: see [`crate::lockdown::keep_only`].
const RESTRICTIONS: [&str; 11] = [
    "--property=NoNewPrivileges=yes",
    // The additions let it give up its rights. systemd allows them by default only since
    // version 257.
    "--property=SystemCallFilter=@system-service seccomp \
     landlock_create_ruleset landlock_add_rule landlock_restrict_self",
    "--property=SystemCallFilter=~io_uring_setup",
    "--property=SystemCallErrorNumber=EPERM",
    "--property=SystemCallArchitectures=native",
    "--property=RestrictAddressFamilies=AF_INET AF_INET6 AF_NETLINK AF_UNIX",
    "--property=RestrictNamespaces=yes",
    "--property=LockPersonality=yes",
    "--property=MemoryDenyWriteExecute=yes",
    "--property=LimitFSIZE=1M",
    "--property=UMask=0077",
];

/// The service of one user, or of one test.
#[derive(Debug, Clone)]
pub struct LinkService {
    program: PathBuf,
    folder: PathBuf,
    name: String,
}

impl LinkService {
    /// `program` is this program, which systemd runs again. `folder` holds everything
    /// that is saved for the user.
    #[must_use]
    pub fn new(program: PathBuf, folder: PathBuf) -> Self {
        let usual = std::env::home_dir().map(|home| home.join(".local/state/sayw"));
        let name = service_name(&folder, usual.as_deref());
        Self {
            program,
            folder,
            name,
        }
    }

    fn unit(&self) -> String {
        format!("{}.service", self.name)
    }

    fn log(&self) -> PathBuf {
        self.folder.join("link/errors.log")
    }

    /// Where the running program takes orders. Only this user can open it.
    ///
    /// `None` if this session has no place for such files.
    #[must_use]
    pub fn control(&self) -> Option<PathBuf> {
        let folder = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        Some(folder.join(&self.name).join("control"))
    }

    /// Starts the program unless it is running already. A newer version of it takes over
    /// from an older one. `options` are for the program.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't start it.
    pub fn start(&self, options: &[&str]) -> Result<(), HostError> {
        let status = host::status(&self.unit())?;
        if status.state == State::Running {
            if !host::runs_old_program(&status) {
                return Ok(());
            }
            self.stop()?;
        }
        // An earlier failure would block the name.
        host::run("systemctl", &["--user", "reset-failed", &self.unit()]).ok();
        fs::remove_file(self.log()).ok();
        let started = Command::new("systemd-run")
            .args(self.start_options(options))
            .output();
        host::succeed("systemd-run", started).map(drop)
    }

    /// Stops the program, which disconnects all devices.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't stop it.
    pub fn stop(&self) -> Result<(), HostError> {
        host::stop(&self.unit())
    }

    /// Whether the program is running, or about to run again after a crash.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't be asked.
    pub fn is_running(&self) -> Result<bool, HostError> {
        Ok(host::status(&self.unit())?.state == State::Running)
    }

    /// The reason that the program gave before it failed.
    #[must_use]
    pub fn last_words(&self) -> Option<String> {
        host::last_words(&self.log())
    }

    fn start_options(&self, options: &[&str]) -> Vec<OsString> {
        let mut errors_to = OsString::from("--property=StandardError=append:");
        errors_to.push(self.log());
        let mut all: Vec<OsString> = vec![
            "--user".into(),
            "--quiet".into(),
            "--expand-environment=no".into(),
            "--service-type=exec".into(),
            format!("--unit={}", self.unit()).into(),
            format!("--slice={SLICE}").into(),
            "--description=Connection to paired devices (ServerAnythingYouWant)".into(),
            format!("--property=MemoryMax={RAM_BYTES}").into(),
            "--property=MemorySwapMax=0".into(),
            "--property=OOMPolicy=kill".into(),
            "--property=TasksMax=64".into(),
            // Each visitor needs a connection of its own.
            "--property=LimitNOFILE=4096".into(),
            "--property=Restart=on-failure".into(),
            "--property=RestartSec=1".into(),
            // An error that the program reports would only repeat itself.
            "--property=RestartPreventExitStatus=1".into(),
            "--property=TimeoutStopSec=5".into(),
            format!("--property=RuntimeDirectory={}", self.name).into(),
            "--property=RuntimeDirectoryMode=0700".into(),
            errors_to,
        ];
        all.extend(RESTRICTIONS.map(OsString::from));
        all.extend([
            "--".into(),
            self.program.clone().into(),
            "internal-link".into(),
        ]);
        all.extend(options.iter().map(OsString::from));
        all.extend(["--".into(), self.folder.clone().into()]);
        all
    }
}

/// The dot keeps it apart from servers, whose names can't contain one. A folder other
/// than the usual one gets a service of its own.
fn service_name(folder: &Path, usual: Option<&Path>) -> String {
    if Some(folder) == usual {
        return "sayw.link".to_owned();
    }
    // FNV-1a. The path itself could be too long for a name.
    let hash = folder
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("sayw.link-{hash:016x}")
}

/// The servers that systemd runs beside this program. Its sandbox doesn't let it ask
/// systemd, so it looks at what the kernel reports.
#[derive(Debug)]
pub struct Neighbours {
    /// The folder of the group that holds this program and the servers.
    group: PathBuf,
}

impl Neighbours {
    /// Finds the group of this program.
    ///
    /// # Errors
    ///
    /// Returns an error if the kernel doesn't report it.
    pub fn new() -> io::Result<Self> {
        let own = fs::read_to_string("/proc/self/cgroup")?;
        let group = around(&own).ok_or_else(|| io::Error::other("this system has no cgroups"))?;
        Ok(Self { group })
    }

    /// Whether a server is running now.
    #[must_use]
    pub fn is_running(&self, name: &ServerName) -> bool {
        let events = self.group.join(unit::service_name(name));
        fs::read_to_string(events.join("cgroup.events"))
            .is_ok_and(|events| events.lines().any(|line| line == "populated 1"))
    }
}

/// The folder of the group around a program's own group, given `/proc/self/cgroup`.
fn around(own: &str) -> Option<PathBuf> {
    let own = own.lines().find_map(|line| line.strip_prefix("0::/"))?;
    let (around, _) = own.rsplit_once('/')?;
    Some(Path::new("/sys/fs/cgroup").join(around))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_knows_which_servers_are_running() {
        let group = tempfile::tempdir().unwrap();
        let neighbours = Neighbours {
            group: group.path().to_path_buf(),
        };
        let name: ServerName = "my-site".parse().unwrap();
        assert!(!neighbours.is_running(&name), "never started");

        let server = group.path().join("sayw-my-site.service");
        fs::create_dir(&server).unwrap();
        assert!(!neighbours.is_running(&name), "no report");
        let report = |text: &str| fs::write(server.join("cgroup.events"), text).unwrap();
        report("populated 0\nfrozen 0\n");
        assert!(!neighbours.is_running(&name), "on its way out");
        report("populated 1\nfrozen 0\n");
        assert!(neighbours.is_running(&name));
        assert!(!neighbours.is_running(&"my".parse().unwrap()), "another");
    }

    #[test]
    fn it_finds_the_group_around_its_own() {
        let slice = "/user.slice/user-1000.slice/user@1000.service/sayw.slice";
        let expected = PathBuf::from(format!("/sys/fs/cgroup{slice}"));
        let own = format!("0::{slice}/sayw.link.service\n");
        assert_eq!(around(&own), Some(expected.clone()));
        // Older systems report several kinds of groups.
        let own = format!("12:pids:/user.slice\n1:name=systemd:/a/b\n{own}");
        assert_eq!(around(&own), Some(expected));
        for nothing in ["", "0::/\n", "1:name=systemd:/a/b\n"] {
            assert_eq!(around(nothing), None, "{nothing:?}");
        }
        assert!(Neighbours::new().unwrap().group.is_dir());
    }

    fn options() -> Vec<String> {
        let service = LinkService::new("/usr/bin/sayw".into(), "/my state/sayw".into());
        let options = service.start_options(&["--only-this-device"]);
        let text = |option: OsString| option.into_string().unwrap();
        options.into_iter().map(text).collect()
    }

    #[test]
    fn it_gets_hard_limits_and_no_rights_that_it_does_not_need() {
        let options = options();
        for limit in [
            "--slice=sayw.slice",
            "--expand-environment=no",
            "--property=MemoryMax=134217728",
            "--property=MemorySwapMax=0",
            "--property=OOMPolicy=kill",
            "--property=TasksMax=64",
            "--property=LimitFSIZE=1M",
            "--property=UMask=0077",
            "--property=NoNewPrivileges=yes",
            "--property=RestrictNamespaces=yes",
            "--property=MemoryDenyWriteExecute=yes",
            "--property=RestrictAddressFamilies=AF_INET AF_INET6 AF_NETLINK AF_UNIX",
            "--property=SystemCallArchitectures=native",
        ] {
            assert!(
                options.iter().any(|option| option == limit),
                "{limit}: {options:?}"
            );
        }
    }

    /// See the test with the same name in `unit.rs`.
    #[test]
    fn systemd_starts_nothing_else_in_its_group() {
        let options = options();
        let command = |option: &&String| option.starts_with("--property=Exec");
        assert_eq!(options.iter().find(command), None);
    }

    #[test]
    fn it_comes_back_after_a_crash_but_not_after_an_error_that_it_reports() {
        let options = options();
        for option in [
            "--property=Restart=on-failure",
            "--property=RestartPreventExitStatus=1",
        ] {
            assert!(options.iter().any(|given| given == option), "{option}");
        }
    }

    #[test]
    fn the_command_comes_last() {
        let options = options();
        let end = options.iter().position(|option| option == "--").unwrap();
        let command = ["/usr/bin/sayw", "internal-link", "--only-this-device", "--"];
        assert_eq!(options[end + 1..end + 5], command);
        assert_eq!(options[end + 5..], ["/my state/sayw"]);
    }

    #[test]
    fn each_folder_has_its_own_service() {
        let usual = Path::new("/home/me/.local/state/sayw");
        let name = |folder: &str| service_name(Path::new(folder), Some(usual));
        // The dot keeps it apart from a server, whose name can't contain one.
        assert_eq!(name("/home/me/.local/state/sayw"), "sayw.link");
        let (one, two) = (name("/tmp/one/sayw"), name("/tmp/two/sayw"));
        assert_ne!(one, two);
        for name in [one, two] {
            let suffix = name.strip_prefix("sayw.link-").unwrap();
            assert!(
                suffix.len() == 16 && suffix.chars().all(|c| c.is_ascii_hexdigit()),
                "{name}"
            );
        }
        // It must stay the same, or a running service would no longer be found.
        assert_eq!(name("/a"), "sayw.link-07d66707b49cd92d");
    }
}
