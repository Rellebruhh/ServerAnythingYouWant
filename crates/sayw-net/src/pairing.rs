//! Pairs two devices with a code that the user carries from one to the other.
//!
//! The device that makes the code is the host, and the one that uses it is the guest.
//! The guest knows the host by its key, which is in the code. The host knows the guest by
//! a number that the guest shows and the user types. After that, the user confirms at the
//! guest that the host has accepted the number. So even someone who could change the code
//! on its way can't pair a device of theirs, neither with the host nor with the guest.
//!
//! None of that is needed if something else already connects the two devices and nobody can
//! get in between, such as a cable. There, they just introduce themselves.

use std::{
    error::Error,
    fmt,
    net::{IpAddr, SocketAddr},
    time::Duration,
};

use iroh::{
    Endpoint, EndpointAddr, EndpointId, TransportAddr,
    endpoint::{Connection, Incoming, RecvStream, SendStream},
};
use ring::{digest, hmac};
use serde::{Deserialize, Serialize};
use tokio::{
    runtime::Handle,
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};

use crate::{
    code::{PairingCode, Secret},
    device::DeviceName,
    identity::ThisDevice,
    message,
    network::{self, Networks, PORTS},
};

/// How long a code can be used.
pub const LIFETIME: Duration = Duration::from_mins(5);

const PROTOCOL: &[u8] = b"sayw/pair/1";

/// How long the other device may take for anything that needs no person.
const PATIENCE: Duration = Duration::from_secs(10);

/// How many devices may try a code at the same time.
const MAX_VISITORS: usize = 16;

/// Everything that the two devices say, in this order.
#[derive(Serialize, Deserialize)]
pub(crate) enum Message {
    /// The guest was given the code.
    Hello { secret: Secret, name: DeviceName },
    /// The host doesn't know this code, and says nothing more.
    WrongCode,
    /// The code is right. The host has also chosen its part of the number, and can't
    /// change it any more, because the guest now has its fingerprint.
    Welcome {
        name: DeviceName,
        fingerprint: Vec<u8>,
    },
    /// The guest's part of the number, and then the host's.
    Part(Secret),
    /// The user agrees, first at the host and then at the guest.
    Allowed(Place),
    /// The user doesn't agree.
    Refused,
    /// The host remembers the guest from now on, so the guest can do so as well.
    Saved,
}

/// Where a device can be reached once it is paired.
#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Place {
    port: u16,
    addresses: Vec<IpAddr>,
}

impl Place {
    /// Where paired devices reach this one, as seen from an endpoint of it.
    fn of(endpoint: &Endpoint, networks: Networks, port: u16) -> Self {
        let addresses = network::addresses(endpoint, networks);
        Self {
            port,
            addresses: addresses.iter().map(SocketAddr::ip).collect(),
        }
    }
}

/// What a device says about itself to one that is certainly the right one. Whoever reads it
/// has to know that nobody else could have written it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Introduction {
    id: EndpointId,
    name: DeviceName,
    place: Place,
}

/// Waits for a device that was given the code.
#[derive(Debug)]
pub struct Offer {
    endpoint: Endpoint,
    networks: Networks,
    code: PairingCode,
    ends: Instant,
    name: DeviceName,
    /// Where paired devices reach this one.
    port: u16,
}

/// The device that was given the code. It gets nothing until the user allows it.
#[derive(Debug)]
pub struct Guest {
    talk: Talk,
    /// Turns everyone else away, until the guest is gone.
    _doorkeeper: JoinSet<()>,
}

/// The device that made the code. It hasn't let this one in yet.
#[derive(Debug)]
pub struct Host(Talk);

/// The host has let this device in, or so it says. It gets nothing until the user
/// allows it.
#[derive(Debug)]
pub struct Invitation {
    talk: Talk,
    host: Place,
}

/// The conversation with a device that both users have to agree on.
#[derive(Debug)]
struct Talk {
    endpoint: Endpoint,
    networks: Networks,
    /// Where paired devices reach this one.
    port: u16,
    wire: Wire,
    /// What the other device calls itself.
    name: DeviceName,
    number: CheckNumber,
}

#[derive(Debug)]
struct Wire {
    connection: Connection,
    send: SendStream,
    receive: RecvStream,
}

/// Both devices show this number, so that the user can see whether they are connected to
/// each other. It depends on their keys, so it differs if someone is in between. It also
/// depends on something random from each. Otherwise someone in between could try keys until
/// both devices show the same number, which takes less than a second.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckNumber(u32);

impl CheckNumber {
    /// Mixes the keys of the host and the guest with the part that each has chosen.
    fn new(secret: &Secret, host: (EndpointId, &Secret), guest: (EndpointId, &Secret)) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let mut mixed = hmac::Context::with_key(&key);
        for (device, part) in [host, guest] {
            mixed.update(device.as_bytes());
            mixed.update(part.as_bytes());
        }
        let mixed = mixed.sign();
        let start = mixed.as_ref().first_chunk().copied().unwrap_or_default();
        Self(u32::from_be_bytes(start) % 10_000)
    }
}

impl fmt::Display for CheckNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}", self.0)
    }
}

/// Belongs to one part of the number only, but doesn't tell it.
fn fingerprint(part: &Secret) -> Vec<u8> {
    digest::digest(&digest::SHA256, part.as_bytes())
        .as_ref()
        .to_vec()
}

/// What two paired devices know about each other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Met {
    /// The other device's public key.
    pub id: EndpointId,
    /// What it calls itself.
    pub name: DeviceName,
    /// Where to find it from now on.
    pub addresses: Vec<SocketAddr>,
}

/// Why two devices weren't paired.
#[derive(Debug)]
pub enum PairingError {
    /// This device has no network.
    Offline,
    /// The code was made by this same device.
    OwnCode,
    /// The connection leads back to this device.
    Itself,
    /// The other device didn't answer.
    Unreachable,
    /// The other device made another code since.
    WrongCode,
    /// The user of the other device said no.
    Refused,
    /// Nobody used the code in time.
    Expired,
    /// The connection ended halfway.
    Lost,
    /// The other device tried to choose the number.
    Cheated,
    /// Something went wrong on this device.
    System(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Offline => "this device isn't connected to a network",
            Self::OwnCode => "this code belongs to this device. Use it on the other one",
            Self::Itself => "a device can't be paired with itself",
            Self::Unreachable => {
                "couldn't reach the other device. Check that both are on the same network \
                 and that the code is new. It works once, for 5 minutes"
            }
            Self::WrongCode => "the other device doesn't know this code. Make a new one there",
            Self::Refused => "the other device didn't allow it",
            Self::Expired => "nobody used the code in time, so it no longer works",
            Self::Lost => "the connection to the other device ended too soon. Try again",
            Self::Cheated => {
                "the other device broke the rules that keep pairing safe. Check that the \
                 code comes from a device of yours"
            }
            Self::System(error) => return error.fmt(f),
        })
    }
}

impl Error for PairingError {}

impl Offer {
    /// Makes a code and starts to listen for a device that uses it.
    ///
    /// # Errors
    ///
    /// Returns an error if this device has no network.
    pub async fn new(
        me: &ThisDevice,
        networks: Networks,
        lifetime: Duration,
    ) -> Result<Self, PairingError> {
        // Devices keep the first port that was free. This one starts at the other end, because
        // it may not be gone yet when paired devices look for this one at that port.
        let ports = PORTS.rev();
        let endpoint = network::open_somewhere(me.identity(), &[PROTOCOL], 1, networks, ports)
            .await
            .map_err(PairingError::System)?;
        let addresses = network::addresses(&endpoint, networks);
        if addresses.is_empty() {
            return Err(PairingError::Offline);
        }
        let now = Instant::now();
        Ok(Self {
            code: PairingCode {
                device: me.id(),
                secret: new_secret()?,
                addresses,
            },
            ends: now.checked_add(lifetime).unwrap_or(now),
            endpoint,
            networks,
            name: me.name().clone(),
            port: me.port(),
        })
    }

    /// The code to use on the other device.
    #[must_use]
    pub fn code(&self) -> &PairingCode {
        &self.code
    }

    /// Waits for a device that knows the code. After that the code no longer works.
    ///
    /// # Errors
    ///
    /// Returns an error if nobody used the code in time, or if the device that did so
    /// left at once.
    pub async fn guest(self) -> Result<Guest, PairingError> {
        // Each is checked on its own, so that one that stalls doesn't hold up the rest.
        let mut visitors = JoinSet::new();
        let (mut wire, name) = loop {
            tokio::select! {
                () = sleep_until(self.ends) => {
                    self.endpoint.close().await;
                    return Err(PairingError::Expired);
                }
                Some(incoming) = self.endpoint.accept(), if visitors.len() < MAX_VISITORS => {
                    let secret = self.code.secret.clone();
                    visitors.spawn(timeout(PATIENCE, check(incoming, secret)));
                }
                Some(checked) = visitors.join_next() => {
                    if let Ok(Ok(Some(visitor))) = checked {
                        break visitor;
                    }
                }
            }
        };
        let mut doorkeeper = JoinSet::new();
        let endpoint = self.endpoint.clone();
        doorkeeper.spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                incoming.refuse();
            }
        });
        // Only now, because someone who could have several numbers could choose one.
        let number = wire.agree_with_guest(&self.name, &self.code);
        match soon(number).await {
            Ok(number) => Ok(Guest {
                talk: Talk {
                    endpoint: self.endpoint,
                    networks: self.networks,
                    port: self.port,
                    wire,
                    name,
                    number,
                },
                _doorkeeper: doorkeeper,
            }),
            Err(error) => {
                self.endpoint.close().await;
                Err(error)
            }
        }
    }
}

impl Introduction {
    /// Introduces this device.
    ///
    /// # Errors
    ///
    /// Returns an error if this device has no network, because nobody could reach it then.
    pub async fn of(me: &ThisDevice, networks: Networks) -> Result<Self, PairingError> {
        let endpoint = network::open(me.identity(), &[], 0, networks, 0)
            .await
            .map_err(PairingError::System)?;
        let place = Place::of(&endpoint, networks, me.port());
        endpoint.close().await;
        if place.addresses.is_empty() {
            return Err(PairingError::Offline);
        }
        Ok(Self {
            id: me.id(),
            name: me.name().clone(),
            place,
        })
    }

    /// Takes note of the other device. Pairs this one with it, once the other one has done
    /// the same.
    ///
    /// # Errors
    ///
    /// Returns an error if the other device is this one.
    pub fn meet(self, me: &ThisDevice, networks: Networks) -> Result<Met, PairingError> {
        if self.id == me.id() {
            return Err(PairingError::Itself);
        }
        let Place { port, addresses } = self.place;
        let addresses = addresses.into_iter().map(|ip| SocketAddr::new(ip, port));
        Ok(Met {
            id: self.id,
            name: self.name,
            addresses: network::usable(addresses, networks),
        })
    }
}

fn new_secret() -> Result<Secret, PairingError> {
    Secret::new().map_err(|error| PairingError::System(error.into()))
}

/// Gives up if this takes longer than it can without a person.
async fn soon<T>(step: impl Future<Output = Result<T, PairingError>>) -> Result<T, PairingError> {
    timeout(PATIENCE, step)
        .await
        .unwrap_or(Err(PairingError::Lost))
}

/// Lets a device in only if it knows the secret. Returns what it calls itself.
async fn check(incoming: Incoming, secret: Secret) -> Option<(Wire, DeviceName)> {
    let connection = incoming.await.ok()?;
    let (send, receive) = connection.accept_bi().await.ok()?;
    let mut wire = Wire {
        connection,
        send,
        receive,
    };
    match wire.hear().await.ok()? {
        Message::Hello { secret: told, name } if told == secret => Some((wire, name)),
        Message::Hello { .. } => {
            wire.say_last(&Message::WrongCode).await;
            None
        }
        _ => None,
    }
}

impl Wire {
    async fn say(&mut self, message: &Message) -> Result<(), PairingError> {
        let sent = message::send(&mut self.send, message).await;
        sent.map_err(|_| PairingError::Lost)
    }

    async fn hear(&mut self) -> Result<Message, PairingError> {
        let message = message::receive(&mut self.receive).await;
        message.map_err(|_| PairingError::Lost)
    }

    /// Says something and waits until it has arrived. If it can't arrive, the other
    /// device is gone and has no use for it.
    async fn say_last(&mut self, message: &Message) {
        if self.say(message).await.is_ok() && self.send.finish().is_ok() {
            timeout(PATIENCE, self.send.stopped()).await.ok();
        }
    }

    /// Finds the number, seen from the host.
    async fn agree_with_guest(
        &mut self,
        name: &DeviceName,
        code: &PairingCode,
    ) -> Result<CheckNumber, PairingError> {
        let part = new_secret()?;
        let welcome = Message::Welcome {
            name: name.clone(),
            fingerprint: fingerprint(&part),
        };
        self.say(&welcome).await?;
        let Message::Part(guests) = self.hear().await? else {
            return Err(PairingError::Lost);
        };
        self.say(&Message::Part(part.clone())).await?;
        let guest = (self.connection.remote_id(), &guests);
        Ok(CheckNumber::new(&code.secret, (code.device, &part), guest))
    }

    /// Finds the number, seen from the guest. Also returns what the host calls itself.
    async fn agree_with_host(
        &mut self,
        me: &ThisDevice,
        code: &PairingCode,
    ) -> Result<(DeviceName, CheckNumber), PairingError> {
        let hello = Message::Hello {
            secret: code.secret.clone(),
            name: me.name().clone(),
        };
        self.say(&hello).await?;
        let (name, promised) = match self.hear().await? {
            Message::Welcome { name, fingerprint } => (name, fingerprint),
            Message::WrongCode => return Err(PairingError::WrongCode),
            _ => return Err(PairingError::Lost),
        };
        let part = new_secret()?;
        self.say(&Message::Part(part.clone())).await?;
        let Message::Part(hosts) = self.hear().await? else {
            return Err(PairingError::Lost);
        };
        if fingerprint(&hosts) != promised {
            return Err(PairingError::Cheated);
        }
        let number = CheckNumber::new(&code.secret, (code.device, &hosts), (me.id(), &part));
        Ok((name, number))
    }
}

impl Talk {
    /// Says that the user of this device agrees.
    async fn agree(&mut self) -> Result<(), PairingError> {
        let place = Place::of(&self.endpoint, self.networks, self.port);
        self.wire.say(&Message::Allowed(place)).await
    }

    /// Waits until the user of the other device agrees, which can take any time.
    async fn agreed(&mut self) -> Result<Place, PairingError> {
        match self.wire.hear().await? {
            Message::Allowed(place) => Ok(place),
            Message::Refused => Err(PairingError::Refused),
            _ => Err(PairingError::Lost),
        }
    }

    /// Adds what this side knows for sure: the key, and where the device is now.
    fn meet(&self, place: &Place) -> Met {
        let connection = &self.wire.connection;
        Met {
            id: connection.remote_id(),
            name: self.name.clone(),
            addresses: network::addresses_of(
                connection,
                self.networks,
                &place.addresses,
                place.port,
            ),
        }
    }

    async fn refuse(mut self) {
        self.wire.say_last(&Message::Refused).await;
        self.endpoint.close().await;
    }
}

impl Drop for Talk {
    /// Says goodbye if the user stops halfway. Otherwise the other device would wait for
    /// half a minute.
    fn drop(&mut self) {
        let endpoint = self.endpoint.clone();
        if !endpoint.is_closed()
            && let Ok(runtime) = Handle::try_current()
        {
            runtime.spawn(async move { endpoint.close().await });
        }
    }
}

impl Guest {
    /// What the device calls itself.
    #[must_use]
    pub fn name(&self) -> &DeviceName {
        &self.talk.name
    }

    /// The number that the device shows if it is the right one.
    #[must_use]
    pub fn number(&self) -> CheckNumber {
        self.talk.number
    }

    /// Pairs with the device, once its user agrees as well.
    ///
    /// # Errors
    ///
    /// Returns an error if its user doesn't agree, or if the device is no longer there.
    pub async fn allow(mut self) -> Result<Met, PairingError> {
        let talk = &mut self.talk;
        let result = async {
            talk.agree().await?;
            let place = talk.agreed().await?;
            let met = talk.meet(&place);
            talk.wire.say_last(&Message::Saved).await;
            Ok(met)
        }
        .await;
        talk.endpoint.close().await;
        result
    }

    /// Tells the device that the user said no.
    pub async fn refuse(self) {
        self.talk.refuse().await;
    }
}

/// Uses a code from another device.
///
/// # Errors
///
/// Returns an error if that device can't be reached or doesn't know the code.
pub async fn join(
    me: &ThisDevice,
    code: &PairingCode,
    networks: Networks,
) -> Result<Host, PairingError> {
    if code.device == me.id() {
        return Err(PairingError::OwnCode);
    }
    let endpoint = network::open(me.identity(), &[], 0, networks, 0)
        .await
        .map_err(PairingError::System)?;
    match introduce(&endpoint, me, code).await {
        Ok((wire, name, number)) => Ok(Host(Talk {
            endpoint,
            networks,
            port: me.port(),
            wire,
            name,
            number,
        })),
        Err(error) => {
            endpoint.close().await;
            Err(error)
        }
    }
}

async fn introduce(
    endpoint: &Endpoint,
    me: &ThisDevice,
    code: &PairingCode,
) -> Result<(Wire, DeviceName, CheckNumber), PairingError> {
    let addresses = code.addresses.iter().copied().map(TransportAddr::Ip);
    let address = EndpointAddr::from_parts(code.device, addresses);
    // This fails unless the other side holds the key from the code. So the secret
    // reaches no one else.
    let connecting = timeout(PATIENCE, endpoint.connect(address, PROTOCOL));
    let Ok(Ok(connection)) = connecting.await else {
        return Err(PairingError::Unreachable);
    };
    let (send, receive) = connection.open_bi().await.map_err(|_| PairingError::Lost)?;
    let mut wire = Wire {
        connection,
        send,
        receive,
    };
    let (name, number) = soon(wire.agree_with_host(me, code)).await?;
    Ok((wire, name, number))
}

impl Host {
    /// What the host calls itself.
    #[must_use]
    pub fn name(&self) -> &DeviceName {
        &self.0.name
    }

    /// The number that the user has to type there.
    #[must_use]
    pub fn number(&self) -> CheckNumber {
        self.0.number
    }

    /// Waits until the host says that its user has typed the right number.
    ///
    /// # Errors
    ///
    /// Returns an error if its user doesn't agree, or if the host is no longer there.
    pub async fn agreed(mut self) -> Result<Invitation, PairingError> {
        match self.0.agreed().await {
            Ok(host) => Ok(Invitation { talk: self.0, host }),
            Err(error) => {
                self.0.endpoint.close().await;
                Err(error)
            }
        }
    }
}

impl Invitation {
    /// What the host calls itself.
    #[must_use]
    pub fn name(&self) -> &DeviceName {
        &self.talk.name
    }

    /// Pairs with the host. Only for a user who has seen there that the number is right:
    /// anyone can claim that it is.
    ///
    /// # Errors
    ///
    /// Returns an error if the host is no longer there.
    pub async fn allow(self) -> Result<Met, PairingError> {
        let Self { mut talk, host } = self;
        let result = async {
            talk.agree().await?;
            match soon(talk.wire.hear()).await? {
                Message::Saved => Ok(talk.meet(&host)),
                _ => Err(PairingError::Lost),
            }
        }
        .await;
        talk.endpoint.close().await;
        result
    }

    /// Tells the host that the user said no.
    pub async fn refuse(self) {
        self.talk.refuse().await;
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    #[test]
    fn the_number_depends_on_everything_that_the_devices_know() {
        let id = |seed: u8| SecretKey::from([seed; 32]).public();
        let secret = |byte: u8| -> Secret {
            let text = format!("\"{}\"", format!("{byte:02x}").repeat(16));
            serde_json::from_str(&text).unwrap()
        };
        let number = |[code, host, hosts_part, guest, guests_part]: [u8; 5]| {
            let (host, guest) = ((id(host), hosts_part), (id(guest), guests_part));
            let parts = (secret(host.1), secret(guest.1));
            CheckNumber::new(&secret(code), (host.0, &parts.0), (guest.0, &parts.1))
        };
        let expected = number([1, 2, 3, 4, 5]);
        assert_eq!(number([1, 2, 3, 4, 5]), expected);
        for changed in 0..5 {
            let mut known = [1, 2, 3, 4, 5];
            known[changed] = 6;
            assert_ne!(number(known), expected, "{known:?}");
        }
        // Neither can pass for the other.
        assert_ne!(number([1, 4, 5, 2, 3]), expected);
        assert_eq!(CheckNumber(42).to_string(), "0042");
        for guests_part in 0..50 {
            assert_eq!(number([1, 2, 3, 4, guests_part]).to_string().len(), 4);
        }
    }
}
