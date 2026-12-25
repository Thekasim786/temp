//! Editing code in place with AI: an instruction typed under the code, the change shown
//! there as a diff, and nothing in the file touched until it is accepted.
//!
//! The question goes to `knurl-agent edit`, a process of its own per edit, so the
//! editor has no network or key handling. It gets the text on standard input, has no
//! tools, and is ended when the edit is closed. Its answer is untrusted: it is bounded,
//! drawn without control characters, and only ever replaces the lines asked about.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use acp::inline_edit::{MAX_REQUEST, Outcome, Request, Update};
use editor::Editor;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Task, Window, div, prelude::*,
};
use text::Rope;
use text::ops::Edit;
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use crate::actions::inline_edit::{Accept, Submit};
use crate::agent_panel::diff::{self, DiffInput, DiffPreview};
use crate::agent_panel::launch::{self, OwnConfig};
use crate::agent_panel::render::{button, diff_lines};
use crate::child_process::{Running, read_bounded};
use crate::untrusted_text::clean;

/// The most lines, and bytes, one edit replaces.
const MAX_LINES: usize = 2_000;
const MAX_BYTES: usize = 200 * 1024;
/// Text sent along from before and from after the lines: at most this many lines and
/// bytes of each.
const CONTEXT_LINES: usize = 200;
const CONTEXT_BYTES: usize = 24 * 1024;
/// Longest line of the agent's answer read.
const MAX_ANSWER: u64 = 4 * MAX_REQUEST as u64;
/// Longest error message shown, in characters.
const MAX_ERROR: usize = 500;
/// Rows of the gap: while asking, and at most with a change shown.
const ROWS: u32 = 4;
const MAX_ROWS: u32 = 22;

const ACCEPT: &str = if cfg!(target_os = "macos") {
    "Accept (Cmd+Enter)"
} else {
    "Accept (Ctrl+Enter)"
};

/// How to start the agent for an edit, and which model it will ask.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Backend {
    program: PathBuf,
    args: Vec<String>,
    env: Vec<(String, String)>,
    /// "claude-opus-5-6 (anthropic)".
    model: SharedString,
}

impl Backend {
    /// Knurl's own agent as the settings say, or why it cannot be used. Touches the
    /// disk.
    pub(crate) fn find() -> Result<Self, String> {
        let (settings, _) = settings::Settings::load();
        let exe = std::env::current_exe().ok();
        let found = launch::resolve(
            &settings.other,
            None,
            exe.as_deref().and_then(Path::parent),
            jsonrpc::process::find_program,
        );
        Self::from_agents(found, &OwnConfig::read(&settings.other))
    }

    fn from_agents(found: Vec<launch::Launch>, own: &OwnConfig) -> Result<Self, String> {
        let agent = found
            .into_iter()
            .find(|l| l.id == "knurl")
            .ok_or("Knurl Agent is turned off in the settings.")?;
        if let Some(problem) = agent.problem {
            return Err(problem.into());
        }
        let program = agent.program.ok_or("Knurl Agent was not found.")?;
        // The same arguments as for a conversation, with another command.
        let mut args = agent.args;
        match args.first_mut() {
            Some(command) if command == "acp" => *command = "edit".into(),
            _ => return Err("Knurl Agent's arguments are not as expected.".into()),
        }
        let model = match (&own.model, &own.provider) {
            (Some(model), Some(provider)) => format!("{model} ({provider})").into(),
            _ => "the model in your settings".into(),
        };
        Ok(Self {
            program,
            args,
            env: agent.env,
            model,
        })
    }
}

/// The lines an edit is about.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Target {
    /// They end just above the gap; this many of them.
    lines: usize,
    /// Their text, without the last line ending.
    text: String,
    before: String,
    after: String,
    file: String,
    language: String,
}

impl Target {
    /// The lines a selection touches (the cursor's line without one), and the last of
    /// them.
    pub(crate) fn new(
        rope: &Rope,
        (anchor, head): (usize, usize),
        file: String,
        language: String,
    ) -> Result<(Self, usize), String> {
        let lines = text::ops::selected_lines(rope, anchor, head);
        let chars = rope.line_to_char(lines.start)..rope.line_to_char(lines.end);
        let bytes = rope.char_to_byte(chars.end) - rope.char_to_byte(chars.start);
        if lines.len() > MAX_LINES || bytes > MAX_BYTES {
            return Err(format!(
                "Select less: an inline edit changes at most {MAX_LINES} lines (200 KB)."
            ));
        }
        let mut text = rope.slice(chars).to_string();
        if text.ends_with('\n') {
            text.pop();
        }
        let (mut first, mut size) = (lines.start, 0);
        while first > 0 && lines.start - first < CONTEXT_LINES {
            size += rope.line(first - 1).len_bytes();
            if size > CONTEXT_BYTES {
                break;
            }
            first -= 1;
        }
        let (mut end, mut size) = (lines.end, 0);
        while end < rope.len_lines() && end - lines.end < CONTEXT_LINES {
            size += rope.line(end).len_bytes();
            if size > CONTEXT_BYTES {
                break;
            }
            end += 1;
        }
        let between = |a: usize, b: usize| {
            rope.slice(rope.line_to_char(a)..rope.line_to_char(b))
                .to_string()
        };
        let target = Self {
            lines: lines.len(),
            text,
            before: between(first, lines.start),
            after: between(lines.end, end),
            file,
            language,
        };
        Ok((target, lines.end - 1))
    }

    fn request(&self, instruction: String) -> Request {
        Request {
            file: self.file.clone(),
            language: self.language.clone(),
            instruction,
            selection: self.text.clone(),
            before: self.before.clone(),
            after: self.after.clone(),
        }
    }

    /// The edits that put `replacement` in place of the lines, which now end with line
    /// `last`; `None` when they are no longer there as they were.
    pub(crate) fn edits(&self, rope: &Rope, last: usize, replacement: &str) -> Option<Vec<Edit>> {
        let end = last.checked_add(1).filter(|end| *end <= rope.len_lines())?;
        let first = end.checked_sub(self.lines)?;
        let start = rope.line_to_char(first);
        let current = rope.slice(start..rope.line_to_char(end));
        let ending = match current.len_chars().checked_sub(1).map(|i| current.char(i)) {
            Some('\n') => "\n",
            _ => "",
        };
        let same = current.len_bytes() == self.text.len() + ending.len()
            && current
                .slice(..current.len_chars() - ending.len())
                .eq(self.text.as_str());
        if !same {
            return None;
        }
        // Nothing means nothing: the lines go, with their ending.
        let new = match replacement {
            "" => String::new(),
            text => format!("{text}{ending}"),
        };
        let mut edits = crate::prettier::edits(&Rope::from(current), &new);
        for edit in &mut edits {
            edit.range = edit.range.start + start..edit.range.end + start;
        }
        Some(edits)
    }
}

pub(crate) enum InlineEditEvent {
    /// Put this in place of the lines.
    Accept(String),
    /// The view needs a gap of this many rows.
    Resize(u32),
    Close,
}

enum State {
    Asking,
    Working {
        status: SharedString,
        _task: Task<()>,
    },
    Ready {
        replacement: String,
        preview: DiffPreview,
        cost: Option<SharedString>,
    },
    /// The model changed nothing (its words), or something went wrong.
    Note {
        text: SharedString,
        error: bool,
    },
}

pub(crate) struct InlineEdit {
    pub(crate) target: Target,
    backend: Backend,
    input: Entity<Editor>,
    state: State,
    _watching: Subscription,
}

impl EventEmitter<InlineEditEvent> for InlineEdit {}

impl Focusable for InlineEdit {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.focus_handle(cx)
    }
}

impl InlineEdit {
    pub(crate) const ROWS: u32 = ROWS;

    pub(crate) fn new(target: Target, backend: Backend, cx: &mut Context<Self>) -> Self {
        let input = cx.new(Editor::single_line);
        // The placeholder comes and goes with the text.
        let _watching = cx.observe(&input, |_, _, cx| cx.notify());
        Self {
            target,
            backend,
            input,
            state: State::Asking,
            _watching,
        }
    }

    /// Asks the model; again, with an instruction changed after an answer.
    fn submit(&mut self, cx: &mut Context<Self>) {
        let instruction = self.input.read(cx).text().trim().to_owned();
        if instruction.is_empty() || matches!(self.state, State::Working { .. }) {
            return;
        }
        let request = self.target.request(instruction);
        let backend = self.backend.clone();
        let task = cx.spawn(async move |this, cx| {
            let (tx, mut updates) = mpsc::unbounded();
            let mut asking =
                std::pin::pin!(ask(cx.background_executor().clone(), backend, request, tx));
            let result = loop {
                match futures::future::select(&mut asking, updates.next()).await {
                    futures::future::Either::Left((result, _)) => break result,
                    futures::future::Either::Right((None, _)) => break asking.await,
                    futures::future::Either::Right((Some(update), _)) => {
                        this.update(cx, |this, cx| this.progress(update, cx)).ok();
                    }
                }
            };
            let old = this.update(cx, |this, _| this.target.text.clone()).ok();
            let (Some(old), Ok((Outcome::Replace(new), _))) = (old, &result) else {
                this.update(cx, |this, cx| this.finished(result, None, cx))
                    .ok();
                return;
            };
            let input = DiffInput {
                path: PathBuf::new(),
                // As lines, so an added line ending is not a change.
                old_text: Some(as_lines(&old)),
                new_text: as_lines(new),
            };
            let preview = cx
                .background_spawn(async move { diff::preview(&input) })
                .await;
            this.update(cx, |this, cx| this.finished(result, Some(preview), cx))
                .ok();
        });
        self.state = State::Working {
            status: "Waiting for the model…".into(),
            _task: task,
        };
        cx.emit(InlineEditEvent::Resize(ROWS));
        cx.notify();
    }

    /// Ends the request; the instruction stays, to be changed and asked again.
    fn stop(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, State::Working { .. }) {
            self.state = State::Asking;
            cx.notify();
        }
    }

    fn progress(&mut self, update: Update, cx: &mut Context<Self>) {
        let State::Working { status, .. } = &mut self.state else {
            return;
        };
        *status = match update {
            Update::Progress { lines } => match lines {
                0 | 1 => "Writing…".into(),
                n => format!("Writing… {n} lines").into(),
            },
            Update::Retrying { reason } => format!("Trying again: {}", line(&reason)).into(),
            Update::Done { .. } => return,
        };
        cx.notify();
    }

    fn finished(
        &mut self,
        result: Result<(Outcome, Option<u64>), String>,
        preview: Option<DiffPreview>,
        cx: &mut Context<Self>,
    ) {
        let note = |text: &str, error| State::Note {
            text: line(text).into(),
            error,
        };
        self.state = match (result, preview) {
            (Ok((Outcome::Replace(_), _)), Some(p)) if p.lines.is_empty() && !p.too_large => {
                note("The model would leave these lines as they are.", false)
            }
            (Ok((Outcome::Replace(replacement), cost)), Some(preview)) => State::Ready {
                replacement,
                preview,
                cost: cost.map(dollars),
            },
            (Ok((Outcome::Unchanged(words), _)), _) => note(&words, false),
            (Ok(_), None) => note("The answer could not be shown.", true),
            (Err(message), _) => note(&message, true),
        };
        let rows = match &self.state {
            State::Ready { preview, .. } => {
                ROWS + u32::try_from(preview.lines.len()).unwrap_or(MAX_ROWS) + 1
            }
            State::Note { .. } => ROWS + 2,
            _ => ROWS,
        };
        cx.emit(InlineEditEvent::Resize(rows.min(MAX_ROWS)));
        cx.notify();
    }

    fn accept(&mut self, cx: &mut Context<Self>) {
        if let State::Ready { replacement, .. } = &self.state {
            cx.emit(InlineEditEvent::Accept(replacement.clone()));
        }
    }

    /// Why the change could not be made; the edit stays open to try again.
    pub(crate) fn refuse(&mut self, reason: &str, cx: &mut Context<Self>) {
        self.finished(Err(reason.into()), None, cx);
    }

    fn render_input(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.input.read(cx).rope().len_chars() == 0;
        let placeholder = match self.target.lines {
            1 if self.target.text.trim().is_empty() => "What should be written here?".to_owned(),
            1 => "How should this line change?".to_owned(),
            n => format!("How should these {n} lines change?"),
        };
        div()
            .key_context("InlineEditInput")
            .on_action(cx.listener(|this, _: &Submit, _, cx| this.submit(cx)))
            .on_action(cx.listener(|this, _: &Accept, _, cx| this.accept(cx)))
            .flex_1()
            .min_w_0()
            .relative()
            .h(scaled(26.))
            .px_1()
            .flex()
            .items_center()
            .bg(theme::input_background())
            .border_1()
            .border_color(theme::input_border())
            .rounded_sm()
            .child(div().size_full().child(self.input.clone()))
            .when(empty, |d| {
                d.child(
                    div()
                        .absolute()
                        .left(scaled(12.))
                        .text_color(theme::muted_foreground())
                        .child(placeholder),
                )
            })
    }
}

impl Render for InlineEdit {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = |text: SharedString| {
            div()
                .min_w_0()
                .flex_1()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .text_color(theme::muted_foreground())
                .child(text)
        };
        let row = || div().flex().flex_none().items_center().gap_2();
        let ask = |label: &'static str, cx: &mut Context<Self>| {
            button("inline-edit-ask", label, true)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.submit(cx)))
        };
        let (status, content) = match &self.state {
            State::Asking => (
                row()
                    .child(muted(
                        format!(
                            "Sends these lines and the text around them to {}. Enter to ask, Escape to close.",
                            self.backend.model
                        )
                        .into(),
                    ))
                    .child(ask("Ask", cx)),
                None,
            ),
            State::Working { status, .. } => (
                row().child(muted(status.clone())).child(
                    button("inline-edit-stop", "Stop", false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop(cx))),
                ),
                None,
            ),
            State::Ready { preview, cost, .. } => (
                row()
                    .child(muted(
                        format!(
                            "+{} −{}{}  Nothing is changed until you accept.",
                            preview.added,
                            preview.removed,
                            cost.as_ref().map(|c| format!(" · {c}")).unwrap_or_default()
                        )
                        .into(),
                    ))
                    .child(
                        button("inline-edit-accept", ACCEPT, true)
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.accept(cx))),
                    )
                    .child(
                        button("inline-edit-discard", "Discard (Escape)", false).on_click(
                            cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(InlineEditEvent::Close)),
                        ),
                    ),
                Some(diff_lines(preview).into_any_element()),
            ),
            State::Note { text, error } => (
                row()
                    .child(muted("Nothing was changed.".into()))
                    .child(ask("Ask Again", cx)),
                Some(
                    div()
                        .when(*error, |d| d.text_color(theme::error_foreground()))
                        .child(text.clone())
                        .into_any_element(),
                ),
            ),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap_1()
            .p_1()
            .bg(theme::panel_background())
            .font_family(theme::UI_FONT_FAMILY)
            .text_size(scaled(13.))
            .child(row().child(self.render_input(cx)).child(
                icon_button("inline-edit-x", Icon::Close, "Close (Escape)").on_click(
                    cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(InlineEditEvent::Close)),
                ),
            ))
            .child(status)
            .when_some(content, |d, content| {
                d.child(
                    div()
                        .id("inline-edit-content")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(content),
                )
            })
    }
}

fn as_lines(text: &str) -> String {
    match text {
        "" => String::new(),
        text => format!("{text}\n"),
    }
}

/// Outside text as one bounded line.
fn line(text: &str) -> String {
    let text: String = clean(text).split_whitespace().collect::<Vec<_>>().join(" ");
    match text.char_indices().nth(MAX_ERROR) {
        Some((end, _)) => format!("{}…", &text[..end]),
        None => text,
    }
}

/// Billionths of a dollar as "$0.0031".
fn dollars(nanos: u64) -> SharedString {
    let dollars = nanos as f64 / 1e9;
    if nanos > 0 && dollars < 0.0001 {
        return "under $0.0001".into();
    }
    format!("${dollars:.4}").into()
}

/// Runs the agent for one edit. Dropping the future ends it.
async fn ask(
    executor: gpui::BackgroundExecutor,
    backend: Backend,
    request: Request,
    updates: mpsc::UnboundedSender<Update>,
) -> Result<(Outcome, Option<u64>), String> {
    let input = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
    if input.len() > MAX_REQUEST {
        return Err("This is too much text for an inline edit.".into());
    }
    let mut command = Command::new(&backend.program);
    command
        .args(&backend.args)
        .envs(backend.env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    procs::configure(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("Could not start Knurl Agent: {e}"))?;
    let pipes = (child.stdin.take(), child.stdout.take(), child.stderr.take());
    let mut running = Running::new(child);
    let (Some(mut stdin), Some(stdout), Some(stderr)) = pipes else {
        return Err("Could not talk to Knurl Agent.".into());
    };
    std::thread::spawn(move || {
        // An agent that fails early stops reading: its exit says why.
        let _ = stdin.write_all(&input);
    });
    let errors = std::thread::spawn(move || read_bounded(stderr, 64 * 1024).0);
    let answer = std::thread::spawn(move || read_updates(stdout, &updates));
    let status = loop {
        match running.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => executor.timer(Duration::from_millis(30)).await,
            Err(e) => return Err(format!("Knurl Agent: {e}")),
        }
    };
    let answer = answer.join().unwrap_or_default();
    let errors = errors.join().unwrap_or_default();
    match answer {
        Some(answer) if status.success() => Ok(answer),
        _ => {
            let message = String::from_utf8_lossy(&errors);
            let message = message.trim();
            let message = message.strip_prefix("knurl-agent: ").unwrap_or(message);
            Err(if message.is_empty() {
                "Knurl Agent ended without an answer.".into()
            } else {
                message.into()
            })
        }
    }
}

/// Passes on the agent's progress and returns its answer. Stops at anything it does not
/// understand.
fn read_updates(
    output: impl Read,
    updates: &mpsc::UnboundedSender<Update>,
) -> Option<(Outcome, Option<u64>)> {
    let mut output = BufReader::new(output.take(MAX_ANSWER));
    let mut line = String::new();
    loop {
        line.clear();
        if output.read_line(&mut line).ok()? == 0 {
            return None;
        }
        match serde_json::from_str(&line).ok()? {
            Update::Done { result, cost } => return Some((result, cost)),
            update => updates.unbounded_send(update).ok()?,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target(text: &str, anchor: usize, head: usize) -> (Target, usize) {
        Target::new(
            &Rope::from_str(text),
            (anchor, head),
            "a.rs".into(),
            "Rust".into(),
        )
        .unwrap()
    }

    fn apply(text: &str, edits: &[Edit]) -> String {
        text::ops::apply(&Rope::from_str(text), edits).to_string()
    }

    #[test]
    fn an_edit_is_about_whole_lines() {
        let text = "one\ntwo\nthree\nfour\n";
        let (t, last) = target(text, 5, 9);
        assert_eq!((t.text.as_str(), t.lines, last), ("two\nthree", 2, 2));
        assert_eq!((t.before.as_str(), t.after.as_str()), ("one\n", "four\n"));
        // Without a selection, the cursor's line; also an empty last one.
        let (t, last) = target(text, 19, 19);
        assert_eq!((t.text.as_str(), t.lines, last), ("", 1, 4));
        assert_eq!(t.after, "");
    }

    #[test]
    fn the_text_sent_along_is_bounded() {
        let text = "x\n".repeat(1_000);
        let (t, _) = target(&text, 1_000, 1_000);
        assert_eq!(t.before.lines().count(), CONTEXT_LINES);
        assert_eq!(t.after.lines().count(), CONTEXT_LINES);
        let long = format!("{}\nhere\n", "y".repeat(CONTEXT_BYTES + 1));
        let (t, _) = target(&long, long.len() - 2, long.len() - 2);
        assert_eq!((t.text.as_str(), t.before.as_str()), ("here", ""));
        let huge = Rope::from_str(&text.repeat(3));
        let all = (0, huge.len_chars());
        assert!(Target::new(&huge, all, String::new(), String::new()).is_err());
    }

    #[test]
    fn a_change_lands_where_the_lines_are_now() {
        let text = "a\nb\nc\nd";
        let (t, last) = target(text, 2, 5);
        assert_eq!((t.text.as_str(), last), ("b\nc", 2));
        let rope = Rope::from_str(text);
        let edits = t.edits(&rope, last, "b\nC\nnew").unwrap();
        assert_eq!(apply(text, &edits), "a\nb\nC\nnew\nd");
        assert_eq!(edits.len(), 1, "the unchanged line is left alone");
        // Lines were added above meanwhile: the gap moved with them.
        let moved = "0\n0\na\nb\nc\nd";
        let edits = t.edits(&Rope::from_str(moved), 4, "x").unwrap();
        assert_eq!(apply(moved, &edits), "0\n0\na\nx\nd");
        // Nothing in their place deletes them.
        assert_eq!(apply(text, &t.edits(&rope, 2, "").unwrap()), "a\nd");
        // The lines themselves changed, or are gone.
        assert_eq!(t.edits(&Rope::from_str("a\nb\nC\nd"), 2, "x"), None);
        assert_eq!(t.edits(&Rope::from_str("a"), 2, "x"), None);
        assert_eq!(t.edits(&rope, 0, "x"), None);
    }

    #[test]
    fn the_last_line_gets_no_line_ending() {
        let (t, last) = target("a\nb", 3, 3);
        let edits = t.edits(&Rope::from_str("a\nb"), last, "c\nd").unwrap();
        assert_eq!(apply("a\nb", &edits), "a\nc\nd");
        let (t, last) = target("", 0, 0);
        let edits = t.edits(&Rope::from_str(""), last, "new").unwrap();
        assert_eq!(apply("", &edits), "new");
    }

    #[test]
    fn the_agent_is_started_with_its_own_settings() {
        let settings = serde_json::json!({
            "agent.knurl.provider": "ollama",
            "agent.knurl.model": "qwen3",
        });
        let settings = settings.as_object().unwrap();
        let find = |settings: &serde_json::Map<String, serde_json::Value>| {
            let found = launch::resolve(settings, None, None, |name| {
                (name == "knurl-agent").then(|| PathBuf::from(name))
            });
            Backend::from_agents(found, &OwnConfig::read(settings))
        };
        let backend = find(settings).unwrap();
        assert_eq!(
            backend.args,
            ["edit", "--provider", "ollama", "--model", "qwen3"]
        );
        assert_eq!(backend.model, "qwen3 (ollama)");
        assert!(
            find(&Default::default())
                .unwrap_err()
                .contains("Not set up")
        );
    }

    #[test]
    fn answers_are_read_line_by_line() {
        let read = |text: &str| {
            let (tx, mut rx) = mpsc::unbounded();
            let answer = read_updates(text.as_bytes(), &tx);
            drop(tx);
            let mut seen = 0;
            while let Ok(_update) = rx.try_recv() {
                seen += 1;
            }
            (answer, seen)
        };
        let progress = "{\"type\":\"progress\",\"lines\":1}\n";
        let done = "{\"type\":\"done\",\"result\":{\"replace\":\"x\"},\"cost\":5}\n";
        assert_eq!(
            read(&format!("{progress}{progress}{done}")),
            (Some((Outcome::Replace("x".into()), Some(5))), 2)
        );
        assert_eq!(read(progress), (None, 1));
        assert_eq!(read(&format!("nonsense\n{done}")), (None, 0));
    }

    #[test]
    fn outside_text_is_one_tame_line() {
        assert_eq!(line("a\n\tb \u{202e}c"), "a b \u{fffd}c");
        assert_eq!(
            line(&"é".repeat(MAX_ERROR + 9)).chars().count(),
            MAX_ERROR + 1
        );
        assert_eq!(dollars(3_100_000), "$0.0031");
        assert_eq!(dollars(5), "under $0.0001");
    }
}
