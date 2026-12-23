//! Pairs devices with the `sayw` program and uses the connection between them. Needs a
//! systemd user session.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use common::{Device, address, get, no_other_servers, result};

/// A command that is still running.
struct Running {
    program: Child,
    output: BufReader<ChildStdout>,
}

impl Running {
    fn new(device: &Device, args: &[&str]) -> Self {
        let mut program = device
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let output = BufReader::new(program.stdout.take().unwrap());
        Self { program, output }
    }

    /// Waits for a line that holds this, and returns what comes after it.
    fn after(&mut self, text: &str) -> String {
        let mut seen = String::new();
        loop {
            let start = seen.len();
            let length = self.output.read_line(&mut seen).unwrap();
            assert_ne!(length, 0, "no {text:?} in {seen}");
            let line = seen.get(start..).unwrap_or_default();
            if let Some((_, rest)) = line.split_once(text) {
                return rest.trim().to_owned();
            }
        }
    }

    fn type_line(&mut self, text: &str) {
        let input = self.program.stdin.as_mut().unwrap();
        writeln!(input, "{text}").unwrap();
    }

    fn finish(mut self) -> Result<String, String> {
        let mut rest = String::new();
        self.output.read_to_string(&mut rest).unwrap();
        let mut output = self.program.wait_with_output().unwrap();
        output.stdout = rest.into_bytes();
        result(output)
    }
}

const CODE: &str = "sayw pair ";
const NUMBER: &str = "Type this number on your other device: ";

/// Pairs the devices the way a person does.
fn pair(shows_code: &Device, uses_code: &Device) {
    let mut one = Running::new(shows_code, &["pair"]);
    let mut two = Running::new(uses_code, &["pair", &one.after(CODE)]);
    one.type_line(&two.after(NUMBER));
    one.finish().unwrap();
    two.finish().unwrap();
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
    assert!(reply.contains("isn't running on laptop"), "{reply}");
    let text = phone.sayw(&["devices"]).unwrap();
    assert!(text.contains("stopped"), "{text}");
    let text = laptop.sayw(&["start", &laptop.server]).unwrap();
    assert!(text.contains("your paired devices can open it"), "{text}");
    assert!(get(&from_phone).unwrap().ends_with("on the laptop"));

    // A removed device is cut off at once, and can see why.
    laptop.sayw(&["unpair", "phone"]).unwrap();
    let reply = get(&from_phone).unwrap();
    assert!(!reply.contains("on the laptop"), "{reply}");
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
fn a_device_is_let_in_only_with_the_number_that_it_shows() {
    let (laptop, phone) = (Device::new("laptop"), Device::new("phone"));
    for typed in [&[""][..], &["no", "12345", "y"]] {
        let mut one = Running::new(&laptop, &["pair"]);
        let mut two = Running::new(&phone, &["pair", &one.after(CODE)]);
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
    let mut one = Running::new(&laptop, &["pair"]);
    drop(one.program.stdin.take());
    let mut two = Running::new(&phone, &["pair", &one.after(CODE)]);
    two.after(NUMBER);
    one.finish().unwrap_err();
    two.finish().unwrap_err();

    for device in [&laptop, &phone] {
        let text = device.sayw(&["devices"]).unwrap();
        assert!(
            !text.contains("laptop") && !text.contains("phone"),
            "{text}"
        );
        assert!(!device.service().is_running().unwrap());
    }
    let error = phone.sayw(&["pair", "sayw1nonsense"]).unwrap_err();
    assert!(error.contains("pairing code"), "{error}");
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
