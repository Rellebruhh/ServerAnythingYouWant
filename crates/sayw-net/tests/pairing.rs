//! Pairs real devices over real connections, all on this computer, and attacks them.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::{
    net::SocketAddr,
    time::{Duration, Instant},
};

use iroh::{
    Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr,
    endpoint::{Connection, presets},
};
use sayw_net::{
    code::{PairingCode, Secret},
    identity::{Identity, ThisDevice},
    network::Networks,
    pairing::{LIFETIME, Met, Offer, PairingError, join},
};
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

/// Uses the code as the user would, as text.
async fn use_code(device: &TestDevice, code: &str) -> Result<Met, PairingError> {
    join(&device.me, &code.parse().unwrap(), HERE, |_| ()).await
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

    let mut shown_on_phone = None;
    let code = code.parse().unwrap();
    let phones_side = join(&phone.me, &code, HERE, |number| {
        shown_on_phone = Some(number);
    });
    let laptops_side = async {
        let guest = offer.guest().await.unwrap();
        assert_eq!(guest.name().as_str(), "phone");
        let number = guest.number();
        (guest.allow().await, number)
    };
    let (on_phone, (on_laptop, shown_on_laptop)) = tokio::join!(phones_side, laptops_side);
    let (on_phone, on_laptop) = (on_phone.unwrap(), on_laptop.unwrap());
    assert_eq!(shown_on_phone, Some(shown_on_laptop));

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

#[tokio::test]
async fn nothing_is_paired_if_the_other_device_leaves_before_the_answer() {
    let laptop = device("laptop", 1);
    let offer = offer(&laptop).await;
    let code = offer.code().clone();
    let phone = device("phone", 1);
    let phones_side = tokio::spawn(async move { use_code(&phone, &code.to_string()).await });
    let guest = offer.guest().await.unwrap();
    phones_side.abort();
    assert!(phones_side.await.unwrap_err().is_cancelled());
    let answer = timeout(Duration::from_secs(20), guest.allow())
        .await
        .unwrap();
    assert!(matches!(answer, Err(PairingError::Lost)), "{answer:?}");
}
