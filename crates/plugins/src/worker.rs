//! Running plugins in `knurl-plugin`, one helper program for each plugin.
//!
//! Compiling a plugin takes most of the time of a call. So a helper is kept for a moment
//! after its last call, with the compiled code in its memory, and then ended: a plugin
//! that isn't used costs nothing. The compiled code is never written to disk, since
//! machine code that is loaded from a file is only as safe as that file.
//!
//! What is kept is code only. Each call gets a fresh instance (crates/plugin-host).

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use crate::{MAX_ANSWER, Reply, Request, read_message, write_message};

/// How long a call may take: 5 s of the plugin's own, and compiling and reading files.
const TIME_LIMIT: Duration = Duration::from_secs(15);
/// How long a helper is kept after its last call.
const KEEP: Duration = Duration::from_secs(30);
/// Most helpers kept.
const MAX_KEPT: usize = 4;
/// How often a call looks whether it is still wanted.
const LOOK: Duration = Duration::from_millis(50);

/// `knurl-plugin`, which is installed next to the editor's programs.
pub fn helper() -> Result<PathBuf, String> {
    let name = format!("knurl-plugin{}", std::env::consts::EXE_SUFFIX);
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(&name)))
        .filter(|p| p.is_file())
        .ok_or_else(|| {
            format!(
                "{name} was not found next to Knurl. It comes with the editor; build it \
                 with `cargo build -p plugin-host` when running from source."
            )
        })
}

/// A helper waiting for its next call.
struct Kept {
    code: PathBuf,
    worker: Worker,
    since: Instant,
}

struct Pool {
    kept: Vec<Kept>,
    /// Changes when plugins are installed or removed: helpers from before are not kept.
    generation: u64,
    /// Whether a thread is ending the helpers whose time is over.
    watched: bool,
}

static POOL: Mutex<Pool> = Mutex::new(Pool {
    kept: Vec::new(),
    generation: 0,
    watched: false,
});

fn pool() -> MutexGuard<'static, Pool> {
    POOL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Runs one call of the plugin with the code `code` and waits for it: not for the UI
/// thread. Setting `cancel` ends it, and the helper with it.
pub fn call(
    helper: &Path,
    code: &Path,
    request: &Request,
    cancel: &AtomicBool,
) -> Result<Reply, String> {
    let (kept, generation) = {
        let mut pool = pool();
        let at = pool.kept.iter().position(|k| k.code == code);
        (at.map(|i| pool.kept.swap_remove(i)), pool.generation)
    };
    // One that ended meanwhile, for whatever reason, is no reason to fail.
    let alive = kept
        .map(|k| k.worker)
        .and_then(|mut w| matches!(w.child.try_wait(), Ok(None)).then_some(w));
    let mut worker = match alive {
        Some(worker) => worker,
        None => Worker::start(helper, code)
            .map_err(|e| format!("knurl-plugin could not be started: {e}"))?,
    };
    // After an error the worker is dropped, which ends the helper.
    let reply = worker.call(request, cancel, TIME_LIMIT)?;
    keep(code, worker, generation);
    Ok(reply)
}

fn keep(code: &Path, worker: Worker, generation: u64) {
    let mut pool = pool();
    // Two calls at once: one helper is enough for later.
    if pool.generation != generation || pool.kept.iter().any(|k| k.code == code) {
        return;
    }
    if pool.kept.len() >= MAX_KEPT
        && let Some(oldest) = (0..pool.kept.len()).min_by_key(|i| pool.kept[*i].since)
    {
        pool.kept.swap_remove(oldest);
    }
    pool.kept.push(Kept {
        code: code.to_owned(),
        worker,
        since: Instant::now(),
    });
    if !pool.watched {
        pool.watched = std::thread::Builder::new()
            .name("plugin-helpers".into())
            .spawn(end_unused)
            .is_ok();
    }
}

/// Ends helpers when their time is over; returns when there are none.
fn end_unused() {
    loop {
        std::thread::sleep(KEEP / 6);
        let mut pool = pool();
        let over: Vec<_> = (pool.kept)
            .extract_if(.., |k| k.since.elapsed() >= KEEP)
            .collect();
        let done = pool.kept.is_empty();
        pool.watched = !done;
        // Ending them takes a moment, in which others may want the pool.
        drop(pool);
        drop(over);
        if done {
            return;
        }
    }
}

/// Ends all helpers that wait. For when plugins were installed or removed.
pub fn forget() {
    let kept = {
        let mut pool = pool();
        pool.generation += 1;
        std::mem::take(&mut pool.kept)
    };
    drop(kept);
}

/// A running helper.
struct Worker {
    child: Child,
    tree: procs::ProcessTree,
    requests: Sender<Vec<u8>>,
    replies: Receiver<std::io::Result<Option<Vec<u8>>>>,
}

impl Worker {
    fn start(helper: &Path, code: &Path) -> std::io::Result<Self> {
        let mut command = Command::new(helper);
        command
            .arg("serve")
            .arg(code)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        procs::configure(&mut command);
        let mut child = command.spawn()?;
        let tree = procs::ProcessTree::attach(&child, true);
        let pipes = (child.stdin.take(), child.stdout.take());
        let (requests, to_write) = mpsc::channel::<Vec<u8>>();
        let (read, replies) = mpsc::channel();
        // Made first, so an error below ends the child.
        let worker = Self {
            child,
            tree,
            requests,
            replies,
        };
        let (Some(mut stdin), Some(mut stdout)) = pipes else {
            return Err(std::io::Error::other("it has no pipes"));
        };
        // Threads, so a helper that doesn't read or answer can still be given up on. Both
        // end with the helper.
        std::thread::Builder::new().spawn(move || {
            for request in to_write {
                if write_message(&mut stdin, &request).is_err() {
                    return;
                }
            }
        })?;
        std::thread::Builder::new().spawn(move || {
            loop {
                let reply = read_message(&mut stdout, MAX_ANSWER);
                let more = matches!(reply, Ok(Some(_)));
                if read.send(reply).is_err() || !more {
                    return;
                }
            }
        })?;
        Ok(worker)
    }

    fn call(
        &mut self,
        request: &Request,
        cancel: &AtomicBool,
        limit: Duration,
    ) -> Result<Reply, String> {
        let ended = || "knurl-plugin ended without an answer".to_owned();
        let bytes = serde_json::to_vec(request).map_err(|e| e.to_string())?;
        self.requests.send(bytes).map_err(|_| ended())?;
        let started = Instant::now();
        let reply = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("it was stopped".into());
            }
            if started.elapsed() > limit {
                return Err(format!(
                    "it took longer than {} s and was stopped",
                    limit.as_secs()
                ));
            }
            match self.replies.recv_timeout(LOOK) {
                Ok(reply) => break reply,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(ended()),
            }
        };
        let reply = reply
            .map_err(|e| format!("its answer could not be read: {e}"))?
            .ok_or_else(ended)?;
        serde_json::from_slice(&reply).map_err(|_| "its answer could not be understood".into())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.tree.kill(&mut self.child);
        // Reaps it, so no zombie is left on Unix.
        let _ = self.child.wait();
    }
}
