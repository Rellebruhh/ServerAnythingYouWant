//! Runs programs as children of this one and looks after them, on systems without systemd.
//! That is for Android, where an app has no other way.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs::{self, File},
    io,
    os::unix::process::ExitStatusExt,
    path::PathBuf,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use rustix::{
    io::retry_on_intr,
    process::{Pid, Signal, WaitId, WaitIdOptions, kill_process, waitid},
};

use crate::{
    ram_limit,
    unit::{State, Status},
};

/// The exit status of a program that has reported an error. It would only do that again.
const REPORTED_ERROR: i32 = 1;

/// What programs in Rust say if they get no more RAM.
const LACK_OF_RAM: &str = "memory allocation of ";

/// The thread that follows a program does very little.
const STACK_BYTES: usize = 256 << 10;

/// A program to run. It gets an input that ends together with this program, and has to end
/// then too.
#[derive(Debug, Clone)]
pub struct Task {
    /// The file of the program.
    pub program: PathBuf,
    /// What to tell it.
    pub arguments: Vec<OsString>,
    /// The file for its errors. It only holds those since it was started last.
    pub log: PathBuf,
    /// The file where it lets others in, if it does that. The file goes when it ends.
    pub door: Option<PathBuf>,
}

/// How much time programs get.
#[derive(Debug, Clone, Copy)]
struct Pace {
    /// To stop on their own, before they are killed.
    to_stop: Duration,
    /// To rest after a crash. That doubles with each further crash.
    first_pause: Duration,
    /// The longest rest. Whoever has worked for this long begins with the first one again.
    longest_pause: Duration,
}

impl Pace {
    /// How long a program rests after a crash. `last` was its rest before that, and it has
    /// `worked` for some time since then.
    fn pause(&self, last: Option<Duration>, worked: Duration) -> Duration {
        match last {
            Some(last) if worked < self.longest_pause => {
                last.saturating_mul(2).min(self.longest_pause)
            }
            _ => self.first_pause,
        }
    }
}

/// All programs that run like this. Each of them has a name.
#[derive(Debug)]
pub struct Children {
    all: Mutex<BTreeMap<String, Arc<Followed>>>,
    pace: Pace,
    starts: Arc<Starts>,
}

/// How often programs have started until now, whichever they were.
#[derive(Debug, Default)]
struct Starts {
    count: Mutex<u64>,
    changed: Condvar,
}

/// A program that has been started.
#[derive(Debug)]
struct Followed {
    now: Mutex<Now>,
    changed: Condvar,
}

/// What a program does now.
#[derive(Debug)]
struct Now {
    phase: Phase,
    /// Whether nobody has told it to stop.
    is_wanted: bool,
}

#[derive(Debug, Clone, Copy)]
enum Phase {
    Runs(Pid),
    /// It has crashed, and runs again soon.
    Rests,
    Ended(State),
}

impl Default for Children {
    fn default() -> Self {
        Self::with(Pace {
            to_stop: Duration::from_secs(5),
            first_pause: Duration::from_secs(1),
            longest_pause: Duration::from_secs(60),
        })
    }
}

impl Children {
    fn with(pace: Pace) -> Self {
        Self {
            all: Mutex::default(),
            pace,
            starts: Arc::default(),
        }
    }

    fn all(&self) -> MutexGuard<'_, BTreeMap<String, Arc<Followed>>> {
        self.all.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn find(&self, name: &str) -> Option<Arc<Followed>> {
        self.all().get(name).cloned()
    }

    /// Starts a program, and starts it again after each crash. An error that it reports is
    /// final, and so is a lack of RAM.
    ///
    /// # Errors
    ///
    /// Returns an error if there is one with this name already, or if it can't be run.
    pub fn start(&self, name: &str, task: Task) -> io::Result<()> {
        let mut all = self.all();
        if all.get(name).is_some_and(|followed| followed.is_on()) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let (child, process) = run(&task)?;
        let followed = Arc::new(Followed {
            now: Mutex::new(Now {
                phase: Phase::Runs(process),
                is_wanted: true,
            }),
            changed: Condvar::new(),
        });
        let (pace, same) = (self.pace, Arc::clone(&followed));
        let starts = Arc::clone(&self.starts);
        // If this fails, the program ends, because its input does.
        thread::Builder::new()
            .stack_size(STACK_BYTES)
            .spawn(move || same.follow(child, process, &task, pace, &starts))?;
        all.insert(name.to_owned(), followed);
        // Whoever learns of it can ask about it at once.
        drop(all);
        self.starts.add_one();
        Ok(())
    }

    /// Waits until more programs have started than this, also if one only started again after
    /// a crash. Returns how many it are by now.
    #[must_use]
    pub fn wait_for_start(&self, more_than: u64) -> u64 {
        let count = self.starts.lock();
        let changed = &self.starts.changed;
        let count = changed.wait_while(count, |count| *count <= more_than);
        *count.unwrap_or_else(PoisonError::into_inner)
    }

    /// Tells a program to stop, without waiting for that. [`Self::stop`] says whether it has
    /// worked.
    pub fn begin_to_stop(&self, name: &str) {
        if let Some(followed) = self.find(name) {
            followed.begin_to_stop();
        }
    }

    /// Stops a program. Stopping one that isn't running is fine.
    ///
    /// # Errors
    ///
    /// Returns an error if the system can't end it.
    pub fn stop(&self, name: &str) -> io::Result<()> {
        let Some(followed) = self.find(name) else {
            return Ok(());
        };
        followed.begin_to_stop();
        if followed.ends_within(self.pace.to_stop) {
            return Ok(());
        }
        followed.send(Signal::KILL);
        if followed.ends_within(self.pace.to_stop) {
            Ok(())
        } else {
            Err(io::ErrorKind::TimedOut.into())
        }
    }

    /// Stops every program whose name fits.
    ///
    /// # Errors
    ///
    /// Returns an error if the system can't end one of them. The others have ended even so.
    pub fn stop_all(&self, fits: impl Fn(&str) -> bool) -> io::Result<()> {
        let names: Vec<_> = self.all().keys().cloned().collect();
        let fitting = names.iter().filter(|name| fits(name));
        fitting
            .map(|name| self.stop(name))
            .fold(Ok(()), Result::and)
    }

    /// Whether a program whose name fits is running now, and not only about to run again.
    pub fn is_any_running(&self, fits: impl Fn(&str) -> bool) -> bool {
        let runs = |followed: &Followed| matches!(followed.now().phase, Phase::Runs(_));
        let all = self.all();
        all.iter()
            .any(|(name, followed)| fits(name) && runs(followed))
    }

    /// Clears what is left of a program that isn't running, such as its failure.
    pub fn forget(&self, name: &str) {
        self.all()
            .retain(|other, followed| other != name || followed.is_on());
    }

    /// Reports whether a program is running and how much RAM it uses. One that is about to run
    /// again after a crash counts as running.
    #[must_use]
    pub fn status(&self, name: &str) -> Status {
        let phase = self.find(name).map(|followed| followed.now().phase);
        let (state, process) = match phase {
            Some(Phase::Runs(process)) => (State::Running, Some(process)),
            Some(Phase::Rests) => (State::Running, None),
            Some(Phase::Ended(state)) => (state, None),
            None => (State::Stopped, None),
        };
        let process = process.map(|process| process.as_raw_nonzero().get().unsigned_abs());
        Status {
            state,
            ram_used_bytes: process.and_then(ram_limit::used_by).unwrap_or(0),
            ram_limit_bytes: None,
            control_group: String::new(),
            process,
        }
    }
}

impl Starts {
    fn lock(&self) -> MutexGuard<'_, u64> {
        self.count.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn add_one(&self) {
        let mut count = self.lock();
        *count = count.saturating_add(1);
        self.changed.notify_all();
    }
}

impl Followed {
    fn now(&self) -> MutexGuard<'_, Now> {
        self.now.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn is_on(&self) -> bool {
        !matches!(self.now().phase, Phase::Ended(_))
    }

    fn begin_to_stop(&self) {
        self.now().is_wanted = false;
        self.changed.notify_all();
        self.send(Signal::TERM);
    }

    fn send(&self, signal: Signal) {
        // As long as this is locked, no other program can get its number.
        if let Phase::Runs(process) = self.now().phase {
            kill_process(process, signal).ok();
        }
    }

    fn ends_within(&self, patience: Duration) -> bool {
        let is_on = |now: &mut Now| !matches!(now.phase, Phase::Ended(_));
        let waited = self
            .changed
            .wait_timeout_while(self.now(), patience, is_on)
            .unwrap_or_else(PoisonError::into_inner);
        !waited.1.timed_out()
    }

    /// Follows a program until it is off for good.
    fn follow(&self, child: Child, process: Pid, task: &Task, pace: Pace, starts: &Starts) {
        let mut running = Some((child, process));
        let mut pause = None;
        loop {
            let started = Instant::now();
            if let Some((_, process)) = &running {
                wait_for(*process);
            }
            let mut now = self.now();
            let end = running.take().map(|(mut child, _)| child.wait());
            // Before anyone can learn that it has ended.
            close_door(task);
            let end = match end {
                Some(Ok(status)) => end_of(status, task),
                // It couldn't run, or the system doesn't say what has become of it.
                Some(Err(_)) | None => None,
            };
            // Whatever happens to it then, it was meant to stop.
            let end = if now.is_wanted {
                end
            } else {
                Some(State::Stopped)
            };
            now.phase = end.map_or(Phase::Rests, Phase::Ended);
            if end.is_some() {
                self.changed.notify_all();
                return;
            }
            let rest = pace.pause(pause, started.elapsed());
            pause = Some(rest);
            let rested = self
                .changed
                .wait_timeout_while(now, rest, |now| now.is_wanted);
            now = rested.unwrap_or_else(PoisonError::into_inner).0;
            if now.is_wanted
                && let Ok((child, process)) = run(task)
            {
                now.phase = Phase::Runs(process);
                running = Some((child, process));
                drop(now);
                starts.add_one();
            }
        }
    }
}

fn run(task: &Task) -> io::Result<(Child, Pid)> {
    // Left behind if an earlier run was cut short.
    close_door(task);
    let child = Command::new(&task.program)
        .args(&task.arguments)
        // It ends with this program, even if that is killed.
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(File::create(&task.log)?)
        .spawn()?;
    let process = Pid::from_child(&child);
    Ok((child, process))
}

fn close_door(task: &Task) {
    if let Some(door) = &task.door {
        fs::remove_file(door).ok();
    }
}

/// Waits until a child has ended, but doesn't clear it away yet. Until then, its number stays
/// its own.
fn wait_for(process: Pid) {
    let only_look = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT;
    retry_on_intr(|| waitid(WaitId::Pid(process), only_look)).ok();
}

/// What has become of a program that has ended, or `None` if it has crashed.
fn end_of(status: ExitStatus, task: &Task) -> Option<State> {
    let abort = Some(Signal::ABORT.as_raw());
    match status.code() {
        Some(0) => Some(State::Stopped),
        Some(REPORTED_ERROR) => Some(State::Failed),
        None if status.signal() == abort => {
            // Android ends programs without a word if they get no more RAM.
            let log = fs::read_to_string(&task.log).unwrap_or_default();
            let is_lack = log.is_empty() || log.contains(LACK_OF_RAM);
            is_lack.then_some(State::RanOutOfRam)
        }
        _ => None,
    }
}

#[cfg(test)]
#[allow(
    clippy::arithmetic_side_effects,
    reason = "a wrong sum in a test only fails the test"
)]
mod tests {
    use std::{fs, io::ErrorKind, path::Path, thread, time::Instant};

    use rustix::{
        fs::{CWD, Mode, mkfifoat},
        process::{Resource, Rlimit, getrlimit, setrlimit},
    };
    use tempfile::TempDir;

    use super::*;

    const PACE: Pace = Pace {
        to_stop: Duration::from_millis(500),
        first_pause: Duration::from_millis(20),
        longest_pause: Duration::from_millis(200),
    };

    /// One program, which is a script. It gets a folder as its first argument.
    struct Script {
        children: Children,
        folder: TempDir,
    }

    impl Script {
        fn with(pace: Pace) -> Self {
            // Keeps the system from reporting the crashes here. The kernel hands over none
            // from programs with this limit.
            let maximum = getrlimit(Resource::Core).maximum;
            let current = Some(1);
            setrlimit(Resource::Core, Rlimit { current, maximum }).ok();
            Self {
                children: Children::with(pace),
                folder: tempfile::tempdir().unwrap(),
            }
        }

        fn run(&self, script: &str) -> io::Result<()> {
            let folder = self.folder.path();
            let task = Task {
                program: "sh".into(),
                arguments: vec!["-c".into(), script.into(), "sh".into(), folder.into()],
                log: folder.join("log"),
                door: Some(folder.join("door")),
            };
            self.children.start("test", task)
        }

        fn status(&self) -> Status {
            self.children.status("test")
        }

        fn read(&self, file: &str) -> String {
            fs::read_to_string(self.folder.path().join(file)).unwrap_or_default()
        }

        /// How often it has run, if it notes that.
        fn runs(&self) -> usize {
            self.read("runs").lines().count()
        }

        fn wait_until(&self, what: impl Fn(&Self) -> bool) {
            let started = Instant::now();
            while !what(self) {
                let (status, log) = (self.status(), self.read("log"));
                assert!(started.elapsed().as_secs() < 10, "{status:?}: {log}");
                thread::sleep(Duration::from_millis(5));
            }
        }
    }

    impl Drop for Script {
        fn drop(&mut self) {
            self.children.stop("test").ok();
        }
    }

    fn is_alive(process: u32) -> bool {
        Path::new(&format!("/proc/{process}")).exists()
    }

    #[test]
    fn a_program_runs_until_it_is_stopped() {
        let script = Script::with(PACE);
        assert_eq!(script.status().state, State::Stopped);
        script.children.stop("test").unwrap();

        script.run("exec sleep 100").unwrap();
        let status = script.status();
        assert_eq!(status.state, State::Running);
        let process = status.process.unwrap();
        assert!(is_alive(process));
        script.wait_until(|script| script.status().ram_used_bytes > 0);

        script.children.stop("test").unwrap();
        let status = script.status();
        assert_eq!((status.state, status.process), (State::Stopped, None));
        assert!(!is_alive(process));
    }

    #[test]
    fn a_name_belongs_to_one_program_at_a_time() {
        let script = Script::with(PACE);
        script.run("exec sleep 100").unwrap();
        let first = script.status().process;
        let error = script.run("exec sleep 100").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::AlreadyExists);
        assert_eq!(script.status().process, first);

        script.children.stop("test").unwrap();
        script.run("exec sleep 100").unwrap();
        assert_ne!(script.status().process, first);
    }

    #[test]
    fn programs_of_one_kind_stop_together() {
        let children = Children::with(PACE);
        let folder = tempfile::tempdir().unwrap();
        let names = ["site-1", "link", "site-2"];
        for name in names {
            let task = Task {
                program: "sleep".into(),
                arguments: vec!["100".into()],
                log: folder.path().join(name),
                door: None,
            };
            children.start(name, task).unwrap();
        }
        let running = || names.map(|name| children.status(name).state == State::Running);
        assert_eq!(running(), [true; 3]);
        children.stop_all(|name| name.starts_with("site-")).unwrap();
        assert_eq!(running(), [false, true, false]);
        assert!(children.is_any_running(|_| true));
        assert!(!children.is_any_running(|name| name.starts_with("site-")));
        children.stop_all(|_| true).unwrap();
        assert_eq!(running(), [false; 3]);
        assert!(!children.is_any_running(|_| true));
    }

    #[test]
    fn whoever_waits_for_a_program_learns_when_it_starts() {
        let script = Script::with(PACE);
        thread::scope(|scope| {
            let waits = scope.spawn(|| script.children.wait_for_start(0));
            thread::sleep(PACE.first_pause);
            assert!(!waits.is_finished(), "there is no program yet");
            // It crashes once.
            let crashes =
                "[ -e \"$1/runs\" ] || { echo > \"$1/runs\"; kill -KILL $$; }; read never";
            script.run(crashes).unwrap();
            assert_eq!(waits.join().unwrap(), 1);
        });
        assert_eq!(script.children.wait_for_start(1), 2);
        assert_eq!(script.children.wait_for_start(0), 2, "that is over already");
        assert!(script.status().process.is_some());
    }

    #[test]
    fn a_program_that_does_not_stop_is_killed() {
        let script = Script::with(PACE);
        script
            .run("trap '' TERM; echo > \"$1/ready\"; read never")
            .unwrap();
        script.wait_until(|script| !script.read("ready").is_empty());
        let process = script.status().process.unwrap();

        let started = Instant::now();
        script.children.begin_to_stop("test");
        assert!(started.elapsed() < PACE.to_stop / 2, "it waits");
        assert!(is_alive(process));
        script.children.stop("test").unwrap();
        assert!(started.elapsed() >= PACE.to_stop, "it got too little time");
        assert_eq!(script.status().state, State::Stopped);
        assert!(!is_alive(process));
    }

    #[test]
    fn a_program_that_cannot_run_is_reported() {
        let children = Children::with(PACE);
        let folder = tempfile::tempdir().unwrap();
        let task = Task {
            program: "/nope/sayw".into(),
            arguments: Vec::new(),
            log: folder.path().join("log"),
            door: None,
        };
        let error = children.start("test", task).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
        assert_eq!(children.status("test").state, State::Stopped);
    }

    /// Longer than it would take to run again a few times.
    fn stays(script: &Script, state: State) {
        thread::sleep(PACE.first_pause * 10);
        assert_eq!((script.status().state, script.runs()), (state, 1));
    }

    #[test]
    fn an_error_that_a_program_reports_is_final() {
        let script = Script::with(PACE);
        script
            .run("echo >> \"$1/runs\"; echo reason >&2; exit 1")
            .unwrap();
        script.wait_until(|script| script.status().state == State::Failed);
        stays(&script, State::Failed);
        assert_eq!(script.read("log"), "reason\n");

        // That is so until the user doesn't care any more.
        script.children.stop("test").unwrap();
        assert_eq!(script.status().state, State::Failed);
        script.children.forget("test");
        assert_eq!(script.status().state, State::Stopped);
    }

    #[test]
    fn a_program_may_end() {
        let script = Script::with(PACE);
        script.run("echo >> \"$1/runs\"").unwrap();
        script.wait_until(|script| script.status().state != State::Running);
        stays(&script, State::Stopped);
    }

    #[test]
    fn a_program_runs_again_after_a_crash() {
        const CRASHES: &str = "echo >> \"$1/runs\"\n\
                               runs=$(wc -l < \"$1/runs\")\n\
                               echo run $runs >&2\n\
                               case $((runs)) in\n\
                               1) kill -KILL $$;;\n\
                               2) kill -ABRT $$;;\n\
                               3) exit 101;;\n\
                               esac\n\
                               read never";
        let script = Script::with(PACE);
        let started = Instant::now();
        script.run(CRASHES).unwrap();
        script.wait_until(|script| {
            assert_eq!(script.status().state, State::Running);
            script.read("log").contains('4')
        });
        // The pauses get longer.
        assert!(started.elapsed() >= PACE.first_pause * (1 + 2 + 4));
        assert_eq!(script.read("log").trim(), "run 4");
        assert!(script.status().process.is_some());
        script.children.forget("test");
        assert_eq!(script.status().state, State::Running);
    }

    #[test]
    fn the_pauses_have_an_end() {
        let pace = Children::default().pace;
        let mut last = None;
        let pauses = [(); 9].map(|()| {
            last = Some(pace.pause(last, Duration::from_secs(59)));
            last.unwrap().as_secs()
        });
        assert_eq!(pauses, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        let after_work = pace.pause(last, Duration::from_secs(60));
        assert_eq!(after_work.as_secs(), 1);
    }

    /// Whoever sees the file expects that somebody opens there.
    #[test]
    fn a_door_is_only_there_while_its_program_runs() {
        let script = Script::with(Pace {
            first_pause: Duration::from_secs(100),
            ..PACE
        });
        let [door, pipe] = ["door", "pipe"].map(|file| script.folder.path().join(file));
        mkfifoat(CWD, &pipe, Mode::RWXU).unwrap();
        // Left behind by an earlier program that was cut short.
        fs::write(&door, "old").unwrap();
        for end in ["exit 0", "exit 1", "kill -KILL $$", "read never"] {
            script
                .run(&format!(
                    "[ -e \"$1/door\" ] && exit 1
                     echo new > \"$1/door\"
                     read go < \"$1/pipe\"
                     {end}"
                ))
                .unwrap();
            script.wait_until(|script| script.read("door") == "new\n");
            fs::write(&pipe, "\n").unwrap();
            if end == "read never" {
                script.children.stop("test").unwrap();
            }
            script.wait_until(|script| script.status().process.is_none());
            assert!(!door.exists(), "{end}");
            script.children.stop("test").unwrap();
            script.children.forget("test");
        }
    }

    #[test]
    fn a_program_can_be_stopped_before_it_runs_again() {
        let script = Script::with(Pace {
            first_pause: Duration::from_secs(100),
            ..PACE
        });
        script.run("echo >> \"$1/runs\"; kill -KILL $$").unwrap();
        script.wait_until(|script| script.status().process.is_none());
        assert_eq!(script.status().state, State::Running);
        assert!(!script.children.is_any_running(|_| true));
        let started = Instant::now();
        script.children.stop("test").unwrap();
        assert!(started.elapsed() < PACE.to_stop);
        assert_eq!((script.status().state, script.runs()), (State::Stopped, 1));
    }

    #[test]
    fn a_program_that_needs_too_much_ram_does_not_run_again() {
        for last_words in ["", "memory allocation of 123 bytes failed"] {
            let script = Script::with(PACE);
            script
                .run(&format!(
                    "echo >> \"$1/runs\"
                     printf '{last_words}' >&2
                     kill -ABRT $$"
                ))
                .unwrap();
            script.wait_until(|script| script.status().state != State::Running);
            stays(&script, State::RanOutOfRam);
        }
    }
}
