//! Starts the real Tailscale, as far as that goes without an account. This shows that it
//! still works in our container, behind our firewall and with our options.
//!
//! Needs what the tests of `public.rs` need, and the internet, from where it downloads
//! about 70 MB. So it runs only when asked: `cargo test --test tailscale -- --ignored`.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{fs, os::unix::process::CommandExt, process::Command};

use common::{Device, Running, result, systemctl};

const SIGN_IN: &str = "https://login.tailscale.com/a/";

#[test]
#[ignore = "downloads Tailscale"]
fn the_real_tailscale_asks_the_user_to_sign_in() {
    let device = Device::new("real");
    device.run_site("almost public");
    let begin = || {
        let mut publish = device.command(&["publish", &device.server]);
        // All other tests stay away from the real one.
        publish.env_remove("SAYW_TAILSCALE_IMAGE");
        let mut publish = Running::new(publish.process_group(0));
        publish.type_line(&device.server);
        // Whoever has the rest of it could sign in, so no message may show it.
        let page = publish.after(SIGN_IN);
        assert!(page.len() > 8, "it has only {} letters", page.len());
        publish
    };

    let publish = begin();
    let container = format!("sayw.public-{}", device.server);
    let version = Command::new("podman")
        .args(["exec", &container, "tailscale", "version"])
        .output();
    let version = result(version.unwrap()).unwrap();
    let version = version.lines().next().unwrap();
    let dockerfile = include_str!("../../../packaging/tailscale/Dockerfile");
    let tag = format!(":v{version}@");
    assert!(dockerfile.contains(&tag), "it is really {version}");

    let service = format!("{container}.service");
    let group = systemctl(&["show", "--property=ControlGroup", "--value", &service]);
    let details = fs::read_to_string(format!("/sys/fs/cgroup{}/memory.stat", group.trim()));
    let details = details.unwrap();
    let held = details.lines().find_map(|line| line.strip_prefix("anon "));
    let held = held.unwrap().parse::<u64>().unwrap() >> 20;
    println!("Tailscale {version} holds {held} MB of RAM before anyone has signed in");
    assert!(held < 100, "its limit is 256 MB");

    publish.signal("INT");
    let error = publish.finish().unwrap_err();
    assert!(error.contains("you cancelled it"), "{error}");
    let list = device.sayw(&["list"]).unwrap();
    assert!(!list.contains("public"), "{list}");

    // It is on this device now, so nothing is downloaded any more.
    let publish = begin();
    publish.signal("INT");
    let error = publish.finish().unwrap_err();
    assert!(!error.contains("pull"), "{error}");
}
