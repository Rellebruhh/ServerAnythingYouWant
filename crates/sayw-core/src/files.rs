//! Private files that a power cut can't damage.

use std::{
    fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError},
    io::{self, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};

/// Creates a folder that only its owner can open, if it doesn't exist. An existing
/// folder is made private.
///
/// # Errors
///
/// Returns an error if the folder can't be created or made private.
pub fn private_folder(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)?;
    // The folder may have existed before with looser access.
    fs::set_permissions(path, Permissions::from_mode(0o700))
}

/// Unlocks when dropped, because that closes the folder.
#[derive(Debug)]
#[must_use = "dropping it unlocks at once"]
pub struct Lock {
    _folder: File,
}

/// Waits until no other program holds this folder, and holds it until the result is
/// dropped.
///
/// # Errors
///
/// Returns an error if the folder can't be locked.
pub fn lock(folder: &Path) -> io::Result<Lock> {
    let folder = File::open(folder)?;
    folder.lock()?;
    Ok(Lock { _folder: folder })
}

/// The same, but returns `None` at once if another program holds the folder.
///
/// # Errors
///
/// Returns an error if the folder can't be locked.
pub fn try_lock(folder: &Path) -> io::Result<Option<Lock>> {
    let folder = File::open(folder)?;
    match folder.try_lock() {
        Ok(()) => Ok(Some(Lock { _folder: folder })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

/// Writes a file that only its owner can read, replacing any earlier one.
///
/// # Errors
///
/// Returns an error if the file can't be written. An earlier one is then unchanged.
pub fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    // Written beside the old file and then swapped in, so a power cut can't leave
    // half a file behind.
    let new = path.with_extension("new");
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&new)?;
    file.write_all(contents)?;
    file.sync_all()?;
    fs::rename(&new, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> u32 {
        fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn only_the_owner_can_open_the_folder() {
        let folder = tempfile::tempdir().unwrap();
        let new = folder.path().join("a/b");
        private_folder(&new).unwrap();
        assert_eq!(mode(&new), 0o700);

        fs::set_permissions(&new, Permissions::from_mode(0o755)).unwrap();
        private_folder(&new).unwrap();
        assert_eq!(mode(&new), 0o700);
    }

    #[test]
    fn a_file_is_private_and_replaced_as_a_whole() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("one.json");
        replace(&file, b"a long first version").unwrap();
        replace(&file, b"second").unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"second");
        assert_eq!(mode(&file), 0o600);
        // Nothing half-written stays behind.
        assert_eq!(fs::read_dir(folder.path()).unwrap().count(), 1);
    }

    #[test]
    fn a_failed_write_keeps_the_earlier_file() {
        let folder = tempfile::tempdir().unwrap();
        let file = folder.path().join("one.json");
        replace(&file, b"first").unwrap();
        // The new version is written here before it replaces the file.
        fs::create_dir(folder.path().join("one.new")).unwrap();
        replace(&file, b"second").unwrap_err();
        assert_eq!(fs::read(&file).unwrap(), b"first");
    }
}
