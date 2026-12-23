//! The `sayw` command.

mod report;

use std::{
    io::{self, Write},
    path::PathBuf,
    process::ExitCode,
};

use clap::{Parser, Subcommand};

/// Turn a device you already own into a home server.
#[derive(Parser)]
#[command(name = "sayw", version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check what this device can host. Changes nothing.
    Scan {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
        /// The folder where servers would be stored.
        #[arg(long, value_name = "FOLDER", default_value = "/var/lib")]
        storage: PathBuf,
    },
}

fn main() -> ExitCode {
    let Args {
        command: Command::Scan { json, storage },
    } = Args::parse();
    let device = match sayw_core::scan::scan(&storage) {
        Ok(device) => device,
        Err(error) => {
            eprintln!("sayw: {error}");
            return ExitCode::FAILURE;
        }
    };
    let text = if json {
        report::json(&device)
    } else {
        report::text(&device)
    };
    match writeln!(io::stdout(), "{text}") {
        // The reader went away early, as in `sayw scan | head -1`.
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    }
}
