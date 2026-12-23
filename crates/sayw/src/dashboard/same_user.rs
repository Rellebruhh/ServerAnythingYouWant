//! Accepts connections only from programs of the same user. A browser is given its link
//! as a program option, which other users can see, so the login alone wouldn't keep them
//! out.

use std::{io, net::SocketAddr};

use axum::serve::Listener;
use sayw_core::same_user::is_same_user;
use tokio::net::{TcpListener, TcpStream};

/// A listener that hangs up on other users.
pub struct SameUser {
    listener: TcpListener,
    address: SocketAddr,
}

impl SameUser {
    /// Wraps a listener on `127.0.0.1`.
    pub fn new(listener: TcpListener) -> io::Result<Self> {
        let address = listener.local_addr()?;
        Ok(Self { listener, address })
    }
}

impl Listener for SameUser {
    type Io = TcpStream;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (TcpStream, SocketAddr) {
        loop {
            let (stream, client) = Listener::accept(&mut self.listener).await;
            if is_same_user(client, self.address) {
                // Small replies would otherwise wait about 40 ms. Without it the
                // dashboard is slower but still works.
                stream.set_nodelay(true).ok();
                return (stream, client);
            }
        }
    }

    fn local_addr(&self) -> io::Result<SocketAddr> {
        Ok(self.address)
    }
}
