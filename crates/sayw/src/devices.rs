//! The commands for paired devices.

use std::{
    error::Error,
    io::{self, Read},
    time::Duration,
};

use sayw_net::{
    code::PairingCode,
    device::DeviceName,
    identity::ThisDevice,
    link::{DeviceState, DeviceStatus},
    network::Networks,
    pairing::{Introduction, LIFETIME, Met, Offer, join},
    qr,
    speed::{Delay, Speed},
};

use crate::{
    link::{Devices, DevicesError},
    pairing::{Question, Verdict},
    servers::Answer,
    terminal::{line, room, say, wait_for},
};

/// Pairs this device with another one. Without a code, this one shows a code.
pub fn pair(code: Option<&PairingCode>) -> Answer {
    let devices = Devices::open()?;
    let me = devices.this_device()?;
    let networks = devices.networks();
    let met = wait_for(async {
        match code {
            None => offer(&me, networks).await,
            Some(code) => accept(&me, code, networks).await,
        }
    })??;
    let name = devices.add(met)?.name;
    Ok(if devices.wait_for(&name, Duration::from_secs(5))? {
        format!("{name} is paired and connected. See its servers with: sayw devices")
    } else {
        format!("{name} is paired, but it isn't connected yet. Check again with: sayw devices")
    })
}

async fn offer(me: &ThisDevice, networks: Networks) -> Result<Met, Box<dyn Error>> {
    let offer = Offer::new(me, networks, LIFETIME).await?;
    say(&format!(
        "On your other device, run:\n\n  sayw pair {}\n\n\
         The code works once, within 5 minutes. Don't share it with anyone.",
        offer.code()
    ));
    if let Some((columns, rows)) = room() {
        let picture = qr::draw(offer.code(), columns, rows);
        let picture = picture.map_or_else(
            || "\nTo scan it with a phone, enlarge this window and run this again.".to_owned(),
            |picture| {
                format!(
                    "\nOn a phone, press \"Pair device\" in the app and scan this:\n\n{picture}"
                )
            },
        );
        say(&picture);
    }
    let guest = offer.guest().await?;
    let name = guest.name().clone();
    say(&format!(
        "\n{name} wants to be paired. After that, both devices can open each other's servers.\n\
         Type the number that {name} shows, or press Enter to refuse:"
    ));
    if is_typed(Question::new(guest.number())).await {
        say(&format!(
            "That is the right number. Now type yes on {name}."
        ));
        Ok(guest.allow().await?)
    } else {
        guest.refuse().await;
        Err(DevicesError::NotAllowed(name).into())
    }
}

async fn accept(
    me: &ThisDevice,
    code: &PairingCode,
    networks: Networks,
) -> Result<Met, Box<dyn Error>> {
    let host = join(me, code, networks).await?;
    let name = host.name().clone();
    say(&format!("On {name}, type this number: {}", host.number()));
    let invitation = host.agreed().await?;
    // Only the user can see whether that is true.
    say(&format!(
        "\nIf {name} says that the number is right, type yes. After that, both devices can \
         open each other's servers.\nPress Enter to refuse:"
    ));
    if line().await.trim().eq_ignore_ascii_case("yes") {
        Ok(invitation.allow().await?)
    } else {
        invitation.refuse().await;
        Err(DevicesError::NotAllowed(name).into())
    }
}

/// Pairs this device with one at the other end of a connection that nobody can get into.
/// `tell` gives that device the introduction of this one, and returns its answer. Returns
/// what the other one is called here, and whether it is connected.
pub fn introduce(
    tell: impl FnOnce(&str) -> Result<String, Box<dyn Error>>,
) -> Result<(DeviceName, bool), Box<dyn Error>> {
    let devices = Devices::open()?;
    let me = devices.this_device()?;
    let networks = devices.networks();
    let mine = wait_for(Introduction::of(&me, networks))??;
    let answer = tell(&serde_json::to_string(&mine)?)?;
    let answer = answer.lines().rfind(|line| !line.trim().is_empty());
    let theirs: Introduction = serde_json::from_str(answer.unwrap_or_default())?;
    let name = devices.add(theirs.meet(&me, networks)?)?.name;
    let is_connected = devices.wait_for(&name, Duration::from_secs(20))?;
    Ok((name, is_connected))
}

/// The other end of [`introduce`]. The device there may manage this one from now on.
pub fn meet() -> Answer {
    let mut told = String::new();
    io::stdin().take(64 * 1024).read_to_string(&mut told)?;
    let theirs: Introduction = serde_json::from_str(&told)?;
    let devices = Devices::open()?;
    let me = devices.this_device()?;
    let networks = devices.networks();
    let theirs = theirs.meet(&me, networks)?;
    let mine = wait_for(Introduction::of(&me, networks))??;
    let name = devices.add(theirs)?.name;
    devices.let_manage(&name, true)?;
    Ok(serde_json::to_string(&mine)?)
}

/// Lets the user type the number.
async fn is_typed(mut question: Question) -> bool {
    loop {
        let typed = line().await;
        if typed.trim().is_empty() {
            return false;
        }
        match question.check(&typed) {
            Verdict::Allowed => return true,
            Verdict::Refused => return false,
            Verdict::TryAgain => {
                say("That isn't the number. Try again, or press Enter to refuse:");
            }
        }
    }
}

/// Lists the paired devices and their servers.
pub fn list() -> Answer {
    Ok(describe(&Devices::open()?.all()?))
}

/// Lets a paired device manage this one.
pub fn grant(name: &DeviceName) -> Answer {
    Devices::open()?.let_manage(name, true)?;
    Ok(format!(
        "{name} can manage this device now. It can run, update, stop and remove servers here, \
         and make them public.\n\
         Undo it with: sayw revoke {name}"
    ))
}

/// Takes that right back.
pub fn revoke(name: &DeviceName) -> Answer {
    Devices::open()?.let_manage(name, false)?;
    Ok(format!(
        "{name} can't manage this device any more. It is still paired, so it can open the \
         servers here."
    ))
}

/// Forgets a device.
pub fn unpair(name: &DeviceName) -> Answer {
    Devices::open()?.remove(name)?;
    Ok(format!(
        "{name} is removed. It can't open servers on this device any more."
    ))
}

/// Measures the connection to a device.
pub fn bench(name: &DeviceName) -> Answer {
    let devices = Devices::open()?;
    say("This takes a few seconds.\n");
    Ok(describe_speed(&devices.measure(name)?))
}

fn describe(devices: &[DeviceStatus]) -> String {
    if devices.is_empty() {
        return "No device is paired with this one yet. Run this on one of your devices: sayw pair"
            .to_owned();
    }
    let devices: Vec<String> = devices.iter().map(describe_device).collect();
    devices.join("\n\n")
}

fn describe_device(device: &DeviceStatus) -> String {
    let name = &device.name;
    let mut lines = vec![match device.state {
        DeviceState::Connected => {
            let away = device.delay.map(milliseconds);
            let away = away.map_or_else(String::new, |delay| format!(" ({delay} away)"));
            format!("{name} is connected{away}")
        }
        DeviceState::NotConnected => {
            format!("{name} isn't connected. Check that it is on and connected to a network.")
        }
        DeviceState::Forgotten => format!(
            "{name} no longer knows this device. \
             Pair them again, or forget it with: sayw unpair {name}"
        ),
    }];
    // Even if it is away, because it may be lost.
    if device.manages {
        lines.push(format!(
            "  It can manage this device. Undo it with: sayw revoke {name}"
        ));
    }
    if device.state != DeviceState::Connected {
        return lines.join("\n");
    }
    if device.is_manageable {
        lines.push(format!(
            "  This device can manage it. For example: sayw list --on {name}"
        ));
    }
    if device.servers.is_empty() {
        lines.push("  It has no servers yet.".to_owned());
    }
    for server in &device.servers {
        let (state, place) = match (server.is_running, server.port) {
            (false, _) => ("stopped", String::new()),
            (true, Some(port)) => {
                let address = name.address(&server.name, port);
                ("running", format!("http://{address}"))
            }
            (true, None) => (
                "running",
                "no port is free for it on this device".to_owned(),
            ),
        };
        let line = format!("  {:<32}  {state}  {place}", server.name.as_str());
        lines.push(line.trim_end().to_owned());
    }
    lines.join("\n")
}

fn describe_speed(speed: &Speed) -> String {
    let delay = |delay: &Delay| {
        format!(
            "{}, and 1 in 20 messages takes longer than {}",
            milliseconds(delay.typical),
            milliseconds(delay.slow)
        )
    };
    let tenths = speed.bytes_per_second / 100_000;
    let megabytes = if tenths < 100 {
        format!("{}.{}", tenths / 10, tenths % 10)
    } else {
        (tenths / 10).to_string()
    };
    format!(
        "Delay when idle  {}\n\
         Delay when busy  {}\n\
         Speed            {megabytes} MB per second",
        delay(&speed.idle),
        delay(&speed.busy)
    )
}

fn milliseconds(time: Duration) -> String {
    format!("{:.1} ms", time.as_secs_f64() * 1000.0)
}

#[cfg(test)]
mod tests {
    use sayw_net::link::RemoteServer;

    use super::*;

    fn device(name: &str, state: DeviceState) -> DeviceStatus {
        let is_connected = state == DeviceState::Connected;
        DeviceStatus {
            name: name.parse().unwrap(),
            state,
            manages: false,
            is_manageable: false,
            delay: is_connected.then_some(Duration::from_micros(2345)),
            servers: Vec::new(),
        }
    }

    fn server(name: &str, is_running: bool, port: Option<u16>) -> RemoteServer {
        RemoteServer {
            name: name.parse().unwrap(),
            is_running,
            port,
        }
    }

    #[test]
    fn the_list_says_what_can_be_opened_and_what_is_wrong() {
        let mut laptop = device("laptop", DeviceState::Connected);
        laptop.servers = vec![
            server("blog", false, Some(8501)),
            server("my-site", true, Some(8500)),
            server("shop", true, None),
        ];
        laptop.is_manageable = true;
        // What was known about its servers may no longer be true.
        let mut phone = device("phone", DeviceState::NotConnected);
        phone.servers = vec![server("photos", true, Some(8502))];
        // Someone else may have it now.
        phone.manages = true;
        let pi = device("pi", DeviceState::Forgotten);
        let mut tablet = device("tablet", DeviceState::Connected);
        tablet.manages = true;
        let text = describe(&[laptop, phone, pi, tablet]);
        let expected = "\
laptop is connected (2.3 ms away)
  This device can manage it. For example: sayw list --on laptop
  blog                              stopped
  my-site                           running  http://laptop--my-site.localhost:8500
  shop                              running  no port is free for it on this device

phone isn't connected. Check that it is on and connected to a network.
  It can manage this device. Undo it with: sayw revoke phone

pi no longer knows this device. Pair them again, or forget it with: sayw unpair pi

tablet is connected (2.3 ms away)
  It can manage this device. Undo it with: sayw revoke tablet
  It has no servers yet.";
        assert_eq!(text, expected);
    }

    #[test]
    fn without_devices_it_says_how_to_start() {
        let text = describe(&[]);
        assert!(text.contains("sayw pair"), "{text}");
    }

    #[test]
    fn speed_is_shown_in_plain_units() {
        let delay = |typical, slow| Delay {
            typical: Duration::from_micros(typical),
            slow: Duration::from_micros(slow),
        };
        let mut speed = Speed {
            idle: delay(640, 812),
            busy: delay(12_400, 48_960),
            bytes_per_second: 112_400_000,
        };
        let expected = "\
Delay when idle  0.6 ms, and 1 in 20 messages takes longer than 0.8 ms
Delay when busy  12.4 ms, and 1 in 20 messages takes longer than 49.0 ms
Speed            112 MB per second";
        assert_eq!(describe_speed(&speed), expected);
        speed.bytes_per_second = 1_230_000;
        assert!(describe_speed(&speed).ends_with("1.2 MB per second"));
    }
}
