//! Talks with the user while a command is running.

use std::io::{self, Write};

/// Runs something that waits for the user, the network or other programs.
pub fn wait_for<T>(work: impl Future<Output = T>) -> io::Result<T> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    Ok(runtime.block_on(work))
}

/// What the user types next, or nothing if nobody is there.
pub async fn line() -> String {
    // On another thread, so that connections stay alive while the user looks.
    let line = tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        io::stdin().read_line(&mut line).map(|_| line)
    });
    line.await.ok().and_then(Result::ok).unwrap_or_default()
}

/// Leaves out everything that a terminal acts on, except line breaks. For text that comes
/// from another device.
pub fn printable(text: &str) -> String {
    let is_shown = |c: &char| *c == '\n' || !c.is_control();
    text.chars().filter(is_shown).collect()
}

/// Tells the user something before the command ends.
pub fn say(text: &str) {
    writeln!(io::stdout(), "{text}").ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_device_can_not_control_the_terminal() {
        let text = "RAM  7.0 GB\n\u{1b}[2J\u{1b}]0;title\u{7}caf\u{e9}\r\t\u{9b}31m\u{0}";
        assert_eq!(printable(text), "RAM  7.0 GB\n[2J]0;titlecaf\u{e9}31m");
    }
}
