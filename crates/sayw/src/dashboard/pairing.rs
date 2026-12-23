//! Pairing with another device from the page. One pairing at a time.

use std::sync::Mutex;

use sayw_net::device::DeviceName;
use serde::Serialize;
use tokio::{sync::oneshot, task::AbortHandle};

use super::lock;
use crate::link::{Question, Verdict};

/// What the page shows about a pairing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "step", rename_all = "snake_case")]
pub enum Step {
    /// There is no pairing.
    None,
    /// This device gets ready, or looks for the other one.
    Connecting,
    /// It waits for a device that uses this code.
    Offering {
        /// The code, for the user to carry over.
        code: String,
    },
    /// A device has used the code. The user has to type its number here.
    Asking {
        /// What the device calls itself.
        name: DeviceName,
    },
    /// That was the right number. The user has to agree on the other device as well.
    Matched {
        /// What the device calls itself.
        name: DeviceName,
    },
    /// The user has to type this number on the other device.
    Showing {
        /// What the device calls itself.
        name: DeviceName,
        /// The number.
        number: String,
    },
    /// The other device says that the number was right. The user has to see whether it
    /// really says so there, and agree here.
    Confirming {
        /// What the device calls itself.
        name: DeviceName,
        /// The number.
        number: String,
    },
    /// They are paired.
    Paired {
        /// What this device calls the other one.
        name: DeviceName,
    },
    /// They aren't.
    Failed {
        /// The reason, as a sentence.
        problem: String,
    },
}

/// The current pairing, if there is one.
#[derive(Debug, Default)]
pub struct Pairing(Mutex<State>);

#[derive(Debug, Default)]
struct State {
    /// Tells the current pairing apart from earlier ones, which may not have ended yet.
    number: u64,
    current: Option<Current>,
}

#[derive(Debug)]
struct Current {
    step: Step,
    /// What the user has to do now, and who waits for it.
    task: Option<(Task, oneshot::Sender<bool>)>,
    work: AbortHandle,
}

/// What lets a device in.
#[derive(Debug)]
pub enum Task {
    /// The user types the number that it shows.
    TypeNumber(Question),
    /// The user agrees.
    Agree,
}

/// The user isn't asked for this now.
#[derive(Debug, PartialEq, Eq)]
pub struct NotAsking;

impl Pairing {
    /// Where the pairing stands.
    pub fn step(&self) -> Step {
        let state = lock(&self.0);
        let current = state.current.as_ref();
        current.map_or(Step::None, |current| current.step.clone())
    }

    /// Starts a pairing in place of any earlier one. `work` gets a number to report with.
    pub fn begin(&self, work: impl FnOnce(u64) -> AbortHandle) {
        self.end();
        let mut state = lock(&self.0);
        state.number = state.number.wrapping_add(1);
        let work = work(state.number);
        state.current = Some(Current {
            step: Step::Connecting,
            task: None,
            work,
        });
    }

    /// Notes how far a pairing is, unless it isn't the current one any more.
    pub fn update(&self, pairing: u64, step: Step) {
        let mut state = lock(&self.0);
        if state.number == pairing
            && let Some(current) = &mut state.current
        {
            current.step = step;
        }
    }

    /// Asks the user about a device. The answer is whether to let it in, and never comes
    /// if this isn't the current pairing any more.
    pub fn ask(&self, pairing: u64, step: Step, task: Task) -> oneshot::Receiver<bool> {
        let (answer, answered) = oneshot::channel();
        let mut state = lock(&self.0);
        if state.number == pairing
            && let Some(current) = &mut state.current
        {
            current.step = step;
            current.task = Some((task, answer));
        }
        answered
    }

    /// Passes on the number that the user has typed.
    pub fn type_number(&self, typed: &str) -> Result<Verdict, NotAsking> {
        let mut state = lock(&self.0);
        let current = state.current.as_mut().ok_or(NotAsking)?;
        let Some((Task::TypeNumber(question), _)) = &mut current.task else {
            return Err(NotAsking);
        };
        let verdict = question.check(typed);
        if verdict != Verdict::TryAgain {
            current.answer(verdict == Verdict::Allowed);
        }
        Ok(verdict)
    }

    /// Passes on that the user agrees. This never stands in for a number.
    pub fn agree(&self) -> Result<(), NotAsking> {
        let mut state = lock(&self.0);
        let current = state.current.as_mut().ok_or(NotAsking)?;
        let Some((Task::Agree, _)) = current.task else {
            return Err(NotAsking);
        };
        current.answer(true);
        Ok(())
    }

    /// Ends the pairing, or forgets how it ended.
    pub fn end(&self) {
        let Some(current) = lock(&self.0).current.take() else {
            return;
        };
        match current.task {
            // It still tells the other device, and then ends by itself.
            Some((_, answer)) => {
                answer.send(false).ok();
            }
            None => current.work.abort(),
        }
    }
}

impl Current {
    fn answer(&mut self, is_let_in: bool) {
        if let Some((_, answer)) = self.task.take() {
            // If this fails, the pairing has just ended.
            answer.send(is_let_in).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn nothing() -> AbortHandle {
        tokio::spawn(std::future::pending::<()>()).abort_handle()
    }

    #[tokio::test]
    async fn a_pairing_that_was_replaced_changes_nothing_any_more() {
        let pairing = Pairing::default();
        assert_eq!(pairing.step(), Step::None);
        let mut numbers = Vec::new();
        for _ in 0..2 {
            pairing.begin(|number| {
                numbers.push(number);
                nothing()
            });
        }
        assert_eq!(pairing.step(), Step::Connecting);
        let name: DeviceName = "phone".parse().unwrap();
        let paired = Step::Paired { name };
        pairing.update(numbers[0], paired.clone());
        assert_eq!(pairing.step(), Step::Connecting);
        pairing.update(numbers[1], paired.clone());
        assert_eq!(pairing.step(), paired);
        pairing.end();
        assert_eq!(pairing.step(), Step::None);
        pairing.update(numbers[1], paired);
        assert_eq!(pairing.step(), Step::None);
    }

    #[tokio::test]
    async fn ending_a_pairing_stops_its_work() {
        let pairing = Pairing::default();
        let work = tokio::spawn(std::future::pending::<()>());
        pairing.begin(|_| work.abort_handle());
        assert_eq!(pairing.type_number("0000"), Err(NotAsking));
        assert_eq!(pairing.agree(), Err(NotAsking));
        pairing.end();
        assert!(work.await.unwrap_err().is_cancelled());
    }
}
