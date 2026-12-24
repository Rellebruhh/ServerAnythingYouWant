//! Whatever comes out of the container of a public link, the user sees only pages and
//! addresses of Tailscale.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sayw_runtime::{
    host::plain,
    server::PublicAddress,
    tailscale::{Task, understand},
};

fn assert_address(address: &PublicAddress) {
    let name = address.as_str().strip_suffix(".ts.net");
    let is_part = |part: &str| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    };
    assert!(
        name.is_some_and(|name| name.split('.').all(is_part)),
        "{address}"
    );
    // It is saved like this, and must be understood after that.
    let saved = PublicAddress::try_from(address.as_str().to_owned());
    assert_eq!(saved.as_ref(), Ok(address));
}

fuzz_target!(|text: &str| {
    // What it says about itself, and in the next line what it serves to whom.
    let (status, serving) = text.split_once('\n').unwrap_or((text, ""));
    let (task, address) = understand(status, serving, 8300);
    let page = task.map(|task| match task {
        Task::SignIn(page) | Task::Approve(page) | Task::AllowFunnel(page) => page,
    });
    if let Some(page) = page {
        let rest = page.as_str().strip_prefix("https://login.tailscale.com/");
        let is_plain = |b: u8| b.is_ascii_graphic() && !b"\"'<>\\`{}|^".contains(&b);
        assert!(
            rest.is_some_and(|rest| rest.bytes().all(is_plain)),
            "{page:?}"
        );
    }
    if let Some(address) = address {
        assert_address(&address);
    }
    if let Ok(address) = PublicAddress::try_from(text.to_owned()) {
        assert_eq!(address.as_str(), text);
        assert_address(&address);
    }
    let shown = plain(text);
    assert!(!shown.contains(|c: char| c.is_control()), "{shown:?}");
});
