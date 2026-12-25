//! Starts misbehaving programs in place of the website server, to prove that the
//! limits hold. Needs a systemd user session.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicU16, Ordering},
    thread,
    time::{Duration, Instant},
};

use sayw_runtime::{
    host::{Host, HostError},
    options::AppOptions,
    patience::Patience,
    server::{Server, Workload},
    unit::State,
};
use tempfile::TempDir;

/// Each test needs a port of its own. Checking whether one is free takes it for a moment,
/// and another test could check it just then.
static NEXT_PORT: AtomicU16 = AtomicU16::new(8400);

/// Writes a script that can be run at once. Another process writes it, because a
/// test that starts a program at the same time would inherit our open file, and
/// Linux refuses to run a file that is open for writing.
fn write_script(path: &Path, script: &str) {
    let mut writer = Command::new("sh")
        .args(["-c", r#"rm -f "$1" && cat > "$1" && chmod 755 "$1""#, "sh"])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = writer.stdin.take().unwrap();
    input.write_all(script.as_bytes()).unwrap();
    drop(input);
    assert!(writer.wait().unwrap().success());
}

/// Runs a script as a server, and cleans up afterwards.
struct Misbehaving {
    folder: TempDir,
    server: Server,
    host: Host,
}

impl Misbehaving {
    /// The script gets the website folder as its last argument.
    fn new(name: &str, script: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let program = folder.path().join("program");
        let logs = folder.path().to_path_buf();
        write_script(&program, &format!("#!/usr/bin/env bash\n{script}\n"));
        let server = Server {
            name: format!("test-{name}-{}", std::process::id())
                .parse()
                .unwrap(),
            workload: Workload::Site {
                folder: folder.path().to_path_buf(),
            },
            ram_bytes: 128 << 20,
            port: NEXT_PORT.fetch_add(1, Ordering::Relaxed),
            on: true,
            public: None,
        };
        Self {
            folder,
            server,
            host: Host::new(program, 2, logs),
        }
    }

    /// The same in place of the program that runs an app. It finds the file for what the app
    /// prints in `$log`.
    fn as_app(name: &str, script: &str) -> Self {
        let find = r"for option; do case $option in --log=*) log=${option#--log=};; esac; done";
        let mut app = Self::new(name, &format!("{find}\n{script}"));
        app.server.workload = Workload::App {
            image: "localhost/x".parse().unwrap(),
            image_id: "ab12".to_owned(),
            app_port: 80,
            keeps: Vec::new(),
            options: AppOptions::default(),
        };
        app
    }

    fn output(&self) -> PathBuf {
        self.folder.path().join("output")
    }
}

/// Waits for a visitor and answers in place of the server. From outside, nobody can tell.
fn answer(port: u16, thinks: Duration) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).unwrap();
    let (mut visitor, _) = listener.accept().unwrap();
    // The visitor would be cut off if nobody had read what it asks for.
    assert!(visitor.read(&mut [0; 1024]).unwrap() > 0);
    thread::sleep(thinks);
    visitor.write_all(b"HTTP/1.1 200 OK\r\n\r\n").unwrap();
}

impl Drop for Misbehaving {
    fn drop(&mut self) {
        self.host.forget(&self.server).ok();
    }
}

#[test]
fn a_program_that_eats_memory_is_stopped_at_its_limit() {
    let hog = Misbehaving::new("hog", "x=aaaaaaaa; while :; do x+=$x; done");
    let started = Instant::now();
    let error = hog
        .host
        .start(&hog.server, Patience::of(Duration::from_secs(30)))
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
    hog.host.forget(&hog.server).unwrap();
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
         else echo blocked; fi > \"${{!#}}/output\""
    );
    let probe = Misbehaving::new("probe", &probe);

    // Without our limits the probe gets through, so it does test something.
    let folder = probe.folder.path();
    let status = Command::new(folder.join("program")).arg(folder).status();
    assert!(status.unwrap().success());
    assert_eq!(fs::read_to_string(probe.output()).unwrap(), "reached\n");
    fs::remove_file(probe.output()).unwrap();

    // It ends by itself after reporting, which counts as a failed start.
    let patience = Patience::of(Duration::from_secs(30));
    probe.host.start(&probe.server, patience).unwrap_err();
    assert_eq!(fs::read_to_string(probe.output()).unwrap(), "blocked\n");
}

/// Many apps say what they are waiting for.
#[test]
fn an_app_that_never_answers_may_have_said_why() {
    let line = "2026-12-23T10:00:00.1+08:00 stdout F waiting for a \x07database";
    let script = format!("printf '{line}\\n' > \"$log\"; exec sleep 60");
    let waiting = Misbehaving::as_app("waiting", &script);
    let patience = Patience::of(Duration::from_secs(5));
    let error = waiting.host.start(&waiting.server, patience).unwrap_err();
    let error = error.to_string();
    assert!(error.starts_with("it didn't answer in time"), "{error}");
    // Without what a terminal would act on.
    assert!(
        error.ends_with("message: waiting for a database"),
        "{error}"
    );
}

#[test]
fn a_server_that_never_answers_is_stopped() {
    let silent = Misbehaving::new("silent", "exec sleep 60");
    let error = silent
        .host
        .start(&silent.server, Patience::of(Duration::from_millis(200)))
        .unwrap_err();
    assert!(matches!(error, HostError::NoAnswer(_)), "{error}");
    assert_ne!(
        silent.host.status(&silent.server.name).unwrap().state,
        State::Running
    );
}

/// The first start of some apps takes minutes on a small board.
#[test]
fn a_server_that_is_busy_gets_more_time() {
    let patience = |most| Patience {
        least: Duration::from_secs(2),
        most: Duration::from_secs(most),
    };
    let busy = Misbehaving::new("busy", "while :; do :; done");
    let port = busy.server.port;
    let answers = thread::spawn(move || {
        thread::sleep(Duration::from_secs(6));
        answer(port, Duration::ZERO);
    });
    busy.host.start(&busy.server, patience(60)).unwrap();
    answers.join().unwrap();
    busy.host.stop(&busy.server.name).unwrap();

    // But not forever.
    let error = busy.host.start(&busy.server, patience(4)).unwrap_err();
    assert!(matches!(error, HostError::NoAnswer(_)), "{error}");

    // One that only waits, such as for a visitor on another port, gets none.
    let started = Instant::now();
    let idle = Misbehaving::new("idle", "exec sleep 60");
    let error = idle.host.start(&idle.server, patience(60)).unwrap_err();
    assert!(matches!(error, HostError::NoAnswer(_)), "{error}");
    assert!(started.elapsed() < Duration::from_secs(20));
}

/// It would read the same parts of its files again and again, and hardly get any further.
#[test]
fn a_server_that_lacks_ram_is_not_given_more_time() {
    // Files that are kept in RAM would never have to be read again.
    let on_disk = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let file = on_disk.path().join("large");
    fs::File::create(&file).unwrap().set_len(1 << 30).unwrap();
    let script = format!("while :; do cat '{}' > /dev/null; done", file.display());
    let hungry = Misbehaving::new("hungry", &script);
    let patience = Patience {
        least: Duration::from_secs(2),
        most: Duration::from_secs(60),
    };
    let begin = Instant::now();
    let error = hungry.host.start(&hungry.server, patience).unwrap_err();
    assert!(
        matches!(error, HostError::Ended(State::RanOutOfRam)),
        "{error}"
    );
    assert!(begin.elapsed() < Duration::from_secs(20));
    let status = hungry.host.status(&hungry.server.name).unwrap();
    assert_ne!(status.state, State::Running);
}

/// Some apps only get ready once the first visitor is there.
#[test]
fn a_server_may_think_before_its_first_answer() {
    let slow = Misbehaving::new("slow", "exec sleep 60");
    let port = slow.server.port;
    let answers = thread::spawn(move || {
        thread::sleep(Duration::from_secs(1));
        answer(port, Duration::from_secs(3));
    });
    let patience = Patience::of(Duration::from_secs(15));
    slow.host.start(&slow.server, patience).unwrap();
    answers.join().unwrap();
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
            .start(&broken.server, Patience::of(Duration::from_secs(5)))
            .unwrap_err();
        assert!(matches!(error, HostError::Failed(_)), "{error}");
        assert!(error.to_string().contains("the disk is on fire"), "{error}");
    }

    // An older reason must not be shown for a new, silent failure.
    write_script(&broken.folder.path().join("program"), "#!/bin/sh\nexit 1\n");
    let error = broken
        .host
        .start(&broken.server, Patience::of(Duration::from_secs(5)))
        .unwrap_err();
    assert!(!error.to_string().contains("fire"), "{error}");
}

#[test]
fn a_server_that_ends_before_systemd_reports_it_started_is_a_failed_server() {
    // The script's interpreter doesn't exist, so it ends in the very first moment.
    let instant = Misbehaving::new("instant", "");
    write_script(
        &instant.folder.path().join("program"),
        "#!/no/such/program\n",
    );
    let error = instant
        .host
        .start(&instant.server, Patience::of(Duration::from_secs(5)))
        .unwrap_err();
    assert!(matches!(error, HostError::Failed(_)), "{error}");
}
