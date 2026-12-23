//! Devices for tests. Each is a settings folder of its own on this computer, and nothing
//! in it can be reached from outside.

#![allow(dead_code, reason = "not every test file needs everything")]

use std::{
    fs,
    io::{Read, Write},
    net::{Ipv4Addr, TcpStream, UdpSocket},
    path::PathBuf,
    process::{Command, Output, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use sayw_runtime::link_service::LinkService;
use tempfile::TempDir;

/// Holds off servers of other tests until it is dropped. The servers of one user never
/// share a port, but tests are different users on the same computer. So one that stops
/// and starts a server could find its port taken.
pub fn no_other_servers() -> MutexGuard<'static, ()> {
    static STARTING_A_SERVER: Mutex<()> = Mutex::new(());
    STARTING_A_SERVER
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// A device that forgets everything at the end of the test.
pub struct Device {
    pub state: TempDir,
    /// The name for its server. It is also the name of a service on this computer.
    pub server: String,
}

impl Device {
    pub fn new(name: &str) -> Self {
        let state = tempfile::tempdir().unwrap();
        let link = state.path().join("sayw/link");
        fs::create_dir_all(&link).unwrap();
        let port = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = port.local_addr().unwrap().port();
        let settings = format!(r#"{{"name": "{name}", "port": {port}}}"#);
        fs::write(link.join("settings.json"), settings).unwrap();
        let server = format!("{name}-{}-{port}", std::process::id());
        Self { state, server }
    }

    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_sayw"));
        command
            .args(args)
            .env("XDG_STATE_HOME", self.state.path())
            .env("SAYW_ONLY_THIS_DEVICE", "1")
            .stdin(Stdio::null());
        command
    }

    /// Runs a command. Returns what it printed, as success or failure.
    pub fn sayw(&self, args: &[&str]) -> Result<String, String> {
        result(self.command(args).output().unwrap())
    }

    /// Runs this device's website, and returns where it opens.
    pub fn run_site(&self, text: &str) -> String {
        let site = self.state.path().join("site");
        fs::create_dir_all(&site).unwrap();
        fs::write(site.join("index.html"), text).unwrap();
        let folder = site.to_str().unwrap();
        let options = ["run", &self.server, folder, "--ram", "128MB"];
        let turn = no_other_servers();
        let started = self.sayw(&options);
        drop(turn);
        address(&started.unwrap()).to_owned()
    }

    pub fn service(&self) -> LinkService {
        LinkService::new(PathBuf::new(), self.state.path().join("sayw"))
    }

    /// Asks about the paired devices until the answer fits.
    pub fn devices_until(&self, fits: impl Fn(&str) -> bool) -> String {
        let started = Instant::now();
        loop {
            let text = self.sayw(&["devices"]).unwrap();
            if fits(&text) {
                return text;
            }
            assert!(started.elapsed() < Duration::from_secs(20), "{text}");
            thread::sleep(Duration::from_millis(100));
        }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        self.sayw(&["remove", &self.server]).ok();
        self.service().stop().ok();
    }
}

pub fn result(output: Output) -> Result<String, String> {
    let text = |bytes| String::from_utf8(bytes).unwrap();
    if output.status.success() {
        Ok(text(output.stdout))
    } else {
        Err(text(output.stderr))
    }
}

pub fn address(text: &str) -> &str {
    let (_, rest) = text.split_once("http://").unwrap();
    rest.split_whitespace().next().unwrap()
}

pub fn get(address: &str) -> std::io::Result<String> {
    let mut stream = TcpStream::connect(address)?;
    write!(
        stream,
        "GET / HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n"
    )?;
    let mut reply = String::new();
    stream.read_to_string(&mut reply)?;
    Ok(reply)
}
