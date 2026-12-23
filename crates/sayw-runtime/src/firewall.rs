//! Keeps apps away from the home network.
//!
//! The rules live inside the container's own network and are loaded before the
//! app starts. The app has no right to change them.

use std::{
    ffi::OsString,
    fs,
    io::{self, Write},
    net::Ipv4Addr,
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    process::{Command, Output, Stdio},
};

use rustix::{
    io::Errno,
    net::{
        AddressFamily, RecvFlags, SocketFlags, SocketType, bind, netlink::SocketAddrNetlink, recv,
        socket_with,
    },
};

/// The address where Podman answers name lookups for a container.
pub const DNS_ADDRESS: Ipv4Addr = Ipv4Addr::new(169, 254, 1, 1);

/// Address ranges that are never on the public internet. They include home
/// networks, this device, and private networks such as Tailscale (100.64.0.0/10).
const PRIVATE_NETWORKS: [&str; 12] = [
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.88.99.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "224.0.0.0/4",
    "240.0.0.0/4",
];

/// The networks this device is attached to, read from `/proc/net/route`.
///
/// Most are private ranges already, but some homes, schools and offices use
/// public addresses on their local network.
#[must_use]
pub fn local_networks(route_table: &str) -> Vec<String> {
    let address = |hex: &str| {
        // The kernel prints the address bytes as one number in its own order.
        u32::from_str_radix(hex, 16)
            .ok()
            .map(|number| Ipv4Addr::from(number.to_ne_bytes()))
    };
    let network = |line: &str| {
        let columns: Vec<&str> = line.split_whitespace().collect();
        let [_, destination, gateway, _, _, _, _, mask, ..] = columns.as_slice() else {
            return None;
        };
        let (destination, gateway, mask) =
            (address(destination)?, address(gateway)?, address(mask)?);
        if !gateway.is_unspecified() {
            return Some(format!("{gateway}/32"));
        }
        // Anything larger is the internet itself, behind a VPN or a modem.
        let size = mask.to_bits().leading_ones();
        (size >= 8).then(|| format!("{destination}/{size}"))
    };
    route_table.lines().skip(1).filter_map(network).collect()
}

/// The `nft` rules for one container. They take the place of earlier ones in one step.
#[must_use]
pub fn rules(local_networks: &[String]) -> String {
    let private: Vec<&str> = PRIVATE_NETWORKS
        .into_iter()
        .chain(local_networks.iter().map(String::as_str))
        .collect();
    format!(
        "add table inet sayw
delete table inet sayw
table inet sayw {{
    set private {{
        type ipv4_addr; flags interval; auto-merge;
        elements = {{ {} }}
    }}
    chain output {{
        type filter hook output priority filter; policy drop;
        ct state established,related accept
        oifname lo accept
        ip daddr {DNS_ADDRESS} udp dport 53 accept
        ip daddr {DNS_ADDRESS} tcp dport 53 accept
        ip daddr @private reject with icmp admin-prohibited
        meta nfproto ipv4 accept
    }}
}}
",
        private.join(", ")
    )
}

/// Keeps one app away from the home network, wherever the device goes.
#[derive(Debug)]
pub struct Barrier {
    /// The first process of the app's container.
    process: u32,
    /// Where the kernel says that the device's networks have changed.
    changes: OwnedFd,
    /// The networks of the device that are blocked so far.
    blocked: Vec<String>,
}

impl Barrier {
    /// Cuts a container off from the home network. The container must exist but not
    /// run yet. `process` is its first process.
    ///
    /// # Errors
    ///
    /// Returns an error unless the kernel confirms the rules. The app must not start then.
    pub fn new(process: u32) -> Result<Self, String> {
        // It listens before it looks, so that it misses nothing in between.
        let changes = network_changes().map_err(|error| error.to_string())?;
        let blocked = current_networks()?;
        load(process, &blocked)?;
        Ok(Self {
            process,
            changes,
            blocked,
        })
    }

    /// Also blocks the networks that the device has joined since. To be called whenever
    /// there is something to read.
    ///
    /// # Errors
    ///
    /// Returns an error unless the kernel confirms the rules. The app must stop then.
    pub fn follow(&mut self) -> Result<(), String> {
        // Only that something has changed matters, not what.
        loop {
            match recv(&self.changes, &mut [0_u8; 1], RecvFlags::empty()) {
                Ok(_) | Err(Errno::NOBUFS | Errno::INTR) => {}
                Err(Errno::AGAIN) => break,
                Err(error) => return Err(error.to_string()),
            }
        }
        let mut networks = current_networks()?;
        networks.retain(|network| !self.blocked.contains(network));
        if !networks.is_empty() {
            networks.extend_from_slice(&self.blocked);
            load(self.process, &networks)?;
            self.blocked = networks;
        }
        Ok(())
    }
}

impl AsFd for Barrier {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.changes.as_fd()
    }
}

/// Asks the kernel to say when a route changes. Every network that the device joins
/// comes with one.
fn network_changes() -> rustix::io::Result<OwnedFd> {
    /// `RTMGRP_IPV4_ROUTE`
    const ROUTES: u32 = 0x40;
    let changes = socket_with(
        AddressFamily::NETLINK,
        SocketType::RAW,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )?;
    bind(&changes, &SocketAddrNetlink::new(0, ROUTES))?;
    Ok(changes)
}

fn current_networks() -> Result<Vec<String>, String> {
    let routes = fs::read_to_string("/proc/net/route").map_err(|error| error.to_string())?;
    Ok(local_networks(&routes))
}

fn load(process: u32, local_networks: &[String]) -> Result<(), String> {
    nft(process, &["--file", "-"], &rules(local_networks))?;
    let active = nft(process, &["list", "table", "inet", "sayw"], "")?;
    if is_blocking(&active) {
        Ok(())
    } else {
        Err("the rules didn't take effect".to_owned())
    }
}

/// Runs the firewall tool in the network of a container's process.
fn nft(process: u32, options: &[&str], input: &str) -> Result<String, String> {
    let run = || -> io::Result<Output> {
        // `podman unshare` gives this user rights over their own containers only.
        let mut nft = Command::new("podman")
            .args([
                "unshare",
                "nsenter",
                &format!("--net=/proc/{process}/ns/net"),
            ])
            .args(["--", "nft"])
            .args(options)
            .env("PATH", search_path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        if let Some(mut pipe) = nft.stdin.take() {
            // A tool that has already failed reads nothing. Its status says so.
            pipe.write_all(input.as_bytes()).ok();
        }
        nft.wait_with_output()
    };
    let output = run().map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// Some systems leave the folder of `nft` out of an ordinary user's search path.
fn search_path() -> OsString {
    let mut path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    path.push(":/usr/sbin:/sbin");
    path
}

/// Checks the rules that the kernel reports, not the ones we sent.
fn is_blocking(active: &str) -> bool {
    active.contains("hook output")
        && active.contains("policy drop;")
        && active.contains("ip daddr @private reject")
        && ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16"]
            .iter()
            .all(|network| active.contains(network))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROUTES: &str = "\
Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT
wlo1\t00000000\t0112A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0
eth0\t007100CB\t00000000\t0001\t0\t0\t100\t00FFFFFF\t0\t0\t0
wlo1\t0012A8C0\t00000000\t0001\t0\t0\t600\t00FFFFFF\t0\t0\t0
eth0\t006433C6\t010071CB\t0003\t0\t0\t100\t00FFFFFF\t0\t0\t0
";

    #[test]
    #[cfg(target_endian = "little")]
    fn finds_attached_networks_and_the_router() {
        assert_eq!(
            local_networks(ROUTES),
            [
                "192.168.18.1/32",
                "203.0.113.0/24",
                "192.168.18.0/24",
                "203.113.0.1/32"
            ]
        );
        assert_eq!(local_networks(""), [""; 0]);
        assert_eq!(
            local_networks("header\nbroken line\nx y z 1 2 3 4 5\n"),
            [""; 0]
        );
    }

    #[test]
    #[cfg(target_endian = "little")]
    fn a_vpn_or_modem_does_not_make_the_whole_internet_local() {
        let routes = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n\
                      ppp0 00000000 00000000 0001 0 0 0 00000000 0 0 0\n\
                      wg0 00000000 00000000 0001 0 0 0 00000080 0 0 0\n\
                      wg0 00000080 00000000 0001 0 0 0 00000080 0 0 0\n\
                      eth0 007100CB 00000000 0001 0 0 0 00FFFFFF 0 0 0\n";
        assert_eq!(local_networks(routes), ["203.0.113.0/24"]);
    }

    #[test]
    fn blocks_private_and_attached_networks_and_allows_the_rest() {
        let rules = rules(&["203.0.113.0/24".to_owned()]);
        for network in [
            "10.0.0.0/8",
            "192.168.0.0/16",
            "100.64.0.0/10",
            "203.0.113.0/24",
        ] {
            assert!(rules.contains(network), "{network}: {rules}");
        }
        // Anything not matched is dropped, which covers all of IPv6.
        assert!(rules.contains("policy drop;"));
        let line = |text: &str| rules.lines().position(|line| line.contains(text)).unwrap();
        assert!(line("169.254.1.1 udp dport 53 accept") < line("@private reject"));
        assert!(line("@private reject") < line("meta nfproto ipv4 accept"));
    }

    #[test]
    fn only_rules_that_the_kernel_reports_count() {
        // As printed by nft 1.1.6.
        let active = "table inet sayw {\n\tset private {\n\t\telements = { 10.0.0.0/8, \
                      172.16.0.0/12,\n\t\t\t     192.168.0.0/16 }\n\t}\n\n\tchain output {\n\t\ttype \
                      filter hook output priority filter; policy drop;\n\t\tip daddr @private \
                      reject with icmp admin-prohibited\n\t}\n}";
        assert!(is_blocking(active));
        assert!(!is_blocking(""));
        for part in [
            "policy drop",
            "ip daddr @private reject",
            "192.168.0.0/16",
            "hook output",
        ] {
            assert!(!is_blocking(&active.replace(part, "")), "{part}");
        }
    }
}
