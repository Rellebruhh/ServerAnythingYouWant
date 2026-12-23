//! How much RAM the device has, and how much is free right now.

use std::fmt;

use serde::Serialize;

/// RAM in bytes, as Linux reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Memory {
    /// All RAM the system can use.
    pub total_bytes: u64,
    /// RAM that new programs can use without swapping.
    pub available_bytes: u64,
}

/// Why `/proc/meminfo` couldn't be used.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoryError {
    /// A required line is missing.
    Missing(&'static str),
    /// A line is there, but its value makes no sense.
    Invalid(&'static str),
}

impl fmt::Display for MemoryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing(line) => write!(f, "{line} is missing from /proc/meminfo"),
            Self::Invalid(line) => write!(f, "{line} in /proc/meminfo has an impossible value"),
        }
    }
}

impl std::error::Error for MemoryError {}

impl Memory {
    /// Reads the contents of `/proc/meminfo`.
    ///
    /// # Errors
    ///
    /// Returns an error if a value is missing or impossible.
    pub fn from_meminfo(text: &str) -> Result<Self, MemoryError> {
        let total_bytes = read_line(text, "MemTotal")?;
        if total_bytes == 0 {
            return Err(MemoryError::Invalid("MemTotal"));
        }
        let available_bytes = read_line(text, "MemAvailable")?;
        if available_bytes > total_bytes {
            return Err(MemoryError::Invalid("MemAvailable"));
        }
        Ok(Self {
            total_bytes,
            available_bytes,
        })
    }
}

/// Reads a line such as `MemTotal:  7289756 kB` as bytes.
fn read_line(text: &str, name: &'static str) -> Result<u64, MemoryError> {
    let value = text
        .lines()
        .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
        .ok_or(MemoryError::Missing(name))?;
    value
        .trim()
        .strip_suffix(" kB")
        .and_then(|number| number.parse::<u64>().ok())
        .and_then(|kib| kib.checked_mul(1024))
        .ok_or(MemoryError::Invalid(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAPTOP: &str = "MemTotal:        7289756 kB\nMemFree:          812004 kB\n\
                          MemAvailable:    3092048 kB\nSwapTotal:       5467316 kB\n";

    #[test]
    fn reads_total_and_available_as_bytes() {
        let memory = Memory::from_meminfo(LAPTOP).unwrap();
        assert_eq!(memory.total_bytes, 7_464_710_144);
        assert_eq!(memory.available_bytes, 3_166_257_152);
    }

    #[test]
    fn reports_which_line_is_missing() {
        let error = Memory::from_meminfo("MemTotal: 100 kB\n").unwrap_err();
        assert_eq!(error, MemoryError::Missing("MemAvailable"));
        assert_eq!(
            error.to_string(),
            "MemAvailable is missing from /proc/meminfo"
        );
    }

    #[test]
    fn rejects_values_that_make_no_sense() {
        for (text, line) in [
            ("MemTotal: lots kB\nMemAvailable: 1 kB\n", "MemTotal"),
            ("MemTotal: 0 kB\nMemAvailable: 0 kB\n", "MemTotal"),
            ("MemTotal: -5 kB\nMemAvailable: 1 kB\n", "MemTotal"),
            ("MemTotal: 100 MB\nMemAvailable: 1 kB\n", "MemTotal"),
            (
                "MemTotal: 18446744073709551615 kB\nMemAvailable: 1 kB\n",
                "MemTotal",
            ),
            ("MemTotal: 100 kB\nMemAvailable: 101 kB\n", "MemAvailable"),
        ] {
            assert_eq!(
                Memory::from_meminfo(text),
                Err(MemoryError::Invalid(line)),
                "{text}"
            );
        }
    }
}
