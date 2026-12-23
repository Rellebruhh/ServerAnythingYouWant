//! Work that takes a while, such as downloading an app, and work that failed.

use std::{collections::BTreeMap, sync::Mutex};

use sayw_runtime::server::ServerName;

use super::lock;
use crate::manager::{Step, Wanted};

/// One piece of work for a server.
#[derive(Debug, Clone)]
pub struct Job {
    /// What is happening now.
    pub now: Now,
    /// The new server that this creates, if it does.
    pub wanted: Option<Wanted>,
}

/// What is happening to a server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Now {
    /// Its image is being downloaded.
    Downloading,
    /// It is starting.
    Starting,
    /// It is stopping.
    Stopping,
    /// It is being removed.
    Removing,
    /// Nothing any more, for this reason.
    Failed(String),
}

impl From<Step> for Now {
    fn from(step: Step) -> Self {
        match step {
            Step::Downloading => Self::Downloading,
            Step::Starting => Self::Starting,
        }
    }
}

/// At most one job for each server.
#[derive(Debug, Default)]
pub struct Jobs(Mutex<BTreeMap<ServerName, Job>>);

/// The server has unfinished work.
#[derive(Debug, PartialEq, Eq)]
pub struct Busy;

impl Jobs {
    /// Notes the start of a job, in place of one that failed.
    pub fn begin(&self, name: &ServerName, job: Job) -> Result<(), Busy> {
        let mut jobs = lock(&self.0);
        if jobs.get(name).is_some_and(Job::is_running) {
            return Err(Busy);
        }
        jobs.insert(name.clone(), job);
        Ok(())
    }

    /// Notes what a running job does now.
    pub fn update(&self, name: &ServerName, now: Now) {
        if let Some(job) = lock(&self.0).get_mut(name) {
            job.now = now;
        }
    }

    /// Forgets a job that is done or was dismissed.
    pub fn forget(&self, name: &ServerName) {
        lock(&self.0).remove(name);
    }

    /// Every job as it is now.
    pub fn all(&self) -> BTreeMap<ServerName, Job> {
        lock(&self.0).clone()
    }

    /// Whether any job is still running.
    pub fn any_running(&self) -> bool {
        lock(&self.0).values().any(Job::is_running)
    }
}

impl Job {
    /// Whether the work goes on.
    pub fn is_running(&self) -> bool {
        !matches!(self.now, Now::Failed(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_does_one_thing_at_a_time() {
        let jobs = Jobs::default();
        let name: ServerName = "a".parse().unwrap();
        let job = |now| Job { now, wanted: None };
        assert_eq!(jobs.begin(&name, job(Now::Starting)), Ok(()));
        assert_eq!(jobs.begin(&name, job(Now::Stopping)), Err(Busy));
        assert!(jobs.any_running());

        jobs.update(&name, Now::Failed("because".to_owned()));
        assert!(!jobs.any_running());
        assert_eq!(jobs.begin(&name, job(Now::Stopping)), Ok(()));
        jobs.forget(&name);
        assert!(jobs.all().is_empty());
    }
}
