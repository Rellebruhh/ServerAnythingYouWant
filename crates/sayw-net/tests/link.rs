//! Connects real devices over real connections, all on this computer, and attacks them.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "a panic is a failed test"
)]

use std::{
    collections::BTreeMap,
    fs,
    future::Future,
    io::ErrorKind::WouldBlock,
    net::{Ipv4Addr, SocketAddr},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr,
    endpoint::{Connection, presets},
};
use sayw_net::{
    device::Device,
    identity::{Identity, ThisDevice},
    link::{
        DeviceState::{self, Connected, Forgotten, NotConnected},
        Link, NotManaged, Place, Remembered, RemoteServer, ServerInfo, Servers, Unavailable,
    },
    network::Networks,
};
use sayw_runtime::server::ServerName;
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UnixSocket, UnixStream},
    time::{sleep, timeout},
};

/// Long enough for a slow computer, and far shorter than the limits inside the link.
const SOON: Duration = Duration::from_secs(5);

/// The servers of a device. Those without a place are stopped.
#[derive(Default)]
struct TestServers(Mutex<BTreeMap<ServerName, Option<Place>>>);

impl TestServers {
    fn set(&self, name: &str, address: Option<SocketAddr>) {
        self.put(name, address.map(Place::Address));
    }

    fn put(&self, name: &str, place: Option<Place>) {
        let name = name.parse().unwrap();
        self.0.lock().unwrap().insert(name, place);
    }

    fn remove(&self, name: &str) {
        self.0.lock().unwrap().remove(&name.parse().unwrap());
    }
}

impl Servers for TestServers {
    fn list(&self) -> Vec<ServerInfo> {
        let servers = self.0.lock().unwrap();
        let info = |(name, place): (&ServerName, &Option<Place>)| ServerInfo {
            name: name.clone(),
            is_running: place.is_some(),
        };
        servers.iter().map(info).collect()
    }

    fn find(&self, name: &ServerName) -> Result<Place, Unavailable> {
        let servers = self.0.lock().unwrap();
        let place = servers.get(name).ok_or(Unavailable::Unknown)?;
        place.clone().ok_or(Unavailable::Stopped)
    }
}

struct Side {
    me: ThisDevice,
    link: Link,
    servers: Arc<TestServers>,
    folder: TempDir,
}

impl Side {
    async fn new(name: &str) -> Self {
        let folder = tempfile::tempdir().unwrap();
        let identity = Identity::open(folder.path()).unwrap();
        let me = ThisDevice::new(identity, name.parse().unwrap(), 0);
        let servers = Arc::new(TestServers::default());
        let link = start(&me, &servers).await;
        Self {
            me,
            link,
            servers,
            folder,
        }
    }

    /// What another device remembers after pairing with this one.
    fn as_device(&self) -> Device {
        Device {
            name: self.me.name().clone(),
            id: self.me.id(),
            addresses: vec![(Ipv4Addr::LOCALHOST, self.link.port()).into()],
            manages: false,
        }
    }

    /// Lets another device manage this one, or not.
    fn let_manage(&self, other: &Side, manages: bool) {
        let device = Device {
            manages,
            ..other.as_device()
        };
        self.link.trust(vec![device], &[]);
    }

    fn trust(&self, others: &[&Side]) {
        let devices = others.iter().map(|other| other.as_device()).collect();
        self.link.trust(devices, &[]);
    }

    fn server(&self, name: &str) -> Option<RemoteServer> {
        let devices = self.link.devices();
        let mut servers = devices.into_iter().flat_map(|device| device.servers);
        servers.find(|server| server.name.as_str() == name)
    }

    /// Where this device finds a server of the other one.
    async fn address(&self, name: &str) -> SocketAddr {
        eventually(|| {
            self.server(name)?
                .port
                .map(|port| (Ipv4Addr::LOCALHOST, port).into())
        })
        .await
    }

    fn is_connected(&self) -> bool {
        let devices = self.link.devices();
        devices.iter().all(|device| device.state == Connected)
    }

    /// How the only device is that it is paired with.
    fn state(&self) -> DeviceState {
        self.link.devices()[0].state
    }
}

async fn start(me: &ThisDevice, servers: &Arc<TestServers>) -> Link {
    let servers: Arc<dyn Servers> = servers.clone();
    let link = Link::start(me, Networks::ThisDeviceOnly, servers).await;
    link.unwrap()
}

/// A laptop with this server, and a phone that is paired with it.
async fn laptop_and_phone(server: &str, address: SocketAddr) -> (Side, Side) {
    let (laptop, phone) = (Side::new("laptop").await, Side::new("phone").await);
    laptop.servers.set(server, Some(address));
    laptop.trust(&[&phone]);
    phone.trust(&[&laptop]);
    (laptop, phone)
}

/// Waits until there is a result.
async fn eventually<T>(mut attempt: impl FnMut() -> Option<T>) -> T {
    let started = Instant::now();
    loop {
        if let Some(result) = attempt() {
            return result;
        }
        assert!(started.elapsed() < SOON, "it never happened");
        sleep(Duration::from_millis(10)).await;
    }
}

/// A server that handles each connection like this, and counts them.
async fn server<F>(
    handle: impl Fn(TcpStream) -> F + Send + 'static,
) -> (SocketAddr, Arc<AtomicUsize>)
where
    F: Future<Output = ()> + Send + 'static,
{
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&count);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(handle(stream));
        }
    });
    (address, count)
}

/// Sends everything back, and ends when the visitor has finished.
async fn echo(mut stream: TcpStream) {
    let (mut read, mut write) = stream.split();
    tokio::io::copy(&mut read, &mut write).await.ok();
    write.shutdown().await.ok();
}

/// Sends data for as long as somebody reads it.
async fn endless(mut stream: TcpStream) {
    while stream.write_all(&[7; 4096]).await.is_ok() {}
}

/// Everything that arrives until the end, or the error that came instead.
async fn read_all(mut stream: TcpStream) -> std::io::Result<Vec<u8>> {
    let mut all = Vec::new();
    timeout(SOON, stream.read_to_end(&mut all))
        .await
        .expect("no end in sight")?;
    Ok(all)
}

/// Waits until this much has arrived.
async fn read(stream: &mut TcpStream, amount: usize) {
    let mut bytes = vec![0; amount];
    let reading = timeout(SOON, stream.read_exact(&mut bytes)).await;
    reading.expect("too slow").unwrap();
}

async fn get(address: SocketAddr) -> String {
    let mut stream = TcpStream::connect(address).await.unwrap();
    let request = format!("GET / HTTP/1.1\r\nHost: {address}\r\n\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    String::from_utf8(read_all(stream).await.unwrap()).unwrap()
}

/// A device with this key that doesn't keep to the rules.
async fn attacker(key: SecretKey) -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .secret_key(key)
        .alpns(vec![b"sayw/link/1".to_vec()])
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .bind()
        .await
        .unwrap()
}

fn key_of(side: &Side) -> SecretKey {
    let key = fs::read_to_string(side.folder.path().join("key")).unwrap();
    key.trim().parse().unwrap()
}

async fn reach(attacker: &Endpoint, side: &Side) -> Connection {
    let device = side.as_device();
    let addresses = device.addresses.into_iter().map(TransportAddr::Ip);
    let address = EndpointAddr::from_parts(device.id, addresses);
    attacker.connect(address, b"sayw/link/1").await.unwrap()
}

/// Sends these bytes on a new stream and returns the whole answer.
async fn say(connection: &Connection, bytes: &[u8]) -> Result<Vec<u8>, String> {
    let exchange = async {
        let failed = |error: &dyn std::fmt::Display| error.to_string();
        let (mut send, mut receive) = connection.open_bi().await.map_err(|e| failed(&e))?;
        send.write_all(bytes).await.map_err(|e| failed(&e))?;
        send.finish().map_err(|e| failed(&e))?;
        receive.read_to_end(1 << 20).await.map_err(|e| failed(&e))
    };
    timeout(SOON, exchange).await.expect("no answer")
}

/// A phone that is paired with a laptop that doesn't keep to the rules.
async fn phone_and_broken_laptop() -> (Side, Endpoint) {
    let laptop = attacker(SecretKey::generate()).await;
    let phone = Side::new("phone").await;
    phone.link.trust(vec![known_as("laptop", &laptop)], &[]);
    (phone, laptop)
}

fn known_as(name: &str, endpoint: &Endpoint) -> Device {
    Device {
        name: name.parse().unwrap(),
        id: endpoint.id(),
        addresses: endpoint.bound_sockets(),
        manages: false,
    }
}

/// Waits for the phone to call, and tells it about one server and these addresses.
async fn answer_call(laptop: &Endpoint, addresses: &str) -> Connection {
    let connection = laptop.accept().await.unwrap().await.unwrap();
    let (mut send, _request) = connection.accept_bi().await.unwrap();
    let port = laptop.bound_sockets()[0].port();
    let server = "{\"name\":\"blog\",\"is_running\":true}";
    let catalog = format!("{{\"servers\":[{server}],\"port\":{port},\"addresses\":[{addresses}]}}");
    send.write_all(&message(&catalog)).await.unwrap();
    send.finish().unwrap();
    send.stopped().await.unwrap();
    connection
}

fn message(text: &str) -> Vec<u8> {
    let length = u16::try_from(text.len()).unwrap().to_be_bytes();
    [&length[..], text.as_bytes()].concat()
}

/// That is how websites on phones do it.
#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn a_server_may_answer_at_a_file() {
    let folder = tempfile::tempdir().unwrap();
    let file = folder.path().join("site");
    let socket = UnixSocket::new_stream().unwrap();
    socket.bind(&file).unwrap();
    // It lets few visitors wait, and there are too many already.
    let site = socket.listen(1).unwrap();
    let mut crowd = Vec::new();
    while let Ok(visitor) = UnixStream::connect(&file).await {
        crowd.push(visitor);
    }

    let (address, _) = server(echo).await;
    let (phone, laptop) = laptop_and_phone("blog", address).await;
    phone.servers.put("blog", Some(Place::File(file.clone())));
    let address = laptop.address("blog").await;
    let visit = tokio::spawn(get(address));
    sleep(Duration::from_millis(200)).await;
    for _ in &crowd {
        site.accept().await.unwrap();
    }
    let (mut visitor, _) = timeout(SOON, site.accept()).await.unwrap().unwrap();
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        assert_ne!(visitor.read_buf(&mut request).await.unwrap(), 0);
    }
    assert!(request.starts_with(b"GET / HTTP/1.1\r\n"));
    visitor
        .write_all(b"HTTP/1.1 200 OK\r\n\r\nhello")
        .await
        .unwrap();
    drop(visitor);
    assert!(visit.await.unwrap().ends_with("\r\n\r\nhello"));

    // Nobody waits for one that has ended.
    let started = Instant::now();
    drop(site);
    assert!(get(address).await.starts_with("HTTP/1.1 502 "));
    fs::remove_file(file).unwrap();
    assert!(get(address).await.starts_with("HTTP/1.1 502 "));
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn a_paired_device_can_use_a_server() {
    let (address, _) = server(echo).await;
    let (laptop, phone) = laptop_and_phone("blog", address).await;
    let mut stream = TcpStream::connect(phone.address("blog").await)
        .await
        .unwrap();

    // A lot of data both ways at once, then an end in one direction only.
    let sent: Vec<u8> = (0..5_000_000_u32)
        .map(|n| n.to_be_bytes()[(n % 4) as usize])
        .collect();
    let (mut read, mut write) = stream.split();
    let mut received = Vec::new();
    let sending = async {
        write.write_all(&sent).await.unwrap();
        write.shutdown().await.unwrap();
    };
    let both = async { tokio::join!(sending, read.read_to_end(&mut received)).1 };
    timeout(Duration::from_secs(30), both)
        .await
        .unwrap()
        .unwrap();
    assert!(
        received == sent,
        "{} of {} bytes",
        received.len(),
        sent.len()
    );

    // It works in both directions, whoever connected first.
    phone.servers.set("photos", Some(address));
    laptop.link.refresh().await;
    assert!(laptop.server("photos").unwrap().port.is_some());
}

#[tokio::test]
async fn a_device_that_is_not_paired_gets_nothing() {
    let (address, visits) = server(echo).await;
    let (laptop, stranger) = (Side::new("laptop").await, Side::new("stranger").await);
    laptop.servers.set("secret-plans", Some(address));
    // The stranger knows the laptop's key and address, but isn't known there.
    stranger.trust(&[&laptop]);

    let connection = reach(&attacker(SecretKey::generate()).await, &laptop).await;
    for request in ["\"Servers\"", "{\"Open\":\"secret-plans\"}"] {
        let answer = say(&connection, &message(request)).await;
        assert!(answer.is_err(), "{answer:?}");
    }
    let known = eventually(|| {
        let device = stranger.link.devices().remove(0);
        (device.state == Forgotten).then_some(device)
    });
    let known = known.await;
    assert_eq!(known.servers, []);
    assert_eq!(visits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn removing_a_device_ends_its_connections_at_once() {
    let (address, visits) = server(endless).await;
    let (laptop, phone) = laptop_and_phone("music", address).await;
    let door = phone.address("music").await;
    let mut stream = TcpStream::connect(door).await.unwrap();
    stream.write_all(b"play").await.unwrap();
    read(&mut stream, 100_000).await;

    laptop.link.trust(Vec::new(), &[]);
    let removed = Instant::now();
    assert_eq!(laptop.link.devices(), []);
    // What was already on its way may still arrive, but then it ends as broken.
    read_all(stream).await.unwrap_err();
    assert!(
        removed.elapsed() < Duration::from_secs(1),
        "{:?}",
        removed.elapsed()
    );

    // It doesn't get back in.
    sleep(Duration::from_millis(1500)).await;
    let answer = get(door).await;
    assert!(answer.starts_with("HTTP/1.1 502 "), "{answer}");
    assert!(!phone.is_connected());
    assert_eq!(visits.load(Ordering::SeqCst), 1);
}

/// The other device may stop listening right after, if it has no more devices.
#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn a_removed_device_learns_it_even_if_it_can_not_ask_again() {
    let (address, _) = server(echo).await;
    let (laptop, phone) = laptop_and_phone("site", address).await;
    phone.address("site").await;
    laptop.link.trust(Vec::new(), &[]);
    laptop.link.close().await;
    eventually(|| (phone.state() == Forgotten).then_some(())).await;
    // It is no secret for its user, who can pair them again.
    let port = phone.server("site").unwrap().port.unwrap();
    let reply = get((Ipv4Addr::LOCALHOST, port).into()).await;
    assert!(reply.contains("Pair them again"), "{reply}");

    // A device that is only turned off is another matter.
    let (laptop, phone) = laptop_and_phone("site", address).await;
    phone.address("site").await;
    laptop.link.close().await;
    eventually(|| (phone.state() != Connected).then_some(())).await;
    assert_eq!(phone.state(), NotConnected);
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn pairing_another_device_does_not_disturb_the_first() {
    let (address, _) = server(endless).await;
    let (laptop, phone) = laptop_and_phone("music", address).await;
    let mut stream = TcpStream::connect(phone.address("music").await)
        .await
        .unwrap();
    read(&mut stream, 100_000).await;

    let tablet = Side::new("tablet").await;
    laptop.trust(&[&phone, &tablet]);
    tablet.trust(&[&laptop]);
    let door = tablet.address("music").await;
    let mut second = TcpStream::connect(door).await.unwrap();
    for stream in [&mut stream, &mut second] {
        read(stream, 5_000_000).await;
    }
    laptop.trust(&[&tablet]);
    read_all(stream).await.unwrap_err();
    read(&mut second, 5_000_000).await;
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn visitors_learn_why_a_server_does_not_answer() {
    let (address, _) = server(echo).await;
    let (laptop, phone) = laptop_and_phone("blog", address).await;
    let door = phone.address("blog").await;

    laptop.servers.set("blog", None);
    let answer = get(door).await;
    assert!(answer.starts_with("HTTP/1.1 502 "), "{answer}");
    assert!(answer.contains("blog isn't running on laptop"), "{answer}");
    phone.link.refresh().await;
    assert!(!phone.server("blog").unwrap().is_running);

    // It says it runs, but nothing listens there.
    let unused = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    laptop.servers.set("blog", unused.local_addr().ok());
    drop(unused);
    let answer = get(door).await;
    assert!(
        answer.contains("blog isn't answering on laptop"),
        "{answer}"
    );

    laptop.link.close().await;
    let answer = get(door).await;
    assert!(answer.starts_with("HTTP/1.1 502 "), "{answer}");
    assert!(
        answer.contains("laptop can't be reached right now"),
        "{answer}"
    );

    // Its user removed this device there.
    laptop.link.close().await;
    let laptop_again = start(&laptop.me, &laptop.servers).await;
    let moved = Device {
        addresses: vec![(Ipv4Addr::LOCALHOST, laptop_again.port()).into()],
        ..laptop.as_device()
    };
    phone.link.trust(vec![moved], &[]);
    eventually(|| (phone.state() == Forgotten).then_some(())).await;
    let answer = get(door).await;
    assert!(
        answer.contains("laptop no longer knows this device"),
        "{answer}"
    );

    // Other programs than browsers just see the connection end.
    let mut stream = TcpStream::connect(door).await.unwrap();
    stream
        .write_all(b"\x16\x03\x01 something else")
        .await
        .unwrap();
    assert!(read_all(stream).await.is_err());
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn a_broken_transfer_never_looks_complete() {
    let (address, _) = server(async |mut stream: TcpStream| {
        stream.write_all(b"only the first ha").await.unwrap();
        sleep(Duration::from_millis(100)).await;
        // The server crashes.
        stream.set_zero_linger().unwrap();
    })
    .await;
    let (laptop, phone) = laptop_and_phone("files", address).await;
    let mut stream = TcpStream::connect(phone.address("files").await)
        .await
        .unwrap();
    let mut start = [0; 17];
    stream.read_exact(&mut start).await.unwrap();
    assert_eq!(&start, b"only the first ha");
    read_all(stream).await.unwrap_err();

    // The same the other way round: a visitor that breaks off an upload.
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let sender = Arc::new(Mutex::new(Some(sender)));
    let (address, _) = server(move |mut stream: TcpStream| {
        let sender = sender.lock().unwrap().take();
        async move {
            let mut all = Vec::new();
            let result = stream.read_to_end(&mut all).await;
            sender.unwrap().send((result.is_ok(), all)).unwrap();
        }
    })
    .await;
    laptop.servers.set("upload", Some(address));
    phone.link.refresh().await;
    let mut stream = TcpStream::connect(phone.address("upload").await)
        .await
        .unwrap();
    stream.write_all(b"half of i").await.unwrap();
    sleep(Duration::from_millis(100)).await;
    stream.set_zero_linger().unwrap();
    drop(stream);
    let (looks_complete, all) = timeout(SOON, receiver).await.unwrap().unwrap();
    assert!(!looks_complete);
    assert_eq!(all, b"half of i");
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn a_device_is_found_again_after_a_restart() {
    let (address, _) = server(echo).await;
    let (laptop, phone) = laptop_and_phone("blog", address).await;
    let door = phone.address("blog").await;
    laptop.link.close().await;
    eventually(|| (!phone.is_connected()).then_some(())).await;

    // It is on another port now, which the phone can't know. So it calls the phone.
    let link = start(&laptop.me, &laptop.servers).await;
    assert_ne!(link.port(), laptop.link.port());
    link.trust(vec![phone.as_device()], &[]);
    eventually(|| phone.is_connected().then_some(())).await;
    let mut stream = TcpStream::connect(door).await.unwrap();
    stream.write_all(b"hello again").await.unwrap();
    stream.shutdown().await.unwrap();
    assert_eq!(read_all(stream).await.unwrap(), b"hello again");
}

#[tokio::test]
async fn a_port_that_is_taken_is_no_obstacle() {
    let other_program = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let taken = other_program.local_addr().unwrap().port();
    let folder = tempfile::tempdir().unwrap();
    let identity = Identity::open(folder.path()).unwrap();
    let me = ThisDevice::new(identity, "laptop".parse().unwrap(), taken);
    let link = start(&me, &Arc::new(TestServers::default())).await;
    // One that a firewall may already let through.
    assert!((8700..8800).contains(&link.port()), "{}", link.port());
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn a_server_keeps_its_address_until_it_is_removed() {
    let (address, _) = server(echo).await;
    let (laptop, phone) = laptop_and_phone("blog", address).await;
    laptop.servers.set("shop", None);
    phone.link.refresh().await;
    let (blog, shop) = (phone.address("blog").await, phone.address("shop").await);
    assert_ne!(blog, shop);

    // After a restart, even if the other device is off.
    let remembered: Vec<Remembered> = phone.link.remember();
    phone.link.close().await;
    laptop.link.close().await;
    let link = start(&phone.me, &phone.servers).await;
    link.trust(vec![laptop.as_device()], &remembered);
    let servers = link.devices().remove(0).servers;
    let ports: Vec<_> = servers.iter().map(|server| server.port.unwrap()).collect();
    assert_eq!(ports, [blog.port(), shop.port()]);

    let laptop_again = start(&laptop.me, &laptop.servers).await;
    laptop.servers.remove("shop");
    laptop_again.trust(
        vec![Device {
            addresses: vec![(Ipv4Addr::LOCALHOST, link.port()).into()],
            ..phone.as_device()
        }],
        &[],
    );
    eventually(|| (link.devices()[0].servers.len() == 1).then_some(())).await;
    assert!(TcpStream::connect(shop).await.is_err());
    assert!(TcpStream::connect(blog).await.is_ok());
}

#[tokio::test]
async fn a_paired_device_cannot_go_beyond_the_servers() {
    let (blog, _) = server(echo).await;
    let (dashboard, visits) = server(echo).await;
    let (laptop, phone) = laptop_and_phone("blog", blog).await;
    phone.link.close().await;
    let attacker = attacker(key_of(&phone)).await;
    let connection = reach(&attacker, &laptop).await;

    // It is really let in.
    let answer = say(&connection, &message("\"Servers\"")).await.unwrap();
    assert!(String::from_utf8_lossy(&answer).contains("blog"));

    // By port number, by address, or with a name that isn't allowed.
    let port = dashboard.port();
    for request in [
        format!("{{\"Open\":\"{port}\"}}"),
        format!("{{\"Open\":\"127.0.0.1:{port}\"}}"),
        format!("{{\"Open\":{port}}}"),
        "{\"Open\":\"../blog\"}".to_owned(),
        "{\"Open\":\"\"}".to_owned(),
        "\"Shutdown\"".to_owned(),
        String::new(),
    ] {
        let answer = say(&connection, &message(&request)).await;
        let text = answer.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        let is_refused = text.as_ref().map_or(true, |text| text.contains("Unknown"));
        assert!(is_refused, "{request}: {text:?}");
    }
    assert_eq!(visits.load(Ordering::SeqCst), 0);

    // Nonsense ends that one stream, and nothing else.
    for nonsense in [&b"\xff\xff"[..], b"\x00", b"\x00\x05ab"] {
        say(&connection, nonsense).await.ok();
    }
    let answer = say(&connection, &message("{\"Open\":\"blog\"}"))
        .await
        .unwrap();
    assert!(
        String::from_utf8_lossy(&answer).contains("Yes"),
        "{answer:?}"
    );
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn many_visitors_at_once_are_all_served() {
    let (address, visits) = server(echo).await;
    let (_laptop, phone) = laptop_and_phone("blog", address).await;
    let door = phone.address("blog").await;
    let visitors: Vec<_> = (0..400_u32)
        .map(|number| {
            tokio::spawn(async move {
                let mut stream = TcpStream::connect(door).await.unwrap();
                stream.write_all(&number.to_be_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
                assert_eq!(read_all(stream).await.unwrap(), number.to_be_bytes());
            })
        })
        .collect();
    for visitor in visitors {
        visitor.await.unwrap();
    }
    assert_eq!(visits.load(Ordering::SeqCst), 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_speed_of_a_connection_can_be_measured() {
    let (address, _) = server(echo).await;
    let (_laptop, phone) = laptop_and_phone("blog", address).await;
    let laptop = "laptop".parse().unwrap();
    eventually(|| phone.is_connected().then_some(())).await;
    let measuring = timeout(Duration::from_secs(20), phone.link.measure(&laptop)).await;
    let speed = measuring.unwrap().unwrap();
    // Both are programs on this computer.
    for delay in [&speed.idle, &speed.busy] {
        assert!(delay.typical > Duration::ZERO, "{speed:?}");
        assert!(delay.typical <= delay.slow, "{speed:?}");
        assert!(delay.slow < Duration::from_millis(500), "{speed:?}");
    }
    assert!(speed.bytes_per_second > 1_000_000, "{speed:?}");

    // Nothing goes on afterwards.
    let stranger = "stranger".parse().unwrap();
    assert!(phone.link.measure(&stranger).await.is_none());
}

/// A paired device that is broken or hostile must not wear this one out.
#[tokio::test]
async fn a_device_cannot_pile_up_connections() {
    let (address, _) = server(echo).await;
    let (laptop, phone) = laptop_and_phone("blog", address).await;
    phone.link.close().await;
    let attacker = attacker(key_of(&phone)).await;
    let mut connections = Vec::new();
    for _ in 0..20 {
        connections.push(reach(&attacker, &laptop).await);
    }
    let newest = connections.last().unwrap();
    say(newest, &message("\"Servers\"")).await.unwrap();
    let open = connections
        .iter()
        .filter(|one| one.close_reason().is_none());
    assert!(open.count() <= 4);
}

/// Two devices that call each other at the same moment have two connections. One that the other
/// device was still setting up ends without a reason.
#[tokio::test]
async fn a_removed_device_learns_it_whichever_connection_ends_last() {
    let (phone, laptop) = phone_and_broken_laptop().await;
    let first = answer_call(&laptop, "").await;
    let second = reach(&laptop, &phone).await;
    say(&second, &message("\"Servers\"")).await.unwrap();
    first.close(1_u32.into(), b"not paired");
    sleep(Duration::from_millis(200)).await;
    assert_eq!(phone.state(), Connected);
    second.close(0_u32.into(), b"");
    eventually(|| (phone.state() == Forgotten).then_some(())).await;
}

#[tokio::test]
#[cfg_attr(target_os = "android", ignore = "a phone has no doors")]
async fn a_visitor_does_not_wait_forever_for_a_silent_device() {
    let (phone, laptop) = phone_and_broken_laptop().await;
    let _connection = answer_call(&laptop, "").await;
    let answer = get(phone.address("blog").await).await;
    assert!(
        answer.contains("laptop can't be reached right now"),
        "{answer}"
    );
}

#[tokio::test]
async fn a_device_that_keeps_hanging_up_is_not_called_all_the_time() {
    let (_phone, laptop) = phone_and_broken_laptop().await;
    let mut calls = 0;
    let counting = async {
        loop {
            let connection = answer_call(&laptop, "").await;
            calls += 1;
            connection.close(0_u32.into(), b"");
        }
    };
    let ended: Result<(), _> = timeout(Duration::from_millis(2500), counting).await;
    assert!(ended.is_err());
    assert!((1..=3).contains(&calls), "called {calls} times");
}

#[tokio::test]
async fn impossible_addresses_are_not_remembered() {
    let (phone, laptop) = phone_and_broken_laptop().await;
    let everyone = "\"224.0.0.1\",\"255.255.255.255\",\"0.0.0.0\",\"127.0.0.1\"";
    let _connection = answer_call(&laptop, everyone).await;
    eventually(|| phone.server("blog")).await;
    assert_eq!(phone.link.remember()[0].addresses, laptop.bound_sockets());
}

#[tokio::test]
async fn being_told_the_same_twice_changes_nothing() {
    let (phone, laptop) = (Side::new("phone").await, Side::new("laptop").await);
    phone.trust(&[&laptop]);
    let before = phone.link.remember();
    phone.trust(&[&laptop]);
    assert_eq!(phone.link.remember(), before);
}

/// A board that a laptop may manage, and the end of its connection to the program that
/// carries out orders there.
async fn board_and_laptop() -> (Side, Side, UnixStream) {
    let (board, laptop) = (Side::new("board").await, Side::new("laptop").await);
    board.let_manage(&laptop, true);
    laptop.trust(&[&board]);
    eventually(|| laptop.link.devices()[0].is_manageable.then_some(())).await;
    let (program, waiting) = UnixStream::pair().unwrap();
    board.link.offer(waiting);
    (board, laptop, program)
}

/// A command on the laptop that manages the board.
async fn manage(laptop: &Side) -> Result<UnixStream, NotManaged> {
    let managing = laptop.link.manage(&"board".parse().unwrap()).await?;
    let (command, end) = UnixStream::pair().unwrap();
    tokio::spawn(managing.pass_on(end));
    Ok(command)
}

async fn expect(stream: &mut UnixStream, text: &[u8]) {
    let mut bytes = vec![0; text.len()];
    let reading = timeout(SOON, stream.read_exact(&mut bytes)).await;
    reading.expect("too slow").unwrap();
    assert_eq!(bytes, text);
}

async fn expect_end(mut stream: UnixStream) {
    let mut rest = Vec::new();
    let reading = timeout(SOON, stream.read_to_end(&mut rest)).await;
    // Broken off counts as an end, too.
    reading.expect("no end in sight").ok();
}

#[tokio::test]
async fn a_device_manages_another_one_only_if_it_may() {
    let (board, laptop) = (Side::new("board").await, Side::new("laptop").await);
    board.trust(&[&laptop]);
    laptop.trust(&[&board]);
    eventually(|| laptop.is_connected().then_some(())).await;
    let (mut program, waiting) = UnixStream::pair().unwrap();
    board.link.offer(waiting);
    assert_eq!(manage(&laptop).await.err(), Some(NotManaged::NotAllowed));
    assert!(!laptop.link.devices()[0].is_manageable);
    assert!(!board.link.devices()[0].manages);

    board.let_manage(&laptop, true);
    let mut command = manage(&laptop).await.unwrap();
    command.write_all(b"stop my-site").await.unwrap();
    expect(&mut program, b"stop my-site").await;
    program.write_all(b"done").await.unwrap();
    expect(&mut command, b"done").await;
    drop(command);
    expect_end(program).await;
    laptop.link.refresh().await;
    assert!(laptop.link.devices()[0].is_manageable);
    assert!(board.link.devices()[0].manages);

    // It doesn't work in the other direction.
    assert!(!board.link.devices()[0].is_manageable);
    let laptop = &"laptop".parse().unwrap();
    let error = board.link.manage(laptop).await.err();
    assert_eq!(error, Some(NotManaged::NotAllowed));
}

#[tokio::test]
async fn a_device_that_may_no_longer_manage_is_cut_off_at_once() {
    let (address, _) = server(echo).await;
    let (board, laptop, mut program) = board_and_laptop().await;
    board.servers.set("blog", Some(address));
    let mut command = manage(&laptop).await.unwrap();
    command.write_all(b"half of a web").await.unwrap();
    expect(&mut program, b"half of a web").await;

    board.let_manage(&laptop, false);
    let taken_back = Instant::now();
    expect_end(program).await;
    expect_end(command).await;
    assert!(
        taken_back.elapsed() < Duration::from_secs(1),
        "{:?}",
        taken_back.elapsed()
    );

    let (_program, waiting) = UnixStream::pair().unwrap();
    board.link.offer(waiting);
    eventually(|| laptop.is_connected().then_some(())).await;
    let error = manage(&laptop).await.err();
    assert_eq!(error, Some(NotManaged::NotAllowed));
    // It is still paired.
    laptop.link.refresh().await;
    eventually(|| laptop.server("blog")).await;
}

/// The program that carries out orders may have ended, or never have started.
#[tokio::test]
async fn orders_reach_a_program_that_is_still_there() {
    let (board, laptop, program) = board_and_laptop().await;
    drop(program);
    assert_eq!(manage(&laptop).await.err(), Some(NotManaged::NotAnswering));

    let (gone, waiting) = UnixStream::pair().unwrap();
    board.link.offer(waiting);
    let (mut program, waiting) = UnixStream::pair().unwrap();
    board.link.offer(waiting);
    drop(gone);
    let mut command = manage(&laptop).await.unwrap();
    command.write_all(b"hello").await.unwrap();
    expect(&mut program, b"hello").await;

    let unknown = &"tablet".parse().unwrap();
    let error = laptop.link.manage(unknown).await.err();
    assert_eq!(error, Some(NotManaged::NotConnected));
}

/// It has the key of a paired device, but its user never let it manage this one.
#[tokio::test]
async fn the_right_to_manage_can_not_be_claimed() {
    let board = Side::new("board").await;
    let laptop = attacker(SecretKey::generate()).await;
    let (program, waiting) = UnixStream::pair().unwrap();
    board.link.offer(waiting);
    board.link.trust(vec![known_as("laptop", &laptop)], &[]);
    let connection = reach(&laptop, &board).await;
    let answer = say(&connection, &message("\"Manage\"")).await.unwrap();
    assert_eq!(answer, message("{\"No\":\"NotAllowed\"}"));
    assert_eq!(
        program.try_read(&mut [0; 1]).unwrap_err().kind(),
        WouldBlock
    );
}

/// An older version of this program doesn't know the question, and breaks off.
#[tokio::test]
async fn an_older_version_can_not_be_managed() {
    let (laptop, board) = phone_and_broken_laptop().await;
    let connection = answer_call(&board, "").await;
    eventually(|| laptop.is_connected().then_some(())).await;
    let name = "laptop".parse().unwrap();
    let asking = laptop.link.manage(&name);
    let refusing = async {
        let (mut send, mut receive) = connection.accept_bi().await.unwrap();
        let mut question = message("\"Manage\"");
        receive.read_exact(&mut question).await.unwrap();
        send.reset(1_u32.into()).unwrap();
        question
    };
    let (error, question) = tokio::join!(asking, refusing);
    assert_eq!(question, message("\"Manage\""));
    assert_eq!(error.err(), Some(NotManaged::NotUnderstood));
}
