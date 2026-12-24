//! What the user says on the command line about how to run an app.

use std::{error::Error, str::FromStr};

use sayw_runtime::{
    options::{AppOptions, AppUser, InvalidSetting, Setting},
    server::AppFolder,
};

use crate::terminal;

#[derive(Debug, clap::Args)]
pub struct Said {
    /// Let the app write to this folder too, such as /cache. Its files are lost when it stops.
    #[arg(long, value_name = "FOLDER")]
    temp: Vec<AppFolder>,
    /// Give the app this setting. Leave out the value to type it afterwards, so that nobody
    /// sees it.
    #[arg(long, value_name = "NAME[=VALUE]")]
    set: Vec<Given>,
    /// Run the app as this user of its image, such as 1000.
    #[arg(long, value_name = "USER")]
    user: Option<AppUser>,
    /// What to tell the app's program when it starts.
    #[arg(last = true, value_name = "ARGUMENT")]
    arguments: Vec<String>,
}

impl Said {
    /// Asks for the values that the user has left out.
    pub fn complete(self) -> Result<AppOptions, Box<dyn Error>> {
        let settings = self.set.into_iter().map(Given::complete);
        let settings: Result<Vec<_>, _> = settings.collect();
        Ok(AppOptions::default().with(AppOptions {
            user: self.user,
            temp: self.temp,
            settings: settings?,
            arguments: self.arguments,
        }))
    }
}

/// A setting, or only its name.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Given {
    Whole(Setting),
    Name(String),
}

impl Given {
    fn complete(self) -> Result<Setting, Box<dyn Error>> {
        let name = match self {
            Self::Whole(setting) => return Ok(setting),
            Self::Name(name) => name,
        };
        let value = terminal::secret(&format!("Type the value of {name}:"))?;
        if value.is_empty() {
            let hint = format!("To leave it empty, use: --set {name}=");
            return Err(format!("there is no value for {name}. {hint}").into());
        }
        Ok(format!("{name}={value}").parse()?)
    }
}

impl FromStr for Given {
    type Err = InvalidSetting;

    fn from_str(typed: &str) -> Result<Self, InvalidSetting> {
        if typed.contains('=') {
            return typed.parse().map(Self::Whole);
        }
        format!("{typed}=").parse::<Setting>()?;
        Ok(Self::Name(typed.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_setting_may_come_without_its_value() {
        let whole = |typed: &str| Given::Whole(typed.parse().unwrap());
        assert_eq!("TITLE=My app".parse(), Ok(whole("TITLE=My app")));
        assert_eq!("EMPTY=".parse(), Ok(whole("EMPTY=")));
        assert_eq!("KEY".parse(), Ok(Given::Name("KEY".to_owned())));
        for typed in ["", "MY KEY", "--on", "A\nB", "#A"] {
            assert_eq!(typed.parse::<Given>(), Err(InvalidSetting), "{typed:?}");
        }
    }

    #[test]
    fn everything_that_was_said_counts() {
        let said = Said {
            temp: vec!["/cache".parse().unwrap()],
            set: ["A=1", "B=2", "A=3"]
                .map(|typed| typed.parse().unwrap())
                .into(),
            user: Some("1000".parse().unwrap()),
            arguments: vec!["serve".to_owned()],
        };
        let options = said.complete().unwrap();
        let wanted = AppOptions {
            user: Some("1000".parse().unwrap()),
            temp: vec!["/cache".parse().unwrap()],
            settings: ["A=3", "B=2"].map(|typed| typed.parse().unwrap()).into(),
            arguments: vec!["serve".to_owned()],
        };
        assert_eq!(options, wanted);
    }
}
