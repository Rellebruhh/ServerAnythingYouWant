//! Lets many visitors use a website at once, and none of them use it up.

use std::{
    io::{self, IoSlice},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, header::CONNECTION},
    middleware::{Next, from_fn_with_state},
    response::Response,
};
use hyper::server::conn::http1;
use hyper_util::{
    rt::{TokioIo, TokioTimer},
    service::TowerToHyperService,
};
use rustix::net::{
    listen,
    sockopt::{set_socket_recv_buffer_size, set_socket_send_buffer_size},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::JoinSet,
    time::{Instant, Sleep, sleep},
};

/// The most RAM that a request may take up. Browsers send far less.
const LARGEST_REQUEST: usize = 32 * 1024;

/// What the kernel keeps for each visitor who hasn't read it yet. On its own it would
/// keep up to several megabytes, which a crowd could use to exhaust the site's RAM.
/// This is still enough for 3 GB per second, because visitors are always programs on
/// this device.
const TO_VISITOR: usize = 64 * 1024;
const FROM_VISITOR: usize = 16 * 1024;

/// How many visitors can wait to be let in. Others would try again after a second.
const WAITING: i32 = 512;

/// What visitors may take up.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How many connections can be open at once. More visitors wait for their turn.
    pub connections: usize,
    /// How long a visitor may take to ask for a page, and how long to take any of it.
    pub patience: Duration,
}

/// Answers visitors until the task is dropped.
///
/// # Errors
///
/// Returns an error if the listener stops working.
pub async fn serve(listener: TcpListener, pages: Router, limits: Limits) -> io::Result<()> {
    // Every connection takes these sizes over from the listener.
    set_socket_send_buffer_size(&listener, TO_VISITOR)?;
    set_socket_recv_buffer_size(&listener, FROM_VISITOR)?;
    listen(&listener, WAITING)?;
    let places = Arc::new(Semaphore::new(limits.connections));
    let pages = pages.layer(from_fn_with_state(Arc::clone(&places), make_room));
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(limits.patience)
        .max_buf_size(LARGEST_REQUEST);
    let mut visitors = JoinSet::new();
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            // Either this visitor has left already, or there are too many open files.
            sleep(Duration::from_millis(100)).await;
            continue;
        };
        let place = Arc::clone(&places).acquire_owned().await;
        let place = place.map_err(io::Error::other)?;
        // Send small pages at once. Without this they can wait about 40 ms. If it can't
        // be set, the site is slower but still works.
        stream.set_nodelay(true).ok();
        let visit = http.serve_connection(
            TokioIo::new(Visitor::new(stream, limits.patience)),
            TowerToHyperService::new(pages.clone()),
        );
        visitors.spawn(async move {
            // What goes wrong concerns this visitor only.
            visit.await.ok();
            drop(place);
        });
        while visitors.try_join_next().is_some() {}
    }
}

/// Asks visitors to leave after their answer if others may be waiting. Browsers would
/// otherwise stay for a while, in case they need another page.
async fn make_room(State(places): State<Arc<Semaphore>>, request: Request, next: Next) -> Response {
    let mut answer = next.run(request).await;
    if places.available_permits() == 0 {
        let close = HeaderValue::from_static("close");
        answer.headers_mut().insert(CONNECTION, close);
    }
    answer
}

/// A connection that ends if its visitor stops taking what is sent.
struct Visitor {
    stream: TcpStream,
    patience: Duration,
    /// When the patience ends. It only counts while something can't be sent.
    deadline: Pin<Box<Sleep>>,
    is_stuck: bool,
}

impl Visitor {
    fn new(stream: TcpStream, patience: Duration) -> Self {
        Self {
            stream,
            patience,
            deadline: Box::pin(sleep(patience)),
            is_stuck: false,
        }
    }

    /// Turns an attempt to send something into an error once it has taken too long.
    fn limit(
        &mut self,
        context: &mut Context<'_>,
        attempt: Poll<io::Result<usize>>,
    ) -> Poll<io::Result<usize>> {
        if attempt.is_ready() {
            self.is_stuck = false;
            return attempt;
        }
        if !self.is_stuck {
            self.is_stuck = true;
            let now = Instant::now();
            let deadline = now.checked_add(self.patience).unwrap_or(now);
            self.deadline.as_mut().reset(deadline);
        }
        let is_over = self.deadline.as_mut().poll(context);
        is_over.map(|()| Err(io::ErrorKind::TimedOut.into()))
    }
}

impl AsyncRead for Visitor {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_read(context, buffer)
    }
}

impl AsyncWrite for Visitor {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[u8],
    ) -> Poll<io::Result<usize>> {
        let attempt = Pin::new(&mut self.stream).poll_write(context, data);
        self.limit(context, attempt)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        data: &[IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        let attempt = Pin::new(&mut self.stream).poll_write_vectored(context, data);
        self.limit(context, attempt)
    }

    fn is_write_vectored(&self) -> bool {
        self.stream.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stream).poll_shutdown(context)
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "a wrong sum in a test only fails the test"
)]
mod tests {
    use std::net::SocketAddr;

    use axum::routing::get;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        task::AbortHandle,
        time::timeout,
    };

    use super::*;

    const PATIENCE: Duration = Duration::from_millis(400);
    /// Far more than the network layer keeps for a visitor who doesn't read.
    const LARGE: usize = 32 << 20;

    struct Site {
        address: SocketAddr,
        server: AbortHandle,
    }

    impl Drop for Site {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    impl Site {
        /// `/` is a short page, and `/large` a large file.
        async fn with_room_for(connections: usize) -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let pages = Router::new()
                .route("/", get(async || "hello"))
                .route("/large", get(async || vec![b'x'; LARGE]));
            let limits = Limits {
                connections,
                patience: PATIENCE,
            };
            let server = tokio::spawn(serve(listener, pages, limits)).abort_handle();
            Self { address, server }
        }

        async fn visit(&self, request: &str) -> TcpStream {
            let mut visitor = TcpStream::connect(self.address).await.unwrap();
            visitor.write_all(request.as_bytes()).await.unwrap();
            visitor
        }
    }

    fn ask_for(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: site\r\n\r\n")
    }

    /// Reads the answer to one request for the short page.
    async fn read_hello(visitor: &mut TcpStream) -> String {
        let mut answer = Vec::new();
        while !answer.ends_with(b"hello") {
            assert_ne!(visitor.read_buf(&mut answer).await.unwrap(), 0, "no answer");
        }
        String::from_utf8(answer).unwrap()
    }

    /// Waits until the site ends the connection, and says how long that took.
    async fn time_until_sent_away(visitor: &mut TcpStream) -> Duration {
        let started = Instant::now();
        let mut buffer = [0; 1024];
        let ended = timeout(PATIENCE * 10, async {
            // An error counts too, because the site may leave without listening further.
            while visitor.read(&mut buffer).await.is_ok_and(|read| read > 0) {}
        });
        ended.await.expect("the visitor was never sent away");
        started.elapsed()
    }

    #[tokio::test]
    async fn a_visitor_who_never_asks_is_sent_away() {
        let site = Site::with_room_for(10).await;
        for beginning in ["", "GET / HTTP/1.1\r\nHost: si"] {
            let mut visitor = site.visit(beginning).await;
            let time = time_until_sent_away(&mut visitor).await;
            assert!(time >= PATIENCE.mul_f32(0.9), "too early: {time:?}");
        }
        // The next page counts as well.
        let mut visitor = site.visit(&ask_for("/")).await;
        read_hello(&mut visitor).await;
        time_until_sent_away(&mut visitor).await;
    }

    #[tokio::test]
    async fn asking_letter_by_letter_does_not_help() {
        let site = Site::with_room_for(10).await;
        let mut visitor = site.visit("GET / HTTP/1.1\r\nHost: site\r\nX: ").await;
        let started = Instant::now();
        while visitor.write_all(b"x").await.is_ok() {
            assert!(started.elapsed() < PATIENCE * 10, "it is still listening");
            sleep(PATIENCE / 10).await;
        }
    }

    #[tokio::test]
    async fn a_visitor_who_takes_nothing_makes_room() {
        let site = Site::with_room_for(1).await;
        let _idle = site.visit(&ask_for("/large")).await;
        let mut next = site.visit(&ask_for("/")).await;
        let answer = timeout(PATIENCE * 10, read_hello(&mut next)).await;
        answer.expect("the first visitor keeps the place");
    }

    #[tokio::test]
    async fn a_slow_visitor_gets_everything() {
        let site = Site::with_room_for(10).await;
        let mut visitor = site.visit(&ask_for("/large")).await;
        let started = Instant::now();
        let (mut buffer, mut taken) = (vec![0; LARGE / 16], 0);
        while taken < LARGE {
            sleep(PATIENCE / 8).await;
            taken += visitor.read_exact(&mut buffer).await.unwrap();
        }
        assert!(started.elapsed() > PATIENCE, "this visitor wasn't slow");
    }

    #[tokio::test]
    async fn a_sudden_crowd_gets_in() {
        let site = Site::with_room_for(10).await;
        read_hello(&mut site.visit(&ask_for("/")).await).await;
        // The site can't let anyone in meanwhile, because it shares this thread. Whoever
        // finds the queue full would only try again after a second.
        let _crowd = [(); 400].map(|()| {
            let patience = Duration::from_millis(500);
            std::net::TcpStream::connect_timeout(&site.address, patience).unwrap()
        });
    }

    #[tokio::test]
    async fn visitors_wait_for_their_turn() {
        let site = Site::with_room_for(2).await;
        let mut first = site.visit(&ask_for("/")).await;
        let answer = read_hello(&mut first).await;
        assert!(!answer.contains("connection: close"), "there is still room");
        let mut second = site.visit("").await;
        let mut third = site.visit(&ask_for("/")).await;
        let answer = timeout(PATIENCE / 2, read_hello(&mut third)).await;
        assert!(answer.is_err(), "there was no room for this one");

        // Whoever is served while others may be waiting has to leave afterwards.
        second.write_all(ask_for("/").as_bytes()).await.unwrap();
        let answer = read_hello(&mut second).await;
        assert!(answer.contains("connection: close"), "it may stay");
        read_hello(&mut third).await;
    }
}
