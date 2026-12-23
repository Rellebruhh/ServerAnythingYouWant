//! Runs the real `sayw` program.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::process::{Command, Output};

fn sayw(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_sayw"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn scan_describes_this_device() {
    let output = sayw(&["scan"]);
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("This device can"), "{text}");
}

#[test]
fn scan_prints_json() {
    let output = sayw(&["scan", "--json"]);
    assert!(output.status.success());
    let json: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert!(json["can_host"].is_boolean());
}

#[test]
fn a_missing_storage_folder_is_a_clear_error() {
    let output = sayw(&["scan", "--storage", "/no/such/folder"]);
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(output.stdout, b"");
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.starts_with("sayw: couldn't read /no/such/folder"),
        "{error}"
    );
}
