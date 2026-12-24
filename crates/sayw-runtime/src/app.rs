//! Runs an app from a container image, without any special rights.

use std::{
    ffi::{OsStr, OsString},
    fmt, fs, io,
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

use crate::{
    firewall::{Barrier, DNS_ADDRESS},
    server::{ImageName, ServerName},
};

/// Everything needed to run an app.
#[derive(Debug, Clone, Copy)]
pub struct App<'a> {
    /// The server's name.
    pub name: &'a ServerName,
    /// The exact image to run.
    pub image_id: &'a str,
    /// The port on this device.
    pub port: u16,
    /// The port the app listens on inside its container.
    pub app_port: u16,
    /// The file for what the app prints.
    pub log: &'a Path,
}

/// A container image on this device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    /// Identifies the exact contents.
    pub id: String,
    /// The ports the image says it listens on.
    pub ports: Vec<u16>,
}

/// What to do with Podman's progress messages while it downloads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    /// Show them in the terminal, together with any error.
    Shown,
    /// Keep them out of sight, and add any error to ours.
    Hidden,
}

/// Why an app couldn't run.
#[derive(Debug)]
pub enum AppError {
    /// Podman couldn't be run.
    NoPodman(io::Error),
    /// Podman reported a problem.
    Podman(String),
    /// There is no such image on this device.
    NoImage(ImageName),
    /// The image couldn't be downloaded, and why if Podman hasn't already said so.
    Download(ImageName, Option<String>),
    /// The home network couldn't be blocked, so the app isn't running.
    NotBlocked(String),
    /// This device couldn't do something that the app needs, so it isn't running.
    Device(io::Error),
    /// The app ended with an error, and may have said why.
    Ended(String, Option<String>),
}

impl fmt::Display for AppError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPodman(error) => write!(
                f,
                "apps need Podman, which couldn't be run ({error}). To install it: \
                 sudo apt install podman passt nftables"
            ),
            Self::Podman(message) => write!(f, "Podman reported a problem: {message}"),
            Self::NoImage(image) => write!(f, "there is no image called {image} on this device"),
            Self::Download(image, None) => write!(f, "couldn't download {image}"),
            Self::Download(image, Some(reason)) => {
                write!(f, "couldn't download {image}. Podman says: {reason}")
            }
            Self::NotBlocked(reason) => write!(
                f,
                "the app isn't running, because it couldn't be cut off from your home \
                 network: {reason}"
            ),
            Self::Device(error) => write!(f, "this device reported a problem: {error}"),
            Self::Ended(code, None) => write!(f, "the app ended with error {code}"),
            Self::Ended(code, Some(line)) => {
                write!(
                    f,
                    "the app ended with error {code}. Its last message: {line}"
                )
            }
        }
    }
}

impl std::error::Error for AppError {}

/// The Podman name of a server's container.
#[must_use]
pub fn container_name(name: &ServerName) -> String {
    format!("sayw-{name}")
}

/// The `podman` options that create an app's container without starting it.
#[must_use]
pub fn create_options(app: &App) -> Vec<OsString> {
    let mut log = OsString::from("--log-opt=path=");
    log.push(app.log);
    vec![
        "create".into(),
        format!("--name={}", container_name(app.name)).into(),
        "--replace".into(),
        // The image was downloaded beforehand, so nothing new can arrive here.
        "--pull=never".into(),
        // Stay inside the systemd service, which holds the RAM limit.
        "--cgroups=split".into(),
        "--sdnotify=ignore".into(),
        // Even "root" in the container is a user with no rights on this device.
        "--userns=auto".into(),
        "--cap-drop=all".into(),
        "--security-opt=no-new-privileges".into(),
        "--read-only".into(),
        "--pids-limit=256".into(),
        "--network=pasta:--ipv4-only".into(),
        // Leaves the router's address out of the container.
        format!("--dns={DNS_ADDRESS}").into(),
        format!("--publish=127.0.0.1:{}:{}/tcp", app.port, app.app_port).into(),
        // What the app prints can't fill the disk.
        "--log-driver=k8s-file".into(),
        "--log-opt=max-size=1mb".into(),
        log,
        "--".into(),
        app.image_id.into(),
    ]
}

/// Downloads an image, or finds one that was made on this device.
///
/// # Errors
///
/// Returns an error if there is no such image.
pub fn fetch(image: &ImageName, progress: Progress) -> Result<Image, AppError> {
    let id = if image.is_local() {
        podman(["image", "inspect", "--format={{.Id}}", "--", image.as_str()]).map_err(|error| {
            match error {
                AppError::Podman(_) => AppError::NoImage(image.clone()),
                other => other,
            }
        })?
    } else {
        let output = Command::new("podman")
            .args(["pull", "--", image.as_str()])
            .stderr(match progress {
                Progress::Shown => Stdio::inherit(),
                Progress::Hidden => Stdio::piped(),
            })
            .output()
            .map_err(AppError::NoPodman)?;
        if !output.status.success() {
            let reason = String::from_utf8_lossy(&output.stderr);
            let reason = reason.lines().rfind(|line| !line.trim().is_empty());
            return Err(AppError::Download(
                image.clone(),
                reason.map(|line| line.trim_start_matches("Error: ").to_owned()),
            ));
        }
        String::from_utf8_lossy(&output.stdout).trim().to_owned()
    };
    let format = "--format={{json .Config.ExposedPorts}}";
    let ports = podman(["image", "inspect", format, "--", &id])?;
    Ok(Image {
        ports: tcp_ports(&ports),
        id,
    })
}

/// Reads ports such as `{"8080/tcp":{}}`.
fn tcp_ports(json: &str) -> Vec<u16> {
    let ports: serde_json::Value = serde_json::from_str(json).unwrap_or_default();
    let ports = ports.as_object().into_iter().flat_map(|ports| ports.keys());
    let mut ports: Vec<u16> = ports
        .filter_map(|port| port.strip_suffix("/tcp")?.parse().ok())
        .filter(|port| *port != 0)
        .collect();
    ports.sort_unstable();
    ports
}

/// Runs an app until it ends, or until this program is told to end. It starts only once it
/// is cut off from the home network.
///
/// # Errors
///
/// Returns an error if the app can't start safely or ends with an error.
pub fn run(app: &App) -> Result<(), AppError> {
    end_when_told(container_name(app.name)).map_err(AppError::Device)?;
    podman(create_options(app))?;
    let result = run_created(app);
    remove(app.name);
    result
}

/// Ends the app once this program is told to end. It has 5 seconds for that.
fn end_when_told(container: String) -> io::Result<()> {
    let runtime = Builder::new_current_thread().enable_io().build()?;
    let mut told = runtime.block_on(async { signal(SignalKind::terminate()) })?;
    thread::Builder::new().spawn(move || {
        runtime.block_on(told.recv());
        // The app may be about to start, so once isn't enough. This ends with the program.
        loop {
            podman(["stop", "--ignore", "--time=5", &container]).ok();
            thread::sleep(Duration::from_millis(200));
        }
    })?;
    Ok(())
}

/// Removes what is left of an app that isn't running any more. That is its container, if
/// this program was killed together with the app.
pub fn remove(name: &ServerName) {
    // At worst it takes up space.
    podman([
        "rm",
        "--force",
        "--ignore",
        "--time=0",
        &container_name(name),
    ])
    .ok();
}

fn run_created(app: &App) -> Result<(), AppError> {
    const A_SECOND: Timespec = Timespec {
        tv_sec: 1,
        tv_nsec: 0,
    };
    let name = container_name(app.name);
    // Sets up the container and its network, but doesn't run the app yet.
    podman(["init", &name])?;
    let ids = podman([
        "inspect",
        "--format={{.State.Pid}} {{.State.ConmonPid}}",
        &name,
    ])?;
    let ids: Vec<u32> = ids
        .split_whitespace()
        .filter_map(|id| id.parse().ok())
        .collect();
    let [process @ 1..=u32::MAX, monitor @ 1..=u32::MAX] = *ids.as_slice() else {
        return Err(AppError::Podman("the container has no process".to_owned()));
    };
    let mut barrier = Barrier::new(process).map_err(AppError::NotBlocked)?;

    let failed = |error: Errno| AppError::Podman(error.to_string());
    let monitor = i32::try_from(monitor).ok().and_then(Pid::from_raw);
    let monitor = monitor.ok_or_else(|| failed(Errno::SRCH))?;
    let monitor = pidfd_open(monitor, PidfdFlags::empty()).map_err(failed)?;
    podman(["start", &name])?;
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
        // The monitor ends when the app does.
        if has_ended {
            break;
        }
        if has_moved && let Err(reason) = barrier.follow() {
            // The network of an app that is just ending can't be changed any more.
            let mut end = [PollFd::new(&monitor, PollFlags::IN)];
            if poll(&mut end, Some(&A_SECOND)) == Ok(1) {
                break;
            }
            return Err(AppError::NotBlocked(reason));
        }
    }

    let code = podman(["inspect", "--format={{.State.ExitCode}}", &name])?;
    if code == "0" {
        Ok(())
    } else {
        Err(AppError::Ended(code, last_message(app.log)))
    }
}

/// The last line the app printed. Podman writes a time, a source and a mark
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
fn podman(options: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Result<String, AppError> {
    let output = Command::new("podman")
        .args(options)
        .output()
        .map_err(AppError::NoPodman)?;
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    if output.status.success() {
        Ok(text(&output.stdout))
    } else {
        Err(AppError::Podman(text(&output.stderr)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Vec<String> {
        let app = App {
            name: &"my-app".parse().unwrap(),
            image_id: "ab12",
            port: 8301,
            app_port: 8080,
            log: Path::new("/logs/a b.log"),
        };
        let options = create_options(&app);
        options
            .into_iter()
            .map(|option| option.into_string().unwrap())
            .collect()
    }

    #[test]
    fn an_app_gets_no_special_rights() {
        for option in [
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--read-only",
            "--userns=auto",
            "--pids-limit=256",
            "--cgroups=split",
            "--pull=never",
            "--network=pasta:--ipv4-only",
            "--log-opt=max-size=1mb",
            "--log-opt=path=/logs/a b.log",
        ] {
            assert!(options().iter().any(|given| given == option), "{option}");
        }
        for option in options() {
            for risky in [
                "--privileged",
                "host",
                ".sock",
                "--volume",
                "--device",
                "--cap-add",
            ] {
                assert!(!option.contains(risky), "{option}");
            }
        }
    }

    #[test]
    fn an_app_is_reachable_from_this_device_only() {
        let published: Vec<_> = options()
            .into_iter()
            .filter(|option| option.starts_with("--publish"))
            .collect();
        assert_eq!(published, ["--publish=127.0.0.1:8301:8080/tcp"]);
    }

    #[test]
    fn the_exact_image_comes_last() {
        let options = options();
        assert_eq!(options.first().unwrap(), "create");
        assert!(options.ends_with(&["--".to_owned(), "ab12".to_owned()]));
    }

    #[test]
    fn reads_the_ports_an_image_declares() {
        assert_eq!(
            tcp_ports(r#"{"8443/tcp":{},"8080/tcp":{},"53/udp":{},"0/tcp":{}}"#),
            [8080, 8443]
        );
        assert_eq!(tcp_ports("null"), [0; 0]);
        assert_eq!(tcp_ports(""), [0; 0]);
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
