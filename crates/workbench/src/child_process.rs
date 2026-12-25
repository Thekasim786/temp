//! What short-lived helper programs (Prettier, the agent's inline edits) have in common.

use std::io::{Read, Write as _};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

use gpui::BackgroundExecutor;

/// Most bytes kept of what a helper writes to its error output.
const MAX_ERRORS: u64 = 64 * 1024;

/// One of our own programs, installed next to the editor. `package` builds it.
pub(crate) fn beside_editor(program: &str, package: &str) -> Result<PathBuf, String> {
    let name = format!("{program}{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&name)))
        .filter(|p| p.is_file())
        .ok_or_else(|| {
            format!(
                "{name} was not found next to Knurl. It comes with the editor; build it \
                 with `cargo build -p {package}` when running from source."
            )
        })
}

/// A helper that ended.
pub(crate) struct Finished {
    pub status: ExitStatus,
    pub output: Vec<u8>,
    /// There was more output than allowed; the rest is lost.
    pub overflow: bool,
    pub errors: Vec<u8>,
}

/// Why a helper did not end by itself.
pub(crate) enum Unfinished {
    TooSlow,
    Failed(std::io::Error),
}

/// How long the output of a program that ended may take to arrive.
const READERS_PATIENCE: Duration = Duration::from_secs(5);

/// Runs `command` with `input` on its standard input until it ends, for `limit` at most.
/// Polls without blocking a thread, so dropping the future stops the program.
pub(crate) async fn run_to_end(
    executor: BackgroundExecutor,
    mut command: Command,
    input: Vec<u8>,
    max_output: u64,
    limit: Duration,
) -> Result<Finished, Unfinished> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    procs::configure(&mut command);
    let mut child = command.spawn().map_err(Unfinished::Failed)?;
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let mut running = Running::new(child);
    let (Some(mut stdin), Some(stdout), Some(stderr)) = pipes else {
        return Err(Unfinished::Failed(std::io::Error::other("it has no pipes")));
    };
    let writer = std::thread::spawn(move || {
        // A helper that fails early stops reading: that is reported by its exit.
        let _ = stdin.write_all(&input);
    });
    let out = std::thread::spawn(move || read_bounded(stdout, max_output));
    let err = std::thread::spawn(move || read_bounded(stderr, MAX_ERRORS));

    let started = Instant::now();
    let status = loop {
        match running.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() > limit => return Err(Unfinished::TooSlow),
            Ok(None) => executor.timer(Duration::from_millis(10)).await,
            Err(e) => return Err(Unfinished::Failed(e)),
        }
    };
    // Its pipes close with the program and everything it started (ended above). Should a
    // program that got away from the tree keep one open, this thread is not held for good:
    // what was read by then is kept, and the readers end when the pipe does.
    let readers_done = |started: Instant| {
        (writer.is_finished() && out.is_finished() && err.is_finished())
            || started.elapsed() > READERS_PATIENCE
    };
    let ended = Instant::now();
    while !readers_done(ended) {
        executor.timer(Duration::from_millis(10)).await;
    }
    if !(out.is_finished() && err.is_finished()) {
        return Err(Unfinished::TooSlow);
    }
    // Left to end by itself if something still holds the program's input open.
    if writer.is_finished() {
        let _ = writer.join();
    }
    let (output, overflow) = out.join().unwrap_or_default();
    let (errors, _) = err.join().unwrap_or_default();
    Ok(Finished {
        status,
        output,
        overflow,
        errors,
    })
}

/// A started helper, killed (with anything it started) if it is dropped before it
/// ends: when its result is no longer wanted, or took too long.
pub(crate) struct Running {
    child: Child,
    tree: procs::ProcessTree,
    done: bool,
}

impl Running {
    pub(crate) fn new(child: Child) -> Self {
        Self {
            tree: procs::ProcessTree::attach(&child, true),
            child,
            done: false,
        }
    }

    /// How it ended, once it has. Anything it left running is ended too: it would keep
    /// the pipes open.
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let status = self.child.try_wait()?;
        if status.is_some() && !self.done {
            self.done = true;
            self.tree.kill(&mut self.child);
        }
        Ok(status)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.done {
            self.tree.kill(&mut self.child);
        }
        // Reaps it, so no zombie is left on Unix.
        let _ = self.child.try_wait();
    }
}

/// Reads at most `max` bytes; the flag says there was more.
pub(crate) fn read_bounded(reader: impl Read, max: u64) -> (Vec<u8>, bool) {
    let mut buf = Vec::new();
    let mut limited = reader.take(max + 1);
    let _ = limited.read_to_end(&mut buf);
    let overflow = buf.len() as u64 > max;
    buf.truncate(max as usize);
    (buf, overflow)
}
