//! The `sayw` command.

mod ram;
mod report;
mod servers;

use std::{
    io::{self, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::ExitCode,
};

use clap::{Parser, Subcommand};
use sayw_runtime::{
    lockdown,
    server::ServerName,
    site::{self, SiteFolder},
};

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
    /// Run a website from a folder. Only this device can open it.
    Run {
        /// A name for the server, such as my-site.
        name: ServerName,
        /// The website's folder. It needs an index.html.
        folder: PathBuf,
        /// The most RAM the server may use, such as 128MB or 1.5GB.
        #[arg(long, value_name = "AMOUNT", value_parser = ram::parse)]
        ram: Option<u64>,
    },
    /// List your servers.
    List,
    /// Start a stopped server.
    Start {
        /// The server's name.
        name: ServerName,
    },
    /// Stop a server and keep its settings.
    Stop {
        /// The server's name.
        name: ServerName,
    },
    /// Stop a server and forget its settings. Your website isn't deleted.
    Remove {
        /// The server's name.
        name: ServerName,
    },
    /// What systemd runs for each website. Not for people.
    #[command(hide = true)]
    InternalSite {
        #[arg(long)]
        port: u16,
        folder: PathBuf,
    },
}

fn main() -> ExitCode {
    let answer = match Args::parse().command {
        Command::Scan {
            json: true,
            storage,
        } => servers::scan(&storage).map(|d| report::json(&d)),
        Command::Scan {
            json: false,
            storage,
        } => servers::scan(&storage).map(|d| report::text(&d)),
        Command::Run { name, folder, ram } => servers::run(name, &folder, ram),
        Command::List => servers::list(),
        Command::Start { name } => servers::start(&name),
        Command::Stop { name } => servers::stop(&name),
        Command::Remove { name } => servers::remove(&name),
        Command::InternalSite { port, folder } => serve(port, &folder),
    };
    let text = match answer {
        Ok(text) => text,
        Err(error) => {
            eprintln!("sayw: {error}");
            return ExitCode::FAILURE;
        }
    };
    match writeln!(io::stdout(), "{text}") {
        // The reader went away early, as in `sayw scan | head -1`.
        Err(error) if error.kind() != io::ErrorKind::BrokenPipe => ExitCode::FAILURE,
        _ => ExitCode::SUCCESS,
    }
}

/// Serves one website until systemd stops it.
fn serve(port: u16, folder: &Path) -> servers::Answer {
    let folder = SiteFolder::open(folder)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        lockdown::give_up_rights()?;
        site::serve(folder, listener).await?;
        Ok(String::new())
    })
}
