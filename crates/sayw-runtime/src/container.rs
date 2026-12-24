//! Runs containers without any special rights, and cut off from the home network.

use std::{
    ffi::{OsStr, OsString},
    fmt, fs,
    io::{self, Write},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::Duration,
};

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    process::{Pid, PidfdFlags, pidfd_open},
};
use tokio::{
    runtime::Builder,
    signal::unix::{SignalKind, signal},
};

use serde_json::Value;

use crate::{
    firewall::{Barrier, DNS_ADDRESS},
    options::APP_OPTIONS,
    server::{AppFolder, ImageName},
};

/// A container image on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Identifies the exact contents.
    pub id: String,
    /// The ports the image says it listens on.
    pub ports: Vec<u16>,
    /// The folders whose files the image wants to keep.
    pub folders: Vec<AppFolder>,
}

/// What to do with Podman's progress messages while it downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Show them in the terminal, together with any error.
    Shown,
    /// Keep them out of sight, and add any error to ours.
    Hidden,
}

/// Why a container couldn't run.
#[derive(Debug)]
pub enum ContainerError {
    /// Podman couldn't be run.
    NoPodman(io::Error),
    /// Podman reported a problem.
    Podman(String),
    /// Other containers have the user numbers that it needs.
    NoNumbers,
    /// There is no such image on this device.
    NoImage(ImageName),
    /// The image couldn't be downloaded, and why if Podman hasn't already said so.
    Download(ImageName, Option<String>),
    /// The home network couldn't be blocked, so the container isn't running.
    NotBlocked(String),
    /// This device couldn't do something that the container needs, so it isn't running.
    Device(io::Error),
    /// The program in it ended with an error, and may have said why.
    Ended(String, Option<String>),
}

impl fmt::Display for ContainerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPodman(error) => write!(
                f,
                "this needs Podman, which couldn't be run ({error}). To install it: \
                 sudo apt install podman passt nftables"
            ),
            Self::Podman(message) => write!(f, "Podman reported a problem: {message}"),
            Self::NoNumbers => f.write_str(
                "other containers use too many of the user numbers that this account has. They \
                 count even while they are off. To see them, run: podman ps --all",
            ),
            Self::NoImage(image) => write!(f, "there is no image called {image} on this device"),
            Self::Download(image, None) => write!(f, "couldn't download {image}"),
            Self::Download(image, Some(reason)) => {
                write!(f, "couldn't download {image}. Podman says: {reason}")
            }
            Self::NotBlocked(reason) => write!(
                f,
                "it couldn't be cut off from your home network, so it isn't running: {reason}"
            ),
            Self::Device(error) => write!(f, "this device reported a problem: {error}"),
            Self::Ended(code, None) => write!(f, "it ended with error {code}"),
            Self::Ended(code, Some(line)) => {
                write!(f, "it ended with error {code}. Its last message: {line}")
            }
        }
    }
}

impl std::error::Error for ContainerError {}

/// The `podman` options that create a container without starting it, up to the ones that
/// differ. `numbers` are the options for its user numbers. Even "root" in the container is a
/// user with no rights on this device. `network` is added to the options of its network.
pub(crate) fn create_options(
    name: &str,
    numbers: Vec<String>,
    network: &str,
    log: &Path,
) -> Vec<OsString> {
    let mut log_to = OsString::from("--log-opt=path=");
    log_to.push(log);
    let mut options = vec![
        "create".into(),
        format!("--name={name}").into(),
        // The image was downloaded beforehand, so nothing new can arrive here.
        "--pull=never".into(),
        // Stay inside the systemd service, which holds the RAM limit.
        "--cgroups=split".into(),
        "--sdnotify=ignore".into(),
        "--cap-drop=all".into(),
        "--security-opt=no-new-privileges".into(),
        "--read-only".into(),
        "--pids-limit=256".into(),
        // Nothing uses the result, and checking all the time would keep small devices busy.
        "--no-healthcheck".into(),
        format!("--network=pasta:--ipv4-only{network}").into(),
        // Leaves the router's address out of the container.
        format!("--dns={DNS_ADDRESS}").into(),
        // What it prints can't fill the disk.
        "--log-driver=k8s-file".into(),
        "--log-opt=max-size=1mb".into(),
        log_to,
    ];
    options.extend(numbers.into_iter().map(OsString::from));
    options
}

/// Finds an image on this device. Returns what identifies its exact contents.
///
/// # Errors
///
/// Returns an error if it isn't there, or if Podman can't be run.
pub fn find(image: &ImageName) -> Result<String, ContainerError> {
    let id = podman(["image", "inspect", "--format={{.Id}}", "--", image.as_str()]);
    id.map_err(|error| match error {
        ContainerError::Podman(_) => ContainerError::NoImage(image.clone()),
        other => other,
    })
}

/// Downloads an image, or finds one that was made on this device.
///
/// # Errors
///
/// Returns an error if there is no such image.
pub fn fetch(image: &ImageName, progress: Progress) -> Result<Image, ContainerError> {
    let id = if image.is_local() {
        find(image)?
    } else {
        let output = Command::new("podman")
            .args(["pull", "--", image.as_str()])
            .stderr(match progress {
                Progress::Shown => Stdio::inherit(),
                Progress::Hidden => Stdio::piped(),
            })
            .output()
            .map_err(ContainerError::NoPodman)?;
        if !output.status.success() {
            let reason = String::from_utf8_lossy(&output.stderr);
            let reason = reason.lines().rfind(|line| !line.trim().is_empty());
            return Err(ContainerError::Download(
                image.clone(),
                reason.map(|line| line.trim_start_matches("Error: ").to_owned()),
            ));
        }
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let about = podman(["image", "inspect", "--format={{json .Config}}", "--", &id])?;
    let about: Value = serde_json::from_str(&about).unwrap_or_default();
    Ok(Image {
        ports: tcp_ports(&about),
        folders: folders(&about),
        id,
    })
}

/// Deletes an image that has no name any more, because another one took it. One that is
/// still used by a container stays.
///
/// # Errors
///
/// Returns an error if Podman can't delete it.
pub fn remove_unnamed(id: &str) -> Result<(), ContainerError> {
    let names = podman(["image", "inspect", "--format={{len .RepoTags}}", "--", id])?;
    if names == "0" {
        podman(["image", "rm", "--", id])?;
    }
    Ok(())
}

/// Reads one of the lists that an image has, such as `{"8080/tcp":{}}`.
fn listed<'a>(about: &'a Value, list: &str) -> impl Iterator<Item = &'a String> {
    let list = about.get(list).and_then(Value::as_object);
    list.into_iter().flat_map(serde_json::Map::keys)
}

fn tcp_ports(about: &Value) -> Vec<u16> {
    let mut ports: Vec<u16> = listed(about, "ExposedPorts")
        .filter_map(|port| port.strip_suffix("/tcp")?.parse().ok())
        .filter(|port| *port != 0)
        .collect();
    ports.sort_unstable();
    ports
}

/// Podman makes a place for each of the others too, but only until the app stops.
fn folders(about: &Value) -> Vec<AppFolder> {
    let folders = listed(about, "Volumes").filter_map(|folder| folder.parse().ok());
    let mut folders: Vec<AppFolder> = folders.collect();
    folders.retain(|folder| !folder.is_temporary());
    folders.sort_unstable();
    folders.dedup();
    folders
}

/// Creates a container with the first of these options that work, and runs it until it ends, or
/// until this program is told to end. The program in it starts only once it is cut off from the
/// home network. `settings` is what Podman reads when it creates the container.
pub(crate) fn run(
    name: &str,
    options: impl IntoIterator<Item = Vec<OsString>>,
    settings: &str,
    log: &Path,
) -> Result<(), ContainerError> {
    end_when_told(name.to_owned()).map_err(ContainerError::Device)?;
    let result = set_up(name, options, settings).and_then(|()| run_prepared(name, log));
    // At worst it takes up space.
    remove(name).ok();
    result
}

/// Sets up a container and its network, but doesn't run the program yet.
fn set_up(
    name: &str,
    options: impl IntoIterator<Item = Vec<OsString>>,
    settings: &str,
) -> Result<(), ContainerError> {
    let mut result = Ok(());
    for options in options {
        // The last one may have crashed.
        remove(name)?;
        let created = podman_reading(settings, options);
        result = created.and_then(|_| podman(["init", name])).map(drop);
        if result.is_ok() {
            break;
        }
    }
    result
}

/// Ends the container once this program is told to end. It has 5 seconds for that.
fn end_when_told(container: String) -> io::Result<()> {
    let runtime = Builder::new_current_thread().enable_io().build()?;
    let mut told = runtime.block_on(async { signal(SignalKind::terminate()) })?;
    thread::Builder::new().spawn(move || {
        runtime.block_on(told.recv());
        // It may be about to start, so once isn't enough. This ends with the program.
        loop {
            podman(["stop", "--ignore", "--time=5", &container]).ok();
            thread::sleep(Duration::from_millis(200));
        }
    })?;
    Ok(())
}

/// Removes a container that isn't running any more. It is still there if this program was
/// killed together with it.
pub(crate) fn remove(name: &str) -> Result<(), ContainerError> {
    // Named volumes stay in any case.
    let options = ["rm", "--force", "--ignore", "--time=0", "--volumes"];
    let remove = || podman(options.into_iter().chain([name]));
    // Before version 5.6, Podman then only notes that the container has ended, and reports
    // an error.
    remove().or_else(|_| remove()).map(drop)
}

fn run_prepared(name: &str, log: &Path) -> Result<(), ContainerError> {
    const A_SECOND: Timespec = Timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    let ids = podman([
        "inspect",
        "--format={{.State.Pid}} {{.State.ConmonPid}}",
        name,
    ])?;
    let ids: Vec<u32> = ids
        .split_whitespace()
        .filter_map(|id| id.parse().ok())
        .collect();
    let [process @ 1..=u32::MAX, monitor @ 1..=u32::MAX] = *ids.as_slice() else {
        return Err(ContainerError::Podman(
            "the container has no process".to_owned(),
        ));
    };
    let mut barrier = Barrier::new(process).map_err(ContainerError::NotBlocked)?;

    let failed = |error: Errno| ContainerError::Podman(error.to_string());
    let monitor = i32::try_from(monitor).ok().and_then(Pid::from_raw);
    let monitor = monitor.ok_or_else(|| failed(Errno::SRCH))?;
    let monitor = pidfd_open(monitor, PidfdFlags::empty()).map_err(failed)?;
    podman(["start", name])?;
    loop {
        let mut news = [
            PollFd::new(&monitor, PollFlags::IN),
            PollFd::new(&barrier, PollFlags::IN),
        ];
        match poll(&mut news, None) {
            Ok(_) | Err(Errno::INTR) => {}
            Err(error) => return Err(failed(error)),
        }
        let [has_ended, has_moved] = news.map(|news| !news.revents().is_empty());
        // The monitor ends when the program does.
        if has_ended {
            break;
        }
        if has_moved && let Err(reason) = barrier.follow() {
            // The network of a program that is just ending can't be changed any more.
            let mut end = [PollFd::new(&monitor, PollFlags::IN)];
            if poll(&mut end, Some(&A_SECOND)) == Ok(1) {
                break;
            }
            return Err(ContainerError::NotBlocked(reason));
        }
    }

    let code = podman(["inspect", "--format={{.State.ExitCode}}", name])?;
    if code == "0" {
        Ok(())
    } else {
        Err(ContainerError::Ended(code, last_message(log)))
    }
}

/// The last line that the program printed. Podman writes a time, a source and a mark
/// before each line.
fn last_message(log: &Path) -> Option<String> {
    let log = fs::read(log).ok()?;
    let log = String::from_utf8_lossy(&log);
    log.lines()
        .filter_map(|line| line.splitn(4, ' ').nth(3))
        .rfind(|line| !line.trim().is_empty())
        .map(str::to_owned)
}

/// Runs Podman and returns what it printed.
pub(crate) fn podman(
    options: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<String, ContainerError> {
    podman_reading("", options)
}

/// The same, and Podman can read this text. Everyone on this device could read its options.
fn podman_reading(
    text: &str,
    options: impl IntoIterator<Item = impl AsRef<OsStr>>,
) -> Result<String, ContainerError> {
    let mut podman = Command::new("podman")
        .args(options)
        // Only this program needs it.
        .env_remove(APP_OPTIONS)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(ContainerError::NoPodman)?;
    if let Some(mut input) = podman.stdin.take() {
        // If Podman doesn't read it, it says why.
        input.write_all(text.as_bytes()).ok();
    }
    let output = podman.wait_with_output();
    let output = output.map_err(ContainerError::NoPodman)?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    if output.status.success() {
        Ok(text(&output.stdout))
    } else {
        Err(problem(text(&output.stderr)))
    }
}

/// What Podman complains about.
fn problem(message: String) -> ContainerError {
    if message.contains("not enough unused IDs") {
        ContainerError::NoNumbers
    } else {
        ContainerError::Podman(message)
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn says_what_to_do_if_no_user_numbers_are_left() {
        let message = "Error: creating container storage: not enough unused IDs in user namespace";
        let text = problem(message.to_owned()).to_string();
        assert!(text.ends_with("run: podman ps --all"), "{text}");
        let text = problem("Error: no such container".to_owned()).to_string();
        assert!(text.ends_with("Error: no such container"), "{text}");
    }

    #[test]
    fn reads_the_ports_an_image_declares() {
        let ports = json!({"8443/tcp": {}, "8080/tcp": {}, "53/udp": {}, "0/tcp": {}});
        let about = json!({"ExposedPorts": ports, "Volumes": {"/80/tcp": {}}});
        assert_eq!(tcp_ports(&about), [8080, 8443]);
        for nothing in [json!({"ExposedPorts": null}), json!({}), json!(null)] {
            assert_eq!(tcp_ports(&nothing), [0; 0]);
        }
    }

    #[test]
    fn reads_the_folders_an_image_wants_to_keep() {
        let folders_of = |about: Value| -> Vec<String> {
            let folders = folders(&about).into_iter();
            folders.map(String::from).collect()
        };
        let wanted = json!({
            "/var/lib/app/": {}, "/data": {}, "/data/": {},
            // The same as if it had asked for nothing.
            "/tmp": {}, "/a:/b": {}, "/": {}
        });
        let about = json!({"ExposedPorts": {"80/tcp": {}}, "Volumes": wanted});
        assert_eq!(folders_of(about), ["/data", "/var/lib/app"]);
        for nothing in [json!({"Volumes": null}), json!({}), json!(null)] {
            assert_eq!(folders_of(nothing), [""; 0]);
        }
    }

    #[test]
    fn finds_the_last_message_in_a_log() {
        let folder = tempfile::tempdir().unwrap();
        let log = folder.path().join("log");
        assert_eq!(last_message(&log), None);
        let start = "2026-12-23T10:00:00.1+08:00";
        fs::write(
            &log,
            format!(
                "{start} stdout F starting up\n{start} stderr F no database\n{start} stderr F \n"
            ),
        )
        .unwrap();
        assert_eq!(last_message(&log).as_deref(), Some("no database"));
    }
}
