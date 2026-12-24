//! Lets one device manage the servers of another one. The link between them passes on only
//! what a device says that may do this.

mod carry_out;
mod give;

use std::num::NonZero;

use sayw_runtime::{
    server::{ImageName, ServerName},
    upload::SitePath,
};
use serde::{Deserialize, Serialize};

pub use self::{
    carry_out::run,
    give::{Remote, UpdateOf},
};
use crate::{
    manager::Step,
    servers::{Hint, Removed, Row, Started},
};

/// What a device can ask of one that it manages. Nothing else can be asked for: no other
/// program, no folder of that device, and no change to who may do what.
#[derive(Debug, Serialize, Deserialize)]
enum Order {
    /// What can you host?
    Scan {
        /// As JSON instead of words.
        json: bool,
    },
    /// Which servers do you have?
    List,
    /// Run this website. Its files follow once they are asked for.
    RunSite {
        name: ServerName,
        ram_bytes: Option<u64>,
        size: Size,
    },
    /// Run this app.
    RunApp {
        name: ServerName,
        image: ImageName,
        app_port: Option<NonZero<u16>>,
        ram_bytes: Option<u64>,
    },
    /// Replace the files of this website. The new ones follow once they are asked for.
    Update { name: ServerName, size: Size },
    /// Start this server again.
    Start {
        name: ServerName,
        ram_bytes: Option<u64>,
    },
    /// Stop this server.
    Stop { name: ServerName },
    /// Forget this server.
    Remove {
        name: ServerName,
        /// Whether the user has agreed that its uploaded files are deleted too.
        may_delete: bool,
    },
}

/// How much belongs to a website.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct Size {
    files: u32,
    bytes: u64,
}

/// Comes before the contents of each file.
#[derive(Debug, Serialize, Deserialize)]
struct FileHeader {
    path: SitePath,
    bytes: u64,
}

/// What the other device says. The last three kinds are the last thing that it says.
#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    /// Send the files now.
    SendFiles,
    /// This is what it does next.
    Step(Step),
    /// One of its servers.
    Row(Row),
    /// It has worked.
    Done(Done),
    /// This would delete files, so the user has to agree first.
    HoldsFiles,
    /// It hasn't worked, and this is why.
    Problem { text: String, hint: Option<Hint> },
}

/// What has worked.
#[derive(Debug, Serialize, Deserialize)]
enum Done {
    /// There were no details to tell.
    Ok,
    /// The result in words.
    Text(String),
    /// The server is running now.
    Started(Started),
    /// The website has its new files. There is more to tell if it is running.
    Updated(Option<Started>),
    /// The server is gone.
    Removed(Removed),
}
