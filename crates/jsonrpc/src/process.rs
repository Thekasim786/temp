//! Starting a server process (a language server, debug adapter or agent), finding its
//! program, and making sure it and everything it starts (rust-analyzer runs cargo,
//! build scripts and proc-macro servers; agents run shells) goes away with it.
//!
//! - Programs are started directly with an argument list, never through a shell
//!   string. On Windows, Rust's standard library quotes arguments for `.cmd`/`.bat`
//!   shims safely and refuses ones it cannot.
//! - The program is looked up on PATH with [`procs::find_program`], which trusts
//!   absolute PATH entries only.
//! - The server and everything it starts form one [`procs::ProcessTree`], killed
//!   together (on Windows also when Knurl itself crashes); servers also exit when
//!   their input closes, which happens when Knurl exits for any reason.
//! - Environment variables can be added for one server; the rest is inherited.
//! - Its error output is kept, bounded, for showing why it failed.

use std::collections::VecDeque;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use procs::ProcessTree;
use std::sync::{Arc, Mutex};

/// Lines of a server's error output kept.
const STDERR_LINES: usize = 200;
/// Longest error-output line kept (longer ones are cut).
const STDERR_LINE_CHARS: usize = 2000;

/// The last lines a server wrote to its error output.
#[derive(Clone, Default)]
pub struct StderrLog(Arc<Mutex<VecDeque<String>>>);

impl StderrLog {
    pub fn lines(&self) -> Vec<String> {
        self.0
            .lock()
            .map(|l| l.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// The last non-empty line, for a short error message.
    pub fn last_line(&self) -> Option<String> {
        let lines = self.0.lock().ok()?;
        lines.iter().rev().find(|l| !l.trim().is_empty()).cloned()
    }

    pub fn push(&self, mut line: String) {
        if let Some((cut, _)) = line.char_indices().nth(STDERR_LINE_CHARS) {
            line.truncate(cut);
        }
        if let Ok(mut lines) = self.0.lock() {
            if lines.len() == STDERR_LINES {
                lines.pop_front();
            }
            lines.push_back(line);
        }
    }
}

/// A running server. Dropping it kills the server and everything it started.
pub struct ServerProcess {
    child: Option<Child>,
    tree: ProcessTree,
    pub stderr: StderrLog,
}

pub struct Spawned {
    pub process: ServerProcess,
    pub stdin: ChildStdin,
    pub stdout: ChildStdout,
}

/// Starts `program` with `args` in `cwd`, with piped input and output.
pub fn spawn(program: &Path, args: &[String], cwd: &Path) -> io::Result<Spawned> {
    spawn_with_env(program, args, cwd, &[])
}

/// Like [`spawn`], with `env` added to the inherited environment.
pub fn spawn_with_env(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
) -> io::Result<Spawned> {
    spawn_with_env_removed(program, args, cwd, env, &[])
}

/// Like [`spawn_with_env`], with the inherited variables named in `remove` taken out
/// (for example one that tells a program it runs inside another session of itself).
pub fn spawn_with_env_removed(
    program: &Path,
    args: &[String],
    cwd: &Path,
    env: &[(String, String)],
    remove: &[&str],
) -> io::Result<Spawned> {
    let mut command = Command::new(program);
    for name in remove {
        command.env_remove(name);
    }
    command
        .args(args)
        .envs(env.iter().map(|(k, v)| (k, v)))
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    procs::configure(&mut command);
    let mut child = command.spawn()?;
    let tree = ProcessTree::attach(&child, true);
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let _ = child.kill();
        return Err(io::Error::other("the server's pipes could not be opened"));
    };
    let log = StderrLog::default();
    let sink = log.clone();
    std::thread::Builder::new()
        .name("rpc-stderr".into())
        .spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut line = Vec::new();
            loop {
                line.clear();
                // Bounded read per line so a server writing one endless line cannot
                // grow memory.
                match reader
                    .by_ref()
                    .take(STDERR_LINE_CHARS as u64 * 4)
                    .read_until(b'\n', &mut line)
                {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(&line);
                        sink.push(text.trim_end().to_string());
                    }
                }
            }
        })?;
    Ok(Spawned {
        process: ServerProcess {
            child: Some(child),
            tree,
            stderr: log,
        },
        stdin,
        stdout,
    })
}

impl ServerProcess {
    /// Whether the server has exited, with its exit status when it has.
    pub fn exited(&mut self) -> Option<std::process::ExitStatus> {
        self.child.as_mut()?.try_wait().ok().flatten()
    }

    /// A meter for the server and everything it started (`None` once killed).
    pub fn meter(&self) -> Option<procs::Meter> {
        self.child.as_ref().map(|c| self.tree.meter(c.id()))
    }

    /// Kills the server and everything it started.
    pub fn kill(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        self.tree.kill(&mut child);
        // Reap it off the calling thread (the UI thread, usually).
        let _ = std::thread::Builder::new()
            .name("rpc-reap".into())
            .spawn(move || {
                let _ = child.wait();
            });
    }
}

impl Drop for ServerProcess {
    fn drop(&mut self) {
        self.kill();
    }
}

pub use procs::find_program;
