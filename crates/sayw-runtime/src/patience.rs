//! How long a server may take to answer for the first time.

use std::{
    fs,
    path::Path,
    time::{Duration, Instant},
};

use rustix::param::page_size;

/// How long a server may take to answer for the first time.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    /// It has this long in any case.
    pub least: Duration,
    /// And up to this, as long as it is busy. The first start of some apps takes minutes on a
    /// small board.
    pub most: Duration,
}

impl Patience {
    /// The same time for every server, whether it is busy or not.
    #[must_use]
    pub const fn of(time: Duration) -> Self {
        Self {
            least: time,
            most: time,
        }
    }

    /// Whether to go on waiting for a server that may use this much RAM and still hasn't
    /// answered.
    fn lasts(self, seen: &[Seen], ram_bytes: u64) -> bool {
        let Some(now) = seen.last().filter(|now| now.time > self.least) else {
            return true;
        };
        let lately = self.lately(seen);
        // One that lacks RAM is busy too, but hardly gets any further.
        let most = if lately.lacks(ram_bytes) {
            self.most.min(self.least.saturating_mul(2))
        } else {
            self.most
        };
        now.time <= most && lately.is_busy()
    }

    /// What a server has done in half of the least time. That is long enough to tell.
    fn lately(self, seen: &[Seen]) -> Seen {
        let half = self.least.checked_div(2).unwrap_or_default();
        let now = seen.last().copied().unwrap_or_default();
        let until_now = seen.iter().rev().map(|before| now.since(*before));
        let mut long_enough = until_now.filter(|lately| lately.time >= half);
        long_enough.next().unwrap_or_default()
    }
}

/// A server that has just started and hasn't answered yet.
#[derive(Debug)]
pub(crate) struct Start<'a> {
    patience: Patience,
    /// The folder where the kernel reports on it.
    group: &'a Path,
    ram_bytes: u64,
    begin: Instant,
    seen: Vec<Seen>,
}

impl<'a> Start<'a> {
    pub(crate) fn new(patience: Patience, group: &'a Path, ram_bytes: u64) -> Self {
        let begin = Instant::now();
        let seen = vec![Seen::read(group, Duration::ZERO)];
        Self {
            patience,
            group,
            ram_bytes,
            begin,
            seen,
        }
    }

    /// Whether to go on waiting after it hasn't answered once more.
    pub(crate) fn may_still_answer(&mut self) -> bool {
        let now = Seen::read(self.group, self.begin.elapsed());
        self.seen.push(now);
        self.patience.lasts(&self.seen, self.ram_bytes)
    }

    /// Whether more RAM would help it.
    pub(crate) fn lacks_ram(&self) -> bool {
        self.patience.lately(&self.seen).lacks(self.ram_bytes)
    }

    /// How long to wait before asking again.
    pub(crate) fn pause(&self) -> Duration {
        pause(self.begin.elapsed())
    }
}

/// What the kernel has counted for a server, since its start or only lately.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Seen {
    /// In how much time.
    time: Duration,
    /// How long it has used a processor or waited for the disk.
    busy: Duration,
    /// Bytes of files that it has read again, because there was no room to keep them.
    again: u64,
}

impl Seen {
    /// Reads it from the folder of the server's group. Not every kernel counts all of it.
    fn read(group: &Path, time: Duration) -> Self {
        let total = |file: &str, kind: &str| -> u64 {
            let text = fs::read_to_string(group.join(file)).unwrap_or_default();
            let line = text.lines().find_map(|line| line.strip_prefix(kind));
            let number = line.and_then(|line| line.rsplit([' ', '=']).next()?.parse().ok());
            number.unwrap_or_default()
        };
        let works = total("cpu.stat", "usage_usec ");
        let waits = total("io.pressure", "some ");
        let pages = total("memory.stat", "workingset_refault_file ");
        let page_bytes = u64::try_from(page_size()).unwrap_or_default();
        Self {
            time,
            busy: Duration::from_micros(works.saturating_add(waits)),
            again: pages.saturating_mul(page_bytes),
        }
    }

    fn since(self, before: Self) -> Self {
        Self {
            time: self.time.saturating_sub(before.time),
            busy: self.busy.saturating_sub(before.busy),
            again: self.again.saturating_sub(before.again),
        }
    }

    fn is_busy(self) -> bool {
        self.busy.saturating_mul(10) >= self.time
    }

    /// Whether it has replaced everything in its RAM again and again.
    fn lacks(self, ram_bytes: u64) -> bool {
        self.again >= ram_bytes.saturating_mul(2)
    }
}

/// How long to wait before asking a server again that has started this long ago. Asking is
/// work as well, which a small board should rather do for the server.
fn pause(elapsed: Duration) -> Duration {
    let pause = elapsed.checked_div(20).unwrap_or_default();
    pause.clamp(Duration::from_millis(50), Duration::from_secs(1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATIENCE: Patience = Patience {
        least: Duration::from_secs(60),
        most: Duration::from_mins(10),
    };

    const RAM: u64 = 300;

    /// What was seen of a server after each second, if it is busy for that many of a hundred,
    /// and reads that many bytes again in each.
    fn seen(seconds: u32, busy: u32, again: u64) -> Vec<Seen> {
        let after = |second| {
            let hundredth = Duration::from_millis(10).saturating_mul(second);
            Seen {
                time: Duration::from_secs(second.into()),
                busy: hundredth.saturating_mul(busy),
                again: again.saturating_mul(second.into()),
            }
        };
        (0..=seconds).map(after).collect()
    }

    #[test]
    fn a_server_has_some_time_in_any_case() {
        assert!(PATIENCE.lasts(&[], RAM));
        for busy in [0, 100] {
            assert!(PATIENCE.lasts(&seen(60, busy, 0), RAM), "{busy}");
        }
    }

    #[test]
    fn a_busy_server_gets_more_time() {
        let lasts = |seconds, busy| PATIENCE.lasts(&seen(seconds, busy, 0), RAM);
        // Some use several processors at once.
        for busy in [11, 15, 100, 400] {
            for seconds in [61, 300, 600] {
                assert!(lasts(seconds, busy), "{busy} {seconds}");
            }
            assert!(!lasts(601, busy), "{busy}");
        }
        for busy in [0, 1, 9] {
            assert!(!lasts(61, busy), "{busy}");
        }
    }

    /// It is busy as well, but hardly gets any further.
    #[test]
    fn a_server_that_lacks_ram_gets_less_time() {
        let lasts = |seconds, again| PATIENCE.lasts(&seen(seconds, 100, again), RAM);
        // In half a minute, that is twice its RAM or more.
        for again in [20, 1000] {
            assert!(lasts(61, again) && lasts(120, again), "{again}");
            assert!(!lasts(121, again), "{again}");
        }
        assert!(lasts(121, 19) && lasts(600, 19));
        // It may be the same for all.
        let patience = Patience::of(Duration::from_secs(15));
        assert!(patience.lasts(&seen(15, 100, 1000), RAM));
        assert!(!patience.lasts(&seen(16, 100, 1000), RAM));
    }

    #[test]
    fn only_the_last_half_minute_counts() {
        // Otherwise one that has worked a lot could wait for as long.
        let mut idle = seen(120, 100, 0);
        // And one that has read a lot again may have found enough room since.
        let mut reader = seen(120, 100, 1000);
        let (worked, read) = (*idle.last().unwrap(), *reader.last().unwrap());
        for second in 121..=150 {
            let time = Duration::from_secs(second);
            idle.push(Seen { time, ..worked });
            let busy = time;
            reader.push(Seen { time, busy, ..read });
            assert_eq!(PATIENCE.lasts(&idle, RAM), second < 148, "{second}");
            assert_eq!(PATIENCE.lasts(&reader, RAM), second == 150, "{second}");
        }
    }

    /// Asking whether it is still running takes some work too.
    #[test]
    fn a_slow_server_is_asked_less_often() {
        for (elapsed, expected) in [(0, 50), (500, 50), (10_000, 500), (300_000, 1000)] {
            let elapsed = Duration::from_millis(elapsed);
            assert_eq!(pause(elapsed), Duration::from_millis(expected));
        }
    }

    #[test]
    fn the_kernel_says_what_a_server_does() {
        let group = tempfile::tempdir().unwrap();
        let time = Duration::from_secs(1);
        let read = || Seen::read(group.path(), time);
        let seen = |busy, pages| Seen {
            time,
            busy: Duration::from_micros(busy),
            again: pages * u64::try_from(page_size()).unwrap(),
        };
        // Not every kernel counts all of it.
        assert_eq!(read(), seen(0, 0));
        let write = |file: &str, value: &str| fs::write(group.path().join(file), value).unwrap();
        write(
            "cpu.stat",
            "usage_usec 700\nuser_usec 500\nsystem_usec 200\n",
        );
        assert_eq!(read(), seen(700, 0));
        write(
            "io.pressure",
            "some avg10=0.31 avg60=0.25 avg300=1.86 total=50\n\
             full avg10=0.26 avg60=0.21 avg300=1.76 total=40\n",
        );
        assert_eq!(read(), seen(750, 0));
        write(
            "memory.stat",
            "file 9000\nworkingset_refault_anon 8\nworkingset_refault_file 3\n",
        );
        assert_eq!(read(), seen(750, 3));
    }
}
