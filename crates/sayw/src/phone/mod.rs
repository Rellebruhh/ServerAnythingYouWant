//! What the app on a phone runs. Android has no systemd, and no other program looks after
//! these ones.

mod app;
mod battery;
mod run;
mod site;

use std::{
    io::{self, Read},
    thread,
};

pub use self::{run::run, site::serve};

/// Enough for a thread that only waits.
const SMALL_STACK_BYTES: usize = 128 << 10;

/// Does something as soon as the program that has started this one ends, even if it was
/// killed. The input of this program ends then.
pub fn when_input_ends(then: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let waiting = thread::Builder::new().stack_size(SMALL_STACK_BYTES);
    waiting.spawn(|| {
        let mut ignored = [0; 64];
        // Nobody says anything there.
        while io::stdin().read(&mut ignored).is_ok_and(|bytes| bytes > 0) {}
        then();
    })?;
    Ok(())
}
