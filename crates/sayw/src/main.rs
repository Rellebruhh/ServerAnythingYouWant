//! The `sayw` command.

mod dashboard;
mod manager;
mod ram;
mod report;
mod servers;

use std::{
    io::{self, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use clap::{Parser, Subcommand};
use sayw_runtime::{
    app::{self, App},
    lockdown,
    server::{ImageName, ServerName},
    site::{self, SiteFolder},
};

use crate::manager::{Wanted, What};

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
    /// Open the dashboard in your browser. Only you, on this device, can use it.
    Open {
        /// Print the link instead of opening a browser.
        #[arg(long)]
        no_browser: bool,
        /// How long the dashboard waits for its page before it closes.
        #[arg(long, hide = true, default_value_t = 15 * 60)]
        idle_seconds: u64,
    },
    /// Run a website from a folder, or an app. Only this device can open it.
    Run {
        /// A name for the server, such as my-site.
        name: ServerName,
        /// The website's folder. It needs an index.html.
        #[arg(required_unless_present = "app", conflicts_with = "app")]
        folder: Option<PathBuf>,
        /// Run an app from this container image instead of a website folder.
        #[arg(long, value_name = "IMAGE")]
        app: Option<ImageName>,
        /// The port the app listens on, if its image doesn't say.
        #[arg(long, value_name = "PORT", requires = "app", value_parser = clap::value_parser!(u16).range(1..))]
        app_port: Option<u16>,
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
        /// Give it another amount of RAM from now on.
        #[arg(long, value_name = "AMOUNT", value_parser = ram::parse)]
        ram: Option<u64>,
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
    /// What systemd runs for each app. Not for people.
    #[command(hide = true)]
    InternalApp {
        name: ServerName,
        #[arg(long)]
        port: u16,
        #[arg(long)]
        app_port: u16,
        #[arg(long)]
        image_id: String,
        #[arg(long)]
        log: PathBuf,
    },
    /// What systemd runs for each website. Not for people.
    #[command(hide = true)]
    InternalSite {
        #[arg(long)]
        name: ServerName,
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
        } => servers::scan(&storage).map(|d| format!("{:#}", report::json(&d))),
        Command::Scan {
            json: false,
            storage,
        } => servers::scan(&storage).map(|d| report::text(&d)),
        Command::Open {
            no_browser,
            idle_seconds,
        } => dashboard::open(!no_browser, Duration::from_secs(idle_seconds)),
        Command::Run {
            name,
            folder,
            app,
            app_port,
            ram,
        } => {
            let what = match (folder, app) {
                (Some(folder), _) => Some(What::Site(folder)),
                (None, Some(app)) => Some(What::App(app, app_port)),
                (None, None) => None,
            };
            match what {
                Some(what) => servers::run(Wanted {
                    name,
                    what,
                    ram_bytes: ram,
                }),
                None => Err("choose a website folder or an app".into()),
            }
        }
        Command::List => servers::list(),
        Command::Start { name, ram } => servers::start(&name, ram),
        Command::Stop { name } => servers::stop(&name),
        Command::Remove { name } => servers::remove(&name),
        Command::InternalApp {
            name,
            port,
            app_port,
            image_id,
            log,
        } => app::run(&App {
            name: &name,
            image_id: &image_id,
            port,
            app_port,
            log: &log,
        })
        .map(|()| String::new())
        .map_err(Into::into),
        Command::InternalSite { name, port, folder } => serve(name, port, &folder),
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
fn serve(name: ServerName, port: u16, folder: &Path) -> servers::Answer {
    let folder = SiteFolder::open(folder)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        lockdown::give_up_rights()?;
        site::serve(folder, name, listener).await?;
        Ok(String::new())
    })
}
