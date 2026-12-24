//! Logs out, comes back and replaces the program while servers run. Needs a systemd user
//! session.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    fs,
    os::unix::process::CommandExt,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use common::{Device, Image, PAGE, Running, address, get, no_other_servers, process_of};
use sayw_runtime::{server::Server, store::Store};

#[test]
fn servers_that_were_on_start_again() {
    let device = Device::new("restart");
    let address = device.run_site("still here");
    let _turn = no_other_servers();
    device.log_out();
    assert!(get(&address).is_err());

    device.sayw(&["internal-resume"]).unwrap();
    assert!(get(&address).unwrap().ends_with("still here"));
    let server = process_of(&format!("sayw-{}.service", device.server));
    device.sayw(&["internal-resume"]).unwrap();
    let after = process_of(&format!("sayw-{}.service", device.server));
    assert_eq!(server, after, "it was running already");

    // The user turned it off, so it stays off.
    device.sayw(&["stop", &device.server]).unwrap();
    device.sayw(&["internal-resume"]).unwrap();
    assert!(get(&address).is_err());

    device.sayw(&["start", &device.server]).unwrap();
    device.log_out();
    device.sayw(&["internal-resume"]).unwrap();
    assert!(get(&address).unwrap().ends_with("still here"));
}

#[test]
fn a_server_that_is_stopped_while_it_comes_back_stays_off() {
    let device = Device::new("undecided");
    let address = device.run_site("not wanted");
    let _turn = no_other_servers();
    for step in 0..12 {
        device.log_out();
        thread::scope(|scope| {
            scope.spawn(|| device.sayw(&["internal-resume"]).ok());
            thread::sleep(Duration::from_millis(step * 10));
            device.sayw(&["stop", &device.server]).unwrap();
        });
        assert!(get(&address).is_err(), "stopped after {step}0 ms");
        device.sayw(&["internal-resume"]).unwrap();
        assert!(get(&address).is_err(), "stopped after {step}0 ms");
        device.sayw(&["start", &device.server]).unwrap();
    }
}

#[test]
fn a_server_stops_at_once_even_if_another_command_is_busy() {
    let device = Device::new("busy");
    let address = device.run_site("wait for me");
    let servers = Store::<Server>::open(&device.state.path().join("sayw/servers")).unwrap();
    let lock = servers.lock().unwrap();
    let stop = Running::new(&mut device.command(&["stop", &device.server]));
    let started = Instant::now();
    while get(&address).is_ok() {
        assert!(started.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(50));
    }
    drop(lock);
    stop.finish().unwrap();
    device.sayw(&["internal-resume"]).unwrap();
    assert!(get(&address).is_err());
}

/// The user has decided, so there is nothing left to complain about.
#[test]
fn a_server_that_has_failed_can_be_turned_off() {
    let device = Device::new("failed");
    device.run_site("ouch");
    let server = process_of(&format!("sayw-{}.service", device.server));
    let kill = Command::new("kill").args(["-KILL", server.trim()]).status();
    assert!(kill.unwrap().success());
    let started = Instant::now();
    while !device.sayw(&["list"]).unwrap().contains("failed ") {
        assert!(started.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(50));
    }
    device.sayw(&["stop", &device.server]).unwrap();
    let list = device.sayw(&["list"]).unwrap();
    assert!(list.contains("stopped"), "{list}");
}

#[test]
fn a_server_that_cannot_start_again_says_why() {
    let device = Device::new("broken");
    let address = device.run_site("my page");
    let _turn = no_other_servers();
    device.log_out();
    let (site, elsewhere) = (
        device.state.path().join("site"),
        device.state.path().join("elsewhere"),
    );
    fs::rename(&site, &elsewhere).unwrap();
    // One damaged file must not keep the others from starting.
    let damaged = device.state.path().join("sayw/servers/a.json");
    fs::write(&damaged, "nonsense").unwrap();

    let error = device.sayw(&["internal-resume"]).unwrap_err();
    assert!(error.contains(&device.server), "{error}");
    assert!(error.contains("a.json"), "{error}");
    fs::remove_file(&damaged).unwrap();
    let list = device.sayw(&["list"]).unwrap();
    assert!(list.contains("didn't start"), "{list}");

    // The user never turned it off, so it gets another chance.
    fs::rename(&elsewhere, &site).unwrap();
    device.sayw(&["internal-resume"]).unwrap();
    assert!(get(&address).unwrap().ends_with("my page"));
    let list = device.sayw(&["list"]).unwrap();
    assert!(list.contains("running"), "{list}");
}

#[test]
fn a_website_moves_to_a_newer_program() {
    let device = Device::with_own_program("upgrade");
    let address = device.run_site("same page");
    let service = format!("sayw-{}.service", device.server);
    let _turn = no_other_servers();
    let before = process_of(&service);
    device.sayw(&["internal-resume"]).unwrap();
    assert_eq!(process_of(&service), before, "nothing has changed");

    device.replace_program();
    device.sayw(&["internal-resume"]).unwrap();
    assert_ne!(process_of(&service), before);
    assert!(get(&address).unwrap().ends_with("same page"));

    // It works with the old program, but wouldn't start with the new one.
    let before = process_of(&service);
    device.replace_program();
    let site = device.state.path().join("site");
    fs::rename(&site, device.state.path().join("elsewhere")).unwrap();
    device.sayw(&["internal-resume"]).unwrap_err();
    assert_eq!(process_of(&service), before);
}

/// Stopping an app loses the files that it has saved.
#[test]
#[ignore = "needs Podman"]
fn an_app_starts_again_but_an_upgrade_does_not_stop_it() {
    let device = Device::with_own_program("app");
    let image = Image::new(&device.server, PAGE);
    let _turn = no_other_servers();
    let options = ["--app", &image.name, "--ram", "256MB"];
    let text = device
        .sayw(&[&["run", &device.server], &options[..]].concat())
        .unwrap();
    let address = address(&text);
    let service = format!("sayw-{}.service", device.server);
    let before = process_of(&service);
    device.replace_program();
    device.sayw(&["internal-resume"]).unwrap();
    assert_eq!(process_of(&service), before);

    device.log_out();
    assert!(get(address).is_err());
    device.sayw(&["internal-resume"]).unwrap();
    assert!(get(address).unwrap().ends_with("<h1>My app</h1>"));
}

/// Someone closes the terminal while the app is still stopping.
#[test]
#[ignore = "needs Podman"]
fn an_app_stays_off_even_if_the_command_is_closed_halfway() {
    let device = Device::new("hasty");
    let slow = "trap 'sleep 3; exit 0' TERM; httpd -f -p 8080 -h /www & wait";
    let image = Image::new(&device.server, slow);
    let _turn = no_other_servers();
    let options = ["--app", &image.name, "--ram", "256MB"];
    let text = device
        .sayw(&[&["run", &device.server], &options[..]].concat())
        .unwrap();
    let address = address(&text);
    let mut stop = device.command(&["stop", &device.server]);
    let stop = Running::new(stop.process_group(0));
    thread::sleep(Duration::from_secs(1));
    assert!(get(address).is_ok(), "it takes longer to stop");
    stop.signal("KILL");
    stop.finish().unwrap_err();

    let started = Instant::now();
    while get(address).is_ok() {
        assert!(started.elapsed() < Duration::from_secs(20));
        thread::sleep(Duration::from_millis(100));
    }
    device.sayw(&["internal-resume"]).unwrap();
    assert!(get(address).is_err());
}

/// Without a network, an app might never learn whom to ask for names.
#[test]
#[ignore = "needs Podman"]
fn an_app_waits_for_the_network_and_a_website_does_not() {
    let device = Device::new("early");
    let site = device.run_site("already here");
    let app = format!("{}-app", device.server);
    let image = Image::new(&app, PAGE);
    let _turn = no_other_servers();
    let options = ["run", &app, "--app", &image.name, "--ram", "256MB"];
    let text = device.sayw(&options).unwrap();
    let address = address(&text);
    device.log_out();

    // The kernel's list of routes, on a device that isn't connected yet.
    let routes = device.state.path().join("routes");
    let header = "Iface Destination Gateway Flags RefCnt Use Metric Mask MTU Window IRTT\n";
    fs::write(&routes, header).unwrap();
    let options = ["internal-resume", "--routes", routes.to_str().unwrap()];
    let resume = Running::new(&mut device.command(&options));
    let started = Instant::now();
    while get(&site).is_err() {
        assert!(started.elapsed() < Duration::from_secs(10));
        thread::sleep(Duration::from_millis(50));
    }
    thread::sleep(Duration::from_secs(2));
    assert!(get(address).is_err(), "it didn't wait");
    let way_out = "home 00000000 014DA8C0 0003 0 0 0 00000000 0 0 0\n";
    fs::write(&routes, format!("{header}{way_out}")).unwrap();
    resume.finish().unwrap();
    assert!(get(address).unwrap().ends_with("<h1>My app</h1>"));
}
