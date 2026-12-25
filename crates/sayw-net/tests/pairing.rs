//! Pairs real devices over real connections, all on this computer, and attacks them.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use ring::digest::{SHA256, digest};
use sayw_net::{
    code::{PairingCode, Secret},
    identity::{Identity, ThisDevice},
    message,
    network::Networks,
    pairing::{Introduction, LIFETIME, Met, Offer, PairingError, join},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::time::timeout;

const HERE: Networks = Networks::ThisDeviceOnly;

struct TestDevice {
    me: ThisDevice,
    _folder: TempDir,
}

fn device(name: &str, port: u16) -> TestDevice {
    let folder = tempfile::tempdir().unwrap();
    let identity = Identity::open(folder.path()).unwrap();
    TestDevice {
        me: ThisDevice::new(identity, name.parse().unwrap(), port),
        _folder: folder,
    }
}

async fn offer(device: &TestDevice) -> Offer {
    Offer::new(&device.me, HERE, LIFETIME).await.unwrap()
}

/// Uses the code as the user would, as text, and agrees to everything.
async fn use_code(device: &TestDevice, code: &str) -> Result<Met, PairingError> {
    let host = join(&device.me, &code.parse().unwrap(), HERE).await?;
    host.agreed().await?.allow().await
}

/// A device that knows the rules but doesn't keep to them.
async fn attacker() -> Endpoint {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .unwrap()
        .alpns(vec![b"sayw/pair/1".to_vec()])
        .bind()
        .await
        .unwrap()
}

async fn reach(attacker: &Endpoint, code: &PairingCode) -> Connection {
    let addresses = code.addresses.iter().copied().map(TransportAddr::Ip);
    let address = EndpointAddr::from_parts(code.device, addresses);
    attacker.connect(address, b"sayw/pair/1").await.unwrap()
}

/// A code that leads to the attacker.
fn code_of(attacker: &Endpoint) -> PairingCode {
    PairingCode {
        device: attacker.id(),
        secret: Secret::new().unwrap(),
        addresses: attacker.bound_sockets(),
    }
}

/// What the attacker hears and says.
struct Wire {
    _connection: Connection,
    send: SendStream,
    receive: RecvStream,
}

impl Wire {
    /// Waits for someone who uses the attacker's code.
    async fn answer(attacker: &Endpoint) -> Self {
        let connection = attacker.accept().await.unwrap().await.unwrap();
        let (send, receive) = connection.accept_bi().await.unwrap();
        Self {
            _connection: connection,
            send,
            receive,
        }
    }

    /// Uses a code that the attacker has got hold of.
    async fn call(attacker: &Endpoint, code: &PairingCode) -> Self {
        let connection = reach(attacker, code).await;
        let (send, receive) = connection.open_bi().await.unwrap();
        Self {
            _connection: connection,
            send,
            receive,
        }
    }

    /// If the other side has hung up, [`Self::hear`] shows it.
    async fn say(&mut self, message: Value) {
        message::send(&mut self.send, &message).await.ok();
    }

    /// The next thing that is said, or `None` if nothing is for a while.
    async fn hear(&mut self) -> Option<Value> {
        let next = message::receive(&mut self.receive);
        timeout(Duration::from_millis(500), next).await.ok()?.ok()
    }
}

/// What a device says about its part of the number before it tells it.
fn fingerprint(part: &str) -> Value {
    let part = data_encoding::HEXLOWER.decode(part.as_bytes()).unwrap();
    json!(digest(&SHA256, &part).as_ref())
}

/// Paired devices look for this one at its own port. If a pairing was still using that when the
/// connection starts, it would move elsewhere, and they would look in the wrong place.
#[tokio::test]
async fn pairing_keeps_away_from_the_port_for_paired_devices() {
    let folder = tempfile::tempdir().unwrap();
    // This picks a port that is free now.
    let me = ThisDevice::open(folder.path()).unwrap();
    let device = TestDevice {
        me,
        _folder: folder,
    };
    let offer = offer(&device).await;
    let addresses = &offer.code().addresses;
    let is_own = |address: &SocketAddr| address.port() == device.me.port();
    assert!(!addresses.iter().any(is_own), "{addresses:?}");
}

#[tokio::test]
async fn pairing_uses_a_port_that_a_firewall_may_let_through() {
    let offer = offer(&device("laptop", 8701)).await;
    let code = offer.code();
    let ports: Vec<u16> = code.addresses.iter().map(SocketAddr::port).collect();
    assert!(
        ports.iter().all(|port| (8700..8800).contains(port)),
        "{ports:?}"
    );
}

#[tokio::test]
async fn two_devices_pair() {
    let (laptop, phone) = (device("laptop", 8701), device("phone", 8702));
    let offer = offer(&laptop).await;
    let code = offer.code().to_string();

    let code = code.parse().unwrap();
    let phones_side = async {
        let host = join(&phone.me, &code, HERE).await.unwrap();
        assert_eq!(host.name().as_str(), "laptop");
        let number = host.number();
        (host.agreed().await.unwrap().allow().await, number)
    };
    let laptops_side = async {
        let guest = offer.guest().await.unwrap();
        assert_eq!(guest.name().as_str(), "phone");
        let number = guest.number();
        (guest.allow().await, number)
    };
    let ((on_phone, shown_on_phone), (on_laptop, shown_on_laptop)) =
        tokio::join!(phones_side, laptops_side);
    let (on_phone, on_laptop) = (on_phone.unwrap(), on_laptop.unwrap());
    assert_eq!(shown_on_phone, shown_on_laptop);

    // Each knows the other's key, name and where to find it from now on.
    assert_eq!(on_phone.id, laptop.me.id());
    assert_eq!(on_phone.name.as_str(), "laptop");
    let address: SocketAddr = "127.0.0.1:8701".parse().unwrap();
    assert_eq!(on_phone.addresses, [address]);
    assert_eq!(on_laptop.id, phone.me.id());
    assert_eq!(on_laptop.name.as_str(), "phone");
    let address: SocketAddr = "127.0.0.1:8702".parse().unwrap();
    assert_eq!(on_laptop.addresses, [address]);
}

#[tokio::test]
async fn the_user_can_refuse_a_device() {
    let (laptop, phone) = (device("laptop", 1), device("phone", 1));
    let offer = offer(&laptop).await;
    let code = offer.code().to_string();
    let (on_phone, ()) = tokio::join!(use_code(&phone, &code), async {
        offer.guest().await.unwrap().refuse().await;
    });
    assert!(
        matches!(on_phone, Err(PairingError::Refused)),
        "{on_phone:?}"
    );
}

#[tokio::test]
async fn nothing_is_paired_unless_both_users_agree() {
    let (laptop, phone) = (device("laptop", 1), device("phone", 1));
    let offer = offer(&laptop).await;
    let code = offer.code().clone();
    let laptops_side = tokio::spawn(async { offer.guest().await.unwrap().allow().await });
    let host = join(&phone.me, &code, HERE).await.unwrap();
    let invitation = host.agreed().await.unwrap();
    // The laptop's user has agreed, but the phone's user takes a while.
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!laptops_side.is_finished());
    invitation.refuse().await;
    let on_laptop = laptops_side.await.unwrap();
    assert!(
        matches!(on_laptop, Err(PairingError::Refused)),
        "{on_laptop:?}"
    );
}

#[tokio::test]
async fn nobody_who_uses_a_code_can_choose_the_number() {
    let laptop = device("laptop", 1);
    let offer = offer(&laptop).await;
    let code = offer.code().clone();
    let laptops_side = tokio::spawn(offer.guest());

    let attacker = attacker().await;
    let mut wire = Wire::call(&attacker, &code).await;
    wire.say(json!({ "Hello": { "secret": code.secret, "name": "phone" } }))
        .await;
    let welcome = wire.hear().await.unwrap()["Welcome"].take();
    assert_eq!(welcome["name"], "laptop");
    // The laptop has chosen its part, but doesn't tell it before it knows the other one.
    assert_eq!(wire.hear().await, None);
    wire.say(json!({ "Part": "07".repeat(16) })).await;
    let part = wire.hear().await.unwrap()["Part"].take();
    assert_eq!(welcome["fingerprint"], fingerprint(part.as_str().unwrap()));
    laptops_side.await.unwrap().unwrap();
}

#[tokio::test]
async fn nobody_who_makes_a_code_can_choose_the_number() {
    let (phone, attacker) = (device("phone", 1), attacker().await);
    let (promised, other) = ("07".repeat(16), "08".repeat(16));
    for told in [&promised, &other] {
        let code = code_of(&attacker);
        let attack = async {
            let mut wire = Wire::answer(&attacker).await;
            // Until its user agrees, the phone tells no more than this.
            let hello = json!({ "secret": code.secret, "name": "phone" });
            assert_eq!(wire.hear().await, Some(json!({ "Hello": hello })));
            let welcome = json!({ "name": "laptop", "fingerprint": fingerprint(&promised) });
            wire.say(json!({ "Welcome": welcome })).await;
            assert!(wire.hear().await.unwrap()["Part"].is_string());
            wire.say(json!({ "Part": told })).await;
            // Nobody has compared anything yet.
            wire.say(json!({ "Allowed": { "port": 1, "addresses": [] } }))
                .await;
            assert_eq!(wire.hear().await, None);
        };
        let phones_side = async {
            let host = join(&phone.me, &code, HERE).await?;
            host.agreed()
                .await
                .map(|invitation| invitation.name().clone())
        };
        let (answer, ()) = tokio::join!(phones_side, attack);
        if told == &promised {
            assert_eq!(answer.unwrap().as_str(), "laptop");
        } else {
            assert!(matches!(answer, Err(PairingError::Cheated)), "{answer:?}");
        }
    }
}

#[tokio::test]
async fn a_wrong_secret_is_refused_and_does_not_use_up_the_code() {
    let (laptop, phone, stranger) = (device("a", 1), device("phone", 1), device("c", 1));
    let offer = offer(&laptop).await;
    let code = offer.code().clone();
    let laptops_side = tokio::spawn(async { offer.guest().await.unwrap().allow().await });

    for _ in 0..20 {
        let guess = PairingCode {
            secret: Secret::new().unwrap(),
            ..code.clone()
        };
        let answer = use_code(&stranger, &guess.to_string()).await;
        assert!(matches!(answer, Err(PairingError::WrongCode)), "{answer:?}");
    }
    use_code(&phone, &code.to_string()).await.unwrap();
    assert_eq!(laptops_side.await.unwrap().unwrap().id, phone.me.id());
}

#[tokio::test]
async fn a_code_works_once() {
    let (laptop, phone, second) = (device("a", 1), device("phone", 1), device("c", 1));
    let offer = offer(&laptop).await;
    let code = offer.code().to_string();
    let first = tokio::spawn(async move { use_code(&phone, &code).await });
    let code = offer.code().to_string();
    let guest = offer.guest().await.unwrap();

    // Nobody else gets in, neither while the user decides nor afterwards.
    let started = Instant::now();
    let answer = use_code(&second, &code).await;
    assert!(
        matches!(answer, Err(PairingError::Unreachable)),
        "{answer:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the reason came late"
    );
    guest.allow().await.unwrap();
    first.await.unwrap().unwrap();
    let answer = use_code(&second, &code).await;
    assert!(
        matches!(answer, Err(PairingError::Unreachable)),
        "{answer:?}"
    );
}

#[tokio::test]
async fn a_code_expires() {
    let (laptop, phone) = (device("laptop", 1), device("phone", 1));
    let lifetime = Duration::from_millis(300);
    let offer = Offer::new(&laptop.me, HERE, lifetime).await.unwrap();
    let code = offer.code().to_string();
    let started = Instant::now();
    let answer = offer.guest().await.map(|guest| guest.name().clone());
    assert!(matches!(answer, Err(PairingError::Expired)), "{answer:?}");
    assert!(started.elapsed() < Duration::from_secs(3));
    let answer = use_code(&phone, &code).await;
    assert!(
        matches!(answer, Err(PairingError::Unreachable)),
        "{answer:?}"
    );
}

#[tokio::test]
async fn nobody_can_pose_as_the_device_in_the_code() {
    let phone = device("phone", 1);
    let impostor = attacker().await;
    let code = PairingCode {
        // The right key, but the impostor answers at this address.
        device: SecretKey::from_bytes(&[1; 32]).public(),
        secret: Secret::new().unwrap(),
        addresses: impostor.bound_sockets(),
    };
    let watching = tokio::spawn(async move {
        let incoming = impostor.accept().await.unwrap();
        // The phone must hang up before it says anything, above all the secret.
        match incoming.await {
            Ok(connection) => connection.accept_bi().await.is_ok(),
            Err(_) => false,
        }
    });
    let answer = use_code(&phone, &code.to_string()).await;
    assert!(
        matches!(answer, Err(PairingError::Unreachable)),
        "{answer:?}"
    );
    assert!(!watching.await.unwrap(), "the impostor received something");
}

#[tokio::test]
async fn visitors_that_stall_or_send_nonsense_do_not_get_in_the_way() {
    let (laptop, phone) = (device("laptop", 1), device("phone", 1));
    let offer = offer(&laptop).await;
    let code = offer.code().clone();
    let laptops_side = tokio::spawn(async { offer.guest().await.unwrap().allow().await });

    let attacker = attacker().await;
    let mut open = Vec::new();
    for nonsense in [
        &b""[..],
        b"\xff\xff",
        b"\x00\x02{}",
        b"\x00\x05hello",
        b"\x00\x09",
    ] {
        let connection = reach(&attacker, &code).await;
        let (mut send, receive) = connection.open_bi().await.unwrap();
        // One byte at least, or the other side doesn't learn of the stream.
        send.write_all(nonsense).await.unwrap();
        open.push((connection, send, receive));
    }
    // They are all still connected.
    let code = code.to_string();
    let paired = timeout(Duration::from_secs(5), use_code(&phone, &code)).await;
    paired.expect("the phone had to wait").unwrap();
    assert_eq!(laptops_side.await.unwrap().unwrap().id, phone.me.id());
}

#[tokio::test]
async fn a_device_does_not_pair_with_itself() {
    let laptop = device("laptop", 1);
    let offer = offer(&laptop).await;
    let answer = use_code(&laptop, &offer.code().to_string()).await;
    assert!(matches!(answer, Err(PairingError::OwnCode)), "{answer:?}");
}

/// Whoever is left learns it at once, and isn't paired.
async fn learns_that_the_other_left(waiting: impl Future<Output = Result<Met, PairingError>>) {
    let answer = timeout(Duration::from_secs(3), waiting).await;
    let answer = answer.unwrap();
    assert!(matches!(answer, Err(PairingError::Lost)), "{answer:?}");
}

#[tokio::test]
async fn nothing_is_paired_if_the_guest_leaves() {
    let laptop = device("laptop", 1);
    for has_seen_the_answer in [false, true] {
        let offer = offer(&laptop).await;
        let code = offer.code().clone();
        let phone = device("phone", 1);
        let phones_side = async {
            let host = join(&phone.me, &code, HERE).await.unwrap();
            if has_seen_the_answer {
                host.agreed().await.unwrap();
            }
        };
        let laptops_side = async {
            let guest = offer.guest().await.unwrap();
            learns_that_the_other_left(guest.allow()).await;
        };
        tokio::join!(phones_side, laptops_side);
    }
}

#[tokio::test]
async fn nothing_is_paired_if_the_host_leaves() {
    let (laptop, phone) = (device("laptop", 1), device("phone", 1));
    let offer = offer(&laptop).await;
    let code = offer.code().clone();
    let laptops_side = tokio::spawn(async { offer.guest().await.unwrap().allow().await });
    let host = join(&phone.me, &code, HERE).await.unwrap();
    let invitation = host.agreed().await.unwrap();
    // As the dashboard does when its user stops the pairing.
    laptops_side.abort();
    assert!(laptops_side.await.unwrap_err().is_cancelled());
    learns_that_the_other_left(invitation.allow()).await;
}

/// Nobody can get in between on a cable, so no code and no number is needed there.
#[tokio::test]
async fn devices_on_a_cable_introduce_themselves() {
    let (laptop, board) = (device("laptop", 8701), device("board", 8702));
    let introduction = Introduction::of(&board.me, HERE).await.unwrap();
    let on_the_cable = serde_json::to_string(&introduction).unwrap();
    let arrived: Introduction = serde_json::from_str(&on_the_cable).unwrap();
    let met = arrived.meet(&laptop.me, HERE).unwrap();
    let expected = Met {
        id: board.me.id(),
        name: "board".parse().unwrap(),
        addresses: vec!["127.0.0.1:8702".parse().unwrap()],
    };
    assert_eq!(met, expected);
    // The cable may lead back to the same device.
    let error = introduction.meet(&board.me, HERE).unwrap_err();
    assert!(matches!(error, PairingError::Itself), "{error:?}");
}

#[tokio::test]
async fn an_introduction_can_not_send_a_device_just_anywhere() {
    let laptop = device("laptop", 8701);
    let introduction = |addresses: &[&str]| {
        let id = SecretKey::from([7; 32]).public();
        let place = json!({"port": 8702, "addresses": addresses});
        json!({"id": id, "name": "board", "place": place})
    };
    let meet = |told: Value| {
        let introduction: Introduction = serde_json::from_value(told).unwrap();
        introduction.meet(&laptop.me, Networks::All).unwrap()
    };
    // Itself, everyone, and nobody.
    let odd = ["127.0.0.1", "224.0.0.1", "0.0.0.0", "192.168.1.5", "::1"];
    let expected: SocketAddr = "192.168.1.5:8702".parse().unwrap();
    assert_eq!(meet(introduction(&odd)).addresses, [expected]);
    let many: Vec<String> = (1..=50).map(|last| format!("10.0.0.{last}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    assert_eq!(meet(introduction(&many)).addresses.len(), 8);

    let mut more = introduction(&["192.168.1.5"]);
    more["manages"] = json!(true);
    assert!(serde_json::from_value::<Introduction>(more).is_err());
}
