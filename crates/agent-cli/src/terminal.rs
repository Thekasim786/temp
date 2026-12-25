//! The terminal as the agent's host: the answer goes to standard output, and
//! everything else (thinking, tools, retries, prompts) goes to standard error, so
//! `knurl-agent ... > answer.md` keeps only the answer.
//!
//! Model text and tool output are untrusted: escape sequences in them could
//! rewrite the screen, change the window title or set the clipboard, and
//! bidirectional controls could make a path read differently from what it is. All
//! of these are replaced before anything is printed.

use std::borrow::Cow;
use std::cell::Cell;
use std::io::{self, BufRead, IsTerminal, Write};

use agent::policy::Approval;
use agent::session::SessionUsage;
use agent::{Host, Update};
use agent_providers::Usage;

use crate::run_command;

/// Longest line read from the user (a prompt or an approval answer), in bytes.
pub const MAX_INPUT_LINE: usize = 1024 * 1024;
/// Longest first line of a tool error shown, in characters.
const MAX_ERROR_LINE: usize = 300;

/// Replaces control characters (except newline and tab) and bidirectional
/// formatting characters with U+FFFD. Borrows when there is nothing to replace.
pub fn clean(text: &str) -> Cow<'_, str> {
    fn unsafe_char(c: char) -> bool {
        (c.is_control() && c != '\n' && c != '\t')
            || matches!(c, '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
    }
    if text.chars().any(unsafe_char) {
        Cow::Owned(
            text.chars()
                .map(|c| if unsafe_char(c) { '\u{FFFD}' } else { c })
                .collect(),
        )
    } else {
        Cow::Borrowed(text)
    }
}

/// Reads one line of at most `max` bytes, without its line ending. `None` at end of
/// input. A longer line is read to its end and refused.
pub fn read_line(input: &mut impl BufRead, max: usize) -> io::Result<Option<String>> {
    let mut bytes = Vec::new();
    let mut too_long = false;
    loop {
        let buffer = input.fill_buf()?;
        if buffer.is_empty() {
            if bytes.is_empty() && !too_long {
                return Ok(None);
            }
            break;
        }
        let (take, found) = match buffer.iter().position(|&b| b == b'\n') {
            Some(i) => (i, true),
            None => (buffer.len(), false),
        };
        if !too_long && bytes.len() + take <= max {
            bytes.extend_from_slice(&buffer[..take]);
        } else {
            too_long = true;
            bytes = Vec::new();
        }
        input.consume(take + usize::from(found));
        if found {
            break;
        }
    }
    if too_long {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("the line is longer than {max} bytes"),
        ));
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    String::from_utf8(bytes)
        .map(Some)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "the line is not valid UTF-8"))
}

/// Reads an approval answer: `y` once, `a` for the rest of the session, anything
/// else denies. Words other than `n`/`no` are passed to the agent as the reason.
pub fn parse_approval(answer: &str) -> Approval {
    let answer = answer.trim();
    match answer.to_ascii_lowercase().as_str() {
        "y" | "yes" => Approval::Once,
        "a" | "always" => Approval::ForSession,
        "" | "n" | "no" => Approval::Deny(None),
        _ => Approval::Deny(Some(answer.to_owned())),
    }
}

/// The session so far: how full the context window is, and the cost.
fn session_line(session: &SessionUsage, window: Option<u32>) -> String {
    let mut out = String::new();
    if let Some(window) = window.filter(|w| *w > 0) {
        let percent = session.context_tokens as f64 * 100.0 / f64::from(window);
        out.push_str(&format!(" · context {percent:.0}% full"));
    }
    out.push_str(&match session.unpriced {
        0 => format!(" · session ${:.4}", session.cost as f64 / 1e9),
        _ => " · cost not known".to_owned(),
    });
    out
}

/// What was printed last, to put a line break between kinds of output.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Last {
    Nothing,
    Text,
    Thinking,
    Status,
}

pub struct TerminalHost {
    /// Whether approval questions can be asked (standard input is a terminal).
    interactive: bool,
    color: bool,
    last: Cell<Last>,
    /// Whether the last text printed left its line open.
    open_line: Cell<bool>,
    usage: Cell<Usage>,
    session: Cell<(SessionUsage, Option<u32>)>,
}

impl TerminalHost {
    pub fn new() -> Self {
        let interactive = io::stdin().is_terminal();
        let color = io::stderr().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Self {
            interactive,
            color,
            last: Cell::new(Last::Nothing),
            open_line: Cell::new(false),
            usage: Cell::new(Usage::default()),
            session: Cell::default(),
        }
    }

    /// Ends the open line, if any, before output of another kind.
    fn switch(&self, to: Last) {
        let from = self.last.replace(to);
        if from != to && self.open_line.replace(false) {
            match from {
                Last::Text => println!(),
                _ => eprintln!(),
            }
        }
    }

    fn dim(&self, text: &str) -> String {
        if self.color {
            format!("\x1b[2m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    /// A line on standard error.
    pub fn status(&self, text: &str) {
        self.switch(Last::Status);
        eprintln!("{}", self.dim(&clean(text)));
    }

    /// The token count of the turn that just ended, then resets it.
    pub fn end_turn(&self) {
        let usage = self.usage.take();
        self.switch(Last::Nothing);
        let input = usage.prompt_tokens();
        if input == 0 && usage.output_tokens == 0 {
            return;
        }
        let cached = if usage.cache_read_tokens > 0 {
            format!(" ({} from cache)", usage.cache_read_tokens)
        } else {
            String::new()
        };
        let (session, window) = self.session.get();
        self.status(&format!(
            "tokens: {input} in{cached}, {} out{}",
            usage.output_tokens,
            session_line(&session, window)
        ));
    }

    fn print_text(&self, text: &str, thinking: bool) {
        if thinking {
            if self.last.get() != Last::Thinking {
                self.switch(Last::Thinking);
                eprintln!("{}", self.dim("· thinking"));
            }
            eprint!("{}", self.dim(&clean(text)));
            let _ = io::stderr().flush();
        } else {
            self.switch(Last::Text);
            print!("{}", clean(text));
            let _ = io::stdout().flush();
        }
        if !text.is_empty() {
            self.open_line.set(!text.ends_with('\n'));
        }
    }
}

impl Host for TerminalHost {
    fn update(&self, update: Update) {
        match update {
            Update::TextDelta(text) => self.print_text(&text, false),
            Update::ThinkingDelta(text) => self.print_text(&text, true),
            Update::Retrying {
                attempt,
                delay,
                reason,
            } => self.status(&format!(
                "retrying in {:.0?} (attempt {attempt}): {reason}",
                delay
            )),
            Update::Compacting => {
                self.status("the conversation is long; summarizing its older part…");
            }
            Update::Compacted { before, after } => {
                self.status(&format!("summarized: about {before} → {after} tokens"));
            }
            Update::CompactionFailed { reason } => {
                self.status(&format!("could not summarize: {reason}"));
            }
            // Shown when it runs; a refused call shows its reason below.
            Update::ToolCall { .. } => {}
            Update::ToolStarted { description, .. } => {
                self.status(&format!("→ {description}"));
            }
            Update::ToolFinished { output, .. } => {
                if output.is_error {
                    let first = output.content.lines().next().unwrap_or_default();
                    let first: String = first.chars().take(MAX_ERROR_LINE).collect();
                    self.status(&format!("  ✗ {first}"));
                }
            }
            Update::Usage {
                request,
                session,
                context_window,
            } => {
                let mut total = self.usage.get();
                let add = |sum: &mut u64, n: u64| *sum = sum.saturating_add(n);
                add(&mut total.input_tokens, request.input_tokens);
                add(&mut total.output_tokens, request.output_tokens);
                add(&mut total.cache_read_tokens, request.cache_read_tokens);
                add(&mut total.cache_write_tokens, request.cache_write_tokens);
                self.usage.set(total);
                self.session.set((session, context_window));
            }
        }
    }

    fn approve(&self, _id: &str, tool: &str, description: &str) -> Approval {
        self.switch(Last::Status);
        if !self.interactive {
            self.status(&format!(
                "not allowed: {description} (approvals need a terminal; standard input is not one)"
            ));
            return Approval::Unavailable;
        }
        if tool == run_command::NAME {
            eprint!(
                "{}\n  [y]es  [a]lways this exact command this session  \
                 [n]o (or type what to do instead): ",
                clean(description)
            );
        } else {
            eprint!(
                "Allow {}: {}?\n  [y]es  [a]lways this session  [n]o (or type what to do instead): ",
                clean(tool),
                clean(description)
            );
        }
        let _ = io::stderr().flush();
        match read_line(&mut io::stdin().lock(), MAX_INPUT_LINE) {
            Ok(Some(answer)) => parse_approval(&answer),
            // End of input or a failed read: no answer means no.
            Ok(None) | Err(_) => {
                eprintln!();
                Approval::Deny(None)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_and_bidi_controls_are_replaced() {
        assert!(matches!(clean("plain text\n\tindented"), Cow::Borrowed(_)));
        assert_eq!(
            clean("a\x1b]52;c;ZXZpbA==\x07b"),
            "a\u{FFFD}]52;c;ZXZpbA==\u{FFFD}b"
        );
        assert_eq!(clean("rm -rf /\rls"), "rm -rf /\u{FFFD}ls");
        assert_eq!(clean("\u{9b}31m"), "\u{FFFD}31m");
        assert_eq!(clean("src/\u{202E}txt.exe"), "src/\u{FFFD}txt.exe");
        assert_eq!(clean("é 日本 🙂"), "é 日本 🙂");
    }

    #[test]
    fn the_session_line_never_shows_a_partial_cost() {
        let mut session = SessionUsage {
            context_tokens: 50_000,
            cost: 12_300_000,
            unpriced: 0,
        };
        assert_eq!(
            session_line(&session, Some(200_000)),
            " · context 25% full · session $0.0123"
        );
        session.unpriced = 1;
        assert_eq!(session_line(&session, None), " · cost not known");
    }

    #[test]
    fn approvals_are_parsed_and_default_to_no() {
        assert_eq!(parse_approval("y"), Approval::Once);
        assert_eq!(parse_approval(" YES "), Approval::Once);
        assert_eq!(parse_approval("a"), Approval::ForSession);
        assert_eq!(parse_approval(""), Approval::Deny(None));
        assert_eq!(parse_approval("no"), Approval::Deny(None));
        assert_eq!(
            parse_approval("use the existing helper instead"),
            Approval::Deny(Some("use the existing helper instead".into()))
        );
    }

    #[test]
    fn lines_are_read_bounded() {
        let mut input = io::BufReader::with_capacity(4, &b"first\r\nsecond\nlast"[..]);
        assert_eq!(
            read_line(&mut input, 100).unwrap().as_deref(),
            Some("first")
        );
        assert_eq!(
            read_line(&mut input, 100).unwrap().as_deref(),
            Some("second")
        );
        assert_eq!(read_line(&mut input, 100).unwrap().as_deref(), Some("last"));
        assert_eq!(read_line(&mut input, 100).unwrap(), None);

        let mut input = io::BufReader::with_capacity(4, &b"far too long\nok\n"[..]);
        assert!(read_line(&mut input, 5).is_err());
        assert_eq!(read_line(&mut input, 5).unwrap().as_deref(), Some("ok"));

        let mut input = &b"\n\xff\n"[..];
        assert_eq!(read_line(&mut input, 5).unwrap().as_deref(), Some(""));
        assert!(read_line(&mut input, 5).is_err());
    }
}
