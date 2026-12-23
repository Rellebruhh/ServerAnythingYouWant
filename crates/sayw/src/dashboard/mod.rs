//! The dashboard: a web page that only this user, on this device, can open.
//!
//! It runs only while someone uses it, and needs a login every time. Coming from
//! this device is never enough, because tunnels make visitors look local.

mod access;
mod api;
mod folders;
mod jobs;
mod pairing;
mod same_user;

use std::{
    io::{self, IsTerminal, Write},
    net::Ipv4Addr,
    os::unix::process::CommandExt,
    process::{Command, Stdio},
    sync::{Mutex, MutexGuard, PoisonError},
    thread,
    time::Duration,
};

use tokio::net::TcpListener;

use crate::{
    dashboard::{access::Access, api::Shared, same_user::SameUser},
    link::Devices,
    manager::Manager,
    servers::Answer,
};

/// Ports for dashboards. Servers never get one of these, because a browser may
/// keep code from a page and run it for whatever uses that port next.
const PORTS: std::ops::Range<u16> = 8200..8300;

/// Opens the dashboard, and returns once it hasn't been used for a while.
pub fn open(in_browser: bool, idle: Duration) -> Answer {
    let (manager, devices) = (Manager::open()?, Devices::open()?);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let listener = listen().await.ok_or("no port is free for the dashboard")?;
        let address = listener.local_addr()?;
        let access = Access::new()?;
        let link = format!("http://{address}/#{}", access.code());
        let in_browser = in_browser && open_browser(&link);
        // Without a terminal the link would only end up in the system log.
        if !in_browser || io::stdout().is_terminal() {
            writeln!(io::stdout(), "{}", welcome(&link, in_browser)).ok();
        }
        let shared = Shared::new(manager, devices, address, access);
        api::serve(SameUser::new(listener)?, shared, idle).await?;
        Ok("The dashboard is closed. Your servers keep running.".to_owned())
    })
}

fn welcome(link: &str, in_browser: bool) -> String {
    let first = if in_browser {
        "The dashboard is opening in your browser. If it doesn't, open this link yourself:"
    } else {
        "Open this link in a browser on this device:"
    };
    format!(
        "{first}\n\n  {link}\n\n\
         The link works once, within 5 minutes. Don't share it.\n\
         Press Ctrl+C to close the dashboard. Your servers keep running."
    )
}

async fn listen() -> Option<TcpListener> {
    for port in PORTS {
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return Some(listener);
        }
    }
    None
}

/// Asks the desktop to open the link. Returns whether it could be asked.
fn open_browser(link: &str) -> bool {
    let browser = Command::new("xdg-open")
        .arg(link)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // Otherwise Ctrl+C in this terminal could close the user's browser too.
        .process_group(0)
        .spawn();
    let Ok(mut browser) = browser else {
        return false;
    };
    // It may keep running as long as the browser does.
    thread::spawn(move || browser.wait());
    true
}

/// Locks a value. If another thread failed while holding it, the value is still
/// complete, because every change here is a single step.
fn lock<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}
