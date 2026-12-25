//! The program behind the app on a phone. It looks after the servers and the connection to
//! paired devices for as long as the app runs.

use std::{
    env,
    error::Error,
    io::Read,
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    process,
    sync::{Arc, Mutex, PoisonError},
    thread,
    time::Duration,
};

use sayw_core::{files, scan};
use sayw_net::{
    message::{self, MessageError},
    qr,
};
use sayw_runtime::{host::HostError, network, phone::Phone, ram_limit, upload::SitePath};
use tokio::runtime::{Builder, Runtime};

use super::{
    app::{Part, Request},
    battery::{Battery, Pause},
    when_input_ends,
};
use crate::{
    link::Devices,
    manager::Manager,
    pairing::Pairing,
    remote::{Ending, obey, take_orders},
    report,
    servers::rows,
};

/// How many orders of paired devices are carried out at the same time.
const ORDERS_AT_ONCE: usize = 4;

/// How many requests of the app are answered at the same time. A website that arrives takes
/// one of them for a while.
const ANSWERS_AT_ONCE: usize = 4;

/// How long the app may be silent when it is its turn, or take nothing.
const PATIENCE: Duration = Duration::from_secs(60);

/// The most points that a picture may have. Codes are easy to find with far fewer.
const MOST_POINTS: u32 = 1 << 22;

/// How long to wait if the app can't be let in, for example because too many files are open.
const PAUSE: Duration = Duration::from_millis(500);

/// Everything that the app can ask about.
struct Supervisor {
    phone: Arc<Phone>,
    manager: Manager,
    devices: Arc<Devices>,
    pairing: Arc<Pairing>,
    /// Only for pairing, which talks to another device.
    runtime: Runtime,
    pause: Mutex<Option<Pause>>,
    ending: Ending,
}

/// Runs until the app ends or closes the input of this program. `folder` holds everything that
/// is saved for the user, and `name` is what the user calls the phone.
///
/// # Errors
///
/// Returns an error if it can't start.
pub fn run(folder: &Path, name: &str) -> Result<(), Box<dyn Error + Send + Sync>> {
    // As long as there are no other threads.
    let has_ram_limits = ram_limit::is_possible();
    let doors = folder.join("run");
    files::private_folder(&doors)?;
    // An earlier run may take a moment to end.
    let _only_one = files::lock(&doors)?;
    let phone = Arc::new(Phone::open(env::current_exe()?, doors.clone())?);
    phone.begin_pause(&Pause::Unknown.to_string())?;
    let closing = Arc::clone(&phone);
    when_input_ends(move || {
        closing.close();
        process::exit(0);
    })?;

    let facts = scan::Phone {
        name: name.to_owned(),
        has_ram_limits,
    };
    let manager = Manager::on_phone(folder, Arc::clone(&phone), facts)?;
    // An earlier run may have been cut short.
    manager.tidy();
    let devices = Arc::new(Devices::on_phone(folder, name, Arc::clone(&phone))?);
    let supervisor = Arc::new(Supervisor {
        phone,
        manager,
        pairing: Arc::new(Pairing::new(Arc::clone(&devices))),
        devices,
        runtime: Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()?,
        pause: Mutex::new(Some(Pause::Unknown)),
        ending: Ending::default(),
    });
    let app = UnixListener::bind(doors.join("app"))?;
    thread::scope(|scope| {
        for _ in 0..ORDERS_AT_ONCE {
            let Supervisor {
                phone,
                manager,
                ending,
                ..
            } = &*supervisor;
            scope.spawn(|| take_orders(phone, manager, ending));
        }
        for _ in 0..ANSWERS_AT_ONCE {
            scope.spawn(|| supervisor.listen(&app));
        }
        if let Err(error) = supervisor.devices.connect() {
            eprintln!("Paired devices can't be reached yet: {error}");
        }
    });
    Ok(())
}

/// Receives a picture, and looks for a pairing code in it.
fn find_code(
    app: &mut UnixStream,
    width: u32,
    height: u32,
) -> Result<Vec<Part>, Box<dyn Error + Send + Sync>> {
    let points = width.checked_mul(height);
    let points = points.filter(|points| *points <= MOST_POINTS);
    let points = points.ok_or("this picture is too large")?;
    let mut picture = vec![0; points.try_into()?];
    app.read_exact(&mut picture)?;
    Ok(vec![Part::Code(qr::find(&picture, width.try_into()?))])
}

impl Supervisor {
    fn listen(self: &Arc<Self>, app: &UnixListener) {
        loop {
            match app.accept() {
                // If this fails, the app isn't there any more.
                Ok((mut app, _)) => self.answer(&mut app).unwrap_or_default(),
                Err(_) => thread::sleep(PAUSE),
            }
        }
    }

    fn answer(self: &Arc<Self>, app: &mut UnixStream) -> Result<(), MessageError> {
        let patience = Some(PATIENCE);
        app.set_read_timeout(patience)
            .and_then(|()| app.set_write_timeout(patience))
            .map_err(MessageError::Connection)?;
        let result = match message::read(app) {
            Ok(Request::Order(order)) => {
                obey(order, app, &self.manager, &self.ending);
                return Ok(());
            }
            Ok(Request::FindCode { width, height }) => find_code(app, width, height),
            Ok(request) => self.carry_out(request),
            Err(error @ MessageError::Connection(_)) => return Err(error),
            Err(error) => Err(error.into()),
        };
        let end = match result {
            Ok(parts) => {
                for part in parts {
                    message::write(app, &part)?;
                }
                Part::Done
            }
            Err(error) => Part::Problem {
                text: report::sentence(&error.to_string()),
            },
        };
        message::write(app, &end)
    }

    fn carry_out(
        self: &Arc<Self>,
        request: Request,
    ) -> Result<Vec<Part>, Box<dyn Error + Send + Sync>> {
        match request {
            Request::State => return self.state(),
            // They are carried out elsewhere, because they are more than one message.
            Request::Order(_) | Request::FindCode { .. } => {}
            Request::Publishable(paths) => {
                let may_be = |path: String| SitePath::try_from(path).is_ok();
                let publishable = paths.into_iter().map(may_be).collect();
                return Ok(vec![Part::Publishable(publishable)]);
            }
            Request::Devices => {
                let devices = self.devices.all()?;
                return Ok(devices.into_iter().map(Part::Device).collect());
            }
            Request::Pairing => return Ok(vec![Part::Pairing(self.pairing.step())]),
            Request::Pair { code } => {
                let code = code.map(|code| code.parse()).transpose()?;
                let _inside = self.runtime.enter();
                self.pairing.begin(code);
            }
            Request::TypeNumber(number) => self.pairing.type_number(&number)?,
            Request::Agree => self.pairing.agree()?,
            Request::EndPairing => self.pairing.end(),
            Request::LetManage { device, may } => self.devices.let_manage(&device, may)?,
            Request::Unpair { device } => self.devices.remove(&device)?,
            Request::Battery(battery) => self.follow(battery)?,
            Request::NetworkChanged => self.devices.network_changed()?,
        }
        Ok(Vec::new())
    }

    fn state(&self) -> Result<Vec<Part>, Box<dyn Error + Send + Sync>> {
        let device = self.manager.device(&self.manager.servers()?)?;
        let phone = Part::Phone {
            name: self.devices.this_device()?.name().clone(),
            scan: report::json(&device),
            pause: self.manager.pause().map(|reason| report::sentence(&reason)),
        };
        let servers = rows(&self.manager)?.into_iter().map(Part::Server);
        Ok([phone].into_iter().chain(servers).collect())
    }

    /// Stops the servers if the battery needs that, and starts them again afterwards.
    fn follow(self: &Arc<Self>, battery: Battery) -> Result<(), HostError> {
        // Held until the end, so that an earlier state never comes after a later one.
        let mut pause = self.pause.lock().unwrap_or_else(PoisonError::into_inner);
        let before = *pause;
        *pause = battery.pause(before);
        match *pause {
            // Also if it was so before, because one of them may not have ended then.
            Some(reason) => self.phone.begin_pause(&reason.to_string())?,
            None if before.is_none() => {}
            None => {
                self.phone.end_pause();
                // The next state of the battery doesn't have to wait for that.
                let supervisor = Arc::clone(self);
                thread::spawn(move || supervisor.resume());
            }
        }
        Ok(())
    }

    /// Starts every server that the user hasn't stopped.
    fn resume(&self) {
        // Only apps wait for the network, and a phone has none.
        let problems = self.manager.resume(Path::new(network::ROUTES));
        for problem in problems.unwrap_or_else(|error| vec![error.to_string()]) {
            eprintln!("{problem}");
        }
    }
}
