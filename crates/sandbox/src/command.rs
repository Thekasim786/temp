//! Running one command in the sandbox.

use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

/// Longest a command may run.
pub const MAX_TIME: Duration = Duration::from_secs(600);
/// Most arguments of a command, the program included, and their length together in bytes.
pub const MAX_ARGUMENTS: usize = 256;
pub const MAX_ARGUMENT_BYTES: usize = 24 * 1024;

/// A command as the user agreed to it: a program and its arguments, not a line for a shell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Command {
    /// The program, looked up on `PATH` unless it is a path, and its arguments.
    pub argv: Vec<String>,
    /// The project: the only folder the command may change, and where it starts.
    pub root: PathBuf,
    /// Everything the command started is ended after this, at most [`MAX_TIME`].
    pub timeout: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    /// The program ended with this code.
    Exited(i32),
    TimedOut,
    Cancelled,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub end: End,
    /// Standard output and standard error as they came, the middle left out if long.
    pub output: String,
    /// What the sandbox itself has to say, for example that it removed a `.git` folder that
    /// the command made. For the user and the model.
    pub notes: Vec<String>,
}

/// Whether commands can run: the account is set up and the helper is there. The text says
/// what is missing. Reads the credential store, so not for the UI thread.
pub fn ready() -> Result<(), String> {
    #[cfg(windows)]
    return crate::windows::ready();
    #[cfg(not(windows))]
    Err("There is a sandbox for commands only on Windows so far.".into())
}

/// The folders of programs that the user opened to commands, besides the project.
pub fn readable() -> Vec<PathBuf> {
    #[cfg(windows)]
    return crate::windows::readable();
    #[cfg(not(windows))]
    Vec::new()
}

/// Runs `command` in the sandbox and waits for it, or until `cancel` is set. Never runs it
/// outside the sandbox: whatever is missing is an error.
pub fn run(command: &Command, cancel: &AtomicBool) -> Result<Outcome, String> {
    let bytes: usize = command.argv.iter().map(String::len).sum();
    if command
        .argv
        .first()
        .is_none_or(|program| program.is_empty())
    {
        return Err("There is no program to run.".into());
    }
    if command.argv.len() > MAX_ARGUMENTS || bytes > MAX_ARGUMENT_BYTES {
        return Err("The command is too long.".into());
    }
    if command.argv.iter().any(|argument| argument.contains('\0')) {
        return Err("The command has a character that no program can be given.".into());
    }
    ready()?;
    #[cfg(windows)]
    return crate::windows::run(command, cancel);
    #[cfg(not(windows))]
    {
        let _ = cancel;
        Err("There is a sandbox for commands only on Windows so far.".into())
    }
}
