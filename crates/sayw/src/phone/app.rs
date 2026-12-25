//! What the app on a phone and the program behind it tell each other. The app connects once for
//! each request. Both belong to one package, so they always understand each other.

use sayw_net::{device::DeviceName, link::DeviceStatus};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::battery::Battery;
use crate::{pairing::Step, remote::Order, servers::Row};

/// What the app asks for.
#[derive(Debug, Deserialize)]
pub enum Request {
    /// Say how the phone and its servers are.
    State,
    /// Carry out this order, as if it came from a device that may manage this phone. The answer
    /// is the same as for that one.
    Order(Order),
    /// Say which of these files and folders in the folder of a website may be published.
    Publishable(Vec<String>),
    /// Say how the paired devices are.
    Devices,
    /// Say how far the pairing is.
    Pairing,
    /// Pair with the device that made this code. Without one, make a code for another device.
    Pair {
        /// What the user has typed.
        code: Option<String>,
    },
    /// Find a pairing code in a picture from the camera. The picture follows at once: one byte
    /// for each point, line after line, which says how bright that is.
    FindCode {
        /// How many points are in a line.
        width: u32,
        /// How many lines it has.
        height: u32,
    },
    /// The user has typed this number.
    TypeNumber(String),
    /// The user agrees to the pairing.
    Agree,
    /// The user doesn't want to pair any more, or has seen how it ended.
    EndPairing,
    /// Let a paired device manage this phone, or take that right back.
    LetManage {
        /// What it is called here.
        device: DeviceName,
        /// Whether it may.
        may: bool,
    },
    /// Forget a paired device.
    Unpair {
        /// What it is called here.
        device: DeviceName,
    },
    /// The battery is like this now.
    Battery(Battery),
    /// The phone may be in another network now.
    NetworkChanged,
}

/// One part of an answer.
#[derive(Debug, Serialize)]
pub enum Part {
    /// The phone itself.
    Phone {
        /// What other devices call it.
        name: DeviceName,
        /// What it can host.
        scan: Value,
        /// Why no server may run now, if that is so.
        pause: Option<String>,
    },
    /// One of its servers.
    Server(Row),
    /// Whether each of the files may be published, in the same order.
    Publishable(Vec<bool>),
    /// A paired device.
    Device(DeviceStatus),
    /// How far the pairing is.
    Pairing(Step),
    /// The pairing code that is in the picture, if there is one.
    Code(Option<String>),
    /// It has worked. This is the last part.
    Done,
    /// It hasn't worked. This is the last part.
    Problem {
        /// The reason, as a sentence.
        text: String,
    },
}
