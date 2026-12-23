//! Pairs devices with the `sayw` program and uses the connection between them. Needs a
//! systemd user session.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use common::{
    CODE, Device, NUMBER, QUESTION, Running, address, get, get_as, no_other_servers, process_of,
};

/// Pairs two devices of a test.
fn pair(shows_code: &Device, uses_code: &Device) {
    common::pair(
        |args| shows_code.command(args),
        |args| uses_code.command(args),
    );
}

#[test]
fn paired_devices_can_open_each_others_servers() {
    let (laptop, phone) = (Device::new("laptop"), Device::new("phone"));
    let text = phone.sayw(&["devices"]).unwrap();
    assert!(text.contains("sayw pair"), "{text}");
    let own_address = laptop.run_site("on the laptop");

    pair(&laptop, &phone);
    let text = phone.devices_until(|text| text.contains("http://"));
    assert!(
        text.contains("laptop") && text.contains("connected"),
        "{text}"
    );
    let from_phone = address(&text).to_owned();
    let expected = format!("laptop--{}.localhost:", laptop.server);
    assert!(from_phone.starts_with(&expected), "{from_phone}");
    assert_ne!(from_phone, own_address);
    assert!(get(&from_phone).unwrap().ends_with("on the laptop"));

    // It works in the other direction too, whoever showed the code.
    phone.run_site("on the phone");
    let text = laptop.devices_until(|text| text.contains("http://"));
    assert!(get(address(&text)).unwrap().ends_with("on the phone"));

    // A stopped server says so, and comes back at the same address.
    let _turn = no_other_servers();
    laptop.sayw(&["stop", &laptop.server]).unwrap();
    let reply = get(&from_phone).unwrap();
    assert!(reply.contains("isn't running on laptop"));
    let text = phone.sayw(&["devices"]).unwrap();
    assert!(text.contains("stopped"), "{text}");
    let text = laptop.sayw(&["start", &laptop.server]).unwrap();
    assert!(text.contains("your paired devices can open it"), "{text}");
    assert!(get(&from_phone).unwrap().ends_with("on the laptop"));

    // A removed device is cut off at once, and can see why.
    laptop.sayw(&["unpair", "phone"]).unwrap();
    let reply = get(&from_phone).unwrap();
    assert!(!reply.contains("on the laptop"));
    phone.devices_until(|text| text.contains("no longer knows this device"));
    // Nothing keeps running for no one.
    assert!(!laptop.service().is_running().unwrap());
    let text = laptop.sayw(&["devices"]).unwrap();
    assert!(!text.contains("phone"), "{text}");
    laptop.sayw(&["stop", &laptop.server]).unwrap();
    let text = laptop.sayw(&["start", &laptop.server]).unwrap();
    assert!(text.contains("Only this device can open it"), "{text}");
    phone.sayw(&["unpair", "laptop"]).unwrap();
    assert!(!phone.service().is_running().unwrap());
    let error = phone.sayw(&["unpair", "laptop"]).unwrap_err();
    assert!(error.contains("no paired device called laptop"), "{error}");
}

#[test]
fn the_connection_comes_back_and_moves_to_a_newer_program() {
    let (laptop, phone) = (Device::with_own_program("laptop"), Device::new("phone"));
    pair(&laptop, &phone);
    let connected = |text: &str| text.contains(" is connected");
    phone.devices_until(connected);
    laptop.log_out();
    phone.devices_until(|text| !connected(text));
    laptop.sayw(&["internal-resume"]).unwrap();
    phone.devices_until(connected);

    let control = laptop.service().control().unwrap();
    let name = control.parent().unwrap().file_name().unwrap();
    let service = format!("{}.service", name.to_str().unwrap());
    let before = process_of(&service);
    laptop.sayw(&["devices"]).unwrap();
    assert_eq!(process_of(&service), before, "nothing has changed");
    laptop.replace_program();
    laptop.sayw(&["devices"]).unwrap();
    assert_ne!(process_of(&service), before);
    phone.devices_until(connected);
}

/// The devices of one person are paired, not of everyone who has an account on them.
#[test]
#[ignore = "needs Podman"]
fn another_user_of_a_device_cannot_open_the_servers_of_paired_devices() {
    let (laptop, phone) = (Device::new("laptop"), Device::new("phone"));
    laptop.run_site("on the laptop");
    pair(&laptop, &phone);
    let text = phone.devices_until(|text| text.contains("http://"));
    let from_phone = address(&text);
    assert!(get_as(0, from_phone).ends_with("on the laptop"));
    assert_eq!(get_as(1000, from_phone), "");
}

#[test]
fn a_device_is_let_in_only_with_the_number_that_it_shows() {
    let (laptop, phone) = (Device::new("laptop"), Device::new("phone"));
    for typed in [&[""][..], &["no", "12345", "y"]] {
        let mut one = Running::new(&mut laptop.command(&["pair"]));
        let mut two = Running::new(&mut phone.command(&["pair", &one.after(CODE)]));
        assert_eq!(two.after(NUMBER).len(), 4);
        for line in typed {
            one.type_line(line);
        }
        let error = one.finish().unwrap_err();
        assert!(error.contains("isn't paired"), "{error}");
        let error = two.finish().unwrap_err();
        assert!(error.contains("didn't allow it"), "{error}");
    }

    // Nobody is there to type anything.
    let mut one = Running::new(&mut laptop.command(&["pair"]));
    one.end_input();
    let mut two = Running::new(&mut phone.command(&["pair", &one.after(CODE)]));
    two.after(NUMBER);
    one.finish().unwrap_err();
    two.finish().unwrap_err();

    no_device_is_paired(&[&laptop, &phone]);
    let error = phone.sayw(&["pair", "sayw1nonsense"]).unwrap_err();
    assert!(error.contains("pairing code"), "{error}");
}

fn no_device_is_paired(devices: &[&Device]) {
    for device in devices {
        let text = device.sayw(&["devices"]).unwrap();
        assert!(text.contains("No device is paired"), "{text}");
        assert!(!device.service().is_running().unwrap());
    }
}

#[test]
fn whoever_uses_a_code_has_to_agree_as_well() {
    let (laptop, phone) = (Device::new("laptop"), Device::new("phone"));
    for typed in [Some(""), Some("no"), Some("1234"), None] {
        let mut one = Running::new(&mut laptop.command(&["pair"]));
        let mut two = Running::new(&mut phone.command(&["pair", &one.after(CODE)]));
        one.type_line(&two.after(NUMBER));
        one.after("That is the right number.");
        two.after(QUESTION);
        match typed {
            Some(typed) => two.type_line(typed),
            None => two.end_input(),
        }
        let error = two.finish().unwrap_err();
        assert!(error.contains("laptop isn't paired"), "{error}");
        let error = one.finish().unwrap_err();
        assert!(error.contains("didn't allow it"), "{error}");
    }
    no_device_is_paired(&[&laptop, &phone]);
}

/// The main process of a device's connection service.
fn process(device: &Device) -> PathBuf {
    let control = device.service().control().unwrap();
    let service = control.parent().unwrap().file_name().unwrap();
    let service = format!("{}.service", service.to_str().unwrap());
    let options = ["--user", "show", "--value", "--property=MainPID", &service];
    let output = Command::new("systemctl").args(options).output().unwrap();
    let id = String::from_utf8(output.stdout).unwrap();
    Path::new("/proc").join(id.trim())
}

#[test]
fn the_connection_survives_a_crash() {
    let (laptop, phone) = (Device::new("laptop"), Device::new("phone"));
    laptop.run_site("still here");
    pair(&laptop, &phone);
    let text = phone.devices_until(|text| text.contains("http://"));
    let from_phone = address(&text).to_owned();

    for device in [&laptop, &phone] {
        let before = process(device);
        let id = before.file_name().unwrap();
        assert!(
            Command::new("kill")
                .arg("-9")
                .arg(id)
                .status()
                .unwrap()
                .success()
        );
        let started = Instant::now();
        while !get(&from_phone).is_ok_and(|reply| reply.ends_with("still here")) {
            assert!(started.elapsed() < Duration::from_secs(20));
            thread::sleep(Duration::from_millis(100));
        }
        assert_ne!(process(device), before);
    }
}

#[test]
fn a_damaged_list_of_devices_lets_nobody_in() {
    let (laptop, phone) = (Device::new("laptop"), Device::new("phone"));
    laptop.run_site("on the laptop");
    pair(&laptop, &phone);
    let text = phone.devices_until(|text| text.contains("http://"));
    let from_phone = address(&text).to_owned();
    assert!(get(&from_phone).unwrap().ends_with("on the laptop"));

    let list = laptop.state.path().join("sayw/link/devices");
    fs::write(list.join("tablet.json"), "{").unwrap();
    // The phone can still be removed. What is left can't be read, so nobody gets in.
    let error = laptop.sayw(&["unpair", "phone"]).unwrap_err();
    assert!(error.contains("damaged"), "{error}");
    assert!(!list.join("phone.json").exists());
    assert!(!get(&from_phone).is_ok_and(|reply| reply.contains("on the laptop")));
    let error = laptop.sayw(&["devices"]).unwrap_err();
    assert!(error.contains("damaged"), "{error}");
}

#[test]
fn the_service_holds_itself_to_its_limits() {
    let (laptop, phone) = (Device::new("laptop"), Device::new("phone"));
    pair(&laptop, &phone);
    phone.devices_until(|text| text.contains("connected"));
    let process = process(&phone);
    let read = |file: &Path| fs::read_to_string(file).unwrap();
    // Every thread, because a limit can be for one of them only.
    for thread in fs::read_dir(process.join("task")).unwrap() {
        let status = read(&thread.unwrap().path().join("status"));
        for limit in ["NoNewPrivs:\t1", "Seccomp:\t2", "CapEff:\t0000000000000000"] {
            assert!(status.contains(limit), "{limit}: {status}");
        }
    }
    let group = read(&process.join("cgroup"));
    let (_, group) = group.trim().split_once("::/").unwrap();
    let group = Path::new("/sys/fs/cgroup").join(group);
    assert_eq!(read(&group.join("memory.max")).trim(), "134217728");
    assert_eq!(read(&group.join("memory.swap.max")).trim(), "0");
    let used: u64 = read(&group.join("memory.current")).trim().parse().unwrap();
    println!("RAM in use: {} KB", used / 1024);
}
