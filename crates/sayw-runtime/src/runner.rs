//! What runs servers and the other parts of this program in the background: systemd, or on a
//! phone this program itself.

use std::{ffi::OsString, io, os::unix::process::CommandExt, process::Command, sync::Arc};

use crate::{
    host::HostError,
    options::APP_OPTIONS,
    phone::Phone,
    unit::{self, State, Status},
};

/// What runs programs in the background. Each has the name of a service.
#[derive(Debug, Clone)]
pub enum Runner {
    /// They are services of the current user.
    Systemd,
    /// They are children of this program.
    Phone(Arc<Phone>),
}

impl Runner {
    /// Whether this is a phone.
    #[must_use]
    pub fn is_phone(&self) -> bool {
        matches!(self, Self::Phone(_))
    }

    /// What a service is doing.
    pub(crate) fn status(&self, service: &str) -> Result<Status, HostError> {
        match self {
            Self::Systemd => {
                let properties = "ActiveState,Result,MemoryCurrent,MemoryMax,ControlGroup,MainPID";
                let status = systemctl(&["show", "--property", properties, service])?;
                Ok(unit::read_status(&status))
            }
            Self::Phone(phone) => Ok(phone.children().status(service)),
        }
    }

    /// Tells a service to stop, without waiting for that.
    pub(crate) fn begin_to_stop(&self, service: &str) {
        match self {
            // systemd reports an error if there is no such service.
            Self::Systemd => {
                systemctl(&["--no-block", "stop", service]).ok();
            }
            Self::Phone(phone) => phone.children().begin_to_stop(service),
        }
    }

    /// Stops a service if it is running, and waits until it has ended.
    pub(crate) fn stop(&self, service: &str) -> Result<(), HostError> {
        if let Self::Phone(phone) = self {
            let stopped = phone.children().stop(service);
            return stopped.map_err(|error| phone_error(&error));
        }
        if self.status(service)?.state != State::Running {
            return Ok(());
        }
        let stopped = systemctl(&["stop", service]);
        // systemd also reports an error if it has ended in the meantime.
        if stopped.is_err() && self.status(service)?.state == State::Running {
            return stopped.map(drop);
        }
        // A program may report an error when it is told to stop. That isn't a failure, so
        // clear it.
        self.clear(&[service]);
        Ok(())
    }

    /// Clears what is left of these services if they have failed.
    pub(crate) fn clear(&self, services: &[&str]) {
        match self {
            Self::Systemd => {
                // systemd reports an error if there is nothing to clear.
                systemctl(&[&["reset-failed"], services].concat()).ok();
            }
            Self::Phone(phone) => {
                for service in services {
                    phone.children().forget(service);
                }
            }
        }
    }
}

/// Something that a phone couldn't do.
pub(crate) fn phone_error(error: &io::Error) -> HostError {
    HostError::System("this phone", error.to_string())
}

/// Asks systemd to do something with the services of this user.
///
/// Ctrl+C in a terminal goes to everything in the same group. This program may have to
/// tidy up before it ends, and that must not fail.
fn systemctl(options: &[&str]) -> Result<String, HostError> {
    let mut tool = Command::new("systemctl");
    succeed(
        "systemctl",
        tool.arg("--user").args(options).process_group(0),
    )
}

/// Starts a service, whose options begin with those for `systemd-run`. `for_app` is what an
/// app needs in its environment.
pub(crate) fn systemd_run(
    options: Vec<OsString>,
    for_app: Option<String>,
) -> Result<(), HostError> {
    let mut tool = Command::new("systemd-run");
    tool.args(options).process_group(0);
    tool.envs(for_app.map(|text| (APP_OPTIONS, text)));
    succeed("systemd-run", &mut tool).map(drop)
}

/// Runs a system tool, and returns what it has printed.
pub(crate) fn succeed(tool: &'static str, command: &mut Command) -> Result<String, HostError> {
    let output = command.output();
    let output = output.map_err(|error| HostError::System(tool, error.to_string()))?;
    if output.status.success() {
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    } else {
        let message = String::from_utf8_lossy(&output.stderr).trim().to_owned();
        Err(HostError::System(tool, message))
    }
}
