//! Runs an app from a container image.

use std::{ffi::OsString, path::Path};

use crate::{
    container::{self, ContainerError},
    server::ServerName,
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

/// The Podman name of a server's container.
#[must_use]
pub fn container_name(name: &ServerName) -> String {
    format!("sayw-{name}")
}

/// The `podman` options that create an app's container without starting it.
#[must_use]
pub fn create_options(app: &App) -> Vec<OsString> {
    let mut options = container::create_options(&container_name(app.name), "", app.log);
    options.extend([
        format!("--publish=127.0.0.1:{}:{}/tcp", app.port, app.app_port).into(),
        "--".into(),
        app.image_id.into(),
    ]);
    options
}

/// Runs an app until it ends. It starts only once it is cut off from the home
/// network.
///
/// # Errors
///
/// Returns an error if the app can't start safely or ends with an error.
pub fn run(app: &App) -> Result<(), ContainerError> {
    container::run(&container_name(app.name), create_options(app), app.log)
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
}
