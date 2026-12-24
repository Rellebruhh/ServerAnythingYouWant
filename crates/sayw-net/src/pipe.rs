//! Carries data between programs on this device and a paired device.

use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use iroh::endpoint::{RecvStream, SendStream};
use serde::Serialize;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::{TcpStream, UnixStream},
    time::{Instant, timeout},
};

use crate::{
    link::{Opened, Unavailable},
    message::{self, MessageError},
};

/// How much is read at once.
const BLOCK_BYTES: usize = 32 * 1024;

/// After this much without a pause it counts as a large transfer, which lets everything
/// else go first.
const LARGE_BYTES: usize = 256 * 1024;

/// A pause this long means that something new starts.
const PAUSE: Duration = Duration::from_millis(50);

/// The error code of data that ended halfway.
const BROKEN: u32 = 1;

/// A connection to a program on this device. Unless it ended well, the program learns
/// that it was broken off.
pub(crate) struct Program {
    stream: TcpStream,
    has_ended_well: bool,
}

impl Program {
    pub fn new(stream: TcpStream) -> Self {
        // Small messages would otherwise wait about 40 ms. Without it everything is
        // slower but still works.
        stream.set_nodelay(true).ok();
        Self {
            stream,
            has_ended_well: false,
        }
    }

    /// Tells a visitor why there is no answer. Only browsers can show it.
    pub async fn apologise(mut self, reason: &str, asks_for_a_page: bool) {
        let asks_for_a_page = asks_for_a_page || {
            let mut start = [0; 8];
            let peeked = timeout(Duration::from_secs(1), self.stream.peek(&mut start)).await;
            matches!(peeked, Ok(Ok(_))) && is_web_request(&start)
        };
        if !asks_for_a_page {
            return;
        }
        let answer = format!(
            "HTTP/1.1 502 Bad Gateway\r\nContent-Type: text/plain; charset=utf-8\r\n\
             Content-Length: {}\r\nCache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{reason}",
            reason.len()
        );
        let sent = async {
            self.stream.write_all(answer.as_bytes()).await?;
            self.stream.shutdown().await?;
            // Closing with unread data would take the answer back.
            let mut rest = Vec::with_capacity(BLOCK_BYTES);
            while self.stream.read_buf(&mut rest).await? > 0 {
                rest.clear();
            }
            io::Result::Ok(())
        };
        let sent = timeout(Duration::from_secs(2), sent).await;
        self.has_ended_well = matches!(sent, Ok(Ok(())) | Err(_));
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        if !self.has_ended_well {
            // A normal end would make half a download look complete.
            self.stream.set_zero_linger().ok();
        }
    }
}

/// Who ended a transfer before it was complete.
pub(crate) enum StoppedBy {
    TheProgram,
    TheOtherDevice,
}

/// Data for the other device. Unless it is finished, the other device learns that it was
/// broken off. The library alone would end it as if it were complete.
#[derive(Debug)]
pub(crate) struct Outgoing {
    stream: SendStream,
    is_finished: bool,
}

impl Outgoing {
    pub fn new(stream: SendStream) -> Self {
        Self {
            stream,
            is_finished: false,
        }
    }

    pub async fn say<T: Serialize>(&mut self, message: &T) -> Result<(), MessageError> {
        message::send(&mut self.stream, message).await
    }

    /// Marks the end of the data. If that fails, it counts as broken off.
    pub fn finish(&mut self) {
        self.is_finished = self.stream.finish().is_ok();
    }

    /// Sends everything that a program says, and then finishes.
    pub async fn send_from(
        &mut self,
        program: &mut (impl AsyncRead + Unpin),
        on_first: impl FnOnce(&[u8]),
    ) -> Result<(), StoppedBy> {
        let mut on_first = Some(on_first);
        let mut block = Vec::with_capacity(BLOCK_BYTES);
        let mut without_pause: usize = 0;
        let mut is_large = false;
        loop {
            block.clear();
            let asked = Instant::now();
            match program.read_buf(&mut block).await {
                Ok(0) => {
                    self.finish();
                    return Ok(());
                }
                Ok(_) => {}
                Err(_) => return Err(StoppedBy::TheProgram),
            }
            if let Some(on_first) = on_first.take() {
                on_first(&block);
            }
            if asked.elapsed() > PAUSE {
                without_pause = 0;
            }
            without_pause = without_pause.saturating_add(block.len());
            if is_large != (without_pause > LARGE_BYTES) {
                is_large = !is_large;
                // If the stream has ended, the next line notices it.
                self.stream.set_priority(if is_large { -1 } else { 0 }).ok();
            }
            if self.stream.write_all(&block).await.is_err() {
                return Err(StoppedBy::TheOtherDevice);
            }
        }
    }
}

impl Drop for Outgoing {
    fn drop(&mut self) {
        if !self.is_finished {
            self.stream.reset(BROKEN.into()).ok();
        }
    }
}

/// Passes on everything that the other device says, and then its end.
async fn receive_into(
    incoming: &mut RecvStream,
    program: &mut (impl AsyncWrite + Unpin),
) -> io::Result<()> {
    while let Some(block) = incoming.read_chunk(BLOCK_BYTES).await? {
        program.write_all(&block).await?;
    }
    program.shutdown().await
}

/// Connects a server on this device to a visitor on the other one, until both have
/// finished.
pub(crate) async fn serve(mut server: Program, mut outgoing: Outgoing, mut incoming: RecvStream) {
    let (mut read, mut write) = server.stream.split();
    let ended = tokio::try_join!(
        async { outgoing.send_from(&mut read, |_| ()).await.map_err(|_| ()) },
        async {
            receive_into(&mut incoming, &mut write)
                .await
                .map_err(|_| ())
        },
    );
    server.has_ended_well = ended.is_ok();
}

/// Connects a program on this device to one on the other, until both have finished or one
/// of them breaks off.
pub(crate) async fn pass_on(
    mut program: UnixStream,
    mut outgoing: Outgoing,
    mut incoming: RecvStream,
) {
    let (mut read, mut write) = program.split();
    let ended = tokio::try_join!(
        async { outgoing.send_from(&mut read, |_| ()).await.map_err(|_| ()) },
        async {
            receive_into(&mut incoming, &mut write)
                .await
                .map_err(|_| ())
        },
    );
    // Their messages say themselves whether they are complete.
    ended.ok();
}

/// Why a visit ended early.
enum Ended {
    /// The other device said no, or nothing at all.
    Refused(Option<Unavailable>),
    /// It broke off halfway.
    Broken,
}

/// Connects a visitor on this device to a server on the other one, until both have
/// finished. If the other device says no, or nothing within `patience`, `explain` puts
/// that into words.
pub(crate) async fn visit(
    mut visitor: Program,
    mut outgoing: Outgoing,
    mut incoming: RecvStream,
    patience: Duration,
    explain: impl FnOnce(Option<Unavailable>) -> String,
) {
    let asks_for_a_page = AtomicBool::new(false);
    let (mut read, mut write) = visitor.stream.split();
    let ended = tokio::try_join!(
        // It goes out at once, without waiting for a yes, which saves a round trip.
        async {
            let on_first = |start: &[u8]| {
                asks_for_a_page.store(is_web_request(start), Ordering::Relaxed);
            };
            match outgoing.send_from(&mut read, on_first).await {
                Err(StoppedBy::TheProgram) => Err(Ended::Broken),
                // The other device no longer listens, but what it said is still to come.
                Ok(()) | Err(StoppedBy::TheOtherDevice) => Ok(()),
            }
        },
        async {
            match timeout(patience, message::receive(&mut incoming)).await {
                Ok(Ok(Opened::Yes)) => {}
                Ok(Ok(Opened::No(reason))) => return Err(Ended::Refused(Some(reason))),
                Ok(Err(_)) | Err(_) => return Err(Ended::Refused(None)),
            }
            let received = receive_into(&mut incoming, &mut write).await;
            received.map_err(|_| Ended::Broken)
        },
    );
    match ended {
        Ok(_) => visitor.has_ended_well = true,
        Err(Ended::Broken) => {}
        Err(Ended::Refused(reason)) => {
            let asks_for_a_page = asks_for_a_page.into_inner();
            visitor.apologise(&explain(reason), asks_for_a_page).await;
        }
    }
}

/// Whether this is the start of what a browser sends.
fn is_web_request(start: &[u8]) -> bool {
    const METHODS: [&[u8]; 7] = [
        b"GET ", b"HEAD ", b"POST ", b"PUT ", b"DELETE ", b"PATCH ", b"OPTIONS",
    ];
    METHODS.iter().any(|method| start.starts_with(method))
}
