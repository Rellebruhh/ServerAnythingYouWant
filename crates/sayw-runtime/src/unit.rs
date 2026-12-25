//! Runs each server as its own systemd user service, which holds it to its limits.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

use crate::{
    options::APP_OPTIONS,
    server::{Server, ServerName, Workload},
};

/// The systemd group that holds every server.
pub const SLICE: &str = "sayw.slice";

/// A website server only answers requests, so everything else is switched off. Once
/// it is listening, it gives up more rights by itself: see [`crate::lockdown`].
const SITE_RESTRICTIONS: [&str; 10] = [
    "--property=NoNewPrivileges=yes",
    // `seccomp` lets the server give up its rights. systemd allows it by default only
    // since version 257.
    "--property=SystemCallFilter=@system-service seccomp",
    "--property=SystemCallFilter=~connect io_uring_setup",
    "--property=SystemCallErrorNumber=EPERM",
    "--property=SystemCallArchitectures=native",
    "--property=RestrictAddressFamilies=AF_INET",
    "--property=RestrictNamespaces=yes",
    "--property=LockPersonality=yes",
    "--property=MemoryDenyWriteExecute=yes",
    // It writes no files, so a small cap stops it from filling the disk.
    "--property=LimitFSIZE=1M",
];

/// The `systemd-run` options for a service that runs a container.
pub(crate) const HOLDS_CONTAINER: [&str; 3] = [
    // Lets Podman place the container inside this service's limits.
    "--property=Delegate=yes",
    // This program ends the container. systemd must not start anything in here, such as
    // `ExecStop`. For a moment that shares the memory of systemd itself, and if the container
    // runs out of RAM right then, Linux ends systemd as well, and with it all that the user has
    // open.
    "--property=KillMode=mixed",
    "--property=TimeoutStopSec=20",
];

/// What systemd reports about a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Status {
    /// Whether it is running, stopped or failed.
    pub state: State,
    /// RAM in use now.
    pub ram_used_bytes: u64,
    /// The limit that systemd was given, if any.
    pub ram_limit_bytes: Option<u64>,
    /// The kernel control group, as a path under `/sys/fs/cgroup`.
    pub control_group: String,
    /// The process that systemd started, if it is running.
    pub process: Option<u32>,
}

/// Whether a server is running.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    /// Up, or on its way up or down.
    Running,
    /// Not running, because nobody started it or someone stopped it.
    Stopped,
    /// Stopped by the kernel for going over its RAM limit.
    RanOutOfRam,
    /// Ended by itself with an error.
    Failed,
}

/// The systemd service name of a server.
#[must_use]
pub fn service_name(name: &ServerName) -> String {
    format!("{SERVER}{name}.service")
}

/// Whether a service is a server. The others have a dot in this place.
pub(crate) fn is_server(service: &str) -> bool {
    service.starts_with(SERVER)
}

/// How the names of all servers begin.
const SERVER: &str = "sayw-";

/// The `systemd-run` options that start a server. `program` is this program, and
/// `log` is the file for the server's errors.
#[must_use]
pub fn start_options(
    server: &Server,
    program: &Path,
    cpu_cores: usize,
    log: &Path,
) -> Vec<OsString> {
    let description = format!("Server {}", server.name);
    let service = service_name(&server.name);
    let mut options = limits(&service, &description, server.ram_bytes, cpu_cores, log);
    match &server.workload {
        Workload::Site { folder } => {
            options.extend(SITE_RESTRICTIONS.map(OsString::from));
            options.extend([
                "--".into(),
                program.into(),
                "internal-site".into(),
                format!("--name={}", server.name).into(),
                format!("--port={}", server.port).into(),
                "--".into(),
                folder.into(),
            ]);
        }
        Workload::App {
            image_id,
            app_port,
            keeps,
            options: more,
            ..
        } => {
            let mut output_to = OsString::from("--log=");
            output_to.push(app_log(log));
            options.extend(HOLDS_CONTAINER.map(OsString::from));
            if !more.is_empty() {
                // `systemd-run` finds them in its environment.
                options.push(format!("--setenv={APP_OPTIONS}").into());
            }
            options.extend([
                "--".into(),
                program.into(),
                "internal-app".into(),
                format!("--port={}", server.port).into(),
                format!("--app-port={app_port}").into(),
                format!("--image-id={image_id}").into(),
                output_to,
            ]);
            let keeps = keeps.iter().map(|folder| format!("--keep={folder}").into());
            options.extend(keeps);
            options.extend(["--".into(), server.name.as_str().into()]);
        }
    }
    options
}

/// The `systemd-run` options that everything gets which works for visitors: a group of
/// its own, hard limits, and `log` for its errors.
pub(crate) fn limits(
    service: &str,
    description: &str,
    ram_bytes: u64,
    cpu_cores: usize,
    log: &Path,
) -> Vec<OsString> {
    // Not `truncate`, because starting again after a failure would then erase the reason.
    let mut errors_to = OsString::from("--property=StandardError=append:");
    errors_to.push(log);
    // Leave one core for the device itself, or a fifth of its only core.
    let cpu_percent = match cpu_cores {
        0 | 1 => 80,
        cores => cores.saturating_sub(1).saturating_mul(100),
    };
    vec![
        "--user".into(),
        "--quiet".into(),
        "--expand-environment=no".into(),
        // Reports a program that can't be run, instead of "started".
        "--service-type=exec".into(),
        format!("--unit={service}").into(),
        format!("--slice={SLICE}").into(),
        format!("--description={description} (ServerAnythingYouWant)").into(),
        format!("--property=MemoryMax={ram_bytes}").into(),
        "--property=MemorySwapMax=0".into(),
        "--property=OOMPolicy=kill".into(),
        "--property=TasksMax=512".into(),
        format!("--property=CPUQuota={cpu_percent}%").into(),
        "--property=CPUWeight=50".into(),
        errors_to,
    ]
}

/// The file for what an app prints, next to the file for its server's errors.
#[must_use]
pub fn app_log(log: &Path) -> PathBuf {
    log.with_extension("app.log")
}

/// Reads the output of `systemctl show`.
#[must_use]
pub fn read_status(text: &str) -> Status {
    let value = |name: &str| {
        text.lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix('='))
            .unwrap_or_default()
    };
    let state = match (value("ActiveState"), value("Result")) {
        ("failed", "oom-kill") => State::RanOutOfRam,
        ("failed", _) => State::Failed,
        ("inactive" | "", _) => State::Stopped,
        _ => State::Running,
    };
    Status {
        state,
        ram_used_bytes: value("MemoryCurrent").parse().unwrap_or(0),
        ram_limit_bytes: value("MemoryMax").parse().ok(),
        control_group: value("ControlGroup").to_owned(),
        process: value("MainPID").parse().ok().filter(|id| *id != 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{options::AppOptions, server::Workload};

    fn options(workload: Workload) -> Vec<String> {
        let server = Server {
            name: "my-site".parse().unwrap(),
            workload,
            ram_bytes: 268_435_456,
            port: 8300,
            on: true,
            public: None,
        };
        start_options(
            &server,
            Path::new("/usr/bin/sayw"),
            4,
            Path::new("/logs/a b.log"),
        )
        .into_iter()
        .map(|option| option.into_string().unwrap())
        .collect()
    }

    fn site() -> Vec<String> {
        options(Workload::Site {
            folder: PathBuf::from("/home/me/--my site"),
        })
    }

    fn app() -> Vec<String> {
        app_with(AppOptions::default())
    }

    fn app_with(more: AppOptions) -> Vec<String> {
        options(Workload::App {
            image: "nginx".parse().unwrap(),
            image_id: "ab12".to_owned(),
            app_port: 8080,
            keeps: ["/data", "/config"]
                .map(|folder| folder.parse().unwrap())
                .into(),
            options: more,
        })
    }

    #[test]
    fn every_server_gets_hard_limits() {
        for options in [site(), app()] {
            for limit in [
                "--property=MemoryMax=268435456",
                "--property=MemorySwapMax=0",
                "--property=OOMPolicy=kill",
                "--property=TasksMax=512",
                "--property=CPUQuota=300%", // One of the four cores stays free.
                "--property=CPUWeight=50",
                "--property=StandardError=append:/logs/a b.log",
            ] {
                assert!(
                    options.iter().any(|option| option == limit),
                    "{limit}: {options:?}"
                );
            }
            assert!(options.contains(&"--unit=sayw-my-site.service".to_owned()));
            assert!(options.contains(&"--slice=sayw.slice".to_owned()));
            // Otherwise a folder called `$HOME` would mean a different folder.
            assert!(options.contains(&"--expand-environment=no".to_owned()));
        }
    }

    #[test]
    fn a_website_server_cannot_open_connections_or_gain_rights() {
        for limit in [
            "--property=NoNewPrivileges=yes",
            "--property=SystemCallFilter=@system-service seccomp",
            "--property=SystemCallFilter=~connect io_uring_setup",
            "--property=SystemCallArchitectures=native",
            "--property=RestrictAddressFamilies=AF_INET",
            "--property=RestrictNamespaces=yes",
            "--property=LimitFSIZE=1M",
        ] {
            assert!(site().iter().any(|option| option == limit), "{limit}");
        }
    }

    #[test]
    fn the_command_comes_last_and_cannot_be_read_as_options() {
        let options = site();
        let end = options.iter().position(|option| option == "--").unwrap();
        assert_eq!(
            options[end + 1..],
            [
                "/usr/bin/sayw",
                "internal-site",
                "--name=my-site",
                "--port=8300",
                "--",
                "/home/me/--my site"
            ]
        );

        let options = app();
        let end = options.iter().position(|option| option == "--").unwrap();
        assert_eq!(
            options[end + 1..],
            [
                "/usr/bin/sayw",
                "internal-app",
                "--port=8300",
                "--app-port=8080",
                "--image-id=ab12",
                "--log=/logs/a b.app.log",
                "--keep=/data",
                "--keep=/config",
                "--",
                "my-site"
            ]
        );
    }

    /// Everyone on this device can read the command lines of others.
    #[test]
    fn the_settings_of_an_app_show_in_no_command_line() {
        let more = AppOptions {
            settings: vec!["KEY=hidden value".parse().unwrap()],
            ..AppOptions::default()
        };
        let options = app_with(more);
        let shown = |option: &&String| option.contains("KEY") || option.contains("hidden");
        assert_eq!(options.iter().find(shown), None);
        let end = options.iter().position(|option| option == "--").unwrap();
        let from_environment = "--setenv=SAYW_APP_OPTIONS".to_owned();
        assert!(options[..end].contains(&from_environment));
        assert!(!app().contains(&from_environment));
    }

    /// Whatever systemd starts shares its memory for a moment. If the server runs out of RAM
    /// right then, Linux ends systemd too, and with it all that the user has open.
    #[test]
    fn systemd_starts_nothing_else_in_its_group() {
        for options in [site(), app()] {
            let command = |option: &&String| option.starts_with("--property=Exec");
            assert_eq!(options.iter().find(command), None);
        }
        // So this program ends the app, which can still reach its visitors until then.
        for option in ["--property=KillMode=mixed", "--property=Delegate=yes"] {
            assert!(app().iter().any(|given| given == option), "{option}");
        }
    }

    #[test]
    fn a_single_core_device_can_still_run_a_server() {
        let server = Server {
            name: "a".parse().unwrap(),
            workload: Workload::Site {
                folder: PathBuf::from("/srv/a"),
            },
            ram_bytes: 1,
            port: 1,
            on: true,
            public: None,
        };
        let options = start_options(&server, Path::new("/sayw"), 1, Path::new("/logs/a b.log"));
        assert!(options.contains(&OsString::from("--property=CPUQuota=80%")));
    }

    #[test]
    fn understands_what_systemd_reports() {
        let running = "ActiveState=active\nResult=success\nMemoryCurrent=1048576\n\
                       MemoryMax=268435456\nControlGroup=/user.slice/sayw.slice/sayw-a.service\n\
                       MainPID=4242\n";
        assert_eq!(
            read_status(running),
            Status {
                state: State::Running,
                ram_used_bytes: 1_048_576,
                ram_limit_bytes: Some(268_435_456),
                control_group: "/user.slice/sayw.slice/sayw-a.service".to_owned(),
                process: Some(4242),
            }
        );
        for (text, state) in [
            ("ActiveState=activating\nResult=success\n", State::Running),
            ("ActiveState=inactive\nResult=success\n", State::Stopped),
            ("ActiveState=failed\nResult=oom-kill\n", State::RanOutOfRam),
            ("ActiveState=failed\nResult=exit-code\n", State::Failed),
            ("", State::Stopped),
        ] {
            assert_eq!(read_status(text).state, state, "{text}");
        }
        let unlimited =
            read_status("ActiveState=active\nMemoryMax=infinity\nMemoryCurrent=[not set]\n");
        assert_eq!(unlimited.ram_limit_bytes, None);
        assert_eq!(unlimited.ram_used_bytes, 0);
    }
}
