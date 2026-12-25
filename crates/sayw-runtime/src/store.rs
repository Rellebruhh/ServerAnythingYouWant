//! Remembers servers and other things between runs, each in a file of its own. It
//! never touches a website's files.

use std::{
    fmt::{self, Display},
    fs, io,
    marker::PhantomData,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    str::FromStr,
};

use sayw_core::files::{self, Lock};
use serde::{Serialize, de::DeserializeOwned};

use crate::server::{Server, ServerName};

/// Something that is saved under its name.
pub trait Saved: Serialize + DeserializeOwned {
    /// Its name, which must be safe to use in a file name.
    type Name: FromStr + Display + Ord;

    /// The name it is saved under.
    fn name(&self) -> &Self::Name;
}

impl Saved for Server {
    type Name = ServerName;

    fn name(&self) -> &ServerName {
        &self.name
    }
}

/// A folder of saved settings.
#[derive(Debug)]
pub struct Store<T = Server> {
    folder: PathBuf,
    holds: PhantomData<fn() -> T>,
}

/// What tells apart what was saved under one name at different times.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Version {
    file: u64,
    seconds: i64,
    nanoseconds: i64,
}

/// Why saved settings couldn't be used.
#[derive(Debug)]
pub enum StoreError {
    /// A file or folder couldn't be read or written.
    Files(PathBuf, io::Error),
    /// A settings file is damaged.
    Damaged(PathBuf, serde_json::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Files(path, error) => write!(f, "couldn't use {}: {error}", path.display()),
            Self::Damaged(path, error) => {
                write!(f, "the settings in {} are damaged: {error}", path.display())
            }
        }
    }
}

impl std::error::Error for StoreError {}

impl<T: Saved> Store<T> {
    /// Opens the store, creating its folder if needed.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be created or made private.
    pub fn open(folder: &Path) -> Result<Self, StoreError> {
        let folder = folder.to_path_buf();
        match files::private_folder(&folder) {
            Ok(()) => Ok(Self {
                folder,
                holds: PhantomData,
            }),
            Err(error) => Err(StoreError::Files(folder, error)),
        }
    }

    /// Waits until no other `sayw` command is making changes, and holds the others off
    /// until the result is dropped. Otherwise two servers could be given the same port
    /// or the same RAM.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be locked.
    pub fn lock(&self) -> Result<Lock, StoreError> {
        files::lock(&self.folder).map_err(|error| StoreError::Files(self.folder.clone(), error))
    }

    /// The same, but returns `None` at once if another command is making changes.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be locked.
    pub fn try_lock(&self) -> Result<Option<Lock>, StoreError> {
        files::try_lock(&self.folder).map_err(|error| StoreError::Files(self.folder.clone(), error))
    }

    /// Saves something, replacing any earlier settings with the same name.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings can't be written.
    pub fn save(&self, item: &T) -> Result<(), StoreError> {
        let path = self.path(item.name());
        serde_json::to_vec_pretty(item)
            .map_err(io::Error::from)
            .and_then(|text| files::replace(&path, &text))
            .map_err(|error| StoreError::Files(path, error))
    }

    /// Loads the settings with this name, or `None` if there are none.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings can't be read.
    pub fn load(&self, name: &T::Name) -> Result<Option<T>, StoreError> {
        let path = self.path(name);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(StoreError::Files(path, error)),
        };
        let item: T = serde_json::from_str(&text)
            .map_err(|error| StoreError::Damaged(path.clone(), error))?;
        if item.name() != name {
            let error = serde::de::Error::custom("the name inside doesn't match the file");
            return Err(StoreError::Damaged(path, error));
        }
        Ok(Some(item))
    }

    /// Changes whenever something is saved under this name, even if it is the same again. `None`
    /// if there is nothing.
    #[must_use]
    pub fn version(&self, name: &T::Name) -> Option<Version> {
        let details = fs::metadata(self.path(name)).ok()?;
        Some(Version {
            file: details.ino(),
            seconds: details.ctime(),
            nanoseconds: details.ctime_nsec(),
        })
    }

    /// Lists everything by name.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings can't be read.
    pub fn list(&self) -> Result<Vec<T>, StoreError> {
        self.names()?
            .iter()
            .filter_map(|name| self.load(name).transpose())
            .collect()
    }

    /// Lists the names, including those whose settings are damaged.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be read.
    pub fn names(&self) -> Result<Vec<T::Name>, StoreError> {
        let failed = |error| StoreError::Files(self.folder.clone(), error);
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.folder).map_err(failed)? {
            let file = entry.map_err(failed)?.file_name();
            let name = file.to_str().and_then(|file| file.strip_suffix(".json"));
            if let Some(name) = name.and_then(|name| name.parse::<T::Name>().ok()) {
                names.push(name);
            }
        }
        names.sort();
        Ok(names)
    }

    /// Forgets the settings with this name. A server's website or app isn't touched.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings can't be deleted.
    pub fn remove(&self, name: &T::Name) -> Result<(), StoreError> {
        let path = self.path(name);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(StoreError::Files(path, error))
            }
            _ => Ok(()),
        }
    }

    fn path(&self, name: &T::Name) -> PathBuf {
        self.folder.join(format!("{name}.json"))
    }
}

#[cfg(test)]
mod tests {
    use std::{os::unix::fs::PermissionsExt, thread, time::Duration};

    use super::*;
    use crate::{
        options::AppOptions,
        server::{Public, PublicAddress, Workload},
    };

    fn address(text: &str) -> PublicAddress {
        text.to_owned().try_into().unwrap()
    }

    fn site(name: &str) -> Server {
        Server {
            name: name.parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/home/me/site"),
            },
            ram_bytes: 1 << 28,
            port: 8300,
            on: true,
            public: None,
        }
    }

    #[test]
    fn remembers_servers() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(&folder.path().join("a/b")).unwrap();
        assert_eq!(store.list().unwrap(), []);

        store.save(&site("two")).unwrap();
        store.save(&site("one")).unwrap();
        let changed = Server {
            port: 9000,
            ..site("two")
        };
        store.save(&changed).unwrap();
        // The address stays, for when it is public again.
        let was_public = Server {
            public: Some(Public {
                on: false,
                address: Some(address("shop.tail1234.ts.net")),
            }),
            ..site("three")
        };
        store.save(&was_public).unwrap();
        let read = store.load(&"three".parse().unwrap()).unwrap();
        assert_eq!(read, Some(was_public));
        store.remove(&"three".parse().unwrap()).unwrap();

        let store = Store::open(&folder.path().join("a/b")).unwrap();
        assert_eq!(store.list().unwrap(), [site("one"), changed.clone()]);
        assert_eq!(store.load(&"two".parse().unwrap()).unwrap(), Some(changed));
        assert_eq!(store.load(&"three".parse().unwrap()).unwrap(), None);

        store.remove(&"two".parse().unwrap()).unwrap();
        store.remove(&"two".parse().unwrap()).unwrap();
        assert_eq!(store.list().unwrap(), [site("one")]);
    }

    #[test]
    fn saving_the_same_again_is_noticed() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path()).unwrap();
        let version = || store.version(&"one".parse().unwrap());
        assert_eq!(version(), None);
        let mut versions = Vec::new();
        for _ in 0..5 {
            // Old kernels only look at the clock every 10 ms.
            thread::sleep(Duration::from_millis(20));
            store.save(&site("one")).unwrap();
            store.save(&site("two")).unwrap();
            assert_eq!(version(), version());
            assert!(!versions.contains(&version()));
            versions.push(version());
        }
        store.remove(&"one".parse().unwrap()).unwrap();
        assert_eq!(version(), None);
    }

    /// A newer version must be able to read what an older one has saved.
    #[test]
    fn settings_of_earlier_versions_are_understood() {
        let folder = tempfile::tempdir().unwrap();
        let store: Store = Store::open(folder.path()).unwrap();
        let save = |name: &str, text: &str| {
            fs::write(folder.path().join(format!("{name}.json")), text).unwrap();
        };
        // Before servers could start again by themselves.
        save(
            "diary",
            r#"{"name": "diary", "workload": {"type": "site", "folder": "/home/me/site"},
                "ram_bytes": 268435456, "port": 8300}"#,
        );
        // Version 0.1.
        save(
            "shop",
            r#"{"name": "shop", "workload": {"type": "app", "image": "ghcr.io/me/shop:1",
                "image_id": "ab12", "app_port": 8080}, "ram_bytes": 268435456, "port": 8301,
                "on": true}"#,
        );
        // The first one with public links.
        save(
            "blog",
            r#"{"name": "blog", "workload": {"type": "site", "folder": "/home/me/site"},
                "ram_bytes": 268435456, "port": 8300, "on": true,
                "public": {"on": true, "address": "blog.tail1234.ts.net"}}"#,
        );
        let expected = [
            Server {
                public: Some(Public {
                    on: true,
                    address: Some(address("blog.tail1234.ts.net")),
                }),
                ..site("blog")
            },
            Server {
                on: false,
                ..site("diary")
            },
            Server {
                workload: Workload::App {
                    options: AppOptions::default(),
                    image: "ghcr.io/me/shop:1".parse().unwrap(),
                    image_id: "ab12".to_owned(),
                    app_port: 8080,
                    keeps: Vec::new(),
                },
                port: 8301,
                ..site("shop")
            },
        ];
        assert_eq!(store.list().unwrap(), expected);
    }

    #[test]
    fn only_the_owner_can_read_settings() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("servers");
        let store = Store::open(&path).unwrap();
        store.save(&site("one")).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&path), 0o700);
        assert_eq!(mode(&path.join("one.json")), 0o600);
    }

    #[test]
    fn damaged_or_tampered_settings_are_an_error() {
        let folder = tempfile::tempdir().unwrap();
        let store = Store::open(folder.path()).unwrap();
        store.save(&site("one")).unwrap();
        let file = folder.path().join("one.json");
        let good = fs::read_to_string(&file).unwrap();
        for bad in [
            String::new(),
            good.replace("\"one\"", "\"../evil\""),
            good.replace("\"one\"", "\"two\""),
            good.replacen('{', "{\"extra\": 1,", 1),
        ] {
            assert_ne!(bad, good);
            fs::write(&file, bad).unwrap();
            let name = "one".parse().unwrap();
            assert!(matches!(store.load(&name), Err(StoreError::Damaged(..))));
            assert!(matches!(store.list(), Err(StoreError::Damaged(..))));
        }
    }
}
