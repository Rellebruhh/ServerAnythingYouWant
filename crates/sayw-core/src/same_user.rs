//! Whose program is at the other end of a connection inside this device. Everyone with
//! an account on a device can reach `127.0.0.1`.

use std::{
    fs,
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
};

use rustix::process::getuid;

/// Asks the kernel whether a program of the same user is at the other end of a connection.
/// It knows that only once the program has accepted it. Before, it names the administrator.
#[must_use]
pub fn is_same_user(other: SocketAddr, this: SocketAddr) -> bool {
    let (SocketAddr::V4(other), SocketAddr::V4(this)) = (other, this) else {
        return false;
    };
    // Some browsers use IPv6 for everything, and are then listed only there.
    ["/proc/net/tcp", "/proc/net/tcp6"]
        .iter()
        .filter_map(|table| fs::read_to_string(table).ok())
        .find_map(|table| owner(&table, other, this))
        .is_some_and(|user| user == getuid().as_raw())
}

/// The user who owns the other end, from the kernel's list of connections.
fn owner(table: &str, other: SocketAddrV4, this: SocketAddrV4) -> Option<u32> {
    let matches = |column: &str, address: SocketAddrV4| {
        let ip = number(*address.ip());
        let port = address.port();
        column == format!("{ip}:{port:04X}")
            || column == format!("0000000000000000{IPV4_IN_IPV6:08X}{ip}:{port:04X}")
    };
    table.lines().find_map(|line| {
        let mut columns = line.split_whitespace().skip(1);
        let is_other = matches(columns.next()?, other) && matches(columns.next()?, this);
        is_other.then(|| columns.nth(4)?.parse().ok())?
    })
}

/// How the kernel marks an IPv4 address in the IPv6 list.
const IPV4_IN_IPV6: u32 = u32::from_ne_bytes([0, 0, 0xFF, 0xFF]);

fn number(ip: Ipv4Addr) -> String {
    format!("{:08X}", u32::from_ne_bytes(ip.octets()))
}

#[cfg(all(test, target_endian = "little"))]
mod tests {
    use super::*;

    // The first line is the server, then its own end, then the client's end.
    const TABLE: &str = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:2008 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 1 1
   1: 0100007F:2008 0100007F:D431 01 00000000:00000000 00:00000000 00000000     0        0 2 1
   2: 0100007F:D431 0100007F:2008 01 00000000:00000000 00:00000000 00000000  1001        0 3 1
";
    const TABLE_6: &str = "\
   0: 0000000000000000FFFF00000100007F:D431 0000000000000000FFFF00000100007F:2008 01 \
00000000:00000000 00:00000000 00000000  1002        0 3 1
";

    fn at(port: u16) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)
    }

    #[test]
    fn finds_the_user_at_the_other_end() {
        assert_eq!(owner(TABLE, at(0xD431), at(0x2008)), Some(1001));
        assert_eq!(owner(TABLE_6, at(0xD431), at(0x2008)), Some(1002));
    }

    #[test]
    fn unknown_connections_belong_to_nobody() {
        assert_eq!(owner(TABLE, at(0xD432), at(0x2008)), None);
        assert_eq!(owner(TABLE, at(0xD431), at(0x2009)), None);
        assert_eq!(owner("", at(0xD431), at(0x2008)), None);
        assert_eq!(owner("0: 0100007F:D431", at(0xD431), at(0x2008)), None);
    }
}
