//! No web address leads to a private file, or to another website.

#![no_main]

use std::{io::Read, sync::LazyLock};

use libfuzzer_sys::fuzz_target;
use sayw_fuzz::{PUBLIC, Website};
use sayw_runtime::site::{Answer, SiteFolder};

static SITE: LazyLock<(SiteFolder, Website)> = LazyLock::new(|| {
    let website = Website::new();
    (SiteFolder::open(&website.folder()).unwrap(), website)
});

fuzz_target!(|address: &str| {
    match SITE.0.look(address) {
        None => {}
        Some(Answer::File(mut file)) => {
            let mut contents = String::new();
            file.read_to_string(&mut contents).unwrap();
            let is_public = PUBLIC.iter().any(|(_, file)| *file == contents);
            assert!(is_public, "a private file");
        }
        Some(Answer::Elsewhere(address)) => {
            // Browsers would take `//name/` for another website.
            let folder = address.strip_prefix('/').unwrap();
            assert!(!folder.starts_with('/'), "{address}");
            assert!(address.ends_with('/'), "{address}");
            let is_plain = |b: u8| b.is_ascii_alphanumeric() || b"-._~%/".contains(&b);
            assert!(address.bytes().all(is_plain), "{address}");
            // It must not go round in circles.
            let next = SITE.0.look(&address);
            assert!(!matches!(next, Some(Answer::Elsewhere(_))), "{address}");
        }
    }
});
