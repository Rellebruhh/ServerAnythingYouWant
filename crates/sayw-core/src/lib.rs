//! Core logic for `ServerAnythingYouWant`: what a device can safely host.

pub mod budget;
pub mod memory;
pub mod scan;

/// Bytes in one mebibyte. RAM sizes use powers of two throughout.
pub const MIB: u64 = 1024 * 1024;
