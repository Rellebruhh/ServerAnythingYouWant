//! Runs commands on a board that is connected over USB, or that the user can sign in to.

use std::{
    env, fmt,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    process::{self, Command, Output, Stdio},
    str::FromStr,
    thread,
    time::{Duration, Instant},
};

use sayw_core::files;

use super::{helper::Helper, usb};
use crate::terminal::printable;

/// How long a board may take to let anyone in after it was plugged in. It has to start.
const PATIENCE: Duration = Duration::from_mins(1);

/// What a board says last, followed by how a command has ended. Without that, the connection
/// has failed and not the command.
const ENDED: &str = "sayw-ended=";

/// Where the user signs in to a board, in the way that `ssh` understands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place(String);

/// It can't be where a board is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPlace;

impl FromStr for Place {
    type Err = InvalidPlace;

    fn from_str(text: &str) -> Result<Self, InvalidPlace> {
        // Programs take whatever starts with a dash for an option.
        let is_odd = |c: char| c.is_whitespace() || c.is_control();
        if text.is_empty() || text.starts_with('-') || text.contains(is_odd) {
            Err(InvalidPlace)
        } else {
            Ok(Self(text.to_owned()))
        }
    }
}

impl fmt::Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for InvalidPlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("say how you sign in to the board, such as pi@raspberrypi.local")
    }
}

impl std::error::Error for InvalidPlace {}

/// Why the board can't be reached.
#[derive(Debug)]
pub enum Unreachable {
    /// None is connected over USB.
    NotFound,
    /// It isn't clear which one is meant.
    Several,
    /// Linux keeps this account away from it.
    NotAllowed,
    /// This program and the package that it comes with are missing on this device.
    NoTool(&'static str, &'static str),
    /// It is connected, but doesn't let anyone in. This was said about it.
    Silent(String),
    /// The connection doesn't work. This was said about it.
    Cut(String),
    /// This device doesn't work as it should.
    System(io::Error),
}

impl fmt::Display for Unreachable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => f.write_str(
                "no Arduino UNO Q is connected over USB. Use a cable that also carries data, and \
                 try again a minute after you have plugged it in. For any other board, say how \
                 you sign in to it: sayw setup pi@raspberrypi.local",
            ),
            Self::Several => f.write_str(
                "several boards are connected over USB. Unplug all but the one to set up",
            ),
            Self::NotAllowed => f.write_str(
                "this account isn't allowed to use the board over USB. The package of sayw \
                 changes that. Install it if you haven't yet, then unplug the board and plug it \
                 in again",
            ),
            Self::NoTool(tool, package) => write!(
                f,
                "this needs the program {tool}. Install it with: sudo apt install {package}"
            ),
            Self::Silent(reason) => write!(
                f,
                "the board doesn't answer: {reason}. If another program uses it, such as Arduino \
                 App Lab, close that first. Then unplug the board and plug it in again"
            ),
            Self::Cut(reason) if reason.is_empty() => {
                f.write_str("the connection to the board has ended. Try again")
            }
            Self::Cut(reason) => write!(f, "the connection to the board doesn't work: {reason}"),
            Self::System(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for Unreachable {}

/// What a command on the board reads. Nobody else can see it there.
pub enum Input<'a> {
    Nothing,
    Text(&'a str),
    File(File),
}

/// How a command on the board went. The terminal can show what it said.
pub struct Said {
    pub succeeded: bool,
    pub output: String,
    pub errors: String,
}

/// How to become the administrator of the board.
pub enum Admin {
    /// Nobody has to prove anything.
    Free,
    /// With this password.
    Password(String),
}

/// A board, and the way to it.
pub enum Board {
    /// Boards by Arduino let Android's tool in over a cable.
    Usb {
        serial: String,
        helper: Helper,
        _folder: Folder,
    },
    /// The way in which the user signs in.
    Ssh { place: Place, folder: Folder },
}

/// A folder that only this user can open. It is deleted after the setup.
pub struct Folder(PathBuf);

impl Folder {
    fn new() -> io::Result<Self> {
        const NAME: &str = "sayw-setup-";
        let place = env::var_os("XDG_RUNTIME_DIR").map_or_else(env::temp_dir, PathBuf::from);
        for found in fs::read_dir(&place)?.flatten() {
            let name = found.file_name();
            let id = name.to_str().and_then(|name| name.strip_prefix(NAME));
            // An earlier setup was interrupted, and couldn't tidy up.
            if id.is_some_and(|id| !Path::new("/proc").join(id).exists()) {
                fs::remove_dir_all(found.path()).ok();
            }
        }
        let folder = place.join(format!("{NAME}{}", process::id()));
        files::private_folder(&folder)?;
        Ok(Self(folder))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

impl Board {
    /// Finds the only board on USB. `devices` is where Linux lists what is connected.
    pub fn on_usb(devices: &Path) -> Result<Self, Unreachable> {
        let mut found = usb::boards(devices).map_err(Unreachable::System)?;
        let serial = found.pop().ok_or(Unreachable::NotFound)?;
        if !found.is_empty() {
            return Err(Unreachable::Several);
        }
        let folder = Folder::new().map_err(Unreachable::System)?;
        let board = Self::Usb {
            serial,
            helper: Helper::new(&folder.0).map_err(missing("adb", "adb"))?,
            _folder: folder,
        };
        let started = Instant::now();
        loop {
            let asked = done(board.tool().arg("get-state"), "adb", "adb")?;
            let state = text(&asked.stdout);
            if state.trim() == "device" {
                return Ok(board);
            }
            if state.starts_with("no permissions") {
                return Err(Unreachable::NotAllowed);
            }
            if started.elapsed() > PATIENCE {
                let reason = state + &text(&asked.stderr);
                return Err(Unreachable::Silent(reason.trim().to_owned()));
            }
            thread::sleep(Duration::from_secs(1));
        }
    }

    /// Signs in over the network. `ssh` may ask the user something first.
    pub fn over_ssh(place: Place) -> Result<Self, Unreachable> {
        let target = place.0.clone();
        let folder = Folder::new().map_err(Unreachable::System)?;
        let board = Self::Ssh { place, folder };
        let mut sign_in = board.tool();
        // It stays connected in the background, and ends soon after nobody uses it any more.
        sign_in.args(["-N", "-M", "-o", "ControlPersist=60"]);
        sign_in.args(["-o", "ServerAliveInterval=10", "-o", "ConnectTimeout=20"]);
        let signed_in = sign_in.args(["--", &target]).status();
        if signed_in
            .map_err(missing("ssh", "openssh-client"))?
            .success()
        {
            Ok(board)
        } else {
            // It has already told the user why.
            Err(Unreachable::Cut("ssh couldn't sign in".to_owned()))
        }
    }

    /// The program that leads to the board, before it is told what to do there.
    fn tool(&self) -> Command {
        match self {
            Self::Usb { serial, helper, .. } => {
                let mut adb = helper.tool();
                adb.args(["-s", serial]);
                adb
            }
            Self::Ssh { folder, .. } => {
                let mut ssh = Command::new("ssh");
                ssh.arg("-S").arg(folder.0.join("ssh"));
                ssh
            }
        }
    }

    /// Runs a script there as the board's own user.
    pub fn run(&self, script: &str, args: &[&str], input: Input) -> Result<Said, Unreachable> {
        self.start(&[&["sh", "-c", script, "sh"], args].concat(), input)
    }

    /// Runs a script there as the administrator.
    pub fn run_as(
        &self,
        admin: &Admin,
        script: &str,
        args: &[&str],
        input: &str,
    ) -> Result<Said, Unreachable> {
        let script = [&["--", "sh", "-c", script, "sh"], args].concat();
        match admin {
            Admin::Free => self.start(&[&["sudo", "-n"], &script[..]].concat(), Input::Text(input)),
            // It asks even if it knows the password, so that it never leaves it to the script.
            Admin::Password(password) => self.start(
                &[&["sudo", "-k", "-S", "-p", ""], &script[..]].concat(),
                Input::Text(&format!("{password}\n{input}")),
            ),
        }
    }

    fn start(&self, words: &[&str], input: Input) -> Result<Said, Unreachable> {
        let line = one_line(words);
        let mut command = self.tool();
        let (tool, package) = match self {
            Self::Usb { .. } => {
                command.args(["shell", "-T", &line]);
                ("adb", "adb")
            }
            Self::Ssh { place, .. } => {
                command.args(["-T", "-o", "BatchMode=yes", "--", &place.0, &line]);
                ("ssh", "openssh-client")
            }
        };
        let output = match input {
            Input::Nothing => done(command.stdin(Stdio::null()), tool, package)?,
            Input::File(file) => done(command.stdin(file), tool, package)?,
            Input::Text(text) => {
                let command = command.stdin(Stdio::piped());
                let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
                let mut running = command.spawn().map_err(missing(tool, package))?;
                if let Some(mut stdin) = running.stdin.take() {
                    // If it has ended already, what it says is more useful.
                    stdin.write_all(text.as_bytes()).ok();
                }
                running.wait_with_output().map_err(Unreachable::System)?
            }
        };
        let (said, errors) = (text(&output.stdout), text(&output.stderr));
        match said.rsplit_once(ENDED) {
            Some((said, code)) => Ok(Said {
                succeeded: code.trim() == "0",
                output: said.to_owned(),
                errors,
            }),
            None => Err(Unreachable::Cut(errors.trim().to_owned())),
        }
    }
}

impl Drop for Board {
    fn drop(&mut self) {
        if let Self::Ssh { place, .. } = &*self {
            let mut leave = self.tool();
            leave.args(["-O", "exit", "--", &place.0]).output().ok();
        }
    }
}

/// Runs a command until it ends, and returns what it said.
fn done(
    command: &mut Command,
    tool: &'static str,
    package: &'static str,
) -> Result<Output, Unreachable> {
    command.output().map_err(missing(tool, package))
}

fn missing(tool: &'static str, package: &'static str) -> impl FnOnce(io::Error) -> Unreachable {
    move |error| match error.kind() {
        io::ErrorKind::NotFound => Unreachable::NoTool(tool, package),
        _ => Unreachable::System(error),
    }
}

/// What a program or the board has said, without anything that a terminal acts on.
fn text(bytes: &[u8]) -> String {
    printable(&String::from_utf8_lossy(bytes))
}

/// Turns the words of a command into one line for the board's shell, whichever that is. At
/// the end, the line says how the command went.
fn one_line(words: &[&str]) -> String {
    let and_say = format!(r#""$@"; printf '\n{ENDED}%s\n' "$?""#);
    let mut line = format!("exec sh -c {} sh", quoted(&and_say));
    for word in words {
        line.push(' ');
        line.push_str(&quoted(word));
    }
    line
}

/// Keeps a shell from seeing anything special in a word.
fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_can_not_be_an_option_is_a_place() {
        for place in ["pi@raspberrypi.local", "board", "ssh://me@10.0.0.5:2222"] {
            assert_eq!(place.parse::<Place>().unwrap().to_string(), place);
        }
        for odd in ["", "-oProxyCommand=x", "a b", "a\n", "a\u{1b}[2J"] {
            assert_eq!(odd.parse::<Place>(), Err(InvalidPlace), "{odd:?}");
        }
    }

    /// What a network calls itself ends up in such a line, for example.
    #[test]
    fn a_shell_takes_every_word_as_it_is() {
        let words = [
            "it's",
            "$HOME `id` $(id)",
            "",
            "a\nb\\",
            "*",
            "\"",
            "caf\u{e9}",
        ];
        let line = one_line(&[&["printf", "[%s]"], &words[..]].concat());
        for shell in ["sh", "bash"] {
            let output = Command::new(shell).args(["-c", &line]).output().unwrap();
            let said = text(&output.stdout);
            let expected = format!("[{}]\n{ENDED}0\n", words.join("]["));
            assert_eq!(said, expected, "{shell}");
        }
        let line = one_line(&["false"]);
        let output = Command::new("sh").args(["-c", &line]).output().unwrap();
        assert_eq!(text(&output.stdout), format!("\n{ENDED}1\n"));
    }
}
