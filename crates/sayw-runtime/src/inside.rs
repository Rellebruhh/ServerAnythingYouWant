//! Opens what is inside a folder, and nothing outside it.

#[cfg(any(test, target_os = "android"))]
use std::path::Component;
use std::{
    os::fd::{AsFd, OwnedFd},
    path::Path,
};

#[cfg(not(target_os = "android"))]
use rustix::fs::ResolveFlags;
use rustix::{
    fs::{Mode, OFlags},
    io::Errno,
};

#[cfg(not(target_os = "android"))]
pub(crate) use at_once as open;
#[cfg(target_os = "android")]
pub(crate) use step_by_step as open;

/// Opens a path inside a folder. The kernel refuses to leave the folder or to follow links, so
/// a file that is swapped for a link in the meantime is refused too.
#[cfg(not(target_os = "android"))]
pub(crate) fn at_once(
    folder: impl AsFd,
    path: &Path,
    flags: OFlags,
    mode: Mode,
) -> Result<OwnedFd, Errno> {
    let stay_inside =
        ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
    let flags = flags | OFlags::CLOEXEC;
    rustix::fs::openat2(folder, path, flags, mode, stay_inside)
}

/// The same for Android, which ends every app that wants to do it at once. Only names of files
/// and folders can be in the path, so each step leads further into the folder.
#[cfg(any(test, target_os = "android"))]
pub(crate) fn step_by_step(
    folder: impl AsFd,
    path: &Path,
    flags: OFlags,
    mode: Mode,
) -> Result<OwnedFd, Errno> {
    let mut parts = path.components().peekable();
    let mut inside: Option<OwnedFd> = None;
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(Errno::XDEV);
        };
        let flags = if parts.peek().is_some() {
            OFlags::DIRECTORY | OFlags::PATH
        } else {
            flags
        };
        let around = inside.as_ref().map_or(folder.as_fd(), AsFd::as_fd);
        let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        inside = Some(rustix::fs::openat(around, name, flags, mode)?);
    }
    inside.ok_or(Errno::NOENT)
}

#[cfg(test)]
mod tests {
    use std::{
        fs::{self, File},
        io::{Read, Write},
        os::{fd::BorrowedFd, unix::fs::symlink},
    };

    use rustix::fs::CWD;
    use tempfile::TempDir;

    use super::*;

    type Way = fn(BorrowedFd<'_>, &Path, OFlags, Mode) -> Result<OwnedFd, Errno>;

    /// Whatever holds for one way has to hold for the other.
    const WAYS: &[Way] = &[
        |folder, path, flags, mode| step_by_step(folder, path, flags, mode),
        #[cfg(not(target_os = "android"))]
        |folder, path, flags, mode| at_once(folder, path, flags, mode),
    ];

    /// `outer/site` is the folder. Everything beside it is private.
    fn folder() -> TempDir {
        let outer = tempfile::tempdir().unwrap();
        let path = |name: &str| outer.path().join(name);
        fs::create_dir_all(path("site/a/b")).unwrap();
        fs::create_dir(path("private")).unwrap();
        for file in ["site/top.txt", "site/a/b/deep.txt", "private/key"] {
            fs::write(path(file), file).unwrap();
        }
        for (target, link) in [
            ("top.txt", "site/link-inside"),
            ("a", "site/link-to-folder"),
            ("../private/key", "site/link-out"),
            ("../private", "site/link-up"),
            ("/", "site/a/link-to-root"),
            ("nowhere", "site/link-to-nothing"),
        ] {
            symlink(target, path(link)).unwrap();
        }
        rustix::fs::mkfifoat(CWD, path("site/pipe"), Mode::RWXU).unwrap();
        outer
    }

    fn open_site(outer: &TempDir) -> File {
        File::open(outer.path().join("site")).unwrap()
    }

    #[test]
    fn what_is_inside_can_be_opened() {
        let outer = folder();
        let site = open_site(&outer);
        for way in WAYS {
            for path in ["top.txt", "a/b/deep.txt"] {
                let file = way(site.as_fd(), Path::new(path), OFlags::RDONLY, Mode::empty());
                let mut text = String::new();
                File::from(file.unwrap()).read_to_string(&mut text).unwrap();
                assert_eq!(text, format!("site/{path}"));
            }
            for path in ["a", "a/b"] {
                let flags = OFlags::DIRECTORY | OFlags::RDONLY;
                way(site.as_fd(), Path::new(path), flags, Mode::empty()).unwrap();
            }
            // Waiting for its other end would take forever.
            let flags = OFlags::RDONLY | OFlags::NONBLOCK;
            way(site.as_fd(), Path::new("pipe"), flags, Mode::empty()).unwrap();
        }
    }

    #[test]
    fn nothing_leads_out_and_no_link_is_followed() {
        let outer = folder();
        let site = open_site(&outer);
        for way in WAYS {
            for path in [
                "..",
                "../private/key",
                "a/../../private/key",
                "/",
                "/etc/passwd",
                "link-inside",
                "link-to-folder/b/deep.txt",
                "link-out",
                "link-up/key",
                "a/link-to-root/etc/passwd",
                "link-to-nothing",
                "missing",
                "missing/deep.txt",
                "top.txt/deep.txt",
                "",
            ] {
                for flags in [OFlags::RDONLY, OFlags::DIRECTORY | OFlags::RDONLY] {
                    let opened = way(site.as_fd(), Path::new(path), flags, Mode::empty());
                    assert!(opened.is_err(), "{path}");
                }
            }
        }
    }

    #[test]
    fn a_new_file_never_goes_through_a_link() {
        for way in WAYS {
            let outer = folder();
            let site = open_site(&outer);
            let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY;
            let create = |path: &str| {
                let file = way(site.as_fd(), Path::new(path), flags, Mode::RUSR)?;
                File::from(file).write_all(b"new").unwrap();
                Ok::<_, Errno>(())
            };
            for path in ["new.txt", "a/b/new.txt"] {
                create(path).unwrap();
                let text = fs::read_to_string(outer.path().join("site").join(path));
                assert_eq!(text.unwrap(), "new");
            }
            for path in [
                "top.txt",
                "link-inside",
                "link-to-nothing",
                "link-to-folder/new.txt",
                "link-up/new",
                "../private/new",
                "missing/new.txt",
            ] {
                assert!(create(path).is_err(), "{path}");
            }
            assert_eq!(
                fs::read_dir(outer.path().join("private")).unwrap().count(),
                1
            );
            assert!(!outer.path().join("site/nowhere").exists());
        }
    }
}
