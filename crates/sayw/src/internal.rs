//! The commands that only other programs run. Most of them are services of systemd.

use std::{
    env,
    error::Error,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
};

use clap::Subcommand;
use sayw_net::network::Networks;
use sayw_runtime::{
    app::{self, App},
    lockdown, network,
    options::{APP_OPTIONS, AppOptions},
    public_link::{self, Link},
    server::{AppFolder, ServerName},
    site::{self, SiteFolder},
    visitors::Door,
};

use crate::{
    devices, link, phone, remote,
    servers::{self, Answer},
    terminal,
};

#[derive(Subcommand)]
pub enum Internal {
    /// What systemd runs when the user logs in, or when the device starts. Not for people.
    #[command(hide = true, name = "internal-resume")]
    Resume {
        /// Where the kernel lists the routes of this device. For tests.
        #[arg(long, default_value = network::ROUTES)]
        routes: PathBuf,
    },
    /// What systemd runs for each app. Not for people.
    #[command(hide = true, name = "internal-app")]
    App {
        name: ServerName,
        #[arg(long)]
        port: u16,
        #[arg(long)]
        app_port: u16,
        #[arg(long)]
        image_id: String,
        #[arg(long)]
        keep: Vec<AppFolder>,
        #[arg(long)]
        log: PathBuf,
    },
    /// What systemd runs for each public server. Not for people.
    #[command(hide = true, name = "internal-public")]
    Public {
        name: ServerName,
        #[arg(long)]
        port: u16,
        #[arg(long)]
        image_id: String,
        #[arg(long)]
        log: PathBuf,
    },
    /// What systemd runs for each website. Not for people.
    #[command(hide = true, name = "internal-site")]
    Site {
        #[arg(long)]
        name: ServerName,
        #[arg(long)]
        port: u16,
        folder: PathBuf,
    },
    /// What the app on a phone runs. Not for people.
    #[command(hide = true, name = "internal-phone")]
    Phone {
        /// What the user calls the phone.
        #[arg(long)]
        name: String,
        folder: PathBuf,
    },
    /// What it runs for each website. Not for people.
    #[command(hide = true, name = "internal-phone-site")]
    PhoneSite {
        #[arg(long)]
        name: ServerName,
        #[arg(long)]
        ram_bytes: u64,
        /// The file where visitors come in.
        #[arg(long)]
        door: PathBuf,
        folder: PathBuf,
    },
    /// What systemd runs to keep paired devices connected. Not for people.
    #[command(hide = true, name = "internal-link")]
    Link {
        /// Stay away from all networks. For tests.
        #[arg(long)]
        only_this_device: bool,
        /// On a phone, the folder with the files where programs let others in.
        #[arg(long)]
        doors: Option<PathBuf>,
        folder: PathBuf,
    },
    /// What systemd runs to carry out the orders of paired devices. Not for people.
    #[command(hide = true, name = "internal-orders")]
    Orders { folder: PathBuf },
    /// What "sayw setup" runs on a board, to pair it. Not for people.
    #[command(hide = true, name = "internal-meet")]
    Meet,
}

/// Runs one until it ends, or until systemd stops it.
pub fn run(command: Internal) -> Answer {
    match command {
        Internal::Resume { routes } => servers::resume(&routes),
        Internal::App {
            name,
            port,
            app_port,
            image_id,
            keep,
            log,
        } => {
            let options = AppOptions::from_service(env::var_os(APP_OPTIONS));
            app::run(&App {
                name: &name,
                image_id: &image_id,
                port,
                app_port,
                keeps: &keep,
                options: &options?,
                log: &log,
            })?;
            Ok(String::new())
        }
        Internal::Public {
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
        Internal::Site { name, port, folder } => serve(name, port, &folder),
        Internal::Phone { name, folder } => match phone::run(&folder, &name) {
            Ok(()) => Ok(String::new()),
            Err(error) => Err(error as Box<dyn Error>),
        },
        Internal::PhoneSite {
            name,
            ram_bytes,
            door,
            folder,
        } => phone::serve(name, ram_bytes, &door, &folder),
        Internal::Link {
            only_this_device,
            doors,
            folder,
        } => {
            let networks = if only_this_device {
                Networks::ThisDeviceOnly
            } else {
                Networks::All
            };
            match link::run(&folder, networks, doors) {
                Ok(()) => Ok(String::new()),
                Err(error) => Err(error as Box<dyn Error>),
            }
        }
        Internal::Orders { folder } => match remote::run(&folder) {
            Ok(()) => Ok(String::new()),
            Err(error) => Err(error as Box<dyn Error>),
        },
        Internal::Meet => devices::meet(),
    }
}

/// Serves one website until systemd stops it.
fn serve(name: ServerName, port: u16, folder: &Path) -> Answer {
    let folder = SiteFolder::open(folder)?;
    terminal::wait_for(async {
        let door = Door::open(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port))?;
        lockdown::give_up_rights()?;
        site::serve(folder, name, door).await?;
        Ok(String::new())
    })?
}
