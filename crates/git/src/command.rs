//! Running git.
//!
//! - git is found on PATH with [`procs::find_program`] (absolute entries only) and
//!   started with an argument list, never a shell string, without a console window,
//!   as one process tree that is killed as a whole on timeout or cancel (and left
//!   alone otherwise, so helpers git keeps running on purpose survive).
//! - Every path is literal (`--literal-pathspecs`), so a file named `:(glob)*` or
//!   `-rf` is just a file name; lists of paths go through stdin, NUL-separated, so
//!   there is no command-line length limit and no quoting.
//! - Variables that would point git at another repository or inject config
//!   (`GIT_DIR`, `GIT_CONFIG_PARAMETERS`, ...) are removed; git never prompts on a
//!   terminal (`GIT_TERMINAL_PROMPT=0`) and never opens an editor (`GIT_EDITOR=:`,
//!   which git takes as "keep the message as it is"; a merge or a continued rebase
//!   would otherwise wait on an editor nobody sees).
//! - Output is read on threads and bounded; error output is kept for messages.

use std::ffi::{OsStr, OsString};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use procs::ProcessTree;

/// Most error output kept (git's messages are short; hooks can be chatty).
const MAX_STDERR: usize = 64 * 1024;
/// How often a running command checks for cancel and timeout.
const TICK: Duration = Duration::from_millis(50);

/// The oldest git this works with: `--pathspec-from-file` came in 2.25.
pub const MIN_VERSION: (u32, u32) = (2, 25);

/// Environment variables removed before running git: they would make it use another
/// repository, index or config than the one asked for.
const REMOVED_ENV: &[&str] = &[
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_CEILING_DIRECTORIES",
    "GIT_DISCOVERY_ACROSS_FILESYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
];

/// Set to cancel a running command (its process tree is killed).
#[derive(Clone, Default)]
pub struct Cancel(Arc<AtomicBool>);

impl Cancel {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Relaxed);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    /// git could not be started.
    Start(String),
    /// git ran and failed: its exit code and what it said.
    Failed {
        code: Option<i32>,
        message: String,
    },
    /// More output than allowed.
    TooMuchOutput,
    TimedOut,
    Cancelled,
    /// The output was not in the expected shape.
    Parse(String),
}

impl std::fmt::Display for GitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitError::Start(err) => write!(f, "git could not be started: {err}"),
            GitError::Failed { message, code } => {
                if message.is_empty() {
                    write!(f, "git failed (exit code {})", code.unwrap_or(-1))
                } else {
                    f.write_str(message)
                }
            }
            GitError::TooMuchOutput => f.write_str("git's answer was too large"),
            GitError::TimedOut => f.write_str("git took too long and was stopped"),
            GitError::Cancelled => f.write_str("cancelled"),
            GitError::Parse(what) => write!(f, "git's answer could not be read: {what}"),
        }
    }
}

impl std::error::Error for GitError {}

/// One git invocation.
pub struct Request<'a> {
    pub cwd: &'a Path,
    pub args: Vec<OsString>,
    pub stdin: Option<Vec<u8>>,
    /// Output beyond this many bytes fails the command.
    pub max_output: usize,
    pub timeout: Duration,
    /// Read-only commands pass `false`, so git does not take the index lock to
    /// refresh it in the background (which would fail the user's own git commands).
    pub optional_locks: bool,
    pub cancel: Option<&'a Cancel>,
    /// Told the newest line of error output, where git reports progress, at most once
    /// per check for a cancel. For commands that write no output meanwhile.
    pub progress: Option<&'a dyn Fn(&str)>,
    /// Ends git when Knurl ends, for work that is worth nothing half done.
    pub dies_with_us: bool,
}

impl<'a> Request<'a> {
    pub fn new(cwd: &'a Path, args: &[&str]) -> Self {
        Self {
            cwd,
            args: args.iter().map(OsString::from).collect(),
            stdin: None,
            max_output: 16 * 1024 * 1024,
            timeout: Duration::from_secs(60),
            optional_locks: true,
            cancel: None,
            progress: None,
            dies_with_us: false,
        }
    }
}

/// The git program.
#[derive(Clone, Debug)]
pub struct Git {
    program: PathBuf,
}

impl Git {
    /// git from PATH.
    pub fn find() -> Option<Self> {
        procs::find_program("git").map(|program| Self { program })
    }

    pub fn program(&self) -> &Path {
        &self.program
    }

    /// The installed version, checked against [`MIN_VERSION`].
    pub fn check_version(&self, cwd: &Path) -> Result<String, GitError> {
        let mut req = Request::new(cwd, &["version"]);
        req.timeout = Duration::from_secs(10);
        let out = self.run(req)?;
        let text = String::from_utf8_lossy(&out).trim().to_string();
        let version = parse_version(&text)
            .ok_or_else(|| GitError::Parse(format!("unknown version “{text}”")))?;
        if version < MIN_VERSION {
            return Err(GitError::Failed {
                code: None,
                message: format!(
                    "Git {}.{} or newer is needed; this is {text}",
                    MIN_VERSION.0, MIN_VERSION.1
                ),
            });
        }
        Ok(text)
    }

    /// Runs git and returns what it wrote to its output.
    pub fn run(&self, req: Request<'_>) -> Result<Vec<u8>, GitError> {
        let args = req.args.clone();
        let started = Instant::now();
        let result = self.run_unlogged(req);
        crate::log::record(&args, started.elapsed(), &result);
        result
    }

    fn run_unlogged(&self, req: Request<'_>) -> Result<Vec<u8>, GitError> {
        let mut command = Command::new(&self.program);
        command
            .args([
                "--no-pager",
                "--literal-pathspecs",
                "-c",
                "core.quotepath=false",
            ])
            .args(["-c", "color.ui=false"])
            .args(&req.args)
            .current_dir(req.cwd)
            .stdin(if req.stdin.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_MERGE_AUTOEDIT", "no")
            .env("GIT_EDITOR", ":")
            .env("GIT_SEQUENCE_EDITOR", ":")
            .env("GIT_LITERAL_PATHSPECS", "1");
        if !req.optional_locks {
            command.env("GIT_OPTIONAL_LOCKS", "0");
        }
        for name in REMOVED_ENV {
            command.env_remove(name);
        }
        // Config passed as GIT_CONFIG_KEY_<n> / GIT_CONFIG_VALUE_<n> pairs.
        for (name, _) in std::env::vars_os() {
            if name.to_str().is_some_and(|n| {
                n.starts_with("GIT_CONFIG_KEY_") || n.starts_with("GIT_CONFIG_VALUE_")
            }) {
                command.env_remove(name);
            }
        }
        procs::configure(&mut command);
        let mut child = command
            .spawn()
            .map_err(|err| GitError::Start(err.to_string()))?;
        // Killed as a tree only on timeout or cancel: git leaves helpers running on
        // purpose (its file system monitor daemon), which must outlive the command.
        let tree = ProcessTree::attach(&child, req.dies_with_us);

        let stdin_thread = match (child.stdin.take(), req.stdin) {
            (Some(mut pipe), Some(bytes)) => Some(std::thread::spawn(move || {
                // A failed write means git exited early; its exit code tells why.
                let _ = pipe.write_all(&bytes);
            })),
            _ => None,
        };
        let newest_line = Arc::new(Mutex::new(String::new()));
        let line_sink = req.progress.map(|_| newest_line.clone());
        let stderr_thread = child
            .stderr
            .take()
            .map(|pipe| std::thread::spawn(move || read_errors(pipe, line_sink)));
        let (done_tx, done_rx) = mpsc::channel();
        let max_output = req.max_output;
        let stdout_thread = child.stdout.take().map(|pipe| {
            std::thread::spawn(move || {
                let mut out = Vec::new();
                let result = pipe.take(max_output as u64 + 1).read_to_end(&mut out);
                let _ = done_tx.send(());
                (result, out)
            })
        });

        let started = Instant::now();
        let mut stopped = None;
        loop {
            match done_rx.recv_timeout(TICK) {
                Ok(()) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if let Some(progress) = req.progress {
                let line = newest_line
                    .lock()
                    .map(|mut line| std::mem::take(&mut *line))
                    .unwrap_or_default();
                if !line.is_empty() {
                    progress(&line);
                }
            }
            if req.cancel.is_some_and(Cancel::is_cancelled) {
                stopped = Some(GitError::Cancelled);
            } else if started.elapsed() > req.timeout {
                stopped = Some(GitError::TimedOut);
            }
            if stopped.is_some() {
                tree.kill(&mut child);
                break;
            }
        }
        let (read, out) = stdout_thread
            .and_then(|t| t.join().ok())
            .unwrap_or_else(|| (Ok(0), Vec::new()));
        if out.len() > max_output {
            // Still writing: stop it.
            tree.kill(&mut child);
        }
        let status = child.wait();
        if let Some(t) = stdin_thread {
            let _ = t.join();
        }
        let stderr = stderr_thread
            .and_then(|t| t.join().ok())
            .unwrap_or_default();
        if let Some(err) = stopped {
            return Err(err);
        }
        if out.len() > max_output {
            return Err(GitError::TooMuchOutput);
        }
        let status = status.map_err(|err| GitError::Start(err.to_string()))?;
        if let Err(err) = read {
            return Err(GitError::Start(err.to_string()));
        }
        if !status.success() {
            return Err(GitError::Failed {
                code: status.code(),
                message: error_message(&stderr),
            });
        }
        Ok(out)
    }
}

/// Reads error output to its end, so git never waits on a full pipe, and keeps the
/// last [`MAX_STDERR`] bytes, where the reason of a failure is. `newest` gets each
/// finished line (progress ends its lines with a carriage return).
fn read_errors(mut pipe: impl Read, newest: Option<Arc<Mutex<String>>>) -> Vec<u8> {
    let mut kept = Vec::new();
    let mut buffer = [0u8; 8 * 1024];
    while let Ok(n @ 1..) = pipe.read(&mut buffer) {
        kept.extend_from_slice(&buffer[..n]);
        if kept.len() > 2 * MAX_STDERR {
            kept.drain(..kept.len() - MAX_STDERR);
        }
        let Some(newest) = &newest else { continue };
        let ends = |b: &u8| matches!(b, b'\r' | b'\n');
        if let Some(end) = kept.iter().rposition(ends) {
            let start = kept[..end].iter().rposition(ends).map_or(0, |i| i + 1);
            if start < end
                && let Ok(mut newest) = newest.lock()
            {
                *newest = String::from_utf8_lossy(&kept[start..end]).into_owned();
            }
        }
    }
    kept.drain(..kept.len().saturating_sub(MAX_STDERR));
    kept
}

/// The part of git's error output worth showing: the `fatal:`/`error:` lines if
/// there are any, otherwise the last few lines (a hook's own output).
pub fn error_message(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect();
    let important: Vec<&str> = lines
        .iter()
        .copied()
        .filter(|l| l.starts_with("fatal:") || l.starts_with("error:"))
        .collect();
    let chosen = if important.is_empty() {
        &lines[lines.len().saturating_sub(4)..]
    } else {
        &important[important.len().saturating_sub(4)..]
    };
    let message = chosen
        .iter()
        .map(|l| {
            l.strip_prefix("fatal: ")
                .or_else(|| l.strip_prefix("error: "))
                .unwrap_or(l)
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut message = message;
    if let Some((cut, _)) = message.char_indices().nth(1000) {
        message.truncate(cut);
        message.push('…');
    }
    message
}

/// "git version 2.50.0.windows.2" → (2, 50).
fn parse_version(text: &str) -> Option<(u32, u32)> {
    let number = text.strip_prefix("git version ")?;
    let mut parts = number.split('.');
    let major = parts.next()?.trim().parse().ok()?;
    let minor = parts
        .next()?
        .chars()
        .take_while(char::is_ascii_digit)
        .collect::<String>()
        .parse()
        .ok()?;
    Some((major, minor))
}

/// NUL-separated paths for `--pathspec-from-file=- --pathspec-file-nul`.
pub fn pathspec_input<'a>(paths: impl IntoIterator<Item = &'a crate::RepoPath>) -> Vec<u8> {
    let mut input = Vec::new();
    for path in paths {
        input.extend_from_slice(&path.0);
        input.push(0);
    }
    input
}

/// `args` as owned arguments.
pub fn args(list: &[&str]) -> Vec<OsString> {
    list.iter().map(OsString::from).collect()
}

/// `arg` as an argument.
pub fn arg(text: impl AsRef<OsStr>) -> OsString {
    text.as_ref().to_os_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_messages() {
        assert_eq!(parse_version("git version 2.50.0.windows.2"), Some((2, 50)));
        assert_eq!(parse_version("git version 2.25.1"), Some((2, 25)));
        assert_eq!(
            parse_version("git version 2.39.3 (Apple Git-146)"),
            Some((2, 39))
        );
        assert_eq!(parse_version("hg 1"), None);
        assert_eq!(
            error_message(b"hint: something\nerror: pathspec 'x' did not match\nfatal: bad\n"),
            "pathspec 'x' did not match\nbad"
        );
        // A hook's output without error lines: the last lines.
        assert_eq!(
            error_message(b"running lint\n1\n2\n3\nlint failed\n"),
            "1\n2\n3\nlint failed"
        );
    }

    #[test]
    fn error_output_is_read_to_its_end_and_its_end_is_kept() {
        let mut out = "Receiving:  1%\r".repeat(20_000).into_bytes();
        out.extend_from_slice(b"Receiving: 99%\rfatal: the last line\nhalf a li");
        let newest = Arc::new(Mutex::new(String::new()));
        let kept = read_errors(&out[..], Some(newest.clone()));
        assert_eq!(kept.len(), MAX_STDERR);
        assert_eq!(*newest.lock().unwrap(), "fatal: the last line");
        assert!(kept.ends_with(b"half a li"));
    }

    #[test]
    fn git_runs_and_reports_failures() {
        let Some(git) = Git::find() else {
            return; // No git on this machine.
        };
        let dir = std::env::temp_dir();
        assert!(git.check_version(&dir).is_ok());
        let mut req = Request::new(&dir, &["no-such-command-xyz"]);
        req.timeout = Duration::from_secs(20);
        match git.run(req) {
            Err(GitError::Failed { message, .. }) => assert!(!message.is_empty()),
            other => panic!("{other:?}"),
        }
        // Output past the limit fails instead of growing memory.
        let mut req = Request::new(&dir, &["help", "-a"]);
        req.max_output = 10;
        assert_eq!(git.run(req), Err(GitError::TooMuchOutput));
        // A cancelled command stops.
        let cancel = Cancel::default();
        cancel.cancel();
        let mut req = Request::new(&dir, &["help", "-a"]);
        req.cancel = Some(&cancel);
        assert!(matches!(git.run(req), Err(GitError::Cancelled) | Ok(_)));
    }
}
