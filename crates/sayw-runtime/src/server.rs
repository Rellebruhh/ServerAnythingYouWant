//! What a server is: its name, what it runs and how much RAM it gets.

use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

/// A server's name. It becomes part of file and system service names, so only
/// lowercase letters, digits and single dashes inside the name are allowed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerName(String);

/// The name isn't allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidName;

/// What a server runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Workload {
    /// A folder of web pages.
    Site {
        /// The website's folder.
        folder: PathBuf,
    },
}

/// Everything needed to start a server again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// The server's name.
    pub name: ServerName,
    /// What it runs.
    pub workload: Workload,
    /// The most RAM it may use.
    pub ram_bytes: u64,
    /// The port on this device, reachable only from the device itself.
    pub port: u16,
}

impl ServerName {
    /// The longest name allowed.
    pub const MAX_CHARS: usize = 32;

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ServerName {
    type Error = InvalidName;

    fn try_from(name: String) -> Result<Self, InvalidName> {
        let is_word = |word: &str| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        };
        if name.len() <= Self::MAX_CHARS && name.split('-').all(is_word) {
            Ok(Self(name))
        } else {
            Err(InvalidName)
        }
    }
}

impl From<ServerName> for String {
    fn from(name: ServerName) -> Self {
        name.0
    }
}

impl std::str::FromStr for ServerName {
    type Err = InvalidName;

    fn from_str(name: &str) -> Result<Self, InvalidName> {
        name.to_owned().try_into()
    }
}

impl fmt::Display for ServerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("use 1 to 32 lowercase letters, digits or dashes, such as my-site")
    }
}

impl std::error::Error for InvalidName {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_to_use_in_file_and_service_names() {
        for name in ["a", "my-site", "blog2", "2048", &"x".repeat(32)] {
            assert_eq!(name.parse::<ServerName>().unwrap().as_str(), name);
        }
        for name in [
            "",
            "-a",
            "a-",
            "a--b",
            "My-Site",
            "a b",
            "a/b",
            "../a",
            "a.service",
            "a@b",
            "a%i",
            "a\\n",
            "a\n",
            "caf\u{e9}",
            "--all",
            &"x".repeat(33),
        ] {
            assert_eq!(name.parse::<ServerName>(), Err(InvalidName), "{name:?}");
        }
    }
}
