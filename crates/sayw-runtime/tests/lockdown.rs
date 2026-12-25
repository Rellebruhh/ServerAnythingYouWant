//! In a file of its own, because giving up rights affects the whole test program.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    io::{self, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    process::Command,
    sync::mpsc,
    thread,
};

use rustix::process::{Pid, PidfdFlags, PidfdGetfdFlags, pidfd_getfd, pidfd_open};
use sayw_runtime::lockdown;

/// Takes over an open file of a program that belongs to the same user.
fn get_into(program: u32) -> io::Result<()> {
    if cfg!(target_os = "android") {
        // Android itself ends every app that tries this.
        return Err(ErrorKind::PermissionDenied.into());
    }
    let program = Pid::from_raw(program.cast_signed()).unwrap();
    let program = pidfd_open(program, PidfdFlags::empty())?;
    Ok(pidfd_getfd(program, 0, PidfdGetfdFlags::empty()).map(drop)?)
}

/// The kinds of attack that are still possible.
fn possible(address: std::net::SocketAddr) -> Vec<&'static str> {
    let attempts = [
        ("connect", TcpStream::connect(address).map(drop)),
        ("send a message", UdpSocket::bind("127.0.0.1:0").map(drop)),
        ("listen", TcpListener::bind("127.0.0.1:0").map(drop)),
        ("run a program", Command::new("true").status().map(drop)),
        ("get into another program", get_into(std::process::id())),
    ];
    let still_works = |(name, result): (_, io::Result<()>)| match result {
        Ok(()) => Some(name),
        Err(error) => {
            assert_eq!(error.kind(), ErrorKind::PermissionDenied, "{name}: {error}");
            None
        }
    };
    attempts.into_iter().filter_map(still_works).collect()
}

#[test]
fn a_locked_down_server_can_only_answer() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let mut visitor = TcpStream::connect(address).unwrap();
    // A thread that exists before the lockdown must be covered too.
    let (go, wait) = mpsc::channel::<()>();
    let earlier_thread = thread::spawn(move || {
        wait.recv().unwrap();
        possible(address)
    });
    let mut everything = vec!["connect", "send a message", "listen", "run a program"];
    if cfg!(not(target_os = "android")) {
        everything.push("get into another program");
    }
    assert_eq!(possible(address), everything);

    lockdown::give_up_rights().unwrap();
    go.send(()).unwrap();
    assert_eq!(possible(address), [""; 0]);
    assert_eq!(earlier_thread.join().unwrap(), [""; 0]);

    let (mut connection, _) = listener.accept().unwrap();
    connection.write_all(b"hello").unwrap();
    let mut reply = [0; 5];
    visitor.read_exact(&mut reply).unwrap();
    assert_eq!(&reply, b"hello");
}
