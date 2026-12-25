//! Pairing with another device step by step, for whatever shows these steps to the user: the
//! dashboard, or the app on a phone. There is only one pairing at a time.

use std::{
    error::Error,
    fmt,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

use sayw_net::{
    code::PairingCode,
    device::DeviceName,
    identity::ThisDevice,
    pairing::{CheckNumber, LIFETIME, Met, Offer, join},
};
use serde::Serialize;
use tokio::{
    sync::oneshot,
    task::{AbortHandle, spawn_blocking},
};

use crate::{
    link::{Devices, DevicesError},
    report,
};

/// Asks for the number that a device shows before it is let in. Copying it proves that
/// it's that device which is asking, and a hasty "yes" wouldn't.
#[derive(Debug)]
pub struct Question {
    number: String,
    tries_left: usize,
}

/// What follows from a number that the user has typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Let the device in.
    Allowed,
    /// Ask again.
    TryAgain,
    /// Turn it away.
    Refused,
}

impl Question {
    /// How often the user can mistype it.
    const TRIES: usize = 3;

    /// Asks for this number.
    pub fn new(number: CheckNumber) -> Self {
        Self {
            number: number.to_string(),
            tries_left: Self::TRIES,
        }
    }

    /// Compares what the user has typed.
    pub fn check(&mut self, typed: &str) -> Verdict {
        let Some(tries_left) = self.tries_left.checked_sub(1) else {
            return Verdict::Refused;
        };
        self.tries_left = tries_left;
        match (typed.trim() == self.number, tries_left) {
            (true, _) => Verdict::Allowed,
            (false, 0) => Verdict::Refused,
            (false, _) => Verdict::TryAgain,
        }
    }
}

/// What the user sees of a pairing.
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
pub struct Pairing {
    devices: Arc<Devices>,
    now: Now,
}

/// How far it is.
#[derive(Debug, Default)]
struct Now(Mutex<State>);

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
enum Task {
    /// The user types the number that it shows.
    TypeNumber(Question),
    /// The user agrees.
    Agree,
}

/// Why it doesn't count what the user says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotAccepted {
    /// Nobody waits for it now.
    NotAsked,
    /// The user has pressed the button too soon, which isn't a wrong number.
    NoNumber,
    /// The other device shows another one.
    WrongNumber,
}

impl fmt::Display for NotAccepted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotAsked => "no device is waiting for this any more",
            Self::NoNumber => "type the number that the other device shows",
            Self::WrongNumber => "that isn't the number that the other device shows",
        })
    }
}

impl Error for NotAccepted {}

impl Pairing {
    /// Remembers the devices that are paired from now on here.
    pub fn new(devices: Arc<Devices>) -> Self {
        Self {
            devices,
            now: Now::default(),
        }
    }

    /// Where the pairing stands.
    pub fn step(&self) -> Step {
        self.now.step()
    }

    /// Starts a pairing in place of any earlier one: with the device that made this code, or
    /// with one that uses the code which this one makes. Needs the runtime around it.
    pub fn begin(self: &Arc<Self>, code: Option<PairingCode>) {
        self.now.begin(|pairing| {
            let worker = Arc::clone(self);
            let work = async move {
                let step = match worker.meet(pairing, code).await {
                    Ok(name) => Step::Paired { name },
                    Err(error) => Step::Failed {
                        problem: report::sentence(&error.to_string()),
                    },
                };
                worker.now.update(pairing, step);
            };
            tokio::spawn(work).abort_handle()
        });
    }

    /// Passes on the number that the user has typed. If that ends the pairing, the step says
    /// so.
    pub fn type_number(&self, typed: &str) -> Result<(), NotAccepted> {
        self.now.type_number(typed)
    }

    /// Passes on that the user agrees. This never stands in for a number.
    pub fn agree(&self) -> Result<(), NotAccepted> {
        self.now.agree()
    }

    /// Ends the pairing, or forgets how it ended.
    pub fn end(&self) {
        self.now.end();
    }

    async fn meet(
        &self,
        pairing: u64,
        code: Option<PairingCode>,
    ) -> Result<DeviceName, DevicesError> {
        let me = self.devices.this_device()?;
        let met = match code {
            Some(code) => self.meet_host(pairing, &me, &code).await?,
            None => self.meet_guest(pairing, &me).await?,
        };
        let devices = Arc::clone(&self.devices);
        let added = spawn_blocking(move || devices.add(met)).await;
        added.map_or_else(
            |error| Err(DevicesError::Other(error.into())),
            |added| Ok(added?.name),
        )
    }

    async fn meet_guest(&self, pairing: u64, me: &ThisDevice) -> Result<Met, DevicesError> {
        let offer = Offer::new(me, self.devices.networks(), LIFETIME).await?;
        let code = offer.code().to_string();
        self.now.update(pairing, Step::Offering { code });
        let guest = offer.guest().await?;
        let name = guest.name().clone();
        let asking = Step::Asking { name: name.clone() };
        let task = Task::TypeNumber(Question::new(guest.number()));
        if self.now.ask(pairing, asking, task).await != Ok(true) {
            guest.refuse().await;
            return Err(DevicesError::NotAllowed(name));
        }
        self.now.update(pairing, Step::Matched { name });
        Ok(guest.allow().await?)
    }

    async fn meet_host(
        &self,
        pairing: u64,
        me: &ThisDevice,
        code: &PairingCode,
    ) -> Result<Met, DevicesError> {
        let host = join(me, code, self.devices.networks()).await?;
        let (name, number) = (host.name().clone(), host.number().to_string());
        let showing = Step::Showing {
            name: name.clone(),
            number: number.clone(),
        };
        self.now.update(pairing, showing);
        let invitation = host.agreed().await?;
        let confirming = Step::Confirming {
            name: name.clone(),
            number,
        };
        if self.now.ask(pairing, confirming, Task::Agree).await != Ok(true) {
            invitation.refuse().await;
            return Err(DevicesError::NotAllowed(name));
        }
        Ok(invitation.allow().await?)
    }
}

impl Now {
    fn lock(&self) -> MutexGuard<'_, State> {
        // If another thread failed while holding it, the state is still complete, because
        // every change here is a single step.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn step(&self) -> Step {
        let state = self.lock();
        let current = state.current.as_ref();
        current.map_or(Step::None, |current| current.step.clone())
    }

    /// Starts a pairing in place of any earlier one. `work` gets a number to report with.
    fn begin(&self, work: impl FnOnce(u64) -> AbortHandle) {
        self.end();
        let mut state = self.lock();
        state.number = state.number.wrapping_add(1);
        let work = work(state.number);
        state.current = Some(Current {
            step: Step::Connecting,
            task: None,
            work,
        });
    }

    /// Notes how far a pairing is, unless it isn't the current one any more.
    fn update(&self, pairing: u64, step: Step) {
        let mut state = self.lock();
        if state.number == pairing
            && let Some(current) = &mut state.current
        {
            current.step = step;
        }
    }

    /// Asks the user about a device. The answer is whether to let it in, and never comes
    /// if this isn't the current pairing any more.
    fn ask(&self, pairing: u64, step: Step, task: Task) -> oneshot::Receiver<bool> {
        let (answer, answered) = oneshot::channel();
        let mut state = self.lock();
        if state.number == pairing
            && let Some(current) = &mut state.current
        {
            current.step = step;
            current.task = Some((task, answer));
        }
        answered
    }

    fn type_number(&self, typed: &str) -> Result<(), NotAccepted> {
        let mut state = self.lock();
        let current = state.current.as_mut().ok_or(NotAccepted::NotAsked)?;
        let Some((Task::TypeNumber(question), _)) = &mut current.task else {
            return Err(NotAccepted::NotAsked);
        };
        if typed.trim().is_empty() {
            return Err(NotAccepted::NoNumber);
        }
        match question.check(typed) {
            Verdict::TryAgain => return Err(NotAccepted::WrongNumber),
            verdict => current.answer(verdict == Verdict::Allowed),
        }
        Ok(())
    }

    fn agree(&self) -> Result<(), NotAccepted> {
        let mut state = self.lock();
        let current = state.current.as_mut().ok_or(NotAccepted::NotAsked)?;
        let Some((Task::Agree, _)) = current.task else {
            return Err(NotAccepted::NotAsked);
        };
        current.answer(true);
        Ok(())
    }

    fn end(&self) {
        let Some(current) = self.lock().current.take() else {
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

    #[test]
    fn only_the_right_number_lets_a_device_in() {
        let question = || Question {
            number: "0042".to_owned(),
            tries_left: Question::TRIES,
        };
        assert_eq!(question().check("0042"), Verdict::Allowed);
        assert_eq!(question().check(" 0042 \n"), Verdict::Allowed);
        for wrong in ["42", "00420", "y", "", "0 0 4 2"] {
            let mut question = question();
            assert_eq!(question.check(wrong), Verdict::TryAgain, "{wrong:?}");
            assert_eq!(question.check(wrong), Verdict::TryAgain);
            assert_eq!(question.check(wrong), Verdict::Refused);
            // Even the right number comes too late now.
            assert_eq!(question.check("0042"), Verdict::Refused);
        }
        let mut question = question();
        question.check("4242");
        assert_eq!(question.check("0042"), Verdict::Allowed);
    }

    fn nothing() -> AbortHandle {
        tokio::spawn(std::future::pending::<()>()).abort_handle()
    }

    #[tokio::test]
    async fn a_pairing_that_was_replaced_changes_nothing_any_more() {
        let pairing = Now::default();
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
        let pairing = Now::default();
        let work = tokio::spawn(std::future::pending::<()>());
        pairing.begin(|_| work.abort_handle());
        for typed in ["0000", ""] {
            assert_eq!(pairing.type_number(typed), Err(NotAccepted::NotAsked));
        }
        assert_eq!(pairing.agree(), Err(NotAccepted::NotAsked));
        pairing.end();
        assert!(work.await.unwrap_err().is_cancelled());
    }

    /// Pressing the button too soon must not use up a try.
    #[tokio::test]
    async fn only_a_number_can_be_wrong() {
        let pairing = Now::default();
        let mut number = 0;
        pairing.begin(|pairing| {
            number = pairing;
            nothing()
        });
        let name: DeviceName = "phone".parse().unwrap();
        let question = Question {
            number: "0042".to_owned(),
            tries_left: Question::TRIES,
        };
        let asking = Step::Asking { name };
        let answer = pairing.ask(number, asking, Task::TypeNumber(question));
        for typed in ["", " ", "4242", "", "4243", "\n"] {
            let expected = if typed.trim().is_empty() {
                NotAccepted::NoNumber
            } else {
                NotAccepted::WrongNumber
            };
            assert_eq!(pairing.type_number(typed), Err(expected), "{typed:?}");
        }
        assert_eq!(pairing.agree(), Err(NotAccepted::NotAsked));
        assert_eq!(pairing.type_number("0042"), Ok(()));
        assert_eq!(answer.await, Ok(true));
        assert_eq!(pairing.type_number("0042"), Err(NotAccepted::NotAsked));
    }
}
