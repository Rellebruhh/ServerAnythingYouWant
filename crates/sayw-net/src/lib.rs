//! Pairs devices and connects them over an encrypted tunnel.

pub mod code;
pub mod device;
mod door;
#[cfg(feature = "fuzzing")]
pub mod fuzzing;
pub mod identity;
pub mod link;
pub mod message;
pub mod network;
mod pace;
pub mod pairing;
mod pipe;
pub mod qr;
pub mod speed;
