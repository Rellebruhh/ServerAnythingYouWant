//! Measures how fast the connection to a paired device is.

use std::time::Duration;

use iroh::endpoint::{Connection, RecvStream, SendStream};
use serde::{Deserialize, Serialize};
use tokio::time::{Instant, MissedTickBehavior, interval, timeout};

use crate::{link::Request, message, pipe::Outgoing};

/// How long small messages are timed, and how often one is sent. A slow connection gets
/// fewer of them, because each waits for the one before it.
const MEASURE_FOR: Duration = Duration::from_secs(3);
const EVERY: Duration = Duration::from_millis(20);

/// A large transfer is slow at first, which isn't measured.
const WARM_UP: Duration = Duration::from_secs(1);

/// When the sender of a large transfer stops, even if the other device wants more.
const LONGEST: Duration = Duration::from_secs(20);

/// How fast the connection to a device is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Speed {
    /// The delay when nothing else happens.
    pub idle: Delay,
    /// The delay during a large transfer.
    pub busy: Delay,
    /// How much of the large transfer arrives.
    pub bytes_per_second: u64,
}

/// How long a small message takes there and back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delay {
    /// Half of all messages are faster.
    pub typical: Duration,
    /// Only one in 20 is slower.
    pub slow: Duration,
}

impl Delay {
    fn of(mut delays: Vec<Duration>) -> Option<Self> {
        delays.sort_unstable();
        let last = delays.len().checked_sub(1)?;
        let faster_than = |percent: usize| delays.get(last.saturating_mul(percent) / 100).copied();
        Some(Self {
            typical: faster_than(50)?,
            slow: faster_than(95)?,
        })
    }
}

/// Times small messages, first alone and then during a large transfer. `None` if the
/// connection ends.
pub(crate) async fn measure(connection: &Connection) -> Option<Speed> {
    let mut echo = ask_for(&Request::Echo, connection).await?;
    let idle = delay(&mut echo).await?;

    let (_send, mut transfer) = ask_for(&Request::Fill, connection).await?;
    let mut bytes = 0;
    timeout(WARM_UP, count(&mut transfer, &mut bytes))
        .await
        .ok();
    bytes = 0;
    let started = Instant::now();
    let busy = tokio::select! {
        busy = delay(&mut echo) => busy?,
        // It should have lasted longer.
        () = count(&mut transfer, &mut bytes) => return None,
    };
    let millis = u64::try_from(started.elapsed().as_millis()).ok()?;
    Some(Speed {
        idle,
        busy,
        bytes_per_second: bytes.saturating_mul(1000).checked_div(millis)?,
    })
}

async fn ask_for(request: &Request, on: &Connection) -> Option<(SendStream, RecvStream)> {
    let (mut send, receive) = on.open_bi().await.ok()?;
    message::send(&mut send, request).await.ok()?;
    Some((send, receive))
}

async fn delay((there, back): &mut (SendStream, RecvStream)) -> Option<Delay> {
    let mut clock = interval(EVERY);
    clock.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut delays = Vec::new();
    let begun = Instant::now();
    while begun.elapsed() < MEASURE_FOR {
        clock.tick().await;
        let started = Instant::now();
        let mut message = [0; 64];
        there.write_all(&message).await.ok()?;
        back.read_exact(&mut message).await.ok()?;
        delays.push(started.elapsed());
    }
    Delay::of(delays)
}

/// Adds up what arrives, until it ends.
async fn count(transfer: &mut RecvStream, bytes: &mut u64) {
    while let Ok(Some(block)) = transfer.read_chunk(usize::MAX).await {
        *bytes = bytes.saturating_add(u64::try_from(block.len()).unwrap_or(u64::MAX));
    }
}

/// Sends back everything that arrives.
pub(crate) async fn echo(mut outgoing: Outgoing, mut incoming: RecvStream) {
    outgoing.send_from(&mut incoming, |_| ()).await.ok();
}

/// Sends meaningless data until the other device has enough.
pub(crate) async fn fill(mut outgoing: Outgoing) {
    let mut nothing = tokio::io::repeat(0);
    let sending = outgoing.send_from(&mut nothing, |_| ());
    timeout(LONGEST, sending).await.ok();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_are_summed_up_fairly() {
        let millis = Duration::from_millis;
        let delay = Delay::of((1..=101).rev().map(millis).collect()).unwrap();
        assert_eq!(delay.typical, millis(51));
        assert_eq!(delay.slow, millis(96));
        assert_eq!(Delay::of(vec![millis(7)]).unwrap().slow, millis(7));
        assert_eq!(Delay::of(Vec::new()), None);
    }
}
