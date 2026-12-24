//! No name can turn into an option, a path or another address where it is used.

#![no_main]

use libfuzzer_sys::fuzz_target;
use sayw_net::device::DeviceName;
use sayw_runtime::server::{ImageName, ServerName};

fn assert_plain(name: &str, longest: usize) {
    assert!((1..=longest).contains(&name.len()), "{name}");
    let is_plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    assert!(name.bytes().all(is_plain), "{name}");
    let has_dash_inside = !name.starts_with('-') && !name.ends_with('-') && !name.contains("--");
    assert!(has_dash_inside, "{name}");
}

fuzz_target!(|text: &str| {
    if let Ok(name) = text.parse::<ServerName>() {
        assert_eq!(name.as_str(), text);
        assert_plain(text, ServerName::MAX_CHARS);
    }
    if let Ok(name) = text.parse::<DeviceName>() {
        assert_eq!(name.as_str(), text);
        assert_plain(text, DeviceName::MAX_CHARS);
    }
    let name = DeviceName::from_text(text);
    assert_plain(name.as_str(), DeviceName::MAX_CHARS);
    assert_eq!(name.as_str().parse(), Ok(name));

    if let Ok(image) = text.parse::<ImageName>() {
        let full = image.as_str();
        assert!(full.bytes().all(|b| b.is_ascii_graphic()), "{full}");
        let mut parts = full.split('/');
        let is_named = |part: &str| part.starts_with(|c: char| c.is_ascii_alphanumeric());
        assert!(parts.clone().count() > 1 && parts.all(is_named), "{full}");
        // It is saved like this, and must be understood after that.
        assert_eq!(full.parse(), Ok(image.clone()), "{full}");
    }
});
