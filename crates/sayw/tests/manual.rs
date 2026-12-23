//! The manual page has to describe what the program can do.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

use std::process::Command;

fn help(args: &[&str]) -> String {
    let mut sayw = Command::new(env!("CARGO_BIN_EXE_sayw"));
    let output = sayw.args(args).arg("--help").output().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn it_has_every_command_and_option() {
    let page = include_str!("../../../packaging/sayw.1").replace("\\-", "-");
    // One part for each command, which starts with its name.
    let parts: Vec<_> = page.split("\n.TP\n.B sayw ").skip(1).collect();

    let help_text = help(&[]);
    let commands = help_text.split_once("Commands:\n").unwrap().1;
    let commands = commands.split("\n\n").next().unwrap();
    let mut names = Vec::new();
    for line in commands.lines() {
        let name = line.split_whitespace().next().unwrap();
        if name == "help" {
            continue;
        }
        names.push(name);
        let part = parts.iter().find(|part| {
            let first = part.split_whitespace().next();
            first == Some(name)
        });
        let part = part.unwrap_or_else(|| panic!("{name} isn't in the manual"));
        let help = help(&[name]);
        let options = help
            .split_whitespace()
            .filter(|word| word.starts_with("--"));
        for option in options.filter(|option| *option != "--help") {
            assert!(part.contains(option), "{name} {option} isn't in the manual");
        }
    }
    let described: Vec<_> = parts
        .iter()
        .filter_map(|part| part.split_whitespace().next())
        .collect();
    assert_eq!(described, names, "the manual describes other commands");
}
