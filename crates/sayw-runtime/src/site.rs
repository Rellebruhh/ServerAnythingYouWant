//! Serves a website folder, and nothing outside it.

use std::{
    fmt, fs,
    io::{self, Seek, SeekFrom},
    ops::Range,
    os::{fd::OwnedFd, unix::fs::MetadataExt},
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Router,
    body::Body,
    extract::State,
    http::{HeaderMap, HeaderName, Method, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use rustix::{
    fs::{Mode, OFlags, ResolveFlags},
    io::Errno,
};
use tokio::{io::AsyncReadExt, task::spawn_blocking};
use tokio_util::io::ReaderStream;

use crate::{
    server::ServerName,
    upload,
    visitors::{self, Door, Limits},
};

/// What the visitors of one website may take up together. Browsers open up to six
/// connections each.
const LIMITS: Limits = Limits {
    connections: 256,
    patience: Duration::from_secs(30),
};

/// Characters that may appear as they are in a redirect address.
const URL_SAFE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Folders that belong to the system, never to a website.
const SYSTEM_FOLDERS: [&str; 7] = ["/boot", "/dev", "/etc", "/proc", "/root", "/run", "/sys"];

/// A folder that is safe to serve as a website.
#[derive(Debug)]
pub struct SiteFolder {
    path: PathBuf,
    root: OwnedFd,
}

/// Why a folder can't be served.
#[derive(Debug)]
pub enum SiteError {
    /// The folder couldn't be opened.
    Open(PathBuf, io::Error),
    /// The folder holds far more than a website, such as a home folder.
    TooBroad(PathBuf),
    /// The folder has no `index.html`, so visitors would see an error.
    NoIndex(PathBuf),
}

impl fmt::Display for SiteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(path, error) => write!(f, "couldn't open {}: {error}", path.display()),
            Self::TooBroad(path) => write!(
                f,
                "{} holds more than a website, so sharing it could expose private files. \
                 Choose the website's own folder",
                path.display()
            ),
            Self::NoIndex(path) => {
                write!(
                    f,
                    "{} has no index.html, so there is no page to show",
                    path.display()
                )
            }
        }
    }
}

impl std::error::Error for SiteError {}

/// What a web address points to.
enum Found {
    File {
        file: fs::File,
        name: PathBuf,
    },
    /// A folder address without its closing slash, and the address to use instead.
    Folder {
        address: String,
    },
}

impl SiteFolder {
    /// Opens a website folder.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be opened, has no `index.html`, or
    /// is a system or home folder that would publish far more than a website.
    pub fn open(path: &Path) -> Result<Self, SiteError> {
        Self::open_with_home(path, std::env::home_dir().as_deref())
    }

    fn open_with_home(path: &Path, home: Option<&Path>) -> Result<Self, SiteError> {
        let cant_open = |error| SiteError::Open(path.to_path_buf(), error);
        // Resolve links first, so a shortcut to a home folder is recognised.
        let path = path.canonicalize().map_err(cant_open)?;
        let home = home.and_then(|home| home.canonicalize().ok());
        if is_too_broad(&path, home.as_deref()) {
            return Err(SiteError::TooBroad(path));
        }
        let flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::RDONLY;
        let root = rustix::fs::open(&path, flags, Mode::empty())
            .map_err(|error| cant_open(error.into()))?;
        let folder = Self { path, root };
        match folder.open_inside(Path::new("index.html")) {
            Ok(_) => Ok(folder),
            Err(Errno::NOENT) => Err(SiteError::NoIndex(folder.path)),
            Err(error) => Err(SiteError::Open(
                folder.path.join("index.html"),
                error.into(),
            )),
        }
    }

    /// The folder's full path.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Opens a path inside the folder. The kernel refuses to leave the folder or
    /// to follow links, so a file swapped for a link mid-request is refused too.
    pub(crate) fn open_inside(&self, path: &Path) -> Result<fs::File, Errno> {
        // Without NONBLOCK, opening a named pipe would wait forever.
        let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
        let stay_inside =
            ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS;
        rustix::fs::openat2(&self.root, path, flags, Mode::empty(), stay_inside).map(fs::File::from)
    }

    fn find(&self, url_path: &str) -> Option<Found> {
        let mut name = published_path(url_path)?;
        let is_root = name.as_os_str().is_empty();
        if is_root || url_path.ends_with('/') {
            name.push("index.html");
        }
        let file = self.open_inside(&name).ok()?;
        let kind = file.metadata().ok()?.file_type();
        if kind.is_file() {
            return Some(Found::File { file, name });
        }
        // Built from the checked path, so it can't point at another website.
        kind.is_dir().then(|| {
            let address = name.iter().fold(String::from("/"), |address, part| {
                format!(
                    "{address}{}/",
                    utf8_percent_encode(&part.to_string_lossy(), URL_SAFE)
                )
            });
            Found::Folder { address }
        })
    }
}

/// What a visitor gets, for the tests in `fuzz`.
#[cfg(feature = "fuzzing")]
#[derive(Debug)]
pub enum Answer {
    /// Everything in this file.
    File(fs::File),
    /// Another address to use instead.
    Elsewhere(String),
}

#[cfg(feature = "fuzzing")]
impl SiteFolder {
    /// What is at a web address.
    #[must_use]
    pub fn look(&self, url_path: &str) -> Option<Answer> {
        Some(match self.find(url_path)? {
            Found::File { file, .. } => Answer::File(file),
            Found::Folder { address } => Answer::Elsewhere(address),
        })
    }
}

fn is_too_broad(path: &Path, home: Option<&Path>) -> bool {
    // `/` itself and the folders directly inside it, such as `/home`.
    let is_top_level = path.components().count() <= 2;
    let is_system = SYSTEM_FOLDERS.iter().any(|folder| path.starts_with(folder));
    let exposes_home = home.is_some_and(|home| {
        let is_settings = path.strip_prefix(home).is_ok_and(|inside| {
            // `~/.ssh` is private, but `~/blog/.output` is a normal build folder.
            inside
                .iter()
                .next()
                .is_some_and(|first| first.to_string_lossy().starts_with('.'))
        });
        home.starts_with(path) || is_settings
    });
    // Websites that another device has sent are kept in a hidden folder.
    is_top_level || is_system || (exposes_home && !upload::is_version(path))
}

/// Turns a web address into a path inside the site, or `None` if it isn't
/// something a website should publish.
fn published_path(url_path: &str) -> Option<PathBuf> {
    let decoded = percent_decode_str(url_path).decode_utf8().ok()?;
    if decoded.contains(|c: char| c.is_control() || c == '\\') {
        return None;
    }
    let path: PathBuf = decoded.split('/').filter(|part| !part.is_empty()).collect();
    let mut parts = path.components().enumerate();
    parts
        .all(|(depth, part)| match part {
            Component::Normal(name) => name
                .to_str()
                .is_some_and(|name| is_publishable(name, depth)),
            _ => false,
        })
        .then_some(path)
}

/// Hidden files and private keys are often left in a website folder by mistake.
pub(crate) fn is_publishable(name: &str, depth: usize) -> bool {
    const KEY_ENDINGS: [&str; 8] = ["jks", "kdbx", "key", "keystore", "p12", "pem", "pfx", "ppk"];
    const KEY_NAMES: [&str; 4] = ["id_dsa", "id_ecdsa", "id_ed25519", "id_rsa"];

    if name.starts_with('.') {
        // The one hidden folder that websites are meant to publish.
        return depth == 0 && name == ".well-known";
    }
    let name = name.to_ascii_lowercase();
    let is_key = name
        .rsplit_once('.')
        .is_some_and(|(_, ending)| KEY_ENDINGS.contains(&ending))
        || KEY_NAMES.iter().any(|key| name.starts_with(key));
    !is_key
}

#[derive(Clone)]
struct Site {
    folder: Arc<SiteFolder>,
    name: Arc<ServerName>,
}

/// Whether this is an address of the site. Without this check, any web page could point
/// its own domain at this device and read the site through the browser. Nobody can do
/// that with these addresses. They always mean the device itself, or belong to Tailscale.
///
/// The port may differ, because on a paired device the site has a port of its own.
fn is_address_of(name: &ServerName, host: &str) -> bool {
    let host = host.rsplit_once(':').map_or(host, |(host, _port)| host);
    let site = host.strip_suffix(".localhost").map(|site| {
        // A paired device puts this device's name in front, as in `laptop--my-site`.
        site.rsplit_once("--").map_or(site, |(_device, site)| site)
    });
    // Tailscale chooses the public address, and its owner can change it there.
    let is_public = host.ends_with(".ts.net");
    host == "127.0.0.1" || site == Some(name.as_str()) || is_public
}

/// Serves the folder until the task is dropped. It answers only to its own
/// address, and to `127.0.0.1` for programs that can't look up that address.
///
/// # Errors
///
/// Returns an error if the port stops working.
pub async fn serve(folder: SiteFolder, name: ServerName, door: Door) -> io::Result<()> {
    let site = Site {
        folder: Arc::new(folder),
        name: Arc::new(name),
    };
    let app = Router::new().fallback(answer).with_state(site);
    visitors::serve(door, app, LIMITS).await
}

async fn answer(
    State(Site { folder, name }): State<Site>,
    method: Method,
    uri: Uri,
    mut headers: HeaderMap,
) -> Response {
    let host = headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok());
    if !host.is_some_and(|host| is_address_of(&name, host)) {
        return (StatusCode::MISDIRECTED_REQUEST, "Unknown address\n").into_response();
    }
    if method != Method::GET && method != Method::HEAD {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(header::ALLOW, "GET, HEAD")],
        )
            .into_response();
    }
    if method == Method::HEAD {
        // A question about a file is about all of it.
        headers.remove(header::RANGE);
    }
    match find(&folder, uri.path()).await {
        Some(Found::File { file, name }) => send_file(StatusCode::OK, file, &name, &headers),
        Some(Found::Folder { address }) => (
            StatusCode::PERMANENT_REDIRECT,
            [(header::LOCATION, address)],
        )
            .into_response(),
        None => match find(&folder, "/404.html").await {
            Some(Found::File { file, name }) => {
                send_file(StatusCode::NOT_FOUND, file, &name, &HeaderMap::new())
            }
            _ => not_found(),
        },
    }
}

async fn find(folder: &Arc<SiteFolder>, url_path: &str) -> Option<Found> {
    let folder = Arc::clone(folder);
    let url_path = url_path.to_owned();
    spawn_blocking(move || folder.find(&url_path)).await.ok()?
}

fn send_file(status: StatusCode, mut file: fs::File, name: &Path, request: &HeaderMap) -> Response {
    let Ok(details) = file.metadata() else {
        return not_found();
    };
    let size = details.len();
    let tag = format!(
        "\"{:x}-{:x}-{size:x}\"",
        details.mtime(),
        details.mtime_nsec()
    );
    let headers: [(HeaderName, String); 4] = [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        (header::CACHE_CONTROL, "no-cache".to_owned()),
        (header::ETAG, tag.clone()),
        (header::ACCEPT_RANGES, "bytes".to_owned()),
    ];
    if request
        .get(header::IF_NONE_MATCH)
        .is_some_and(|known| known == tag.as_str())
    {
        return (StatusCode::NOT_MODIFIED, headers).into_response();
    }
    let part = wanted_part(request, &tag, size);
    if part.as_ref().is_some_and(Range::is_empty) {
        let about_file = [(header::CONTENT_RANGE, format!("bytes */{size}"))];
        return (StatusCode::RANGE_NOT_SATISFIABLE, headers, about_file).into_response();
    }
    let Range { start, end } = part.clone().unwrap_or(0..size);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return not_found();
    }
    let length = end.saturating_sub(start);
    // Stops at the promised size, even if the file grows while being sent.
    let contents = tokio::fs::File::from_std(file).take(length);
    let body = Body::from_stream(ReaderStream::with_capacity(contents, 64 * 1024));
    let about_body = [
        (header::CONTENT_TYPE, content_type(name).to_owned()),
        (header::CONTENT_LENGTH, length.to_string()),
    ];
    if part.is_none() {
        return (status, headers, about_body, body).into_response();
    }
    let last = end.saturating_sub(1);
    let about_part = [(
        header::CONTENT_RANGE,
        format!("bytes {start}-{last}/{size}"),
    )];
    let status = StatusCode::PARTIAL_CONTENT;
    (status, headers, about_body, about_part, body).into_response()
}

/// The part of a file that a visitor asks for, such as `bytes=0-99`. It is empty if the
/// file has no such part, and missing if the visitor wants everything.
fn wanted_part(request: &HeaderMap, tag: &str, size: u64) -> Option<Range<u64>> {
    if request
        .get(header::IF_RANGE)
        .is_some_and(|known| known != tag)
    {
        // The visitor already has a part of an older version.
        return None;
    }
    let range = request.get(header::RANGE)?.to_str().ok()?;
    let (unit, range) = range.split_once('=')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let number = |digits: &str| -> Option<u64> {
        // `parse` alone would also accept a plus sign.
        let is_number = digits.bytes().all(|digit| digit.is_ascii_digit());
        is_number.then(|| digits.parse().ok())?
    };
    let (first, last) = range.split_once('-')?;
    if first.is_empty() {
        // As in `-100`, for the last 100.
        return Some(size.saturating_sub(number(last)?)..size);
    }
    let first = number(first)?;
    let last = if last.is_empty() {
        u64::MAX
    } else {
        number(last)?
    };
    (first <= last).then(|| first.min(size)..last.saturating_add(1).min(size))
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, "Page not found\n").into_response()
}

fn content_type(name: &Path) -> &'static str {
    let ending = name
        .extension()
        .and_then(|ending| ending.to_str())
        .unwrap_or_default();
    match ending.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "txt" | "md" => "text/plain; charset=utf-8",
        "xml" => "text/xml; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "wasm" => "application/wasm",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "a wrong sum in a test only fails the test"
)]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use tempfile::TempDir;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpStream,
    };

    use super::*;

    /// `outer/site` is published. `outer/private.txt` must never be.
    fn website() -> TempDir {
        let outer = tempfile::tempdir().unwrap();
        fs::write(outer.path().join("private.txt"), "PRIVATE").unwrap();
        let site = outer.path().join("site");
        for folder in ["blog", ".git", ".well-known", "a b", "empty"] {
            fs::create_dir_all(site.join(folder)).unwrap();
        }
        for (file, contents) in [
            ("index.html", "<h1>Home</h1>"),
            ("style.css", "body{}"),
            ("a b/caf\u{e9}.txt", "coffee"),
            ("blog/index.html", "<h1>Blog</h1>"),
            (".well-known/security.txt", "Contact: me"),
            (".env", "PRIVATE"),
            (".git/config", "PRIVATE"),
            ("blog/.env.local", "PRIVATE"),
            ("server.key", "PRIVATE"),
            ("CERT.PEM", "PRIVATE"),
            ("id_ed25519", "PRIVATE"),
            ("passwords.kdbx", "PRIVATE"),
        ] {
            fs::write(site.join(file), contents).unwrap();
        }
        symlink("../private.txt", site.join("link-out.txt")).unwrap();
        symlink(".env", site.join("link-to-env.txt")).unwrap();
        symlink("..", site.join("link-up")).unwrap();
        outer
    }

    /// Sends the request exactly as written, because real clients tidy up paths.
    /// Failed tests don't print the reply, which could hold anything.
    async fn send(outer: &TempDir, request: &str) -> String {
        let folder = SiteFolder::open(&outer.path().join("site")).unwrap();
        let door = Door::open("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = door.address().unwrap();
        let server = tokio::spawn(serve(folder, "my-site".parse().unwrap(), door));
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = request
            .replace("SITE", &address.to_string())
            .replace("PORT", &address.port().to_string());
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut reply = String::new();
        stream.read_to_string(&mut reply).await.unwrap();
        server.abort();
        reply
    }

    async fn get(outer: &TempDir, path: &str) -> String {
        send(
            outer,
            &format!("GET {path} HTTP/1.1\r\nHost: SITE\r\nConnection: close\r\n\r\n"),
        )
        .await
    }

    #[tokio::test]
    async fn serves_pages_with_the_right_type() {
        let site = website();
        for (path, content_type, body) in [
            ("/", "text/html; charset=utf-8", "<h1>Home</h1>"),
            ("/index.html", "text/html; charset=utf-8", "<h1>Home</h1>"),
            ("/style.css?v=2", "text/css; charset=utf-8", "body{}"),
            ("/blog/", "text/html; charset=utf-8", "<h1>Blog</h1>"),
            (
                "/a%20b/caf%C3%A9.txt",
                "text/plain; charset=utf-8",
                "coffee",
            ),
            (
                "/.well-known/security.txt",
                "text/plain; charset=utf-8",
                "Contact: me",
            ),
        ] {
            let reply = get(&site, path).await;
            assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"), "{path}");
            assert!(reply.contains(&format!("content-type: {content_type}\r\n")));
            assert!(reply.contains("x-content-type-options: nosniff\r\n"));
            assert!(reply.contains(&format!("content-length: {}\r\n", body.len())));
            assert!(reply.ends_with(&format!("\r\n\r\n{body}")), "{path}");
        }
    }

    #[tokio::test]
    async fn nothing_outside_the_folder_can_be_read() {
        let site = website();
        for path in [
            "/../private.txt",
            "/blog/../../private.txt",
            "/%2e%2e/private.txt",
            "/..%2fprivate.txt",
            "/%2e%2e%2fprivate.txt",
            "/..%5cprivate.txt",
            "/link-out.txt",
            "/link-up/private.txt",
            "/link-up/site/index.html",
            "//etc/passwd",
            "/%2fetc/passwd",
            "/index.html%00.txt",
            "/%ff",
        ] {
            let reply = get(&site, path).await;
            assert!(reply.starts_with("HTTP/1.1 404 "), "{path}");
            assert!(
                !reply.contains("PRIVATE") && !reply.contains("root:"),
                "{path}"
            );
        }
    }

    #[test]
    fn no_combination_of_hostile_fragments_reaches_private_files() {
        const PARTS: [&str; 16] = [
            "..",
            ".",
            "%2e%2e",
            "%2e",
            "/",
            "//",
            "%2f",
            "%5c",
            "%00",
            "blog",
            "link-up",
            "link-out.txt",
            "private.txt",
            ".env",
            ".git",
            "config",
        ];
        let outer = website();
        let folder = SiteFolder::open(&outer.path().join("site")).unwrap();
        let mut tried = 0;
        for combination in 0..PARTS.len().pow(4) {
            let path = (0..4).fold(String::from("/"), |path, place| {
                path + PARTS[combination / PARTS.len().pow(place) % PARTS.len()]
            });
            if let Some(Found::File { mut file, .. }) = folder.find(&path) {
                let contents = io::read_to_string(&mut file).unwrap();
                assert!(!contents.contains("PRIVATE"), "{path}");
            }
            tried += 1;
        }
        assert_eq!(tried, 65_536);
    }

    #[tokio::test]
    async fn secrets_inside_the_folder_are_not_published() {
        let site = website();
        for path in [
            "/.env",
            "/%2eenv",
            "/.git/config",
            "/blog/.env.local",
            "/server.key",
            "/CERT.PEM",
            "/id_ed25519",
            "/passwords.kdbx",
            "/link-to-env.txt",
        ] {
            let reply = get(&site, path).await;
            assert!(reply.starts_with("HTTP/1.1 404 "), "{path}");
            assert!(!reply.contains("PRIVATE"), "{path}");
        }
    }

    #[tokio::test]
    async fn folders_redirect_only_within_the_site() {
        let site = website();
        let reply = get(&site, "/blog").await;
        assert!(reply.starts_with("HTTP/1.1 308 "));
        assert!(reply.contains("location: /blog/\r\n"));

        // `//blog/` would send the visitor to another website called "blog".
        let reply = get(&site, "//blog").await;
        assert!(!reply.contains("location: //"));

        let reply = get(&site, "/a%20b").await;
        assert!(reply.contains("location: /a%20b/\r\n"));
        assert!(get(&site, "/empty/").await.starts_with("HTTP/1.1 404 "));
    }

    #[tokio::test]
    async fn a_missing_page_uses_the_sites_own_404_page() {
        let site = website();
        assert!(
            get(&site, "/nope")
                .await
                .ends_with("\r\n\r\nPage not found\n")
        );
        fs::write(site.path().join("site/404.html"), "<h1>Lost?</h1>").unwrap();
        let reply = get(&site, "/nope").await;
        assert!(reply.starts_with("HTTP/1.1 404 "));
        assert!(reply.ends_with("<h1>Lost?</h1>"));
    }

    #[tokio::test]
    async fn another_website_cannot_read_a_private_site_through_the_browser() {
        // A web page can point its own domain at 127.0.0.1. The browser then sends
        // that domain as the host, which gives the trick away.
        let site = website();
        for host in [
            "Host: evil.example",
            "Host: evil.example:80",
            "Host: my-site",
            "Host: my-site.evil.example:PORT",
            "Host: my-site.localhost.evil.example:PORT",
            "Host: laptop--my-site.evil.example:PORT",
            "Host: 127.0.0.1.evil.example:PORT",
            "Host: localhost:PORT",
            // The addresses of other servers, on this device and on a paired one.
            "Host: other-site.localhost:PORT",
            "Host: laptop--other-site.localhost:PORT",
            "Host: my-site--other-site.localhost:PORT",
            // Nearly the address of a public website.
            "Host: my-site.tail1234.ts.net.evil.example",
            "Host: my-site.evil-ts.net",
            "Host: ts.net",
            "X: y",
        ] {
            let request = format!("GET / HTTP/1.1\r\n{host}\r\nConnection: close\r\n\r\n");
            let reply = send(&site, &request).await;
            assert!(!reply.starts_with("HTTP/1.1 200 "), "{host}");
            assert!(!reply.contains("Home"), "{host}");
        }
        for host in [
            "my-site.localhost:PORT",
            "127.0.0.1:PORT",
            // What a paired device calls the site, on a port of its own.
            "laptop--my-site.localhost:8500",
            "127.0.0.1:8500",
            // Its public address. Tailscale adds a number if the name is taken.
            "my-site.tail1234.ts.net",
            "my-site-1.tail1234.ts.net:443",
        ] {
            let request = format!("GET / HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
            let reply = send(&site, &request).await;
            assert!(reply.starts_with("HTTP/1.1 200 "), "{host}");
        }
    }

    #[tokio::test]
    async fn small_pages_are_sent_without_waiting() {
        // By default the network layer may hold back a small page for about 40 ms.
        let outer = website();
        let folder = SiteFolder::open(&outer.path().join("site")).unwrap();
        let door = Door::open("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = door.address().unwrap();
        let server = tokio::spawn(serve(folder, "my-site".parse().unwrap(), door));
        let mut stream = TcpStream::connect(address).await.unwrap();
        let request = format!("GET / HTTP/1.1\r\nHost: {address}\r\n\r\n");
        let started = std::time::Instant::now();
        for _ in 0..25 {
            stream.write_all(request.as_bytes()).await.unwrap();
            let mut reply = Vec::new();
            while !reply.ends_with(b"<h1>Home</h1>") {
                assert_ne!(stream.read_buf(&mut reply).await.unwrap(), 0);
            }
        }
        server.abort();
        assert!(
            started.elapsed().as_millis() < 500,
            "{:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn only_reading_is_allowed() {
        let site = website();
        let reply = send(
            &site,
            "HEAD / HTTP/1.1\r\nHost: SITE\r\nConnection: close\r\n\r\n",
        )
        .await;
        assert!(reply.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(reply.contains("content-length: 13\r\n"));
        assert!(reply.ends_with("\r\n\r\n"));
        for method in ["POST", "PUT", "DELETE"] {
            let request = format!("{method} / HTTP/1.1\r\nHost: SITE\r\nConnection: close\r\n\r\n");
            let reply = send(&site, &request).await;
            assert!(reply.starts_with("HTTP/1.1 405 "), "{method}");
        }
    }

    #[tokio::test]
    async fn unchanged_files_are_not_sent_twice() {
        let site = website();
        let first = get(&site, "/style.css").await;
        let tag = first
            .lines()
            .find_map(|line| line.strip_prefix("etag: "))
            .unwrap();
        let again = |tag: &str| {
            format!(
                "GET /style.css HTTP/1.1\r\nHost: SITE\r\nIf-None-Match: {tag}\r\n\
                 Connection: close\r\n\r\n"
            )
        };
        let reply = send(&site, &again(tag)).await;
        assert!(reply.starts_with("HTTP/1.1 304 "));
        assert!(!reply.contains("body{}"));
        assert!(
            send(&site, &again("\"old\""))
                .await
                .starts_with("HTTP/1.1 200 ")
        );
    }

    #[tokio::test]
    async fn a_part_of_a_file_can_be_asked_for() {
        // Browsers do so to skip through a video, and to continue a download. Safari
        // plays no videos without it.
        let site = website();
        fs::write(site.path().join("site/film.mp4"), "0123456789").unwrap();
        fs::write(site.path().join("site/empty.mp4"), "").unwrap();
        let ask = async |method: &str, file: &str, more: &str| {
            let request = format!(
                "{method} /{file} HTTP/1.1\r\nHost: SITE\r\n{more}Connection: close\r\n\r\n"
            );
            send(&site, &request).await
        };
        let whole = ask("GET", "film.mp4", "").await;
        assert!(whole.contains("accept-ranges: bytes\r\n"));
        let tag = whole.lines().find_map(|line| line.strip_prefix("etag: "));
        let tag = tag.unwrap();

        for (range, about, part) in [
            ("bytes=2-5", "2-5", "2345"),
            ("bytes=0-0", "0-0", "0"),
            ("bytes=7-", "7-9", "789"),
            ("bytes=-3", "7-9", "789"),
            ("bytes=8-99", "8-9", "89"),
            ("bytes=-99", "0-9", "0123456789"),
            ("Bytes=0-18446744073709551615", "0-9", "0123456789"),
        ] {
            let reply = ask("GET", "film.mp4", &format!("Range: {range}\r\n")).await;
            assert!(reply.starts_with("HTTP/1.1 206 "), "{range}");
            let about = format!("content-range: bytes {about}/10\r\n");
            assert!(reply.contains(&about), "{range}");
            assert!(reply.contains(&format!("content-length: {}\r\n", part.len())));
            assert!(reply.contains("content-type: video/mp4\r\n"), "{range}");
            assert!(reply.ends_with(&format!("\r\n\r\n{part}")), "{range}");
        }
        for (file, range, size) in [
            ("film.mp4", "bytes=10-", 10),
            ("film.mp4", "bytes=10-12", 10),
            ("film.mp4", "bytes=-0", 10),
            ("empty.mp4", "bytes=0-", 0),
            ("empty.mp4", "bytes=-1", 0),
        ] {
            let reply = ask("GET", file, &format!("Range: {range}\r\n")).await;
            assert!(reply.starts_with("HTTP/1.1 416 "), "{range}");
            let about = format!("content-range: bytes */{size}\r\n");
            assert!(reply.contains(&about), "{range}");
        }
        // What isn't understood is ignored, and so is asking for several parts at once.
        for range in [
            "bytes=5-2",
            "bytes=a-b",
            "bytes=+1-2",
            "bytes=-",
            "bytes=",
            "bytes",
            "bytes=0-1,4-5",
            "bytes=18446744073709551616-",
            "pages=1-2",
        ] {
            let reply = ask("GET", "film.mp4", &format!("Range: {range}\r\n")).await;
            assert!(reply.starts_with("HTTP/1.1 200 "), "{range}");
            assert!(reply.ends_with("\r\n\r\n0123456789"), "{range}");
        }

        // A download can only continue if the file is still the same.
        let part = format!("Range: bytes=2-5\r\nIf-Range: {tag}\r\n");
        let reply = ask("GET", "film.mp4", &part).await;
        assert!(reply.starts_with("HTTP/1.1 206 "));
        let part = "Range: bytes=2-5\r\nIf-Range: \"old\"\r\n";
        let reply = ask("GET", "film.mp4", part).await;
        assert!(reply.starts_with("HTTP/1.1 200 "));
        assert!(reply.ends_with("\r\n\r\n0123456789"));
        let known = format!("Range: bytes=2-5\r\nIf-None-Match: {tag}\r\n");
        let reply = ask("GET", "film.mp4", &known).await;
        assert!(reply.starts_with("HTTP/1.1 304 "));

        // A question about a file is about all of it.
        let reply = ask("HEAD", "film.mp4", "Range: bytes=2-5\r\n").await;
        assert!(reply.starts_with("HTTP/1.1 200 "));
        assert!(reply.contains("content-length: 10\r\n"));
        fs::write(site.path().join("site/404.html"), "<h1>Lost?</h1>").unwrap();
        let reply = ask("GET", "nope", "Range: bytes=0-1\r\n").await;
        assert!(reply.starts_with("HTTP/1.1 404 "));
        assert!(reply.ends_with("<h1>Lost?</h1>"));
    }

    #[test]
    fn folders_that_hold_more_than_a_website_are_refused() {
        let outer = tempfile::tempdir().unwrap();
        let home = outer.path().join("home/me");
        for folder in ["Sites/blog", ".ssh"] {
            fs::create_dir_all(home.join(folder)).unwrap();
            fs::write(home.join(folder).join("index.html"), "").unwrap();
        }
        fs::write(home.join("index.html"), "").unwrap();
        let open = |path: &Path| SiteFolder::open_with_home(path, Some(&home));

        assert!(open(&home.join("Sites/blog")).is_ok());
        for path in [
            Path::new("/"),
            Path::new("/etc"),
            &home,
            home.parent().unwrap(),
        ] {
            assert!(
                matches!(open(path), Err(SiteError::TooBroad(_))),
                "{}",
                path.display()
            );
        }
        assert!(matches!(
            open(&home.join(".ssh")),
            Err(SiteError::TooBroad(_))
        ));

        symlink(&home, outer.path().join("shortcut")).unwrap();
        let shortcut = open(&outer.path().join("shortcut"));
        assert!(matches!(shortcut, Err(SiteError::TooBroad(_))));
    }

    /// They are kept in a hidden folder, and no other hidden folder can be a website.
    #[test]
    fn a_website_that_another_device_has_sent_can_be_served() {
        let home = tempfile::tempdir().unwrap();
        let open = |folder: &str| {
            let folder = home.path().join(folder);
            fs::create_dir_all(&folder).unwrap();
            fs::write(folder.join("index.html"), "").unwrap();
            SiteFolder::open_with_home(&folder, Some(home.path()))
        };
        open(".local/state/sayw/websites/my-site/12").unwrap();
        for folder in [
            ".local/state/sayw/websites/my-site",
            ".local/state/sayw/websites/my-site/12/blog",
            ".local/state/sayw/websites/my-site/x",
            ".local/state/sayw/websites/my-site/+1",
            ".local/state/sayw/websites/My Site/1",
            ".local/state/sayw/servers/my-site/1",
            ".local/state/other/websites/my-site/1",
            ".local/state/sayw",
            ".ssh",
        ] {
            let result = open(folder);
            assert!(matches!(result, Err(SiteError::TooBroad(_))), "{folder}");
        }
    }

    #[test]
    fn a_folder_without_a_home_page_is_explained() {
        let folder = tempfile::tempdir().unwrap();
        let error = SiteFolder::open(folder.path()).unwrap_err().to_string();
        assert!(error.contains("has no index.html"), "{error}");
        let error = SiteFolder::open(&folder.path().join("nope"))
            .unwrap_err()
            .to_string();
        assert!(error.contains("couldn't open"), "{error}");
    }
}
