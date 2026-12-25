//! Protects the battery of a phone. As a server it works all the time and is always charging,
//! and heat is what makes batteries swell.

use std::fmt;

use serde::{Deserialize, Serialize};

/// Servers stop at this temperature, and start again below the lower one. Both are in tenths of
/// a degree Celsius. In between, everything stays as it is, so that they don't start and stop
/// all the time.
const HOT: i32 = 450;
const COOL: i32 = 400;

/// The same for how full a battery is that isn't charging, in percent.
const LOW: u8 = 15;
const ENOUGH: u8 = 20;

/// What Android tells the app about the battery.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Battery {
    /// How full it is.
    pub percent: u8,
    /// Whether the phone gets its power from elsewhere.
    pub is_plugged_in: bool,
    /// Its temperature, in tenths of a degree Celsius.
    pub tenths_of_degree: i32,
}

/// Why no server may run now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pause {
    /// The app hasn't said yet how the battery is.
    Unknown,
    /// The battery is too hot.
    Hot,
    /// The battery is nearly empty.
    Low,
}

impl Battery {
    /// Whether servers have to pause now, given whether they did until now.
    pub fn pause(self, before: Option<Pause>) -> Option<Pause> {
        let is_hot = match before {
            Some(Pause::Hot) => self.tenths_of_degree >= COOL,
            _ => self.tenths_of_degree >= HOT,
        };
        let is_low = match before {
            Some(Pause::Low) => self.percent <= ENOUGH,
            _ => self.percent <= LOW,
        };
        if is_hot {
            Some(Pause::Hot)
        } else if is_low && !self.is_plugged_in {
            Some(Pause::Low)
        } else {
            None
        }
    }
}

impl fmt::Display for Pause {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unknown => f.write_str("the state of the battery isn't known yet"),
            Self::Hot => write!(
                f,
                "the battery is too hot. Servers start again below {} °C",
                COOL / 10
            ),
            Self::Low => write!(
                f,
                "the battery is low. Servers start again above {ENOUGH} %, or once the phone \
                 is charging"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Follows a battery, and returns what was so after each of its states.
    fn follow(states: &[(i32, u8, bool)]) -> Vec<Option<Pause>> {
        let mut pause = Some(Pause::Unknown);
        let next = |(tenths_of_degree, percent, is_plugged_in): &(i32, u8, bool)| {
            let battery = Battery {
                percent: *percent,
                is_plugged_in: *is_plugged_in,
                tenths_of_degree: *tenths_of_degree,
            };
            pause = battery.pause(pause);
            pause
        };
        states.iter().map(next).collect()
    }

    #[test]
    fn servers_pause_until_a_hot_battery_has_cooled_down() {
        let temperatures = [250, 449, 450, 520, 449, 400, 399, 449, 450];
        let states = temperatures.map(|degrees| (degrees, 100, true));
        let is_hot = follow(&states).into_iter().map(|p| p == Some(Pause::Hot));
        let expected = [false, false, true, true, true, true, false, false, true];
        assert_eq!(is_hot.collect::<Vec<_>>(), expected);
    }

    #[test]
    fn servers_pause_until_a_battery_is_no_longer_low() {
        let percents = [100, 16, 15, 3, 16, 20, 21, 16, 15];
        let states = percents.map(|percent| (300, percent, false));
        let is_low = follow(&states).into_iter().map(|p| p == Some(Pause::Low));
        let expected = [false, false, true, true, true, true, false, false, true];
        assert_eq!(is_low.collect::<Vec<_>>(), expected);
        // While it is charging, it only gets fuller.
        let charging = [(300, 15, false), (300, 15, true), (300, 1, true)];
        assert_eq!(follow(&charging), [Some(Pause::Low), None, None]);
    }

    #[test]
    fn heat_counts_more_than_a_low_battery() {
        let both = [(460, 10, false), (420, 10, false), (390, 10, false)];
        let expected = [Some(Pause::Hot), Some(Pause::Hot), Some(Pause::Low)];
        assert_eq!(follow(&both), expected);
        // It was low, not hot, so it may get as warm as any other.
        let warm = [(420, 10, false), (420, 18, false), (450, 18, false)];
        let expected = [Some(Pause::Low), Some(Pause::Low), Some(Pause::Hot)];
        assert_eq!(follow(&warm), expected);
    }

    #[test]
    fn the_reason_says_when_servers_start_again() {
        let text = Pause::Hot.to_string();
        assert_eq!(
            text,
            "the battery is too hot. Servers start again below 40 °C"
        );
        let text = Pause::Low.to_string();
        let expected = "the battery is low. Servers start again above 20 %, or once the phone is \
                        charging";
        assert_eq!(text, expected);
    }
}
