//! A record of the git commands that ran, for the person to read (the Output view).

use std::ffi::OsString;
use std::sync::OnceLock;
use std::time::Duration;

/// Longest command line kept.
const MAX_CHARS: usize = 500;

/// One finished command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ran {
    /// The command as text, only for reading. Passwords in addresses are left out.
    pub command: String,
    pub took: Duration,
    /// Why it failed.
    pub error: Option<String>,
}

type Sink = Box<dyn Fn(Ran) + Send + Sync>;
static SINK: OnceLock<Sink> = OnceLock::new();

/// Sends every command that runs from now on to `sink`, on the thread that ran it. The
/// first one set stays.
pub fn send_to(sink: impl Fn(Ran) + Send + Sync + 'static) {
    let _ = SINK.set(Box::new(sink));
}

pub(crate) fn record<T>(args: &[OsString], took: Duration, result: &Result<T, crate::GitError>) {
    if let Some(sink) = SINK.get() {
        sink(Ran {
            command: command_text(args),
            took,
            error: result
                .as_ref()
                .err()
                .map(|e| without_passwords(&e.to_string())),
        });
    }
}

fn command_text(args: &[OsString]) -> String {
    let mut text = String::from("git");
    for arg in args {
        let arg = arg.to_string_lossy();
        text.push(' ');
        if arg.is_empty() || arg.contains(char::is_whitespace) {
            text.push('"');
            text.push_str(&arg);
            text.push('"');
        } else {
            text.push_str(&arg);
        }
        if text.chars().nth(MAX_CHARS).is_some() {
            break;
        }
    }
    let text = without_passwords(&text);
    match text.char_indices().nth(MAX_CHARS) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text,
    }
}

/// `text` with the sign-in part of every address (`https://name:token@host`) replaced.
fn without_passwords(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("://") {
        let (before, after) = rest.split_at(at + 3);
        out.push_str(before);
        let host_end = after
            .find(|c: char| c == '/' || c.is_whitespace() || matches!(c, '\'' | '"'))
            .unwrap_or(after.len());
        rest = match after[..host_end].rfind('@') {
            Some(sign_in) => {
                out.push_str("***");
                &after[sign_in..]
            }
            None => after,
        };
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_never_reach_the_log() {
        for (text, expected) in [
            ("https://me:tok@en@host/a", "https://***@host/a"),
            (
                "fatal: 'https://tok@host/a' and ssh://git@h:22/b",
                "fatal: 'https://***@host/a' and ssh://***@h:22/b",
            ),
            ("https://host/a@b", "https://host/a@b"),
            ("no address", "no address"),
        ] {
            assert_eq!(without_passwords(text), expected);
        }
    }

    #[test]
    fn commands_are_shown_short() {
        let args = ["commit", "-m", "two words"].map(OsString::from);
        assert_eq!(command_text(&args), "git commit -m \"two words\"");
        // Cut after the password is gone, never in the middle of it.
        let args = [OsString::from(format!("https://u:{}@h/", "p".repeat(900)))];
        assert_eq!(command_text(&args), "git https://***@h/");
        let args = [OsString::from("é".repeat(900))];
        assert_eq!(command_text(&args).chars().count(), MAX_CHARS + 1);
    }
}
