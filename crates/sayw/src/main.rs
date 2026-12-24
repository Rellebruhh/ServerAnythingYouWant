//! The `sayw` command.

mod dashboard;
mod devices;
mod link;
mod manager;
mod publish;
mod ram;
mod report;
mod servers;
mod terminal;

use std::{
    error::Error,
    io::{self, Write},
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};

use clap::{Parser, Subcommand, ValueEnum};
use sayw_net::{code::PairingCode, device::DeviceName, network::Networks};
use sayw_runtime::{
    app::{self, App},
    lockdown, network,
    public_link::{self, Link},
    server::{ImageName, ServerName},
    site::{self, SiteFolder},
    visitors::Door,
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
    /// Run a website from a folder, or an app. Only this device and the ones that you
    /// pair with it can open it.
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
    /// Make a running server public, so that anyone on the internet can open it.
    Publish {
        /// The server's name.
        name: ServerName,
    },
    /// Make a public server private again.
    Unpublish {
        /// The server's name.
        name: ServerName,
    },
    /// Keep servers on when you log out, and start them with this device.
    AlwaysOn {
        /// Without it, this shows what is set.
        setting: Option<Switch>,
    },
    /// Pair two of your devices, so that each can open the other's servers.
    Pair {
        /// The code that your other device shows. Without it, this device shows a code.
        code: Option<PairingCode>,
    },
    /// List your paired devices and their servers.
    Devices,
    /// Forget a paired device. It can't open servers on this device any more.
    Unpair {
        /// The device's name.
        name: DeviceName,
    },
    /// Measure how fast the connection to a paired device is.
    Bench {
        /// The device's name.
        name: DeviceName,
    },
    /// What systemd runs when the user logs in, or when the device starts. Not for people.
    #[command(hide = true)]
    InternalResume {
        /// Where the kernel lists the routes of this device. For tests.
        #[arg(long, default_value = network::ROUTES)]
        routes: PathBuf,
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
    /// What systemd runs for each public server. Not for people.
    #[command(hide = true)]
    InternalPublic {
        name: ServerName,
        #[arg(long)]
        port: u16,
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
    /// What systemd runs to keep paired devices connected. Not for people.
    #[command(hide = true)]
    InternalLink {
        /// Stay away from all networks. For tests.
        #[arg(long)]
        only_this_device: bool,
        folder: PathBuf,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Switch {
    On,
    Off,
}

fn main() -> ExitCode {
    let text = match run(Args::parse().command) {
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

fn run(command: Command) -> servers::Answer {
    match command {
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
        Command::Publish { name } => publish::publish(&name),
        Command::Unpublish { name } => publish::unpublish(&name),
        Command::AlwaysOn { setting } => {
            servers::always_on(setting.map(|setting| setting == Switch::On))
        }
        Command::Pair { code } => devices::pair(code.as_ref()),
        Command::Devices => devices::list(),
        Command::Unpair { name } => devices::unpair(&name),
        Command::Bench { name } => devices::bench(&name),
        Command::InternalResume { routes } => servers::resume(&routes),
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
        Command::InternalPublic {
            name,
            port,
            image_id,
            log,
        } => public_link::run(&Link {
            name: &name,
            port,
            image_id: &image_id,
            log: &log,
        })
        .map(|()| String::new())
        .map_err(Into::into),
        Command::InternalSite { name, port, folder } => serve(name, port, &folder),
        Command::InternalLink {
            only_this_device,
            folder,
        } => {
            let networks = if only_this_device {
                Networks::ThisDeviceOnly
            } else {
                Networks::All
            };
            match link::run(&folder, networks) {
                Ok(()) => Ok(String::new()),
                Err(error) => Err(error as Box<dyn Error>),
            }
        }
    }
}

/// Serves one website until systemd stops it.
fn serve(name: ServerName, port: u16, folder: &Path) -> servers::Answer {
    let folder = SiteFolder::open(folder)?;
    terminal::wait_for(async {
        let door = Door::open(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        lockdown::give_up_rights()?;
        site::serve(folder, name, door).await?;
        Ok(String::new())
    })?
}
