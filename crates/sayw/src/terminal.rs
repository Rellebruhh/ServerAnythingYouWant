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

/// Tells the user something before the command ends.
pub fn say(text: &str) {
    writeln!(io::stdout(), "{text}").ok();
}
