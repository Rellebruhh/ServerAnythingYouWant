//! The program that runs one website on a phone.

use std::{path::Path, process};

use sayw_runtime::{
    lockdown, phone,
    server::ServerName,
    site::{self, SiteFolder},
    visitors::Door,
};
use tokio::runtime::Builder;

use super::when_input_ends;
use crate::servers::Answer;

/// Each thread needs RAM, and one that reads files doesn't need much.
const STACK_BYTES: usize = 512 << 10;
const MAX_THREADS: usize = 8;

/// Runs a website in this folder until the app ends or stops it. It never uses more RAM than
/// this. Visitors come in at a file, which is the `door`. The website only ever reads files,
/// because it could otherwise change what the app has saved, such as who may manage the phone.
pub fn serve(name: ServerName, ram_bytes: u64, door: &Path, folder: &Path) -> Answer {
    phone::limit_website(ram_bytes)?;
    when_input_ends(|| process::exit(0))?;
    let folder = SiteFolder::open(folder)?;
    let runtime = Builder::new_current_thread()
        .max_blocking_threads(MAX_THREADS)
        .thread_stack_size(STACK_BYTES)
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let door = Door::open_file(door)?;
        lockdown::give_up_rights()?;
        lockdown::change_no_files()?;
        site::serve(folder, name, door).await?;
        Ok(String::new())
    })
}
