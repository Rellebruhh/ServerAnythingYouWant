//! The program that keeps paired devices connected. It runs in the background.

use std::{
    env,
    error::Error,
    fs, io,
    net::Ipv4Addr,
    os::unix::net::UnixListener,
    path::{Path, PathBuf},
    pin::pin,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::Duration,
};

use sayw_core::files;
use sayw_net::{
    device::Device,
    identity::ThisDevice,
    link::{self, Link, Place, Remembered, ServerInfo, Servers, Unavailable},
    message::{self, MessageError},
    network::Networks,
};
use sayw_runtime::{
    background::Neighbours,
    host,
    lockdown::{self, Rights},
    phone,
    server::ServerName,
    store::{Store, StoreError},
};
use tokio::{
    net::UnixStream,
    signal::unix::{SignalKind, signal},
    sync::oneshot,
    task::JoinSet,
    time::{MissedTickBehavior, interval, sleep, timeout},
};

use super::control::{Part, Request};
use crate::phone::when_input_ends;

/// How long a command may take to say what it wants.
const PATIENCE: Duration = Duration::from_secs(5);

/// How long the other devices may take to say which servers they have, when a command
/// waits for it.
const FRESH_WITHIN: Duration = Duration::from_secs(2);

/// How often this program checks its list of devices, and saves what it remembers.
const EVERY: Duration = Duration::from_secs(30);

/// How many commands are answered at the same time.
const MAX_COMMANDS: usize = 16;

/// Keeps the devices that are paired connected, until this program is stopped. `folder`
/// holds everything that is saved for the user. On a phone, `doors` is the folder with the
/// files where programs let others in.
///
/// # Errors
///
/// Returns an error if it can't start, or if the list of paired devices is damaged.
pub fn run(
    folder: &Path,
    networks: Networks,
    doors: Option<PathBuf>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let servers = folder.join("servers");
    let commands = match &doors {
        None => listen_for_systemd()?,
        Some(doors) => listen(&phone::control(doors))?,
    };
    let own_servers = OwnServers {
        store: Store::open(&servers)?,
        neighbours: doors.map_or_else(Neighbours::new, |doors| Ok(Neighbours::WithDoors(doors)))?,
    };
    let folder = folder.join("link");
    let me = ThisDevice::open(&folder)?;
    let (devices, state) = (folder.join("devices"), folder.join("state"));
    let list = Store::open(&devices)?;
    files::private_folder(&state)?;

    let (end, has_ended) = oneshot::channel();
    // Before anything arrives from the network, and before there are other threads.
    match &own_servers.neighbours {
        Neighbours::InGroup(_) => {
            lockdown::keep_only(&Rights {
                read: &[
                    &devices,
                    &servers,
                    // Who opens a connection, and which networks and servers there are now.
                    Path::new("/proc"),
                    Path::new("/sys/class/net"),
                    Path::new("/sys/devices"),
                    Path::new("/sys/fs/cgroup"),
                ],
                write: &state,
                connect_to: host::PORTS,
                listen_on: link::SERVER_PORTS,
            })?;
        }
        Neighbours::WithDoors(_) => {
            phone::limit_link()?;
            when_input_ends(|| {
                end.send(()).ok();
            })?;
            lockdown::keep_to_udp()?;
        }
    }

    // With one thread, a large transfer would delay everything else.
    let threads = thread::available_parallelism().map_or(2, |cores| cores.get().clamp(2, 4));
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(threads)
        .max_blocking_threads(4)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let service = Service {
            link: Link::start(&me, networks, Arc::new(own_servers)).await?,
            list,
            trusted: Mutex::default(),
            memory: Memory::open(state.join("remembered.json")),
        };
        service.follow_list(true)?;
        let mut terminate = signal(SignalKind::terminate())?;
        let ending = async move {
            tokio::select! {
                _ = terminate.recv() => {}
                Ok(()) = has_ended => {}
            }
        };
        serve(Arc::new(service), commands, ending).await
    })
}

/// Takes orders from commands, in the folder that systemd has made for that.
fn listen_for_systemd() -> io::Result<UnixListener> {
    let folder = env::var_os("RUNTIME_DIRECTORY")
        .ok_or_else(|| io::Error::other("this is run by systemd, not by people"))?;
    let path = Path::new(&folder).join("control");
    // Left behind if an earlier run was cut short.
    fs::remove_file(&path).ok();
    listen(&path)
}

/// Takes orders from commands. The folder belongs to this user only.
fn listen(path: &Path) -> io::Result<UnixListener> {
    let listener = UnixListener::bind(path)?;
    listener.set_nonblocking(true)?;
    Ok(listener)
}

async fn serve(
    service: Arc<Service>,
    commands: UnixListener,
    ending: impl Future<Output = ()>,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let commands = tokio::net::UnixListener::from_std(commands)?;
    let mut ending = pin!(ending);
    let mut now_and_then = interval(EVERY);
    now_and_then.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut answers = JoinSet::new();
    loop {
        tokio::select! {
            () = &mut ending => break,
            _ = now_and_then.tick() => {
                // An error has disconnected everyone, and the next command shows it.
                service.follow_list(false).ok();
                service.memory.save(&service.link);
            }
            command = commands.accept(), if answers.len() < MAX_COMMANDS => match command {
                Ok((stream, _)) => {
                    let service = Arc::clone(&service);
                    answers.spawn(async move { service.answer(stream).await.ok() });
                }
                // Too many open files, for example.
                Err(_) => sleep(Duration::from_millis(100)).await,
            },
            Some(_) = answers.join_next(), if !answers.is_empty() => {}
        }
    }
    service.memory.save(&service.link);
    service.link.close().await;
    Ok(())
}

struct Service {
    link: Link,
    list: Store<Device>,
    /// The list as it was followed last. Also makes sure that an older list never comes
    /// after a newer one.
    trusted: Mutex<Vec<Device>>,
    memory: Memory,
}

impl Service {
    async fn answer(&self, mut stream: UnixStream) -> Result<(), MessageError> {
        let Ok(request) = timeout(PATIENCE, message::receive(&mut stream)).await else {
            return Ok(());
        };
        let parts = match request? {
            Request::Hello => Vec::new(),
            Request::Devices => {
                // A device that is slow to answer doesn't hold up the others.
                timeout(FRESH_WITHIN, self.link.refresh()).await.ok();
                // Whoever sees an address may bookmark it, so it has to stay.
                self.memory.save(&self.link);
                self.link.devices().into_iter().map(Part::Device).collect()
            }
            Request::Reload => match self.follow_list(true) {
                Ok(()) => Vec::new(),
                Err(error) => vec![Part::Problem(error.to_string())],
            },
            Request::Measure(device) => {
                let speed = self.link.measure(&device).await;
                speed.map(Part::Speed).into_iter().collect()
            }
            Request::Manage(device) => match self.link.manage(&device).await {
                Ok(managing) => {
                    message::send(&mut stream, &Part::Done).await?;
                    managing.pass_on(stream).await;
                    return Ok(());
                }
                Err(reason) => vec![Part::NotManaged(reason)],
            },
            Request::NetworkChanged => {
                self.link.look_around().await;
                Vec::new()
            }
            Request::TakeOrders => {
                self.link.offer(stream);
                return Ok(());
            }
        };
        for part in &parts {
            message::send(&mut stream, part).await?;
        }
        message::send(&mut stream, &Part::Done).await
    }

    /// Lets in who is on the list, and nobody else. If the list hasn't changed, this does
    /// something only if it `is_new` to the user.
    fn follow_list(&self, is_new: bool) -> Result<(), StoreError> {
        let mut trusted = self.trusted.lock().unwrap_or_else(PoisonError::into_inner);
        let list = self.list.list();
        // Someone may have been removed from a list that can't be read.
        let devices = list.as_ref().map_or_else(|_| Vec::new(), Clone::clone);
        if is_new || devices != *trusted {
            self.link.trust(devices.clone(), &self.memory.saved());
            *trusted = devices;
        }
        list.map(drop)
    }
}

/// What this program remembers about devices until it runs again. Losing it does no harm
/// except that addresses may change.
struct Memory {
    file: PathBuf,
    saved: Mutex<Vec<Remembered>>,
}

impl Memory {
    fn open(file: PathBuf) -> Self {
        let saved = fs::read(&file).ok();
        let saved = saved.and_then(|text| serde_json::from_slice(&text).ok());
        Self {
            file,
            saved: Mutex::new(saved.unwrap_or_default()),
        }
    }

    fn saved(&self) -> Vec<Remembered> {
        let saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        saved.clone()
    }

    fn save(&self, link: &Link) {
        let now = link.remember();
        let mut saved = self.saved.lock().unwrap_or_else(PoisonError::into_inner);
        if *saved != now {
            let written = serde_json::to_vec_pretty(&now)
                .map_err(io::Error::from)
                .and_then(|text| files::replace(&self.file, &text));
            if let Err(error) = written {
                eprintln!("The addresses of servers couldn't be saved: {error}");
            }
            *saved = now;
        }
    }
}

/// The servers of this device, for paired devices to use.
struct OwnServers {
    store: Store,
    neighbours: Neighbours,
}

impl Servers for OwnServers {
    fn list(&self) -> Vec<ServerInfo> {
        let servers = self.store.list().unwrap_or_default();
        servers
            .into_iter()
            .map(|server| ServerInfo {
                is_running: self.neighbours.is_running(&server),
                name: server.name,
            })
            .collect()
    }

    fn find(&self, name: &ServerName) -> Result<Place, Unavailable> {
        let server = self.store.load(name).ok().flatten();
        let server = server.ok_or(Unavailable::Unknown)?;
        // Once it has stopped, any other program could be using its port.
        if !self.neighbours.is_running(&server) {
            return Err(Unavailable::Stopped);
        }
        Ok(match &self.neighbours {
            Neighbours::InGroup(_) => Place::Address((Ipv4Addr::LOCALHOST, server.port).into()),
            Neighbours::WithDoors(doors) => Place::File(phone::door(doors, server.port)),
        })
    }
}
