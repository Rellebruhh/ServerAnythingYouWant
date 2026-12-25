//! In a file of its own, because giving up rights affects the whole test program.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    io::{self, ErrorKind, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    os::unix::net::{UnixListener, UnixStream},
    process::Command,
    sync::mpsc,
    thread,
};

use rustix::net::{AddressFamily, SocketType, socket};
use sayw_runtime::lockdown;

/// The kinds of attack that are still possible.
fn possible(address: SocketAddr) -> Vec<&'static str> {
    let open = |family, kind| -> io::Result<()> { Ok(socket(family, kind, None).map(drop)?) };
    let attempts = [
        ("connect", TcpStream::connect(address).map(drop)),
        ("listen", TcpListener::bind("[::1]:0").map(drop)),
        ("run a program", Command::new("true").status().map(drop)),
        (
            "use another protocol",
            open(AddressFamily::INET, SocketType::SEQPACKET),
        ),
        (
            "talk to nearby devices",
            open(AddressFamily::BLUETOOTH, SocketType::STREAM),
        ),
    ];
    let still_works = |(name, result): (_, io::Result<()>)| {
        // The system may not know such a thing, or refuse it for its own reasons.
        let is_refused = result.is_err_and(|error| error.raw_os_error() == Some(1));
        (!is_refused).then_some(name)
    };
    attempts.into_iter().filter_map(still_works).collect()
}

#[test]
fn a_program_can_keep_to_what_paired_devices_need() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    // A thread that exists before must be covered too.
    let (go, wait) = mpsc::channel::<()>();
    let earlier_thread = thread::spawn(move || {
        wait.recv().unwrap();
        possible(address)
    });
    let before = possible(address);
    assert!(before.contains(&"connect") && before.contains(&"run a program"));

    lockdown::keep_to_udp().unwrap();
    go.send(()).unwrap();
    assert_eq!(possible(address), [""; 0]);
    assert_eq!(earlier_thread.join().unwrap(), [""; 0]);

    // Devices exchange messages like this.
    for address in ["127.0.0.1:0", "[::1]:0"] {
        let [me, other] = [(); 2].map(|()| UdpSocket::bind(address).unwrap());
        me.send_to(b"hello", other.local_addr().unwrap()).unwrap();
        let mut message = [0; 5];
        other.recv(&mut message).unwrap();
        assert_eq!(&message, b"hello");
    }
    // This is where it finds out about networks.
    match socket(AddressFamily::NETLINK, SocketType::RAW, None) {
        Ok(_) => {}
        Err(error) => assert_ne!(io::Error::from(error).raw_os_error(), Some(1)),
    }
    // And servers are reached like this.
    let folder = tempfile::tempdir().unwrap();
    let door = folder.path().join("door");
    let server = UnixListener::bind(&door).unwrap();
    let mut visitor = UnixStream::connect(&door).unwrap();
    let (mut connection, _) = server.accept().unwrap();
    connection.write_all(b"hello").unwrap();
    let mut answer = [0; 5];
    visitor.read_exact(&mut answer).unwrap();
    assert_eq!(&answer, b"hello");
    assert_eq!(
        UnixStream::connect(folder.path().join("nope"))
            .unwrap_err()
            .kind(),
        ErrorKind::NotFound
    );
}
