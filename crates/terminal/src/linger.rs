//! A pseudo-terminal whose exit is noticed only after its last output has arrived.
//!
//! On Windows a program does not write to us but to a console host, which draws its
//! screen and sends us the changes a little later. The program can therefore be gone
//! while its last lines are still on their way, and the reader stops (dropping them, and
//! all but the first part of what already arrived) as soon as it is told of the exit.
//!
//! So the exit is held back while the reader goes on reading, until the output has been
//! quiet for several checks in a row. The checks come from a thread that sleeps between
//! them, so on a busy computer, where the console host is late, they come later too.
//!
//! It also keeps a reader that fell behind going: it reads a limited amount at a time, and
//! would otherwise wait for news of output that is already there (until a key is pressed).

use std::io::{self, Read};
use std::sync::Arc;
use std::time::{Duration, Instant};

use alacritty_terminal::event::{OnResize, WindowSize};
use alacritty_terminal::tty::{ChildEvent, EventedPty, EventedReadWrite, Pty};
use polling::os::iocp::{CompletionPacket, PollerIocpExt};
use polling::{Event, PollMode, Poller};

/// Time between two checks.
const CHECK: Duration = Duration::from_millis(10);
/// Checks in a row without output before the exit is reported.
const QUIET_CHECKS: u32 = 10;
/// The exit is reported after this long even while output goes on: programs the ended
/// one left behind may write forever.
const LONGEST: Duration = Duration::from_secs(2);
/// The key of the events that make the reader ask for the program's exit
/// (`PTY_CHILD_EVENT_TOKEN` in `alacritty_terminal`, which is private; the tests here
/// would never see an exit if it changed).
const CHILD_EVENT: usize = 1;
/// The key of the events that make the reader read (`PTY_READ_WRITE_TOKEN`).
const READ_EVENT: usize = 2;
/// The reader goes back to waiting after at least this much (`MAX_LOCKED_READ`).
const MAX_READ_AT_ONCE: usize = u16::MAX as usize;

pub(crate) struct Linger {
    pty: Pty,
    poller: Option<Arc<Poller>>,
    /// Output arrived since the last check.
    output: bool,
    /// Bytes read since the pipe was last empty, or since the reader was last told to
    /// come back. The pipe itself speaks up only after it was found empty.
    unannounced: usize,
    exit: Option<Exit>,
}

/// An exit not reported yet.
struct Exit {
    event: ChildEvent,
    since: Instant,
    last_check: Instant,
    quiet: u32,
    /// The thread asking for checks ends once this is dropped.
    _checks: Arc<()>,
}

impl Linger {
    pub fn new(pty: Pty) -> Self {
        Self {
            pty,
            poller: None,
            output: false,
            unannounced: 0,
            exit: None,
        }
    }

    /// Makes the reader ask for the exit every [`CHECK`], until the result is dropped.
    fn start_checks(&self) -> Option<Arc<()>> {
        let poller = self.poller.clone()?;
        let wanted = Arc::new(());
        let still_wanted = Arc::downgrade(&wanted);
        std::thread::Builder::new()
            .name("terminal exit".into())
            .spawn(move || {
                while still_wanted.strong_count() > 0 {
                    std::thread::sleep(CHECK);
                    let event = CompletionPacket::new(Event::readable(CHILD_EVENT));
                    if poller.post(event).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(wanted)
    }
}

impl Read for Linger {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.pty.reader().read(buf)?;
        if n == 0 {
            // Nothing left: the pipe announces what comes next.
            self.unannounced = 0;
            return Ok(0);
        }
        self.output = true;
        self.unannounced += n;
        if self.unannounced >= MAX_READ_AT_ONCE {
            // The reader may stop here with more to read, which nothing would tell it.
            self.unannounced = 0;
            if let Some(poller) = &self.poller {
                poller.post(CompletionPacket::new(Event::readable(READ_EVENT)))?;
            }
        }
        Ok(n)
    }
}

impl EventedReadWrite for Linger {
    type Reader = Self;
    type Writer = <Pty as EventedReadWrite>::Writer;

    unsafe fn register(
        &mut self,
        poll: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.poller = Some(poll.clone());
        // SAFETY: the caller's promise, passed on.
        unsafe { self.pty.register(poll, interest, mode)? };
        // The exit is announced once, and only to a poller registered by then: ask now,
        // for a program that has already ended.
        poll.post(CompletionPacket::new(Event::readable(CHILD_EVENT)))
    }

    fn reregister(
        &mut self,
        poll: &Arc<Poller>,
        interest: Event,
        mode: PollMode,
    ) -> io::Result<()> {
        self.pty.reregister(poll, interest, mode)
    }

    fn deregister(&mut self, poll: &Arc<Poller>) -> io::Result<()> {
        self.pty.deregister(poll)
    }

    fn reader(&mut self) -> &mut Self::Reader {
        self
    }

    fn writer(&mut self) -> &mut Self::Writer {
        self.pty.writer()
    }
}

impl EventedPty for Linger {
    fn next_child_event(&mut self) -> Option<ChildEvent> {
        let now = Instant::now();
        let Some(exit) = &mut self.exit else {
            let event = self.pty.next_child_event()?;
            let Some(checks) = self.start_checks() else {
                // Nothing will ask again: wait here, for what one read can take.
                std::thread::sleep(CHECK * QUIET_CHECKS);
                return Some(event);
            };
            self.output = false;
            self.exit = Some(Exit {
                event,
                since: now,
                last_check: now,
                quiet: 0,
                _checks: checks,
            });
            return None;
        };
        if std::mem::take(&mut self.output) {
            exit.quiet = 0;
            exit.last_check = now;
        } else if now - exit.last_check >= CHECK / 2 {
            // Checks that piled up while the reader was busy count once.
            exit.quiet += 1;
            exit.last_check = now;
        }
        if exit.quiet < QUIET_CHECKS && now - exit.since < LONGEST {
            return None;
        }
        self.exit.take().map(|exit| exit.event)
    }
}

impl OnResize for Linger {
    fn on_resize(&mut self, size: WindowSize) {
        self.pty.on_resize(size);
    }
}

#[cfg(test)]
mod tests {
    use std::num::NonZeroUsize;

    use alacritty_terminal::tty;
    use polling::Events;

    use super::*;

    fn pty(command: &[&str]) -> Linger {
        let cmd = procs::find_program("cmd").expect("cmd.exe");
        let options = tty::Options {
            shell: Some(tty::Shell::new(
                cmd.to_string_lossy().into_owned(),
                command.iter().map(|arg| arg.to_string()).collect(),
            )),
            escape_args: false,
            ..tty::Options::default()
        };
        let size = WindowSize {
            num_lines: 5,
            num_cols: 60,
            cell_width: 1,
            cell_height: 1,
        };
        Linger::new(tty::new(&options, size, 0).unwrap())
    }

    /// A reader that fell behind takes a part of what is there and goes back to waiting,
    /// as `alacritty_terminal`'s does.
    #[test]
    fn a_reader_that_fell_behind_is_told_of_the_rest() {
        let lines = 20_000;
        let file = std::env::temp_dir().join(format!("knurl-behind-{}", std::process::id()));
        let text: String = (0..lines).map(|i| format!("line {i}\r\n")).collect();
        std::fs::write(&file, text + "last-words\r\n").unwrap();
        let mut pty = pty(&["/d", "/c", "type", &file.to_string_lossy()]);
        let poller = Arc::new(Poller::new().unwrap());
        // SAFETY: `pty` is deregistered below, before it is dropped.
        unsafe {
            pty.register(&poller, Event::readable(0), PollMode::Level)
                .unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(15);
        let mut events = Events::with_capacity(NonZeroUsize::new(16).unwrap());
        let mut buf = vec![0; MAX_READ_AT_ONCE];
        let mut seen = Vec::new();
        let done = |seen: &[u8]| seen.windows(10).any(|w| w == b"last-words");
        while !done(&seen[seen.len().saturating_sub(2 * buf.len())..]) && Instant::now() < deadline
        {
            // Busy elsewhere while the output piles up.
            std::thread::sleep(Duration::from_millis(300));
            events.clear();
            poller
                .wait(&mut events, Some(Duration::from_secs(1)))
                .unwrap();
            if events.iter().any(|e| e.key == READ_EVENT) {
                let mut read = 0;
                while read < MAX_READ_AT_ONCE {
                    match pty.reader().read(&mut buf).unwrap() {
                        0 => break,
                        n => {
                            read += n;
                            seen.extend_from_slice(&buf[..n]);
                        }
                    }
                }
            }
        }
        pty.deregister(&poller).unwrap();
        std::fs::remove_file(&file).ok();
        assert!(done(&seen), "stopped after {} bytes", seen.len());
    }

    #[test]
    fn a_program_that_ended_before_the_reader_started_is_noticed() {
        let mut pty = pty(&["/d", "/c", "exit 3"]);
        // Long enough for the program to be gone before anything listens.
        std::thread::sleep(Duration::from_secs(1));

        let poller = Arc::new(Poller::new().unwrap());
        // SAFETY: `pty` is deregistered below, before it is dropped.
        unsafe {
            pty.register(&poller, Event::readable(0), PollMode::Level)
                .unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut events = Events::with_capacity(NonZeroUsize::new(16).unwrap());
        let mut exit = None;
        while exit.is_none() && Instant::now() < deadline {
            events.clear();
            poller
                .wait(&mut events, Some(Duration::from_secs(1)))
                .unwrap();
            // As the reader does: it only looks when it is told to.
            if events.iter().any(|e| e.key == CHILD_EVENT) {
                exit = pty.next_child_event();
            }
        }
        pty.deregister(&poller).unwrap();
        let Some(ChildEvent::Exited(Some(status))) = exit else {
            panic!("the exit was never noticed: {exit:?}");
        };
        assert_eq!(status.code(), Some(3));
    }
}
