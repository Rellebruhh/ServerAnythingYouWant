//! How devices talk to each other: always encrypted, and only directly.

use std::{
    error::Error,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    ops::Range,
    sync::Arc,
};

use iroh::{
    Endpoint, NetReportConfig, RelayMode, TransportAddr,
    endpoint::{
        BindOpts, Connection, LocalTransportAddr, PortmapperConfig, QuicTransportConfig, presets,
    },
};
use rustls::{NamedGroup, crypto::CryptoProvider};

use crate::{code::MAX_ADDRESSES, identity::Identity, pace::Pacing};

/// Where paired devices reach each other. A small range, so that a firewall can be
/// opened for it.
pub const PORTS: Range<u16> = 8700..8800;

/// Which networks a device can be reached on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Networks {
    /// Every network that this device is connected to.
    All,
    /// None, only programs on this device. For tests.
    ThisDeviceOnly,
}

impl Networks {
    /// The addresses to listen on.
    fn listen_on(self) -> &'static [IpAddr] {
        match self {
            Self::All => &[
                IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                IpAddr::V6(Ipv6Addr::UNSPECIFIED),
            ],
            Self::ThisDeviceOnly => &[IpAddr::V4(Ipv4Addr::LOCALHOST)],
        }
    }

    /// How likely it is that another device can use this address, starting from zero.
    /// `None` if it can't.
    fn rank(self, ip: IpAddr) -> Option<u8> {
        if self == Self::ThisDeviceOnly {
            return ip.is_loopback().then_some(0);
        }
        match ip {
            IpAddr::V4(ip) => match ip.octets() {
                _ if ip.is_loopback() || ip.is_link_local() || ip.is_unspecified() => None,
                _ if ip.is_multicast() || ip.is_broadcast() => None,
                [192, 168, ..] => Some(0),
                [10, ..] => Some(1),
                // Often a network between containers on the device itself.
                _ if ip.is_private() => Some(2),
                // Private networks such as Tailscale's.
                [100, 64..=127, ..] => Some(3),
                _ => Some(5),
            },
            IpAddr::V6(ip) => {
                let is_special = ip.is_loopback() || ip.is_unspecified() || ip.is_multicast();
                // A link-local address means something only together with a network card.
                if is_special || ip.is_unicast_link_local() {
                    None
                } else if ip.is_unique_local() {
                    Some(4)
                } else {
                    Some(6)
                }
            }
        }
    }
}

/// The one key exchange that is also safe from quantum computers. Both sides run this
/// program, so nothing older needs to be supported.
fn key_exchange() -> Arc<CryptoProvider> {
    let mut provider = CryptoProvider::clone(&iroh::tls::default_provider());
    provider
        .kx_groups
        .retain(|group| group.name() == NamedGroup::X25519MLKEM768);
    Arc::new(provider)
}

/// Opens this device to connections that use one of these protocols, each with at most
/// this many streams at once.
///
/// Nothing is asked of any server: no relay carries the traffic, no directory lists the
/// device, and the router isn't asked to let anyone in.
pub(crate) async fn open(
    identity: &Identity,
    protocols: &[&[u8]],
    streams: u32,
    networks: Networks,
    port: u16,
) -> Result<Endpoint, Box<dyn Error + Send + Sync>> {
    let limits = QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(streams.into())
        .max_concurrent_uni_streams(0_u32.into())
        // It would show anyone who watches the traffic how far apart the devices are.
        .allow_spin(false)
        .congestion_controller_factory(Arc::new(Pacing::default()))
        .build();
    let mut builder = Endpoint::builder(presets::Empty)
        .crypto_provider(key_exchange())
        .transport_config(limits)
        .secret_key(identity.key())
        .alpns(protocols.iter().map(|name| name.to_vec()).collect())
        .relay_mode(RelayMode::Disabled)
        .clear_address_lookup()
        .portmapper_config(PortmapperConfig::Disabled)
        .net_report_config(NetReportConfig::minimal())
        .clear_ip_transports();
    for ip in networks.listen_on() {
        // Some networks have no IPv6.
        let options = BindOpts::default().set_is_required(ip.is_ipv4());
        builder = builder.bind_addr_with_opts(SocketAddr::new(*ip, port), options)?;
    }
    Ok(builder.bind().await?)
}

/// Opens this device on this port, or on another one from [`PORTS`] if it is taken.
pub(crate) async fn open_somewhere(
    identity: &Identity,
    protocols: &[&[u8]],
    streams: u32,
    networks: Networks,
    port: Option<u16>,
) -> Result<Endpoint, Box<dyn Error + Send + Sync>> {
    let mut problem = "there is no port to try".into();
    for port in port.into_iter().chain(PORTS) {
        match open(identity, protocols, streams, networks, port).await {
            Ok(endpoint) => return Ok(endpoint),
            Err(error) => problem = error,
        }
    }
    Err(problem)
}

/// Where other devices can find this one, the most likely address first.
pub(crate) fn addresses(endpoint: &Endpoint, networks: Networks) -> Vec<SocketAddr> {
    usable(endpoint.addr().ip_addrs().copied(), networks)
}

/// Those that other devices can use, the most likely one first.
pub(crate) fn usable(
    found: impl Iterator<Item = SocketAddr>,
    networks: Networks,
) -> Vec<SocketAddr> {
    let ranked = found.filter_map(|address| Some((networks.rank(address.ip())?, address)));
    let mut ranked: Vec<(u8, SocketAddr)> = ranked.collect();
    ranked.sort_by_key(|(rank, _)| *rank);
    let addresses = ranked.into_iter().map(|(_, address)| address);
    addresses.take(MAX_ADDRESSES).collect()
}

/// The address of this device that a connection uses, if that is known.
pub(crate) fn origin_of(connection: &Connection) -> Option<IpAddr> {
    let paths = connection.paths();
    let path = paths.iter().find(iroh::endpoint::Path::is_selected);
    path.and_then(|path| match path.local_addr() {
        LocalTransportAddr::Ip(ip) => ip.map(|ip| ip.to_canonical()),
        _ => None,
    })
}

/// Where to find a connected device from now on. It is certainly where it is now, and
/// perhaps also where it says it is.
pub(crate) fn addresses_of(
    connection: &Connection,
    networks: Networks,
    told: &[IpAddr],
    port: u16,
) -> Vec<SocketAddr> {
    let paths = connection.paths();
    let path = paths.iter().find(iroh::endpoint::Path::is_selected);
    let seen_at = path.and_then(|path| match path.remote_addr() {
        TransportAddr::Ip(address) => Some(address.ip().to_canonical()),
        _ => None,
    });
    let possible = told.iter().filter(|ip| networks.rank(**ip).is_some());
    let mut addresses: Vec<SocketAddr> = Vec::new();
    for ip in seen_at.iter().chain(possible) {
        let address = SocketAddr::new(*ip, port);
        if !addresses.contains(&address) && addresses.len() < MAX_ADDRESSES {
            addresses.push(address);
        }
    }
    addresses
}

#[cfg(test)]
mod tests {
    use iroh::{EndpointAddr, TransportAddr};

    use super::*;

    const HERE: Networks = Networks::ThisDeviceOnly;
    const TEST: &[u8] = b"sayw/test";

    async fn ours() -> Endpoint {
        let folder = tempfile::tempdir().unwrap();
        let identity = Identity::open(folder.path()).unwrap();
        open(&identity, &[TEST], 1, HERE, 0).await.unwrap()
    }

    /// Accepts every connection, and returns where to find the endpoint.
    fn answer(endpoint: Endpoint) -> EndpointAddr {
        let addresses = endpoint.bound_sockets().into_iter().map(TransportAddr::Ip);
        let address = EndpointAddr::from_parts(endpoint.id(), addresses);
        tokio::spawn(async move {
            while let Some(incoming) = endpoint.accept().await {
                tokio::spawn(async { incoming.await.unwrap().closed().await });
            }
        });
        address
    }

    /// Someone could record encrypted traffic now and read it once quantum computers
    /// can break the older kind of key exchange.
    #[tokio::test]
    async fn a_connection_without_post_quantum_protection_is_refused() {
        let mut older = CryptoProvider::clone(&iroh::tls::default_provider());
        older
            .kx_groups
            .retain(|group| group.name() != NamedGroup::X25519MLKEM768);
        assert!(!older.kx_groups.is_empty());
        let older = Endpoint::builder(presets::Empty)
            .crypto_provider(Arc::new(older))
            .alpns(vec![TEST.to_vec()])
            .relay_mode(RelayMode::Disabled)
            .clear_ip_transports()
            .bind_addr("127.0.0.1:0")
            .unwrap()
            .bind()
            .await
            .unwrap();
        let ours = ours().await;
        let (to_ours, to_older) = (answer(ours.clone()), answer(older.clone()));
        assert!(older.connect(to_ours.clone(), TEST).await.is_err());
        assert!(ours.connect(to_older, TEST).await.is_err());
        // It isn't refused for another reason.
        assert!(self::ours().await.connect(to_ours, TEST).await.is_ok());
    }

    #[test]
    fn only_addresses_that_other_devices_can_use_are_given_out() {
        let at = |text: &str| -> SocketAddr { text.parse().unwrap() };
        let found = [
            "[2001:db8::1]:1",
            "203.0.113.7:1",
            "127.0.0.1:1",
            "[fd00::1]:1",
            "172.17.0.1:1",
            "169.254.3.4:1",
            "100.101.102.103:1",
            "[::1]:1",
            "[fe80::1]:1",
            "10.0.0.2:1",
            "0.0.0.0:1",
            "224.0.0.1:1",
            "192.168.1.5:1",
        ];
        let usable = |networks| usable(found.map(at).into_iter(), networks);
        // Home networks first, then a private network such as Tailscale's.
        let expected = [
            "192.168.1.5:1",
            "10.0.0.2:1",
            "172.17.0.1:1",
            "100.101.102.103:1",
            "[fd00::1]:1",
            "203.0.113.7:1",
            "[2001:db8::1]:1",
        ];
        assert_eq!(usable(Networks::All), expected.map(at));
        assert_eq!(usable(HERE), ["127.0.0.1:1", "[::1]:1"].map(at));
    }

    #[tokio::test]
    async fn a_device_knows_its_own_address() {
        let ours = ours().await;
        assert_eq!(addresses(&ours, HERE), ours.bound_sockets());
        // Never the address of the device itself, which means another one elsewhere.
        assert_eq!(addresses(&ours, Networks::All), []);
    }

    #[test]
    fn no_more_addresses_are_given_out_than_fit_in_a_code() {
        let many = (1..=50).map(|last| SocketAddr::from(([10, 0, 0, last], 1)));
        assert_eq!(usable(many, Networks::All).len(), MAX_ADDRESSES);
    }
}
