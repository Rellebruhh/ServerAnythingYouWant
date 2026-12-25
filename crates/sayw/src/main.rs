//! The `sayw` command.

mod app_options;
mod dashboard;
mod devices;
mod internal;
mod known_apps;
mod link;
mod manager;
mod pairing;
mod phone;
mod publish;
mod ram;
mod remote;
mod report;
mod servers;
mod setup;
mod terminal;

use std::{
    error::Error,
    io::{self, Write},
    num::NonZero,
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

use clap::{Parser, Subcommand, ValueEnum, builder::TypedValueParser};
use sayw_net::{code::PairingCode, device::DeviceName};
use sayw_runtime::server::{AppFolder, ServerName};

use crate::{
    app_options::Said,
    internal::Internal,
    known_apps::Choice,
    manager::{Changes, Wanted, What},
    remote::{Remote, UpdateOf},
    setup::Place,
};

/// Turn a device you already own into a home server.
#[derive(Parser)]
#[command(name = "sayw", version)]
struct Args {
    #[command(subcommand)]
    command: Command,
}

/// Where a command does its work.
#[derive(clap::Args)]
struct On {
    /// Do this on a paired device. It has to allow that first, with: sayw grant
    #[arg(long, value_name = "DEVICE")]
    on: Option<DeviceName>,
}

impl On {
    /// The paired device, or `None` if this one is meant.
    fn remote(self) -> Result<Option<Remote>, Box<dyn Error>> {
        self.on.map(Remote::new).transpose()
    }
}

#[derive(Subcommand)]
enum Command {
    /// Check what this device can host. Changes nothing.
    Scan {
        /// Print the result as JSON.
        #[arg(long)]
        json: bool,
        /// The folder where servers would be stored.
        #[arg(
            long,
            value_name = "FOLDER",
            default_value = "/var/lib",
            conflicts_with = "on"
        )]
        storage: PathBuf,
        #[command(flatten)]
        on: On,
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
    /// List popular apps that go by a short name.
    Apps,
    /// Run a website from a folder, or an app. Only this device and the ones that you
    /// pair with it can open it.
    Run(Run),
    /// Give an app the newest version of its image, or replace the files of a website on a
    /// paired device. A website on this device shows changes in its folder by itself.
    Update(Update),
    /// List your servers.
    List {
        #[command(flatten)]
        on: On,
    },
    /// Start a stopped server.
    Start {
        /// The server's name.
        name: ServerName,
        /// Give it another amount of RAM from now on.
        #[arg(long, value_name = "AMOUNT", value_parser = ram::parse)]
        ram: Option<u64>,
        #[command(flatten)]
        on: On,
    },
    /// Stop a server and keep its settings.
    Stop {
        /// The server's name.
        name: ServerName,
        #[command(flatten)]
        on: On,
    },
    /// Stop a server and forget its settings. Your website's folder isn't deleted.
    Remove {
        /// The server's name.
        name: ServerName,
        #[command(flatten)]
        on: On,
    },
    /// Make a running server public, so that anyone on the internet can open it.
    Publish {
        /// The server's name.
        name: ServerName,
        #[command(flatten)]
        on: On,
    },
    /// Make a public server private again.
    Unpublish {
        /// The server's name.
        name: ServerName,
        #[command(flatten)]
        on: On,
    },
    /// Keep servers on when you log out, and start them with this device.
    AlwaysOn {
        /// Without it, this shows what is set.
        setting: Option<Switch>,
    },
    /// Turn a small board into a home server that this device manages. The board needs no
    /// screen. Repeat this at any time, for example to install a newer version there.
    Setup {
        /// How you sign in to the board, such as pi@raspberrypi.local. Without it, this uses
        /// the Arduino UNO Q that is connected over USB.
        board: Option<Place>,
        /// Install this package on the board.
        #[arg(long, value_name = "FILE")]
        package: Option<PathBuf>,
        /// Where Linux lists what is connected over USB. For tests.
        #[arg(long, hide = true, default_value = "/sys/bus/usb/devices")]
        usb: PathBuf,
    },
    /// Pair two of your devices, so that each can open the other's servers.
    Pair {
        /// The code that your other device shows. Without it, this device shows a code.
        code: Option<PairingCode>,
    },
    /// List your paired devices and their servers.
    Devices,
    /// Let a paired device manage this one: run, update, stop and remove servers here, and
    /// make them public.
    Grant {
        /// The device's name.
        name: DeviceName,
    },
    /// Take the right to manage this device back. The other device stays paired.
    Revoke {
        /// The device's name.
        name: DeviceName,
    },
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
    #[command(flatten)]
    Internal(Internal),
}

#[derive(clap::Args)]
struct Run {
    /// A name for the server, such as my-site.
    name: ServerName,
    /// The website's folder on this device. It needs an index.html.
    #[arg(required_unless_present = "app", conflicts_with_all = ["app", "temp", "set", "user", "arguments"])]
    folder: Option<PathBuf>,
    /// Run this app instead of a website: a name from the list that `sayw apps` shows, or the
    /// address of a container image.
    #[arg(long, value_name = "APP")]
    app: Option<Choice>,
    /// The port the app listens on, if its image doesn't say.
    #[arg(long, value_name = "PORT", requires = "app", value_parser = clap::value_parser!(u16).range(1..).try_map(NonZero::try_from))]
    app_port: Option<NonZero<u16>>,
    /// Keep the app's files in this folder when it stops, such as /data. Folders that its
    /// image declares as volumes are kept anyway.
    #[arg(long, value_name = "FOLDER", requires = "app")]
    keep: Vec<AppFolder>,
    /// The most RAM the server may use, such as 128MB or 1.5GB.
    #[arg(long, value_name = "AMOUNT", value_parser = ram::parse)]
    ram: Option<u64>,
    #[command(flatten)]
    said: Said,
    #[command(flatten)]
    on: On,
}

impl Run {
    fn carry_out(self) -> servers::Answer {
        let mut next_step = None;
        let what = match (self.folder, self.app) {
            (Some(folder), _) => What::Site(folder),
            (None, Some(app)) => {
                let known = app.known;
                if let (None, Some(known)) = (self.ram, known) {
                    return Err(known.choose_ram().into());
                }
                let app = app.wanted(self.app_port, self.keep, self.said.complete()?)?;
                next_step = known.map(|known| known.next_step(&app.options));
                What::App(app)
            }
            (None, None) => return Err("choose a website folder or an app".into()),
        };
        let wanted = Wanted {
            name: self.name,
            what,
            ram_bytes: self.ram,
        };
        let text = match self.on.remote()? {
            Some(device) => device.run(wanted),
            None => servers::run(wanted),
        }?;
        Ok(match next_step {
            Some(next_step) => format!("{text}\n\n{next_step}"),
            None => text,
        })
    }
}

#[derive(clap::Args)]
struct Update {
    /// The server's name.
    name: ServerName,
    /// The folder with the new files of a website. It needs an index.html.
    #[arg(requires = "on", conflicts_with_all = ["app", "app_port", "keep", "temp", "set", "unset", "user", "arguments"])]
    folder: Option<PathBuf>,
    /// Run the app from this container image from now on, such as another version.
    #[arg(long, value_name = "IMAGE")]
    app: Option<Choice>,
    /// The app listens on this port from now on.
    #[arg(long, value_name = "PORT", value_parser = clap::value_parser!(u16).range(1..).try_map(NonZero::try_from))]
    app_port: Option<NonZero<u16>>,
    /// Keep the app's files in this folder too when it stops.
    #[arg(long, value_name = "FOLDER")]
    keep: Vec<AppFolder>,
    /// Take a setting back, so that the app uses its own.
    #[arg(long, value_name = "NAME")]
    unset: Vec<String>,
    #[command(flatten)]
    said: Said,
    #[command(flatten)]
    on: On,
}

impl Update {
    fn carry_out(self) -> servers::Answer {
        let changes = Changes {
            image: self.app.map(|app| app.image),
            port: self.app_port,
            keeps: self.keep,
            options: self.said.complete()?,
            unset: self.unset,
        };
        match (self.on.remote()?, self.folder) {
            (Some(device), Some(folder)) => device.update(&UpdateOf {
                name: &self.name,
                folder: &folder,
            }),
            (Some(device), None) => device.update_app(&self.name, changes),
            (None, _) => servers::update(&self.name, changes),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, ValueEnum)]
enum Switch {
    On,
    Off,
}

fn main() -> ExitCode {
    #[cfg(target_os = "android")]
    leave_out_harmless_panics();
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

/// A library that lists the networks would like to ask Java about them. Without Java it
/// panics and catches that itself, so nothing is wrong except for the message.
#[cfg(target_os = "android")]
fn leave_out_harmless_panics() {
    let show = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |panic| {
        let is_harmless = |place: &std::panic::Location<'_>| place.file().contains("ndk-context");
        if !panic.location().is_some_and(is_harmless) {
            show(panic);
        }
    }));
}

fn run(command: Command) -> servers::Answer {
    match command {
        Command::Scan { json, storage, on } => match on.remote()? {
            Some(device) => device.scan(json),
            None => servers::scan(&storage).map(|device| {
                if json {
                    format!("{:#}", report::json(&device))
                } else {
                    report::text(&device)
                }
            }),
        },
        Command::Open {
            no_browser,
            idle_seconds,
        } => dashboard::open(!no_browser, Duration::from_secs(idle_seconds)),
        Command::Apps => Ok(known_apps::list()),
        Command::Run(run) => run.carry_out(),
        Command::Update(update) => update.carry_out(),
        Command::List { on } => match on.remote()? {
            Some(device) => device.list(),
            None => servers::list(),
        },
        Command::Start { name, ram, on } => match on.remote()? {
            Some(device) => device.start(&name, ram),
            None => servers::start(&name, ram),
        },
        Command::Stop { name, on } => match on.remote()? {
            Some(device) => device.stop(&name),
            None => servers::stop(&name),
        },
        Command::Remove { name, on } => match on.remote()? {
            Some(device) => device.remove(&name),
            None => servers::remove(&name),
        },
        Command::Publish { name, on } => match on.remote()? {
            Some(device) => device.publish(&name),
            None => publish::publish(&name),
        },
        Command::Unpublish { name, on } => match on.remote()? {
            Some(device) => device.unpublish(&name),
            None => publish::unpublish(&name),
        },
        Command::AlwaysOn { setting } => {
            servers::always_on(setting.map(|setting| setting == Switch::On))
        }
        Command::Setup {
            board,
            package,
            usb,
        } => setup::run(setup::Wanted {
            place: board,
            package,
            usb,
        }),
        Command::Pair { code } => devices::pair(code.as_ref()),
        Command::Devices => devices::list(),
        Command::Grant { name } => devices::grant(&name),
        Command::Revoke { name } => devices::revoke(&name),
        Command::Unpair { name } => devices::unpair(&name),
        Command::Bench { name } => devices::bench(&name),
        Command::Internal(command) => internal::run(command),
    }
}
