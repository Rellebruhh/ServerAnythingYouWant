//! In a file of its own, because giving up rights affects the whole test program.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    fs,
    io::{ErrorKind, Result},
    net::{Ipv4Addr, TcpListener, TcpStream, UdpSocket},
    ops::Range,
    os::unix::net::{UnixDatagram, UnixListener, UnixStream},
    path::Path,
    process::{Command, Stdio},
    thread,
};

use sayw_core::files;
use sayw_runtime::lockdown::{self, Rights};

/// Everything here is on this device.
fn at(port: u16) -> (Ipv4Addr, u16) {
    (Ipv4Addr::LOCALHOST, port)
}

/// A port in this range where nothing listens yet.
fn listener_in(ports: Range<u16>) -> TcpListener {
    let mut ports = ports.into_iter();
    ports
        .find_map(|port| TcpListener::bind(at(port)).ok())
        .unwrap()
}

/// What still works, out of everything that someone who broke in might try.
fn possible(folder: &Path, server: u16, other_program: u16) -> Vec<&'static str> {
    let path = |name: &str| folder.join(name);
    let attempts: Vec<(&str, Result<()>)> = vec![
        ("read settings", fs::read(path("settings/key")).map(drop)),
        ("change settings", fs::write(path("settings/key"), "mine")),
        ("add settings", fs::write(path("settings/new"), "mine")),
        ("delete settings", fs::remove_file(path("settings/key"))),
        ("read other files", fs::read(path("private")).map(drop)),
        ("look around", fs::read_dir(folder).map(drop)),
        ("write other files", fs::write(path("new"), "mine")),
        ("read state", fs::read(path("state/now")).map(drop)),
        (
            "change state",
            files::replace(&path("state/now"), b"changed"),
        ),
        ("ask a server", TcpStream::connect(at(server)).map(drop)),
        (
            "ask another program",
            TcpStream::connect(at(other_program)).map(drop),
        ),
        ("listen", TcpListener::bind(at(0)).map(drop)),
        (
            "send a message",
            UdpSocket::bind(at(0))
                .and_then(|own| own.send_to(b"", at(9)))
                .map(drop),
        ),
        (
            "ask a system service",
            UnixStream::connect(path("socket")).map(drop),
        ),
        (
            "message a system service",
            UnixDatagram::unbound().map(drop),
        ),
        ("run a program", Command::new("true").status().map(drop)),
    ];
    let still_works = |(name, result): (_, Result<()>)| match result {
        Ok(()) => Some(name),
        Err(error) => {
            assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{name}: {error}");
            None
        }
    };
    attempts.into_iter().filter_map(still_works).collect()
}

#[test]
fn a_program_can_give_up_everything_that_it_does_not_need() {
    let folder = &tempfile::tempdir().unwrap().keep();
    // This program will not be allowed to delete it, so another one does that at the end.
    let mut cleaner = Command::new("sh")
        .args(["-c", r#"cat; rm -r "$1""#, "sh"])
        .arg(folder)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    for name in ["settings", "state"] {
        fs::create_dir(folder.join(name)).unwrap();
    }
    for name in ["settings/key", "state/now", "private"] {
        fs::write(folder.join(name), "text").unwrap();
    }
    let _system_service = UnixListener::bind(folder.join("socket")).unwrap();
    let server = listener_in(20_000..21_000);
    let other_program = listener_in(21_000..22_000);
    let port = |listener: &TcpListener| listener.local_addr().unwrap().port();
    let (server, other_program) = (port(&server), port(&other_program));

    let all = possible(folder, server, other_program);
    assert_eq!(all.len(), 16, "{all:?}");
    fs::write(folder.join("settings/key"), "text").unwrap();

    let is_enforced = lockdown::keep_only(&Rights {
        read: &[&folder.join("settings"), &folder.join("not-there")],
        write: &folder.join("state"),
        connect_to: 20_000..21_000,
        listen_on: 22_000..23_000,
    });
    assert!(is_enforced.unwrap(), "this kernel can't enforce it");

    let expected = [
        "read settings",
        "read state",
        "change state",
        "ask a server",
        "send a message",
    ];
    assert_eq!(possible(folder, server, other_program), expected);
    listener_in(22_000..23_000);
    // Later threads can't do more, and the program can still use signals, which need a
    // pair of connected sockets.
    thread::scope(|scope| {
        let later = scope.spawn(|| possible(folder, server, other_program));
        assert_eq!(later.join().unwrap(), expected);
    });
    UnixStream::pair().unwrap();
    assert_eq!(
        UnixDatagram::pair().unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    assert!(cleaner.wait().unwrap().success());
}
