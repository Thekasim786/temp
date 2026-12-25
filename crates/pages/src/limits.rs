//! How much a page may say. A page that goes beyond is ended: leaving messages out would
//! break it in ways nobody could explain.

use std::time::{Duration, Instant};

/// Longest message, either way.
pub const MESSAGE: usize = 16 * 1024 * 1024;
/// Largest state kept for a page.
pub const STATE: usize = 4 * 1024 * 1024;
/// Largest text of a page.
pub const HTML: usize = 32 * 1024 * 1024;
/// Largest file shown.
pub const FILE: u64 = 64 * 1024 * 1024;
/// Files read for one page at the same moment.
pub const READING: usize = 256;
/// Bytes of files read for a page and not taken by the editor yet: the reader waits beyond.
pub const READ_AHEAD: u64 = 256 * 1024 * 1024;
/// Messages that wait until a page is loaded, and their size together.
pub const WAITING: usize = 1000;
pub const WAITING_BYTES: usize = 32 * 1024 * 1024;

/// So much at once, and so much in a second after that.
const COUNT: (f64, f64) = (5000., 1000.);
const BYTES: (f64, f64) = (64e6, 32e6);
/// Bytes of files and documents a page is given, the same way. Each is copied on the thread
/// of the window, so a page that asks for one file again and again is told to wait.
const SERVED: (f64, f64) = (512e6, 128e6);

fn refill(left: f64, (most, each): (f64, f64), passed: Duration) -> f64 {
    (left + each * passed.min(Duration::from_secs(60)).as_secs_f64()).min(most)
}

/// Counts what a page says.
pub struct Meter {
    count: f64,
    bytes: f64,
    last: Instant,
}

impl Meter {
    pub fn new(now: Instant) -> Self {
        Self {
            count: COUNT.0,
            bytes: BYTES.0,
            last: now,
        }
    }

    /// Whether one more message of `bytes` fits.
    pub fn take(&mut self, bytes: usize, now: Instant) -> bool {
        let passed = now.saturating_duration_since(self.last);
        self.last = now;
        self.count = refill(self.count, COUNT, passed) - 1.;
        self.bytes = refill(self.bytes, BYTES, passed) - bytes as f64;
        bytes <= MESSAGE && self.count >= 0. && self.bytes >= 0.
    }
}

/// Counts the bytes a page is given. Unlike what it says, too much is only refused: that
/// one request fails (503), and the page may ask again a moment later.
pub struct Served {
    bytes: f64,
    last: Instant,
}

impl Served {
    pub fn new(now: Instant) -> Self {
        Self {
            bytes: SERVED.0,
            last: now,
        }
    }

    /// Whether `bytes` more may be given now; counted if so.
    pub fn take(&mut self, bytes: u64, now: Instant) -> bool {
        let passed = now.saturating_duration_since(self.last);
        self.last = now;
        self.bytes = refill(self.bytes, SERVED, passed);
        let fits = bytes as f64 <= self.bytes;
        if fits {
            self.bytes -= bytes as f64;
        }
        fits
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_may_say_much_but_not_without_end() {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        for _ in 0..5000 {
            assert!(meter.take(10, start));
        }
        assert!(!meter.take(10, start));

        // As fast as a mouse moves, for an hour.
        let mut meter = Meter::new(start);
        for tick in 0..3_600_000u64 / 2 {
            assert!(meter.take(1000, start + Duration::from_millis(tick * 2)));
        }

        let mut meter = Meter::new(start);
        assert!(!meter.take(MESSAGE + 1, start));
        let mut meter = Meter::new(start);
        let sizes = (0..10).filter(|_| meter.take(MESSAGE, start)).count();
        assert_eq!(sizes, 3, "64 MB at once");
    }

    #[test]
    fn a_page_is_given_files_but_not_one_without_end() {
        let start = Instant::now();
        let mut served = Served::new(start);
        let big = 64 * 1024 * 1024;
        let at_once = (0..100).filter(|_| served.take(big, start)).count();
        assert_eq!(at_once, 7, "512 MB at once");
        // Refused ones are not counted: a small one still fits.
        assert!(served.take(1000, start));
        // 42 MB were left, and 128 MB come in a second: two more.
        let later = start + Duration::from_secs(1);
        assert_eq!((0..10).filter(|_| served.take(big, later)).count(), 2);
        // A page that loads its files now and then never notices.
        let mut served = Served::new(start);
        for tick in 0..10_000u64 {
            assert!(served.take(2_000_000, start + Duration::from_millis(tick * 100)));
        }
    }
}
