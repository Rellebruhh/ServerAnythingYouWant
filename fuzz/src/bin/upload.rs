//! Whatever another device sends for a website stays in the website's own folder, never
//! takes the place of something else, and can be seen by visitors.

#![no_main]

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    fs,
    io::{self, Write as _},
    path::Path,
    sync::LazyLock,
};

use libfuzzer_sys::fuzz_target;
use sayw_fuzz::PRIVATE;
use sayw_runtime::{
    site::{Answer, SiteFolder},
    upload::{SitePath, Uploads},
};
use tempfile::TempDir;

/// The uploads of a device, with a private file beside them.
static DEVICE: LazyLock<(Uploads, TempDir)> = LazyLock::new(|| {
    let around = tempfile::tempdir().unwrap();
    fs::write(around.path().join("private.txt"), PRIVATE).unwrap();
    let uploads = Uploads::new(around.path().join("sayw/websites"));
    (uploads, around)
});

/// Asserts that a folder holds nothing else than this.
fn assert_holds(folder: &Path, expected: &[&str]) {
    let entries = fs::read_dir(folder).unwrap();
    let mut names: Vec<_> = entries.map(|entry| entry.unwrap().file_name()).collect();
    names.sort_unstable();
    assert_eq!(names, expected, "{}", folder.display());
}

/// The web address of a file, with every letter written as a number.
fn address(path: &SitePath) -> String {
    let mut address = String::from("/");
    for byte in path.as_str().bytes() {
        match byte {
            b'/' => address.push('/'),
            byte => write!(address, "%{byte:02X}").unwrap(),
        }
    }
    address
}

fuzz_target!(|text: &str| {
    let (uploads, around) = &*DEVICE;
    // Each line is a file: its path, a tab and its contents. Without this one, it would be
    // no website.
    let lines = || text.split('\n').chain(["index.html\tHome"]);
    let bytes = lines().map(str::len).sum::<usize>().try_into().unwrap();
    let files = lines().count().try_into().unwrap();
    let mut upload = uploads
        .begin(&"my-site".parse().unwrap(), files, bytes)
        .unwrap();
    let mut arrived = BTreeMap::new();
    for line in lines() {
        let (path, contents) = line.split_once('\t').unwrap_or((line, ""));
        let Ok(path) = SitePath::try_from(path.to_owned()) else {
            continue;
        };
        let size = contents.len().try_into().unwrap();
        let Ok(mut file) = upload.create(&path, size) else {
            continue;
        };
        file.write_all(contents.as_bytes()).unwrap();
        assert_eq!(arrived.insert(path, contents), None, "it was replaced");
    }

    assert_holds(around.path(), &["private.txt", "sayw"]);
    let private = fs::read_to_string(around.path().join("private.txt"));
    assert_eq!(private.unwrap(), PRIVATE);
    let websites = around.path().join("sayw/websites");
    assert_holds(&websites, &["my-site"]);
    assert_holds(&websites.join("my-site"), &["1"]);

    // This fails if a folder is called `index.html`.
    let Ok(site) = SiteFolder::open(upload.path()) else {
        return;
    };
    let contents = site.contents().unwrap();
    assert!(contents.left_out.is_empty(), "{:?}", contents.left_out);
    let size = |text: &str| text.len().try_into().unwrap();
    let expected = arrived
        .iter()
        .map(|(path, text)| (path.clone(), size(text)));
    assert_eq!(contents.files, expected.collect::<Vec<(SitePath, u64)>>());
    for (path, contents) in arrived {
        let Some(Answer::File(file)) = site.look(&address(&path)) else {
            panic!("visitors can't see {path:?}");
        };
        assert_eq!(io::read_to_string(file).unwrap(), contents, "{path:?}");
    }
});
