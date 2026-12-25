//! Changed by Knurl (see `../CHANGES.md`): this file is new.
//!
//! When windows need frames. The vsync thread used to invalidate every window on every
//! refresh of the screen, which kept an idle program busy. It now sleeps until a window
//! asks for a frame, as GPUI's `frame_waker` lets it do.

use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

/// Frames go on for this long after they were last asked for. GPUI keeps presenting for up
/// to a second after fast input, and does not ask for those frames.
const LINGER: Duration = Duration::from_millis(1100);
/// A tick now and then while asleep: it notices a lost graphics device and a window that
/// was hidden without a message, and bounds the harm of a request that was never made.
const HEARTBEAT: Duration = Duration::from_secs(1);

/// Asks for frames. One for the process: a frame too many does no harm.
pub(crate) static DEMAND: Demand = Demand::new();

pub(crate) struct Demand {
    /// How often frames were asked for.
    asked: Mutex<u64>,
    wake: Condvar,
}

impl Demand {
    const fn new() -> Self {
        Self {
            asked: Mutex::new(0),
            wake: Condvar::new(),
        }
    }

    fn asked(&self) -> MutexGuard<'_, u64> {
        self.asked.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The next refresh of the screen has to reach the windows.
    pub(crate) fn request(&self) {
        *self.asked() += 1;
        self.wake.notify_all();
    }
}

/// The side of the vsync thread.
pub(crate) struct DemandWaiter<'a> {
    demand: &'a Demand,
    seen: u64,
    until: Instant,
}

impl<'a> DemandWaiter<'a> {
    pub(crate) fn new(demand: &'a Demand) -> Self {
        Self {
            demand,
            seen: *demand.asked(),
            until: Instant::now() + LINGER,
        }
    }

    /// Returns at once while frames are wanted, else when one is, or after [`HEARTBEAT`].
    pub(crate) fn wait(&mut self) {
        self.wait_for(HEARTBEAT, LINGER)
    }

    fn wait_for(&mut self, heartbeat: Duration, linger: Duration) {
        let mut asked = self.demand.asked();
        if *asked == self.seen && Instant::now() >= self.until {
            let seen = self.seen;
            asked = (self.demand.wake)
                .wait_timeout_while(asked, heartbeat, |asked| *asked == seen)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        if *asked != self.seen {
            self.seen = *asked;
            self.until = Instant::now() + linger;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(20);
    const NONE: Duration = Duration::ZERO;

    fn idle(demand: &Demand) -> DemandWaiter<'_> {
        let mut waiter = DemandWaiter::new(demand);
        waiter.until = Instant::now();
        waiter
    }

    #[test]
    fn a_request_made_before_the_wait_is_not_lost() {
        let demand = Demand::new();
        let mut waiter = idle(&demand);
        demand.request();
        let began = Instant::now();
        waiter.wait_for(LONG, NONE);
        assert!(began.elapsed() < LONG / 2);
    }

    #[test]
    fn a_request_ends_the_wait() {
        let demand = Demand::new();
        let mut waiter = idle(&demand);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                std::thread::sleep(Duration::from_millis(30));
                demand.request();
            });
            let began = Instant::now();
            waiter.wait_for(LONG, NONE);
            assert!(began.elapsed() < LONG / 2);
        });
    }

    #[test]
    fn frames_go_on_for_a_while_and_then_only_the_heartbeat_ticks() {
        let demand = Demand::new();
        let mut waiter = idle(&demand);
        demand.request();
        waiter.wait_for(LONG, LONG);
        // Wanted a moment ago: no wait.
        let began = Instant::now();
        waiter.wait_for(LONG, LONG);
        assert!(began.elapsed() < LONG / 2);
        // Long ago: the whole heartbeat.
        waiter.until = Instant::now();
        let began = Instant::now();
        waiter.wait_for(Duration::from_millis(50), NONE);
        assert!(began.elapsed() >= Duration::from_millis(45));
    }
}
