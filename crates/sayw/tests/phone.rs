//! Runs `sayw` like the app on a phone does, without systemd. All of this also works on Linux.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    env, fs,
    io::{Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use tempfile::TempDir;

/// The program. The app on a phone brings it along, next to these tests.
fn sayw() -> PathBuf {
    let built = PathBuf::from(env!("CARGO_BIN_EXE_sayw"));
    if built.exists() {
        built
    } else {
        env::current_exe().unwrap().with_file_name("libsayw.so")
    }
}

/// Waits until there is something, which has to happen soon.
fn eventually<T>(what: impl Fn() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(found) = what() {
            return found;
        }
        assert!(started.elapsed().as_secs() < 20, "it takes too long");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Asks for a page of a website that lets visitors in at this file.
fn get(door: &Path, page: &str) -> std::io::Result<String> {
    let mut visitor = UnixStream::connect(door)?;
    let host = "Host: my-site.localhost:8300\r\nConnection: close";
    write!(visitor, "GET {page} HTTP/1.1\r\n{host}\r\n\r\n")?;
    let mut reply = String::new();
    visitor.read_to_string(&mut reply)?;
    Ok(reply)
}

/// A website that runs until this is dropped.
struct Site {
    folder: TempDir,
    program: Child,
}

impl Site {
    fn new() -> Self {
        let folder = tempfile::tempdir().unwrap();
        let site = folder.path().join("site");
        fs::create_dir(&site).unwrap();
        fs::write(site.join("index.html"), "<h1>Home</h1>").unwrap();
        let mut door = std::ffi::OsString::from("--door=");
        door.push(folder.path().join("8300"));
        let program = Command::new(sayw())
            .args(["internal-phone-site", "--name=my-site"])
            .arg("--ram-bytes=134217728")
            .arg(door)
            .arg("--")
            .arg(site)
            .stdin(Stdio::piped())
            .spawn();
        let program = program.unwrap();
        Self { folder, program }
    }

    fn door(&self) -> PathBuf {
        self.folder.path().join("8300")
    }

    /// What the kernel says about the program.
    fn read(&self, file: &str) -> String {
        fs::read_to_string(format!("/proc/{}/{file}", self.program.id())).unwrap()
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.program.kill().ok();
        self.program.wait().ok();
    }
}

#[test]
fn a_website_lets_visitors_in_at_a_file_and_ends_with_its_input() {
    let mut site = Site::new();
    let page = eventually(|| get(&site.door(), "/").ok());
    assert!(page.starts_with("HTTP/1.1 200 "), "{page}");
    assert!(page.ends_with("<h1>Home</h1>"), "{page}");
    drop(site.program.stdin.take());
    let started = Instant::now();
    while site.program.try_wait().unwrap().is_none() {
        assert!(started.elapsed().as_secs() < 10, "it goes on");
        thread::sleep(Duration::from_millis(20));
    }
}

/// Nobody else limits it on a phone.
#[test]
fn a_website_limits_itself_before_it_lets_visitors_in() {
    let site = Site::new();
    eventually(|| get(&site.door(), "/").ok());
    let limits = site.read("limits");
    let limit = |name: &str| -> [Option<u64>; 2] {
        let line = limits.lines().find_map(|line| line.strip_prefix(name));
        let mut numbers = line.unwrap().split_whitespace();
        [(); 2].map(|()| numbers.next().unwrap().parse().ok())
    };
    // The kernel's own part for its visitors is left out.
    let [now, at_most] = limit("Max data size");
    assert_eq!(now, at_most);
    let ram = now.unwrap() >> 20;
    assert!((64..=96).contains(&ram), "{ram} MB");
    assert_eq!(limit("Max file size"), [Some(1 << 20); 2]);
    let status = site.read("status");
    assert!(status.contains("Seccomp:\t2"), "{status}");
    // Kernels before 4.10 don't tell.
    let is_told = status.contains("NoNewPrivs:");
    assert!(!is_told || status.contains("NoNewPrivs:\t1"), "{status}");
    // Other apps on the phone come first.
    let how_far_back = |stat: &str| -> i32 {
        let (_, after_name) = stat.rsplit_once(") ").unwrap();
        after_name.split(' ').nth(16).unwrap().parse().unwrap()
    };
    let own = how_far_back(&fs::read_to_string("/proc/self/stat").unwrap());
    assert_eq!(
        how_far_back(&site.read("stat")),
        own.saturating_add(10).min(19)
    );
}
