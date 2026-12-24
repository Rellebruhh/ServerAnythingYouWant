//! Makes a server public, through the user's own Tailscale account.
//!
//! Each public server has a Tailscale of its own. That runs in a container which reaches
//! the internet and this one server, and nothing else on this device or at home.

use std::{ffi::OsString, path::Path, time::Duration};

use crate::{
    container::{self, ContainerError},
    network, numbers,
    server::{ImageName, ServerName},
    unit,
};

/// The most RAM that a public link may use. Visitors who are slow to read take most of it.
pub const RAM_BYTES: u64 = 256 << 20;

/// Tells Go, in which Tailscale is written, to tidy up well before that. The rest is for
/// the network of the container.
const RAM_FOR_TAILSCALE: &str = "GOMEMLIMIT=160MiB";

/// Where Tailscale keeps its key and its certificate, inside the container.
const STATE: &str = "/var/lib/tailscale";

/// Names the image with Tailscale.
const DOCKERFILE: &str = include_str!("../../../packaging/tailscale/Dockerfile");

/// Everything needed to run a public link.
#[derive(Debug, Clone, Copy)]
pub struct Link<'a> {
    /// The server's name.
    pub name: &'a ServerName,
    /// The server's port on this device.
    pub port: u16,
    /// The exact image of Tailscale to run.
    pub image_id: &'a str,
    /// The file for what Tailscale prints.
    pub log: &'a Path,
}

/// The image with Tailscale. Its name says exactly what is in it, so that nothing else
/// can take its place.
#[must_use]
pub fn image() -> Option<ImageName> {
    pinned(DOCKERFILE)
}

fn pinned(dockerfile: &str) -> Option<ImageName> {
    let image = dockerfile
        .lines()
        .find_map(|line| line.strip_prefix("FROM "))?;
    let (name, digest) = image.split_once('@')?;
    // The version is only there for people.
    let (name, _version) = name.rsplit_once(':')?;
    format!("{name}@{digest}").parse().ok()
}

/// The Podman name of a link's container, and of the place where its key is kept. The dot
/// keeps it apart from servers, whose names can't contain one.
#[must_use]
pub fn container_name(name: &ServerName) -> String {
    format!("sayw.public-{name}")
}

/// The systemd service name of a server's public link.
#[must_use]
pub fn service_name(name: &ServerName) -> String {
    format!("sayw.public-{name}.service")
}

/// The `systemd-run` options that start a public link. `program` is this program, and
/// `errors` is the file for its errors.
#[must_use]
pub fn start_options(
    link: &Link,
    program: &Path,
    cpu_cores: usize,
    errors: &Path,
) -> Vec<OsString> {
    let server = unit::service_name(link.name);
    let description = format!("Public link of {}", link.name);
    let service = service_name(link.name);
    let mut options = unit::limits(&service, &description, RAM_BYTES, cpu_cores, errors);
    options.extend(unit::HOLDS_CONTAINER.map(OsString::from));
    let mut log = OsString::from("--log=");
    log.push(link.log);
    options.extend([
        // Another program could take the port of a server that has stopped.
        format!("--property=BindsTo={server}").into(),
        format!("--property=After={server}").into(),
        // Soon after a crash, but less and less often if that doesn't help.
        "--property=Restart=on-failure".into(),
        "--property=RestartSec=1".into(),
        "--property=RestartSteps=8".into(),
        "--property=RestartMaxDelaySec=300".into(),
        "--".into(),
        program.into(),
        "internal-public".into(),
        format!("--port={}", link.port).into(),
        format!("--image-id={}", link.image_id).into(),
        log,
        "--".into(),
        link.name.as_str().into(),
    ]);
    options
}

/// The `podman` options that create a link's container without starting it.
#[must_use]
pub fn create_options(link: &Link) -> Vec<OsString> {
    let name = container_name(link.name);
    // Inside the container, the server's port leads to the server. No other port of this
    // device can be reached.
    let network = format!(",-T,{}", link.port);
    let numbers = numbers::chosen_by_podman();
    let mut options = container::create_options(&name, numbers, &network, link.log);
    options.extend([
        // It outlives the container, so that the address stays the same.
        format!("--volume={name}:{STATE}:U,noexec,nosuid,nodev").into(),
        format!("--env={RAM_FOR_TAILSCALE}").into(),
        // It couldn't reach the router anyway.
        "--env=TS_DISABLE_PORTMAPPER=1".into(),
        "--entrypoint=/usr/local/bin/tailscaled".into(),
        "--".into(),
        link.image_id.into(),
        // Needs no rights over the network of the container.
        "--tun=userspace-networking".into(),
        format!("--statedir={STATE}").into(),
        // Its records would tell Tailscale who visits the server.
        "--no-logs-no-support".into(),
    ]);
    options
}

/// Deletes the key and the certificate of a link. Another one gets a new address, and the
/// user has to sign in again.
///
/// # Errors
///
/// Returns an error if they are still in use, or can't be deleted.
pub fn delete_key(name: &ServerName) -> Result<(), ContainerError> {
    container::podman(["volume", "rm", "--force", &container_name(name)]).map(drop)
}

/// Runs a public link until it ends. Waits for a connection first, because it is of no
/// use without one.
///
/// # Errors
///
/// Returns an error if the link can't start safely or ends with an error.
pub fn run(link: &Link) -> Result<(), ContainerError> {
    network::wait(Path::new(network::ROUTES), Duration::MAX);
    let options = [create_options(link)];
    container::run(&container_name(link.name), options, "", link.log)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(name: &ServerName) -> Link<'_> {
        Link {
            name,
            port: 8300,
            image_id: "ab12",
            log: Path::new("/logs/my-site.tailscale.log"),
        }
    }

    fn text(options: Vec<OsString>) -> Vec<String> {
        let text = |option: OsString| option.into_string().unwrap();
        options.into_iter().map(text).collect()
    }

    fn container() -> Vec<String> {
        text(create_options(&link(&"my-site".parse().unwrap())))
    }

    fn service() -> Vec<String> {
        let (program, errors) = (Path::new("/usr/bin/sayw"), Path::new("/logs/a b.log"));
        text(start_options(
            &link(&"my-site".parse().unwrap()),
            program,
            4,
            errors,
        ))
    }

    #[test]
    fn the_image_is_pinned_to_its_exact_contents() {
        let image = image().unwrap();
        let digest = image.as_str().strip_prefix("ghcr.io/tailscale/tailscale@");
        let digest = digest.unwrap().strip_prefix("sha256:").unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest.bytes().all(|b| b.is_ascii_hexdigit()), "{digest}");

        for unclear in ["", "FROM alpine", "FROM alpine:3", "# FROM a:1@sha256:0"] {
            assert_eq!(pinned(unclear), None, "{unclear}");
        }
    }

    #[test]
    fn it_reaches_one_server_and_nothing_else_on_this_device() {
        let options = container();
        let networks: Vec<_> = options
            .iter()
            .filter(|option| option.starts_with("--network") || option.starts_with("--publish"))
            .collect();
        assert_eq!(networks, ["--network=pasta:--ipv4-only,-T,8300"]);
        // Its key and its certificate, and none of the user's files.
        let volumes: Vec<_> = options
            .iter()
            .filter(|option| option.starts_with("--volume") || option.starts_with("--mount"))
            .collect();
        assert_eq!(
            volumes,
            ["--volume=sayw.public-my-site:/var/lib/tailscale:U,noexec,nosuid,nodev"]
        );
    }

    #[test]
    fn it_gets_no_special_rights() {
        let options = container();
        for option in [
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--read-only",
            "--userns=auto",
            "--pids-limit=256",
            "--cgroups=split",
            "--pull=never",
            "--no-healthcheck",
            "--log-opt=max-size=1mb",
        ] {
            assert!(options.iter().any(|given| given == option), "{option}");
        }
        for option in &options {
            for risky in ["--privileged", "host", ".sock", "--device", "--cap-add"] {
                assert!(!option.contains(risky), "{option}");
            }
        }
    }

    #[test]
    fn tailscale_comes_last_and_tells_nobody_what_it_does() {
        let options = container();
        let end = options.iter().position(|option| option == "--").unwrap();
        assert_eq!(
            options[end + 1..],
            [
                "ab12",
                "--tun=userspace-networking",
                "--statedir=/var/lib/tailscale",
                "--no-logs-no-support",
            ]
        );
        assert!(options.contains(&"--entrypoint=/usr/local/bin/tailscaled".to_owned()));
    }

    #[test]
    fn it_gets_hard_limits() {
        let options = service();
        for limit in [
            "--unit=sayw.public-my-site.service",
            "--slice=sayw.slice",
            "--expand-environment=no",
            "--property=MemoryMax=268435456",
            "--property=MemorySwapMax=0",
            "--property=OOMPolicy=kill",
            "--property=TasksMax=512",
            "--property=CPUQuota=300%",
            "--property=StandardError=append:/logs/a b.log",
        ] {
            assert!(
                options.iter().any(|option| option == limit),
                "{limit}: {options:?}"
            );
        }
    }

    /// Otherwise another program that takes the port would become public.
    #[test]
    fn it_ends_with_its_server() {
        let options = service();
        for option in [
            "--property=BindsTo=sayw-my-site.service",
            "--property=After=sayw-my-site.service",
        ] {
            assert!(options.iter().any(|given| given == option), "{option}");
        }
    }

    #[test]
    fn it_comes_back_by_itself() {
        let options = service();
        for option in ["--property=Restart=on-failure", "--property=RestartSec=1"] {
            assert!(options.iter().any(|given| given == option), "{option}");
        }
    }

    /// See the test with the same name in `unit.rs`.
    #[test]
    fn systemd_starts_nothing_else_in_its_group() {
        let options = service();
        let command = |option: &&String| option.starts_with("--property=Exec");
        assert_eq!(options.iter().find(command), None);
        for option in ["--property=KillMode=mixed", "--property=Delegate=yes"] {
            assert!(options.iter().any(|given| given == option), "{option}");
        }
    }

    #[test]
    fn the_command_comes_last() {
        let options = service();
        let end = options.iter().position(|option| option == "--").unwrap();
        assert_eq!(
            options[end + 1..],
            [
                "/usr/bin/sayw",
                "internal-public",
                "--port=8300",
                "--image-id=ab12",
                "--log=/logs/my-site.tailscale.log",
                "--",
                "my-site"
            ]
        );
    }
}
