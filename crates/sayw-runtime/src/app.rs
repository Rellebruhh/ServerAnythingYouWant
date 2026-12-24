//! Runs an app from a container image.

use std::{ffi::OsString, path::Path};

use crate::{
    container::{self, ContainerError},
    server::{AppFolder, ServerName},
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
    /// The folders whose files stay when it stops.
    pub keeps: &'a [AppFolder],
    /// The file for what the app prints.
    pub log: &'a Path,
}

/// The Podman name of a server's container.
#[must_use]
pub fn container_name(name: &ServerName) -> String {
    format!("sayw-{name}")
}

/// What the Podman names of all volumes with files of an app start with. The dots keep them
/// apart from those of other apps, whose names can't contain one.
fn volumes_of(name: &ServerName) -> String {
    format!("sayw.files-{name}.")
}

/// The `podman` options that create an app's container without starting it.
#[must_use]
pub fn create_options(app: &App) -> Vec<OsString> {
    let mut options = container::create_options(&container_name(app.name), "", app.log);
    let volumes = volumes_of(app.name);
    // Podman makes a volume the first time, with the files that the image has there. Each
    // start gives the app other user numbers, so its files get them too.
    options.extend(app.keeps.iter().zip(1_u32..).map(|(folder, number)| {
        format!("--volume={volumes}{number}:{folder}:U,nosuid,nodev").into()
    }));
    options.extend([
        format!("--publish=127.0.0.1:{}:{}/tcp", app.port, app.app_port).into(),
        "--".into(),
        app.image_id.into(),
    ]);
    options
}

/// The volumes with files of an app, or of an earlier one with the same name.
///
/// # Errors
///
/// Returns an error if Podman can't be asked.
pub fn volumes(name: &ServerName) -> Result<Vec<String>, ContainerError> {
    let start = volumes_of(name).replace('.', "\\.");
    let filter = format!("--filter=name=^{start}[0-9]+$");
    let volumes = container::podman(["volume", "ls", "--quiet", &filter])?;
    Ok(volumes.lines().map(str::to_owned).collect())
}

/// Deletes all files that an app has saved. It must not be running.
///
/// # Errors
///
/// Returns an error if they are still in use, or can't be deleted.
pub fn delete_files(name: &ServerName) -> Result<(), ContainerError> {
    let volumes = volumes(name)?;
    if volumes.is_empty() {
        return Ok(());
    }
    let remove = ["volume", "rm", "--force", "--"].map(str::to_owned);
    container::podman(remove.into_iter().chain(volumes)).map(drop)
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
        options_with(&[])
    }

    fn options_with(keeps: &[AppFolder]) -> Vec<String> {
        let app = App {
            name: &"my-app".parse().unwrap(),
            image_id: "ab12",
            port: 8301,
            app_port: 8080,
            keeps,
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

    /// None of them is a folder of this device.
    #[test]
    fn an_app_gets_a_volume_of_its_own_for_each_folder_that_it_keeps() {
        let keeps = ["/data", "/config"].map(|folder| folder.parse().unwrap());
        let options = options_with(&keeps);
        let volumes = options
            .iter()
            .filter(|option| option.contains("volume") || option.contains("mount"));
        assert_eq!(
            volumes.collect::<Vec<_>>(),
            [
                "--volume=sayw.files-my-app.1:/data:U,nosuid,nodev",
                "--volume=sayw.files-my-app.2:/config:U,nosuid,nodev",
            ]
        );
        assert!(options.ends_with(&["--".to_owned(), "ab12".to_owned()]));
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
