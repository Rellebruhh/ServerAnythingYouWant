//! In a file of its own, because it runs itself again to see what happens at a limit.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::arithmetic_side_effects,
    reason = "a panic is a failed test"
)]

use std::{
    env, fs,
    hint::black_box,
    process, thread,
    time::{Duration, Instant},
};

use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use sayw_runtime::{
    children::{Children, Task},
    ram_limit,
    unit::State,
};

const LIMIT: usize = 64 << 20;

/// Runs the first test, given this program, the size of its blocks and a file for its notes.
const RUN_AGAIN: &str =
    r#"BLOCK=$1 NOTES=$2 exec "$0" --exact asks_for_too_much --ignored --nocapture"#;

/// Asks for more and more RAM, and notes how much it has got. It gives up at three times the
/// limit.
#[test]
#[ignore = "the other test runs it"]
fn asks_for_too_much() {
    let variable = |name| env::var(name).expect("the other test runs this one");
    let (block, notes) = (variable("BLOCK").parse().unwrap(), variable("NOTES"));
    // Keeps the system from reporting the end of this program.
    let maximum = getrlimit(Resource::Core).maximum;
    let current = Some(1);
    setrlimit(Resource::Core, Rlimit { current, maximum }).unwrap();

    ram_limit::enforce(LIMIT as u64).unwrap();
    // Whoever breaks in can't undo it.
    for kind in [Resource::Data, Resource::As] {
        let [current, maximum] = [Some(1 << 40); 2];
        setrlimit(kind, Rlimit { current, maximum }).ok();
    }
    // Threads need RAM as well. There is enough for one more.
    thread::spawn(|| ()).join().unwrap();

    let mut blocks = Vec::with_capacity(3 * LIMIT / block);
    let notes_every = (1_usize << 20).div_ceil(block);
    while blocks.len() < blocks.capacity() {
        // RAM is only used once there is something in it. The compiler could leave that out.
        blocks.push(black_box(vec![1_u8; block]));
        if blocks.len() % notes_every == 0 {
            fs::write(&notes, (blocks.len() * block).to_string()).unwrap();
        }
    }
}

#[test]
fn a_program_can_hold_itself_to_a_limit() {
    let used = || usize::try_from(ram_limit::used_by(process::id()).unwrap()).unwrap();
    let limits = || [Resource::Data, Resource::As].map(getrlimit);
    let before = limits();
    assert!(ram_limit::is_possible());
    assert_eq!(limits(), before, "trying that out changes nothing");

    let before = used();
    let block = black_box(vec![1_u8; 3 * LIMIT]);
    let more = used() - before;
    let expected = block.len() - LIMIT / 8..block.len() + LIMIT / 8;
    assert!(expected.contains(&more), "{more} bytes");
    drop(block);

    let folder = tempfile::tempdir().unwrap();
    let children = Children::default();
    // Systems keep small, medium and large blocks in different places.
    for block in [2_000, 200_000, 8_000_000] {
        let (log, notes) = (folder.path().join("log"), folder.path().join("notes"));
        let program = env::current_exe().unwrap();
        let options = ["-c", RUN_AGAIN].map(Into::into);
        let task = Task {
            program: "sh".into(),
            arguments: [
                &options[..],
                &[
                    program.into(),
                    block.to_string().into(),
                    notes.clone().into(),
                ],
            ]
            .concat(),
            log: log.clone(),
            door: None,
        };
        children.start("test", task).unwrap();
        let started = Instant::now();
        while children.status("test").state == State::Running {
            assert!(started.elapsed().as_secs() < 60, "it doesn't end");
            thread::sleep(Duration::from_millis(20));
        }
        let state = children.status("test").state;
        let log = fs::read_to_string(log).unwrap();
        assert_eq!(state, State::RanOutOfRam, "blocks of {block} bytes: {log}");
        let most: usize = fs::read_to_string(notes).unwrap().parse().unwrap();
        // The last one may go over it.
        let expected = LIMIT / 2..LIMIT + block;
        assert!(
            expected.contains(&most),
            "{most} in blocks of {block} bytes"
        );
    }
}
