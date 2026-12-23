//! The most RAM a server may use while the device keeps working.

use std::fmt;

use serde::Serialize;

use crate::{MIB, memory::Memory};

/// RAM set aside for this program itself.
const APP_BYTES: u64 = 96 * MIB;

/// Whether someone is likely to be using the device's own screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    /// A screen is connected, so leave room for the desktop and its apps.
    Desktop,
    /// No screen is connected, as with a board or a closed-away PC.
    Headless,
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
                "other apps are using too much RAM right now, so close some and scan again"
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
    pub fn new(memory: Memory, kind: DeviceKind) -> Result<Self, NotEnoughRam> {
        let total = memory.total_bytes;
        let system_reserve = match kind {
            DeviceKind::Desktop => (total / 4).max(1536 * MIB),
            DeviceKind::Headless => (total / 5).max(384 * MIB),
        };
        // Kept free so that ordinary activity doesn't push the device into swap.
        let headroom = (total / 10).max(256 * MIB);

        let by_total = total
            .saturating_sub(system_reserve)
            .saturating_sub(APP_BYTES);
        let by_available = memory
            .available_bytes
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
    use DeviceKind::{Desktop, Headless};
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
        let budget = RamBudget::new(memory, Desktop).unwrap();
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
        ] {
            let budget = RamBudget::new(mib(total, available), kind).unwrap();
            assert_eq!(budget.max_bytes / MIB, max, "{total} MiB {kind:?}");
            assert_eq!(budget.limited_by, limited_by, "{total} MiB {kind:?}");
        }
    }

    #[test]
    fn a_device_that_is_too_small_cannot_host() {
        let error = RamBudget::new(mib(512, 450), Headless).unwrap_err();
        assert_eq!(error.because, TotalRam);
        assert_eq!(
            error.to_string(),
            "this device has too little RAM to host a server"
        );
    }

    #[test]
    fn a_busy_device_is_told_to_free_some_ram() {
        let error = RamBudget::new(mib(8192, 700), Desktop).unwrap_err();
        assert_eq!(error.because, RamInUse);
        assert_eq!(
            error.to_string(),
            "other apps are using too much RAM right now, so close some and scan again"
        );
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
                for kind in [Desktop, Headless] {
                    let memory = mib(total, available);
                    let Ok(budget) = RamBudget::new(memory, kind) else {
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
