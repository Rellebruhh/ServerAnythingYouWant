//! Runs websites on a phone. It has no systemd, so this program looks after them as its
//! children, and they limit themselves.

use std::{
    ffi::{OsStr, OsString},
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
};

use rustix::process::{Resource, Rlimit, nice, setrlimit};
use sayw_core::files;

use crate::{
    background::LINK_BYTES,
    children::{Children, Task},
    host::HostError,
    ram_limit,
    runner::phone_error,
    server::{Server, Workload},
    site, unit,
};

/// How far back the programs stand behind the apps that somebody uses. The most is 19.
const BACK: i32 = 10;

/// Looks after the programs of the app on a phone.
#[derive(Debug)]
pub struct Phone {
    program: PathBuf,
    /// Programs let others in at files in this folder, which belongs to the app. At a port,
    /// every other app could come in too.
    doors: PathBuf,
    children: Children,
    /// Why no server may run now, if that is so.
    pause: Mutex<Option<String>>,
}

impl Phone {
    /// `program` is this program, which is run again for each server. `doors` is a folder
    /// for the files where they let others in. Whatever an earlier run has left there is
    /// deleted.
    ///
    /// # Errors
    ///
    /// Returns an error if the folder can't be used.
    pub fn open(program: PathBuf, doors: PathBuf) -> io::Result<Self> {
        files::private_folder(&doors)?;
        for left in fs::read_dir(&doors)? {
            fs::remove_file(left?.path())?;
        }
        Ok(Self {
            program,
            doors,
            children: Children::default(),
            pause: Mutex::default(),
        })
    }

    pub(crate) fn children(&self) -> &Children {
        &self.children
    }

    fn lock_pause(&self) -> MutexGuard<'_, Option<String>> {
        self.pause.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why no server may run now, if that is so.
    #[must_use]
    pub fn pause(&self) -> Option<String> {
        self.lock_pause().clone()
    }

    /// Stops all servers for this reason, and lets none start until [`Self::end_pause`]. Paired
    /// devices stay connected.
    ///
    /// # Errors
    ///
    /// Returns an error if the system can't end one of them.
    pub fn begin_pause(&self, reason: &str) -> Result<(), HostError> {
        // From here on, none can start.
        *self.lock_pause() = Some(reason.to_owned());
        let stopped = self.children.stop_all(unit::is_server);
        stopped.map_err(|error| phone_error(&error))
    }

    /// Lets servers start again. It doesn't start them.
    pub fn end_pause(&self) {
        *self.lock_pause() = None;
    }

    /// Stops everything, because the app closes.
    pub fn close(&self) {
        self.begin_pause("the app is closing").ok();
        // Whatever is left ends by itself, because its input does.
        self.children.stop_all(|_| true).ok();
    }

    /// Waits until more programs have started than this, and returns how many it are by now.
    #[must_use]
    pub fn wait_for_start(&self, more_than: u64) -> u64 {
        self.children.wait_for_start(more_than)
    }

    /// Where a server lets visitors in, given its port. Nothing listens at the port itself.
    pub(crate) fn door(&self, port: u16) -> PathBuf {
        door(&self.doors, port)
    }

    /// Where the program that keeps devices connected takes orders.
    #[must_use]
    pub fn control(&self) -> PathBuf {
        control(&self.doors)
    }

    /// Whether that program is running now, and not only about to run again.
    #[must_use]
    pub fn is_link_running(&self) -> bool {
        let is_link = |service: &str| !unit::is_server(service);
        self.children.is_any_running(is_link)
    }

    pub(crate) fn start_server(&self, server: &Server, log: &Path) -> Result<(), HostError> {
        let Workload::Site { folder } = &server.workload else {
            return Err(HostError::OnlyWebsites);
        };
        // Held until the end, so that no server can slip in when a pause begins.
        let pause = self.lock_pause();
        if let Some(reason) = &*pause {
            return Err(HostError::Paused(reason.clone()));
        }
        let door = self.door(server.port);
        let arguments = vec![
            "internal-phone-site".into(),
            format!("--name={}", server.name).into(),
            format!("--ram-bytes={}", server.ram_bytes).into(),
            option("--door", &door),
            "--".into(),
            folder.into(),
        ];
        self.start(&unit::service_name(&server.name), arguments, log, door)
    }

    /// Starts the program that keeps devices connected. `folder` holds everything that is
    /// saved for the user, and `options` are for the program.
    pub(crate) fn start_link(
        &self,
        service: &str,
        options: &[&str],
        folder: &Path,
        log: &Path,
    ) -> Result<(), HostError> {
        let mut arguments = vec!["internal-link".into(), option("--doors", &self.doors)];
        arguments.extend(options.iter().map(OsString::from));
        arguments.extend(["--".into(), folder.into()]);
        self.start(service, arguments, log, self.control())
    }

    fn start(
        &self,
        service: &str,
        arguments: Vec<OsString>,
        log: &Path,
        door: PathBuf,
    ) -> Result<(), HostError> {
        let task = Task {
            program: self.program.clone(),
            arguments,
            log: log.to_path_buf(),
            door: Some(door),
        };
        let started = self.children.start(service, task);
        started.map_err(|error| phone_error(&error))
    }
}

/// An option of a program with a path, which can have any name.
fn option(name: &str, path: &Path) -> OsString {
    [OsStr::new(name), OsStr::new("="), path.as_os_str()]
        .into_iter()
        .collect()
}

/// Where a server on a phone lets visitors in, given its port.
#[must_use]
pub fn door(doors: &Path, port: u16) -> PathBuf {
    doors.join(port.to_string())
}

/// Where the program that keeps devices connected takes orders on a phone.
#[must_use]
pub fn control(doors: &Path) -> PathBuf {
    doors.join("link")
}

/// Holds this program to what a website may use. It can't take that back.
///
/// # Errors
///
/// Returns an error if the phone can't enforce it.
pub fn limit_website(ram_bytes: u64) -> io::Result<()> {
    // The kernel keeps some of it for the visitors.
    limit(ram_bytes.saturating_sub(site::KEPT_BY_KERNEL))
}

/// Holds this program to what keeping devices connected needs. It can't take that back.
///
/// # Errors
///
/// Returns an error if the phone can't enforce it.
pub fn limit_link() -> io::Result<()> {
    limit(LINK_BYTES)
}

fn limit(own_bytes: u64) -> io::Result<()> {
    // It writes only small files, if any. This stops it from filling the phone.
    let largest = Some(1 << 20);
    let file = Rlimit {
        current: largest,
        maximum: largest,
    };
    setrlimit(Resource::Fsize, file)?;
    nice(BACK)?;
    ram_limit::enforce(own_bytes)
}
