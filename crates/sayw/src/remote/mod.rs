//! Lets one device manage the servers of another one. The link between them passes on only
//! what a device says that may do this.

mod carry_out;
mod give;

use std::os::unix::net::UnixStream;

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use sayw_runtime::{
    server::{PublicAddress, ServerName},
    tailscale::Task,
    upload::SitePath,
};
use serde::{Deserialize, Serialize};

pub use self::{
    carry_out::{Ending, obey, run, take_orders},
    give::{Remote, UpdateOf},
};
use crate::{
    manager::{Changes, Files, Step, WantedApp},
    publish::Exposed,
    servers::{Hint, Removed, Row, Started, Updated},
};

/// What a device can ask of one that it manages. Nothing else can be asked for: no other
/// program, no folder of that device, and no change to who may do what.
#[derive(Debug, Serialize, Deserialize)]
pub enum Order {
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
        app: WantedApp,
        ram_bytes: Option<u64>,
    },
    /// Replace the files of this website. The new ones follow once they are asked for.
    Update { name: ServerName, size: Size },
    /// Give this app the newest version of its image, and these changes.
    UpdateApp { name: ServerName, changes: Changes },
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
        /// Whether the user has agreed that its files are deleted too.
        may_delete: bool,
    },
    /// Let everyone on the internet open this server.
    Publish {
        name: ServerName,
        /// Whether the user has read what that means, and agreed.
        is_confirmed: bool,
    },
    /// Make this server private again.
    Unpublish { name: ServerName },
}

/// How much belongs to a website.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    files: u32,
    bytes: u64,
}

/// Comes before the contents of each file.
#[derive(Debug, Serialize, Deserialize)]
struct FileHeader {
    path: SitePath,
    bytes: u64,
}

/// What the user's device says once its user knows that a server is public.
#[derive(Debug, Serialize, Deserialize)]
struct Known;

/// What the other device says. The last four kinds are the last thing that it says.
#[derive(Debug, Serialize, Deserialize)]
enum Reply {
    /// Send the files now.
    SendFiles,
    /// This is what it does next.
    Step(Step),
    /// One of its servers.
    Row(Row),
    /// The user has to do this before it can go on.
    Task(Task),
    /// Everyone can open the server there now. It becomes private again unless the answer
    /// is [`Known`].
    IsPublic(PublicAddress),
    /// It has worked.
    Done(Done),
    /// This would delete these files, so the user has to agree first.
    HoldsFiles(Files),
    /// Everyone could open this, so the user has to agree first.
    IsPrivate(Exposed),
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
    /// The server is updated.
    Updated(Updated),
    /// The server is gone.
    Removed(Removed),
    /// The server is private.
    Private {
        /// Whether it was public until now.
        was_public: bool,
    },
}

/// Whether the other device has said something, or has gone.
fn has_news(device: &UnixStream) -> bool {
    let mut news = [PollFd::new(device, PollFlags::IN)];
    let now = Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    poll(&mut news, Some(&now)) != Ok(0)
}
