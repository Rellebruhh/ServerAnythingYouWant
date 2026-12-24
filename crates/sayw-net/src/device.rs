//! The devices that this one is paired with.

use std::{fmt, net::SocketAddr, str::FromStr};

use iroh::EndpointId;
use sayw_runtime::{
    server::{ServerName, is_plain},
    store::{Saved, Store, StoreError},
};
use serde::{Deserialize, Serialize};

/// A device's name. It becomes part of web addresses, so only lowercase letters,
/// digits and single dashes inside the name are allowed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct DeviceName(String);

/// The name isn't allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidDeviceName;

/// A paired device. Whoever holds the key of `id` may open this device's servers, and may
/// manage them too if the user has said so.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    /// What this device calls it.
    pub name: DeviceName,
    /// Its public key, which nobody else can pretend to have.
    pub id: EndpointId,
    /// Where it was when it was paired.
    pub addresses: Vec<SocketAddr>,
    /// Whether it may manage the servers of this device.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub manages: bool,
}

impl DeviceName {
    /// The longest name allowed. With a server's name it still fits in one part of a
    /// web address, which is 63 characters.
    pub const MAX_CHARS: usize = 28;

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The closest allowed name to any text, such as `juan-s-laptop` for
    /// `Juan's Laptop`.
    #[must_use]
    pub fn from_text(text: &str) -> Self {
        let words = text.split(|c: char| !c.is_ascii_alphanumeric());
        let words: Vec<_> = words.filter(|word| !word.is_empty()).collect();
        let name = shorten(&words.join("-").to_ascii_lowercase(), Self::MAX_CHARS);
        name.parse().unwrap_or_else(|_| Self("device".to_owned()))
    }

    /// The same name with a number, such as `laptop-2`.
    fn numbered(&self, number: usize) -> Self {
        let number = format!("-{number}");
        let room = Self::MAX_CHARS.saturating_sub(number.len());
        Self(format!("{}{number}", shorten(&self.0, room)))
    }

    /// Where this device finds a server of the other one, without `http://`.
    ///
    /// Both names form one part of the address. With a dot between them, browsers
    /// would treat all servers of a device as one website and share logins.
    #[must_use]
    pub fn address(&self, server: &ServerName, port: u16) -> String {
        format!("{self}--{server}.localhost:{port}")
    }
}

/// At most this many characters, without a dash at the end.
fn shorten(name: &str, chars: usize) -> String {
    let name: String = name.chars().take(chars).collect();
    name.trim_end_matches('-').to_owned()
}

impl TryFrom<String> for DeviceName {
    type Error = InvalidDeviceName;

    fn try_from(name: String) -> Result<Self, InvalidDeviceName> {
        // Browsers decode names that start with `xn--` into other letters.
        if name.len() <= Self::MAX_CHARS && is_plain(&name) && name != "xn" {
            Ok(Self(name))
        } else {
            Err(InvalidDeviceName)
        }
    }
}

impl From<DeviceName> for String {
    fn from(name: DeviceName) -> Self {
        name.0
    }
}

impl FromStr for DeviceName {
    type Err = InvalidDeviceName;

    fn from_str(name: &str) -> Result<Self, InvalidDeviceName> {
        name.to_owned().try_into()
    }
}

impl fmt::Display for DeviceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for InvalidDeviceName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("use 1 to 28 lowercase letters, digits or dashes, such as my-laptop")
    }
}

impl std::error::Error for InvalidDeviceName {}

impl Saved for Device {
    type Name = DeviceName;

    fn name(&self) -> &DeviceName {
        &self.name
    }
}

/// Remembers a device under the name it gave itself, or under a similar one if that
/// is taken. A device that was paired before keeps the name and the rights it has here.
///
/// # Errors
///
/// Returns an error if the saved devices can't be read or written.
pub fn add(
    store: &Store<Device>,
    id: EndpointId,
    wanted: &DeviceName,
    addresses: Vec<SocketAddr>,
) -> Result<Device, StoreError> {
    let _lock = store.lock()?;
    let known = store.list()?;
    let same = known.iter().find(|device| device.id == id);
    let name = if let Some(same) = same {
        same.name.clone()
    } else {
        let mut name = wanted.clone();
        let mut number: usize = 1;
        while known.iter().any(|device| device.name == name) {
            number = number.saturating_add(1);
            name = wanted.numbered(number);
        }
        name
    };
    let device = Device {
        name,
        id,
        addresses,
        manages: same.is_some_and(|same| same.manages),
    };
    store.save(&device)?;
    Ok(device)
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    fn name(text: &str) -> DeviceName {
        text.parse().unwrap()
    }

    #[test]
    fn names_are_safe_to_use_in_web_addresses() {
        for allowed in ["a", "my-laptop", "pi4", "2048", &"x".repeat(28)] {
            assert_eq!(name(allowed).as_str(), allowed);
        }
        let too_long = "x".repeat(29);
        for refused in [
            "", "-a", "a-", "a--b", "Laptop", "a b", "a.b", "a/b", "é", "a\n", &too_long, "xn",
        ] {
            assert!(refused.parse::<DeviceName>().is_err(), "{refused:?}");
        }
    }

    #[test]
    fn any_text_gives_an_allowed_name() {
        for (text, expected) in [
            ("ubuntu", "ubuntu"),
            ("Juan's Laptop", "juan-s-laptop"),
            ("  --Pi__4--  ", "pi-4"),
            ("Büro-PC", "b-ro-pc"),
            ("", "device"),
            ("???", "device"),
            ("xn", "device"),
            (
                "raspberry-pi-in-the-living-room",
                "raspberry-pi-in-the-living-r",
            ),
            (
                "raspberry-pi-in-the-kitchen-cupboard",
                "raspberry-pi-in-the-kitchen",
            ),
        ] {
            let found = DeviceName::from_text(text);
            assert_eq!(found.as_str(), expected);
            assert_eq!(found.as_str().parse(), Ok(found.clone()));
        }
    }

    #[test]
    fn a_number_fits_even_after_the_longest_name() {
        assert_eq!(name("laptop").numbered(2).as_str(), "laptop-2");
        let long = name(&format!("{}-yz", "x".repeat(25))).numbered(12);
        assert_eq!(long.as_str(), format!("{}-12", "x".repeat(25)));
        assert_eq!(long.as_str().parse(), Ok(long.clone()));
    }

    #[test]
    fn every_remote_server_has_an_address_of_its_own() {
        let server: ServerName = "my-site".parse().unwrap();
        let address = name("laptop").address(&server, 8500);
        assert_eq!(address, "laptop--my-site.localhost:8500");
        // The longest names still fit in one part of an address.
        let server: ServerName = "y".repeat(ServerName::MAX_CHARS).parse().unwrap();
        let address = name(&"x".repeat(DeviceName::MAX_CHARS)).address(&server, 1);
        assert!(address.find('.').unwrap() <= 63);
    }

    #[test]
    fn a_new_device_never_takes_over_the_name_of_another() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path()).unwrap();
        let id = |number: u8| SecretKey::from_bytes(&[number; 32]).public();
        let address: SocketAddr = "192.168.1.5:8700".parse().unwrap();
        let laptop = name("laptop");

        let one = add(&store, id(1), &laptop, vec![address]).unwrap();
        let two = add(&store, id(2), &laptop, vec![]).unwrap();
        let three = add(&store, id(3), &laptop, vec![]).unwrap();
        assert_eq!(one.name.as_str(), "laptop");
        assert_eq!(two.name.as_str(), "laptop-2");
        assert_eq!(three.name.as_str(), "laptop-3");
        assert_eq!(store.list().unwrap(), [one.clone(), two.clone(), three]);

        // Paired again, it keeps its name and gets its new addresses.
        let again = add(&store, id(2), &name("renamed"), vec![address]).unwrap();
        assert_eq!(again.name, two.name);
        assert_eq!(store.load(&two.name).unwrap(), Some(again));
        assert_eq!(store.list().unwrap().len(), 3);
        assert_eq!(store.load(&one.name).unwrap(), Some(one));
    }

    #[test]
    fn a_device_may_manage_this_one_only_if_the_user_has_said_so() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path()).unwrap();
        let id = SecretKey::from_bytes(&[1; 32]).public();
        let laptop = name("laptop");
        let pair = || add(&store, id, &laptop, vec![]).unwrap();

        let device = pair();
        assert!(!device.manages);
        // An earlier version of this program can still read it.
        let file = std::fs::read_to_string(folder.path().join("laptop.json")).unwrap();
        assert!(!file.contains("manages"), "{file}");

        let manages = Device {
            manages: true,
            ..device
        };
        store.save(&manages).unwrap();
        assert_eq!(store.load(&laptop).unwrap(), Some(manages));
        assert!(pair().manages, "it is still the same device");
        store.remove(&laptop).unwrap();
        assert!(!pair().manages, "the user has removed it");
    }
}
