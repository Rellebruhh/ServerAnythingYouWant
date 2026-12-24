//! What a server is: its name, what it runs and how much RAM it gets.

use std::{fmt, path::PathBuf};

use serde::{Deserialize, Serialize};

use crate::options::AppOptions;

/// A server's name. It becomes part of file and system service names, so only
/// lowercase letters, digits and single dashes inside the name are allowed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ServerName(String);

/// The name isn't allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidName;

/// The address of a container image. Short names such as `nginx` are looked up
/// on Docker Hub, so every image has one clear source.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ImageName(String);

/// The image address isn't allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidImage;

/// A folder inside the container of an app whose files can be kept, such as `/var/lib/app`.
/// Images name such folders too, so only what is safe in an option of Podman is allowed.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AppFolder(String);

/// An app can't keep files there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidFolder;

/// What a server runs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Workload {
    /// A folder of web pages.
    Site {
        /// The website's folder.
        folder: PathBuf,
    },
    /// An app in a container.
    App {
        /// Where the image came from.
        image: ImageName,
        /// The exact image contents, so an update never arrives unannounced.
        image_id: String,
        /// The port the app listens on inside its container.
        app_port: u16,
        /// The folders whose files stay when it stops. The order says which files belong to
        /// which, so new ones may only be added at the end.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        keeps: Vec<AppFolder>,
        /// How to run it, besides what its image says.
        #[serde(default, skip_serializing_if = "AppOptions::is_empty")]
        options: AppOptions,
    },
}

/// Where everyone on the internet finds a server, such as `my-site.tail1234.ts.net`.
/// Tailscale chooses it, so it may only hold what can be shown and saved safely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicAddress(String);

/// The public address isn't one of Tailscale's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPublicAddress;

/// The public link of a server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Public {
    /// Whether the user wants everyone to be able to open the server.
    pub on: bool,
    /// Where it was the last time. It stays the same when the link is turned on again.
    pub address: Option<PublicAddress>,
}

/// Everything needed to start a server again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// The server's name.
    pub name: ServerName,
    /// What it runs.
    pub workload: Workload,
    /// The most RAM it may use.
    pub ram_bytes: u64,
    /// The port on this device, reachable only from the device itself.
    pub port: u16,
    /// Whether the user wants it to run. If so, it starts again with the device.
    #[serde(default)]
    pub on: bool,
    /// Its public link. `None` if it never had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Option<Public>,
}

impl Server {
    /// Where this device finds the server, without `http://`. Browsers and Linux
    /// keep every name that ends in `.localhost` on the device itself.
    ///
    /// Each server has a name of its own, because browsers send the cookies of
    /// `127.0.0.1` to all its ports. Servers would receive each other's logins.
    #[must_use]
    pub fn address(&self) -> String {
        format!("{}.localhost:{}", self.name, self.port)
    }

    /// Whether the user wants everyone on the internet to be able to open it.
    #[must_use]
    pub fn is_public(&self) -> bool {
        self.public.as_ref().is_some_and(|public| public.on)
    }
}

/// Whether this is made of lowercase letters, digits and single dashes between them.
/// Such a name is safe in file names, service names and web addresses.
#[must_use]
pub fn is_plain(name: &str) -> bool {
    let is_word = |word: &str| {
        !word.is_empty()
            && word
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    };
    name.split('-').all(is_word)
}

impl ServerName {
    /// The longest name allowed.
    pub const MAX_CHARS: usize = 32;

    /// The name as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl ImageName {
    /// The full image address.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether the image was made on this device, so there is nothing to download.
    #[must_use]
    pub fn is_local(&self) -> bool {
        self.0.starts_with("localhost/")
    }
}

impl AppFolder {
    /// The folder as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Whether it is only for files that programs need while they run. An app could be confused
    /// if it found old ones there.
    #[must_use]
    pub fn is_temporary(&self) -> bool {
        let folder = self.0.strip_prefix("/var").unwrap_or(&self.0);
        let first = folder.split('/').nth(1);
        matches!(first, Some("run" | "tmp"))
    }
}

impl TryFrom<String> for AppFolder {
    type Error = InvalidFolder;

    fn try_from(folder: String) -> Result<Self, InvalidFolder> {
        let folder = folder.strip_suffix('/').unwrap_or(&folder);
        let inside = folder.strip_prefix('/').ok_or(InvalidFolder)?;
        let is_part = |part: &str| {
            !matches!(part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-+@".contains(&b))
        };
        let mut parts = inside.split('/');
        // Linux itself fills these.
        let is_special = matches!(parts.next(), Some("dev" | "proc" | "sys"));
        if is_special || folder.len() > 255 || !inside.split('/').all(is_part) {
            return Err(InvalidFolder);
        }
        Ok(Self(folder.to_owned()))
    }
}

impl From<AppFolder> for String {
    fn from(folder: AppFolder) -> Self {
        folder.0
    }
}

impl std::str::FromStr for AppFolder {
    type Err = InvalidFolder;

    fn from_str(folder: &str) -> Result<Self, InvalidFolder> {
        folder.to_owned().try_into()
    }
}

impl fmt::Display for AppFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for InvalidFolder {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("that isn't a folder that an app can write to, such as /data")
    }
}

impl std::error::Error for InvalidFolder {}

impl PublicAddress {
    /// The address as text, without `https://`.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for PublicAddress {
    type Error = InvalidPublicAddress;

    fn try_from(address: String) -> Result<Self, InvalidPublicAddress> {
        let name = address.strip_suffix(".ts.net");
        if address.len() <= 253 && name.is_some_and(|name| name.split('.').all(is_plain)) {
            Ok(Self(address))
        } else {
            Err(InvalidPublicAddress)
        }
    }
}

impl From<PublicAddress> for String {
    fn from(address: PublicAddress) -> Self {
        address.0
    }
}

impl fmt::Display for PublicAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for InvalidPublicAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("that isn't an address that Tailscale gives to servers")
    }
}

impl std::error::Error for InvalidPublicAddress {}

impl TryFrom<String> for ImageName {
    type Error = InvalidImage;

    fn try_from(image: String) -> Result<Self, InvalidImage> {
        // Every part starts with a letter or digit, which rules out options,
        // file paths and addresses such as `docker://`.
        let is_part = |part: &str| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-:@".contains(&b))
        };
        if image.contains(":/") || !image.split('/').all(is_part) {
            return Err(InvalidImage);
        }
        let full = match image.split_once('/') {
            None => format!("docker.io/library/{image}"),
            Some((host, _)) if host == "localhost" || host.contains(['.', ':']) => image,
            Some(_) => format!("docker.io/{image}"),
        };
        if full.len() > 255 {
            return Err(InvalidImage);
        }
        Ok(Self(full))
    }
}

impl From<ImageName> for String {
    fn from(image: ImageName) -> Self {
        image.0
    }
}

impl std::str::FromStr for ImageName {
    type Err = InvalidImage;

    fn from_str(image: &str) -> Result<Self, InvalidImage> {
        image.to_owned().try_into()
    }
}

impl fmt::Display for ImageName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for InvalidImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("that isn't an image address, such as docker.io/library/nginx:1.29")
    }
}

impl std::error::Error for InvalidImage {}

impl TryFrom<String> for ServerName {
    type Error = InvalidName;

    fn try_from(name: String) -> Result<Self, InvalidName> {
        if name.len() <= Self::MAX_CHARS && is_plain(&name) {
            Ok(Self(name))
        } else {
            Err(InvalidName)
        }
    }
}

impl From<ServerName> for String {
    fn from(name: ServerName) -> Self {
        name.0
    }
}

impl std::str::FromStr for ServerName {
    type Err = InvalidName;

    fn from_str(name: &str) -> Result<Self, InvalidName> {
        name.to_owned().try_into()
    }
}

impl fmt::Display for ServerName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for InvalidName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("use 1 to 32 lowercase letters, digits or dashes, such as my-site")
    }
}

impl std::error::Error for InvalidName {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_safe_to_use_in_file_and_service_names() {
        for name in ["a", "my-site", "blog2", "2048", &"x".repeat(32)] {
            assert_eq!(name.parse::<ServerName>().unwrap().as_str(), name);
        }
        for name in [
            "",
            "-a",
            "a-",
            "a--b",
            "My-Site",
            "a b",
            "a/b",
            "../a",
            "a.service",
            "a@b",
            "a%i",
            "a\\n",
            "a\n",
            "caf\u{e9}",
            "--all",
            &"x".repeat(33),
        ] {
            assert_eq!(name.parse::<ServerName>(), Err(InvalidName), "{name:?}");
        }
    }

    #[test]
    fn every_server_has_an_address_of_its_own() {
        // Browsers send the cookies of 127.0.0.1 to every port, so servers that
        // shared it would receive each other's logins.
        let server = Server {
            name: "my-site".parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/srv/site"),
            },
            ram_bytes: 1,
            port: 8300,
            on: true,
            public: None,
        };
        assert_eq!(server.address(), "my-site.localhost:8300");
    }

    /// Tailscale says what it is, and we show it in a terminal.
    #[test]
    fn a_public_address_is_a_plain_name_under_ts_net() {
        for address in ["my-site.tail1234.ts.net", "my-site-1.fancy-name.ts.net"] {
            let read: PublicAddress = address.to_owned().try_into().unwrap();
            assert_eq!(read.as_str(), address);
        }
        for address in [
            "",
            "ts.net",
            ".ts.net",
            "my-site..ts.net",
            "my-site.tail1234.ts.net.",
            "my-site.tail1234.ts.net.evil.example",
            "my-site.evil-ts.net",
            "My-Site.tail1234.ts.net",
            "my site.tail1234.ts.net",
            "my-site.tail1234.ts.net/path",
            "my-site\u{1b}[31m.tail1234.ts.net",
            &format!("{}.ts.net", "x".repeat(250)),
        ] {
            let read = PublicAddress::try_from(address.to_owned());
            assert_eq!(read, Err(InvalidPublicAddress), "{address:?}");
        }
    }

    #[test]
    fn short_image_names_come_from_docker_hub_only() {
        for (typed, full) in [
            ("nginx", "docker.io/library/nginx"),
            ("nginx:1.29", "docker.io/library/nginx:1.29"),
            (
                "nginxinc/nginx-unprivileged",
                "docker.io/nginxinc/nginx-unprivileged",
            ),
            ("ghcr.io/me/app:v1", "ghcr.io/me/app:v1"),
            ("localhost/my-app", "localhost/my-app"),
            ("127.0.0.1:5000/app", "127.0.0.1:5000/app"),
        ] {
            assert_eq!(typed.parse::<ImageName>().unwrap().as_str(), full);
        }
        assert!("localhost/my-app".parse::<ImageName>().unwrap().is_local());
        assert!(
            !"localhost:5000/my-app"
                .parse::<ImageName>()
                .unwrap()
                .is_local()
        );
    }

    /// It is saved in full. If that couldn't be read again, no server could be listed.
    #[test]
    fn a_saved_image_name_can_always_be_read_again() {
        for (typed, added) in [("", "docker.io/library/"), ("me/", "docker.io/")] {
            let longest = 255 - added.len() - typed.len();
            let image = |letters: usize| format!("{typed}{}", "x".repeat(letters));
            let saved: ImageName = image(longest).parse().unwrap();
            assert_eq!(saved.as_str().parse(), Ok(saved.clone()));
            assert_eq!(image(longest + 1).parse::<ImageName>(), Err(InvalidImage));
        }
    }

    #[test]
    fn an_app_keeps_only_folders_that_are_safe_in_an_option() {
        for (typed, folder) in [
            ("/data", "/data"),
            ("/data/", "/data"),
            ("/var/lib/my-app_2", "/var/lib/my-app_2"),
            ("/home/node/.n8n", "/home/node/.n8n"),
            ("/devices", "/devices"),
            ("/var/lib/tmp", "/var/lib/tmp"),
            ("/var/runner", "/var/runner"),
        ] {
            assert_eq!(typed.parse::<AppFolder>().unwrap().as_str(), folder);
        }
        for folder in [
            "",
            "/",
            "//",
            "data",
            "./data",
            "/data//files",
            "/data/../etc",
            "/data/.",
            "/data:/etc",
            "/data:exec",
            "/data,exec",
            "/my data",
            "/data\n",
            "/caf\u{e9}",
            "/dev",
            "/proc/sys",
            "/sys/",
            &format!("/{}", "x".repeat(255)),
        ] {
            assert_eq!(
                folder.parse::<AppFolder>(),
                Err(InvalidFolder),
                "{folder:?}"
            );
        }
    }

    #[test]
    fn some_folders_are_only_for_programs_that_are_running() {
        let is_temporary = |folder: &str| folder.parse::<AppFolder>().unwrap().is_temporary();
        for folder in ["/run", "/run/app", "/tmp", "/var/run", "/var/tmp/app"] {
            assert!(is_temporary(folder), "{folder}");
        }
        for folder in ["/data", "/var", "/var/lib/tmp", "/var/runner", "/runner"] {
            assert!(!is_temporary(folder), "{folder}");
        }
    }

    #[test]
    fn image_names_cannot_smuggle_in_podman_options() {
        for image in [
            "",
            "--privileged",
            "-v/:/host",
            "a b",
            "a\nb",
            "a;b",
            "$(id)",
            "oci:/etc",
            "/etc",
            "a//b",
            "docker://nginx",
            "a/",
            "../a",
            &"x".repeat(300),
        ] {
            assert_eq!(image.parse::<ImageName>(), Err(InvalidImage), "{image:?}");
        }
    }
}
