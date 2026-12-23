//! Pairs two devices with a code that the user carries from one to the other.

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
use ring::hmac;
use serde::{Deserialize, Serialize};
use tokio::{
    task::JoinSet,
    time::{Instant, sleep_until, timeout},
};

use crate::{
    code::{PairingCode, Secret},
    device::DeviceName,
    identity::ThisDevice,
    message,
    network::{self, Networks},
};

/// How long a code can be used.
pub const LIFETIME: Duration = Duration::from_mins(5);

const PROTOCOL: &[u8] = b"sayw/pair/1";

/// How long the other device may take for anything that needs no person.
const PATIENCE: Duration = Duration::from_secs(10);

/// How many devices may try a code at the same time.
const MAX_VISITORS: usize = 16;

/// What a device that was given a code asks.
#[derive(Serialize, Deserialize)]
struct Request {
    secret: Secret,
    from: Introduction,
}

#[derive(Serialize, Deserialize)]
enum Answer {
    WrongCode,
    AskingTheUser,
    Refused,
    Allowed(Introduction),
}

/// The last message. Without it, the other device might not know this one.
#[derive(Serialize, Deserialize)]
struct Saved;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Introduction {
    name: DeviceName,
    /// Where the device can be reached once it is paired.
    port: u16,
    addresses: Vec<IpAddr>,
}

impl Introduction {
    fn new(me: &ThisDevice, addresses: &[SocketAddr]) -> Self {
        Self {
            name: me.name().clone(),
            port: me.port(),
            addresses: addresses.iter().map(SocketAddr::ip).collect(),
        }
    }

    /// Adds what this side knows for sure: the key, and where the device is now.
    fn into_met(self, connection: &Connection, networks: Networks) -> Met {
        Met {
            id: connection.remote_id(),
            addresses: network::addresses_of(connection, networks, &self.addresses, self.port),
            name: self.name,
        }
    }
}

/// Waits for a device that was given the code.
#[derive(Debug)]
pub struct Offer {
    endpoint: Endpoint,
    networks: Networks,
    code: PairingCode,
    ends: Instant,
    me: Introduction,
}

/// A device that was given the code. It gets nothing until the user allows it.
#[derive(Debug)]
pub struct Guest {
    endpoint: Endpoint,
    networks: Networks,
    me: Introduction,
    visitor: Visitor,
    /// Turns everyone else away, until the guest is gone.
    _doorkeeper: JoinSet<()>,
}

#[derive(Debug)]
struct Visitor {
    connection: Connection,
    send: SendStream,
    receive: RecvStream,
    about: Introduction,
    number: CheckNumber,
}

/// Both devices show this number, so that the user can see whether it's really their other
/// device that wants to be paired. Someone else who got hold of the code could use it
/// first and copy the device's name, but not its number, which depends on its key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CheckNumber(u32);

impl CheckNumber {
    fn new(secret: &Secret, offers: EndpointId, joins: EndpointId) -> Self {
        let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
        let devices = [offers.as_bytes().as_slice(), joins.as_bytes()].concat();
        let mixed = hmac::sign(&key, &devices);
        let start = mixed.as_ref().first_chunk().copied().unwrap_or_default();
        Self(u32::from_be_bytes(start) % 10_000)
    }
}

impl fmt::Display for CheckNumber {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}", self.0)
    }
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
    /// Something went wrong on this device.
    System(Box<dyn Error + Send + Sync>),
}

impl fmt::Display for PairingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Offline => "this device isn't connected to a network",
            Self::OwnCode => "this code belongs to this device. Use it on the other one",
            Self::Unreachable => {
                "couldn't reach the other device. Check that both are on the same network \
                 and that the code is new. It works once, for 5 minutes"
            }
            Self::WrongCode => "the other device doesn't know this code. Make a new one there",
            Self::Refused => "the other device didn't allow it",
            Self::Expired => "nobody used the code in time, so it no longer works",
            Self::Lost => "the connection to the other device ended too soon. Try again",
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
        let endpoint = network::open_somewhere(me.identity(), &[PROTOCOL], 1, networks, None)
            .await
            .map_err(PairingError::System)?;
        let addresses = network::addresses(&endpoint, networks);
        if addresses.is_empty() {
            return Err(PairingError::Offline);
        }
        let now = Instant::now();
        Ok(Self {
            me: Introduction::new(me, &addresses),
            code: PairingCode {
                device: me.id(),
                secret: Secret::new().map_err(|error| PairingError::System(error.into()))?,
                addresses,
            },
            ends: now.checked_add(lifetime).unwrap_or(now),
            endpoint,
            networks,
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
    /// Returns an error if nobody used the code in time.
    pub async fn guest(self) -> Result<Guest, PairingError> {
        // Each is checked on its own, so that one that stalls doesn't hold up the rest.
        let mut visitors = JoinSet::new();
        let visitor = loop {
            tokio::select! {
                () = sleep_until(self.ends) => {
                    self.endpoint.close().await;
                    return Err(PairingError::Expired);
                }
                Some(incoming) = self.endpoint.accept(), if visitors.len() < MAX_VISITORS => {
                    visitors.spawn(timeout(PATIENCE, check(incoming, self.code.clone())));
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
        Ok(Guest {
            endpoint: self.endpoint,
            networks: self.networks,
            me: self.me,
            visitor,
            _doorkeeper: doorkeeper,
        })
    }
}

/// Lets a device in only if it knows the secret.
async fn check(incoming: Incoming, code: PairingCode) -> Option<Visitor> {
    let connection = incoming.await.ok()?;
    let (mut send, mut receive) = connection.accept_bi().await.ok()?;
    let request: Request = message::receive(&mut receive).await.ok()?;
    if request.secret != code.secret {
        say_last(&mut send, &Answer::WrongCode).await;
        return None;
    }
    let answer = Answer::AskingTheUser;
    message::send(&mut send, &answer).await.ok()?;
    Some(Visitor {
        number: CheckNumber::new(&code.secret, code.device, connection.remote_id()),
        connection,
        send,
        receive,
        about: request.from,
    })
}

/// Sends a message and waits until it has arrived. If it can't arrive, the other device
/// is gone and has no use for it.
async fn say_last<T: Serialize>(send: &mut SendStream, message: &T) {
    if message::send(send, message).await.is_ok() && send.finish().is_ok() {
        timeout(PATIENCE, send.stopped()).await.ok();
    }
}

impl Guest {
    /// What the device calls itself.
    #[must_use]
    pub fn name(&self) -> &DeviceName {
        &self.visitor.about.name
    }

    /// The number that the device shows if it is the right one.
    #[must_use]
    pub fn number(&self) -> CheckNumber {
        self.visitor.number
    }

    /// Pairs with the device.
    ///
    /// # Errors
    ///
    /// Returns an error if the device is no longer there.
    pub async fn allow(self) -> Result<Met, PairingError> {
        let Self {
            endpoint,
            networks,
            me,
            visitor,
            _doorkeeper,
        } = self;
        let Visitor {
            connection,
            mut send,
            mut receive,
            about,
            ..
        } = visitor;
        let exchange = async {
            message::send(&mut send, &Answer::Allowed(me)).await?;
            message::receive::<Saved>(&mut receive).await
        };
        let result = match timeout(PATIENCE, exchange).await {
            Ok(Ok(Saved)) => Ok(about.into_met(&connection, networks)),
            _ => Err(PairingError::Lost),
        };
        endpoint.close().await;
        result
    }

    /// Tells the device that the user said no.
    pub async fn refuse(mut self) {
        say_last(&mut self.visitor.send, &Answer::Refused).await;
        self.endpoint.close().await;
    }
}

/// Uses a code from another device. `on_waiting` is called once that device has accepted
/// the code and asks its user. The number is for the user to compare.
///
/// # Errors
///
/// Returns an error if the devices aren't paired afterwards.
pub async fn join(
    me: &ThisDevice,
    code: &PairingCode,
    networks: Networks,
    on_waiting: impl FnOnce(CheckNumber),
) -> Result<Met, PairingError> {
    if code.device == me.id() {
        return Err(PairingError::OwnCode);
    }
    let endpoint = network::open(me.identity(), &[], 0, networks, 0)
        .await
        .map_err(PairingError::System)?;
    let from = Introduction::new(me, &network::addresses(&endpoint, networks));
    let result = ask(&endpoint, networks, from, code, on_waiting).await;
    endpoint.close().await;
    result
}

async fn ask(
    endpoint: &Endpoint,
    networks: Networks,
    from: Introduction,
    code: &PairingCode,
    on_waiting: impl FnOnce(CheckNumber),
) -> Result<Met, PairingError> {
    let addresses = code.addresses.iter().copied().map(TransportAddr::Ip);
    let address = EndpointAddr::from_parts(code.device, addresses);
    // This fails unless the other side holds the key from the code. So the secret
    // reaches no one else.
    let connecting = timeout(PATIENCE, endpoint.connect(address, PROTOCOL));
    let Ok(Ok(connection)) = connecting.await else {
        return Err(PairingError::Unreachable);
    };
    let lost = |_| PairingError::Lost;
    let (mut send, mut receive) = connection.open_bi().await.map_err(|_| PairingError::Lost)?;
    let request = Request {
        secret: code.secret.clone(),
        from,
    };
    message::send(&mut send, &request).await.map_err(lost)?;
    let mut answer: Answer = message::receive(&mut receive).await.map_err(lost)?;
    if matches!(answer, Answer::AskingTheUser) {
        on_waiting(CheckNumber::new(&code.secret, code.device, endpoint.id()));
        answer = message::receive(&mut receive).await.map_err(lost)?;
    }
    match answer {
        Answer::Allowed(other) => {
            say_last(&mut send, &Saved).await;
            Ok(other.into_met(&connection, networks))
        }
        Answer::WrongCode => Err(PairingError::WrongCode),
        Answer::Refused => Err(PairingError::Refused),
        Answer::AskingTheUser => Err(PairingError::Lost),
    }
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    #[test]
    fn an_impostor_shows_another_number() {
        let id = |seed: u8| SecretKey::from([seed; 32]).public();
        let secret = |byte: &str| -> Secret {
            serde_json::from_str(&format!("\"{}\"", byte.repeat(16))).unwrap()
        };
        let number = |byte, offers, joins| CheckNumber::new(&secret(byte), id(offers), id(joins));
        let expected = number("07", 1, 2);
        assert_eq!(number("07", 1, 2), expected);
        // Another device, for another one, or with another code.
        for other in [number("07", 1, 3), number("07", 3, 2), number("08", 1, 2)] {
            assert_ne!(other, expected);
        }
        assert_eq!(CheckNumber(42).to_string(), "0042");
        for joins in 0..50 {
            assert_eq!(number("07", 1, joins).to_string().len(), 4);
        }
    }
}
