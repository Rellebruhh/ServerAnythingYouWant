//! Turns a small board into a home server, over a cable or the way its user signs in there.
//! The board may be new, and needs no screen and no keyboard.

mod board;
mod helper;
mod usb;
mod wifi;

use std::{
    error::Error,
    fs::File,
    path::{Path, PathBuf},
};

use sayw_net::device::DeviceName;
use serde_json::Value;

pub use self::board::Place;
use self::{
    board::{Admin, Board, Input, Said},
    wifi::Network,
};
use crate::{
    devices, ram,
    remote::Remote,
    servers::Answer,
    terminal::{line, printable, say, secret, wait_for},
};

/// What runs on the board. Only the last three change anything there.
const LOOK: &str = include_str!("look.sh");
const NETWORKS: &str = include_str!("networks.sh");
const RECEIVE: &str = include_str!("receive.sh");
const CONNECT: &str = include_str!("connect.sh");
const INSTALL: &str = include_str!("install.sh");
const MEET: &str = include_str!("meet.sh");

/// What the user wants to set up.
pub struct Wanted {
    /// Where the board is, or `None` if it is connected over USB.
    pub place: Option<Place>,
    /// The package to install on it.
    pub package: Option<PathBuf>,
    /// Where Linux lists what is connected over USB.
    pub usb: PathBuf,
}

/// Sets up a board. Does only what is still missing, so it can be repeated at any time.
pub fn run(wanted: Wanted) -> Answer {
    let board = match wanted.place {
        Some(place) => Board::over_ssh(place)?,
        None => Board::on_usb(&wanted.usb)?,
    };
    if matches!(board, Board::Usb { .. }) {
        say("Found an Arduino UNO Q on USB.");
    }
    let facts = Facts::read(&expect(board.run(LOOK, &[], Input::Nothing)?)?);
    facts.check()?;
    let package = match &wanted.package {
        Some(file) => Some(Package::send(&board, file, &facts)?),
        None if facts.version.is_some() => None,
        None => {
            return Err(format!(
                "sayw isn't on the board yet. Say which package to install there: \
                 sayw setup --package sayw_{}_{}.deb",
                env!("CARGO_PKG_VERSION"),
                facts.architecture
            )
            .into());
        }
    };
    let package = package.filter(|package| facts.version.as_ref() != Some(&package.version));
    if package.is_some() || !facts.lingers || !facts.is_online {
        let admin = become_admin(&board, &facts)?;
        if !facts.is_online {
            go_online(&board, &admin)?;
        }
        install(&board, &admin, &facts.user, package.as_ref())?;
    }
    drop(package);

    let (name, is_connected) = devices::introduce(|introduction| {
        let said = board.run(MEET, &[], Input::Text(introduction))?;
        expect(said)
    })?;
    if !is_connected {
        return Ok(format!(
            "{name} is set up and paired, but this device can't reach it yet. Check that both \
             are on the same network, and then look at: sayw devices"
        ));
    }
    farewell(&name, &Remote::new(name.clone())?.scan(true)?)
}

/// What the user can do now. `scan` is what the board says about itself, as JSON.
fn farewell(name: &DeviceName, scan: &str) -> Answer {
    let scan: Value = serde_json::from_str(scan)?;
    let most = scan
        .pointer("/ram_budget/max_bytes")
        .and_then(Value::as_u64);
    let problem = scan.get("problem").and_then(Value::as_str);
    Ok(match (most, problem) {
        (Some(most), None) => format!(
            "\n{name} is ready. It can give a server up to {} of RAM.\n\n\
             Run a website there with: sayw run my-site FOLDER --on {name}",
            ram::at_most(most)
        ),
        (_, problem) => format!(
            "\n{name} is set up and paired, but it can't run servers yet.\n\n{}",
            printable(problem.unwrap_or_default())
        ),
    })
}

/// What a script said, or why it failed.
fn expect(said: Said) -> Result<String, Box<dyn Error>> {
    if said.succeeded {
        Ok(said.output)
    } else {
        Err(format!("the board says: {}", last_words(&said)).into())
    }
}

/// The end of what a script said. That is where the reason is, if it has failed.
fn last_words(said: &Said) -> String {
    let lines: Vec<&str> = said
        .errors
        .lines()
        .filter(|line| !line.trim().is_empty())
        .collect();
    let start = lines.len().saturating_sub(4);
    let end = lines.get(start..).unwrap_or_default();
    if end.is_empty() {
        "nothing, but it didn't work".to_owned()
    } else {
        end.join("\n")
    }
}

/// The value in a line such as `name=value`.
fn value<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let value = |line: &'a str| line.strip_prefix(name)?.strip_prefix('=');
    text.lines().find_map(value).map(str::trim)
}

/// What a board is like before anything is changed.
#[derive(Debug, PartialEq, Eq)]
struct Facts {
    user: String,
    architecture: String,
    /// The version of this program that it has.
    version: Option<String>,
    proof: Proof,
    /// Whether servers run while nobody is signed in.
    lingers: bool,
    is_online: bool,
}

/// What the user needs to become the administrator of a board.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Proof {
    Nothing,
    Password,
    /// There is none yet, or it has to be changed first.
    NewPassword,
}

impl Facts {
    fn read(text: &str) -> Self {
        let fact = |name| value(text, name).unwrap_or_default();
        let mut password = fact("password").split(' ').skip(1);
        let has_none = password.next() == Some("NP");
        // It counts as changed on the first day of all when it has to be changed.
        let has_expired = password.next() == Some("1970-01-01");
        let proof = if fact("sudo") == "free" {
            Proof::Nothing
        } else if has_none || has_expired {
            Proof::NewPassword
        } else {
            Proof::Password
        };
        Self {
            user: fact("user").to_owned(),
            architecture: fact("architecture").to_owned(),
            version: fact("sayw").strip_prefix("installed ").map(str::to_owned),
            proof,
            lingers: fact("lingers") == "yes",
            is_online: !fact("route").is_empty() || !fact("route6").is_empty(),
        }
    }

    fn check(&self) -> Result<(), Box<dyn Error>> {
        if self.architecture.is_empty() {
            Err("the board needs Debian, Raspberry Pi OS or Ubuntu".into())
        } else if self.user == "root" {
            Err(
                "sign in to the board with a normal account. Servers never run as its \
                 administrator"
                    .into(),
            )
        } else {
            Ok(())
        }
    }
}

/// A package that has been sent to the board. It is deleted there afterwards.
struct Package<'a> {
    board: &'a Board,
    folder: String,
    version: String,
}

impl<'a> Package<'a> {
    fn send(board: &'a Board, file: &Path, facts: &Facts) -> Result<Self, Box<dyn Error>> {
        let name = file.display();
        let failed = |error| format!("couldn't read {name}: {error}");
        let opened = File::open(file).map_err(failed)?;
        let size = opened.metadata().map_err(failed)?.len().to_string();
        let said = board.run(RECEIVE, &[], Input::File(opened))?;
        let about = |name| value(&said.output, name);
        if about("Package") != Some("sayw") {
            return Err(format!("{name} isn't a package of this program").into());
        }
        let package = Self {
            board,
            folder: about("folder").unwrap_or_default().to_owned(),
            version: about("Version").unwrap_or_default().to_owned(),
        };
        let architecture = about("Architecture").unwrap_or_default();
        if about("size") != Some(&size) {
            Err("the package didn't arrive in full. Try again".into())
        } else if architecture != facts.architecture {
            Err(format!(
                "{name} is for {architecture}, but the board needs {}",
                facts.architecture
            )
            .into())
        } else {
            Ok(package)
        }
    }
}

impl Drop for Package<'_> {
    fn drop(&mut self) {
        let remove = r#"rm -r "$1""#;
        self.board.run(remove, &[&self.folder], Input::Nothing).ok();
    }
}

fn install(
    board: &Board,
    admin: &Admin,
    user: &str,
    package: Option<&Package>,
) -> Result<(), Box<dyn Error>> {
    let mut path = String::new();
    if let Some(Package {
        folder, version, ..
    }) = package
    {
        path = format!("{folder}/sayw.deb");
        say(&format!(
            "Installing sayw {version} on the board. This can take a few minutes."
        ));
    }
    expect(board.run_as(admin, INSTALL, &[user, &path], "")?).map(drop)
}

/// Finds out how to become the administrator of the board, and asks the user if necessary.
fn become_admin(board: &Board, facts: &Facts) -> Result<Admin, Box<dyn Error>> {
    let user = &facts.user;
    match facts.proof {
        Proof::Nothing => return Ok(Admin::Free),
        Proof::NewPassword => {
            let password = choose_password(user)?;
            // This is how Arduino's own program does it.
            let set = "exec sudo -n arduino-passwd";
            expect(board.run(set, &[], Input::Text(&format!("{password}\n")))?)?;
            return Ok(Admin::Password(password));
        }
        Proof::Password => {}
    }
    for _ in 0..3 {
        let password = secret(&format!("Password of {user} on the board:"))?;
        if password.is_empty() {
            break;
        }
        let admin = Admin::Password(password);
        if board.run_as(&admin, "true", &[], "")?.succeeded {
            return Ok(admin);
        }
        say("That isn't the password.");
    }
    Err("this needs the password of the board, because it changes its system".into())
}

/// Lets the user choose the first password of an account.
fn choose_password(user: &str) -> Result<String, Box<dyn Error>> {
    say(&format!(
        "The account {user} on the board has no password yet. Choose one, and keep it for \
         later changes to the board."
    ));
    loop {
        let password = secret("New password:")?;
        if password.is_empty() {
            return Err("the board needs a password first".into());
        }
        if let Some(problem) = problem_with(&password) {
            say(problem);
        } else if secret("Repeat it:")? == password {
            return Ok(password);
        } else {
            say("The two differ.");
        }
    }
}

/// Why what the user has chosen can't be the new password.
fn problem_with(chosen: &str) -> Option<&'static str> {
    if chosen.chars().count() < 8 {
        Some("Use at least 8 characters.")
    } else if chosen.contains('\\') || chosen.trim() != chosen {
        // The board's own program would change these without a word.
        Some("Use no backslash, and no space at the beginning or the end.")
    } else {
        None
    }
}

const OFFLINE: &str = "the board isn't connected to a network";

/// Connects the board to a wireless network that the user chooses.
fn go_online(board: &Board, admin: &Admin) -> Result<(), Box<dyn Error>> {
    loop {
        let said = board.run_as(admin, NETWORKS, &[], "")?;
        if !said.succeeded {
            let reason = last_words(&said);
            return Err(format!("{OFFLINE}, and can't look for one: {reason}").into());
        }
        let Some(network) = choose(&wifi::networks(&said.output))? else {
            continue;
        };
        let name = &network.name;
        let mut password = String::new();
        if network.protection.is_some() {
            password = secret(&format!("Password of {name}:"))?;
        }
        say(&format!("Connecting the board to {name}."));
        let args = [name, network.protection.unwrap_or_default()];
        let connected = board.run_as(admin, CONNECT, &args, &format!("{password}\n"))?;
        if connected.succeeded {
            say("It is connected.");
            return Ok(());
        }
        say(&format!(
            "The board couldn't connect to {name}. Is the password right?\n"
        ));
    }
}

/// Lets the user choose one of these networks, or `None` to search again.
fn choose(networks: &[Network]) -> Result<Option<Network>, Box<dyn Error>> {
    say("The board isn't connected to a network. These are nearby:\n");
    for (number, network) in (1_usize..).zip(networks) {
        let note = match network.protection {
            Some(_) => "",
            None => " (no password)",
        };
        say(&format!("  {number}  {}{note}", network.name));
    }
    loop {
        say("\nType the number of yours, or press Enter to search again:");
        let typed = wait_for(line())?;
        if typed.is_empty() {
            // Nobody is there to choose one.
            return Err(OFFLINE.into());
        }
        let typed = typed.trim();
        if typed.is_empty() {
            return Ok(None);
        }
        let number = typed.parse::<usize>().ok();
        let index = number.and_then(|number| number.checked_sub(1));
        if let Some(network) = index.and_then(|index| networks.get(index)) {
            return Ok(Some(network.clone()));
        }
        say("There is no such number.");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_board_says_what_is_missing() {
        let unused = "\
Welcome!
user=arduino
architecture=arm64
password=arduino NP 1970-01-01 0 99999 7 -1
sudo=
sayw=
lingers=
route=
route6=
";
        let mut facts = Facts {
            user: "arduino".to_owned(),
            architecture: "arm64".to_owned(),
            version: None,
            proof: Proof::NewPassword,
            lingers: false,
            is_online: false,
        };
        assert_eq!(Facts::read(unused), facts);
        let expired = unused.replace("NP", "P");
        assert_eq!(Facts::read(&expired), facts);

        let used = "\
user=arduino
architecture=arm64
password=arduino P 2026-12-01 0 99999 7 -1
sudo=free
sayw=installed 0.1.0
lingers=yes
route=
route6=default via fe80::1 dev wlan0
";
        facts.version = Some("0.1.0".to_owned());
        facts.proof = Proof::Nothing;
        facts.lingers = true;
        facts.is_online = true;
        assert_eq!(Facts::read(used), facts);
        facts.proof = Proof::Password;
        assert_eq!(Facts::read(&used.replace("free", "")), facts);
        // Debian remembers the version of a package that was removed.
        let removed = used.replace("installed", "config-files");
        assert_eq!(Facts::read(&removed).version, None);
    }

    #[test]
    fn only_a_normal_account_on_a_known_system_will_do() {
        let check = |text: &str| Facts::read(text).check().map_err(|error| error.to_string());
        assert_eq!(check("user=pi\narchitecture=arm64\n"), Ok(()));
        let error = check("user=pi\narchitecture=\n").unwrap_err();
        assert!(error.contains("needs Debian"), "{error}");
        let error = check("user=root\narchitecture=arm64\n").unwrap_err();
        assert!(error.contains("a normal account"), "{error}");
    }

    #[test]
    fn a_new_password_is_long_enough_and_stays_what_it_is() {
        for fine in [
            "12345678",
            "a b c d e",
            "p:a$s\"w'ord",
            "p\u{e4}ssw\u{f6}rt",
        ] {
            assert_eq!(problem_with(fine), None, "{fine}");
        }
        for odd in ["1234567", "back\\slash", " 12345678", "12345678 "] {
            assert!(problem_with(odd).is_some(), "{odd}");
        }
    }

    #[test]
    fn in_the_end_it_says_what_the_board_can_do() {
        let board: DeviceName = "uno-q".parse().unwrap();
        let scan =
            r#"{"can_host": true, "problem": null, "ram_budget": {"max_bytes": 1181116006}}"#;
        let text = farewell(&board, scan).unwrap();
        let expected = "
uno-q is ready. It can give a server up to 1.1 GB of RAM.

Run a website there with: sayw run my-site FOLDER --on uno-q";
        assert_eq!(text, expected);

        let scan =
            r#"{"can_host": false, "problem": "RAM limits were turned off.", "ram_budget": null}"#;
        let text = farewell(&board, scan).unwrap();
        let expected = "
uno-q is set up and paired, but it can't run servers yet.

RAM limits were turned off.";
        assert_eq!(text, expected);
        assert!(farewell(&board, "hello").is_err());
    }

    #[test]
    fn a_problem_shows_the_end_of_what_the_board_says() {
        let said = |errors: &str| Said {
            succeeded: false,
            output: String::new(),
            errors: errors.to_owned(),
        };
        let long = "1\n2\n3\n\n4\n5\n6\n";
        assert_eq!(last_words(&said(long)), "3\n4\n5\n6");
        assert!(last_words(&said("")).contains("nothing"));
    }
}
