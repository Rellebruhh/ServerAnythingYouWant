//! Helps the user find a website folder. It shows the names of folders, not files.

use std::{
    fs,
    path::{Path, PathBuf},
};

use sayw_runtime::site::SiteFolder;
use serde::Serialize;

/// The most folders to list, so that a huge folder can't stall the page.
const MOST_FOLDERS: usize = 1000;

/// A folder, as the page shows it.
#[derive(Debug, Serialize)]
pub struct Folder {
    path: PathBuf,
    parent: Option<PathBuf>,
    /// The folders inside it, without hidden ones.
    folders: Vec<Inside>,
    /// Why it can't be used as a website, if it can't.
    problem: Option<String>,
}

#[derive(Debug, Serialize)]
struct Inside {
    name: String,
    /// Whether it has an `index.html`.
    has_page: bool,
}

/// Turns what the user typed into a full path. `~` is the home folder.
pub fn full_path(typed: &str) -> Result<PathBuf, String> {
    let typed = typed.trim();
    let home = || std::env::home_dir().ok_or_else(|| "couldn't find your home folder".to_owned());
    if typed.is_empty() || typed == "~" {
        return home();
    }
    if let Some(inside) = typed.strip_prefix("~/") {
        return Ok(home()?.join(inside));
    }
    let path = PathBuf::from(typed);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("write the folder's full path, such as /home/me/my-site".to_owned())
    }
}

/// Looks inside a folder.
pub fn look(path: &Path) -> Result<Folder, String> {
    let cant_open = |error| format!("couldn't open {}: {error}", path.display());
    let path = path.canonicalize().map_err(cant_open)?;
    let mut folders: Vec<Inside> = fs::read_dir(&path)
        .map_err(cant_open)?
        .flatten()
        .filter_map(|entry| {
            // The page can't show or send back names that aren't text.
            let name = entry.file_name().into_string().ok()?;
            let inside = entry.path();
            (!name.starts_with('.') && inside.is_dir()).then(|| Inside {
                has_page: inside.join("index.html").is_file(),
                name,
            })
        })
        .take(MOST_FOLDERS)
        .collect();
    folders.sort_by_cached_key(|folder| folder.name.to_lowercase());
    Ok(Folder {
        parent: path.parent().map(Path::to_path_buf),
        problem: SiteFolder::open(&path).err().map(|error| error.to_string()),
        folders,
        path,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn understands_typed_paths() {
        let home = std::env::home_dir().unwrap();
        assert_eq!(full_path(" ~/blog ").unwrap(), home.join("blog"));
        assert_eq!(full_path("~").unwrap(), home);
        assert_eq!(full_path("/srv/a b").unwrap(), Path::new("/srv/a b"));
        for relative in ["blog", "./blog", "../blog", "~other/blog"] {
            assert!(full_path(relative).unwrap_err().contains("full path"));
        }
    }
}
