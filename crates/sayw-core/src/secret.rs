//! Random secrets, and comparing them without giving anything away.

use std::io;

use rustix::rand::{GetRandomFlags, getrandom};

/// Random bytes from the system.
///
/// # Errors
///
/// Returns an error if the system can't give enough of them.
pub fn random<const SIZE: usize>() -> io::Result<[u8; SIZE]> {
    let mut bytes = [0; SIZE];
    if getrandom(&mut bytes, GetRandomFlags::empty())? != SIZE {
        return Err(io::Error::other("the system gave too few random numbers"));
    }
    Ok(bytes)
}

/// 32 random bytes from the system, as text.
///
/// # Errors
///
/// Returns an error if the system can't give enough of them.
pub fn text() -> io::Result<String> {
    let bytes = random::<32>()?;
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
#[must_use]
pub fn same(right: &[u8], guess: &[u8]) -> bool {
    right.len() == guess.len()
        && right
            .iter()
            .zip(guess)
            .fold(0, |difference, (a, b)| difference | (a ^ b))
            == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_bytes_never_repeat() {
        let (one, two) = (random::<32>().unwrap(), random::<32>().unwrap());
        assert_ne!(one, two);
        assert_ne!(one, [0; 32]);
    }

    #[test]
    fn a_secret_as_text_never_repeats() {
        let (one, two) = (text().unwrap(), text().unwrap());
        assert_ne!(one, two);
        for text in [one, two] {
            assert_eq!(text.len(), 64);
            assert!(text.bytes().all(|b| b.is_ascii_hexdigit()));
        }
    }

    #[test]
    fn only_equal_secrets_are_the_same() {
        assert!(same(b"", b""));
        assert!(same(b"secret", b"secret"));
        for guess in [
            &b""[..],
            b"secre",
            b"secrets",
            b"Secret",
            b"secreT",
            b"terces",
        ] {
            assert!(!same(b"secret", guess), "{guess:?}");
        }
    }
}
