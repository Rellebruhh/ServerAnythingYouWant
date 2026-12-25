//! Runs the parts of this program that work in the background.

use std::{
    ffi::OsString,
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::Arc,
};

use crate::{
    host::{self, HostError},
    phone::{self, Phone},
    runner::{Runner, systemd_run},
    server::Server,
    unit::{self, SLICE, State},
};

/// What a part does, and what it may use for that.
#[derive(Debug)]
struct Role {
    /// The start of its service's name. The dot keeps it apart from servers, whose names
    /// can't contain one.
    name: &'static str,
    description: &'static str,
    command: &'static str,
    log: &'static str,
    ram_bytes: u64,
    options: &'static [&'static str],
    /// Variables that it takes over from the command that starts it. Only tests set them.
    variables: &'static [&'static str],
}

/// The RAM for what keeps paired devices connected. It is enough for hundreds of transfers at
/// once.
pub(crate) const LINK_BYTES: u64 = 128 << 20;

/// Keeps paired devices connected. It only talks to devices and to servers. Once it has
/// started, it gives up more rights by itself: see [`crate::lockdown::keep_only`].
const LINK: Role = Role {
    name: "sayw.link",
    description: "Connection to paired devices (ServerAnythingYouWant)",
    command: "internal-link",
    log: "errors.log",
    ram_bytes: LINK_BYTES,
    options: &[
        "--property=TimeoutStopSec=5",
        "--property=TasksMax=64",
        // Each visitor needs a connection of its own.
        "--property=LimitNOFILE=4096",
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
    ],
    variables: &[],
};

/// Carries out the orders of devices that may manage this one. It starts and stops servers
/// like the user's own commands, so it needs the same rights. It has no connection to the
/// network itself, and runs only while there is such a device.
const ORDERS: Role = Role {
    name: "sayw.orders",
    description: "Orders of paired devices (ServerAnythingYouWant)",
    command: "internal-orders",
    log: "orders-errors.log",
    // Podman needs most of it, to download an image.
    ram_bytes: 512 << 20,
    options: &[
        // Making a server private again may take this long.
        "--property=TimeoutStopSec=30",
        "--property=TasksMax=256",
    ],
    variables: &["SAYW_TAILSCALE_IMAGE"],
};

/// One of these parts, for one user or for one test.
#[derive(Debug, Clone)]
pub struct Service {
    role: &'static Role,
    program: PathBuf,
    folder: PathBuf,
    name: String,
    runner: Runner,
}

impl Service {
    /// What keeps paired devices connected. `program` is this program, which systemd runs
    /// again. `folder` holds everything that is saved for the user.
    #[must_use]
    pub fn link(program: PathBuf, folder: PathBuf) -> Self {
        Self::new(&LINK, program, folder)
    }

    /// What carries out the orders of devices that may manage this one.
    #[must_use]
    pub fn orders(program: PathBuf, folder: PathBuf) -> Self {
        Self::new(&ORDERS, program, folder)
    }

    fn new(role: &'static Role, program: PathBuf, folder: PathBuf) -> Self {
        let usual = std::env::home_dir().map(|home| home.join(".local/state/sayw"));
        let name = service_name(role.name, &folder, usual.as_deref());
        Self {
            role,
            program,
            folder,
            name,
            runner: Runner::Systemd,
        }
    }

    /// The same for a phone, where this program looks after it by itself.
    #[must_use]
    pub fn on_phone(self, phone: Arc<Phone>) -> Self {
        Self {
            runner: Runner::Phone(phone),
            ..self
        }
    }

    /// Its name for systemd.
    #[must_use]
    pub fn unit(&self) -> String {
        format!("{}.service", self.name)
    }

    fn log(&self) -> PathBuf {
        self.folder.join("link").join(self.role.log)
    }

    /// Where the running program can be reached, if it listens for others. Only this user
    /// can open it.
    ///
    /// `None` if this session has no place for such files.
    #[must_use]
    pub fn control(&self) -> Option<PathBuf> {
        if let Runner::Phone(phone) = &self.runner {
            return Some(phone.control());
        }
        let folder = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
        Some(folder.join(&self.name).join("control"))
    }

    /// Starts the program unless it is running already. A newer version of it takes over
    /// from an older one. `options` are for the program.
    ///
    /// # Errors
    ///
    /// Returns an error if it can't be started.
    pub fn start(&self, options: &[&str]) -> Result<(), HostError> {
        let status = self.runner.status(&self.unit())?;
        if status.state == State::Running {
            if !host::runs_old_program(&status) {
                return Ok(());
            }
            self.stop()?;
        }
        // An earlier failure would block the name.
        self.runner.clear(&[&self.unit()]);
        fs::remove_file(self.log()).ok();
        match &self.runner {
            Runner::Systemd => systemd_run(self.start_options(options), None),
            Runner::Phone(phone) => {
                phone.start_link(&self.unit(), options, &self.folder, &self.log())
            }
        }
    }

    /// Stops the program, and clears what is left of an earlier failure.
    ///
    /// # Errors
    ///
    /// Returns an error if it can't be stopped.
    pub fn stop(&self) -> Result<(), HostError> {
        self.runner.stop(&self.unit())?;
        self.runner.clear(&[&self.unit()]);
        Ok(())
    }

    /// Whether the program is running, or about to run again after a crash.
    ///
    /// # Errors
    ///
    /// Returns an error if systemd can't be asked.
    pub fn is_running(&self) -> Result<bool, HostError> {
        Ok(self.runner.status(&self.unit())?.state == State::Running)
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
            format!("--description={}", self.role.description).into(),
            format!("--property=MemoryMax={}", self.role.ram_bytes).into(),
            "--property=MemorySwapMax=0".into(),
            "--property=OOMPolicy=kill".into(),
            "--property=Restart=on-failure".into(),
            "--property=RestartSec=1".into(),
            // An error that the program reports would only repeat itself.
            "--property=RestartPreventExitStatus=1".into(),
            format!("--property=RuntimeDirectory={}", self.name).into(),
            "--property=RuntimeDirectoryMode=0700".into(),
            "--property=UMask=0077".into(),
            errors_to,
        ];
        all.extend(self.role.options.iter().map(OsString::from));
        let is_set = |name: &&&str| std::env::var_os(name).is_some();
        let variables = self.role.variables.iter().filter(is_set);
        all.extend(variables.map(|name| format!("--setenv={name}").into()));
        all.extend([
            "--".into(),
            self.program.clone().into(),
            self.role.command.into(),
        ]);
        all.extend(options.iter().map(OsString::from));
        all.extend(["--".into(), self.folder.clone().into()]);
        all
    }
}

/// A folder other than the usual one gets a service of its own.
fn service_name(name: &str, folder: &Path, usual: Option<&Path>) -> String {
    if Some(folder) == usual {
        return name.to_owned();
    }
    // FNV-1a. The path itself could be too long for a name.
    let hash = folder
        .as_os_str()
        .as_bytes()
        .iter()
        .fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
            (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3)
        });
    format!("{name}-{hash:016x}")
}

/// The servers that run beside this program. It has no right to ask what runs them, so it
/// looks at what they leave in the file system.
#[derive(Debug)]
pub enum Neighbours {
    /// They are services of systemd. This is the folder of the group that holds this program
    /// and them, as the kernel reports it.
    InGroup(PathBuf),
    /// They let visitors in at files in this folder, on a phone.
    WithDoors(PathBuf),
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
        Ok(Self::InGroup(group))
    }

    /// Whether a server is running now.
    #[must_use]
    pub fn is_running(&self, server: &Server) -> bool {
        match self {
            Self::InGroup(group) => is_populated(&group.join(unit::service_name(&server.name))),
            Self::WithDoors(doors) => phone::door(doors, server.port).exists(),
        }
    }
}

/// Whether there is a program in this group.
fn is_populated(group: &Path) -> bool {
    fs::read_to_string(group.join("cgroup.events"))
        .is_ok_and(|events| events.lines().any(|line| line == "populated 1"))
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
    use crate::server::Workload;

    /// A website with this name and port.
    fn website(name: &str, port: u16) -> Server {
        Server {
            name: name.parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/srv/site"),
            },
            ram_bytes: 128 << 20,
            port,
            on: true,
            public: None,
        }
    }

    #[test]
    fn it_knows_which_servers_are_running() {
        let group = tempfile::tempdir().unwrap();
        let neighbours = Neighbours::InGroup(group.path().to_path_buf());
        let site = website("my-site", 8300);
        assert!(!neighbours.is_running(&site), "never started");

        let server = group.path().join("sayw-my-site.service");
        fs::create_dir(&server).unwrap();
        assert!(!neighbours.is_running(&site), "no report");
        let report = |text: &str| fs::write(server.join("cgroup.events"), text).unwrap();
        report("populated 0\nfrozen 0\n");
        assert!(!neighbours.is_running(&site), "on its way out");
        report("populated 1\nfrozen 0\n");
        assert!(neighbours.is_running(&site));
        assert!(!neighbours.is_running(&website("my", 8300)), "another");
    }

    #[test]
    fn a_server_on_a_phone_is_running_as_long_as_it_has_a_door() {
        let doors = tempfile::tempdir().unwrap();
        let neighbours = Neighbours::WithDoors(doors.path().to_path_buf());
        assert!(!neighbours.is_running(&website("my-site", 8300)));
        fs::write(doors.path().join("8300"), "").unwrap();
        assert!(neighbours.is_running(&website("my-site", 8300)));
        assert!(!neighbours.is_running(&website("other", 8301)));
    }

    #[test]
    #[cfg_attr(target_os = "android", ignore = "it doesn't let apps know their group")]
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
        let Neighbours::InGroup(group) = Neighbours::new().unwrap() else {
            panic!("this isn't a phone");
        };
        assert!(group.is_dir());
    }

    fn options_of(new: impl Fn(PathBuf, PathBuf) -> Service, options: &[&str]) -> Vec<String> {
        let service = new("/usr/bin/sayw".into(), "/my state/sayw".into());
        let text = |option: OsString| option.into_string().unwrap();
        let options = service.start_options(options);
        options.into_iter().map(text).collect()
    }

    fn link() -> Vec<String> {
        options_of(Service::link, &["--only-this-device"])
    }

    fn orders() -> Vec<String> {
        options_of(Service::orders, &[])
    }

    #[test]
    fn the_link_gets_hard_limits_and_no_rights_that_it_does_not_need() {
        let options = link();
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

    #[test]
    fn orders_get_hard_limits_too() {
        let options = orders();
        for limit in [
            "--slice=sayw.slice",
            "--expand-environment=no",
            "--property=MemoryMax=536870912",
            "--property=MemorySwapMax=0",
            "--property=OOMPolicy=kill",
            "--property=TasksMax=256",
            "--property=UMask=0077",
            "--property=RuntimeDirectoryMode=0700",
        ] {
            assert!(options.iter().any(|option| option == limit), "{limit}");
        }
    }

    /// See the test with the same name in `unit.rs`.
    #[test]
    fn systemd_starts_nothing_else_in_their_groups() {
        for options in [link(), orders()] {
            let command = |option: &&String| option.starts_with("--property=Exec");
            assert_eq!(options.iter().find(command), None);
        }
    }

    #[test]
    fn they_come_back_after_a_crash_but_not_after_an_error_that_they_report() {
        for options in [link(), orders()] {
            for option in [
                "--property=Restart=on-failure",
                "--property=RestartPreventExitStatus=1",
            ] {
                assert!(options.iter().any(|given| given == option), "{option}");
            }
        }
    }

    #[test]
    fn the_command_comes_last() {
        let command = |options: Vec<String>| {
            let start = options.iter().position(|option| option == "--").unwrap();
            options[start + 1..].join(" ")
        };
        let expected = "/usr/bin/sayw internal-link --only-this-device -- /my state/sayw";
        assert_eq!(command(link()), expected);
        let expected = "/usr/bin/sayw internal-orders -- /my state/sayw";
        assert_eq!(command(orders()), expected);
    }

    #[test]
    fn each_folder_has_its_own_service() {
        let usual = Path::new("/home/me/.local/state/sayw");
        let name = |folder: &str| service_name("sayw.link", Path::new(folder), Some(usual));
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
