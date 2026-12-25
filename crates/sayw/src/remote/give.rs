//! The commands that manage another device.

use std::{
    error::Error,
    io::{self, IsTerminal, Read, Write},
    os::unix::net::UnixStream,
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};

use sayw_net::{
    device::DeviceName,
    link::DeviceStatus,
    message::{self, MessageError},
};
use sayw_runtime::{
    host,
    server::ServerName,
    site::SiteFolder,
    upload::{Contents, SitePath},
};

use super::{Done, FileHeader, Known, Order, Reply, Size, has_news};
use crate::{
    link::Devices,
    manager::{Changes, Step, Wanted, What},
    publish,
    report::size,
    servers::{Answer, Row, Started, ask_to_delete, starting, stopped, table, updating},
    terminal::{printable, say, wait_for},
};

/// How long it may take until this device knows a new server of the other one.
const PATIENCE: Duration = Duration::from_secs(10);

/// How many of the files that stay behind are named.
const NAMED: usize = 5;

/// How much of a file is sent before looking whether the other device still wants it.
const BLOCK_BYTES: u64 = 1 << 20;

/// A device that this one manages.
pub struct Remote {
    devices: Devices,
    name: DeviceName,
}

/// A website that gets new files.
#[derive(Debug, Clone)]
pub struct UpdateOf<'a> {
    /// The server's name.
    pub name: &'a ServerName,
    /// The folder with its new files, on this device.
    pub folder: &'a Path,
}

impl Remote {
    /// Whoever isn't paired is noticed with the first order.
    pub fn new(name: DeviceName) -> Result<Self, Box<dyn Error>> {
        Ok(Self {
            devices: Devices::open()?,
            name,
        })
    }

    /// Asks what the device can host.
    pub fn scan(&self, json: bool) -> Answer {
        match self.order(&Order::Scan { json })? {
            Done::Text(text) => Ok(printable(&text)),
            _ => Err(self.nonsense()),
        }
    }

    /// Lists its servers.
    pub fn list(&self) -> Answer {
        let mut device = self.open(&Order::List)?;
        let mut rows = Vec::new();
        loop {
            match self.hear(&mut device)? {
                Reply::Row(row) => rows.push(row),
                Reply::Done(Done::Ok) => break,
                _ => return Err(self.nonsense()),
            }
        }
        let known = self.status()?;
        let address = |row: &Row| address(known.as_ref()?, &row.name);
        let address = |row: &Row| address(row).unwrap_or_default();
        Ok(table(&rows, address, Some(&self.name)))
    }

    /// Runs a website from a folder on this device, or an app.
    pub fn run(&self, wanted: Wanted) -> Answer {
        let Wanted {
            name,
            what,
            ram_bytes,
        } = wanted;
        let done = match what {
            What::Site(folder) => self.upload(&folder, |size| Order::RunSite {
                name,
                ram_bytes,
                size,
            })?,
            What::App(app) => {
                let starting = starting(&name, Some(&self.name));
                let order = Order::RunApp {
                    name,
                    app,
                    ram_bytes,
                };
                self.order_app(&order, &starting)?
            }
        };
        match done {
            Done::Started(started) => self.started(&started),
            _ => Err(self.nonsense()),
        }
    }

    /// Replaces the files of a website.
    pub fn update(&self, UpdateOf { name, folder }: &UpdateOf) -> Answer {
        let order = |size| Order::Update {
            name: (*name).clone(),
            size,
        };
        self.updated(name, &self.upload(folder, order)?)
    }

    /// Gives an app the newest version of its image, and these changes.
    pub fn update_app(&self, name: &ServerName, changes: Changes) -> Answer {
        let order = Order::UpdateApp {
            name: name.clone(),
            changes,
        };
        let updating = updating(name, Some(&self.name));
        self.updated(name, &self.order_app(&order, &updating)?)
    }

    fn updated(&self, name: &ServerName, done: &Done) -> Answer {
        match done {
            Done::Updated(updated) => {
                updated.text(name, Some(&self.name), |started| self.started(started))
            }
            _ => Err(self.nonsense()),
        }
    }

    /// Starts a stopped server again.
    pub fn start(&self, name: &ServerName, ram_bytes: Option<u64>) -> Answer {
        let name = name.clone();
        match self.order(&Order::Start { name, ram_bytes })? {
            Done::Started(started) => self.started(&started),
            _ => Err(self.nonsense()),
        }
    }

    /// Stops a server and keeps its settings.
    pub fn stop(&self, name: &ServerName) -> Answer {
        match self.order(&Order::Stop { name: name.clone() })? {
            Done::Ok => Ok(stopped(name, Some(&self.name))),
            _ => Err(self.nonsense()),
        }
    }

    /// Stops a server and forgets its settings. If the device holds its files, they are
    /// deleted once the user has agreed.
    pub fn remove(&self, name: &ServerName) -> Answer {
        let remove = |may_delete| {
            let name = name.clone();
            let mut device = self.open(&Order::Remove { name, may_delete })?;
            self.hear(&mut device)
        };
        let mut reply = remove(false)?;
        if let Reply::HoldsFiles(files) = reply {
            wait_for(ask_to_delete(name, files, Some(&self.name)))??;
            reply = remove(true)?;
        }
        match reply {
            Reply::Done(Done::Removed(removed)) => Ok(removed.text(Some(&self.name))),
            _ => Err(self.nonsense()),
        }
    }

    /// Makes a server public, once the user has confirmed it. If this command ends before
    /// that is done, the other device keeps the server private.
    pub fn publish(&self, name: &ServerName) -> Answer {
        let publish = |is_confirmed| {
            let name = name.clone();
            let mut device = self.open(&Order::Publish { name, is_confirmed })?;
            let reply = self.hear(&mut device)?;
            Ok::<_, Box<dyn Error>>((device, reply))
        };
        let (mut device, mut reply) = publish(false)?;
        if let Reply::IsPrivate(exposed) = &reply {
            wait_for(publish::confirm(name, exposed, Some(&self.name)))??;
            (device, reply) = publish(true)?;
        }
        loop {
            match &reply {
                Reply::Step(Step::Downloading) => {
                    say(&format!("Downloading Tailscale to {}.", self.name));
                }
                Reply::Step(Step::Starting) => say(publish::CONNECTING),
                Reply::Task(task) => say(&publish::describe(name, task)),
                Reply::IsPublic(address) => {
                    message::write(&mut device, &Known).map_err(|_| self.cut_off())?;
                    return Ok(publish::published(name, address, Some(&self.name)));
                }
                _ => return Err(self.nonsense()),
            }
            reply = self.hear(&mut device)?;
        }
    }

    /// Makes a server private again.
    pub fn unpublish(&self, name: &ServerName) -> Answer {
        match self.order(&Order::Unpublish { name: name.clone() })? {
            Done::Private { was_public } => {
                Ok(publish::private(name, was_public, || self.who_can_open()))
            }
            _ => Err(self.nonsense()),
        }
    }

    /// Who can open a private server of the device.
    fn who_can_open(&self) -> String {
        format!(
            "Every device that is paired with {} can open it.",
            self.name
        )
    }

    fn started(&self, started: &Started) -> Answer {
        let started_waiting = Instant::now();
        let address = loop {
            let known = self.status()?;
            let address = known.and_then(|known| address(&known, started.name()));
            if address.is_some() || started_waiting.elapsed() > PATIENCE {
                break address;
            }
            thread::sleep(Duration::from_millis(100));
        };
        Ok(match address {
            Some(address) => started.text(&address, || self.who_can_open(), Some(&self.name)),
            None => format!(
                "{} is running on {}, but this device has no address for it. See: sayw devices",
                started.name(),
                self.name
            ),
        })
    }

    /// What this device knows about the other one now.
    fn status(&self) -> Result<Option<DeviceStatus>, Box<dyn Error>> {
        let devices = self.devices.all()?;
        Ok(devices.into_iter().find(|device| device.name == self.name))
    }

    /// Gives an order that needs no files, and waits until it is carried out.
    fn order(&self, order: &Order) -> Result<Done, Box<dyn Error>> {
        let mut device = self.open(order)?;
        self.finish(&mut device, None)
    }

    /// The same for an app, and says something when it is about to start.
    fn order_app(&self, order: &Order, starting: &str) -> Result<Done, Box<dyn Error>> {
        let mut device = self.open(order)?;
        self.finish(&mut device, Some(starting))
    }

    fn open(&self, order: &Order) -> Result<UnixStream, Box<dyn Error>> {
        let mut device = self.devices.manage(&self.name)?;
        // If this fails, the answer may say why.
        message::write(&mut device, order).ok();
        Ok(device)
    }

    /// Sends the files in a folder, and waits until the order is carried out.
    fn upload(
        &self,
        folder: &Path,
        order: impl FnOnce(Size) -> Order,
    ) -> Result<Done, Box<dyn Error>> {
        let folder = SiteFolder::open(folder)?;
        let Contents { files, left_out } = folder.contents()?;
        let total = Size {
            files: files.len().try_into()?,
            bytes: files
                .iter()
                .fold(0, |sum, (_, bytes)| bytes.saturating_add(sum)),
        };
        let mut device = self.open(&order(total))?;
        match self.hear(&mut device)? {
            Reply::SendFiles => {}
            _ => return Err(self.nonsense()),
        }
        let noun = if total.files == 1 { "file" } else { "files" };
        say(&format!(
            "Uploading {} {noun} ({}) to {}.{}",
            total.files,
            size(total.bytes),
            self.name,
            not_sent(&left_out)
        ));
        if let Err(problem) = send(&mut device, &folder, &files, total) {
            // The other device may have said what is wrong, and then hung up.
            return match problem.downcast::<io::Error>() {
                Ok(_) => self.finish(&mut device, None),
                Err(problem) => Err(problem),
            };
        }
        self.finish(&mut device, None)
    }

    /// Waits until an order is carried out. Says `starting` when the server is about to start.
    fn finish(
        &self,
        device: &mut UnixStream,
        starting: Option<&str>,
    ) -> Result<Done, Box<dyn Error>> {
        loop {
            match self.hear(device)? {
                Reply::Step(Step::Downloading) => {
                    say(&format!("Downloading the image to {}.", self.name));
                }
                Reply::Step(Step::Starting) => starting.into_iter().for_each(say),
                Reply::Done(done) => return Ok(done),
                _ => return Err(self.nonsense()),
            }
        }
    }

    /// What the device says next. A problem that it reports is an error here.
    fn hear(&self, device: &mut UnixStream) -> Result<Reply, Box<dyn Error>> {
        match message::read(device) {
            Ok(Reply::Problem { text, hint }) => {
                let hint = hint.map(|hint| format!(". {}", hint.text(Some(&self.name))));
                let (text, hint) = (printable(&text), hint.unwrap_or_default());
                Err(format!("{} says: {text}{hint}", self.name).into())
            }
            Ok(reply) => Ok(reply),
            Err(MessageError::NotUnderstood(_)) => Err(self.nonsense()),
            Err(_) => Err(self.cut_off()),
        }
    }

    fn cut_off(&self) -> Box<dyn Error> {
        format!(
            "the connection to {} ended too early. See what it has done with: sayw list --on {}",
            self.name, self.name
        )
        .into()
    }

    fn nonsense(&self) -> Box<dyn Error> {
        format!(
            "{} gave an answer that this version of sayw doesn't understand. Update it on both \
             devices",
            self.name
        )
        .into()
    }
}

/// Where this device opens a server of another one.
fn address(device: &DeviceStatus, server: &ServerName) -> Option<String> {
    let server = device.servers.iter().find(|known| known.name == *server)?;
    let port = server.port.filter(|_| server.is_running)?;
    Some(device.name.address(&server.name, port))
}

/// Says what stays on this device, so that nobody looks for it.
fn not_sent(left_out: &[PathBuf]) -> String {
    if left_out.is_empty() {
        return String::new();
    }
    let shown = left_out.iter().take(NAMED);
    let shown = shown.map(|path| host::plain(&path.to_string_lossy()));
    let more = left_out.len().saturating_sub(NAMED);
    let more = (more > 0).then(|| format!("{more} more"));
    format!(
        "\nNot uploaded, because visitors never see it: {}",
        shown.chain(more).collect::<Vec<_>>().join(", ")
    )
}

/// Sends the files. Stops early if the other device has something to say, because then it
/// doesn't want them any more.
fn send(
    device: &mut UnixStream,
    folder: &SiteFolder,
    files: &[(SitePath, u64)],
    total: Size,
) -> Result<(), Box<dyn Error>> {
    let mut progress = Progress::new(total.bytes);
    for (path, bytes) in files {
        let changed = || {
            format!(
                "{} has changed while it was being sent. Try again",
                path.as_str()
            )
        };
        let mut file = folder.open_file(path).map_err(|_| changed())?;
        let header = FileHeader {
            path: path.clone(),
            bytes: *bytes,
        };
        if has_news(device) {
            return Ok(());
        }
        message::write(device, &header).map_err(|error| match error {
            MessageError::Connection(error) => Box::<dyn Error>::from(error),
            error => error.into(),
        })?;
        let mut left = *bytes;
        while left > 0 {
            if has_news(device) {
                return Ok(());
            }
            let sent = io::copy(&mut (&mut file).take(left.min(BLOCK_BYTES)), device)?;
            if sent == 0 {
                return Err(changed().into());
            }
            left = left.saturating_sub(sent);
            progress.add(sent);
        }
    }
    Ok(())
}

/// Shows how much is sent, if this is a terminal. The line is gone at the end.
struct Progress {
    total: u64,
    sent: u64,
    is_seen: bool,
    shown: Option<u128>,
}

impl Progress {
    fn new(total: u64) -> Self {
        Self {
            total,
            sent: 0,
            is_seen: io::stdout().is_terminal(),
            shown: None,
        }
    }

    fn add(&mut self, bytes: u64) {
        self.sent = self.sent.saturating_add(bytes);
        let percent = percent(self.sent, self.total);
        if self.is_seen && self.shown.replace(percent) != Some(percent) {
            Self::show(&format!("{percent:3}%"));
        }
    }

    fn show(text: &str) {
        let mut terminal = io::stdout();
        write!(terminal, "\r{text}").ok();
        terminal.flush().ok();
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if self.shown.is_some() {
            Self::show("    \r");
        }
    }
}

fn percent(sent: u64, total: u64) -> u128 {
    let percent = u128::from(sent).saturating_mul(100);
    percent.checked_div(total.into()).unwrap_or(100).min(100)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    /// Sends files with these sizes from a website that has changed since it was listed.
    /// Returns what has arrived too.
    fn sent(files: &[(&str, u64)], answer: &[u8]) -> (Result<(), String>, Vec<u8>) {
        let site = tempfile::tempdir().unwrap();
        fs::write(site.path().join("index.html"), "Home").unwrap();
        let folder = SiteFolder::open(site.path()).unwrap();
        let files = files.iter().map(|(path, bytes)| {
            let path = (*path).to_owned().try_into().unwrap();
            (path, *bytes)
        });
        let total = Size { files: 0, bytes: 0 };
        let (mut device, mut end) = UnixStream::pair().unwrap();
        end.write_all(answer).unwrap();
        let result = send(&mut device, &folder, &files.collect::<Vec<_>>(), total);
        device.read_exact(&mut vec![0; answer.len()]).unwrap();
        drop(device);
        let mut arrived = Vec::new();
        end.read_to_end(&mut arrived).unwrap();
        (result.map_err(|error| error.to_string()), arrived)
    }

    #[test]
    fn a_file_that_changes_while_it_is_sent_stops_the_upload() {
        let (result, arrived) = sent(&[("index.html", 4)], b"");
        assert_eq!(result, Ok(()));
        assert!(arrived.ends_with(b"Home"));
        // More of it is no harm, because it doesn't arrive.
        let (result, arrived) = sent(&[("index.html", 3)], b"");
        assert_eq!(result, Ok(()));
        assert!(arrived.ends_with(b"Hom"));
        for (file, bytes) in [("index.html", 5), ("gone.html", 4)] {
            let (result, _) = sent(&[(file, bytes)], b"");
            let error = result.unwrap_err();
            assert!(error.contains("changed while it was being sent"), "{error}");
        }
    }

    #[test]
    fn nothing_more_is_sent_once_the_other_device_has_answered() {
        let (result, arrived) = sent(&[("index.html", 4)], b"no");
        assert_eq!((result, arrived), (Ok(()), Vec::new()));
    }

    #[test]
    fn only_a_few_of_the_files_that_stay_behind_are_named() {
        let paths = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(not_sent(&[]), "");
        let start = "\nNot uploaded, because visitors never see it: ";
        let five = [".env", ".git", "a\n\u{1b}[31mb", "x.key", "y.key"];
        let text = not_sent(&paths(&five));
        let names = text.strip_prefix(start).unwrap();
        assert!(!names.contains(char::is_control), "{names:?}");
        assert!(
            names.starts_with(".env, .git, a") && names.ends_with("b, x.key, y.key"),
            "{names:?}"
        );
        let seven = [&five[..], &["z1.key", "z2.key"]].concat();
        assert_eq!(not_sent(&paths(&seven)), format!("{text}, 2 more"));
    }

    #[test]
    fn progress_goes_up_to_the_end_and_no_further() {
        for (sent, total, expected) in [
            (0, 200, 0),
            (1, 200, 0),
            (199, 200, 99),
            (200, 200, 100),
            (300, 200, 100),
            (0, 0, 100),
            (u64::MAX / 2, u64::MAX, 49),
        ] {
            assert_eq!(percent(sent, total), expected, "{sent} of {total}");
        }
    }
}
