//! The commands that make a server public, and private again.

use std::{io, time::Duration};

use sayw_runtime::{
    container::Progress,
    public_link,
    server::{Server, ServerName, Workload},
    tailscale::Task,
};
use tokio::{
    signal::unix::{SignalKind, signal},
    time::sleep,
};

use crate::{
    manager::{Manager, fetch_tailscale},
    ram::at_most,
    servers::{Answer, who_can_open, with_hint},
    terminal::{line, say, wait_for},
};

/// How long the user may take to sign in.
const PATIENCE: Duration = Duration::from_mins(15);

/// Makes a server public, once the user has confirmed it.
pub fn publish(name: &ServerName) -> Answer {
    let manager = Manager::open()?;
    let server = manager.check_public(name).map_err(with_hint)?;
    wait_for(async {
        if !server.is_public() {
            say(&question(&server));
            if line().await.trim() != name.as_str() {
                return Err(format!("cancelled. {name} is still private").into());
            }
        }
        let image_id = fetch_tailscale(Progress::Shown)?;
        // From here on, a user who gives up gets a private server.
        let gives_up = gives_up()?;
        say("Connecting to Tailscale. Press Ctrl+C to cancel.");
        let on_task = |task| say(&describe(name, &task));
        let address = manager.publish(name, &image_id, on_task, gives_up).await?;
        Ok(format!(
            "\n{name} is public. Anyone on the internet can open it.\n\n\
             Open  https://{address}\n\n\
             A new address can take up to 10 minutes to work everywhere.\n\
             Make it private with: sayw unpublish {name}"
        ))
    })?
}

/// Makes a server private again.
pub fn unpublish(name: &ServerName) -> Answer {
    Ok(if Manager::open()?.unpublish(name)? {
        format!("{name} is private again. {}", who_can_open())
    } else {
        format!("{name} is private already.")
    })
}

/// What the user should know before everyone can open a server.
fn question(server: &Server) -> String {
    let name = &server.name;
    let contents = match &server.workload {
        Workload::Site { folder } => format!(
            "Every file in {} can be opened, except hidden files and private keys.",
            folder.display()
        ),
        Workload::App { .. } => {
            "Anyone can use the app, unless it asks for a login of its own.".to_owned()
        }
    };
    format!(
        "This makes {name} public. Anyone on the internet will be able to open it.\n\n\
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

/// What the user has to do next.
fn describe(name: &ServerName, task: &Task) -> String {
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
            () = sleep(PATIENCE) => "it took longer than 15 minutes to sign in",
        };
        reason.to_owned()
    })
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    fn server(workload: Workload) -> Server {
        Server {
            name: "my-site".parse().unwrap(),
            workload,
            ram_bytes: 128 << 20,
            port: 8300,
            on: true,
            public: None,
        }
    }

    #[test]
    fn the_question_says_what_everyone_will_see() {
        let site = server(Workload::Site {
            folder: PathBuf::from("/home/me/site"),
        });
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
        assert_eq!(question(&site), expected);

        let app = question(&server(Workload::App {
            image: "nginx".parse().unwrap(),
            image_id: "ab12".to_owned(),
            app_port: 80,
        }));
        assert!(app.contains("- Anyone can use the app, unless"), "{app}");
        assert!(!app.contains("Every file"), "{app}");
    }
}
