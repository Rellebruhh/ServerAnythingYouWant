//! Runs an app from a container image.

use std::{ffi::OsString, path::Path};

use crate::{
    container::{self, ContainerError},
    numbers,
    options::AppOptions,
    server::{AppFolder, ServerName},
};

/// Where programs note that they are running. It belongs to "root" otherwise.
const RUN: &str = "/run";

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
    /// How to run it, besides what its image says.
    pub options: &'a AppOptions,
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

/// The `podman` options that create an app's container without starting it. `numbers` are
/// those for its user numbers.
#[must_use]
pub fn create_options(app: &App, numbers: Vec<String>) -> Vec<OsString> {
    let name = container_name(app.name);
    let mut options = container::create_options(&name, numbers, "", app.log);
    // The ports belong to its own network, so this gives it no rights on this device. Most
    // images are made for port 80, which only "root" may use otherwise.
    options.push("--sysctl=net.ipv4.ip_unprivileged_port_start=0".into());
    let volumes = volumes_of(app.name);
    // Podman makes a volume the first time, with the files that the image has there. They, and
    // those of a copy that the user has brought back, get the user numbers of the app.
    options.extend(app.keeps.iter().zip(1_u32..).map(|(folder, number)| {
        format!("--volume={volumes}{number}:{folder}:U,nosuid,nodev").into()
    }));
    let mut temp: Vec<_> = app.options.temp.iter().map(AppFolder::as_str).collect();
    if app.options.user.is_some() && !temp.contains(&RUN) {
        temp.push(RUN);
    }
    // They belong to the user that the app runs as, but not what the image has inside them.
    options.extend(
        temp.iter()
            .map(|folder| format!("--tmpfs={folder}:rw,nosuid,nodev,U").into()),
    );
    if let Some(user) = &app.options.user {
        options.push(format!("--user={user}").into());
    }
    if !app.options.settings.is_empty() {
        options.push("--env-file=/dev/stdin".into());
    }
    options.extend([
        format!("--publish=127.0.0.1:{}:{}/tcp", app.port, app.app_port).into(),
        "--".into(),
        app.image_id.into(),
    ]);
    options.extend(app.options.arguments.iter().map(OsString::from));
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

/// Deletes the files that an app has saved, except those in the first `kept` of its folders.
/// The others must not be in use.
///
/// # Errors
///
/// Returns an error if they can't be deleted.
pub fn delete_files(name: &ServerName, kept: usize) -> Result<(), ContainerError> {
    let start = volumes_of(name);
    let is_kept = |volume: &String| {
        let number = volume.strip_prefix(&start).map(str::parse::<usize>);
        matches!(number, Some(Ok(number)) if number <= kept)
    };
    let mut volumes = volumes(name)?;
    volumes.retain(|volume| !is_kept(volume));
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
    let user = if let Some(user) = &app.options.user {
        user.to_string()
    } else {
        let about = ["image", "inspect", "--format={{.Config.User}}", "--"];
        container::podman(about.into_iter().chain([app.image_id]))?
    };
    // The image may use other numbers. Podman notices that before the app runs.
    let share = numbers::share(app.port, &user);
    let numbers = share.into_iter().chain([numbers::chosen_by_podman()]);
    let options = numbers.map(|numbers| create_options(app, numbers));
    let settings = app.options.settings_file();
    container::run(&container_name(app.name), options, &settings, app.log)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options() -> Vec<String> {
        options_with(&[], &AppOptions::default())
    }

    fn options_with(keeps: &[AppFolder], more: &AppOptions) -> Vec<String> {
        let app = App {
            name: &"my-app".parse().unwrap(),
            image_id: "ab12",
            port: 8301,
            app_port: 8080,
            keeps,
            options: more,
            log: Path::new("/logs/a b.log"),
        };
        let options = create_options(&app, vec!["--userns=auto".to_owned()]);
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
            "--sysctl=net.ipv4.ip_unprivileged_port_start=0",
            "--no-healthcheck",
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
        let options = options_with(&keeps, &AppOptions::default());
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
    fn an_app_may_write_to_temporary_folders_until_it_stops() {
        let more = AppOptions {
            temp: vec!["/cache".parse().unwrap()],
            ..AppOptions::default()
        };
        let options = options_with(&[], &more);
        let folders = options.iter().filter(|option| option.contains("tmpfs"));
        let wanted = ["--tmpfs=/cache:rw,nosuid,nodev,U"];
        assert_eq!(folders.collect::<Vec<_>>(), wanted);
    }

    #[test]
    fn an_app_can_run_as_another_user() {
        let more = AppOptions {
            user: Some("33:33".parse().unwrap()),
            ..AppOptions::default()
        };
        let options = options_with(&[], &more);
        // Programs note there that they are running, and it belongs to "root" otherwise.
        for option in ["--user=33:33", "--tmpfs=/run:rw,nosuid,nodev,U"] {
            assert!(options.iter().any(|given| given == option), "{option}");
        }
        // Podman refuses to use a folder twice.
        let more = AppOptions {
            temp: vec!["/run".parse().unwrap()],
            ..more
        };
        let options = options_with(&[], &more);
        let folders = options.iter().filter(|option| option.contains("tmpfs"));
        assert_eq!(folders.count(), 1);
    }

    /// Everyone on this device can read the command lines of others.
    #[test]
    fn the_settings_of_an_app_show_in_no_command_line() {
        let from_input = |options: &[String]| options.contains(&"--env-file=/dev/stdin".to_owned());
        let more = AppOptions {
            settings: vec!["KEY=hidden value".parse().unwrap()],
            ..AppOptions::default()
        };
        let options = options_with(&[], &more);
        let shown = |option: &&String| option.contains("KEY") || option.contains("hidden");
        assert_eq!(options.iter().find(shown), None);
        assert!(from_input(&options));
        assert!(!from_input(&options_with(&[], &AppOptions::default())));
    }

    #[test]
    fn what_an_app_is_told_can_not_be_read_as_options() {
        let more = AppOptions {
            arguments: vec!["serve".to_owned(), "--privileged".to_owned()],
            ..AppOptions::default()
        };
        let options = options_with(&[], &more);
        let end = options.iter().position(|option| option == "--").unwrap();
        assert_eq!(options[end + 1..], ["ab12", "serve", "--privileged"]);
    }

    #[test]
    fn the_exact_image_comes_last() {
        let options = options();
        assert_eq!(options.first().unwrap(), "create");
        assert!(options.ends_with(&["--".to_owned(), "ab12".to_owned()]));
    }
}
