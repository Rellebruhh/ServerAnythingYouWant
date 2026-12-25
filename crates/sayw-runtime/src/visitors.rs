//! Lets many visitors use a website at once, and none of them use it up.

use std::{
    io::{self, IoSlice},
    net::{SocketAddr, SocketAddrV4},
    path::Path,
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
use rustix::net::sockopt;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpSocket, TcpStream, UnixListener, UnixSocket, UnixStream},
    sync::Semaphore,
    task::JoinSet,
    time::{Instant, Sleep, sleep, timeout},
};
use tokio_util::either::Either;

/// The most RAM that a request may take up. Browsers send far less.
const LARGEST_REQUEST: usize = 32 * 1024;

/// What the kernel keeps for each visitor who hasn't read it yet. On its own it would
/// keep up to several megabytes, which a crowd could use to exhaust the site's RAM.
/// This is still enough for 3 GB per second, because visitors are always programs on
/// this device.
const TO_VISITOR: u32 = 64 * 1024;
const FROM_VISITOR: u32 = 16 * 1024;

/// The most that the kernel keeps for a visitor who came to a file. It doubles what it is
/// told, and goes over that by up to one block.
pub(crate) const KEPT_FOR_EACH: u64 = 3 * TO_VISITOR as u64;

/// How many visitors can wait to be let in. Others would try again after a second.
const WAITING: u32 = 512;

/// What visitors may take up.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How many connections can be open at once. More visitors wait for their turn.
    pub connections: usize,
    /// How long a visitor may take to ask for a page, to take any part of it, and to
    /// take the last part.
    pub patience: Duration,
}

/// A port that visitors can come to, or a file.
#[derive(Debug)]
pub struct Door(Either<TcpListener, UnixListener>);

type Connection = Either<TcpStream, UnixStream>;

impl Door {
    /// Opens a port. Visitors can connect from then on, so what the kernel may keep for
    /// each of them is limited before that.
    ///
    /// # Errors
    ///
    /// Returns an error if another program is using the port.
    pub fn open(address: SocketAddrV4) -> io::Result<Self> {
        let socket = TcpSocket::new_v4()?;
        // Connections that have just ended would otherwise block the port for a minute.
        socket.set_reuseaddr(true)?;
        // Every connection takes these settings over.
        socket.set_send_buffer_size(TO_VISITOR)?;
        socket.set_recv_buffer_size(FROM_VISITOR)?;
        // Whatever isn't taken goes away with the connection. The kernel would otherwise
        // keep it for minutes, in the site's RAM.
        socket.set_zero_linger()?;
        // Send small pages at once. Without this they can wait about 40 ms.
        socket.set_nodelay(true)?;
        socket.bind(address.into())?;
        socket.listen(WAITING).map(|port| Self(Either::Left(port)))
    }

    /// Creates a file that only programs with a right to its folder can connect to. Every
    /// program on this device could connect to a port.
    ///
    /// # Errors
    ///
    /// Returns an error if there is a file already.
    pub fn open_file(path: &Path) -> io::Result<Self> {
        let socket = UnixSocket::new_stream()?;
        socket.bind(path)?;
        socket.listen(WAITING).map(|file| Self(Either::Right(file)))
    }

    /// The address that visitors use, if it is a port.
    ///
    /// # Errors
    ///
    /// Returns an error if it is a file, or if the kernel doesn't say.
    pub fn address(&self) -> io::Result<SocketAddr> {
        match &self.0 {
            Either::Left(port) => port.local_addr(),
            Either::Right(_) => Err(io::ErrorKind::Unsupported.into()),
        }
    }

    async fn let_in(&self) -> io::Result<Connection> {
        match &self.0 {
            Either::Left(port) => port
                .accept()
                .await
                .map(|(visitor, _)| Either::Left(visitor)),
            Either::Right(file) => {
                let (visitor, _) = file.accept().await?;
                // Such a connection doesn't take over any settings.
                sockopt::set_socket_send_buffer_size(&visitor, TO_VISITOR as usize)?;
                Ok(Either::Right(visitor))
            }
        }
    }
}

/// Answers visitors until the task is dropped.
///
/// # Errors
///
/// Returns an error if the port stops working.
pub async fn serve(door: Door, pages: Router, limits: Limits) -> io::Result<()> {
    let places = Arc::new(Semaphore::new(limits.connections));
    let pages = pages.layer(from_fn_with_state(Arc::clone(&places), make_room));
    let mut http = http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(limits.patience)
        .max_buf_size(LARGEST_REQUEST);
    let mut visitors = JoinSet::new();
    loop {
        let Ok(stream) = door.let_in().await else {
            // Either this visitor has left already, or there are too many open files.
            sleep(Duration::from_millis(100)).await;
            continue;
        };
        let place = Arc::clone(&places).acquire_owned().await;
        let place = place.map_err(io::Error::other)?;
        let mut visit = http.serve_connection(
            TokioIo::new(Visitor::new(stream, limits.patience)),
            TowerToHyperService::new(pages.clone()),
        );
        visitors.spawn(async move {
            // What goes wrong concerns this visitor only. The patience is used up then.
            let is_over = (&mut visit).await.is_err();
            let patience = if is_over {
                Duration::ZERO
            } else {
                limits.patience
            };
            let visitor = visit.into_parts().io.into_inner();
            timeout(patience, visitor.leave()).await.ok();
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
    stream: Connection,
    patience: Duration,
    /// When the patience ends. It only counts while something can't be sent.
    deadline: Pin<Box<Sleep>>,
    is_stuck: bool,
}

impl Visitor {
    fn new(stream: Connection, patience: Duration) -> Self {
        Self {
            stream,
            patience,
            deadline: Box::pin(sleep(patience)),
            is_stuck: false,
        }
    }

    /// Waits until the visitor has taken everything. Until then the kernel keeps the rest.
    async fn leave(mut self) -> io::Result<()> {
        self.stream.shutdown().await?;
        // Most visitors leave as well now. Whatever else they say doesn't matter.
        let mut ignored = [0; 1024];
        while self.stream.read(&mut ignored).await? > 0 {}
        // Some do so before they have taken everything. A connection only loses its other
        // end once that has happened.
        while matches!(&self.stream, Either::Left(port) if port.peer_addr().is_ok()) {
            sleep(Duration::from_millis(50)).await;
        }
        Ok(())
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
    use axum::routing::get;
    use tempfile::TempDir;
    use tokio::task::AbortHandle;

    use super::*;

    const PATIENCE: Duration = Duration::from_millis(400);
    /// Far more than the network layer keeps for a visitor who doesn't read.
    const LARGE: usize = 32 << 20;
    /// Less than that. The site itself has nothing left to send then.
    const MEDIUM: usize = 40 << 10;

    struct Site {
        address: Either<SocketAddr, TempDir>,
        server: AbortHandle,
    }

    impl Drop for Site {
        fn drop(&mut self) {
            self.server.abort();
        }
    }

    impl Site {
        /// Visitors come to a port. The first one connects before anyone is let in, because
        /// the site shares its thread with the test.
        fn with_room_for(connections: usize) -> Self {
            let door = Door::open("127.0.0.1:0".parse().unwrap()).unwrap();
            let address = Either::Left(door.address().unwrap());
            Self::behind(door, address, connections)
        }

        /// One site like that, and one whose visitors come to a file.
        fn each_with_room_for(connections: usize) -> [Self; 2] {
            let folder = tempfile::tempdir().unwrap();
            let door = Door::open_file(&folder.path().join("door")).unwrap();
            let with_file = Self::behind(door, Either::Right(folder), connections);
            [Self::with_room_for(connections), with_file]
        }

        /// `/` is a short page.
        fn behind(door: Door, address: Either<SocketAddr, TempDir>, connections: usize) -> Self {
            let pages = Router::new()
                .route("/", get(async || "hello"))
                .route("/medium", get(async || vec![b'x'; MEDIUM]))
                .route("/large", get(async || vec![b'x'; LARGE]));
            let limits = Limits {
                connections,
                patience: PATIENCE,
            };
            let server = tokio::spawn(serve(door, pages, limits)).abort_handle();
            Self { address, server }
        }

        async fn visit(&self, request: &str) -> Connection {
            let mut visitor = match &self.address {
                Either::Left(port) => Either::Left(TcpStream::connect(port).await.unwrap()),
                Either::Right(folder) => {
                    let door = folder.path().join("door");
                    Either::Right(UnixStream::connect(door).await.unwrap())
                }
            };
            visitor.write_all(request.as_bytes()).await.unwrap();
            visitor
        }

        fn port(&self) -> SocketAddr {
            match &self.address {
                Either::Left(port) => *port,
                Either::Right(_) => panic!("it has no port"),
            }
        }

        /// A visitor whose own network layer takes next to nothing either.
        async fn visit_from_a_full_house(&self, request: &str) -> TcpStream {
            let visitor = TcpSocket::new_v4().unwrap();
            visitor.set_recv_buffer_size(2048).unwrap();
            let mut visitor = visitor.connect(self.port()).await.unwrap();
            visitor.write_all(request.as_bytes()).await.unwrap();
            visitor
        }
    }

    fn ask_for(path: &str) -> String {
        format!("GET {path} HTTP/1.1\r\nHost: site\r\n\r\n")
    }

    /// Reads the answer to one request for the short page.
    async fn read_hello(visitor: &mut Connection) -> String {
        let mut answer = Vec::new();
        while !answer.ends_with(b"hello") {
            assert_ne!(visitor.read_buf(&mut answer).await.unwrap(), 0, "no answer");
        }
        String::from_utf8(answer).unwrap()
    }

    /// Waits until the site ends the connection, and says how long that took.
    async fn time_until_sent_away(visitor: &mut Connection) -> Duration {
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
        for site in Site::each_with_room_for(10) {
            for beginning in ["", "GET / HTTP/1.1\r\nHost: si"] {
                let mut visitor = site.visit(beginning).await;
                let time = time_until_sent_away(&mut visitor).await;
                assert!(time >= PATIENCE.mul_f32(0.9), "too early: {time:?}");
            }
            // The next page counts as well. Nothing is lost, so it isn't an error.
            let mut visitor = site.visit(&ask_for("/")).await;
            read_hello(&mut visitor).await;
            let mut buffer = [0; 1];
            let goodbye = timeout(PATIENCE * 10, visitor.read(&mut buffer)).await;
            assert_eq!(goodbye.expect("it may stay").unwrap(), 0);
        }
    }

    #[tokio::test]
    async fn asking_letter_by_letter_does_not_help() {
        for site in Site::each_with_room_for(10) {
            let mut visitor = site.visit("GET / HTTP/1.1\r\nHost: site\r\nX: ").await;
            let started = Instant::now();
            while visitor.write_all(b"x").await.is_ok() {
                assert!(started.elapsed() < PATIENCE * 10, "it is still listening");
                sleep(PATIENCE / 10).await;
            }
        }
    }

    #[tokio::test]
    async fn a_visitor_who_takes_nothing_makes_room() {
        for site in Site::each_with_room_for(1) {
            let _idle = site.visit(&ask_for("/large")).await;
            let mut next = site.visit(&ask_for("/")).await;
            let started = Instant::now();
            let answer = timeout(PATIENCE * 10, read_hello(&mut next)).await;
            let time = started.elapsed();
            // At first, the kernel takes a bit more for the idle one now and then. On phones
            // that is up to a megabyte.
            assert!(answer.is_ok() && time < PATIENCE * 4, "it took {time:?}");
        }
    }

    /// Otherwise a crowd could use up all RAM of a phone.
    #[tokio::test]
    async fn the_kernel_keeps_little_for_visitors_who_come_to_a_file() {
        let [_, site] = Site::each_with_room_for(1);
        let mut idle = site.visit(&ask_for("/large")).await;
        read_hello(&mut site.visit(&ask_for("/")).await).await;
        let mut kept = Vec::new();
        idle.read_to_end(&mut kept).await.ok();
        // The kernel doubles what it is told, and goes over it by one block.
        let kept = kept.len() as u64;
        assert!((0..KEPT_FOR_EACH).contains(&kept), "{kept} bytes");
    }

    /// Somebody asks for a last page and doesn't read it. The kernel keeps it for them, so
    /// it must count as a visit for that long. Others could leave theirs as well.
    async fn leaves_an_answer_behind(says_goodbye: bool) {
        let site = Site::with_room_for(1);
        let last_wish = "GET /medium HTTP/1.1\r\nHost: site\r\nConnection: close\r\n\r\n";
        let mut visitor = site.visit_from_a_full_house(last_wish).await;
        if says_goodbye {
            sleep(PATIENCE / 10).await;
            visitor.shutdown().await.unwrap();
        }
        let mut next = site.visit(&ask_for("/")).await;
        let answer = timeout(PATIENCE / 2, read_hello(&mut next)).await;
        assert!(answer.is_err(), "the place was free");
        let answer = timeout(PATIENCE * 2, read_hello(&mut next)).await;
        assert!(answer.is_ok(), "the place stayed taken");

        // The kernel gives up the rest together with the place.
        let mut taken = Vec::new();
        let end = visitor.read_to_end(&mut taken).await;
        assert!(taken.len() < MEDIUM, "it still got {} bytes", taken.len());
        assert_eq!(end.unwrap_err().kind(), io::ErrorKind::ConnectionReset);
    }

    #[tokio::test]
    async fn a_visitor_who_has_not_taken_everything_keeps_the_place() {
        leaves_an_answer_behind(false).await;
    }

    #[tokio::test]
    async fn a_visitor_who_says_goodbye_too_early_keeps_the_place() {
        leaves_an_answer_behind(true).await;
    }

    #[tokio::test]
    async fn a_visitor_who_leaves_makes_room_at_once() {
        for site in Site::each_with_room_for(1) {
            let started = Instant::now();
            for _ in 0..50 {
                read_hello(&mut site.visit(&ask_for("/")).await).await;
            }
            assert!(started.elapsed() < PATIENCE, "{:?}", started.elapsed());
        }
    }

    #[tokio::test]
    async fn a_slow_visitor_gets_everything() {
        for site in Site::each_with_room_for(10) {
            let mut visitor = site.visit(&ask_for("/large")).await;
            let started = Instant::now();
            let (mut buffer, mut taken) = (vec![0; LARGE / 16], 0);
            while taken < LARGE {
                sleep(PATIENCE / 8).await;
                taken += visitor.read_exact(&mut buffer).await.unwrap();
            }
            assert!(started.elapsed() > PATIENCE, "this visitor wasn't slow");
        }
    }

    #[tokio::test]
    #[cfg_attr(target_os = "android", ignore = "old versions let only 128 wait")]
    async fn a_sudden_crowd_gets_in() {
        let site = Site::with_room_for(10);
        read_hello(&mut site.visit(&ask_for("/")).await).await;
        // The site can't let anyone in meanwhile, because it shares this thread. Whoever
        // finds the queue full would only try again after a second.
        let _crowd = [(); 400].map(|()| {
            let patience = Duration::from_millis(500);
            std::net::TcpStream::connect_timeout(&site.port(), patience).unwrap()
        });
    }

    #[tokio::test]
    async fn visitors_wait_for_their_turn() {
        for site in Site::each_with_room_for(2) {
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

    #[tokio::test]
    async fn a_file_can_be_a_door_only_once() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("door");
        let door = Door::open_file(&path).unwrap();
        assert!(Door::open_file(&path).is_err());
        assert!(door.address().is_err());
    }
}
