//! Websites that one device sends to another. The sender leaves out what visitors never see,
//! and the receiver accepts nothing else.

use std::{
    ffi::OsStr,
    fmt,
    fs::{self, DirBuilder, File},
    io::{self, ErrorKind},
    os::{fd::OwnedFd, unix::fs::DirBuilderExt},
    path::{Path, PathBuf},
};

use rustix::{
    fs::{Mode, OFlags, ResolveFlags},
    io::Errno,
};
use sayw_core::files;
use serde::{Deserialize, Serialize};

use crate::{
    server::ServerName,
    site::{SiteError, SiteFolder, is_publishable},
};

/// The folder that holds them all, inside this program's own.
pub const FOLDER: &str = "websites";

/// The most files that a website may have.
pub const MAX_FILES: u32 = 50_000;

/// How deep they may be nested, counting the file itself.
const MAX_DEPTH: usize = 32;

/// The longest path of a file, and the longest name of anything in it.
const MAX_PATH_BYTES: usize = 1024;
const MAX_NAME_BYTES: usize = 255;

/// What stays free on the disk, because a full one breaks the whole device.
const LEFT_FREE_BYTES: u64 = 1 << 30;

/// Even an empty file takes up this much.
const BLOCK_BYTES: u64 = 4096;

const FOLDER_MODE: Mode = Mode::RWXU;
const FILE_MODE: Mode = Mode::RUSR.union(Mode::WUSR);

/// Where a file is in a website's folder, such as `css/style.css`. It can't lead out of the
/// folder, or to anything that visitors never see.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SitePath(String);

/// No file that visitors may see can be there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPath;

impl SitePath {
    /// The path as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SitePath {
    type Error = InvalidPath;

    fn try_from(path: String) -> Result<Self, InvalidPath> {
        let is_name = |(depth, name): (usize, &str)| {
            // This also rules out `.` and `..`.
            !name.is_empty() && name.len() <= MAX_NAME_BYTES && is_publishable(name, depth)
        };
        let is_plain = !path.contains(|c: char| c.is_control() || c == '\\');
        let is_short = path.len() <= MAX_PATH_BYTES && path.split('/').count() <= MAX_DEPTH;
        if is_plain && is_short && path.split('/').enumerate().all(is_name) {
            Ok(Self(path))
        } else {
            Err(InvalidPath)
        }
    }
}

impl From<SitePath> for String {
    fn from(path: SitePath) -> Self {
        path.0
    }
}

impl fmt::Display for InvalidPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("no file of a website can be there")
    }
}

impl std::error::Error for InvalidPath {}

/// What is in a website's folder.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Contents {
    /// The files that visitors may see, and their sizes.
    pub files: Vec<(SitePath, u64)>,
    /// What they never see, such as hidden files, keys and links. A folder stands for
    /// everything in it.
    pub left_out: Vec<PathBuf>,
}

impl SiteFolder {
    /// Lists the folder.
    ///
    /// # Errors
    ///
    /// Returns an error if a part of it can't be read.
    pub fn contents(&self) -> Result<Contents, SiteError> {
        let mut contents = Contents::default();
        let mut folders = vec![PathBuf::new()];
        while let Some(folder) = folders.pop() {
            let failed = |error| SiteError::Open(self.path().join(&folder), error);
            for entry in fs::read_dir(self.path().join(&folder)).map_err(failed)? {
                let entry = entry.map_err(failed)?;
                let place = folder.join(entry.file_name());
                let path = place.to_str().map(|path| path.to_owned().try_into());
                // It doesn't follow links.
                let details = entry.metadata().map_err(failed)?;
                match path {
                    Some(Ok(_)) if details.is_dir() => folders.push(place),
                    Some(Ok(path)) if details.is_file() => {
                        contents.files.push((path, details.len()));
                    }
                    _ => contents.left_out.push(place),
                }
            }
        }
        contents.files.sort();
        contents.left_out.sort();
        Ok(contents)
    }

    /// Opens one of its files.
    ///
    /// # Errors
    ///
    /// Returns an error if there is no such file any more.
    pub fn open_file(&self, path: &SitePath) -> io::Result<File> {
        let file = self.open_inside(Path::new(path.as_str()))?;
        if file.metadata()?.is_file() {
            Ok(file)
        } else {
            Err(io::Error::other("it isn't a file any more"))
        }
    }
}

/// Why a website can't be stored on this device.
#[derive(Debug)]
pub enum UploadError {
    /// It has too many files.
    TooMany(u32),
    /// The disk has too little space for it.
    TooBig {
        /// What it needs.
        bytes: u64,
        /// What it may use.
        most: u64,
    },
    /// Something else arrived than what was agreed.
    Unexpected,
    /// Not everything has arrived.
    Incomplete,
    /// A file couldn't be written.
    Files(io::Error),
}

impl fmt::Display for UploadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let megabytes = |bytes: &u64| bytes.div_ceil(1 << 20);
        match self {
            Self::TooMany(files) => write!(
                f,
                "the website has {files} files, and up to {MAX_FILES} files are possible"
            ),
            Self::TooBig { bytes, most } => write!(
                f,
                "the website needs {} MB of storage, but it can use only {} MB",
                megabytes(bytes),
                most >> 20
            ),
            Self::Unexpected => f.write_str("the files of the website have changed on the way"),
            Self::Incomplete => f.write_str("some files of the website are missing"),
            Self::Files(error) => write!(f, "the website couldn't be stored: {error}"),
        }
    }
}

impl std::error::Error for UploadError {}

impl From<io::Error> for UploadError {
    fn from(error: io::Error) -> Self {
        Self::Files(error)
    }
}

impl From<Errno> for UploadError {
    fn from(error: Errno) -> Self {
        Self::Files(error.into())
    }
}

/// The websites that other devices have sent to this one. Each version has a folder of its
/// own, such as `my-site/2`.
#[derive(Debug, Clone)]
pub struct Uploads {
    folder: PathBuf,
}

impl Uploads {
    /// `folder` is the place for all of them. It is created when it is needed.
    #[must_use]
    pub fn new(folder: PathBuf) -> Self {
        Self { folder }
    }

    /// Makes room for a new version of a website with this many files and bytes.
    ///
    /// # Errors
    ///
    /// Returns an error if there isn't enough space for it.
    pub fn begin(&self, name: &ServerName, files: u32, bytes: u64) -> Result<Upload, UploadError> {
        if files > MAX_FILES {
            return Err(UploadError::TooMany(files));
        }
        files::private_folder(&self.folder)?;
        let disk = rustix::fs::statvfs(&self.folder)?;
        let most = disk.f_bavail.saturating_mul(disk.f_frsize);
        let most = most.saturating_sub(LEFT_FREE_BYTES);
        let needed = bytes.saturating_add(BLOCK_BYTES.saturating_mul(files.into()));
        if needed > most {
            return Err(UploadError::TooBig {
                bytes: needed,
                most,
            });
        }
        let path = create_next(&self.folder.join(name.as_str()))?;
        let flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::RDONLY;
        Ok(Upload {
            root: rustix::fs::open(&path, flags, Mode::empty())?,
            path,
            files_left: files,
            bytes_left: bytes,
            is_kept: false,
        })
    }

    /// Whether this is a version of a website that was sent to this device. Everything else
    /// belongs to the user.
    #[must_use]
    pub fn hold(&self, folder: &Path) -> bool {
        let around = folder.parent().and_then(Path::parent);
        let own = self.folder.canonicalize().ok();
        is_version(folder) && own.is_some() && around == own.as_deref()
    }

    /// Deletes such a version. Does nothing with any other folder.
    pub fn delete(&self, folder: &Path) {
        if self.hold(folder) {
            delete(folder);
        }
    }

    /// Deletes all versions except the ones in `used`.
    pub fn tidy(&self, used: &[PathBuf]) {
        let Ok(folder) = self.folder.canonicalize() else {
            return;
        };
        for website in fs::read_dir(folder).into_iter().flatten().flatten() {
            let versions = numbers(&website.path()).unwrap_or_default();
            for version in versions {
                let version = website.path().join(version.to_string());
                if !used.contains(&version) {
                    self.delete(&version);
                }
            }
        }
    }
}

/// Creates a folder for the next version of a website.
fn create_next(versions: &Path) -> io::Result<PathBuf> {
    let create = || -> io::Result<PathBuf> {
        files::private_folder(versions)?;
        let newest = numbers(versions)?.into_iter().max().unwrap_or(0);
        let path = versions.join(newest.saturating_add(1).to_string());
        DirBuilder::new().mode(0o700).create(&path)?;
        Ok(path)
    };
    let mut tries = 0..1000;
    loop {
        match create() {
            // Another version has come or gone at the same moment.
            Err(error)
                if matches!(error.kind(), ErrorKind::AlreadyExists | ErrorKind::NotFound)
                    && tries.next().is_some() => {}
            result => return result,
        }
    }
}

/// The versions of a website that are in this folder.
fn numbers(versions: &Path) -> io::Result<Vec<u64>> {
    let mut numbers = Vec::new();
    for entry in fs::read_dir(versions)? {
        numbers.extend(number(&entry?.file_name()));
    }
    Ok(numbers)
}

/// The number of a version, given the name of its folder.
fn number(name: &OsStr) -> Option<u64> {
    let name = name.to_str()?;
    let number = name.parse().ok()?;
    // `+1` and `01` would be other folders.
    let is_name = |number: &u64| number.to_string() == name;
    Some(number).filter(is_name)
}

/// Whether a folder has the name of a version. Nothing except a website is in such a folder,
/// although all of them are in a hidden one.
pub(crate) fn is_version(folder: &Path) -> bool {
    let mut parts = folder.iter().rev();
    let is_number = parts.next().and_then(number).is_some();
    let name = parts.next().and_then(OsStr::to_str);
    is_number
        && name.is_some_and(|name| name.parse::<ServerName>().is_ok())
        && parts.next() == Some(OsStr::new(FOLDER))
        && parts.next() == Some(OsStr::new("sayw"))
}

/// At worst, something is left that takes up space.
fn delete(version: &Path) {
    fs::remove_dir_all(version).ok();
    // The folder of the website goes with its last version. Otherwise this fails.
    if let Some(versions) = version.parent() {
        fs::remove_dir(versions).ok();
    }
}

/// A website that is arriving. It is deleted again unless [`Self::keep`] is called.
#[derive(Debug)]
pub struct Upload {
    path: PathBuf,
    root: OwnedFd,
    files_left: u32,
    bytes_left: u64,
    is_kept: bool,
}

impl Upload {
    /// Its folder.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Creates one of its files. The caller writes exactly `size` bytes to it.
    ///
    /// # Errors
    ///
    /// Returns an error if there is something already, or if this is more than was agreed.
    pub fn create(&mut self, file: &SitePath, size: u64) -> Result<File, UploadError> {
        let left = self.files_left.checked_sub(1);
        let left = left.zip(self.bytes_left.checked_sub(size));
        let (files_left, bytes_left) = left.ok_or(UploadError::Unexpected)?;
        let file = Path::new(file.as_str());
        if let Some(folder) = file.parent() {
            self.create_folders(folder)?;
        }
        let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY;
        let file = self.open(file, flags, FILE_MODE)?;
        (self.files_left, self.bytes_left) = (files_left, bytes_left);
        Ok(file.into())
    }

    fn create_folders(&self, path: &Path) -> Result<(), Errno> {
        if path.as_os_str().is_empty() || self.open_folder(path).is_ok() {
            return Ok(());
        }
        let around = path.parent().unwrap_or(Path::new(""));
        self.create_folders(around)?;
        let name = path.file_name().ok_or(Errno::INVAL)?;
        if around.as_os_str().is_empty() {
            rustix::fs::mkdirat(&self.root, name, FOLDER_MODE)
        } else {
            rustix::fs::mkdirat(self.open_folder(around)?, name, FOLDER_MODE)
        }
    }

    fn open_folder(&self, path: &Path) -> Result<OwnedFd, Errno> {
        self.open(path, OFlags::DIRECTORY | OFlags::RDONLY, Mode::empty())
    }

    /// The kernel refuses to leave the folder or to follow links.
    fn open(&self, path: &Path, flags: OFlags, mode: Mode) -> Result<OwnedFd, Errno> {
        let stay_inside =
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
        rustix::fs::openat2(&self.root, path, flags | OFlags::CLOEXEC, mode, stay_inside)
    }

    /// Checks that everything has arrived, and makes sure that a power cut can't take it away
    /// again.
    ///
    /// # Errors
    ///
    /// Returns an error if something is missing, or couldn't be written.
    pub fn finish(&mut self) -> Result<(), UploadError> {
        if (self.files_left, self.bytes_left) != (0, 0) {
            return Err(UploadError::Incomplete);
        }
        Ok(rustix::fs::syncfs(&self.root)?)
    }

    /// Keeps it from now on, because a server uses it.
    pub fn keep(mut self) {
        self.is_kept = true;
    }
}

impl Drop for Upload {
    fn drop(&mut self) {
        if !self.is_kept {
            delete(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        ffi::OsStr,
        fs,
        io::{self, Write},
        os::unix::{ffi::OsStrExt, fs::PermissionsExt, fs::symlink, net::UnixListener},
        path::{Path, PathBuf},
    };

    use tempfile::TempDir;

    use super::*;
    use crate::site::SiteFolder;

    fn path(text: &str) -> SitePath {
        text.to_owned().try_into().unwrap()
    }

    fn uploads() -> (TempDir, Uploads) {
        let state = tempfile::tempdir().unwrap();
        let uploads = Uploads::new(state.path().join("sayw/websites"));
        (state, uploads)
    }

    fn write(upload: &mut Upload, file: &str, text: &str) -> Result<(), UploadError> {
        let size = text.len().try_into().unwrap();
        let mut file = upload.create(&path(file), size)?;
        file.write_all(text.as_bytes()).unwrap();
        Ok(())
    }

    /// A website of one page, up to the point where a server uses it.
    fn sent(uploads: &Uploads, name: &str, text: &str) -> Upload {
        let bytes = text.len().try_into().unwrap();
        let mut upload = uploads.begin(&name.parse().unwrap(), 1, bytes).unwrap();
        write(&mut upload, "index.html", text).unwrap();
        upload.finish().unwrap();
        upload
    }

    #[test]
    fn a_path_leads_only_to_what_visitors_may_see() {
        let nested = |folders: usize| vec!["a"; folders].join("/");
        for good in [
            "index.html",
            "css/style.css",
            ".well-known/security.txt",
            "a b/caf\u{e9}.txt",
            "a..b/c.",
            &nested(32),
        ] {
            assert_eq!(path(good).as_str(), good);
        }
        for bad in [
            "",
            "/",
            "/etc/passwd",
            "..",
            "../secret.txt",
            "blog/../../secret.txt",
            "blog/./index.html",
            "./index.html",
            "blog//index.html",
            "blog/",
            ".env",
            ".git/config",
            "blog/.env",
            "blog/.well-known/x",
            "server.key",
            "keys.pem/index.html",
            "ID_RSA",
            "a\\b",
            "a\nb",
            "a\0b",
            "a\u{1b}[2Jb",
            "..a",
            &nested(33),
            &"x".repeat(256),
            &["x".repeat(200).as_str(); 6].join("/"),
        ] {
            assert_eq!(
                SitePath::try_from(bad.to_owned()),
                Err(InvalidPath),
                "{bad:?}"
            );
        }
    }

    /// A folder with everything in it that must stay on this device.
    #[test]
    fn a_website_is_sent_without_what_visitors_never_see() {
        let outer = tempfile::tempdir().unwrap();
        let site = outer.path().join("site");
        let secret = outer.path().join("secret.txt");
        fs::write(&secret, "PRIVATE").unwrap();
        for folder in [".git", ".well-known", "a b", "css/.cache", "empty", "keys"] {
            fs::create_dir_all(site.join(folder)).unwrap();
        }
        for file in [
            "index.html",
            "a b/caf\u{e9}.txt",
            "css/style.css",
            ".well-known/security.txt",
            ".env",
            ".git/config",
            "css/.cache/x",
            "keys/server.PEM",
            "id_ed25519.pub",
        ] {
            fs::write(site.join(file), file).unwrap();
        }
        fs::write(site.join(OsStr::from_bytes(b"\xff.txt")), "").unwrap();
        fs::write(site.join("two\nlines.txt"), "").unwrap();
        symlink(&secret, site.join("link.txt")).unwrap();
        symlink(outer.path(), site.join("up")).unwrap();
        let _socket = UnixListener::bind(site.join("socket")).unwrap();

        let folder = SiteFolder::open(&site).unwrap();
        let Contents { files, left_out } = folder.contents().unwrap();
        let expected = [
            ".well-known/security.txt",
            "a b/caf\u{e9}.txt",
            "css/style.css",
            "index.html",
        ];
        let length = |file: &str| file.len().try_into().unwrap();
        let expected = expected.map(|file| (path(file), length(file)));
        assert_eq!(files, expected);
        let odd = Path::new(OsStr::from_bytes(b"\xff.txt"));
        let expected = [
            ".env",
            ".git",
            "css/.cache",
            "id_ed25519.pub",
            "keys/server.PEM",
            "link.txt",
            "socket",
            "two\nlines.txt",
            "up",
        ];
        let expected: Vec<&Path> = expected.iter().map(Path::new).chain([odd]).collect();
        assert_eq!(left_out, expected);

        for (file, _) in &files {
            let contents = io::read_to_string(folder.open_file(file).unwrap()).unwrap();
            assert_eq!(contents, file.as_str());
        }
        // It may have been swapped for a link in the meantime.
        fs::remove_file(site.join("css/style.css")).unwrap();
        symlink(&secret, site.join("css/style.css")).unwrap();
        folder.open_file(&path("css/style.css")).unwrap_err();
        folder.open_file(&path("css")).unwrap_err();
    }

    #[test]
    fn what_arrives_is_a_private_website() {
        let (state, uploads) = uploads();
        let name = "my-site".parse().unwrap();
        let mut upload = uploads.begin(&name, 3, 12).unwrap();
        write(&mut upload, "blog/2026/post.html", "a post").unwrap();
        write(&mut upload, "index.html", "home").unwrap();
        write(&mut upload, "blog/x", "xx").unwrap();
        upload.finish().unwrap();
        let folder = upload.path().to_path_buf();
        assert!(folder.ends_with("sayw/websites/my-site/1"));
        upload.keep();

        let site = SiteFolder::open(&folder).unwrap();
        let files = site.contents().unwrap().files;
        let expected = [("blog/2026/post.html", 6), ("blog/x", 2), ("index.html", 4)];
        assert_eq!(files, expected.map(|(file, size)| (path(file), size)));
        let mode = |file: &Path| fs::metadata(file).unwrap().permissions().mode() & 0o777;
        for part in ["sayw", "sayw/websites", "sayw/websites/my-site"] {
            assert_eq!(mode(&state.path().join(part)), 0o700, "{part}");
        }
        for (part, expected) in [("", 0o700), ("blog", 0o700), ("blog/x", 0o600)] {
            assert_eq!(mode(&folder.join(part)), expected, "{part}");
        }
    }

    #[test]
    fn a_website_that_did_not_arrive_in_full_leaves_nothing() {
        let (state, uploads) = uploads();
        let websites = state.path().join("sayw/websites");
        let name = "my-site".parse().unwrap();
        let is_empty = || fs::read_dir(&websites).unwrap().next().is_none();
        for (files, bytes) in [(2, 4), (1, 5)] {
            let mut upload = uploads.begin(&name, files, bytes).unwrap();
            write(&mut upload, "index.html", "home").unwrap();
            let error = upload.finish().unwrap_err();
            assert!(matches!(error, UploadError::Incomplete), "{error}");
            assert!(!is_empty());
            drop(upload);
            assert!(is_empty());
        }
        // The same if it can't be used.
        drop(sent(&uploads, "my-site", "home"));
        assert!(is_empty());
    }

    #[test]
    fn no_more_arrives_than_was_agreed() {
        let (_state, uploads) = uploads();
        let name = "my-site".parse().unwrap();
        let mut upload = uploads.begin(&name, 2, 10).unwrap();
        for (file, text) in [("a", "12345678901"), ("b", "")] {
            let result = write(&mut upload, file, text);
            assert_eq!(result.is_ok(), text.is_empty(), "{file}");
        }
        write(&mut upload, "c", "1234567890").unwrap();
        write(&mut upload, "d", "").unwrap_err();

        let error = uploads.begin(&name, MAX_FILES + 1, 10).unwrap_err();
        assert!(error.to_string().contains("50000 files"), "{error}");
        let error = uploads.begin(&name, 1, u64::MAX).unwrap_err();
        assert!(matches!(error, UploadError::TooBig { .. }), "{error}");
        assert!(error.to_string().contains("of storage"), "{error}");
    }

    /// Without it, neither this device nor its other servers can save anything.
    #[test]
    fn some_storage_always_stays_free() {
        let (state, uploads) = uploads();
        let disk = rustix::fs::statvfs(state.path()).unwrap();
        let free = disk.f_bavail.checked_mul(disk.f_frsize).unwrap();
        // Other programs use the same disk, so this can't be exact.
        let nearly_all = free.saturating_sub(512 << 20);
        let error = uploads
            .begin(&"my-site".parse().unwrap(), 1, nearly_all)
            .unwrap_err();
        assert!(matches!(error, UploadError::TooBig { .. }), "{error}");
    }

    #[test]
    fn a_file_never_takes_the_place_of_something_else() {
        let (state, uploads) = uploads();
        let secret = state.path().join("secret");
        fs::create_dir(&secret).unwrap();
        let mut upload = uploads.begin(&"my-site".parse().unwrap(), 20, 100).unwrap();
        write(&mut upload, "a/b", "first").unwrap();
        write(&mut upload, "a/b", "second").unwrap_err();
        write(&mut upload, "a/b/c", "below a file").unwrap_err();
        write(&mut upload, "a", "over a folder").unwrap_err();
        assert_eq!(fs::read(upload.path().join("a/b")).unwrap(), b"first");

        // There is no way to send a link. If there were one, it wouldn't be followed.
        symlink(&secret, upload.path().join("link")).unwrap();
        symlink(secret.join("new"), upload.path().join("new")).unwrap();
        for file in ["link/x", "link/x/y", "link", "new"] {
            write(&mut upload, file, "x").unwrap_err();
        }
        assert_eq!(fs::read_dir(&secret).unwrap().count(), 0);
    }

    #[test]
    fn each_version_has_a_folder_of_its_own() {
        let (state, uploads) = uploads();
        let one = sent(&uploads, "my-site", "one");
        let two = sent(&uploads, "my-site", "two");
        let other = sent(&uploads, "other", "other");
        let folder = |upload: &Upload| upload.path().to_path_buf();
        let [first, second, other_folder] = [&one, &two, &other].map(folder);
        assert!(second.ends_with("my-site/2"), "{}", second.display());
        for upload in [one, two, other] {
            upload.keep();
        }
        let own = tempfile::tempdir().unwrap();
        let nested = first.join("sayw/websites/my-site/1");
        fs::create_dir_all(&nested).unwrap();
        for foreign in [
            own.path(),
            &nested,
            &first.join("blog"),
            first.parent().unwrap(),
            state.path(),
            &state.path().join("sayw/websites"),
            Path::new("/"),
            Path::new(""),
        ] {
            assert!(!uploads.hold(foreign), "{}", foreign.display());
            uploads.delete(foreign);
        }
        assert!(uploads.hold(&first) && nested.exists() && own.path().exists());

        // The user's own website is in use too, and stays.
        uploads.tidy(&[second.clone(), own.path().to_path_buf()]);
        assert!(!first.exists() && second.exists() && !other_folder.exists());
        assert!(own.path().exists());
        let three = sent(&uploads, "my-site", "three");
        assert!(three.path().ends_with("my-site/3"));
        drop(three);
        uploads.delete(&second);
        assert_eq!(
            fs::read_dir(state.path().join("sayw/websites"))
                .unwrap()
                .count(),
            0
        );
        // There may be no such folder at all.
        Uploads::new(PathBuf::from("/nope/sayw/websites")).tidy(&[]);
    }

    /// Several devices may send one at the same moment, and some of them give up.
    #[test]
    fn uploads_at_the_same_time_do_not_get_in_each_others_way() {
        let (_state, uploads) = uploads();
        let arrive = |sender: usize| {
            for round in 0..20 {
                let text = format!("{sender} {round}");
                let upload = sent(&uploads, "my-site", &text);
                let arrived = fs::read_to_string(upload.path().join("index.html"));
                assert_eq!(arrived.unwrap(), text);
            }
        };
        std::thread::scope(|scope| {
            for sender in 0..8 {
                scope.spawn(move || arrive(sender));
            }
        });
    }
}
