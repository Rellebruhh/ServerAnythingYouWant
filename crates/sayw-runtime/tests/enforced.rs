//! Starts misbehaving programs in place of the website server, to prove that the
//! limits hold. Needs a systemd user session.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    fs,
    net::TcpListener,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};

use sayw_runtime::{
    host::{Host, HostError, free_port},
    server::{Server, Workload},
    unit::State,
};
use tempfile::TempDir;

/// Runs a script as a server, and cleans up afterwards.
struct Misbehaving {
    folder: TempDir,
    server: Server,
    host: Host,
}

impl Misbehaving {
    /// The script gets the website folder as `$4`.
    fn new(name: &str, script: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("program");
        let logs = folder.path().to_path_buf();
        fs::write(&program, format!("#!/usr/bin/env bash\n{script}\n")).unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o700)).unwrap();
        let server = Server {
            name: format!("test-{name}-{}", std::process::id())
                .parse()
                .unwrap(),
            workload: Workload::Site {
                folder: folder.path().to_path_buf(),
            },
            ram_bytes: 128 << 20,
            port: free_port(&[]).unwrap(),
        };
        Self {
            folder,
            server,
            host: Host::new(program, 2, logs),
        }
    }

    fn output(&self) -> PathBuf {
        self.folder.path().join("output")
    }
}

impl Drop for Misbehaving {
    fn drop(&mut self) {
        self.host.forget(&self.server.name).ok();
    }
}

#[test]
fn a_program_that_eats_memory_is_stopped_at_its_limit() {
    let hog = Misbehaving::new("hog", "x=aaaaaaaa; while :; do x+=$x; done");
    let started = Instant::now();
    let error = hog
        .host
        .start(&hog.server, Duration::from_secs(30))
        .unwrap_err();
    assert!(
        matches!(error, HostError::Ended(State::RanOutOfRam)),
        "{error}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(20),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(
        hog.host.status(&hog.server.name).unwrap().state,
        State::RanOutOfRam
    );

    // Removing the server must not leave its failure behind.
    hog.host.forget(&hog.server.name).unwrap();
    assert_eq!(
        hog.host.status(&hog.server.name).unwrap().state,
        State::Stopped
    );
}

#[test]
fn a_broken_into_website_server_cannot_reach_other_devices() {
    let other_device = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = other_device.local_addr().unwrap().port();
    let probe = format!(
        "if (exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null; then echo reached; \
         else echo blocked; fi > \"$4/output\""
    );
    let probe = Misbehaving::new("probe", &probe);

    // Without our limits the probe gets through, so it does test something.
    let folder = probe.folder.path();
    let status = Command::new(folder.join("program"))
        .args(["", "", ""])
        .arg(folder)
        .status();
    assert!(status.unwrap().success());
    assert_eq!(fs::read_to_string(probe.output()).unwrap(), "reached\n");
    fs::remove_file(probe.output()).unwrap();

    // It ends by itself after reporting, which counts as a failed start.
    let patience = Duration::from_secs(30);
    probe.host.start(&probe.server, patience).unwrap_err();
    assert_eq!(fs::read_to_string(probe.output()).unwrap(), "blocked\n");
}

#[test]
fn a_server_that_never_answers_is_stopped() {
    let silent = Misbehaving::new("silent", "exec sleep 60");
    let error = silent
        .host
        .start(&silent.server, Duration::from_millis(200))
        .unwrap_err();
    assert!(matches!(error, HostError::NoAnswer), "{error}");
    assert_ne!(
        silent.host.status(&silent.server.name).unwrap().state,
        State::Running
    );
}

#[test]
fn a_server_that_fails_says_why() {
    let broken = Misbehaving::new(
        "broken",
        "echo noise >&2; printf 'sayw: the disk\\nis on fire\\n' >&2; exit 1",
    );
    for _ in 0..2 {
        let error = broken
            .host
            .start(&broken.server, Duration::from_secs(5))
            .unwrap_err();
        assert!(matches!(error, HostError::Failed(_)), "{error}");
        assert!(error.to_string().contains("the disk is on fire"), "{error}");
    }

    // An older reason must not be shown for a new, silent failure.
    fs::write(broken.folder.path().join("program"), "#!/bin/sh\nexit 1\n").unwrap();
    let error = broken
        .host
        .start(&broken.server, Duration::from_secs(5))
        .unwrap_err();
    assert!(!error.to_string().contains("fire"), "{error}");
}
