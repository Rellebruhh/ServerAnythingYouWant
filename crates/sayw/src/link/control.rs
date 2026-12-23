//! How commands and the dashboard talk to the program that keeps devices connected.

use std::{
    error::Error,
    path::Path,
    time::{Duration, Instant},
};

use sayw_net::{device::DeviceName, link::DeviceStatus, message, speed::Speed};
use serde::{Deserialize, Serialize};
use tokio::{
    net::UnixStream,
    time::{sleep, timeout},
};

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
}

/// One part of an answer.
#[derive(Debug, Serialize, Deserialize)]
pub enum Part {
    /// A paired device.
    Device(DeviceStatus),
    /// The speed that was asked for.
    Speed(Speed),
    /// It didn't work, for this reason.
    Problem(String),
    /// There are no more parts.
    Done,
}

/// Asks the program, and waits for it if it is still starting. Returns all parts of the
/// answer except the last, `Done`.
pub fn ask(
    control: &Path,
    request: &Request,
    patience: Duration,
    is_running: impl Fn() -> bool,
) -> Result<Vec<Part>, Box<dyn Error + Send + Sync>> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let started = Instant::now();
        let stream = loop {
            match UnixStream::connect(control).await {
                Ok(stream) => break stream,
                Err(error) if started.elapsed() > STARTS_WITHIN || !is_running() => {
                    return Err(error.into());
                }
                Err(_) => sleep(Duration::from_millis(50)).await,
            }
        };
        let answer = timeout(patience, converse(stream, request)).await;
        answer.map_err(|_| "it didn't answer in time")?
    })
}

async fn converse(
    mut stream: UnixStream,
    request: &Request,
) -> Result<Vec<Part>, Box<dyn Error + Send + Sync>> {
    message::send(&mut stream, request).await?;
    let mut parts = Vec::new();
    while parts.len() < MAX_PARTS {
        match message::receive(&mut stream).await? {
            Part::Done => return Ok(parts),
            part => parts.push(part),
        }
    }
    Err("its answer was too long".into())
}
