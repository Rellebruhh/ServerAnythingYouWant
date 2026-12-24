//! The text that pairs two devices. The user copies it from one to the other.

use std::{
    fmt,
    net::{IpAddr, SocketAddr},
    str::FromStr,
};

use data_encoding::{BASE32_NOPAD, HEXLOWER};
use iroh::EndpointId;
use sayw_core::secret;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de::Error as _};

/// How many addresses a code can hold.
pub const MAX_ADDRESSES: usize = 8;

/// Proves that a device was given the code. It works once.
#[derive(Clone)]
pub struct Secret([u8; Self::BYTES]);

impl Secret {
    /// The secret itself, to mix it with something else.
    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }

    /// Nobody can guess this many random bytes.
    pub const BYTES: usize = 16;

    /// Makes a new secret.
    ///
    /// # Errors
    ///
    /// Returns an error if the system can't give enough random numbers.
    pub fn new() -> std::io::Result<Self> {
        secret::random().map(Self)
    }
}

impl PartialEq for Secret {
    fn eq(&self, other: &Self) -> bool {
        secret::same(&self.0, &other.0)
    }
}

impl Eq for Secret {}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(hidden)")
    }
}

impl Serialize for Secret {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&HEXLOWER.encode(&self.0))
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        let bytes = HEXLOWER.decode(text.as_bytes()).ok();
        let bytes = bytes.and_then(|bytes| bytes.try_into().ok());
        bytes
            .map(Self)
            .ok_or_else(|| D::Error::custom("not a secret"))
    }
}

/// What a device needs to find the other one, recognise it, and be let in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingCode {
    /// The public key of the device that shows the code.
    pub device: EndpointId,
    /// Shows that the other device was given this code.
    pub secret: Secret,
    /// Where to find the device.
    pub addresses: Vec<SocketAddr>,
}

/// Why some text isn't a pairing code.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidCode {
    /// It doesn't look like one.
    NotACode,
    /// Part of it is missing or was changed.
    Damaged,
    /// It was made by a later version.
    Newer,
}

impl fmt::Display for InvalidCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotACode => "that isn't a pairing code. It starts with sayw1",
            Self::Damaged => "part of the pairing code is missing. Copy all of it again",
            Self::Newer => {
                "the pairing code comes from a newer version. Update sayw on this device first"
            }
        })
    }
}

impl std::error::Error for InvalidCode {}

/// `sayw`, a version, then the parts in base 32, which survives a change of case.
impl fmt::Display for PairingCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The count shows if the end is missing.
        let count = u8::try_from(self.addresses.len()).map_err(|_| fmt::Error)?;
        let mut bytes = [&self.device.as_bytes()[..], &self.secret.0, &[count]].concat();
        for address in &self.addresses {
            match address.ip() {
                IpAddr::V4(ip) => {
                    bytes.push(4);
                    bytes.extend(ip.octets());
                }
                IpAddr::V6(ip) => {
                    bytes.push(6);
                    bytes.extend(ip.octets());
                }
            }
            bytes.extend(address.port().to_be_bytes());
        }
        let text = BASE32_NOPAD.encode(&bytes).to_ascii_lowercase();
        write!(f, "sayw1{text}")
    }
}

impl FromStr for PairingCode {
    type Err = InvalidCode;

    fn from_str(text: &str) -> Result<Self, InvalidCode> {
        // Copying from a narrow window can add line breaks.
        let text: String = text.split_whitespace().collect();
        let text = text.to_ascii_uppercase();
        let text = text.strip_prefix("SAYW").ok_or(InvalidCode::NotACode)?;
        // One character, because the parts after it can start with a digit as well.
        let mut text = text.chars();
        match text.next() {
            Some('1') => {}
            Some(version) if version.is_ascii_digit() => return Err(InvalidCode::Newer),
            _ => return Err(InvalidCode::NotACode),
        }
        let bytes = BASE32_NOPAD
            .decode(text.as_str().as_bytes())
            .map_err(|_| InvalidCode::Damaged)?;
        read(&bytes).ok_or(InvalidCode::Damaged)
    }
}

fn read(bytes: &[u8]) -> Option<PairingCode> {
    let (device, bytes) = bytes.split_first_chunk()?;
    let (secret, bytes) = bytes.split_first_chunk()?;
    let (count, mut bytes) = bytes.split_first()?;
    let mut addresses = Vec::new();
    for _ in 0..*count {
        let (kind, rest) = bytes.split_first()?;
        let (ip, rest) = match kind {
            4 => {
                let (ip, rest) = rest.split_first_chunk::<4>()?;
                (IpAddr::from(*ip), rest)
            }
            6 => {
                let (ip, rest) = rest.split_first_chunk::<16>()?;
                (IpAddr::from(*ip), rest)
            }
            _ => return None,
        };
        let (port, rest) = rest.split_first_chunk()?;
        addresses.push(SocketAddr::new(ip, u16::from_be_bytes(*port)));
        bytes = rest;
    }
    let is_usable = bytes.is_empty() && (1..=MAX_ADDRESSES).contains(&addresses.len());
    is_usable.then_some(PairingCode {
        device: EndpointId::from_bytes(device).ok()?,
        secret: Secret(*secret),
        addresses,
    })
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    fn code(addresses: &[&str]) -> PairingCode {
        PairingCode {
            device: SecretKey::from_bytes(&[7; 32]).public(),
            secret: Secret([9; 16]),
            addresses: addresses.iter().map(|text| text.parse().unwrap()).collect(),
        }
    }

    #[test]
    fn a_code_survives_being_copied() {
        let code = code(&["192.168.1.5:40000", "[2001:db8::1]:40001", "10.0.0.2:1"]);
        let text = code.to_string();
        assert!(text.starts_with("sayw1"), "{text}");
        assert!(
            text.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        );
        assert!(text.len() < 150, "{}", text.len());

        let (start, end) = text.split_at(80);
        for copied in [
            text.clone(),
            text.to_uppercase(),
            format!("  {text}\n"),
            format!("{start}\r\n  {end}"),
        ] {
            assert_eq!(copied.parse(), Ok(code.clone()), "{copied:?}");
        }
    }

    #[test]
    fn every_number_of_addresses_that_fits_is_read_back() {
        let all = ["1.2.3.4:5", "[::1]:6", "7.8.9.10:11", "[fd00::1]:12"].repeat(2);
        for count in 1..=MAX_ADDRESSES {
            let code = code(&all[..count]);
            assert_eq!(code.to_string().parse(), Ok(code));
        }
        // This device would try them all, wherever they lead.
        let more = code(&["1.2.3.4:5"; MAX_ADDRESSES + 1]).to_string();
        assert_eq!(more.parse::<PairingCode>(), Err(InvalidCode::Damaged));
    }

    #[test]
    fn other_text_is_refused_with_a_reason() {
        for (text, reason) in [
            ("", InvalidCode::NotACode),
            ("hello", InvalidCode::NotACode),
            ("https://example.com/sayw1", InvalidCode::NotACode),
            ("sayw", InvalidCode::NotACode),
            ("sayw1", InvalidCode::Damaged),
            ("sayw1é", InvalidCode::Damaged),
            ("sayw1aaaa", InvalidCode::Damaged),
            ("sayw2aaaa", InvalidCode::Newer),
            ("sayw14aaa", InvalidCode::Damaged),
        ] {
            assert_eq!(text.parse::<PairingCode>(), Err(reason), "{text:?}");
        }
    }

    #[test]
    fn a_code_with_a_missing_part_is_refused() {
        let text = code(&["192.168.1.5:40000", "10.0.0.2:1"]).to_string();
        for end in 5..text.len() {
            let part = text[..end].parse::<PairingCode>();
            assert_eq!(part, Err(InvalidCode::Damaged), "{end}");
        }
        for extra in ["a", "aaaaaaaa", &text] {
            let part = format!("{text}{extra}").parse::<PairingCode>();
            assert_eq!(part, Err(InvalidCode::Damaged), "{extra}");
        }
        assert!(code(&[]).to_string().parse::<PairingCode>().is_err());
    }

    /// The code is the first thing that another person could tamper with.
    #[test]
    fn no_text_makes_the_reader_fail() {
        let text = code(&["192.168.1.5:40000", "[2001:db8::1]:40001"]).to_string();
        let mut seed = 1_u32;
        for _ in 0..20_000 {
            let mut changed = text.clone().into_bytes();
            for _ in 0..=seed % 4 {
                // A simple generator, so that a failure can be repeated.
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let at = seed as usize % changed.len();
                changed[at] = seed.to_be_bytes()[1];
            }
            changed.truncate(seed as usize % (text.len() + 40));
            if let Ok(code) = String::from_utf8_lossy(&changed).parse::<PairingCode>() {
                assert_eq!(code.to_string().parse(), Ok(code));
            }
        }
    }

    #[test]
    fn printing_a_code_for_debugging_hides_its_secret() {
        let printed = format!("{:?}", code(&["10.0.0.2:1"]));
        assert!(printed.contains("10.0.0.2:1"), "{printed}");
        assert!(!printed.contains("9, 9"), "{printed}");
        assert!(!printed.contains("0909"), "{printed}");
    }

    #[test]
    fn secrets_never_repeat() {
        assert_ne!(Secret::new().unwrap(), Secret::new().unwrap());
    }
}
