//! RAM amounts as people type and read them.

use sayw_core::MIB;

pub const GIB: u64 = 1024 * MIB;

/// Reads an amount such as `512MB` or `1.5 GB`.
pub fn parse(text: &str) -> Result<u64, String> {
    amount(text).ok_or_else(|| "write an amount in MB or GB, such as 512MB or 1.5GB".to_owned())
}

fn amount(text: &str) -> Option<u64> {
    let text = text.trim().to_ascii_uppercase();
    let text = text.strip_suffix('B').unwrap_or(&text);
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    if let Some(number) = text.strip_suffix('M') {
        let number = number.trim_end();
        return is_number(number).then(|| number.parse::<u64>().ok()?.checked_mul(MIB))?;
    }
    let number = text.strip_suffix('G')?.trim_end();
    let (whole, decimals) = number.split_once('.').unwrap_or((number, "0"));
    if !is_number(whole) || !is_number(decimals) || decimals.len() > 2 {
        return None;
    }
    // Hundredths of a GB, so that no rounding error creeps in.
    let hundredths: u64 = format!("{decimals:0<2}").parse().ok()?;
    let total = whole
        .parse::<u64>()
        .ok()?
        .checked_mul(100)?
        .checked_add(hundredths)?;
    // Whole megabytes, because the kernel can only limit whole memory pages.
    (total.checked_mul(1024)? / 100).checked_mul(MIB)
}

/// A limit such as `2.3 GB`. It is rounded down, so typing it back always works.
pub fn at_most(bytes: u64) -> String {
    if bytes < GIB {
        return format!("{} MB", bytes / MIB);
    }
    let tenths = bytes / (GIB / 10);
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

/// A round amount the way people type it, such as `512MB`.
pub fn typed(bytes: u64) -> String {
    if bytes < GIB {
        format!("{}MB", bytes / MIB)
    } else {
        format!("{}GB", bytes / GIB)
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "a wrong sum in a test only fails the test"
)]
mod tests {
    use super::*;

    #[test]
    fn reads_amounts_people_type() {
        for (text, mib) in [
            ("512MB", 512),
            ("512M", 512),
            ("512 mb", 512),
            ("1G", 1024),
            ("2gb", 2048),
            ("1.5GB", 1536),
            ("2.3 GB", 2355),
            ("0.25G", 256),
            (" 128MB ", 128),
        ] {
            assert_eq!(parse(text), Ok(mib * MIB), "{text}");
        }
    }

    #[test]
    fn unclear_amounts_are_refused() {
        for text in [
            "",
            "512",
            "MB",
            "-1GB",
            "+1GB",
            "1.GB",
            ".5GB",
            "1.2.3GB",
            "1,5GB",
            "1e3MB",
            "0x10MB",
            "12KB",
            "99999999999999999999GB",
            "18446744073709551615GB",
            "1.123456789012GB",
            "1.5MB",
        ] {
            assert!(parse(text).is_err(), "{text}: {:?}", parse(text));
        }
    }

    #[test]
    fn every_limit_shown_can_be_typed_back() {
        assert_eq!(at_most(2432 * MIB), "2.3 GB");
        assert_eq!(at_most(704 * MIB), "704 MB");
        for steps in 2..2048 {
            let limit = steps * 64 * MIB;
            let typed = parse(&at_most(limit)).unwrap();
            assert!(typed <= limit, "{limit}");
            assert!(limit - typed <= limit / 9, "{limit}");
        }
    }
}
