//! Lets a program hold itself to a limit on RAM. That is for systems where nobody else does
//! that, such as Android.

use std::{fs, io, thread};

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// Enough to try out a limit. Nothing is ever stored there.
const TRIAL_BYTES: u64 = 256 << 20;

const UNSUPPORTED: &str = "this system can't limit the RAM of a program";

/// Makes sure that this program and its threads don't get much more RAM of their own than
/// this. They can't undo it.
///
/// The last block may go over it: Android reserves addresses first and makes them usable later,
/// and the kernel only stops that once the program has more than its limit. What the kernel
/// keeps for connections comes on top, and so do files that the program reads. So this is
/// enough for a program that asks for RAM in small steps, like the ones here do. It wouldn't
/// stop one that looks for ways around it.
///
/// # Errors
///
/// Returns an error if the kernel can't enforce it, or if there isn't enough RAM.
pub fn enforce(bytes: u64) -> io::Result<()> {
    hold_to(bytes, |_| Some(bytes))
}

/// Whether the kernel can enforce such limits. Must be called before there are other threads,
/// because they couldn't get any RAM for a moment.
#[must_use]
pub fn is_possible() -> bool {
    let before = [Resource::Data, Resource::As].map(|kind| (kind, getrlimit(kind)));
    // Only a program that keeps its right to more can go back.
    let result = hold_to(TRIAL_BYTES, |kind| getrlimit(kind).maximum);
    for (kind, limit) in before {
        setrlimit(kind, limit).ok();
    }
    result.is_ok()
}

/// How much RAM a program uses for itself, also if it has been moved to compressed RAM.
#[must_use]
pub fn used_by(process: u32) -> Option<u64> {
    used(&fs::read_to_string(format!("/proc/{process}/status")).ok()?)
}

/// The same, given what the kernel says about the program.
fn used(status: &str) -> Option<u64> {
    // Before Linux 4.5, there was only the number that includes files.
    let present = read_line(status, "RssAnon").or_else(|| read_line(status, "VmRSS"));
    present?.checked_add(read_line(status, "VmSwap")?)
}

/// `most` says up to which limit this program could go again on its own.
fn hold_to(bytes: u64, most: impl Fn(Resource) -> Option<u64>) -> io::Result<()> {
    let limit = |kind, bytes| {
        let maximum = most(kind).map(|most| most.max(bytes));
        let current = Some(bytes);
        setrlimit(kind, Rlimit { current, maximum })
    };
    if !can_get(bytes) {
        return Err(io::Error::other("there isn't enough RAM"));
    }
    // Everything that a program can write to counts since Linux 4.7. This one has something
    // already, so as much as the limit is too much from now on.
    limit(Resource::Data, bytes)?;
    if !can_get(bytes) {
        return Ok(());
    }
    // Before that, only the addresses that a program has reserved could be limited. It could
    // have reserved so many already that this doesn't help.
    let unsupported = || io::Error::new(io::ErrorKind::Unsupported, UNSUPPORTED);
    let maps = fs::read_to_string("/proc/self/maps")?;
    let (all, own) = reserved(&maps).ok_or_else(unsupported)?;
    let left = bytes.checked_sub(own).ok_or_else(unsupported)?;
    limit(Resource::As, all.saturating_add(left))?;
    if can_get(bytes) {
        Err(unsupported())
    } else {
        Ok(())
    }
}

/// How many addresses a program has reserved, and how many of them it can fill with something
/// of its own. `maps` is the kernel's list of them.
fn reserved(maps: &str) -> Option<(u64, u64)> {
    let mut sums = (0_u64, 0_u64);
    for line in maps.lines() {
        // Such as `7f5c1000-7f5c3000 rw-p 00000000 00:00 0    [stack]`.
        let mut parts = line.split_whitespace();
        let (range, rights) = (parts.next()?, parts.next()?);
        let is_file = parts.nth(2)? != "0";
        let (start, end) = range.split_once('-')?;
        let [start, end] = [start, end].map(|address| u64::from_str_radix(address, 16).ok());
        let bytes = end?.checked_sub(start?)?;
        sums.0 = sums.0.checked_add(bytes)?;
        let is_private = rights.ends_with('p');
        // Android reserves 2 GB for a table about code, and hardly puts anything there.
        let is_table = line.ends_with("[anon:cfi shadow]");
        if is_private && (rights.contains('w') || !is_file) && !is_table {
            sums.1 = sums.1.checked_add(bytes)?;
        }
    }
    Some(sums)
}

/// Whether this program could get that much more RAM. It tries that with the stack of a thread,
/// which the kernel allows as a whole or not at all, and gets back at once. For a block of
/// memory, Android ends the program if it isn't allowed, or keeps it for later if it is.
fn can_get(bytes: u64) -> bool {
    let Ok(bytes) = bytes.try_into() else {
        return false;
    };
    let thread = thread::Builder::new().stack_size(bytes).spawn(|| ());
    thread.is_ok_and(|thread| thread.join().is_ok())
}

/// Reads a line such as `VmData:     1234 kB` as bytes.
fn read_line(status: &str, name: &str) -> Option<u64> {
    let mut lines = status.lines();
    let value = lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
    let kib = value.trim().strip_suffix(" kB")?.parse::<u64>().ok()?;
    kib.checked_mul(1024)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAPS: &str = "\
5581a000-5581c000 r--p 00000000 fc:01 17302025                   /usr/bin/sayw
5581c000-5581f000 rw-p 00002000 fc:01 17302025                   /usr/bin/sayw
5581f000-55820000 rw-p 00000000 00:00 0                          [heap]
70000000-f0000000 ---p 00000000 00:00 0                          [anon:cfi shadow]
f0000000-f0001000 r--p 00000000 00:00 0                          [anon:cfi shadow]
f0010000-f0030000 ---p 00000000 00:00 0                          [anon:scudo:primary_reserve]
f0030000-f0031000 rw-p 00000000 00:00 0
f0040000-f0050000 rw-s 00000000 00:05 1040                       /memfd:shared (deleted)
f0050000-f0060000 r-xp 00000000 fc:01 393449                     /system/lib64/a b.so
";

    #[test]
    fn everything_counts_that_a_program_could_fill() {
        let pages = |(all, own): (u64, u64)| (all >> 12, own >> 12);
        let table = (0x8000_0000 >> 12) + 1;
        let sums = reserved(MAPS).map(pages);
        assert_eq!(
            sums,
            Some((table + 2 + 3 + 1 + 32 + 1 + 16 + 16, 3 + 1 + 32 + 1))
        );
        assert_eq!(reserved(""), Some((0, 0)));
        for nonsense in [
            "\n",
            "x-y rw-p 0 0 0",
            "2000-1000 rw-p 0 0 0",
            "1000-2000 rw-p",
        ] {
            assert_eq!(reserved(nonsense), None, "{nonsense:?}");
        }
    }

    #[test]
    fn compressed_ram_is_in_use_too() {
        let new = "Name:\tsayw\nVmRSS:\t   9000 kB\nRssAnon:\t   2000 kB\nVmSwap:\t    500 kB\n";
        assert_eq!(used(new), Some(2500 << 10));
        let old = "VmRSS:\t   9000 kB\nVmSwap:\t       0 kB\n";
        assert_eq!(used(old), Some(9000 << 10));
        assert_eq!(used("Name:\tkthreadd\n"), None);
    }

    #[test]
    fn the_real_list_makes_sense() {
        let read = |file| fs::read_to_string(format!("/proc/self/{file}")).unwrap();
        let (all, own) = reserved(&read("maps")).unwrap();
        let expected = read_line(&read("status"), "VmSize").unwrap();
        // Other tests get more, or give something back.
        assert!(
            all.abs_diff(expected) < 1 << 30,
            "{all} instead of {expected}"
        );
        assert!(own > 0 && own < all, "{own} of {all}");
    }
}
