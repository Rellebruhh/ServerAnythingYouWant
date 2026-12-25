//! Keeps paired devices connected, and lets them use each other's servers. A device that
//! may manage another one can also give it orders.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, VecDeque, hash_map::Entry},
    error::Error,
    fmt, io, iter,
    net::{IpAddr, SocketAddr},
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, TransportAddr, Watcher,
    endpoint::{Connection, ConnectionError, Incoming, Path, RecvStream, SendStream},
};
use rustix::{
    io::Errno,
    net::{RecvFlags, recv},
};
use sayw_runtime::server::ServerName;
use serde::{Deserialize, Serialize};
use tokio::{
    net::{TcpStream, UnixStream},
    sync::{Notify, watch},
    task::JoinSet,
    time::{sleep, timeout},
};

use crate::{
    device::{Device, DeviceName},
    door::Door,
    identity::ThisDevice,
    message::{self, MessageError},
    network::{self, Networks, PORTS},
    pipe::{self, Outgoing, Program},
    speed::{self, Speed},
};

pub use crate::door::PORTS as SERVER_PORTS;

const PROTOCOL: &[u8] = b"sayw/link/1";

/// How long a device may take for anything that isn't a transfer.
const PATIENCE: Duration = Duration::from_secs(10);

/// How long a visitor waits for a device that isn't connected.
const VISITOR_PATIENCE: Duration = Duration::from_secs(4);

/// How long a connected device may take to say whether a visitor can come in. It is longer
/// than [`SERVER_PATIENCE`], which the other device waits for its server.
const ANSWER_PATIENCE: Duration = Duration::from_secs(4);

/// How long a server may take to accept a connection.
const SERVER_PATIENCE: Duration = Duration::from_secs(2);

/// The pause before a device is called again. It doubles each time.
const FIRST_PAUSE: Duration = Duration::from_secs(1);
const LONGEST_PAUSE: Duration = Duration::from_mins(1);

/// Transfers that one device may have at the same time.
const MAX_STREAMS: u32 = 256;

/// Two devices that call each other at the same moment have two connections. More than
/// this is a mistake or an attack.
const MAX_CONNECTIONS: usize = 4;

/// How many programs may wait for orders. One is enough, but the next may already be there.
const MAX_PROGRAMS: usize = 4;

/// How many servers of one device are shown.
const MAX_SERVERS: usize = 50;

/// How many unknown devices may introduce themselves at the same time. Above half of it,
/// they must first show that they are where they say they are.
const MAX_ARRIVALS: usize = 64;

/// Codes that tell the other device why a connection ended.
const NOT_PAIRED: u32 = 1;
const REPLACED: u32 = 2;
const GOODBYE: u32 = 3;

/// What a paired device can ask for. Servers go by name: a port or an address can't be
/// asked for, so nothing else on this device can be reached. Orders go to one program only.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Request {
    /// Which servers are there?
    Servers,
    /// Connect me to this one.
    Open(ServerName),
    /// Connect me to the program that carries out orders, if I may manage this device.
    Manage,
    /// Send everything back, to measure the delay.
    Echo,
    /// Send meaningless data, to measure the speed.
    Fill,
}

/// The answer to [`Request::Servers`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Catalog {
    servers: Vec<ServerInfo>,
    /// Where to find this device from now on.
    port: u16,
    addresses: Vec<IpAddr>,
    /// Whether the device that asks may manage this one. Older versions don't say.
    #[serde(default)]
    is_manageable: bool,
}

/// The answer to [`Request::Open`] and to [`Request::Manage`].
#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Opened {
    Yes,
    No(Unavailable),
}

/// Where a server answers on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Place {
    /// At this address.
    Address(SocketAddr),
    /// At this file, which only programs of the same user can open.
    File(PathBuf),
}

/// The servers of this device.
pub trait Servers: Send + Sync + 'static {
    /// All of them, for paired devices to see.
    fn list(&self) -> Vec<ServerInfo>;

    /// Where a running server answers on this device.
    ///
    /// # Errors
    ///
    /// Returns why there is no such place.
    fn find(&self, name: &ServerName) -> Result<Place, Unavailable>;
}

/// A connection to a server of this device.
enum Server {
    AtAddress(Program),
    AtFile(UnixStream),
}

impl Server {
    async fn connect(place: Place) -> io::Result<Self> {
        let file = match place {
            Place::Address(address) => {
                let stream = TcpStream::connect(address).await?;
                return Ok(Self::AtAddress(Program::new(stream)));
            }
            Place::File(file) => file,
        };
        loop {
            match UnixStream::connect(&file).await {
                // Nobody can wait there if there are too many already.
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    sleep(Duration::from_millis(50)).await;
                }
                result => return result.map(Self::AtFile),
            }
        }
    }
}

/// What a paired device sees of a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerInfo {
    /// Its name.
    pub name: ServerName,
    /// Whether it can be used now.
    pub is_running: bool,
}

/// Why a server can't be used now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unavailable {
    /// There is no server with that name.
    Unknown,
    /// It is stopped.
    Stopped,
    /// It runs, but doesn't accept the connection.
    NotAnswering,
    /// The device that asks may not manage this one.
    NotAllowed,
}

/// Why a device can't be managed now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NotManaged {
    /// It isn't connected.
    NotConnected,
    /// Its user doesn't let this device manage it.
    NotAllowed,
    /// Its version of this program can't be managed.
    NotUnderstood,
    /// Nobody carries out orders there right now.
    NotAnswering,
}

/// Whether a paired device can be used now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum DeviceState {
    /// It can.
    Connected,
    /// It is off, or somewhere else.
    NotConnected,
    /// It no longer knows this device, because its user removed it there.
    Forgotten,
}

/// A paired device, as it is now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceStatus {
    /// What this device calls it.
    pub name: DeviceName,
    /// Whether it can be used now.
    pub state: DeviceState,
    /// Whether it may manage this device.
    pub manages: bool,
    /// Whether this device may manage it, as far as this device knows.
    pub is_manageable: bool,
    /// How long a message there and back takes.
    pub delay: Option<Duration>,
    /// Its servers, as far as this device knows.
    pub servers: Vec<RemoteServer>,
}

/// A server of a paired device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteServer {
    /// Its name.
    pub name: ServerName,
    /// Whether it was running when the other device last told.
    pub is_running: bool,
    /// The port on this device that leads to it.
    pub port: Option<u16>,
}

/// What is worth remembering about a paired device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Remembered {
    /// The device's public key.
    pub id: EndpointId,
    /// Where it was last seen.
    pub addresses: Vec<SocketAddr>,
    /// The ports on this device that lead to its servers.
    pub servers: Vec<(ServerName, u16)>,
}

/// This device's connections to its paired devices. Dropping it ends them all.
pub struct Link {
    inner: Arc<Inner>,
    port: u16,
    _tasks: JoinSet<()>,
}

struct Inner {
    endpoint: Endpoint,
    networks: Networks,
    port: u16,
    servers: Arc<dyn Servers>,
    /// The paired devices, and nobody else.
    peers: Mutex<HashMap<EndpointId, Arc<Peer>>>,
    /// Connections to the program that carries out orders. Each is for one device.
    programs: Mutex<VecDeque<UnixStream>>,
    has_program: Notify,
}

/// One paired device.
struct Peer {
    id: EndpointId,
    state: Mutex<PeerState>,
    /// Changes whenever a connection starts or ends.
    changes: watch::Sender<()>,
    /// Somebody wants to use the device now.
    is_wanted: Notify,
    /// It or this device may be somewhere else now.
    has_moved: Notify,
    /// What this device does for the other one. Ends when the device is removed.
    tasks: Mutex<JoinSet<()>>,
}

struct PeerState {
    name: DeviceName,
    addresses: Vec<SocketAddr>,
    /// The newest is last, and is the one to use.
    connections: Vec<Line>,
    is_forgotten: bool,
    /// Whether it may manage this device. Only the user's list decides that.
    manages: bool,
    is_manageable: bool,
    servers: BTreeMap<ServerName, PeerServer>,
}

struct Line {
    connection: Connection,
    /// The address of this device that it uses, if that is known.
    from: Option<IpAddr>,
}

struct PeerServer {
    is_running: bool,
    door: Option<Door>,
}

/// A failure elsewhere leaves this data usable, because no change to it can stop halfway.
fn lock<T>(data: &Mutex<T>) -> MutexGuard<'_, T> {
    data.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Link {
    /// Starts to listen for paired devices. It knows none until [`Self::trust`].
    ///
    /// # Errors
    ///
    /// Returns an error if this device can't listen on its port.
    pub async fn start(
        me: &ThisDevice,
        networks: Networks,
        servers: Arc<dyn Servers>,
    ) -> Result<Self, Box<dyn Error + Send + Sync>> {
        // Other devices look for it there first.
        let ports = iter::once(me.port()).chain(PORTS);
        let endpoint =
            network::open_somewhere(me.identity(), &[PROTOCOL], MAX_STREAMS, networks, ports)
                .await?;
        let listening_on = endpoint.bound_sockets();
        let port = listening_on.first().map_or(me.port(), SocketAddr::port);
        let inner = Arc::new(Inner {
            endpoint,
            networks,
            port,
            servers,
            peers: Mutex::default(),
            programs: Mutex::default(),
            has_program: Notify::new(),
        });
        let mut tasks = JoinSet::new();
        tasks.spawn(Arc::clone(&inner).accept());
        tasks.spawn(Arc::clone(&inner).follow_networks());
        Ok(Self {
            inner,
            port,
            _tasks: tasks,
        })
    }

    /// The port where paired devices reach this one.
    #[must_use]
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Connects to these devices and lets them in. Any other device is disconnected at
    /// once and stays out.
    pub fn trust(&self, devices: Vec<Device>, remembered: &[Remembered]) {
        let mut peers = lock(&self.inner.peers);
        peers.retain(|id, peer| {
            let stays = devices.iter().any(|device| device.id == *id);
            if !stays {
                peer.dismiss(NOT_PAIRED, b"not paired");
            }
            stays
        });
        for device in devices {
            match peers.entry(device.id) {
                Entry::Occupied(peer) => peer.get().meet_again(device),
                Entry::Vacant(place) => {
                    let known = remembered.iter().find(|known| known.id == device.id);
                    place.insert(Peer::new(&self.inner, device, known));
                }
            }
        }
    }

    /// The paired devices, as they are now.
    #[must_use]
    pub fn devices(&self) -> Vec<DeviceStatus> {
        let peers = lock(&self.inner.peers);
        let mut devices: Vec<DeviceStatus> = peers.values().map(|peer| peer.status()).collect();
        devices.sort_by(|a, b| a.name.cmp(&b.name));
        devices
    }

    /// What to pass to [`Self::trust`] the next time this program starts.
    #[must_use]
    pub fn remember(&self) -> Vec<Remembered> {
        let peers = lock(&self.inner.peers);
        let mut remembered: Vec<Remembered> = peers.values().map(|peer| peer.remember()).collect();
        remembered.sort_by_key(|device| device.id);
        remembered
    }

    /// Asks all connected devices which servers they have now.
    pub async fn refresh(&self) {
        let peers: Vec<Arc<Peer>> = lock(&self.inner.peers).values().cloned().collect();
        let mut asking = JoinSet::new();
        for peer in peers {
            if let Some(connection) = peer.newest_connection() {
                asking.spawn(Arc::clone(&self.inner).learn(connection));
            }
        }
        asking.join_all().await;
    }

    /// Looks which networks there are now. Phones don't tell programs when that changes, only
    /// their app.
    pub async fn look_around(&self) {
        self.inner.endpoint.network_change().await;
    }

    /// Measures how fast the connection to a device is. Takes a few seconds, and is
    /// `None` if the device isn't connected.
    pub async fn measure(&self, device: &DeviceName) -> Option<Speed> {
        speed::measure(&self.connection_to(device)?).await
    }

    fn connection_to(&self, device: &DeviceName) -> Option<Connection> {
        let peers = lock(&self.inner.peers);
        let peer = peers
            .values()
            .find(|peer| lock(&peer.state).name == *device)?;
        peer.newest_connection()
    }

    /// Asks a device to take orders from this one.
    ///
    /// # Errors
    ///
    /// Returns why it doesn't.
    pub async fn manage(&self, device: &DeviceName) -> Result<Managing, NotManaged> {
        let connection = self.connection_to(device);
        let connection = connection.ok_or(NotManaged::NotConnected)?;
        let asking = async {
            let lost = |_| NotManaged::NotConnected;
            let (send, mut incoming) = connection.open_bi().await.map_err(lost)?;
            let mut outgoing = Outgoing::new(send);
            let asked = outgoing.say(&Request::Manage).await;
            asked.map_err(|_| NotManaged::NotConnected)?;
            match message::receive(&mut incoming).await {
                Ok(Opened::Yes) => Ok(Managing { outgoing, incoming }),
                Ok(Opened::No(Unavailable::NotAllowed)) => Err(NotManaged::NotAllowed),
                Ok(Opened::No(_)) => Err(NotManaged::NotAnswering),
                Err(_) if connection.close_reason().is_some() => Err(NotManaged::NotConnected),
                Err(_) => Err(NotManaged::NotUnderstood),
            }
        };
        let answer = timeout(PATIENCE, asking).await;
        answer.unwrap_or(Err(NotManaged::NotAnswering))
    }

    /// The next device that manages this one gives its orders to this program. That is
    /// one which may do everything, so only devices that may manage this one reach it.
    pub fn offer(&self, program: UnixStream) {
        let mut programs = lock(&self.inner.programs);
        programs.push_back(program);
        while programs.len() > MAX_PROGRAMS {
            programs.pop_front();
        }
        drop(programs);
        self.inner.has_program.notify_one();
    }

    /// Says goodbye to all devices, so that they notice at once.
    pub async fn close(&self) {
        for (_, peer) in lock(&self.inner.peers).drain() {
            peer.dismiss(GOODBYE, b"goodbye");
        }
        self.inner.endpoint.close().await;
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // Their tasks hold on to everything else.
        for (_, peer) in lock(&self.inner.peers).drain() {
            peer.dismiss(GOODBYE, b"goodbye");
        }
    }
}

impl fmt::Debug for Link {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut debug = f.debug_struct("Link");
        debug.field("port", &self.port).finish_non_exhaustive()
    }
}

/// A device that takes orders from this one.
#[derive(Debug)]
pub struct Managing {
    outgoing: Outgoing,
    incoming: RecvStream,
}

impl Managing {
    /// Connects a command on this device to it, until both have finished.
    pub async fn pass_on(self, command: UnixStream) {
        pipe::pass_on(command, self.outgoing, self.incoming).await;
    }
}

impl Inner {
    /// Lets paired devices in for as long as this device listens.
    async fn accept(self: Arc<Self>) {
        let mut arrivals = JoinSet::new();
        loop {
            tokio::select! {
                incoming = self.endpoint.accept() => {
                    let Some(incoming) = incoming else {
                        return;
                    };
                    if let Some(incoming) = screen(incoming, arrivals.len()) {
                        let inner = Arc::clone(&self);
                        arrivals.spawn(async move {
                            let shaken_hands = timeout(PATIENCE, incoming.into_future()).await;
                            if let Ok(Ok(connection)) = shaken_hands {
                                inner.admit(connection, None);
                            }
                        });
                    }
                }
                Some(_) = arrivals.join_next(), if !arrivals.is_empty() => {}
            }
        }
    }

    /// Keeps a connection if the other device is paired. The key that the handshake has
    /// proved decides, never what the device says.
    fn admit(self: &Arc<Self>, connection: Connection, catalog: Option<Catalog>) {
        // Held to the end, so a device can't slip in while it is being removed.
        let peers = lock(&self.peers);
        let Some(peer) = peers.get(&connection.remote_id()) else {
            connection.close(NOT_PAIRED.into(), b"not paired");
            return;
        };
        let has_catalog = catalog.is_some();
        if let Some(catalog) = catalog {
            self.update(peer, &connection, catalog);
        }
        peer.add(connection.clone());
        let task = Arc::clone(self).serve(Arc::clone(peer), connection, has_catalog);
        peer.spawn(task);
    }

    /// Answers everything that a device asks on this connection, until it ends.
    async fn serve(self: Arc<Self>, peer: Arc<Peer>, connection: Connection, has_catalog: bool) {
        let mut streams = JoinSet::new();
        if !has_catalog {
            streams.spawn(Arc::clone(&self).learn(connection.clone()));
        }
        loop {
            tokio::select! {
                stream = connection.accept_bi() => match stream {
                    Ok((send, receive)) => {
                        let (inner, peer) = (Arc::clone(&self), Arc::clone(&peer));
                        streams.spawn(inner.answer(peer, send, receive));
                    }
                    Err(_) => break,
                },
                Some(_) = streams.join_next(), if !streams.is_empty() => {}
            }
        }
        peer.remove(&connection);
    }

    async fn answer(self: Arc<Self>, peer: Arc<Peer>, send: SendStream, mut receive: RecvStream) {
        let mut outgoing = Outgoing::new(send);
        // Without an answer, the other device sees that it wasn't understood.
        let Ok(Ok(request)) = timeout(PATIENCE, message::receive(&mut receive)).await else {
            return;
        };
        match request {
            Request::Servers => {
                if outgoing.say(&self.catalog(&peer)).await.is_ok() {
                    outgoing.finish();
                }
            }
            Request::Open(name) => match self.connect(&name).await {
                Ok(server) => {
                    if outgoing.say(&Opened::Yes).await.is_ok() {
                        match server {
                            Server::AtAddress(server) => {
                                pipe::serve(server, outgoing, receive).await;
                            }
                            Server::AtFile(server) => {
                                pipe::pass_on(server, outgoing, receive).await;
                            }
                        }
                    }
                }
                Err(reason) => {
                    if outgoing.say(&Opened::No(reason)).await.is_ok() {
                        outgoing.finish();
                    }
                }
            },
            Request::Manage => match self.program_for(&peer).await {
                Ok(program) => {
                    if outgoing.say(&Opened::Yes).await.is_ok() {
                        pipe::pass_on(program, outgoing, receive).await;
                    }
                }
                Err(reason) => {
                    if outgoing.say(&Opened::No(reason)).await.is_ok() {
                        outgoing.finish();
                    }
                }
            },
            Request::Echo => speed::echo(outgoing, receive).await,
            Request::Fill => speed::fill(outgoing).await,
        }
    }

    async fn connect(&self, name: &ServerName) -> Result<Server, Unavailable> {
        let place = self.servers.find(name)?;
        match timeout(SERVER_PATIENCE, Server::connect(place)).await {
            Ok(Ok(server)) => Ok(server),
            _ => Err(Unavailable::NotAnswering),
        }
    }

    /// The program that carries out what this device asks for. If the device loses the
    /// right to manage this one, all its connections end, and this with them.
    async fn program_for(&self, peer: &Peer) -> Result<UnixStream, Unavailable> {
        if !lock(&peer.state).manages {
            return Err(Unavailable::NotAllowed);
        }
        let waiting = async {
            loop {
                let next = lock(&self.programs).pop_front();
                match next {
                    Some(program) if is_there(&program) => return program,
                    Some(_) => {}
                    None => self.has_program.notified().await,
                }
            }
        };
        let program = timeout(SERVER_PATIENCE, waiting).await;
        program.map_err(|_| Unavailable::NotAnswering)
    }

    fn catalog(&self, peer: &Peer) -> Catalog {
        let mut servers = self.servers.list();
        servers.truncate(MAX_SERVERS);
        let addresses = network::addresses(&self.endpoint, self.networks);
        Catalog {
            servers,
            port: self.port,
            addresses: addresses.iter().map(SocketAddr::ip).collect(),
            is_manageable: lock(&peer.state).manages,
        }
    }

    /// Asks a device which servers it has.
    async fn learn(self: Arc<Self>, connection: Connection) {
        let Some(catalog) = ask(&connection).await else {
            return;
        };
        // It may have been removed in the meantime. Then its doors must stay closed.
        let peers = lock(&self.peers);
        if let Some(peer) = peers.get(&connection.remote_id()) {
            self.update(peer, &connection, catalog);
        }
    }

    fn update(&self, peer: &Arc<Peer>, connection: &Connection, catalog: Catalog) {
        let Catalog {
            servers,
            port,
            addresses,
            is_manageable,
        } = catalog;
        let addresses = network::addresses_of(connection, self.networks, &addresses, port);
        peer.update(addresses, servers, is_manageable);
    }

    /// Reacts when this device moves to another network, or gets another address there.
    async fn follow_networks(self: Arc<Self>) {
        let mut changes = self.endpoint.watch_addr();
        let ips = |address: EndpointAddr| address.ip_addrs().map(SocketAddr::ip).collect();
        let mut before: BTreeSet<IpAddr> = ips(self.endpoint.addr());
        while let Ok(address) = changes.updated().await {
            let now = ips(address);
            let gone: Vec<IpAddr> = before.difference(&now).copied().collect();
            let has_new = !now.is_subset(&before);
            before = now;
            for peer in lock(&self.peers).values() {
                peer.hang_up(&gone);
                if has_new {
                    peer.has_moved.notify_one();
                }
            }
        }
    }

    /// Calls a device whenever it isn't connected, for as long as it is paired.
    async fn keep_connected(self: Arc<Self>, peer: Arc<Peer>) {
        let mut pause = FIRST_PAUSE;
        loop {
            peer.disconnected().await;
            let was_answered = tokio::select! {
                was_answered = self.call(&peer) => was_answered,
                // This call goes to an old address, or comes from one.
                () = peer.has_moved.notified() => continue,
            };
            if was_answered {
                pause = FIRST_PAUSE;
            }
            // Even after a success, or a device that always hangs up would be called all
            // the time.
            tokio::select! {
                () = sleep(pause) => {}
                () = peer.is_wanted.notified() => {}
                () = peer.has_moved.notified() => {}
            }
            pause = pause.saturating_mul(2).min(LONGEST_PAUSE);
        }
    }

    /// Connects to a device. Only an answer shows that it still knows this one.
    async fn call(self: &Arc<Self>, peer: &Peer) -> bool {
        let addresses = lock(&peer.state).addresses.clone();
        let address =
            EndpointAddr::from_parts(peer.id, addresses.into_iter().map(TransportAddr::Ip));
        let calling = timeout(PATIENCE, self.endpoint.connect(address, PROTOCOL));
        let Ok(Ok(connection)) = calling.await else {
            return false;
        };
        let catalog = ask(&connection).await;
        let was_answered = catalog.is_some();
        if was_answered {
            self.admit(connection, catalog);
        } else if is_forgotten(&connection) {
            lock(&peer.state).is_forgotten = true;
        }
        was_answered
    }
}

/// Limits what devices can cost this one before it knows who they are.
fn screen(incoming: Incoming, arrivals: usize) -> Option<Incoming> {
    if arrivals >= MAX_ARRIVALS {
        incoming.refuse();
        None
    } else if arrivals >= MAX_ARRIVALS / 2 && !incoming.remote_addr_validated() {
        // It is asked to try again with a proof. If that can't be sent, it just waits.
        incoming.retry().ok();
        None
    } else {
        Some(incoming)
    }
}

/// Whether a program that waits for orders hasn't ended yet. It says nothing before it
/// gets some.
///
/// This asks the kernel itself, because the runtime learns only later that a program has
/// ended.
fn is_there(program: &UnixStream) -> bool {
    let look = RecvFlags::PEEK | RecvFlags::DONTWAIT;
    let next = recv(program, &mut [0; 1], look);
    matches!(next, Err(Errno::AGAIN))
}

async fn ask(connection: &Connection) -> Option<Catalog> {
    let asking = async {
        let (mut send, mut receive) = connection.open_bi().await.ok()?;
        message::send(&mut send, &Request::Servers).await.ok()?;
        send.finish().ok()?;
        let answer: Result<Catalog, MessageError> = message::receive(&mut receive).await;
        answer.ok()
    };
    timeout(PATIENCE, asking).await.ok()?
}

/// Whether the other device ended the connection because it doesn't know this one.
fn is_forgotten(connection: &Connection) -> bool {
    matches!(
        connection.close_reason(),
        Some(ConnectionError::ApplicationClosed(close)) if close.error_code == NOT_PAIRED.into()
    )
}

impl Peer {
    fn new(inner: &Arc<Inner>, device: Device, known: Option<&Remembered>) -> Arc<Self> {
        let mut addresses = device.addresses;
        for address in known.map_or(&[][..], |known| &known.addresses) {
            if !addresses.contains(address) {
                addresses.push(*address);
            }
        }
        let peer = Arc::new(Self {
            id: device.id,
            state: Mutex::new(PeerState {
                name: device.name,
                addresses,
                connections: Vec::new(),
                is_forgotten: false,
                manages: device.manages,
                is_manageable: false,
                servers: BTreeMap::new(),
            }),
            changes: watch::Sender::new(()),
            is_wanted: Notify::new(),
            has_moved: Notify::new(),
            tasks: Mutex::default(),
        });
        // Bookmarks work again at once, even if they show only why there is no answer.
        for (name, port) in known.map_or(&[][..], |known| &known.servers) {
            let door = peer.open_door(name, Some(*port));
            let server = PeerServer {
                is_running: false,
                door,
            };
            lock(&peer.state).servers.insert(name.clone(), server);
        }
        peer.spawn(Arc::clone(inner).keep_connected(Arc::clone(&peer)));
        peer
    }

    /// Takes over what the user's list says about this device.
    fn meet_again(&self, device: Device) {
        let mut state = lock(&self.state);
        state.name = device.name;
        let managed = std::mem::replace(&mut state.manages, device.manages);
        if managed && !device.manages {
            // Whatever it is doing here ends at once. Then it connects again.
            for line in &state.connections {
                line.connection.close(REPLACED.into(), b"changed");
            }
        }
        let mut is_worth_a_call = std::mem::take(&mut state.is_forgotten);
        for address in device.addresses {
            if !state.addresses.contains(&address) {
                state.addresses.push(address);
                is_worth_a_call = true;
            }
        }
        if is_worth_a_call {
            self.has_moved.notify_one();
        }
    }

    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = lock(&self.tasks);
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
    }

    fn add(&self, connection: Connection) {
        let mut state = lock(&self.state);
        state.is_forgotten = false;
        let from = network::origin_of(&connection);
        state.connections.push(Line { connection, from });
        while state.connections.len() > MAX_CONNECTIONS {
            let oldest = state.connections.remove(0);
            oldest.connection.close(REPLACED.into(), b"replaced");
        }
        drop(state);
        self.changes.send_replace(());
    }

    fn remove(&self, connection: &Connection) {
        let ended = connection.stable_id();
        let mut state = lock(&self.state);
        state
            .connections
            .retain(|line| line.connection.stable_id() != ended);
        // The other device may not be there to ask again. If there is another connection, it is
        // about to end as well, and may not say why.
        if is_forgotten(connection) {
            state.is_forgotten = true;
        }
        drop(state);
        self.changes.send_replace(());
    }

    /// Ends everything that this device does for the other one.
    fn dismiss(&self, code: u32, reason: &[u8]) {
        let mut state = lock(&self.state);
        for line in state.connections.drain(..) {
            line.connection.close(code.into(), reason);
        }
        state.servers.clear();
        drop(state);
        lock(&self.tasks).abort_all();
    }

    /// Ends the connections that came from addresses which this device no longer has.
    /// Otherwise they would seem to work until they time out. The library (iroh 1.7.0)
    /// would even keep to their paths, and so break each new connection to the device.
    fn hang_up(&self, gone: &[IpAddr]) {
        for line in &lock(&self.state).connections {
            let is_lost = |gone: &IpAddr| line.from.is_none_or(|from| from == *gone);
            if gone.iter().any(is_lost) {
                line.connection.close(REPLACED.into(), b"moved");
            }
        }
    }

    fn newest_connection(&self) -> Option<Connection> {
        let state = lock(&self.state);
        let mut newest_first = state.connections.iter().rev().map(|line| &line.connection);
        newest_first
            .find(|connection| connection.close_reason().is_none())
            .cloned()
    }

    /// Waits until the device isn't connected.
    async fn disconnected(&self) {
        let mut changes = self.changes.subscribe();
        while self.newest_connection().is_some() {
            // It never fails, because this device keeps the other end.
            changes.changed().await.ok();
        }
    }

    /// Waits until the device is connected.
    async fn connected(&self) -> Connection {
        let mut changes = self.changes.subscribe();
        if self.newest_connection().is_none() {
            self.is_wanted.notify_one();
        }
        loop {
            if let Some(connection) = self.newest_connection() {
                return connection;
            }
            changes.changed().await.ok();
        }
    }

    /// Takes over what the device says about itself.
    fn update(
        self: &Arc<Self>,
        addresses: Vec<SocketAddr>,
        servers: Vec<ServerInfo>,
        is_manageable: bool,
    ) {
        let mut state = lock(&self.state);
        state.addresses = addresses;
        state.is_manageable = is_manageable;
        // The doors of servers that are gone close.
        let mut before = std::mem::take(&mut state.servers);
        for ServerInfo { name, is_running } in servers.into_iter().take(MAX_SERVERS) {
            let door = before.remove(&name).and_then(|server| server.door);
            let door = door.or_else(|| self.open_door(&name, None));
            state.servers.insert(name, PeerServer { is_running, door });
        }
    }

    /// Opens a port on this device that leads to a server of the other one.
    fn open_door(self: &Arc<Self>, server: &ServerName, before: Option<u16>) -> Option<Door> {
        let (peer, server) = (Arc::clone(self), server.clone());
        let visit = move |stream| Arc::clone(&peer).visit(server.clone(), stream);
        // Without a door, the server is listed without an address.
        Door::open(before, visit).ok()
    }

    async fn visit(self: Arc<Self>, server: ServerName, stream: TcpStream) {
        let visitor = Program::new(stream);
        let explain = |reason| self.explain(&server, reason);
        match timeout(VISITOR_PATIENCE, self.open(&server)).await {
            Ok((outgoing, incoming)) => {
                pipe::visit(visitor, outgoing, incoming, ANSWER_PATIENCE, explain).await;
            }
            Err(_) => visitor.apologise(&explain(None), false).await,
        }
    }

    /// Tells a visitor why a server doesn't answer. Without a reason, the whole device
    /// doesn't.
    fn explain(&self, server: &ServerName, reason: Option<Unavailable>) -> String {
        let state = lock(&self.state);
        let device = &state.name;
        match reason {
            Some(Unavailable::Unknown) => {
                format!("{device} no longer has a server called {server}.\n")
            }
            Some(Unavailable::Stopped) => format!(
                "{server} isn't running on {device}. Start it there, then reload this page.\n"
            ),
            Some(Unavailable::NotAnswering | Unavailable::NotAllowed) => {
                format!("{server} isn't answering on {device}. Reload this page in a moment.\n")
            }
            None if state.is_forgotten => format!(
                "{device} no longer knows this device. Pair them again to use its servers.\n"
            ),
            None => format!(
                "{device} can't be reached right now. Check that it is on and connected to a \
                 network, then reload this page.\n"
            ),
        }
    }

    /// Asks the device for one of its servers. Waits until the device is connected.
    async fn open(&self, server: &ServerName) -> (Outgoing, RecvStream) {
        loop {
            let connection = self.connected().await;
            // If this fails, the connection has ended, and the next one is used.
            if let Ok((send, receive)) = connection.open_bi().await {
                let mut outgoing = Outgoing::new(send);
                if outgoing.say(&Request::Open(server.clone())).await.is_ok() {
                    return (outgoing, receive);
                }
            }
        }
    }

    fn status(&self) -> DeviceStatus {
        let connection = self.newest_connection();
        let delay = connection.as_ref().and_then(|connection| {
            let paths = connection.paths();
            let path = paths.iter().find(Path::is_selected)?;
            Some(path.rtt())
        });
        let state = lock(&self.state);
        let servers = state.servers.iter().map(|(name, server)| RemoteServer {
            name: name.clone(),
            is_running: server.is_running,
            port: server.door.as_ref().map(Door::port),
        });
        DeviceStatus {
            name: state.name.clone(),
            state: match connection {
                Some(_) => DeviceState::Connected,
                None if state.is_forgotten => DeviceState::Forgotten,
                None => DeviceState::NotConnected,
            },
            manages: state.manages,
            is_manageable: state.is_manageable,
            delay,
            servers: servers.collect(),
        }
    }

    fn remember(&self) -> Remembered {
        let state = lock(&self.state);
        let servers = state.servers.iter();
        let servers =
            servers.filter_map(|(name, server)| Some((name.clone(), server.door.as_ref()?.port())));
        Remembered {
            id: self.id,
            addresses: state.addresses.clone(),
            servers: servers.collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An order would be lost if it went to a program that has just ended.
    #[tokio::test]
    async fn a_program_that_has_ended_is_noticed_at_once() {
        let (program, waiting) = UnixStream::pair().unwrap();
        assert!(is_there(&waiting));
        drop(program);
        // Nothing here has waited, so the runtime couldn't hear about it yet.
        assert!(!is_there(&waiting));
    }
}
