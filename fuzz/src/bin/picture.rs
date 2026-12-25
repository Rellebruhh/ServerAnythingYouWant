//! Whatever a camera sees, looking for a code in it comes to an end, and finds only codes.

#![no_main]

use std::{panic, thread};

use libfuzzer_sys::fuzz_target;
use sayw_net::{code::PairingCode, qr};

/// How many points of the picture show one point of the code, across and down.
const SIZE: usize = 3;

/// The search has a thread of its own, because some pictures are too much for the library.
/// Only that thread may end.
fn expect_that_the_search_fails() {
    let here = thread::current().id();
    let stop = panic::take_hook();
    panic::set_hook(Box::new(move |problem| {
        if thread::current().id() == here {
            stop(problem);
        }
    }));
}

fuzz_target!(init: expect_that_the_search_fails(), |data: &[u8]| {
    // One bit for each point of a code, because random dots never look like one.
    let Some((width, points)) = data.split_first() else {
        return;
    };
    let width = usize::from(*width).max(1);
    let is_dark: Vec<bool> = points
        .iter()
        .flat_map(|byte| (0..8).map(move |bit| byte >> bit & 1 == 1))
        .collect();
    let mut picture = Vec::new();
    for line in is_dark.chunks_exact(width) {
        let dots = line.iter().map(|is_dark| if *is_dark { 30 } else { 220 });
        let line: Vec<u8> = dots.flat_map(|dot| [dot; SIZE]).collect();
        picture.extend(line.repeat(SIZE));
    }
    if let Some(code) = qr::find(&picture, width * SIZE) {
        assert!(code.parse::<PairingCode>().is_ok(), "{code}");
    }
});
