//! Carries out the orders of devices that may manage this one. systemd runs it in the
//! background, but only while there is such a device. On a phone, the program that looks after
//! the servers does it.

use std::{
    error::Error,
    io::{self, Read},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    process,
    sync::{PoisonError, RwLock, RwLockReadGuard},
    thread,
    time::{Duration, Instant},
};

use rustix::event::{PollFd, PollFlags, poll};
use sayw_net::message::{self, MessageError};
use sayw_runtime::{
    background::Service,
    container::Progress,
    phone::Phone,
    server::ServerName,
    upload::{Upload, UploadError},
};
use tokio::{
    signal::unix::{SignalKind, signal},
    sync::watch,
    time::sleep,
};

use super::{Done, FileHeader, Known, Order, Reply, Size, has_news};
use crate::{
    link::Request,
    manager::{
        Manager, ManagerError, Publishable, Step, Wanted, What, fetch_tailscale, has_tailscale,
    },
    publish::{Exposed, takes_too_long},
    report,
    servers::{Hint, Removed, Started, Updated, reach_soon, rows},
    terminal::wait_for,
};

/// How many orders are carried out at the same time.
const AT_ONCE: usize = 4;

/// How long to wait before looking again for the program that connects devices. systemd
/// starts it again within a second or two.
const PAUSE: Duration = Duration::from_millis(500);

/// How often to look whether the other device is still there while its user signs in.
const EVERY: Duration = Duration::from_millis(200);

/// How long the other device may be silent when it is its turn, or take nothing.
const PATIENCE: Duration = Duration::from_secs(60);

/// How long the other device may take to notice that something went wrong.
const PATIENCE_AFTER_PROBLEM: Duration = Duration::from_secs(10);

/// Carries out orders until systemd stops this program. `folder` holds everything that is
/// saved for the user.
///
/// # Errors
///
/// Returns an error if it can't start.
pub fn run(folder: &Path) -> Result<(), Box<dyn Error + Send + Sync>> {
    let manager = Manager::open_in(folder)?;
    // An earlier run may have been cut short.
    manager.tidy();
    let link = Service::link(PathBuf::new(), folder.to_path_buf());
    let control = link
        .control()
        .ok_or("this is run by systemd, not by people")?;
    let ending = Ending::default();
    thread::scope(|scope| {
        // If this can't wait for the signal, it simply ends the program at once.
        scope.spawn(|| ending.wait().ok());
        for _ in 0..AT_ONCE {
            scope.spawn(|| {
                loop {
                    if wait_for_order(&control, &manager, &ending).is_err() {
                        thread::sleep(PAUSE);
                    }
                }
            });
        }
    });
    Ok(())
}

/// Carries out orders on a phone, one after another, for as long as this program runs.
pub fn take_orders(phone: &Phone, manager: &Manager, ending: &Ending) {
    let control = phone.control();
    let mut starts = 0;
    loop {
        // Looking again and again would use up the battery.
        starts = phone.wait_for_start(starts);
        while phone.is_link_running() {
            // It may only be about to listen.
            if wait_for_order(&control, manager, ending).is_err() {
                thread::sleep(PAUSE);
            }
        }
    }
}

/// Ends this program when systemd wants that, for example because no device may manage this
/// one any more. What it is doing comes to an end first, if that doesn't take long.
#[derive(Default)]
pub struct Ending {
    has_begun: watch::Sender<bool>,
    /// Held while an order is carried out.
    orders: RwLock<()>,
}

impl Ending {
    fn wait(&self) -> io::Result<()> {
        wait_for(async {
            signal(SignalKind::terminate())?.recv().await;
            io::Result::Ok(())
        })??;
        self.has_begun.send_replace(true);
        // systemd ends the program by force if this takes longer than half a minute.
        let _no_order = self.orders.write();
        process::exit(0);
    }

    /// Holds it off until the result is dropped.
    fn hold_off(&self) -> RwLockReadGuard<'_, ()> {
        self.orders.read().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Waits until a device gives an order, and carries it out. Fails if the program that
/// connects devices isn't there.
fn wait_for_order(control: &Path, manager: &Manager, ending: &Ending) -> Result<(), MessageError> {
    let mut device = UnixStream::connect(control).map_err(MessageError::Connection)?;
    message::write(&mut device, &Request::TakeOrders)?;
    let mut news = [PollFd::new(&device, PollFlags::IN)];
    while let Err(error) = poll(&mut news, None) {
        if error != rustix::io::Errno::INTR {
            return Err(MessageError::Connection(error.into()));
        }
    }
    let limit = |set: fn(&UnixStream, Option<Duration>) -> io::Result<()>| {
        set(&device, Some(PATIENCE)).map_err(MessageError::Connection)
    };
    limit(UnixStream::set_read_timeout)?;
    limit(UnixStream::set_write_timeout)?;
    // Whoever gives an order also learns what has become of it.
    let _until_answered = ending.hold_off();
    match message::read(&mut device) {
        Ok(order) => obey(order, &mut device, manager, ending),
        Err(MessageError::NotUnderstood(_)) => {
            answer(&mut device, Err(Failure::NotUnderstood)).ok();
        }
        Err(error) => return Err(error),
    }
    Ok(())
}

/// Carries out an order, and tells whoever has given it how that went.
pub fn obey(order: Order, device: &mut UnixStream, manager: &Manager, ending: &Ending) {
    let result = carry_out(order, device, manager, ending);
    // From here on, only the other side can have a problem.
    answer(device, result).ok();
}

/// Why an order wasn't carried out.
#[derive(Debug)]
enum Failure {
    /// Something is in the way.
    Refused(ManagerError),
    /// A newer version of this program may know what this means.
    NotUnderstood,
    /// The other device isn't there any more, so nobody can be told.
    Gone,
}

impl From<ManagerError> for Failure {
    fn from(error: ManagerError) -> Self {
        Self::Refused(error)
    }
}

impl From<UploadError> for Failure {
    fn from(error: UploadError) -> Self {
        Self::Refused(error.into())
    }
}

impl From<MessageError> for Failure {
    fn from(error: MessageError) -> Self {
        match error {
            MessageError::Connection(_) => Self::Gone,
            MessageError::TooLong | MessageError::NotUnderstood(_) => Self::NotUnderstood,
        }
    }
}

/// Tells the other device how it went.
fn answer(device: &mut UnixStream, result: Result<Reply, Failure>) -> Result<(), MessageError> {
    let (text, hint) = match result {
        Ok(reply) => return message::write(device, &reply),
        Err(Failure::Refused(error)) => (error.to_string(), Hint::for_error(&error)),
        Err(Failure::NotUnderstood) => {
            let text = "this needs a newer version of sayw than the one here";
            (text.to_owned(), None)
        }
        Err(Failure::Gone) => return Ok(()),
    };
    message::write(device, &Reply::Problem { text, hint })?;
    // It may still be sending files. If this end closed at once, the answer could get lost.
    let started = Instant::now();
    device
        .set_read_timeout(Some(PATIENCE_AFTER_PROBLEM))
        .map_err(MessageError::Connection)?;
    let mut rest = vec![0; 64 * 1024];
    while started.elapsed() < PATIENCE_AFTER_PROBLEM {
        if !device.read(&mut rest).is_ok_and(|bytes| bytes > 0) {
            break;
        }
    }
    Ok(())
}

fn carry_out(
    order: Order,
    device: &mut UnixStream,
    manager: &Manager,
    ending: &Ending,
) -> Result<Reply, Failure> {
    let done = match order {
        Order::Scan { json } => {
            let found = manager.device(&manager.servers()?)?;
            Done::Text(if json {
                format!("{:#}", report::json(&found))
            } else {
                report::text(&found)
            })
        }
        Order::List => {
            for row in rows(manager)? {
                message::write(device, &Reply::Row(row))?;
            }
            Done::Ok
        }
        Order::RunSite {
            name,
            ram_bytes,
            size,
        } => {
            // Before the files are on their way.
            manager.check_new(&name, ram_bytes)?;
            let upload = receive(device, manager, &name, size)?;
            let what = What::Site(upload.path().to_path_buf());
            let started = create(device, manager, name, what, ram_bytes)?;
            upload.keep();
            started
        }
        Order::RunApp {
            name,
            app,
            ram_bytes,
        } => create(device, manager, name, What::App(app), ram_bytes)?,
        Order::Update { name, size } => {
            manager.find_site(&name)?;
            let upload = receive(device, manager, &name, size)?;
            tell(device, Step::Starting)?;
            let replaced = manager.replace_site(&name, upload.path(), Progress::Hidden)?;
            upload.keep();
            Done::Updated(Updated::new(manager, Some(replaced))?)
        }
        Order::UpdateApp { name, changes } => {
            let on_step = |step| tell(device, step).map_err(|_| ManagerError::Cancelled);
            let updated = manager.update_app(&name, changes, Progress::Hidden, on_step)?;
            Done::Updated(Updated::new(manager, updated)?)
        }
        Order::Start { name, ram_bytes } => {
            let server = manager.start(&name, ram_bytes, Progress::Hidden)?;
            let reach = reach_soon(manager, &server)?;
            Done::Started(Started::new(&server, reach))
        }
        Order::Stop { name } => {
            manager.stop(&name)?;
            Done::Ok
        }
        Order::Remove { name, may_delete } => match manager.remove(&name, may_delete) {
            Ok(server) => Done::Removed(Removed::new(&server, manager.files(&server).is_some())),
            Err(ManagerError::HoldsFiles(_, files)) => return Ok(Reply::HoldsFiles(files)),
            Err(error) => return Err(error.into()),
        },
        Order::Publish { name, is_confirmed } => {
            let wanted = manager.check_public(&name)?;
            if !wanted.server.is_public() && !is_confirmed {
                return Ok(Reply::IsPrivate(Exposed::new(manager, &wanted.server)));
            }
            publish(device, manager, ending, &wanted)?
        }
        Order::Unpublish { name } => Done::Private {
            was_public: manager.unpublish(&name)?,
        },
    };
    Ok(Reply::Done(done))
}

/// Makes a server public. The other device shows its user what to do for that. If it goes
/// away before the user knows how that went, the server is private again.
fn publish(
    device: &mut UnixStream,
    manager: &Manager,
    ending: &Ending,
    wanted: &Publishable,
) -> Result<Done, Failure> {
    let name = &wanted.server.name;
    if !has_tailscale() {
        tell(device, Step::Downloading)?;
    }
    let image_id = fetch_tailscale(Progress::Hidden).map_err(ManagerError::from)?;
    tell(device, Step::Starting)?;
    let device = &*device;
    let on_task = |task| {
        // If this fails, the device has gone, which is noticed below.
        message::write(&mut &*device, &Reply::Task(task)).ok();
    };
    let published = wait_for(async {
        let gives_up = gives_up(device, ending);
        manager.publish(wanted, &image_id, on_task, gives_up).await
    });
    let address = published.map_err(|error| ManagerError::Other(error.into()))??;
    message::write(&mut &*device, &Reply::IsPublic(address)).ok();
    // The answer, or the news that there won't be one.
    wait_for(gives_up(device, ending)).ok();
    let is_known = has_news(device) && message::read::<Known>(&mut &*device).is_ok();
    if !is_known && !wanted.server.is_public() {
        manager.unpublish(name)?;
    }
    Ok(Done::Ok)
}

/// Ends with the reason once nobody is there who could sign in, or once that takes too long.
async fn gives_up(device: &UnixStream, ending: &Ending) -> String {
    let mut has_begun = ending.has_begun.subscribe();
    // It says nothing while its user signs in, so any news is that it has gone.
    let has_gone = async {
        while !has_news(device) {
            sleep(EVERY).await;
        }
    };
    let reason = tokio::select! {
        () = has_gone => "it was cancelled",
        _ = has_begun.wait_for(|has_begun| *has_begun) => "this device takes no more orders",
        reason = takes_too_long() => reason,
    };
    reason.to_owned()
}

fn create(
    device: &mut UnixStream,
    manager: &Manager,
    name: ServerName,
    what: What,
    ram_bytes: Option<u64>,
) -> Result<Done, Failure> {
    let wanted = Wanted {
        name,
        what,
        ram_bytes,
    };
    let on_step = |step| tell(device, step).map_err(|_| ManagerError::Cancelled);
    let server = manager.create(wanted, Progress::Hidden, on_step)?;
    Ok(Done::Started(Started::new(&server, None)))
}

/// Tells the other device what happens next. Fails if it isn't there any more, because then
/// its user has cancelled the order.
fn tell(device: &mut UnixStream, step: Step) -> Result<(), Failure> {
    // It says nothing while it waits, so any news is that it has gone.
    if has_news(device) {
        return Err(Failure::Gone);
    }
    Ok(message::write(device, &Reply::Step(step))?)
}

/// Stores the files of a website. They are deleted again unless a server uses them.
fn receive(
    device: &mut UnixStream,
    manager: &Manager,
    name: &ServerName,
    size: Size,
) -> Result<Upload, Failure> {
    let mut upload = manager.uploads().begin(name, size.files, size.bytes)?;
    message::write(device, &Reply::SendFiles)?;
    for _ in 0..size.files {
        let FileHeader { path, bytes } = message::read(device)?;
        let mut file = upload.create(&path, bytes)?;
        let copied = copy(device, &mut file, bytes)?;
        if copied < bytes {
            return Err(Failure::Gone);
        }
    }
    upload.finish()?;
    Ok(upload)
}

/// Writes this many bytes into a file. Returns how many have arrived.
fn copy(device: &mut UnixStream, file: &mut impl io::Write, bytes: u64) -> Result<u64, Failure> {
    let mut block = vec![0; 256 * 1024];
    let mut left = bytes;
    while left > 0 {
        let most = usize::try_from(left).map_or(block.len(), |left| left.min(block.len()));
        let arrived = match device.read(block.get_mut(..most).unwrap_or_default()) {
            Ok(0) | Err(_) => break,
            Ok(arrived) => arrived,
        };
        let part = block.get(..arrived).unwrap_or_default();
        file.write_all(part).map_err(UploadError::Files)?;
        left = left.saturating_sub(arrived.try_into().unwrap_or(left));
    }
    Ok(bytes.saturating_sub(left))
}

#[cfg(test)]
mod tests {
    use std::{fs, io::Write, net::Shutdown};

    use sayw_runtime::options::AppOptions;
    use tempfile::TempDir;

    use super::*;
    use crate::manager::WantedApp;

    fn manager() -> (TempDir, Manager) {
        let folder = tempfile::tempdir().unwrap();
        let manager = Manager::open_in(&folder.path().join("sayw")).unwrap();
        (folder, manager)
    }

    /// Whoever cancels a command while the other device works expects that nothing happens.
    #[test]
    fn nothing_starts_once_the_user_has_gone() {
        let (folder, manager) = manager();
        let site = folder.path().join("site");
        fs::create_dir(&site).unwrap();
        fs::write(site.join("index.html"), "Home").unwrap();
        let app = WantedApp {
            image: "localhost/cancelled".parse().unwrap(),
            port: None,
            keeps: Vec::new(),
            options: AppOptions::default(),
        };
        for what in [What::App(app), What::Site(site)] {
            let (mut user, end) = UnixStream::pair().unwrap();
            // Its end is known before the connection has closed.
            end.shutdown(Shutdown::Write).unwrap();
            let name = "cancelled-by-a-test".parse().unwrap();
            let result = create(&mut user, &manager, name, what, Some(128 << 20));
            let failure = result.unwrap_err();
            assert!(
                matches!(failure, Failure::Refused(ManagerError::Cancelled)),
                "{failure:?}"
            );
            assert!(manager.servers().unwrap().is_empty());
        }
    }

    #[test]
    fn a_user_who_is_still_there_learns_what_happens() {
        let (mut user, mut end) = UnixStream::pair().unwrap();
        tell(&mut user, Step::Downloading).unwrap();
        let reply = message::read(&mut end).unwrap();
        assert!(matches!(reply, Reply::Step(Step::Downloading)), "{reply:?}");
    }

    #[test]
    fn a_website_arrives_in_full_or_not_at_all() {
        let (_folder, manager) = manager();
        let name = "my-site".parse().unwrap();
        for text in ["Home", "Hom", ""] {
            let (mut user, mut end) = UnixStream::pair().unwrap();
            let header = FileHeader {
                path: "index.html".to_owned().try_into().unwrap(),
                bytes: 4,
            };
            message::write(&mut end, &header).unwrap();
            end.write_all(text.as_bytes()).unwrap();
            end.shutdown(Shutdown::Write).unwrap();
            let size = Size { files: 1, bytes: 4 };
            let result = receive(&mut user, &manager, &name, size);
            if text == "Home" {
                let upload = result.unwrap();
                let index = fs::read_to_string(upload.path().join("index.html"));
                assert_eq!(index.unwrap(), "Home");
            } else {
                let failure = result.unwrap_err();
                assert!(matches!(failure, Failure::Gone), "{failure:?}");
            }
        }
    }
}
