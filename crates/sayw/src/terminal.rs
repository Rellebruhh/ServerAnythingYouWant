//! Talks with the user while a command is running.

use std::{
    io::{self, Write},
    process,
    sync::mpsc::channel,
    thread,
};

use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcgetwinsize, tcsetattr};
use tokio::signal::unix::{SignalKind, signal};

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

/// Asks for something that only the user should see. A terminal doesn't show what they type.
pub fn secret(question: &str) -> io::Result<String> {
    // Without a terminal, another program types it.
    let usual = tcgetattr(io::stdin()).ok();
    if let Some(usual) = &usual {
        restore_when_cancelled(usual)?;
        let mut hidden = usual.clone();
        hidden.local_modes.remove(LocalModes::ECHO);
        // Only the end of the line shows.
        hidden.local_modes.insert(LocalModes::ECHONL);
        // Before the question, because some people are quick.
        tcsetattr(io::stdin(), OptionalActions::Now, &hidden)?;
    }
    say(question);
    let typed = wait_for(line());
    if let Some(usual) = &usual {
        tcsetattr(io::stdin(), OptionalActions::Now, usual)?;
    }
    let typed = typed?;
    Ok(typed.trim_end_matches(['\r', '\n']).to_owned())
}

/// Lets the user choose a password, unless they don't want to. `problem` says what is wrong
/// with one.
pub fn new_password(problem: impl Fn(&str) -> Option<&'static str>) -> io::Result<Option<String>> {
    loop {
        let password = secret("New password:")?;
        if password.is_empty() {
            return Ok(None);
        }
        if let Some(problem) = problem(&password) {
            say(problem);
        } else if secret("Repeat it:")? == password {
            return Ok(Some(password));
        } else {
            say("The two differ.");
        }
    }
}

/// From now on, the terminal shows again what the user types before Ctrl+C ends the program.
fn restore_when_cancelled(usual: &Termios) -> io::Result<()> {
    let usual = usual.clone();
    let (ready, is_ready) = channel();
    thread::spawn(move || {
        let cancelled = wait_for(async {
            let mut cancel = signal(SignalKind::interrupt())?;
            ready.send(()).ok();
            cancel.recv().await;
            io::Result::Ok(())
        });
        if matches!(cancelled, Ok(Ok(()))) {
            tcsetattr(io::stdin(), OptionalActions::Now, &usual).ok();
            // What a shell expects of a program that was cancelled.
            process::exit(130);
        }
    });
    let is_ready = is_ready.recv();
    is_ready.map_err(|_| io::Error::other("couldn't prepare the terminal for a password"))
}

/// How many columns and rows the terminal has that shows what this program says, if there is
/// one.
pub fn room() -> Option<(usize, usize)> {
    let size = tcgetwinsize(io::stdout()).ok()?;
    Some((size.ws_col.into(), size.ws_row.into()))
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
