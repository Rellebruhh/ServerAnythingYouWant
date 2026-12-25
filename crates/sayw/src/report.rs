//! Presents a scan to a person or to another program.

use sayw_core::{
    MIB,
    budget::{DeviceKind, LimitedBy, RamBudget},
    scan::{Device, RamLimits},
};
use serde_json::{Value, json};

use crate::ram::at_most;

/// The scan in plain words.
pub fn text(device: &Device) -> String {
    let verdict = if device.can_host() {
        "This device can host a server."
    } else {
        "This device can't host a server right now."
    };
    let kind = match device.kind {
        DeviceKind::Desktop => "screen connected",
        DeviceKind::Headless => "no screen connected",
        DeviceKind::Phone => "phone",
    };
    let cores = if device.cpu_cores == 1 {
        "core"
    } else {
        "cores"
    };
    let facts = format!(
        "Device      {} ({kind})\n\
         Processor   {} {cores}\n\
         RAM         {}, {} free now\n\
         Storage     {} free",
        device.name.as_deref().unwrap_or("Unknown"),
        device.cpu_cores,
        size(device.memory.total_bytes),
        size(device.memory.available_bytes),
        size(device.storage_free_bytes),
    );
    format!("{verdict}\n\n{facts}\n\n{}", advice(device))
}

/// What the user can give, or what to fix first.
pub fn advice(device: &Device) -> String {
    match device.ram_limits {
        RamLimits::Enforced => {}
        RamLimits::TurnedOffAtStartup => {
            return "RAM limits were turned off when this device started, so a server could \
                    freeze it.\nOn a Raspberry Pi, add cgroup_enable=memory to the end of the \
                    line in\n/boot/firmware/cmdline.txt, then restart and scan again."
                .to_owned();
        }
        RamLimits::Unsupported => {
            return "This system can't hold a server to a RAM limit, so a server could freeze it."
                .to_owned();
        }
    }
    match device.ram_budget {
        Ok(budget) => {
            let tip = match budget.limited_by {
                LimitedBy::RamInUse => "\n\nClosing other apps would let you give more.",
                LimitedBy::TotalRam => "",
            };
            format!(
                "Most RAM you can give   {}\nSuggested amount        {}{tip}",
                at_most(budget.max_bytes),
                at_most(budget.suggested_bytes),
            )
        }
        Err(reason) => sentence(&reason.to_string()),
    }
}

/// The scan as JSON, for the dashboard and scripts.
pub fn json(device: &Device) -> Value {
    let budget = device.ram_budget.ok().map(|budget| {
        json!({
            "min_bytes": RamBudget::MIN_BYTES,
            "max_bytes": budget.max_bytes,
            "suggested_bytes": budget.suggested_bytes,
            "limited_by": budget.limited_by,
        })
    });
    json!({
        "can_host": device.can_host(),
        "name": device.name,
        "kind": device.kind,
        "cpu_cores": device.cpu_cores,
        "ram": device.memory,
        "storage_free_bytes": device.storage_free_bytes,
        "ram_limits": device.ram_limits,
        "ram_budget": budget,
        "not_enough_ram": device.ram_budget.err(),
        "problem": (!device.can_host()).then(|| advice(device)),
    })
}

/// A size such as `704 MB` or `1.4 GB`, rounded to the nearest step shown. Less than 1 MB is
/// rounded up.
pub fn size(bytes: u64) -> String {
    const GIB: u64 = 1024 * MIB;
    if bytes < MIB {
        return format!("{} KB", bytes.div_ceil(1024));
    }
    if bytes < GIB {
        return format!("{} MB", bytes / MIB);
    }
    let tenths = bytes.saturating_add(GIB / 20) / (GIB / 10);
    format!("{}.{} GB", tenths / 10, tenths % 10)
}

/// Starts with a capital letter and ends with a full stop.
pub fn sentence(text: &str) -> String {
    let text = text.trim_end();
    let stop = if text.ends_with(['.', '!', '?']) {
        ""
    } else {
        "."
    };
    let mut chars = text.chars();
    chars.next().map_or_else(String::new, |first| {
        format!("{}{}{stop}", first.to_uppercase(), chars.as_str())
    })
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "a wrong sum in a test only fails the test"
)]
mod tests {
    use sayw_core::{
        MIB,
        budget::{DeviceKind, Promised, RamBudget},
        memory::Memory,
        scan::RamLimits,
    };

    use super::*;

    fn board(available_mib: u64, ram_limits: RamLimits) -> Device {
        let memory = Memory {
            total_bytes: 2048 * MIB,
            available_bytes: available_mib * MIB,
        };
        Device {
            name: Some("Example Board".to_owned()),
            kind: DeviceKind::Headless,
            cpu_cores: 4,
            memory,
            storage_free_bytes: 12 * 1024 * MIB,
            ram_limits,
            ram_budget: RamBudget::new(memory, DeviceKind::Headless, Promised::default()),
        }
    }

    #[test]
    fn a_ready_device_shows_what_it_can_give() {
        let expected = "\
This device can host a server.

Device      Example Board (no screen connected)
Processor   4 cores
RAM         2.0 GB, 1.8 GB free now
Storage     12.0 GB free

Most RAM you can give   1.3 GB
Suggested amount        704 MB

Closing other apps would let you give more.";
        assert_eq!(text(&board(1800, RamLimits::Enforced)), expected);
    }

    #[test]
    fn one_core_is_singular() {
        let device = Device {
            cpu_cores: 1,
            ..board(1800, RamLimits::Enforced)
        };
        assert!(text(&device).contains("Processor   1 core\n"));
    }

    #[test]
    fn a_busy_device_says_what_to_do() {
        let text = text(&board(200, RamLimits::Enforced));
        assert!(
            text.starts_with("This device can't host a server right now.\n"),
            "{text}"
        );
        assert!(text.contains("Other apps or servers are using too much RAM right now"));
        assert!(!text.contains("Most RAM you can give"));
    }

    #[test]
    fn missing_ram_limits_are_explained_and_no_amount_is_offered() {
        let text = text(&board(1800, RamLimits::TurnedOffAtStartup));
        assert!(
            text.starts_with("This device can't host a server right now.\n"),
            "{text}"
        );
        assert!(text.contains("cgroup_enable=memory"));
        assert!(!text.contains("Most RAM you can give"));

        let text = super::text(&board(1800, RamLimits::Unsupported));
        assert!(
            text.contains("can't hold a server to a RAM limit"),
            "{text}"
        );
    }

    #[test]
    fn json_has_exact_amounts() {
        let json = json(&board(1800, RamLimits::Enforced));
        assert_eq!(json["can_host"], true);
        assert_eq!(json["ram"]["total_bytes"], 2048 * MIB);
        assert_eq!(json["ram_limits"], "enforced");
        assert_eq!(json["ram_budget"]["max_bytes"], 1408 * MIB);
        assert_eq!(json["ram_budget"]["min_bytes"], 128 * MIB);
        assert_eq!(json["ram_budget"]["limited_by"], "ram_in_use");
        assert_eq!(json["problem"], Value::Null);
        assert_eq!(json["not_enough_ram"], Value::Null);
    }

    #[test]
    fn json_says_why_there_is_no_budget() {
        let json = json(&board(200, RamLimits::Enforced));
        assert_eq!(json["can_host"], false);
        assert_eq!(json["ram_budget"], Value::Null);
        assert_eq!(json["not_enough_ram"]["because"], "ram_in_use");
        assert!(json["problem"].as_str().unwrap().contains("close some"));
    }
}
