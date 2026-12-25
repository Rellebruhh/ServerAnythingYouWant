//! Looks at a Linux device and reports what it can host.
//!
//! The scan only reads files. It changes nothing and needs no special rights.

use std::{
    fmt, fs, io,
    num::NonZero,
    path::{Path, PathBuf},
    thread,
};

use serde::Serialize;

use crate::{
    budget::{DeviceKind, NotEnoughRam, Promised, RamBudget},
    memory::{Memory, MemoryError},
};

const MAX_NAME_CHARS: usize = 80;

/// Whether the system can hold a server to its RAM limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RamLimits {
    /// The kernel stops a server that goes over its limit.
    Enforced,
    /// The kernel supports limits, but they were turned off at startup, as on
    /// some Raspberry Pi systems. A startup setting turns them back on.
    TurnedOffAtStartup,
    /// This kernel or system setup doesn't support them.
    Unsupported,
}

/// What a scan found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    /// The model name, if the device reports one.
    pub name: Option<String>,
    /// What kind of device it is.
    pub kind: DeviceKind,
    /// Processor cores this program can use.
    pub cpu_cores: usize,
    /// RAM, in total and free right now.
    pub memory: Memory,
    /// Free space where servers would be stored.
    pub storage_free_bytes: u64,
    /// Whether RAM limits can be enforced.
    pub ram_limits: RamLimits,
    /// The RAM a server may use, or why there isn't enough.
    pub ram_budget: Result<RamBudget, NotEnoughRam>,
}

impl Device {
    /// Whether a server can safely run here now.
    #[must_use]
    pub fn can_host(&self) -> bool {
        self.ram_budget.is_ok() && self.ram_limits == RamLimits::Enforced
    }
}

/// Why a scan couldn't finish.
#[derive(Debug)]
pub enum ScanError {
    /// A file or folder couldn't be read.
    Read(PathBuf, io::Error),
    /// The RAM figures couldn't be understood.
    Memory(MemoryError),
}

impl fmt::Display for ScanError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(path, error) => write!(f, "couldn't read {}: {error}", path.display()),
            Self::Memory(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ScanError {}

/// Scans the device this program is running on.
///
/// `storage` is the folder where servers would be stored. It must exist.
/// `promised` is the RAM already given to running servers.
///
/// # Errors
///
/// Returns an error if the RAM figures or free space can't be read.
pub fn scan(storage: &Path, promised: Promised) -> Result<Device, ScanError> {
    scan_from(Path::new("/"), storage, promised)
}

/// Scans the system found under `root`, so tests can supply their own.
fn scan_from(root: &Path, storage: &Path, promised: Promised) -> Result<Device, ScanError> {
    let known = Known {
        name: device_name(root),
        kind: device_kind(root),
        ram_limits: ram_limits(root),
    };
    measure(root, known, storage, promised)
}

/// What doesn't change as long as a device is on.
struct Known {
    name: Option<String>,
    kind: DeviceKind,
    ram_limits: RamLimits,
}

fn measure(
    root: &Path,
    known: Known,
    storage: &Path,
    promised: Promised,
) -> Result<Device, ScanError> {
    let meminfo = root.join("proc/meminfo");
    let meminfo = fs::read_to_string(&meminfo).map_err(|error| ScanError::Read(meminfo, error))?;
    let memory = Memory::from_meminfo(&meminfo).map_err(ScanError::Memory)?;
    Ok(Device {
        name: known.name,
        kind: known.kind,
        cpu_cores: thread::available_parallelism().map_or(1, NonZero::get),
        memory,
        storage_free_bytes: free_space(storage)?,
        ram_limits: known.ram_limits,
        ram_budget: RamBudget::new(memory, known.kind, promised),
    })
}

/// What only the app on a phone can find out about it. Android hides it from other programs.
#[derive(Debug, Clone)]
pub struct Phone {
    /// What its user or its maker calls it.
    pub name: String,
    /// Whether programs can hold themselves to a RAM limit.
    pub has_ram_limits: bool,
}

/// The same as [`scan`] for a phone, given what the app has found out.
///
/// # Errors
///
/// Returns an error if the RAM figures or free space can't be read.
pub fn scan_phone(phone: &Phone, storage: &Path, promised: Promised) -> Result<Device, ScanError> {
    scan_phone_from(Path::new("/"), phone, storage, promised)
}

fn scan_phone_from(
    root: &Path,
    phone: &Phone,
    storage: &Path,
    promised: Promised,
) -> Result<Device, ScanError> {
    let name = clean_name(&phone.name);
    // Android would refuse to say these things, and note each attempt.
    let known = Known {
        name: (!name.is_empty()).then_some(name),
        kind: DeviceKind::Phone,
        ram_limits: if phone.has_ram_limits {
            RamLimits::Enforced
        } else {
            RamLimits::Unsupported
        },
    };
    measure(root, known, storage, promised)
}

/// Boards describe themselves in the device tree, and PCs in their firmware.
fn device_name(root: &Path) -> Option<String> {
    ["proc/device-tree/model", "sys/class/dmi/id/product_name"]
        .into_iter()
        .filter_map(|path| fs::read(root.join(path)).ok())
        .map(|name| clean_name(&String::from_utf8_lossy(&name)))
        .find(|name| !name.is_empty())
}

/// Removes control characters, which could otherwise change what a terminal
/// shows, and keeps the name to a sensible length.
fn clean_name(name: &str) -> String {
    let printable: String = name.chars().filter(|c| !c.is_control()).collect();
    printable.trim().chars().take(MAX_NAME_CHARS).collect()
}

fn device_kind(root: &Path) -> DeviceKind {
    let Ok(outputs) = fs::read_dir(root.join("sys/class/drm")) else {
        return DeviceKind::Headless;
    };
    let screen_connected = outputs
        .flatten()
        .filter_map(|output| fs::read_to_string(output.path().join("status")).ok())
        .any(|status| status.trim() == "connected");
    if screen_connected {
        DeviceKind::Desktop
    } else {
        DeviceKind::Headless
    }
}

fn ram_limits(root: &Path) -> RamLimits {
    let Ok(controllers) = fs::read_to_string(root.join("sys/fs/cgroup/cgroup.controllers")) else {
        return RamLimits::Unsupported;
    };
    if controllers.split_whitespace().any(|name| name == "memory") {
        return RamLimits::Enforced;
    }
    let turned_off = fs::read_to_string(root.join("proc/cmdline")).is_ok_and(|options| {
        options
            .split_whitespace()
            .filter_map(|option| option.strip_prefix("cgroup_disable="))
            .any(|names| names.split(',').any(|name| name == "memory"))
    });
    if turned_off {
        RamLimits::TurnedOffAtStartup
    } else {
        RamLimits::Unsupported
    }
}

fn free_space(folder: &Path) -> Result<u64, ScanError> {
    let stats = rustix::fs::statvfs(folder)
        .map_err(|error| ScanError::Read(folder.to_path_buf(), error.into()))?;
    Ok(stats.f_bavail.saturating_mul(stats.f_frsize))
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::TempDir;

    use super::*;
    use crate::{MIB, budget::LimitedBy};

    /// A folder laid out like the parts of a Linux system that a scan reads.
    struct FakeDevice(TempDir);

    impl FakeDevice {
        /// A healthy 2 GB board with no screen.
        fn board() -> Self {
            Self(tempfile::tempdir().unwrap())
                .with(
                    "proc/meminfo",
                    "MemTotal: 2097152 kB\nMemAvailable: 1843200 kB\n",
                )
                .with("proc/cmdline", "console=tty1 root=/dev/mmcblk0p2\n")
                .with(
                    "sys/fs/cgroup/cgroup.controllers",
                    "cpuset cpu io memory pids\n",
                )
                .with("sys/class/drm/card0-DP-1/status", "disconnected\n")
                .with("proc/device-tree/model", "Example Board Rev 1\0")
        }

        fn with(self, path: &str, contents: &str) -> Self {
            let path = self.0.path().join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, contents).unwrap();
            self
        }

        fn without(self, path: &str) -> Self {
            fs::remove_file(self.0.path().join(path)).unwrap();
            self
        }

        fn scan(&self) -> Result<Device, ScanError> {
            scan_from(self.0.path(), self.0.path(), Promised::default())
        }
    }

    #[test]
    fn a_healthy_board_can_host() {
        let device = FakeDevice::board().scan().unwrap();
        assert_eq!(device.name.as_deref(), Some("Example Board Rev 1"));
        assert_eq!(device.kind, DeviceKind::Headless);
        assert_eq!(device.memory.total_bytes, 2048 * MIB);
        assert_eq!(device.ram_limits, RamLimits::Enforced);
        assert_eq!(device.ram_budget.unwrap().max_bytes, 1408 * MIB);
        assert!(device.cpu_cores >= 1);
        assert!(device.storage_free_bytes > 0);
        assert!(device.can_host());
    }

    #[test]
    fn a_connected_screen_makes_it_a_desktop() {
        let device = FakeDevice::board()
            .with("sys/class/drm/card0-eDP-1/status", "connected\n")
            .scan()
            .unwrap();
        assert_eq!(device.kind, DeviceKind::Desktop);
    }

    #[test]
    fn a_device_without_graphics_is_headless() {
        let device = FakeDevice::board()
            .without("sys/class/drm/card0-DP-1/status")
            .scan()
            .unwrap();
        assert_eq!(device.kind, DeviceKind::Headless);
    }

    #[test]
    fn refuses_to_host_when_a_pi_has_ram_limits_turned_off() {
        let device = FakeDevice::board()
            .with("sys/fs/cgroup/cgroup.controllers", "cpuset cpu io pids\n")
            .with("proc/cmdline", "cgroup_disable=memory console=tty1\n")
            .scan()
            .unwrap();
        assert_eq!(device.ram_limits, RamLimits::TurnedOffAtStartup);
        assert!(
            device.ram_budget.is_ok(),
            "there is enough RAM, but no way to limit it"
        );
        assert!(!device.can_host());
    }

    #[test]
    fn refuses_to_host_when_the_system_has_no_ram_limits() {
        let device = FakeDevice::board()
            .without("sys/fs/cgroup/cgroup.controllers")
            .scan()
            .unwrap();
        assert_eq!(device.ram_limits, RamLimits::Unsupported);
        assert!(!device.can_host());
    }

    #[test]
    fn refuses_to_host_when_ram_is_short() {
        let device = FakeDevice::board()
            .with(
                "proc/meminfo",
                "MemTotal: 2097152 kB\nMemAvailable: 204800 kB\n",
            )
            .scan()
            .unwrap();
        assert_eq!(
            device.ram_budget,
            Err(NotEnoughRam {
                because: LimitedBy::RamInUse
            })
        );
        assert!(!device.can_host());
    }

    #[test]
    fn a_pc_gets_its_name_from_the_firmware() {
        let device = FakeDevice::board()
            .without("proc/device-tree/model")
            .with("sys/class/dmi/id/product_name", "Example Laptop 14\n")
            .scan()
            .unwrap();
        assert_eq!(device.name.as_deref(), Some("Example Laptop 14"));
    }

    #[test]
    fn device_names_cannot_send_commands_to_the_terminal() {
        let device = FakeDevice::board()
            .with("proc/device-tree/model", "Bad\u{1b}[2J\u{7}Board\n\0")
            .scan()
            .unwrap();
        assert_eq!(device.name.as_deref(), Some("Bad[2JBoard"));

        let long = FakeDevice::board().with("proc/device-tree/model", &"x".repeat(5000));
        assert_eq!(long.scan().unwrap().name.unwrap().len(), 80);

        let blank = FakeDevice::board().with("proc/device-tree/model", " \0");
        assert_eq!(blank.scan().unwrap().name, None);
    }

    #[test]
    fn unreadable_ram_figures_are_an_error_that_names_the_file() {
        let error = FakeDevice::board()
            .without("proc/meminfo")
            .scan()
            .unwrap_err();
        assert!(error.to_string().contains("proc/meminfo"), "{error}");

        let error = FakeDevice::board()
            .with("proc/meminfo", "")
            .scan()
            .unwrap_err();
        assert_eq!(error.to_string(), "MemTotal is missing from /proc/meminfo");
    }

    #[test]
    fn a_phone_is_what_its_app_says() {
        // Android hides everything else from an app.
        let phone = FakeDevice::board()
            .without("proc/device-tree/model")
            .without("sys/fs/cgroup/cgroup.controllers")
            .without("sys/class/drm/card0-DP-1/status")
            .without("proc/cmdline");
        let scan = |name: &str, has_ram_limits| {
            let facts = Phone {
                name: name.to_owned(),
                has_ram_limits,
            };
            scan_phone_from(phone.0.path(), &facts, phone.0.path(), Promised::default()).unwrap()
        };
        let device = scan("My \u{1b}[2Jphone\n", true);
        assert_eq!(device.name.as_deref(), Some("My [2Jphone"));
        assert_eq!(device.kind, DeviceKind::Phone);
        assert_eq!(device.memory.total_bytes, 2048 * MIB);
        assert_eq!(device.ram_budget.unwrap().max_bytes, 896 * MIB);
        assert!(device.storage_free_bytes > 0);
        assert!(device.can_host());

        let device = scan(" ", false);
        assert_eq!(device.name, None);
        assert_eq!(device.ram_limits, RamLimits::Unsupported);
        assert!(!device.can_host());
    }

    #[test]
    fn scans_the_real_device_running_this_test() {
        let device = scan(&std::env::temp_dir(), Promised::default()).unwrap();
        assert!(device.memory.total_bytes > 0);
        assert!(device.cpu_cores >= 1);
    }
}
