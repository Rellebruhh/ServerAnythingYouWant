//! Gives orders to the Tailscale in the container of a public link.

use std::{error::Error, fmt, io, process::Stdio, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, BufReader},
    process::{Child, Command},
    time::{sleep, timeout},
};

use crate::{
    host::plain,
    server::{PublicAddress, ServerName},
};

/// How often it is asked how things are, while the user has to do something.
const EVERY: Duration = Duration::from_secs(1);

/// How long it may take to say how things are, for a list of servers.
const PATIENCE: Duration = Duration::from_secs(10);

/// More than it ever has to say. Someone who has broken into it could try to fill the RAM
/// of this device.
const MAX_ANSWER: u64 = 1 << 20;

/// The port for `https://`. Tailscale offers two others, which people would have to type.
const HTTPS: &str = "443";

/// The Tailscale of one public link.
#[derive(Debug, Clone)]
pub struct Tailscale {
    container: String,
}

/// A page of Tailscale that the user has to visit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Page(String);

/// The page isn't one of Tailscale's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidPage;

/// What the user has to do before a server can be public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Task {
    /// Sign in to Tailscale, or create an account.
    SignIn(Page),
    /// Let the public link into the account.
    Approve(Page),
    /// Allow public links for the account.
    AllowFunnel(Page),
}

/// How far a public link has come.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stage {
    /// Everyone can open the server there.
    Public(PublicAddress),
    /// Not before the user has done something at Tailscale.
    NeedsUser,
    /// It isn't connected yet.
    Connecting,
}

/// Why Tailscale didn't do what it was told.
#[derive(Debug)]
pub enum TailscaleError {
    /// Podman couldn't be run.
    NoPodman(io::Error),
    /// It refused, or it isn't running.
    Refused(String),
    /// Its answer makes no sense to this program.
    Unclear,
    /// It takes too long.
    NoAnswer,
}

impl fmt::Display for TailscaleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoPodman(error) => write!(f, "couldn't run Podman: {error}"),
            Self::Refused(reason) => write!(f, "Tailscale reported a problem: {reason}"),
            Self::Unclear => f.write_str("Tailscale gave an answer that this program can't read"),
            Self::NoAnswer => f.write_str("Tailscale didn't answer in time"),
        }
    }
}

impl Error for TailscaleError {}

impl Page {
    const START: &str = "https://login.tailscale.com/";

    /// Finds the first one in a text. Whatever a terminal could act on ends it.
    fn find(text: &str) -> Option<Self> {
        let (_, rest) = text.split_once(Self::START)?;
        let is_plain = |c: char| c.is_ascii_alphanumeric() || "-._~/?&=%".contains(c);
        let path = rest.split(|c| !is_plain(c)).next()?;
        (!path.is_empty()).then(|| Self(format!("{}{path}", Self::START)))
    }

    /// The page as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Page {
    type Error = InvalidPage;

    fn try_from(link: String) -> Result<Self, InvalidPage> {
        // All of it, because whatever is around it would be left out in silence.
        let page = Self::find(&link).filter(|page| page.0 == link);
        page.ok_or(InvalidPage)
    }
}

impl From<Page> for String {
    fn from(page: Page) -> Self {
        page.0
    }
}

impl fmt::Display for InvalidPage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("that isn't a page of Tailscale")
    }
}

impl Error for InvalidPage {}

/// What Tailscale says about itself.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    backend_state: String,
    /// Whether it has ever been signed in.
    #[serde(default)]
    have_node_key: bool,
    #[serde(default, rename = "AuthURL")]
    auth_url: String,
    #[serde(default, rename = "Self")]
    this: Option<This>,
}

#[derive(Debug, Deserialize)]
struct This {
    #[serde(default, rename = "DNSName")]
    name: String,
}

fn read_status(text: &str) -> serde_json::Result<Status> {
    serde_json::from_str(text)
}

/// Reads what Tailscale serves to whom. It may be nothing.
fn read_serving(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_default()
}

impl Status {
    fn is_connected(&self) -> bool {
        self.backend_state == "Running"
    }

    /// Whether it waits for the user to sign in, or to approve it.
    fn needs_user(&self) -> bool {
        matches!(
            self.backend_state.as_str(),
            "NeedsLogin" | "NeedsMachineAuth"
        )
    }

    /// Whether the user has signed in before, but has to do it again.
    fn has_expired(&self) -> bool {
        self.backend_state == "NeedsLogin" && self.have_node_key
    }

    fn task(&self) -> Option<Task> {
        match self.backend_state.as_str() {
            "NeedsLogin" => Page::find(&self.auth_url).map(Task::SignIn),
            "NeedsMachineAuth" => {
                let page = Page(format!("{}admin/machines", Page::START));
                Some(Task::Approve(page))
            }
            _ => None,
        }
    }

    /// Where everyone can open the server with this port, if they can.
    fn address(&self, serving: &Value, port: u16) -> Option<PublicAddress> {
        let name = self.this.as_ref()?.name.trim_end_matches('.');
        let place = format!("{name}:{HTTPS}");
        let is_public = serving.get("AllowFunnel")?.get(&place)?.as_bool()?;
        let site = serving.get("Web")?.get(&place)?;
        let server = site.get("Handlers")?.get("/")?.get("Proxy")?.as_str()?;
        if self.is_connected() && is_public && server == address_of(port) {
            name.to_owned().try_into().ok()
        } else {
            None
        }
    }
}

/// Where the container finds the server.
fn address_of(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

impl Tailscale {
    /// The one that runs in this container.
    #[must_use]
    pub fn new(container: String) -> Self {
        Self { container }
    }

    fn begin(&self, options: &[&str]) -> Result<Child, TailscaleError> {
        Command::new("podman")
            .args(["exec", &self.container, "tailscale"])
            .args(options)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // Ctrl+C in a terminal goes to everything in the same group. Whoever waits for
            // this decides what happens then.
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .map_err(TailscaleError::NoPodman)
    }

    /// Gives an order, and waits until it is carried out. Returns what was printed.
    async fn order(&self, options: &[&str]) -> Result<String, TailscaleError> {
        let mut order = self.begin(options)?;
        let (text, errors) = tokio::join!(read(order.stdout.take()), read(order.stderr.take()));
        finish(order, &errors).await?;
        Ok(text)
    }

    /// Asks how things are. The answer may take many seconds while the disk is busy.
    async fn status(&self) -> Result<Status, TailscaleError> {
        let text = self.order(&["status", "--json", "--peers=false"]).await?;
        read_status(&text).map_err(|_| TailscaleError::Unclear)
    }

    /// Whether it takes orders before `patience` runs out.
    pub async fn is_ready(&self, patience: Duration) -> bool {
        let status = timeout(patience, self.status()).await;
        status.is_ok_and(|status| status.is_ok())
    }

    /// How far the link of the server with this port has come.
    ///
    /// # Errors
    ///
    /// Returns an error if Tailscale doesn't answer in time.
    pub async fn stage(&self, port: u16) -> Result<Stage, TailscaleError> {
        let stage = timeout(PATIENCE, self.current_stage(port)).await;
        stage.unwrap_or(Err(TailscaleError::NoAnswer))
    }

    async fn current_stage(&self, port: u16) -> Result<Stage, TailscaleError> {
        let status = self.status().await?;
        if status.needs_user() {
            return Ok(Stage::NeedsUser);
        }
        if !status.is_connected() {
            return Ok(Stage::Connecting);
        }
        let serving = self.order(&["funnel", "status", "--json"]).await?;
        let address = status.address(&read_serving(&serving), port);
        Ok(address.map_or(Stage::NeedsUser, Stage::Public))
    }

    /// Makes the server with this port public, and returns its address. `on_task` learns
    /// what the user has to do in the meantime.
    ///
    /// This may take as long as the user does. It stops waiting when it is dropped.
    ///
    /// # Errors
    ///
    /// Returns an error if Tailscale refuses, or stops.
    pub async fn publish(
        &self,
        name: &ServerName,
        port: u16,
        mut on_task: impl FnMut(Task),
    ) -> Result<PublicAddress, TailscaleError> {
        self.connect(name, &mut on_task).await?;
        self.open(port, &mut on_task).await
    }

    /// Connects to the user's account, under this name.
    async fn connect(
        &self,
        name: &ServerName,
        on_task: &mut impl FnMut(Task),
    ) -> Result<(), TailscaleError> {
        let status = self.status().await?;
        if status.is_connected() {
            return Ok(());
        }
        let hostname = format!("--hostname={name}");
        let mut options = vec![
            "up",
            &hostname,
            "--accept-dns=false",
            "--accept-routes=false",
        ];
        if status.has_expired() {
            options.push("--force-reauth");
        }
        let connected = self.order(&options);
        tokio::pin!(connected);
        let mut shown = None;
        loop {
            let status = async {
                sleep(EVERY).await;
                self.status().await
            };
            let task = tokio::select! {
                biased;
                result = &mut connected => return result.map(drop),
                status = status => status?.task(),
            };
            if task.is_some() && task != shown {
                shown.clone_from(&task);
                task.into_iter().for_each(&mut *on_task);
            }
        }
    }

    /// Lets everyone in, once the user has allowed that.
    async fn open(
        &self,
        port: u16,
        on_task: &mut impl FnMut(Task),
    ) -> Result<PublicAddress, TailscaleError> {
        let https = format!("--https={HTTPS}");
        let server = address_of(port);
        let mut shown = None;
        loop {
            let mut funnel = self.begin(&["funnel", "--bg", "--yes", &https, &server])?;
            let (output, errors) = (funnel.stdout.take(), funnel.stderr.take());
            // While it waits for the user, it has already said for what.
            let tasks = async {
                let Some(output) = output else { return };
                let mut lines = BufReader::new(output.take(MAX_ANSWER)).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let page = Page::find(&line);
                    if page.is_some() && page != shown {
                        shown.clone_from(&page);
                        page.into_iter()
                            .map(Task::AllowFunnel)
                            .for_each(&mut *on_task);
                    }
                }
            };
            let ((), errors) = tokio::join!(tasks, read(errors));
            finish(funnel, &errors).await?;
            // It may also end without having waited.
            if let Stage::Public(address) = self.current_stage(port).await? {
                return Ok(address);
            }
            sleep(EVERY).await;
        }
    }
}

/// What an order prints, but not more than it should.
async fn read(output: Option<impl AsyncRead + Unpin>) -> String {
    let mut text = Vec::new();
    if let Some(output) = output {
        // Whatever can't be read is missing in the answer, which then makes no sense.
        output.take(MAX_ANSWER).read_to_end(&mut text).await.ok();
    }
    String::from_utf8_lossy(&text).into_owned()
}

/// Waits until an order has ended. The last line of its errors says why it has failed.
async fn finish(mut order: Child, errors: &str) -> Result<(), TailscaleError> {
    let status = order.wait().await.map_err(TailscaleError::NoPodman)?;
    if status.success() {
        return Ok(());
    }
    let reason = errors.lines().rfind(|line| !line.trim().is_empty());
    Err(TailscaleError::Refused(plain(reason.unwrap_or_default())))
}

/// What the answers of Tailscale mean for the server with this port, for the tests in
/// `fuzz`.
#[cfg(feature = "fuzzing")]
#[must_use]
pub fn understand(status: &str, serving: &str, port: u16) -> (Option<Task>, Option<PublicAddress>) {
    let page = || Page::find(status).map(Task::AllowFunnel);
    let Ok(status) = read_status(status) else {
        return (page(), None);
    };
    (status.task(), status.address(&read_serving(serving), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIGNED_OUT: &str = r#"{
  "Version": "1.106.6-tbd219a182-g0123456789",
  "TUN": false,
  "BackendState": "NeedsLogin",
  "AuthURL": "https://login.tailscale.com/a/0123456789ab",
  "TailscaleIPs": null,
  "Self": {
    "ID": "",
    "PublicKey": "nodekey:0000000000000000000000000000000000000000000000000000000000000000",
    "HostName": "my-site",
    "DNSName": "",
    "OS": "linux",
    "Online": false
  },
  "Health": ["You are logged out."],
  "MagicDNSSuffix": "",
  "CurrentTailnet": null,
  "CertDomains": null,
  "Peer": null,
  "User": null,
  "ClientVersion": null
}"#;

    const CONNECTED: &str = r#"{
  "Version": "1.106.6-tbd219a182-g0123456789",
  "TUN": false,
  "BackendState": "Running",
  "HaveNodeKey": true,
  "AuthURL": "",
  "TailscaleIPs": ["100.101.102.103"],
  "Self": {
    "ID": "nABCDEF1CNTRL",
    "HostName": "my-site",
    "DNSName": "my-site.tail1234.ts.net.",
    "KeyExpiry": "2027-06-22T02:00:00Z",
    "CapMap": {"https": null, "funnel": null}
  },
  "Health": [],
  "MagicDNSSuffix": "tail1234.ts.net",
  "CurrentTailnet": {"Name": "me@example.com", "MagicDNSSuffix": "tail1234.ts.net"},
  "CertDomains": ["my-site.tail1234.ts.net"]
}"#;

    const FUNNEL_ON: &str = r#"{
  "TCP": {
    "443": {
      "HTTPS": true
    }
  },
  "Web": {
    "my-site.tail1234.ts.net:443": {
      "Handlers": {
        "/": {
          "Proxy": "http://127.0.0.1:8300"
        }
      }
    }
  },
  "AllowFunnel": {
    "my-site.tail1234.ts.net:443": true
  }
}
"#;

    fn page(link: &str) -> Page {
        Page::find(link).unwrap()
    }

    #[test]
    fn it_knows_what_the_user_has_to_do() {
        let status = |text: &str| read_status(text).unwrap();
        let signed_out = status(SIGNED_OUT);
        assert!(!signed_out.is_connected());
        let sign_in = page("https://login.tailscale.com/a/0123456789ab");
        assert_eq!(signed_out.task(), Some(Task::SignIn(sign_in)));
        assert!(!signed_out.has_expired(), "it never had a sign-in");
        assert!(status(&SIGNED_OUT.replacen('{', r#"{"HaveNodeKey": true,"#, 1)).has_expired());

        // It has asked for a page, which hasn't come yet.
        let waiting = SIGNED_OUT.replace("https://login.tailscale.com/a/0123456789ab", "");
        assert_eq!(status(&waiting).task(), None);
        assert!(status(&waiting).needs_user());
        let new = SIGNED_OUT.replace("NeedsLogin", "NeedsMachineAuth");
        let Some(Task::Approve(page)) = status(&new).task() else {
            panic!("{:?}", status(&new).task());
        };
        assert_eq!(page.as_str(), "https://login.tailscale.com/admin/machines");
        assert!(status(&new).needs_user());

        let connected = status(CONNECTED);
        assert!(connected.is_connected());
        assert_eq!(connected.task(), None);
        for state in ["NoState", "Stopped", "Starting", "Something new"] {
            let status = status(&CONNECTED.replace("Running", state));
            assert!(!status.is_connected(), "{state}");
            assert_eq!(status.task(), None, "{state}");
            assert!(!status.has_expired() && !status.needs_user(), "{state}");
        }
        for nonsense in ["", "null", "[]", "{}", "Tailscale is stopped."] {
            assert!(read_status(nonsense).is_err(), "{nonsense}");
        }
    }

    #[test]
    fn a_server_is_public_only_if_tailscale_says_so() {
        let status = read_status(CONNECTED).unwrap();
        let address = |serving: &str, port| status.address(&read_serving(serving), port);
        let expected = "my-site.tail1234.ts.net".to_owned().try_into().unwrap();
        assert_eq!(address(FUNNEL_ON, 8300), Some(expected));

        assert_eq!(address(FUNNEL_ON, 8301), None, "another server");
        for (part, other) in [
            // For the user's own devices only.
            (": true\n  }\n}", ": false\n  }\n}"),
            ("AllowFunnel", "Services"),
            // It was renamed since.
            ("my-site.tail1234", "my-site-1.tail1234"),
            // Only a part of it.
            ("\"/\"", "\"/blog\""),
            ("http://127.0.0.1:8300", "http://127.0.0.1:83000"),
            ("Proxy", "Path"),
        ] {
            let changed = FUNNEL_ON.replace(part, other);
            assert_ne!(changed, FUNNEL_ON);
            assert_eq!(address(&changed, 8300), None, "{other}");
        }
        for nothing in ["null\n", "{}", "", "No serve config"] {
            assert_eq!(address(nothing, 8300), None, "{nothing}");
        }
        // It keeps its settings while it isn't connected.
        let status = read_status(&CONNECTED.replace("Running", "Starting")).unwrap();
        assert_eq!(status.address(&read_serving(FUNNEL_ON), 8300), None);
    }

    /// Tailscale's servers say which page it is, and we show it in a terminal.
    #[test]
    fn only_pages_of_tailscale_are_shown() {
        let link = "https://login.tailscale.com/f/funnel?node=nABCDEF1CNTRL";
        for text in [
            link.to_owned(),
            format!("         {link}\n"),
            format!("To allow it, visit {link} now."),
            format!("{link}\u{1b}[31m"),
            format!("\"{link}\","),
            format!("See https://tailscale.com/s/no-funnel and {link}"),
        ] {
            assert_eq!(page(&text).as_str(), link, "{text:?}");
        }
        for text in [
            "",
            "Success.",
            "https://login.tailscale.com",
            "https://login.tailscale.com.evil.example/a/1",
            "http://login.tailscale.com/a/1",
            "https://evil.example/https:/login.tailscale.com/a/1",
            "https://tailscale.com/s/no-funnel",
        ] {
            assert_eq!(Page::find(text), None, "{text:?}");
        }
    }

    /// The user signs in on the page that a paired device names.
    #[test]
    fn a_task_from_another_device_leads_to_tailscale() {
        let link = "https://login.tailscale.com/a/0123456789ab";
        let task = Task::SignIn(page(link));
        let text = serde_json::to_string(&task).unwrap();
        assert_eq!(text, format!(r#"{{"SignIn":"{link}"}}"#));
        assert_eq!(serde_json::from_str::<Task>(&text).unwrap(), task);
        for odd in [
            String::new(),
            "https://login.tailscale.com/".to_owned(),
            "https://login.tailscale.com.evil.example/a/1".to_owned(),
            "http://login.tailscale.com/a/1".to_owned(),
            format!("https://evil.example/?{link}"),
            format!("{link} or https://evil.example/"),
            format!("{link}\u{1b}[31m"),
            format!("{link}\n"),
        ] {
            let text = serde_json::json!({ "SignIn": odd }).to_string();
            assert!(serde_json::from_str::<Task>(&text).is_err(), "{odd:?}");
        }
    }
}
