//! A port on this device that leads to a server of a paired device.

use std::{io, net::Ipv4Addr, ops::Range, time::Duration};

use sayw_core::{same_user::is_same_user, secret};
use tokio::{
    net::{TcpListener, TcpSocket, TcpStream},
    task::JoinSet,
    time::sleep,
};

/// The ports on this device that lead to servers of paired devices.
pub const PORTS: Range<u16> = 8500..8700;

/// How many visitors one server can have at the same time.
const MAX_VISITS: usize = 256;

/// How many more can wait for their turn. The kernel turns away the rest.
const MAX_WAITING: u32 = 1024;

/// Open until it is dropped, which also ends all visits.
#[derive(Debug)]
pub(crate) struct Door {
    port: u16,
    _open: JoinSet<()>,
}

impl Door {
    /// Opens the port that this server had before, or a free one. Every visitor is
    /// passed to `visit`. On a phone this always fails, because Android doesn't say whose
    /// program a visitor is, so every app could come in.
    pub fn open<F>(
        before: Option<u16>,
        visit: impl Fn(TcpStream) -> F + Send + 'static,
    ) -> io::Result<Self>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        if cfg!(target_os = "android") {
            return Err(io::ErrorKind::Unsupported.into());
        }
        let (port, listener) = listen(before)?;
        let mut open = JoinSet::new();
        open.spawn(welcome(listener, visit));
        Ok(Self { port, _open: open })
    }

    pub fn port(&self) -> u16 {
        self.port
    }
}

fn listen(before: Option<u16>) -> io::Result<(u16, TcpListener)> {
    // Starting anywhere in the range leaves a server's port free while it's closed for a
    // moment, instead of giving it to the next one.
    let [start] = secret::random()?;
    let others = PORTS.skip(usize::from(start)).chain(PORTS);
    let mut ports = before.into_iter().chain(others);
    let found = ports.find_map(|port| Some((port, listen_on(port).ok()?)));
    found.ok_or_else(|| io::Error::other("no port is free"))
}

fn listen_on(port: u16) -> io::Result<TcpListener> {
    let socket = TcpSocket::new_v4()?;
    // Visits that have just ended would otherwise keep the port busy for a minute.
    socket.set_reuseaddr(true)?;
    socket.bind((Ipv4Addr::LOCALHOST, port).into())?;
    socket.listen(MAX_WAITING)
}

async fn welcome<F>(listener: TcpListener, visit: impl Fn(TcpStream) -> F)
where
    F: Future<Output = ()> + Send + 'static,
{
    let Ok(address) = listener.local_addr() else {
        return;
    };
    let mut visits = JoinSet::new();
    loop {
        tokio::select! {
            visitor = listener.accept(), if visits.len() < MAX_VISITS => match visitor {
                // The devices of one person are paired, not of everyone who has an
                // account here.
                Ok((stream, from)) if is_same_user(from, address) => {
                    visits.spawn(visit(stream));
                }
                Ok(_) => {}
                // Too many open files, for example. That passes when visits end.
                Err(_) => sleep(Duration::from_millis(100)).await,
            },
            Some(_) = visits.join_next(), if !visits.is_empty() => {}
        }
    }
}
