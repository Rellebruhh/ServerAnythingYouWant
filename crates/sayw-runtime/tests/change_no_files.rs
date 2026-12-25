//! In a file of its own, because giving up rights affects the whole test program.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    fs::{self, File, FileTimes, OpenOptions, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt, symlink},
    path::Path,
    sync::mpsc,
    thread,
    time::SystemTime,
};

use sayw_runtime::lockdown;

/// Android never lets apps give a file a second name.
const CAN_LINK: bool = cfg!(not(target_os = "android"));

/// The changes that are still possible.
fn possible(folder: &Path) -> Vec<&'static str> {
    let at = |name: &str| folder.join(name);
    let open = |options: &mut OpenOptions| options.open(at("file")).map(drop);
    let old = File::open(at("file")).unwrap();
    let times = FileTimes::new().set_modified(SystemTime::UNIX_EPOCH);
    let read_only = Permissions::from_mode(0o400);
    let mut attempts = vec![
        ("write", open(OpenOptions::new().write(true))),
        (
            "read and write",
            open(OpenOptions::new().read(true).write(true)),
        ),
        ("add", open(OpenOptions::new().append(true))),
        // This empties the file, although it only asks to read it.
        (
            "empty",
            open(OpenOptions::new().read(true).custom_flags(0x200)),
        ),
        ("create", File::create(at("new")).map(drop)),
        ("create a folder", fs::create_dir(at("folder"))),
        ("create a link", symlink("file", at("link"))),
        ("rename", fs::rename(at("other"), at("renamed"))),
        (
            "change rights",
            fs::set_permissions(at("file"), read_only.clone()),
        ),
        (
            "change rights of an open file",
            old.set_permissions(read_only),
        ),
        ("change times", old.set_times(times)),
        ("delete", fs::remove_file(at("last"))),
        ("delete a folder", fs::remove_dir(at("empty"))),
    ];
    if CAN_LINK {
        let linked = fs::hard_link(at("file"), at("name"));
        attempts.push(("give another name", linked));
    }
    let still_works = |(name, result): (_, io::Result<()>)| match result {
        Ok(()) => Some(name),
        Err(error) => {
            assert_eq!(error.raw_os_error(), Some(1), "{name}: {error}");
            None
        }
    };
    attempts.into_iter().filter_map(still_works).collect()
}

fn folder() -> tempfile::TempDir {
    let folder = tempfile::tempdir().unwrap();
    for name in ["file", "other", "last"] {
        fs::write(folder.path().join(name), "text").unwrap();
    }
    fs::create_dir(folder.path().join("empty")).unwrap();
    folder
}

#[test]
fn a_program_can_give_up_changing_files() {
    // A user who may do everything isn't stopped by the rights of a file.
    let before = folder();
    let everything = if CAN_LINK { 14 } else { 13 };
    assert_eq!(possible(before.path()).len(), everything);
    let [after, elsewhere] = [folder(), folder()];
    let mut log = File::create(after.path().join("log")).unwrap();
    // A thread that exists before must be covered too.
    let (go, wait) = mpsc::channel::<()>();
    let earlier_thread = thread::spawn(move || {
        wait.recv().unwrap();
        possible(elsewhere.path())
    });

    lockdown::change_no_files().unwrap();
    go.send(()).unwrap();
    assert_eq!(possible(after.path()), [""; 0]);
    assert_eq!(earlier_thread.join().unwrap(), [""; 0]);

    // It still reads everything, and uses what was open.
    log.write_all(b"still here").unwrap();
    let mut text = String::new();
    let mut file = File::open(after.path().join("file")).unwrap();
    file.read_to_string(&mut text).unwrap();
    assert_eq!(text, "text");
    assert_eq!(fs::read_dir(after.path()).unwrap().count(), 5);
}
