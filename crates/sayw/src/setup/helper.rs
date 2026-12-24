//! Android's tool talks to a board through a helper in the background. Usually everyone with
//! an account on this device can reach that, and could also pretend to be it.

use std::{
    env,
    ffi::OsString,
    io::{self, Read, Write},
    net::{Ipv4Addr, TcpStream},
    os::unix::net::UnixStream,
    path::Path,
    process::{Child, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use sayw_core::same_user::is_same_user;

/// How long the helper may take to start, or to say that it is there.
const PATIENCE: Duration = Duration::from_secs(10);

/// A helper that belongs to this user.
pub struct Helper {
    /// Where it listens, in the words of the tool.
    address: OsString,
    /// `None` if the user has one already. Only one at a time can have the board.
    own: Option<Child>,
}

impl Helper {
    /// Finds the user's helper, or starts one that listens in this folder.
    pub fn new(folder: &Path) -> io::Result<Self> {
        let port = env::var("ANDROID_ADB_SERVER_PORT").ok();
        let port = port.and_then(|port| port.parse().ok()).unwrap_or(5037);
        if is_ours(port).unwrap_or_default() {
            return Ok(Self {
                address: format!("tcp:127.0.0.1:{port}").into(),
                own: None,
            });
        }
        let socket = folder.join("adb");
        let mut address = OsString::from("localfilesystem:");
        address.push(&socket);
        let mut helper = Self { address, own: None };
        // It stays in the foreground, so Ctrl+C ends it as well.
        let mut start = helper.tool();
        start.args(["server", "nodaemon"]).env("ADB_MDNS", "0");
        let start = start.stdin(Stdio::null()).stdout(Stdio::null());
        let mut own = start.stderr(Stdio::null()).spawn()?;
        let started = Instant::now();
        let mut has_ended = false;
        while !has_ended && UnixStream::connect(&socket).is_err() {
            has_ended = own.try_wait()?.is_some() || started.elapsed() > PATIENCE;
            thread::sleep(Duration::from_millis(50));
        }
        helper.own = Some(own);
        if has_ended {
            return Err(io::Error::other("adb didn't start"));
        }
        Ok(helper)
    }

    /// The tool, told to use this helper and no other.
    pub fn tool(&self) -> Command {
        let mut adb = Command::new("adb");
        adb.arg("-L").arg(&self.address);
        adb
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let mut end = self.tool();
        if let Some(own) = &mut self.own {
            // That lets it finish what it is sending.
            end.arg("kill-server").output().ok();
            own.kill().ok();
            own.wait().ok();
        }
    }
}

/// Whether a helper listens at this port, and is a program of this user.
fn is_ours(port: u16) -> io::Result<bool> {
    let mut helper = TcpStream::connect((Ipv4Addr::LOCALHOST, port))?;
    helper.set_read_timeout(Some(PATIENCE))?;
    // The kernel knows whose it is once it has taken the connection. An answer shows that.
    helper.write_all(b"000chost:version")?;
    let mut answer = [0; 4];
    helper.read_exact(&mut answer)?;
    Ok(&answer == b"OKAY" && is_same_user(helper.peer_addr()?, helper.local_addr()?))
}
