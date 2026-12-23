//! The devices that this one is paired with. The command line and the dashboard both go
//! through here, so neither can forget to cut off a device that was removed.

mod control;
mod service;

use std::{
    env,
    error::Error,
    fmt,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};

use sayw_net::{
    device::{self, Device, DeviceName},
    identity::ThisDevice,
    link::DeviceStatus,
    network::Networks,
    pairing::{Met, PairingError},
    speed::Speed,
};
use sayw_runtime::{
    host::{self, HostError},
    link_service::LinkService,
    store::{Store, StoreError},
};

use self::control::{Part, Request};
pub use self::service::run;

/// How long the service may take for anything except measuring.
const PATIENCE: Duration = Duration::from_secs(10);

/// Measuring takes a few seconds.
const PATIENCE_TO_MEASURE: Duration = Duration::from_secs(40);

/// Tells the service to stay away from all networks.
const ONLY_THIS_DEVICE: &str = "--only-this-device";

/// The paired devices, and the service that keeps them connected.
pub struct Devices {
    folder: PathBuf,
    list: Store<Device>,
    service: LinkService,
    networks: Networks,
}

/// Why something with paired devices didn't work.
#[derive(Debug)]
pub enum DevicesError {
    /// There is no such device.
    Unknown(DeviceName),
    /// It isn't connected now.
    NotConnected(DeviceName),
    /// The devices weren't paired.
    Pairing(PairingError),
    /// It is removed, but this went wrong for the others.
    Removed(DeviceName, Box<Self>),
    /// The service doesn't work.
    Service(String),
    /// Something else went wrong on this device.
    Other(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for DevicesError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown(name) => write!(f, "there is no paired device called {name}"),
            Self::NotConnected(name) => write!(f, "{name} isn't connected right now"),
            Self::Pairing(error) => error.fmt(f),
            Self::Removed(name, error) => write!(f, "{name} is removed, but {error}"),
            Self::Service(reason) => write!(f, "paired devices can't be reached: {reason}"),
            Self::Other(error) => error.fmt(f),
        }
    }
}

impl Error for DevicesError {}

impl From<StoreError> for DevicesError {
    fn from(error: StoreError) -> Self {
        Self::Other(error.into())
    }
}

impl From<HostError> for DevicesError {
    fn from(error: HostError) -> Self {
        Self::Other(error.into())
    }
}

impl From<PairingError> for DevicesError {
    fn from(error: PairingError) -> Self {
        Self::Pairing(error)
    }
}

impl Devices {
    /// Finds this user's paired devices, and creates the place to remember them.
    pub fn open() -> Result<Self, DevicesError> {
        let other = |error: &str| DevicesError::Other(error.into());
        let folder = host::state_folder().ok_or_else(|| other("couldn't find your home folder"))?;
        let program = env::current_exe().map_err(|error| DevicesError::Other(error.into()))?;
        let networks = if env::var_os("SAYW_ONLY_THIS_DEVICE").is_some() {
            Networks::ThisDeviceOnly
        } else {
            Networks::All
        };
        let link = folder.join("link");
        Ok(Self {
            list: Store::open(&link.join("devices"))?,
            service: LinkService::new(program, folder),
            folder: link,
            networks,
        })
    }

    /// This device, as others know it.
    pub fn this_device(&self) -> Result<ThisDevice, DevicesError> {
        Ok(ThisDevice::open(&self.folder)?)
    }

    /// Where other devices may be.
    pub fn networks(&self) -> Networks {
        self.networks
    }

    /// Makes sure that the service runs if there are paired devices. Returns how many
    /// there are.
    pub fn connect(&self) -> Result<usize, DevicesError> {
        // Otherwise two commands could both start it.
        let _lock = self.list.lock()?;
        let paired = self.list.list()?.len();
        if paired > 0 {
            self.start_service()?;
            self.ask(&Request::Hello, PATIENCE)?;
        }
        Ok(paired)
    }

    /// The paired devices, as they are now.
    pub fn all(&self) -> Result<Vec<DeviceStatus>, DevicesError> {
        if self.connect()? == 0 {
            return Ok(Vec::new());
        }
        let parts = self.ask(&Request::Devices, PATIENCE)?;
        let devices = parts.into_iter().filter_map(|part| match part {
            Part::Device(device) => Some(device),
            _ => None,
        });
        Ok(devices.collect())
    }

    /// Remembers a device and connects to it.
    pub fn add(&self, met: Met) -> Result<Device, DevicesError> {
        let device = device::add(&self.list, met.id, &met.name, met.addresses)?;
        let _lock = self.list.lock()?;
        self.follow_list()?;
        Ok(device)
    }

    /// Waits until a device is connected. Returns whether it is.
    pub fn wait_for(&self, device: &DeviceName, patience: Duration) -> Result<bool, DevicesError> {
        let started = Instant::now();
        loop {
            let devices = self.all()?;
            if devices.iter().any(|d| d.name == *device && d.is_connected) {
                return Ok(true);
            }
            if started.elapsed() > patience {
                return Ok(false);
            }
            thread::sleep(Duration::from_millis(100));
        }
    }

    /// Forgets a device and disconnects it at once.
    pub fn remove(&self, name: &DeviceName) -> Result<(), DevicesError> {
        let _lock = self.list.lock()?;
        // One with damaged settings can be removed as well.
        if matches!(self.list.load(name), Ok(None)) {
            return Err(DevicesError::Unknown(name.clone()));
        }
        self.list.remove(name)?;
        self.follow_list()
            .map_err(|error| DevicesError::Removed(name.clone(), error.into()))
    }

    /// Measures the connection to a device. Takes a few seconds.
    pub fn measure(&self, name: &DeviceName) -> Result<Speed, DevicesError> {
        if self.list.load(name)?.is_none() {
            return Err(DevicesError::Unknown(name.clone()));
        }
        // It may have been started only now.
        if !self.wait_for(name, Duration::from_secs(3))? {
            return Err(DevicesError::NotConnected(name.clone()));
        }
        let parts = self.ask(&Request::Measure(name.clone()), PATIENCE_TO_MEASURE)?;
        let speed = parts.into_iter().find_map(|part| match part {
            Part::Speed(speed) => Some(speed),
            _ => None,
        });
        speed.ok_or_else(|| DevicesError::NotConnected(name.clone()))
    }

    /// Makes the service follow the list after a change. The caller holds the lock.
    fn follow_list(&self) -> Result<(), DevicesError> {
        let result = self.list.list().map_err(Into::into).and_then(|devices| {
            if !devices.is_empty() {
                self.start_service()?;
            }
            // Even when nobody is left, because then it tells the last one why.
            if self.service.is_running()? {
                self.ask(&Request::Reload, PATIENCE)?;
            }
            Ok(!devices.is_empty())
        });
        // No connection at all is better than one to a device that was removed.
        if !matches!(result, Ok(true)) {
            self.service.stop()?;
        }
        result.map(drop)
    }

    fn start_service(&self) -> Result<(), DevicesError> {
        let options = match self.networks {
            Networks::All => &[][..],
            Networks::ThisDeviceOnly => &[ONLY_THIS_DEVICE],
        };
        Ok(self.service.start(options)?)
    }

    fn ask(&self, request: &Request, patience: Duration) -> Result<Vec<Part>, DevicesError> {
        let control = self.service.control();
        let control = control.ok_or_else(|| {
            DevicesError::Service("this session has no folder for running programs".to_owned())
        })?;
        let is_running = || self.service.is_running().unwrap_or(false);
        let parts = control::ask(&control, request, patience, is_running).map_err(|error| {
            // If it has stopped, what it said is more useful.
            let reason = (!is_running()).then(|| self.service.last_words());
            DevicesError::Service(reason.flatten().unwrap_or_else(|| error.to_string()))
        })?;
        for part in &parts {
            if let Part::Problem(reason) = part {
                return Err(DevicesError::Service(host::plain(reason)));
            }
        }
        Ok(parts)
    }
}
