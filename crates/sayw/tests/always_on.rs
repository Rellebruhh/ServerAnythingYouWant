//! Keeps servers on while nobody is logged in.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use common::{Device, Login, result};

#[test]
fn servers_can_stay_on_when_their_user_logs_out() {
    let (device, login) = (Device::new("stays-on"), Login::new());
    let sayw = |args: &[&str]| {
        let mut command = device.command(args);
        result(login.stand_in(&mut command).output().unwrap())
    };
    // Nothing would start the servers again.
    for args in [&["always-on"][..], &["always-on", "on"]] {
        let error = sayw(args).unwrap_err();
        assert!(error.contains("package"), "{error}");
    }
    assert!(!login.lingers());

    login.install();
    let off = sayw(&["always-on"]).unwrap();
    assert!(off.contains("stop when you log out"), "{off}");
    let on = sayw(&["always-on", "on"]).unwrap();
    assert!(on.contains("stay on when you log out"), "{on}");
    assert!(login.lingers());
    assert_eq!(sayw(&["always-on"]).unwrap(), on);
    assert_eq!(sayw(&["always-on", "off"]).unwrap(), off);
    assert!(!login.lingers());
    sayw(&["always-on", "maybe"]).unwrap_err();

    login.refuse();
    let error = sayw(&["always-on", "on"]).unwrap_err();
    assert!(error.contains("Access denied"), "{error}");
}

#[test]
fn a_new_server_says_that_it_stops_when_its_user_logs_out() {
    let (device, login) = (Device::new("goes-off"), Login::new());
    let _turn = common::no_other_servers();
    let run = |args: &[&str]| {
        let mut command = device.command(args);
        result(login.stand_in(&mut command).output().unwrap()).unwrap()
    };
    let site = device.site("hello");
    let text = run(&["run", &device.server, &site, "--ram", "128MB"]);
    assert!(!text.contains("log out"), "nothing starts it again: {text}");

    login.install();
    run(&["stop", &device.server]);
    let text = run(&["start", &device.server]);
    assert!(text.contains("stops when you log out"), "{text}");
    assert!(text.contains("sayw always-on on"), "{text}");

    run(&["always-on", "on"]);
    run(&["stop", &device.server]);
    let text = run(&["start", &device.server]);
    assert!(!text.contains("log out"), "{text}");
}
