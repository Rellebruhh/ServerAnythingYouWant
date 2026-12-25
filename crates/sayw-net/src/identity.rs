//! What other devices know this one by. Its key is made here, and never leaves it.

use std::{
    fmt, fs, io,
    net::{Ipv4Addr, UdpSocket},
    path::Path,
};

use data_encoding::HEXLOWER;
use iroh::{EndpointId, SecretKey};
use sayw_core::{files, secret};
use sayw_runtime::store::StoreError;
use serde::{Deserialize, Serialize, de::Error};

use crate::{device::DeviceName, network::PORTS};

/// This device, as paired devices know it.
#[derive(Debug, Clone)]
pub struct ThisDevice {
    identity: Identity,
    settings: Settings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    name: DeviceName,
    port: u16,
}

impl ThisDevice {
    /// Reads who this device is from this folder. The first time, it makes a key, takes
    /// the name of the computer and picks a port.
    ///
    /// # Errors
    ///
    /// Returns an error if something can't be read or written, or is damaged.
    pub fn open(folder: &Path) -> Result<Self, StoreError> {
        let computer = || fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        Self::open_named(folder, computer)
    }

    /// The same for a phone, which doesn't tell programs its name. The first time, `name` says
    /// what it is called from then on.
    ///
    /// # Errors
    ///
    /// See [`Self::open`].
    pub fn open_named(folder: &Path, name: impl FnOnce() -> String) -> Result<Self, StoreError> {
        let identity = Identity::open(folder)?;
        let path = folder.join("settings.json");
        let failed = |error| StoreError::Files(path.clone(), error);
        let _lock = files::lock(folder).map_err(failed)?;
        let settings = match fs::read(&path) {
            Ok(text) => serde_json::from_slice(&text)
                .map_err(|error| StoreError::Damaged(path.clone(), error))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let settings = Settings::new(&name()).map_err(failed)?;
                settings.save(&path).map_err(failed)?;
                settings
            }
            Err(error) => return Err(failed(error)),
        };
        Ok(Self { identity, settings })
    }

    /// A device with this name, which paired devices reach on this port.
    #[must_use]
    pub fn new(identity: Identity, name: DeviceName, port: u16) -> Self {
        Self {
            identity,
            settings: Settings { name, port },
        }
    }

    /// The public key that others know this device by.
    #[must_use]
    pub fn id(&self) -> EndpointId {
        self.identity.id()
    }

    /// What this device calls itself.
    #[must_use]
    pub fn name(&self) -> &DeviceName {
        &self.settings.name
    }

    /// The port where paired devices reach it, unless another program has taken it.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.settings.port
    }

    pub(crate) fn identity(&self) -> &Identity {
        &self.identity
    }
}

impl Settings {
    fn new(name: &str) -> io::Result<Self> {
        let is_free = |port: &u16| UdpSocket::bind((Ipv4Addr::UNSPECIFIED, *port)).is_ok();
        let port = PORTS.into_iter().find(is_free);
        Ok(Self {
            name: DeviceName::from_text(name),
            port: port.ok_or_else(|| io::Error::other("no port is free for paired devices"))?,
        })
    }

    fn save(&self, path: &Path) -> io::Result<()> {
        files::replace(path, &serde_json::to_vec_pretty(self)?)
    }
}

/// Proves to paired devices that this is the device they know.
#[derive(Clone)]
pub struct Identity {
    key: SecretKey,
}

impl Identity {
    /// Opens the key in this folder, or makes one if there is none.
    ///
    /// # Errors
    ///
    /// Returns an error if the key can't be read or written, or is damaged. A damaged
    /// key isn't replaced, because no paired device would know the new one.
    pub fn open(folder: &Path) -> Result<Self, StoreError> {
        let path = folder.join("key");
        match read_or_create(folder, &path) {
            Ok(Some(key)) => Ok(Self { key }),
            Ok(None) => {
                let error = serde_json::Error::custom("it doesn't hold a key");
                Err(StoreError::Damaged(path, error))
            }
            Err(error) => Err(StoreError::Files(path, error)),
        }
    }

    /// The public half, which other devices know this one by.
    #[must_use]
    pub fn id(&self) -> EndpointId {
        self.key.public()
    }

    /// The secret half.
    pub(crate) fn key(&self) -> SecretKey {
        self.key.clone()
    }
}

/// The key in this file, or `None` if the file holds something else.
fn read_or_create(folder: &Path, path: &Path) -> io::Result<Option<SecretKey>> {
    files::private_folder(folder)?;
    // Otherwise two programs could each make a key, and one would be lost.
    let _lock = files::lock(folder)?;
    match fs::read(path) {
        Ok(text) => {
            let bytes = HEXLOWER.decode(text.trim_ascii()).ok();
            let bytes = bytes.and_then(|bytes| <[u8; 32]>::try_from(bytes).ok());
            Ok(bytes.map(SecretKey::from))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let bytes = secret::random()?;
            files::replace(path, HEXLOWER.encode(&bytes).as_bytes())?;
            Ok(Some(SecretKey::from(bytes)))
        }
        Err(error) => Err(error),
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Identity({})", self.id())
    }
}

#[cfg(test)]
mod tests {
    use std::{fs, os::unix::fs::PermissionsExt};

    use super::*;

    #[test]
    fn a_device_keeps_its_key() {
        let folder = tempfile::tempdir().unwrap();
        let folder = folder.path().join("link");
        let first = Identity::open(&folder).unwrap();
        assert_eq!(Identity::open(&folder).unwrap().id(), first.id());

        let other = tempfile::tempdir().unwrap();
        assert_ne!(Identity::open(other.path()).unwrap().id(), first.id());
    }

    #[test]
    fn a_phone_gets_its_name_once() {
        let folder = tempfile::tempdir().unwrap();
        let name = |device: ThisDevice| device.name().to_string();
        let first = ThisDevice::open_named(folder.path(), || "Juno's Pixel 8".to_owned());
        assert_eq!(name(first.unwrap()), "juno-s-pixel-8");
        let later = ThisDevice::open_named(folder.path(), || panic!("it has a name"));
        assert_eq!(name(later.unwrap()), "juno-s-pixel-8");
        // The program that connects devices opens it like this.
        assert_eq!(
            name(ThisDevice::open(folder.path()).unwrap()),
            "juno-s-pixel-8"
        );
    }

    #[test]
    fn only_the_owner_can_read_the_key() {
        let folder = tempfile::tempdir().unwrap();
        Identity::open(folder.path()).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(folder.path()), 0o700);
        assert_eq!(mode(&folder.path().join("key")), 0o600);
    }

    #[test]
    fn a_damaged_key_is_an_error_and_is_not_replaced() {
        let folder = tempfile::tempdir().unwrap();
        Identity::open(folder.path()).unwrap();
        let file = folder.path().join("key");
        let good = fs::read_to_string(&file).unwrap();
        for bad in [
            "",
            "0123",
            &good[..40],
            &good.replacen(char::is_alphanumeric, "?", 1),
        ] {
            fs::write(&file, bad).unwrap();
            let error = Identity::open(folder.path()).unwrap_err();
            assert!(matches!(error, StoreError::Damaged(..)), "{error}");
            assert_eq!(fs::read_to_string(&file).unwrap(), bad);
        }
    }

    #[test]
    fn a_device_keeps_its_name_and_port() {
        let folder = tempfile::tempdir().unwrap();
        let first = ThisDevice::open(folder.path()).unwrap();
        assert!(PORTS.contains(&first.port()));
        // An app on a phone can't read it.
        let computer = fs::read_to_string("/proc/sys/kernel/hostname").unwrap_or_default();
        assert_eq!(*first.name(), DeviceName::from_text(&computer));

        let again = ThisDevice::open(folder.path()).unwrap();
        assert_eq!((again.id(), &again.settings), (first.id(), &first.settings));
    }

    #[test]
    fn a_new_device_picks_a_port_that_is_free() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let one = ThisDevice::open(one.path()).unwrap();
        let _in_use = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, one.port())).unwrap();
        let two = ThisDevice::open(two.path()).unwrap();
        assert_ne!(one.port(), two.port());
    }

    #[test]
    fn damaged_settings_are_an_error() {
        let folder = tempfile::tempdir().unwrap();
        ThisDevice::open(folder.path()).unwrap();
        let file = folder.path().join("settings.json");
        for bad in ["", "{}", r#"{"name": "../x", "port": 8700}"#] {
            fs::write(&file, bad).unwrap();
            let error = ThisDevice::open(folder.path()).unwrap_err();
            assert!(matches!(error, StoreError::Damaged(..)), "{error}");
        }
    }

    #[test]
    fn printing_an_identity_shows_only_the_public_half() {
        let folder = tempfile::tempdir().unwrap();
        let identity = Identity::open(folder.path()).unwrap();
        let printed = format!("{identity:?}");
        let secret = fs::read_to_string(folder.path().join("key")).unwrap();
        assert!(printed.contains(&identity.id().to_string()), "{printed}");
        assert!(!printed.contains(secret.trim()));
        assert!(!printed.contains(&format!("{:?}", identity.key.to_bytes())));
    }
}
