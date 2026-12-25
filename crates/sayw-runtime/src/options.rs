//! How to run an app, besides what its image says.

use std::{ffi::OsString, fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::server::AppFolder;

/// How the service of an app gets them. Everyone on this device can read the command lines of
/// others, but not their environment.
pub const APP_OPTIONS: &str = "SAYW_APP_OPTIONS";

/// The longest that they may be together, as text. A message to another device has to have
/// room for them.
const MAX_BYTES: usize = 24 * 1024;

/// How to run an app, besides what its image says.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppOptions {
    /// The user of its image that it runs as, if not the usual one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<AppUser>,
    /// Folders that it may write to, although the files are lost when it stops.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub temp: Vec<AppFolder>,
    /// Its settings. They may be secret.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<Setting>,
    /// What its program is told when it starts, if not the usual.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub arguments: Vec<String>,
}

impl AppOptions {
    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Whether they are short enough to be sent to another device.
    #[must_use]
    pub fn is_short_enough(&self) -> bool {
        serde_json::to_string(self).is_ok_and(|text| text.len() <= MAX_BYTES)
    }

    /// What to put into the environment of a service, if there are any.
    #[must_use]
    pub fn for_service(&self) -> Option<String> {
        let text = (!self.is_empty()).then(|| serde_json::to_string(self));
        text.and_then(Result::ok)
    }

    /// Reads what a service has in its environment.
    ///
    /// # Errors
    ///
    /// Returns an error if they are damaged.
    pub fn from_service(text: Option<OsString>) -> Result<Self, serde_json::Error> {
        let options = text.map(|text| serde_json::from_slice(text.as_encoded_bytes()));
        options.unwrap_or_else(|| Ok(Self::default()))
    }

    /// Adds others, which count if both say something about the same.
    #[must_use]
    pub fn with(mut self, more: Self) -> Self {
        for folder in more.temp {
            if !self.temp.contains(&folder) {
                self.temp.push(folder);
            }
        }
        for setting in more.settings {
            let same = |old: &&mut Setting| old.name() == setting.name();
            match self.settings.iter_mut().find(same) {
                Some(old) => *old = setting,
                None => self.settings.push(setting),
            }
        }
        self.user = more.user.or(self.user);
        if !more.arguments.is_empty() {
            self.arguments = more.arguments;
        }
        self
    }

    /// The settings as Podman reads them, one on each line.
    #[must_use]
    pub fn settings_file(&self) -> String {
        let lines = self.settings.iter().flat_map(|setting| [&setting.0, "\n"]);
        lines.collect()
    }
}

/// A user of an image, such as `1000`, `node` or `33:33` with its group.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AppUser(String);

/// That can't be a user of an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidUser;

/// A setting of an app, such as `TITLE=My app`. Linux calls it an environment variable.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Setting(String);

/// That isn't a setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidSetting;

impl Setting {
    /// What it is called.
    #[must_use]
    pub fn name(&self) -> &str {
        self.0.split_once('=').map_or("", |(name, _)| name)
    }

    /// What it is set to.
    #[must_use]
    pub fn value(&self) -> &str {
        self.0.split_once('=').map_or("", |(_, value)| value)
    }
}

impl TryFrom<String> for AppUser {
    type Error = InvalidUser;

    fn try_from(user: String) -> Result<Self, InvalidUser> {
        // Each part starts like a name or number, which rules out options.
        let is_part = |part: &str| {
            part.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
                && part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        };
        let (name, group) = user.split_once(':').unwrap_or((&user, "0"));
        if user.len() <= 64 && is_part(name) && is_part(group) {
            Ok(Self(user))
        } else {
            Err(InvalidUser)
        }
    }
}

impl From<AppUser> for String {
    fn from(user: AppUser) -> Self {
        user.0
    }
}

impl FromStr for AppUser {
    type Err = InvalidUser;

    fn from_str(user: &str) -> Result<Self, InvalidUser> {
        user.to_owned().try_into()
    }
}

impl fmt::Display for AppUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Display for InvalidUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("that can't be a user of an image, such as 1000 or node")
    }
}

impl std::error::Error for InvalidUser {}

impl TryFrom<String> for Setting {
    type Error = InvalidSetting;

    fn try_from(setting: String) -> Result<Self, InvalidSetting> {
        let (name, value) = setting.split_once('=').ok_or(InvalidSetting)?;
        // Podman reads some other names in a special way.
        let is_name = name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b));
        if is_name && !value.contains(char::is_control) {
            Ok(Self(setting))
        } else {
            Err(InvalidSetting)
        }
    }
}

impl From<Setting> for String {
    fn from(setting: Setting) -> Self {
        setting.0
    }
}

impl FromStr for Setting {
    type Err = InvalidSetting;

    fn from_str(setting: &str) -> Result<Self, InvalidSetting> {
        setting.to_owned().try_into()
    }
}

/// Leaves out the value, because it may be a password.
impl fmt::Debug for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}=…", self.name())
    }
}

impl fmt::Display for InvalidSetting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("that isn't a setting, such as TITLE=\"My app\". It can't have line breaks")
    }
}

impl std::error::Error for InvalidSetting {}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(settings: &[&str]) -> AppOptions {
        AppOptions {
            settings: settings.iter().map(|text| text.parse().unwrap()).collect(),
            ..AppOptions::default()
        }
    }

    #[test]
    fn a_setting_is_kept_as_it_was_typed() {
        for typed in [
            "TITLE=My app",
            "EMPTY=",
            "_with.dot-and__dash1=a=b=",
            "ODD= \"q\" 'x' $HOME `id` \\n # caf\u{e9} \u{20ac} ",
        ] {
            let setting: Setting = typed.parse().unwrap();
            assert_eq!(String::from(setting), typed);
        }
        let setting: Setting = "a=b=c".parse().unwrap();
        assert_eq!((setting.name(), setting.value()), ("a", "b=c"));
    }

    /// Each is one line of what Podman reads.
    #[test]
    fn a_setting_can_not_smuggle_in_others() {
        for typed in [
            "",
            "=",
            "=x",
            "TITLE",
            "#A=1",
            " A=1",
            "A =1",
            "A*=1",
            "1A=1",
            "-A=1",
            "\u{e9}=1",
            "A=1\nB=2",
            "A=1\rB=2",
            "A=\0",
            "A=\u{1b}[2J",
            "A=\u{85}",
        ] {
            assert_eq!(typed.parse::<Setting>(), Err(InvalidSetting), "{typed:?}");
        }
    }

    #[test]
    fn the_value_of_a_setting_never_shows_in_a_message() {
        let text = format!("{:?}", options(&["KEY=hidden=value"]));
        assert!(text.contains("KEY") && !text.contains("hidden"), "{text}");
    }

    #[test]
    fn a_user_can_not_smuggle_in_an_option() {
        for typed in ["0", "1000", "33:33", "node", "www-data:www-data", "_apt"] {
            let user: AppUser = typed.parse().unwrap();
            assert_eq!(user.to_string(), typed);
        }
        let long = "a".repeat(65);
        for typed in [
            "", "-1", ":", "1:", ":1", "1:2:3", "a b", "a,b", "a=b", "a\n", &long,
        ] {
            assert_eq!(typed.parse::<AppUser>(), Err(InvalidUser), "{typed:?}");
        }
    }

    #[test]
    fn podman_reads_one_setting_on_each_line() {
        let options = options(&["TITLE=My app", "EMPTY="]);
        assert_eq!(options.settings_file(), "TITLE=My app\nEMPTY=\n");
    }

    #[test]
    fn what_is_said_last_counts() {
        let usual = AppOptions {
            user: Some("33".parse().unwrap()),
            temp: vec!["/cache".parse().unwrap()],
            arguments: vec!["serve".to_owned()],
            ..options(&["A=1", "B=1"])
        };
        assert_eq!(usual.clone().with(AppOptions::default()), usual);
        assert_eq!(AppOptions::default().with(usual.clone()), usual);
        let more = AppOptions {
            user: Some("1000".parse().unwrap()),
            temp: vec!["/more".parse().unwrap(), "/cache".parse().unwrap()],
            arguments: vec!["run".to_owned()],
            ..options(&["B=2", "C=2"])
        };
        let all = AppOptions {
            temp: vec!["/cache".parse().unwrap(), "/more".parse().unwrap()],
            settings: options(&["A=1", "B=2", "C=2"]).settings,
            ..more.clone()
        };
        assert_eq!(usual.with(more), all);
    }

    #[test]
    fn they_fit_into_a_message() {
        let with_value = |bytes: usize| options(&[&format!("KEY={}", "x".repeat(bytes))]);
        let rest = r#"{"settings":["KEY="]}"#.len();
        assert!(with_value(MAX_BYTES - rest).is_short_enough());
        assert!(!with_value(MAX_BYTES - rest + 1).is_short_enough());
    }

    #[test]
    fn a_service_gets_them_unchanged() {
        let options = AppOptions {
            arguments: vec!["serve".to_owned()],
            ..options(&["ODD= \"q\" 'x' $HOME `id` \\n # caf\u{e9} \u{20ac} "])
        };
        let text = options.for_service().map(OsString::from);
        assert_eq!(AppOptions::from_service(text).unwrap(), options);
        assert_eq!(AppOptions::default().for_service(), None);
        assert!(AppOptions::from_service(None).unwrap().is_empty());
        // Without its settings, an app may do something that nobody wants.
        assert!(AppOptions::from_service(Some("{".into())).is_err());
    }

    #[test]
    fn they_can_be_saved() {
        let options = AppOptions {
            user: Some("node".parse().unwrap()),
            temp: vec!["/cache".parse().unwrap()],
            arguments: vec!["serve".to_owned()],
            ..options(&["TITLE=My app"])
        };
        let saved = r#"{"user":"node","temp":["/cache"],"settings":["TITLE=My app"],"arguments":["serve"]}"#;
        assert_eq!(serde_json::to_string(&options).unwrap(), saved);
        assert_eq!(serde_json::from_str::<AppOptions>(saved).unwrap(), options);
        assert_eq!(serde_json::to_string(&AppOptions::default()).unwrap(), "{}");
        for damaged in [
            r#"{"settings":["TITLE"]}"#,
            r#"{"user":"-x"}"#,
            r#"{"temp":["/proc"]}"#,
            r#"{"more":1}"#,
        ] {
            assert!(
                serde_json::from_str::<AppOptions>(damaged).is_err(),
                "{damaged}"
            );
        }
    }
}
