//! A website with things in and around it that nobody should ever get.

use std::{fs, os::unix::fs::symlink, path::PathBuf};

use tempfile::TempDir;

/// What is in every file that must stay private, and in no other file.
pub const PRIVATE: &str = "PRIVATE";

/// The files that visitors may read. Each has a length of its own.
pub const PUBLIC: [(&str, &str); 6] = [
    ("index.html", "<h1>Home</h1>"),
    ("style.css", "body{}"),
    ("a b/café.txt", "coffee, please"),
    ("blog/index.html", "<h1>Blog</h1> 1, 2, 3"),
    ("blog/empty.txt", ""),
    (".well-known/security.txt", "Contact: me"),
];

/// A folder that holds the website, and private files around it.
pub struct Website {
    around: TempDir,
}

impl Website {
    #[must_use]
    pub fn new() -> Self {
        let website = Self {
            around: tempfile::tempdir().unwrap(),
        };
        let folder = website.folder();
        for inside in ["blog", "a b", "empty", ".git", ".well-known"] {
            fs::create_dir_all(folder.join(inside)).unwrap();
        }
        fs::write(website.around.path().join("private.txt"), PRIVATE).unwrap();
        for private in [
            ".env",
            ".git/config",
            ".git/index.html",
            "blog/.env.local",
            "blog/.well-known",
            "server.key",
            "CERT.PEM",
            "a b/id_ed25519",
            "passwords.kdbx",
        ] {
            fs::write(folder.join(private), PRIVATE).unwrap();
        }
        for (name, contents) in PUBLIC {
            fs::write(folder.join(name), contents).unwrap();
        }
        symlink("../private.txt", folder.join("out.txt")).unwrap();
        symlink(".env", folder.join("env.txt")).unwrap();
        symlink("..", folder.join("up")).unwrap();
        symlink("/", folder.join("blog/root")).unwrap();
        website
    }

    #[must_use]
    pub fn folder(&self) -> PathBuf {
        self.around.path().join("site")
    }
}

impl Default for Website {
    fn default() -> Self {
        Self::new()
    }
}
