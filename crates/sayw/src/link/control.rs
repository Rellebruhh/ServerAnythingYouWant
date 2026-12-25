//! How commands and the dashboard talk to the program that keeps devices connected.

use std::{
    error::Error,
    io::ErrorKind,
    os::unix::net::UnixStream,
    path::Path,
    thread,
    time::{Duration, Instant},
};

use sayw_net::{
    device::DeviceName,
    link::{DeviceStatus, NotManaged},
    message::{self, MessageError},
    speed::Speed,
};
use serde::{Deserialize, Serialize};

/// How long the program may take to start.
const STARTS_WITHIN: Duration = Duration::from_secs(10);

/// No answer has more parts than this, unless something is wrong.
const MAX_PARTS: usize = 1000;

/// What a command asks.
#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// Are you there?
    Hello,
    /// How are the paired devices?
    Devices,
    /// The list of paired devices has changed. Follow it.
    Reload,
    /// How fast is the connection to this device?
    Measure(DeviceName),
    /// Connect me to what takes orders on this device. If that works, everything after the
    /// answer goes there.
    Manage(DeviceName),
    /// This device may be in another network now. Only phones have to be told.
    NetworkChanged,
    /// I take orders. Connect me to the next device that manages this one. There is no other
    /// answer.
    TakeOrders,
}

/// One part of an answer.
#[derive(Debug, Serialize, Deserialize)]
pub enum Part {
    /// A paired device.
    Device(DeviceStatus),
    /// The speed that was asked for.
    Speed(Speed),
    /// The device can't be managed, for this reason.
    NotManaged(NotManaged),
    /// It didn't work, for this reason.
    Problem(String),
    /// There are no more parts.
    Done,
}

/// Asks the program, and waits for it if it is still starting. Returns all parts of the
/// answer except the last, `Done`, and the connection.
pub fn ask(
    control: &Path,
    request: &Request,
    patience: Duration,
    is_running: impl Fn() -> bool,
) -> Result<(Vec<Part>, UnixStream), Box<dyn Error + Send + Sync>> {
    let started = Instant::now();
    let mut stream = loop {
        match UnixStream::connect(control) {
            Ok(stream) => break stream,
            Err(error) if started.elapsed() > STARTS_WITHIN || !is_running() => {
                return Err(error.into());
            }
            Err(_) => thread::sleep(Duration::from_millis(50)),
        }
    };
    stream.set_read_timeout(Some(patience))?;
    message::write(&mut stream, request)?;
    let mut parts = Vec::new();
    while parts.len() < MAX_PARTS {
        match message::read(&mut stream) {
            Ok(Part::Done) => {
                stream.set_read_timeout(None)?;
                return Ok((parts, stream));
            }
            Ok(part) => parts.push(part),
            Err(MessageError::Connection(error)) if error.kind() == ErrorKind::WouldBlock => {
                return Err("it didn't answer in time".into());
            }
            Err(error) => return Err(error.into()),
        }
    }
    Err("its answer was too long".into())
}
