//! The commands that make a server public, and private again.

use std::{io, time::Duration};

use sayw_runtime::{
    container::Progress,
    public_link,
    server::{PublicAddress, Server, ServerName, Workload},
    tailscale::Task,
};
use serde::{Deserialize, Serialize};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::sleep,
};

use crate::{
    known_apps::{self, Strangers},
    manager::{Manager, fetch_tailscale},
    ram::at_most,
    servers::{Answer, Place, option, there, who_can_open, with_hint},
    terminal::{line, printable, say, wait_for},
};

/// How long the user may take to sign in.
const PATIENCE: Duration = Duration::from_mins(15);

/// What to say before the user has something to do.
pub const CONNECTING: &str = "Connecting to Tailscale. Press Ctrl+C to cancel.";

/// What everyone could open if a server were public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Exposed {
    /// The files in this folder.
    Folder(String),
    /// The files that another device has sent.
    Upload,
    /// An app, and what strangers can do with it.
    App(Strangers),
}

impl Exposed {
    /// Looks at a server of this device.
    pub fn new(manager: &Manager, server: &Server) -> Self {
        match &server.workload {
            Workload::Site { .. } if manager.files(server).is_some() => Self::Upload,
            Workload::Site { folder } => Self::Folder(folder.display().to_string()),
            Workload::App { image, options, .. } => Self::App(Strangers::new(image, options)),
        }
    }
}

/// Makes a server public, once the user has confirmed it.
pub fn publish(name: &ServerName) -> Answer {
    let manager = Manager::open()?;
    let wanted = manager.check_public(name).map_err(with_hint)?;
    wait_for(async {
        if !wanted.server.is_public() {
            confirm(name, &Exposed::new(&manager, &wanted.server), None).await?;
        }
        let image_id = fetch_tailscale(Progress::Shown)?;
        // From here on, a user who gives up gets a private server.
        let gives_up = gives_up()?;
        say(CONNECTING);
        let on_task = |task| say(&describe(name, &task));
        let address = manager.publish(&wanted, &image_id, on_task, gives_up);
        let address = address.await?;
        Ok(published(name, &address, None))
    })?
}

/// Makes a server private again.
pub fn unpublish(name: &ServerName) -> Answer {
    let was_public = Manager::open()?.unpublish(name)?;
    Ok(private(name, was_public, who_can_open))
}

/// Makes sure that the user wants everyone to be able to open a server.
pub async fn confirm(name: &ServerName, exposed: &Exposed, place: Place<'_>) -> Result<(), String> {
    say(&question(name, exposed, place));
    if line().await.trim() == name.as_str() {
        Ok(())
    } else {
        Err(format!("cancelled. {name} is still private"))
    }
}

/// What the user should know before everyone can open a server.
fn question(name: &ServerName, exposed: &Exposed, place: Place) -> String {
    let there = there(place);
    let contents = match exposed {
        Exposed::Folder(folder) => format!(
            "Every file in {}{there} can be opened, except hidden files and private keys.",
            printable(folder)
        ),
        Exposed::Upload => "Every uploaded file can be opened.".to_owned(),
        Exposed::App(strangers) => about_app(name, strangers, place),
    };
    format!(
        "This makes {name}{there} public. Anyone on the internet will be able to open it.\n\n\
         - {contents}\n\
         - Its address ends in .ts.net. Strangers can find it, because it is listed in public\n  \
         certificate records.\n\
         - It uses Tailscale Funnel and a Tailscale account of yours. A free one is enough. Take\n  \
         a separate one if you already use Tailscale to connect your devices.\n\
         - It needs up to {} of RAM on top, and a download of about 70 MB the first time.\n\
         - Your other servers, the dashboard and your home network stay private.\n\n\
         Type {name} to continue, or press Enter to cancel:",
        at_most(public_link::RAM_BYTES)
    )
}

/// What the user should know about strangers before an app is public.
fn about_app(name: &ServerName, strangers: &Strangers, place: Place) -> String {
    const SIGN_UP: &str = "Anyone can create an account. Create yours first, because the first \
                           one is often the\n  administrator.";

    match strangers {
        Strangers::Unknown => "Anyone can use the app, unless it asks for a login of its own. Set \
                               up yours first,\n  because the first one is often the \
                               administrator."
            .to_owned(),
        Strangers::UseIt => "Anyone can use the app, because it comes without a login.".to_owned(),
        Strangers::BeFirst => "Using the app takes a login. Set up yours first, because the first \
                               one is often the\n  administrator."
            .to_owned(),
        // Another device could say anything here, and the user would type it into a terminal.
        Strangers::SignUp(Some(setting)) if known_apps::closes(setting) => format!(
            "{SIGN_UP} Then turn that off:\n  sayw update {name} --set {}={}{}",
            setting.name(),
            setting.value(),
            option(place)
        ),
        Strangers::SignUp(_) => format!("{SIGN_UP} Then turn that off in the app."),
        Strangers::Nothing => "Anyone can open the app, but using it takes a login.".to_owned(),
    }
}

/// What the user has to do next.
pub fn describe(name: &ServerName, task: &Task) -> String {
    let (what, page) = match task {
        Task::SignIn(page) => (
            "Sign in to Tailscale, or create a free account:".to_owned(),
            page,
        ),
        Task::Approve(page) => (format!("Approve {name} in your Tailscale account:"), page),
        Task::AllowFunnel(page) => (
            "Allow public links for your Tailscale account:".to_owned(),
            page,
        ),
    };
    format!("\n{what}\n\n  {}", page.as_str())
}

/// What to say about a server that is public now.
pub fn published(name: &ServerName, address: &PublicAddress, place: Place) -> String {
    format!(
        "\n{name} is public. Anyone on the internet can open it.\n\n\
         Open  https://{address}\n\n\
         A new address can take up to 10 minutes to work everywhere.\n\
         Make it private with: sayw unpublish {name}{}",
        option(place)
    )
}

/// What to say about a server that is private now. `who` says who can still open it.
pub fn private(name: &ServerName, was_public: bool, who: impl FnOnce() -> String) -> String {
    if was_public {
        format!("{name} is private again. {}", who())
    } else {
        format!("{name} is private already.")
    }
}

/// Ends with the reason once the user gives up, or takes too long.
fn gives_up() -> io::Result<impl Future<Output = String>> {
    let mut cancel = signal(SignalKind::interrupt())?;
    let mut end = signal(SignalKind::terminate())?;
    let mut closed = signal(SignalKind::hangup())?;
    Ok(async move {
        let reason = tokio::select! {
            _ = cancel.recv() => "you cancelled it",
            _ = end.recv() => "the command was ended",
            _ = closed.recv() => "the terminal was closed",
            reason = takes_too_long() => reason,
        };
        reason.to_owned()
    })
}

/// Ends with the reason once nobody has signed in for a long time.
pub async fn takes_too_long() -> &'static str {
    sleep(PATIENCE).await;
    "it took longer than 15 minutes to sign in"
}

#[cfg(test)]
mod tests {
    use sayw_net::device::DeviceName;

    use super::*;

    fn name() -> ServerName {
        "my-site".parse().unwrap()
    }

    fn board() -> DeviceName {
        "board".parse().unwrap()
    }

    #[test]
    fn the_question_says_what_everyone_will_see() {
        let folder = Exposed::Folder("/home/me/site".to_owned());
        let expected = "\
This makes my-site public. Anyone on the internet will be able to open it.

- Every file in /home/me/site can be opened, except hidden files and private keys.
- Its address ends in .ts.net. Strangers can find it, because it is listed in public
  certificate records.
- It uses Tailscale Funnel and a Tailscale account of yours. A free one is enough. Take
  a separate one if you already use Tailscale to connect your devices.
- It needs up to 256 MB of RAM on top, and a download of about 70 MB the first time.
- Your other servers, the dashboard and your home network stay private.

Type my-site to continue, or press Enter to cancel:";
        assert_eq!(question(&name(), &folder, None), expected);

        let app = question(&name(), &Exposed::App(Strangers::Unknown), None);
        assert!(app.contains("- Anyone can use the app, unless"), "{app}");
        assert!(!app.contains("Every file"), "{app}");
    }

    /// Strangers look for apps that nobody has set up yet, because the first one to do so is
    /// often in charge.
    #[test]
    fn the_question_says_what_strangers_can_do_with_an_app() {
        let says = |strangers, place| question(&name(), &Exposed::App(strangers), place);
        let closes = || Some("SIGNUPS_ALLOWED=false".parse().unwrap());
        for (strangers, wanted) in [
            (
                Strangers::Unknown,
                "unless it asks for a login of its own. Set up yours first",
            ),
            (Strangers::UseIt, "because it comes without a login"),
            (Strangers::BeFirst, "takes a login. Set up yours first"),
            (
                Strangers::SignUp(None),
                "Anyone can create an account. Create yours first",
            ),
            (Strangers::SignUp(None), "Then turn that off in the app"),
            (
                Strangers::SignUp(closes()),
                "Anyone can create an account. Create yours first",
            ),
            (
                Strangers::SignUp(closes()),
                "sayw update my-site --set SIGNUPS_ALLOWED=false\n",
            ),
            (Strangers::Nothing, "using it takes a login"),
        ] {
            let text = says(strangers, None);
            assert!(text.contains(wanted), "{text}");
            let is_short = |line: &str| line.chars().count() <= 88;
            assert!(text.lines().all(is_short), "{text}");
        }
        let board = board();
        let text = says(Strangers::SignUp(closes()), Some(&board));
        let wanted = "sayw update my-site --set SIGNUPS_ALLOWED=false --on board\n";
        assert!(text.contains(wanted), "{text}");
        // Another device could make up a setting, and the user would type it into a terminal.
        for made_up in ["SIGNUPS_ALLOWED=$(evil)", "EVIL=false", "SIGNUPS_ALLOWED="] {
            let text = says(Strangers::SignUp(made_up.parse().ok()), Some(&board));
            assert!(!text.contains("--set"), "{text}");
            assert!(text.contains("Then turn that off in the app"), "{text}");
        }
    }

    #[test]
    fn the_question_says_which_device_it_is_about() {
        let question = |exposed| question(&name(), &exposed, Some(&board()));
        let upload = question(Exposed::Upload);
        let start = "This makes my-site on board public. Anyone";
        assert!(upload.starts_with(start), "{upload}");
        assert!(
            upload.contains("- Every uploaded file can be opened."),
            "{upload}"
        );
        // The other device chooses this text.
        let folder = question(Exposed::Folder("/srv/\u{1b}[2Jsite".to_owned()));
        let says = "- Every file in /srv/[2Jsite on board can be opened, except";
        assert!(folder.contains(says), "{folder}");
    }

    #[test]
    fn it_says_how_to_make_a_server_private_again() {
        let address = "my-site.tail1234.ts.net".to_owned().try_into().unwrap();
        for (place, says) in [
            (None, "with: sayw unpublish my-site"),
            (Some(&board()), "with: sayw unpublish my-site --on board"),
        ] {
            let text = published(&name(), &address, place);
            assert!(text.contains("https://my-site.tail1234.ts.net\n"), "{text}");
            assert!(text.ends_with(says), "{text}");
        }
    }
}
