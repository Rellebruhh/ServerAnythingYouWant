//! Remembers servers between runs. It never touches a website's own files.

use std::{
    fmt,
    fs::{self, DirBuilder, File, OpenOptions, Permissions},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

use crate::server::{Server, ServerName};

/// The folder of saved server settings.
#[derive(Debug)]
pub struct Store {
    folder: PathBuf,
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

/// Unlocks when dropped, because that closes the folder.
#[derive(Debug)]
#[must_use = "dropping it unlocks at once"]
pub struct Lock {
    _folder: File,
}

impl Store {
    /// Opens the store, creating its folder if needed.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be created or made private.
    pub fn open(folder: &Path) -> Result<Self, StoreError> {
        let failed = |error| StoreError::Files(folder.to_path_buf(), error);
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(folder)
            .map_err(failed)?;
        // The folder may have existed before with looser access.
        fs::set_permissions(folder, Permissions::from_mode(0o700)).map_err(failed)?;
        Ok(Self {
            folder: folder.to_path_buf(),
        })
    }

    /// Waits until no other `sayw` command is starting a server, and holds the
    /// others off until the result is dropped. Otherwise two servers could be
    /// given the same port or the same RAM.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be locked.
    pub fn lock(&self) -> Result<Lock, StoreError> {
        let failed = |error| StoreError::Files(self.folder.clone(), error);
        let folder = File::open(&self.folder).map_err(failed)?;
        folder.lock().map_err(failed)?;
        Ok(Lock { _folder: folder })
    }

    /// Saves a server, replacing any earlier settings with the same name.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings can't be written.
    pub fn save(&self, server: &Server) -> Result<(), StoreError> {
        let path = self.path(&server.name);
        // Written beside the old file and then swapped in, so a power cut can't
        // leave half a file behind.
        let new = path.with_extension("new");
        let write = || {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&new)?;
            file.write_all(serde_json::to_string_pretty(server)?.as_bytes())?;
            file.sync_all()?;
            fs::rename(&new, &path)
        };
        write().map_err(|error| StoreError::Files(path.clone(), error))
    }

    /// Loads one server, or `None` if there is none with that name.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings can't be read.
    pub fn load(&self, name: &ServerName) -> Result<Option<Server>, StoreError> {
        let path = self.path(name);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(StoreError::Files(path, error)),
        };
        let server: Server = serde_json::from_str(&text)
            .map_err(|error| StoreError::Damaged(path.clone(), error))?;
        if server.name != *name {
            let error = serde::de::Error::custom("the name inside doesn't match the file");
            return Err(StoreError::Damaged(path, error));
        }
        Ok(Some(server))
    }

    /// Lists every server by name.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings can't be read.
    pub fn list(&self) -> Result<Vec<Server>, StoreError> {
        let failed = |error| StoreError::Files(self.folder.clone(), error);
        let mut names = Vec::new();
        for entry in fs::read_dir(&self.folder).map_err(failed)? {
            let file = entry.map_err(failed)?.file_name();
            let name = file.to_str().and_then(|file| file.strip_suffix(".json"));
            if let Some(name) = name.and_then(|name| name.parse::<ServerName>().ok()) {
                names.push(name);
            }
        }
        names.sort();
        names
            .iter()
            .filter_map(|name| self.load(name).transpose())
            .collect()
    }

    /// Forgets a server's settings. The website or app itself isn't touched.
    ///
    /// # Errors
    ///
    /// Returns an error if the settings can't be deleted.
    pub fn remove(&self, name: &ServerName) -> Result<(), StoreError> {
        let path = self.path(name);
        match fs::remove_file(&path) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => {
                Err(StoreError::Files(path, error))
            }
            _ => Ok(()),
        }
    }

    fn path(&self, name: &ServerName) -> PathBuf {
        self.folder.join(format!("{name}.json"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::Workload;

    fn site(name: &str) -> Server {
        Server {
            name: name.parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/home/me/site"),
            },
            ram_bytes: 1 << 28,
            port: 8300,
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

        let store = Store::open(&folder.path().join("a/b")).unwrap();
        assert_eq!(store.list().unwrap(), [site("one"), changed.clone()]);
        assert_eq!(store.load(&"two".parse().unwrap()).unwrap(), Some(changed));
        assert_eq!(store.load(&"three".parse().unwrap()).unwrap(), None);

        store.remove(&"two".parse().unwrap()).unwrap();
        store.remove(&"two".parse().unwrap()).unwrap();
        assert_eq!(store.list().unwrap(), [site("one")]);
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
