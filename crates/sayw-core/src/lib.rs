//! Core logic for `ServerAnythingYouWant`: what a device can safely host, and how it
//! keeps secrets and settings.

pub mod budget;
pub mod files;
pub mod memory;
pub mod same_user;
pub mod scan;
pub mod secret;

/// Bytes in one mebibyte. RAM sizes use powers of two throughout.
pub const MIB: u64 = 1024 * 1024;
