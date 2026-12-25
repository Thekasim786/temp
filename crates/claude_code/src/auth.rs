//! Signing in to Claude Code through the official `claude` program's own commands.
//!
//! `claude auth login` opens the browser and finishes by itself once the user agreed
//! there. For when the browser cannot reach it (another computer, a strict firewall)
//! it also prints the page's address and takes the code the page shows. The editor
//! passes these on and never sees a password or a token: Claude Code keeps its own
//! sign-in, shared with every place the user runs it.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::channel::mpsc;
use jsonrpc::process::{self, ServerProcess, Spawned};
use serde_json::Value;

use crate::connection::REMOVED_ENV;

/// How long `auth status` and `auth logout` may take.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20);
/// Output read from one of these commands.
const MAX_OUTPUT: usize = 64 * 1024;
/// The longest code accepted from the user.
const MAX_CODE: usize = 1024;

/// Which kind of account to sign in with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Account {
    /// A Claude subscription (Pro, Max, Team, Enterprise).
    Subscription,
    /// The Anthropic Console: usage billed at API prices.
    Console,
}

impl Account {
    fn argument(self) -> &'static str {
        match self {
            Account::Subscription => "--claudeai",
            Account::Console => "--console",
        }
    }
}

/// Whether Claude Code is signed in (or set up with a key), as it says itself; `None`
/// when it could not say. Waits for the program: call it off the UI thread.
pub fn signed_in(program: &Path, cwd: &Path, env: &[(String, String)]) -> Option<bool> {
    let output = run(program, &["auth", "status", "--json"], cwd, env).ok()?;
    signed_in_from(&output)
}

fn signed_in_from(output: &[u8]) -> Option<bool> {
    serde_json::from_slice::<Value>(output)
        .ok()?
        .get("loggedIn")?
        .as_bool()
}

/// Signs out, everywhere this Claude Code sign-in is used. Waits for the program.
pub fn sign_out(program: &Path, cwd: &Path, env: &[(String, String)]) -> Result<(), String> {
    run(program, &["auth", "logout"], cwd, env)
        .map_err(|e| format!("Claude Code could not sign out: {e}"))?;
    match signed_in(program, cwd, env) {
        Some(true) => Err("Claude Code is still signed in, perhaps with an API key from its settings or the environment.".into()),
        _ => Ok(()),
    }
}

/// Runs a short command and returns what it wrote. It is ended if it takes too long.
fn run(program: &Path, args: &[&str], cwd: &Path, env: &[(String, String)]) -> io::Result<Vec<u8>> {
    let Spawned {
        process,
        stdin,
        stdout,
    } = spawn(program, args, cwd, env)?;
    drop(stdin);
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("claude-command".into())
        .spawn(move || {
            let mut output = Vec::new();
            let result = stdout.take(MAX_OUTPUT as u64).read_to_end(&mut output);
            let _ = tx.send(result.map(|_| output));
        })?;
    let output = rx
        .recv_timeout(COMMAND_TIMEOUT)
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "it did not answer in time"))?;
    drop(process);
    output
}

fn spawn(
    program: &Path,
    args: &[&str],
    cwd: &Path,
    env: &[(String, String)],
) -> io::Result<Spawned> {
    let args: Vec<String> = args.iter().map(|a| a.to_string()).collect();
    process::spawn_with_env_removed(program, &args, cwd, env, REMOVED_ENV)
}

/// What happens during a sign-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    /// The page to sign in on, already checked to be Anthropic's. The program has
    /// tried to open it in the browser.
    Page(String),
    /// The program ended. Whether it worked is for [`signed_in`] to say.
    Ended,
}

/// A sign-in under way. Dropping it cancels it.
pub struct Login {
    process: ServerProcess,
    code: CodeSender,
}

/// Starts signing in; the steps arrive on the receiver.
pub fn login(
    program: &Path,
    account: Account,
    cwd: &Path,
    env: &[(String, String)],
) -> io::Result<(Login, mpsc::UnboundedReceiver<Step>)> {
    let Spawned {
        process,
        stdin,
        stdout,
    } = spawn(program, &["auth", "login", account.argument()], cwd, env)?;
    // At most two steps are ever sent, so nothing needs to bound the channel.
    let (steps, receiver) = mpsc::unbounded();
    std::thread::Builder::new()
        .name("claude-login".into())
        .spawn(move || {
            read_steps(stdout, |step| {
                let _ = steps.unbounded_send(step);
            })
        })?;
    let code = CodeSender(Arc::new(Mutex::new(Box::new(stdin))));
    Ok((Login { process, code }, receiver))
}

impl Login {
    /// The last thing the program complained about (a code it did not accept, say).
    pub fn complaint(&self) -> Option<String> {
        self.process.stderr.last_line()
    }

    pub fn code_sender(&self) -> CodeSender {
        self.code.clone()
    }
}

/// Hands the program the code shown on the sign-in page.
#[derive(Clone)]
pub struct CodeSender(Arc<Mutex<Box<dyn Write + Send>>>);

impl CodeSender {
    /// Writes to the program: call it off the UI thread.
    pub fn send(&self, code: &str) -> Result<(), String> {
        let code = checked_code(code)?;
        let mut stdin = self.0.lock().unwrap_or_else(|p| p.into_inner());
        stdin
            .write_all(format!("{code}\n").as_bytes())
            .and_then(|()| stdin.flush())
            .map_err(|_| "The sign-in has ended; start it again.".into())
    }
}

/// `code` without the space around it, if it can be a code: one short line.
pub fn checked_code(code: &str) -> Result<&str, String> {
    let code = code.trim();
    if code.is_empty() {
        return Err("Paste the code shown on the sign-in page.".into());
    }
    if code.len() > MAX_CODE || !code.chars().all(|c| c.is_ascii_graphic()) {
        return Err("That is not a sign-in code. Copy the code from the sign-in page.".into());
    }
    Ok(code)
}

fn read_steps(mut output: impl Read, mut step: impl FnMut(Step)) {
    let mut line = Vec::new();
    let mut chunk = [0; 4096];
    let mut found = false;
    while let Ok(n @ 1..) = output.read(&mut chunk) {
        if found {
            // Read on, so the program never waits for room.
            continue;
        }
        for &byte in &chunk[..n] {
            if byte != b'\n' {
                if line.len() < MAX_OUTPUT {
                    line.push(byte);
                }
                continue;
            }
            if let Some(page) = page(&String::from_utf8_lossy(&line)) {
                step(Step::Page(page));
                found = true;
                break;
            }
            line.clear();
        }
    }
    step(Step::Ended);
}

/// The sign-in page's address in a line of output, if it is one of Anthropic's own:
/// it is offered to the user to open, so nothing else gets through.
fn page(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let address = line[start..].split_whitespace().next()?;
    let url = url::Url::parse(address).ok()?;
    let host = url.host_str()?;
    let trusted = ["claude.ai", "claude.com", "anthropic.com"]
        .iter()
        .any(|own| {
            host == *own
                || host
                    .strip_suffix(own)
                    .is_some_and(|rest| rest.ends_with('.'))
        });
    let plain = url.username().is_empty() && url.password().is_none() && url.port().is_none();
    (url.scheme() == "https" && trusted && plain).then(|| url.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steps(output: &str) -> Vec<Step> {
        let mut steps = Vec::new();
        read_steps(output.as_bytes(), |s| steps.push(s));
        steps
    }

    #[test]
    fn the_sign_in_page_is_read_from_the_output() {
        let output = "Opening browser to sign in…\nIf the browser didn't open, visit:\n\
                      https://claude.ai/oauth/authorize?code=true&state=x_y-z\n\
                      Paste code here if prompted > ";
        assert_eq!(
            steps(output),
            [
                Step::Page("https://claude.ai/oauth/authorize?code=true&state=x_y-z".into()),
                Step::Ended
            ]
        );
        assert_eq!(steps("Already signed in\n"), [Step::Ended]);
    }

    #[test]
    fn only_anthropics_pages_are_offered() {
        assert!(page("visit: https://platform.claude.com/oauth?x=1").is_some());
        assert!(page("https://console.anthropic.com/a").is_some());
        for bad in [
            "http://claude.ai/a",
            "https://claude.ai.evil.example/a",
            "https://notclaude.ai/a",
            "https://claude.ai@evil.example/a",
            "https://user@claude.ai/a",
            "https://claude.ai:444/a",
            "https://",
            "no address",
        ] {
            assert_eq!(page(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_code_is_one_short_line() {
        assert_eq!(checked_code("  abc#def \n"), Ok("abc#def"));
        assert!(checked_code(" ").is_err());
        assert!(checked_code("a\nb").is_err());
        assert!(checked_code("a b").is_err());
        assert!(checked_code(&"a".repeat(MAX_CODE + 1)).is_err());
    }

    #[test]
    fn a_code_is_sent_as_a_line() {
        #[derive(Clone, Default)]
        struct Sink(Arc<Mutex<Vec<u8>>>);
        impl Write for Sink {
            fn write(&mut self, b: &[u8]) -> io::Result<usize> {
                self.0.lock().unwrap().extend_from_slice(b);
                Ok(b.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        let sink = Sink::default();
        let sender = CodeSender(Arc::new(Mutex::new(Box::new(sink.clone()))));
        sender.send(" abc#def ").unwrap();
        assert!(sender.send("two lines\nhere").is_err());
        assert_eq!(*sink.0.lock().unwrap(), b"abc#def\n");
    }

    #[test]
    fn the_status_is_read_strictly() {
        assert_eq!(signed_in_from(br#"{"loggedIn": true, "x": 1}"#), Some(true));
        assert_eq!(signed_in_from(br#"{"loggedIn": false}"#), Some(false));
        assert_eq!(signed_in_from(br#"{"loggedIn": "yes"}"#), None);
        assert_eq!(signed_in_from(b"unknown command"), None);
    }
}
