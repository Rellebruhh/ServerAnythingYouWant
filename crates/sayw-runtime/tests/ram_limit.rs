//! In a file of its own, because the limit holds for the whole test program.

#![allow(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "a panic is a failed test"
)]

use std::{process, thread};

use rustix::process::{Resource, Rlimit, setrlimit};
use sayw_runtime::ram_limit;

const LIMIT: usize = 64 << 20;

/// Asks for more and more blocks of this size, and gives up at three times the limit.
fn blocks_of(block: usize) -> Vec<Vec<u8>> {
    let mut blocks = Vec::new();
    // Beforehand, so that only the blocks can fail.
    blocks.try_reserve_exact(3 * LIMIT / block).unwrap();
    while blocks.len() < blocks.capacity() {
        let mut next = Vec::new();
        if next.try_reserve_exact(block).is_err() {
            break;
        }
        // RAM is only used once there is something in it.
        next.resize(block, 1);
        blocks.push(next);
    }
    blocks
}

fn most_ram(block: usize) -> usize {
    blocks_of(block).len() * block
}

fn used() -> u64 {
    ram_limit::used_by(process::id()).unwrap()
}

#[test]
fn a_program_can_hold_itself_to_a_limit() {
    // The system gets back large blocks at once, and may leave small ones to the program.
    const BLOCKS: [usize; 3] = [8 << 20, 200_000, 2_000];
    assert!(ram_limit::is_possible());
    // Trying that out changes nothing.
    let before = used();
    let blocks = blocks_of(BLOCKS[0]);
    let more = usize::try_from(used() - before).unwrap();
    let total = blocks.len() * BLOCKS[0];
    assert!(total > 2 * LIMIT);
    let expected = total - LIMIT / 8..total + LIMIT / 8;
    assert!(expected.contains(&more), "{more} instead of {total} bytes");
    drop(blocks);

    ram_limit::enforce(LIMIT.try_into().unwrap()).unwrap();
    // Threads need RAM as well. There is enough for one more.
    thread::spawn(|| ()).join().unwrap();
    let most = most_ram(BLOCKS[0]);
    assert!(most >= LIMIT / 2, "only {most} bytes");
    for block in BLOCKS {
        let most = most_ram(block);
        assert!(most < LIMIT, "{most} bytes in blocks of {block}");
    }

    // Whoever breaks in can't undo it.
    for kind in [Resource::Data, Resource::As] {
        let limit = Rlimit {
            current: Some(1 << 40),
            maximum: Some(1 << 40),
        };
        setrlimit(kind, limit).ok();
    }
    assert!(most_ram(BLOCKS[0]) < LIMIT);
}
