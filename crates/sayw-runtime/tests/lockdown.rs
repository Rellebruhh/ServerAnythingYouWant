//! In a file of its own, because giving up rights affects the whole test program.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream, UdpSocket},
    process::Command,
    sync::mpsc,
    thread,
};

use sayw_runtime::lockdown;

/// The kinds of attack that are still possible.
fn possible(address: std::net::SocketAddr) -> Vec<&'static str> {
    let attempts = [
        ("connect", TcpStream::connect(address).map(drop)),
        ("send a message", UdpSocket::bind("127.0.0.1:0").map(drop)),
        ("listen", TcpListener::bind("127.0.0.1:0").map(drop)),
        ("run a program", Command::new("true").status().map(drop)),
    ];
    let still_works = |(name, result): (_, std::io::Result<()>)| match result {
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
    assert_eq!(
        possible(address),
        ["connect", "send a message", "listen", "run a program"]
    );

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
