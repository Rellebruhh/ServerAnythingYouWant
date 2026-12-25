//! Keeps servers on when their user logs out, and starts them with the device. systemd
//! calls that lingering.

use std::process::Command;

use rustix::process::getuid;

use crate::{host::HostError, runner};

/// Comes with the package. It starts everything again that was on.
const SERVICE: &str = "sayw.service";

/// Whether servers stay on when this user logs out. `None` if this program isn't
/// installed, because nothing would start them again then.
///
/// # Errors
///
/// Returns an error if systemd can't be asked.
pub fn is_on() -> Result<Option<bool>, HostError> {
    let options = ["--user", "is-enabled", "--quiet", SERVICE];
    let asked = Command::new("systemctl").args(options).output();
    let asked = asked.map_err(|error| HostError::System("systemctl", error.to_string()))?;
    if !asked.status.success() {
        return Ok(None);
    }
    let options = ["show-user", &me(), "--property=Linger", "--value"];
    Ok(Some(loginctl(&options)?.trim() == "yes"))
}

/// Changes whether servers stay on when this user logs out.
///
/// # Errors
///
/// Returns an error if this program isn't installed, or if systemd refuses.
pub fn turn(on: bool) -> Result<(), HostError> {
    if is_on()?.is_none() {
        return Err(HostError::NotInstalled);
    }
    let order = if on {
        "enable-linger"
    } else {
        "disable-linger"
    };
    loginctl(&[order, &me()]).map(drop)
}

fn loginctl(options: &[&str]) -> Result<String, HostError> {
    runner::succeed("loginctl", Command::new("loginctl").args(options))
}

fn me() -> String {
    getuid().as_raw().to_string()
}
