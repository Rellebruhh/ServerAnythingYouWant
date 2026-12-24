//! A pairing code that is accepted means the same after it has been copied again.

#![no_main]

use std::str;

use data_encoding::BASE32_NOPAD;
use libfuzzer_sys::fuzz_target;
use sayw_net::code::{MAX_ADDRESSES, PairingCode};

fn check(text: &str) {
    let Ok(code) = text.parse::<PairingCode>() else {
        return;
    };
    assert!((1..=MAX_ADDRESSES).contains(&code.addresses.len()));
    let copied = code.to_string();
    assert!(
        copied.bytes().all(|b| b.is_ascii_alphanumeric()),
        "{copied}"
    );
    assert_eq!(copied.parse(), Ok(code));
}

fuzz_target!(|data: &[u8]| {
    if let Ok(text) = str::from_utf8(data) {
        check(text);
    }
    // Most changes to a text make it unreadable, which hides what comes after that.
    check(&format!("sayw1{}", BASE32_NOPAD.encode(data)));
});
