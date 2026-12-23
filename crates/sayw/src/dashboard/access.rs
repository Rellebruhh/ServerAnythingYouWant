//! Logs in the one page that holds the link.

use std::{
    io,
    sync::Mutex,
    time::{Duration, Instant},
};

use rustix::rand::{GetRandomFlags, getrandom};

use super::lock;

/// How long a link can be used.
const LINK_LIFETIME: Duration = Duration::from_mins(5);

/// The secrets of one open dashboard. They exist only in memory.
pub struct Access {
    /// Part of the link, until it has been used.
    code: Mutex<Option<String>>,
    code_ends: Instant,
    /// What the page sends along with every request. The page keeps it to itself,
    /// not in a cookie: browsers send the cookies of `127.0.0.1` to every port.
    token: String,
}

impl Access {
    /// Makes new secrets.
    pub fn new() -> io::Result<Self> {
        let now = Instant::now();
        Ok(Self {
            code: Mutex::new(Some(secret()?)),
            code_ends: now.checked_add(LINK_LIFETIME).unwrap_or(now),
            token: secret()?,
        })
    }

    /// The code for the link.
    pub fn code(&self) -> String {
        lock(&self.code).clone().unwrap_or_default()
    }

    /// Exchanges the code for the token. This works once.
    pub fn log_in(&self, code: &str, now: Instant) -> Option<&str> {
        let mut unused = lock(&self.code);
        if now > self.code_ends || !unused.as_ref().is_some_and(|right| same(right, code)) {
            return None;
        }
        *unused = None;
        Some(&self.token)
    }

    /// Whether a request comes from the page that logged in.
    pub fn allows(&self, token: &str) -> bool {
        same(&self.token, token)
    }
}

/// 32 random bytes from the system, as text.
fn secret() -> io::Result<String> {
    let mut bytes = [0_u8; 32];
    if getrandom(&mut bytes, GetRandomFlags::empty())? != bytes.len() {
        return Err(io::Error::other("the system gave too few random numbers"));
    }
    // Two digits for each byte, four bytes at a time.
    let (parts, _) = bytes.as_chunks::<4>();
    let parts: Vec<String> = parts
        .iter()
        .map(|part| format!("{:08x}", u32::from_ne_bytes(*part)))
        .collect();
    Ok(parts.concat())
}

/// Compares two secrets. It takes equally long wherever they differ, so the time
/// doesn't give away how much of a guess was right.
fn same(right: &str, guess: &str) -> bool {
    right.len() == guess.len()
        && right
            .bytes()
            .zip(guess.bytes())
            .fold(0, |difference, (a, b)| difference | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_ends_after_five_minutes() {
        let access = Access::new().unwrap();
        let code = access.code();
        let later = |minutes: u64| Instant::now() + Duration::from_mins(minutes);
        assert_eq!(access.log_in(&code, later(6)), None);
        assert!(access.log_in(&code, later(4)).is_some());
        assert_eq!(access.log_in(&code, later(4)), None);
    }

    #[test]
    fn secrets_are_long_and_never_repeat() {
        let (one, two) = (Access::new().unwrap(), Access::new().unwrap());
        assert_eq!(one.token.len(), 64);
        assert_ne!(one.token, one.code());
        assert_ne!(one.token, two.token);
        assert_ne!(one.code(), two.code());
    }

    #[test]
    fn only_the_exact_token_is_allowed() {
        let access = Access::new().unwrap();
        let mut close = access.token.clone();
        let last = if close.pop() == Some('0') { '1' } else { '0' };
        close.push(last);
        for wrong in ["", "0", &close, &access.token[1..], &access.code()] {
            assert!(!access.allows(wrong));
        }
        assert!(access.allows(&access.token));
    }
}
