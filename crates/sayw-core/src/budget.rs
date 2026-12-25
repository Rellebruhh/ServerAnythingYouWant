//! The most RAM a server may use while the device keeps working.

use std::fmt;

use serde::Serialize;

use crate::{MIB, memory::Memory};

/// RAM set aside for this program itself.
const APP_BYTES: u64 = 96 * MIB;

/// What a device is used for besides hosting servers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    /// A screen is connected, so leave room for the desktop and its apps.
    Desktop,
    /// No screen is connected, as with a board or a closed-away PC.
    Headless,
    /// Android needs a lot by itself, but ends apps in the background to get RAM.
    Phone,
}

/// What stops the ceiling from being higher.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LimitedBy {
    /// The amount of RAM in the device.
    TotalRam,
    /// RAM that other programs are using right now.
    RamInUse,
}

/// The range the RAM slider can offer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct RamBudget {
    /// The highest amount a server may be given.
    pub max_bytes: u64,
    /// A comfortable starting point.
    pub suggested_bytes: u64,
    /// What stops `max_bytes` from being higher.
    pub limited_by: LimitedBy,
}

/// RAM already promised to servers that are running.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Promised {
    /// The limits of all running servers, added together.
    pub limit_bytes: u64,
    /// The part of those limits that the servers haven't used yet. Linux still
    /// counts it as free, although a server may claim it at any moment.
    pub unused_bytes: u64,
}

/// The device has too little RAM to spare for any server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct NotEnoughRam {
    /// Whether the device is too small, or only busy right now.
    pub because: LimitedBy,
}

impl fmt::Display for NotEnoughRam {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.because {
            LimitedBy::TotalRam => "this device has too little RAM to host a server",
            LimitedBy::RamInUse => {
                "other apps or servers are using too much RAM right now, so close some and try again"
            }
        })
    }
}

impl std::error::Error for NotEnoughRam {}

impl RamBudget {
    /// The smallest amount worth offering.
    pub const MIN_BYTES: u64 = 128 * MIB;
    /// Amounts are whole multiples of this, to match the slider.
    pub const STEP_BYTES: u64 = 64 * MIB;

    /// Works out how much RAM this device can safely give to servers.
    ///
    /// # Errors
    ///
    /// Returns an error if less than [`Self::MIN_BYTES`] can be spared.
    pub fn new(memory: Memory, kind: DeviceKind, promised: Promised) -> Result<Self, NotEnoughRam> {
        let total = memory.total_bytes;
        let system_reserve = match kind {
            DeviceKind::Desktop => (total / 4).max(1536 * MIB),
            DeviceKind::Headless => (total / 5).max(384 * MIB),
            DeviceKind::Phone => (total / 4).max(1024 * MIB),
        };
        // Kept free so that ordinary activity doesn't push the device into swap.
        let headroom = (total / 10).max(256 * MIB);

        let by_total = total
            .saturating_sub(system_reserve)
            .saturating_sub(APP_BYTES)
            .saturating_sub(promised.limit_bytes);
        let by_available = memory
            .available_bytes
            .saturating_sub(promised.unused_bytes)
            .saturating_sub(APP_BYTES)
            .saturating_sub(headroom);

        if by_total < Self::MIN_BYTES {
            return Err(NotEnoughRam {
                because: LimitedBy::TotalRam,
            });
        }
        if by_available < Self::MIN_BYTES {
            return Err(NotEnoughRam {
                because: LimitedBy::RamInUse,
            });
        }

        let (max, limited_by) = if by_available < by_total {
            (by_available, LimitedBy::RamInUse)
        } else {
            (by_total, LimitedBy::TotalRam)
        };
        let max_bytes = round_down_to_step(max);
        let suggested_bytes = round_down_to_step(max_bytes / 2).max(Self::MIN_BYTES);
        Ok(Self {
            max_bytes,
            suggested_bytes,
            limited_by,
        })
    }

    /// Whether a server may be given this much RAM.
    #[must_use]
    pub const fn allows(&self, bytes: u64) -> bool {
        bytes >= Self::MIN_BYTES && bytes <= self.max_bytes
    }
}

fn round_down_to_step(bytes: u64) -> u64 {
    bytes.saturating_sub(bytes % RamBudget::STEP_BYTES)
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "a wrong sum in a test only fails the test"
)]
mod tests {
    use super::*;
    use DeviceKind::{Desktop, Headless, Phone};
    use LimitedBy::{RamInUse, TotalRam};

    fn mib(total: u64, available: u64) -> Memory {
        Memory {
            total_bytes: total * MIB,
            available_bytes: available * MIB,
        }
    }

    #[test]
    fn matches_the_worked_example_from_a_real_laptop() {
        let memory = Memory {
            total_bytes: 7_289_756 * 1024,
            available_bytes: 3_092_048 * 1024,
        };
        let budget = RamBudget::new(memory, Desktop, Promised::default()).unwrap();
        assert_eq!(budget.max_bytes, 2176 * MIB);
        assert_eq!(budget.suggested_bytes, 1088 * MIB);
        assert_eq!(budget.limited_by, RamInUse);
    }

    #[test]
    fn covers_small_boards_to_large_desktops() {
        for (total, available, kind, max, limited_by) in [
            (1024, 800, Headless, 448, RamInUse),     // 800 - 96 - 256
            (2048, 1800, Headless, 1408, RamInUse),   // 1800 - 96 - 256
            (4096, 3700, Headless, 3136, TotalRam),   // 4096 - 819.2 - 96
            (4096, 3700, Desktop, 2432, TotalRam),    // 4096 - 1536 - 96
            (65536, 60000, Desktop, 49024, TotalRam), // 65536 - 16384 - 96
            (2048, 1800, Phone, 896, TotalRam),       // 2048 - 1024 - 96
            (3072, 1500, Phone, 1088, RamInUse),      // 1500 - 96 - 307.2
            (8192, 8000, Phone, 6016, TotalRam),      // 8192 - 2048 - 96
        ] {
            let budget = RamBudget::new(mib(total, available), kind, Promised::default()).unwrap();
            assert_eq!(budget.max_bytes / MIB, max, "{total} MiB {kind:?}");
            assert_eq!(budget.limited_by, limited_by, "{total} MiB {kind:?}");
        }
    }

    #[test]
    fn a_device_that_is_too_small_cannot_host() {
        let error = RamBudget::new(mib(512, 450), Headless, Promised::default()).unwrap_err();
        assert_eq!(error.because, TotalRam);
        assert_eq!(
            error.to_string(),
            "this device has too little RAM to host a server"
        );
    }

    #[test]
    fn a_busy_device_is_told_to_free_some_ram() {
        let error = RamBudget::new(mib(8192, 700), Desktop, Promised::default()).unwrap_err();
        assert_eq!(error.because, RamInUse);
        assert_eq!(
            error.to_string(),
            "other apps or servers are using too much RAM right now, so close some and try again"
        );
    }

    #[test]
    fn only_amounts_inside_the_budget_are_allowed() {
        let budget = RamBudget::new(mib(8192, 6000), Desktop, Promised::default()).unwrap();
        for (amount, allowed) in [
            (0, false),
            (RamBudget::MIN_BYTES - 1, false),
            (RamBudget::MIN_BYTES, true),
            (budget.max_bytes, true),
            (budget.max_bytes + 1, false),
            (u64::MAX, false),
        ] {
            assert_eq!(budget.allows(amount), allowed, "{amount}");
        }
    }

    #[test]
    fn a_second_server_cannot_be_given_the_same_ram() {
        let memory = mib(8192, 6000);
        let first = RamBudget::new(memory, Desktop, Promised::default()).unwrap();
        assert_eq!(first.max_bytes, 5056 * MIB); // 6000 - 96 - 819.2

        // The first server has taken everything, but has only used 100 MB so far.
        let promised = Promised {
            limit_bytes: first.max_bytes,
            unused_bytes: first.max_bytes - 100 * MIB,
        };
        let error = RamBudget::new(mib(8192, 5900), Desktop, promised).unwrap_err();
        assert_eq!(error.because, RamInUse);

        // Half of it leaves room for another.
        let promised = Promised {
            limit_bytes: 2560 * MIB,
            unused_bytes: 2460 * MIB,
        };
        let second = RamBudget::new(mib(8192, 5900), Desktop, promised).unwrap();
        assert_eq!(second.max_bytes, 2496 * MIB); // 5900 - 2460 - 96 - 819.2
    }

    #[test]
    fn never_promises_ram_the_device_does_not_have() {
        let sizes = [
            0,
            1,
            127,
            128,
            511,
            512,
            1023,
            2048,
            6000,
            65536,
            u64::MAX / MIB,
        ];
        for total in sizes {
            for available in sizes.into_iter().filter(|a| *a <= total) {
                for kind in [Desktop, Headless, Phone] {
                    let memory = mib(total, available);
                    let Ok(budget) = RamBudget::new(memory, kind, Promised::default()) else {
                        continue;
                    };
                    assert!(
                        budget.max_bytes < memory.available_bytes,
                        "{memory:?} {kind:?}"
                    );
                    assert!(budget.max_bytes >= RamBudget::MIN_BYTES);
                    assert!(budget.suggested_bytes >= RamBudget::MIN_BYTES);
                    assert!(budget.suggested_bytes <= budget.max_bytes);
                    assert_eq!(budget.max_bytes % RamBudget::STEP_BYTES, 0);
                    assert_eq!(budget.suggested_bytes % RamBudget::STEP_BYTES, 0);
                }
            }
        }
    }
}
