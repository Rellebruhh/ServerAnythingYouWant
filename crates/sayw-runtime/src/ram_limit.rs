//! Lets a program hold itself to a limit on RAM. That is for systems where nobody else does
//! that, such as Android.

use std::{fs, hint::black_box, io};

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};

/// Enough to try out a limit. Nothing is ever stored there.
const TRIAL_BYTES: u64 = 256 << 20;

/// Makes sure that this program and its threads never have more RAM of their own than this,
/// whatever they do. They can't undo it.
///
/// What the kernel keeps for their connections comes on top, and so do files that they read.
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
    let status = fs::read_to_string(format!("/proc/{process}/status")).ok()?;
    // Before Linux 4.5, there was only the number that includes files.
    let present = read_line(&status, "RssAnon").or_else(|| read_line(&status, "VmRSS"));
    present?.checked_add(read_line(&status, "VmSwap")?)
}

/// `most` says up to which limit this program could go again on its own.
fn hold_to(bytes: u64, most: impl Fn(Resource) -> Option<u64>) -> io::Result<()> {
    let limit = |kind, bytes| {
        let maximum = most(kind).map(|most| most.max(bytes));
        let current = Some(bytes);
        setrlimit(kind, Rlimit { current, maximum })
    };
    if !is_available(bytes) {
        return Err(io::Error::other("there isn't enough RAM"));
    }
    // Everything that a program can write to counts since Linux 4.7.
    limit(Resource::Data, bytes)?;
    if !is_available(bytes) {
        return Ok(());
    }
    // Before that, only everything that it can reach at all could be limited. The files among
    // that don't take up RAM of their own.
    let status = fs::read_to_string("/proc/self/status")?;
    let [all, own] = ["VmSize", "VmData"].map(|line| read_line(&status, line));
    let files = all.zip(own).and_then(|(all, own)| all.checked_sub(own));
    let most = files.and_then(|files| files.checked_add(bytes));
    // It could already have reserved more, and use that later.
    let most = most.filter(|_| own.is_some_and(|own| own < bytes));
    limit(Resource::As, most.ok_or(io::ErrorKind::Unsupported)?)?;
    if is_available(bytes) {
        return Err(io::ErrorKind::Unsupported.into());
    }
    Ok(())
}

/// Whether this program could get that much RAM in addition to what it has.
fn is_available(bytes: u64) -> bool {
    let mut reserved = Vec::<u8>::new();
    let bytes = usize::try_from(bytes);
    let result = bytes.is_ok_and(|bytes| reserved.try_reserve_exact(bytes).is_ok());
    // Otherwise the compiler could leave out what seems to have no use.
    black_box(&reserved);
    result
}

/// Reads a line such as `VmData:     1234 kB` as bytes.
fn read_line(status: &str, name: &str) -> Option<u64> {
    let mut lines = status.lines();
    let value = lines.find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))?;
    let kib = value.trim().strip_suffix(" kB")?.parse::<u64>().ok()?;
    kib.checked_mul(1024)
}
