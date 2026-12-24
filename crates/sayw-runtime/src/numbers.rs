//! Chooses the user numbers of containers.
//!
//! Linux lends each account 65536 numbers, so that even "root" in a container is a user with
//! no rights on this device. Podman can choose some of them for each container. But it gives
//! nearly all of them to an app whose image only mentions a user such as `nonroot`, so that no
//! other container can start. And each time that an app gets other ones, a copy of its image
//! stays on the disk. So each app has a small share of its own.

use std::{collections::BTreeSet, iter::once, ops::RangeInclusive};

use crate::host::PORTS;

/// Apps get numbers below this one. Podman gives it to all files of an image that belong to
/// nobody in the container. 0 is the user of this device.
const END: u32 = 65534;

/// The users that most images have.
const USUAL: u32 = 1024;

/// The users that stand for nobody. Many images run as one of them.
const NOBODY: RangeInclusive<u32> = 65532..=65534;

/// How many numbers a share has: for all of the above, and for another user and group.
const SHARE: u32 = USUAL + 3 + 2;

/// Lets Podman choose. It starts with the lowest numbers that no other container has.
#[must_use]
pub fn chosen_by_podman() -> Vec<String> {
    vec!["--userns=auto".to_owned()]
}

/// The options of Podman that give an app its share. `user` is what the image says about the
/// user that it runs as, such as `1000:1000`. There is none if this device already has a lot
/// of servers.
#[must_use]
pub fn share(port: u16, user: &str) -> Option<Vec<String>> {
    // No two servers can run on the same port. The first ones get the highest numbers, because
    // Podman starts with the lowest.
    let servers_before = u32::from(port.checked_sub(PORTS.start)?);
    let end = END.checked_sub(servers_before.checked_mul(SHARE)?)?;
    let first = end.checked_sub(SHARE)?;
    let own = user.splitn(2, ':').filter_map(|number| number.parse().ok());
    let others = NOBODY.chain(own).filter(|number| *number >= USUAL);
    let others: BTreeSet<u32> = others.collect();
    let others = others.into_iter().zip(first.checked_add(USUAL)?..);
    let maps = once(format!("0:{first}:{USUAL}"))
        .chain(others.map(|(inside, outside)| format!("{inside}:{outside}:1")));
    let options = maps.flat_map(|map| [format!("--uidmap={map}"), format!("--gidmap={map}")]);
    Some(options.collect())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    /// Which number of this account each user in the container has. Users and groups have the
    /// same ones.
    fn numbers(port: u16, user: &str) -> Option<BTreeMap<u32, u32>> {
        let options = share(port, user)?;
        let read = |option: &str| {
            let of = |kind: &str| option.strip_prefix(kind).map(str::to_owned);
            let map = of("--uidmap=").or_else(|| of("--gidmap=")).unwrap();
            let [inside, outside, count] = *map
                .split(':')
                .map(|number| number.parse().unwrap())
                .collect::<Vec<u32>>()
            else {
                panic!("{option}");
            };
            let count = usize::try_from(count).unwrap();
            (inside..).zip(outside..).take(count)
        };
        let of = |kind: &str| -> BTreeMap<u32, u32> {
            let options = options.iter().filter(|option| option.starts_with(kind));
            options.flat_map(|option| read(option)).collect()
        };
        assert_eq!(of("--uidmap="), of("--gidmap="));
        Some(of("--uidmap="))
    }

    #[test]
    fn no_two_servers_have_a_number_in_common() {
        let users = "4000000000:4000000001";
        let shares: Vec<_> = PORTS.map_while(|port| numbers(port, users)).collect();
        assert!(shares.len() > 50, "{}", shares.len());
        assert!(
            PORTS
                .skip(shares.len())
                .all(|port| share(port, users).is_none())
        );
        let mut all: Vec<u32> = shares
            .iter()
            .flat_map(|share| share.values().copied())
            .collect();
        all.sort_unstable();
        // 0 is the user of this device, and Podman gives 65534 to files that belong to nobody
        // in the container.
        assert!(all.iter().all(|number| (1..END).contains(number)));
        let count = all.len();
        all.dedup();
        assert_eq!(all.len(), count);
    }

    #[test]
    fn an_app_has_a_number_for_the_user_that_it_runs_as() {
        for (user, wanted) in [
            ("", vec![0]),
            ("root", vec![0]),
            ("999:1023", vec![999, 1023]),
            ("nobody", vec![65534]),
            ("nonroot:nonroot", vec![65532]),
            ("65534", vec![65534]),
            ("10001", vec![10001]),
            ("10001:20000", vec![10001, 20000]),
            ("20000:20000", vec![20000]),
            ("app:20000", vec![20000]),
            ("1000650000", vec![1_000_650_000]),
        ] {
            let numbers = numbers(PORTS.start, user).unwrap();
            for wanted in wanted {
                assert!(numbers.contains_key(&wanted), "{user:?} needs {wanted}");
            }
            // Those that most images have.
            assert!((0..1024).all(|usual| numbers.contains_key(&usual)));
        }
        let unknown = ["app", "app:users", ":", "-1", "1:2:3", "99999999999"];
        let of_root = numbers(PORTS.start, "");
        assert!(
            unknown
                .iter()
                .all(|user| numbers(PORTS.start, user) == of_root)
        );
    }

    #[test]
    fn only_servers_of_this_program_have_a_share() {
        assert!(share(PORTS.start, "").is_some());
        for port in [0, 80, PORTS.start - 1, PORTS.end, u16::MAX] {
            assert_eq!(share(port, ""), None);
        }
    }
}
