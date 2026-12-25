//! What the agent panel shows: the conversation as a list of entries, built from the
//! agent's updates. Plain data, no rendering, so it is tested on its own.
//!
//! - **Bounded:** at most [`MAX_ENTRIES`] entries (the oldest go first) and
//!   [`MAX_TEXT`] bytes of text in one message, so an agent that streams without end
//!   cannot grow memory without limit.
//! - **Cleaned:** the agent's text is untrusted. Control characters and bidirectional
//!   overrides (which can make text read differently from what it is) are replaced
//!   with U+FFFD before anything is shown.
//! - **Incremental:** the timeline records which entries changed since the panel last
//!   looked ([`Timeline::take_changes`]), so the list re-measures only those, and
//!   which file changes need a diff preview, computed off the UI thread.

use std::collections::HashMap;
use std::sync::Arc;

use acp::types::{
    ContentBlock, PermissionOption, PlanEntry, SessionUpdate, ToolCall, ToolCallContent,
    ToolCallUpdate, ToolKind,
};
use gpui::SharedString;
use serde_json::Value;
use ui::markdown::Markdown;

use crate::untrusted_text::clean;

use super::attach::Attached;
use super::diff::{DiffInput, DiffPreview};
use super::question::Questions;

/// Entries kept; older ones are dropped.
pub(crate) const MAX_ENTRIES: usize = 1000;
/// Bytes of text kept in one message; the rest is cut.
pub(crate) const MAX_TEXT: usize = 1024 * 1024;
/// Characters kept of a title (tool call, permission request, plan step).
const MAX_TITLE: usize = 500;
/// Characters shown of a question for permission. An agent gets no yes to a longer one.
const MAX_QUESTION: usize = 12_000;
/// Bytes shown of one piece of tool output, and pieces shown of one call.
const MAX_TOOL_TEXT: usize = 32 * 1024;
const MAX_TOOL_TEXTS: usize = 16;
const CUT: &str = "\n… (the rest was not shown: the message is too long)";

/// Text shown in the panel: the agent's (cleaned) string, and a shared copy and its
/// Markdown for rendering, each rebuilt only when asked for after the text changed.
#[derive(Clone, Debug, Default)]
pub(crate) struct Text {
    raw: String,
    shared: Option<SharedString>,
    markdown: Option<Arc<Markdown>>,
}

impl PartialEq for Text {
    fn eq(&self, other: &Self) -> bool {
        self.raw == other.raw
    }
}

impl Text {
    pub(crate) fn new(text: &str) -> Self {
        let mut t = Self::default();
        t.push(text);
        t
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.raw
    }

    fn push(&mut self, chunk: &str) {
        append_bounded(&mut self.raw, &clean(chunk));
        self.shared = None;
        self.markdown = None;
    }

    pub(crate) fn shared(&mut self) -> SharedString {
        self.shared
            .get_or_insert_with(|| SharedString::from(self.raw.clone()))
            .clone()
    }

    /// The text read as Markdown. While an answer streams in this is read again at
    /// most once per frame that shows it, not once per chunk.
    pub(crate) fn markdown(&mut self) -> Arc<Markdown> {
        self.markdown
            .get_or_insert_with(|| Arc::new(ui::markdown::parse(&self.raw)))
            .clone()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Entry {
    /// What the user wrote, and what they attached.
    User(Text, Arc<[Attached]>),
    Agent(Text),
    Thought {
        text: Text,
        expanded: bool,
    },
    Tool(ToolEntry),
    /// The agent's plan for the current turn.
    Plan(Vec<PlanEntry>),
    Permission(Permission),
    /// Claude's questions to the user.
    Questions(Questions),
    Notice {
        text: SharedString,
        error: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ToolEntry {
    /// The call as the agent last described it; its title is cleaned.
    pub call: ToolCall,
    /// The title as it came, up to a little over [`MAX_QUESTION`], if the one in `call`
    /// leaves something out: a question about the call shows it all.
    whole_title: Option<String>,
    /// The call's text output, cleaned and bounded.
    pub texts: Arc<[SharedString]>,
    /// Previews of the call's file changes, computed off the UI thread; `None` while
    /// they are computed.
    pub diffs: Option<Arc<[DiffPreview]>>,
    /// Bumped when the call's content changes, so a stale preview is not stored.
    pub generation: u64,
    pub expanded: bool,
}

impl ToolEntry {
    fn new(mut call: ToolCall) -> Self {
        let whole_title = short_title(&mut call.title);
        let diff = has_diff(&call);
        Self {
            // Edits are shown open: what changed is the point of looking.
            expanded: call.kind == ToolKind::Edit || diff,
            diffs: (!diff).then(|| Arc::from([])),
            texts: tool_texts(&call),
            call,
            whole_title,
            generation: 0,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Permission {
    /// The request's JSON-RPC id, to answer it.
    pub id: Value,
    pub title: SharedString,
    pub options: Vec<PermissionOption>,
    /// The option chosen, or a note that the turn was cancelled; `None` while waiting.
    pub answer: Option<SharedString>,
}

/// Diffs to compute for one tool call.
pub(crate) struct DiffJob {
    pub tool_call_id: String,
    pub generation: u64,
    pub inputs: Vec<DiffInput>,
}

/// What changed since [`Timeline::take_changes`] was last called.
#[derive(Default)]
pub(crate) struct Changes {
    /// `Some(None)`: everything (entries were dropped from the front or cleared);
    /// `Some(Some(i))`: entries from `i` on.
    pub list: Option<Option<usize>>,
    pub diff_jobs: Vec<DiffJob>,
    /// Permission requests that were dropped while still waiting (too many entries):
    /// they must be answered as cancelled.
    pub dropped_permissions: Vec<Value>,
}

#[derive(Default)]
pub(crate) struct Timeline {
    entries: Vec<Entry>,
    /// Tool call ids to their entry's index.
    tools: HashMap<String, usize>,
    changes: Changes,
    /// Tool calls whose diff previews are out of date.
    stale_diffs: Vec<String>,
}

impl Timeline {
    pub(crate) fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// An entry to change; it is measured again.
    pub(crate) fn entry_mut(&mut self, index: usize) -> Option<&mut Entry> {
        if index < self.entries.len() {
            self.changed(index);
        }
        self.entries.get_mut(index)
    }

    /// An entry for rendering only (caches are filled; nothing shown changes).
    pub(crate) fn entry_for_render(&mut self, index: usize) -> Option<&mut Entry> {
        self.entries.get_mut(index)
    }

    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.tools.clear();
        self.stale_diffs.clear();
        self.changes.list = Some(None);
    }

    fn changed(&mut self, index: usize) {
        self.changes.list = match self.changes.list {
            None => Some(Some(index)),
            Some(Some(i)) => Some(Some(i.min(index))),
            Some(None) => Some(None),
        };
    }

    pub(crate) fn take_changes(&mut self) -> Changes {
        let mut changes = std::mem::take(&mut self.changes);
        let mut stale = std::mem::take(&mut self.stale_diffs);
        stale.sort_unstable();
        stale.dedup();
        for id in stale {
            let Some(Entry::Tool(tool)) = self.tools.get(&id).and_then(|&i| self.entries.get(i))
            else {
                continue;
            };
            let inputs = diff_inputs(&tool.call);
            changes.diff_jobs.push(DiffJob {
                tool_call_id: id,
                generation: tool.generation,
                inputs,
            });
        }
        changes
    }

    /// Stores the previews computed for a tool call, unless its content changed since.
    pub(crate) fn set_diffs(&mut self, id: &str, generation: u64, diffs: Arc<[DiffPreview]>) {
        let Some(&index) = self.tools.get(id) else {
            return;
        };
        if let Some(Entry::Tool(tool)) = self.entries.get_mut(index)
            && tool.generation == generation
        {
            tool.diffs = Some(diffs);
            self.changed(index);
        }
    }

    pub(crate) fn push(&mut self, entry: Entry) {
        if let Entry::Tool(tool) = &entry {
            self.tools
                .insert(tool.call.tool_call_id.clone(), self.entries.len());
            if tool.diffs.is_none() {
                self.stale_diffs.push(tool.call.tool_call_id.clone());
            }
        }
        self.changed(self.entries.len());
        self.entries.push(entry);
        if self.entries.len() > MAX_ENTRIES {
            let drop = self.entries.len() - MAX_ENTRIES;
            for mut entry in self.entries.drain(..drop) {
                if let Some((id, answer)) = prompt(&mut entry)
                    && answer.is_none()
                {
                    self.changes.dropped_permissions.push(id.clone());
                }
            }
            self.reindex();
            self.changes.list = Some(None);
        }
    }

    pub(crate) fn notice(&mut self, text: &str, error: bool) {
        self.push(Entry::Notice {
            text: clean_title(text).into(),
            error,
        });
    }

    fn reindex(&mut self) {
        self.tools = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
                Entry::Tool(tool) => Some((tool.call.tool_call_id.clone(), i)),
                _ => None,
            })
            .collect();
    }

    /// Applies an update from the agent.
    pub(crate) fn apply(&mut self, update: SessionUpdate) {
        match update {
            SessionUpdate::UserMessageChunk { content } => self.append(
                &content,
                |t| Entry::User(t, Arc::from([])),
                |e| match e {
                    Entry::User(t, _) => Some(t),
                    _ => None,
                },
            ),
            SessionUpdate::AgentMessageChunk { content } => {
                self.append(&content, Entry::Agent, |e| match e {
                    Entry::Agent(t) => Some(t),
                    _ => None,
                })
            }
            SessionUpdate::AgentThoughtChunk { content } => self.append(
                &content,
                |text| Entry::Thought {
                    text,
                    expanded: false,
                },
                |e| match e {
                    Entry::Thought { text, .. } => Some(text),
                    _ => None,
                },
            ),
            SessionUpdate::ToolCall(call) => match self.tools.get(&call.tool_call_id) {
                Some(&i) => {
                    // Announced again: an update replacing every field.
                    let update = ToolCallUpdate {
                        tool_call_id: call.tool_call_id,
                        title: Some(call.title),
                        kind: Some(call.kind),
                        status: Some(call.status),
                        content: Some(call.content),
                        locations: Some(call.locations),
                    };
                    self.update_tool_at(i, update);
                }
                None => self.push(Entry::Tool(ToolEntry::new(call))),
            },
            SessionUpdate::ToolCallUpdate(update) => self.update_tool(update),
            SessionUpdate::Plan { entries } => {
                let entries = entries
                    .into_iter()
                    .map(|mut e| {
                        e.content = clean_title(&e.content);
                        e
                    })
                    .collect();
                // One plan per turn, replaced as the agent revises it.
                let turn_start = self
                    .entries
                    .iter()
                    .rposition(|e| matches!(e, Entry::User(..)))
                    .unwrap_or(0);
                match self.entries[turn_start..]
                    .iter()
                    .rposition(|e| matches!(e, Entry::Plan(_)))
                {
                    Some(i) => {
                        self.entries[turn_start + i] = Entry::Plan(entries);
                        self.changed(turn_start + i);
                    }
                    None => self.push(Entry::Plan(entries)),
                }
            }
            SessionUpdate::AvailableCommandsUpdate { .. }
            | SessionUpdate::CurrentModeUpdate { .. }
            | SessionUpdate::UsageUpdate { .. }
            | SessionUpdate::Unknown => {}
        }
    }

    pub(crate) fn update_tool(&mut self, update: ToolCallUpdate) {
        match self.tools.get(&update.tool_call_id) {
            Some(&i) => self.update_tool_at(i, update),
            None => self.push(Entry::Tool(ToolEntry::new(ToolCall::from_update(update)))),
        }
    }

    fn update_tool_at(&mut self, index: usize, mut update: ToolCallUpdate) {
        let Some(Entry::Tool(tool)) = self.entries.get_mut(index) else {
            return;
        };
        if let Some(title) = &mut update.title {
            tool.whole_title = short_title(title);
        }
        let content_changed = update
            .content
            .as_ref()
            .is_some_and(|c| *c != tool.call.content);
        tool.call.apply(update);
        if content_changed {
            tool.generation += 1;
            tool.texts = tool_texts(&tool.call);
            if has_diff(&tool.call) {
                tool.diffs = None;
                tool.expanded = true;
                self.stale_diffs.push(tool.call.tool_call_id.clone());
            } else {
                tool.diffs = Some(Arc::from([]));
            }
        }
        self.changed(index);
    }

    /// The title of a tool call, for a permission prompt that only names its id.
    pub(crate) fn tool_title(&self, id: &str) -> Option<&str> {
        match self.tools.get(id).and_then(|&i| self.entries.get(i)) {
            Some(Entry::Tool(tool)) if !tool.call.title.is_empty() => {
                Some(tool.whole_title.as_ref().unwrap_or(&tool.call.title))
            }
            _ => None,
        }
    }

    /// Appends a chunk to the last entry if it is of the same kind (a message arrives
    /// in many chunks), or starts a new one.
    fn append(
        &mut self,
        content: &ContentBlock,
        new: impl FnOnce(Text) -> Entry,
        same: impl FnOnce(&mut Entry) -> Option<&mut Text>,
    ) {
        let chunk = content.display_text();
        if chunk.is_empty() {
            return;
        }
        let last = self.entries.len().wrapping_sub(1);
        if let Some(text) = self.entries.last_mut().and_then(same) {
            text.push(&chunk);
            self.changed(last);
        } else {
            self.push(new(Text::new(&chunk)));
        }
    }

    /// Shows a tool call open (one a permission prompt is about).
    pub(crate) fn expand_tool(&mut self, id: &str) {
        let Some(&index) = self.tools.get(id) else {
            return;
        };
        if let Some(Entry::Tool(tool)) = self.entries.get_mut(index)
            && !tool.expanded
        {
            tool.expanded = true;
            self.changed(index);
        }
    }

    /// The latest questions still waiting for an answer.
    pub(crate) fn waiting_questions(&self) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|e| matches!(e, Entry::Questions(q) if q.answer.is_none()))
    }

    /// Marks permission request or question `id` as withdrawn by the agent, if it still
    /// waits.
    pub(crate) fn cancel_permission(&mut self, id: &Value) {
        for i in (0..self.entries.len()).rev() {
            if let Some((own, answer @ None)) = prompt(&mut self.entries[i])
                && own == id
            {
                *answer = Some("Withdrawn by the agent".into());
                return self.changed(i);
            }
        }
    }

    /// Whether the user has to answer something for the agent to go on.
    pub(crate) fn waits_for_answer(&self) -> bool {
        // Only what came since the user's last message can.
        (self.entries.iter().rev())
            .take_while(|entry| !matches!(entry, Entry::User(..)))
            .any(|entry| match entry {
                Entry::Permission(p) => p.answer.is_none(),
                Entry::Questions(q) => q.answer.is_none(),
                _ => false,
            })
    }

    /// What the agent wrote since the user's last message.
    pub(crate) fn answer(&self) -> String {
        let own = (self.entries.iter().rev())
            .take_while(|entry| !matches!(entry, Entry::User(..)))
            .filter_map(|entry| match entry {
                Entry::Agent(text) => Some(text.as_str()),
                _ => None,
            });
        let mut parts: Vec<_> = own.collect();
        parts.reverse();
        parts.join("\n\n")
    }

    /// What the user wrote.
    pub(crate) fn asked(&self) -> String {
        let own = self.entries.iter().filter_map(|entry| match entry {
            Entry::User(text, _) => Some(text.as_str()),
            _ => None,
        });
        own.collect::<Vec<_>>().join("\n\n")
    }

    pub(crate) fn tool_call(&self, id: &str) -> Option<&ToolCall> {
        match self.entries.get(*self.tools.get(id)?)? {
            Entry::Tool(tool) => Some(&tool.call),
            _ => None,
        }
    }

    /// Permission requests and questions still waiting: their ids, with their entries
    /// marked as cancelled.
    pub(crate) fn cancel_permissions(&mut self) -> Vec<Value> {
        let mut ids = Vec::new();
        for i in 0..self.entries.len() {
            if let Some((id, answer @ None)) = prompt(&mut self.entries[i]) {
                *answer = Some("Cancelled".into());
                ids.push(id.clone());
                self.changed(i);
            }
        }
        ids
    }
}

/// The id and the answer of an entry the user has to answer.
fn prompt(entry: &mut Entry) -> Option<(&Value, &mut Option<SharedString>)> {
    match entry {
        Entry::Permission(p) => Some((&p.id, &mut p.answer)),
        Entry::Questions(q) => Some((&q.id, &mut q.answer)),
        _ => None,
    }
}

fn has_diff(call: &ToolCall) -> bool {
    call.content
        .iter()
        .any(|c| matches!(c, ToolCallContent::Diff { .. }))
}

fn tool_texts(call: &ToolCall) -> Arc<[SharedString]> {
    call.content
        .iter()
        .filter_map(|c| match c {
            ToolCallContent::Content { content } => {
                let text = content.display_text();
                let text = text.trim_end();
                (!text.is_empty()).then(|| {
                    let mut shown = String::new();
                    append_bounded_to(&mut shown, &clean(text), MAX_TOOL_TEXT);
                    SharedString::from(shown)
                })
            }
            ToolCallContent::Terminal { .. } => Some(SharedString::from(
                "(A terminal: Knurl does not offer terminals to agents.)",
            )),
            _ => None,
        })
        .take(MAX_TOOL_TEXTS)
        .collect()
}

fn diff_inputs(call: &ToolCall) -> Vec<DiffInput> {
    call.content
        .iter()
        .filter_map(|c| match c {
            ToolCallContent::Diff {
                path,
                old_text,
                new_text,
            } => Some(DiffInput {
                path: path.clone(),
                old_text: old_text.clone(),
                new_text: new_text.clone(),
            }),
            _ => None,
        })
        .collect()
}

/// Makes `title` a [`clean_title`]; gives what it was if that changed it.
fn short_title(title: &mut String) -> Option<String> {
    let short = clean_title(title);
    let whole = std::mem::replace(title, short);
    (whole != *title).then(|| whole.chars().take(MAX_QUESTION + 1).collect())
}

/// What an agent asks permission for, cleaned, and whether that is all of it: the user must
/// not agree to something whose end they did not see.
pub(crate) fn question_text(text: &str) -> (String, bool) {
    let whole = text.chars().nth(MAX_QUESTION).is_none();
    let shown: String = text.chars().take(MAX_QUESTION).collect();
    let mut shown = clean(&shown).into_owned();
    if !whole {
        shown.push('…');
    }
    (shown, whole)
}

/// A one-line, bounded, cleaned title.
pub(crate) fn clean_title(text: &str) -> String {
    let line: String = text
        .chars()
        .take(MAX_TITLE)
        .map(|c| {
            if matches!(c, '\n' | '\r' | '\t') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let mut out = clean(&line).into_owned();
    if text.chars().nth(MAX_TITLE).is_some() {
        out.push('…');
    }
    out
}

/// Appends `chunk` to `text` while it stays within [`MAX_TEXT`]; past that, the cut is
/// marked once and later chunks are dropped.
fn append_bounded(text: &mut String, chunk: &str) {
    append_bounded_to(text, chunk, MAX_TEXT);
}

fn append_bounded_to(text: &mut String, chunk: &str, max: usize) {
    if text.ends_with(CUT) {
        return;
    }
    if text.len() + chunk.len() <= max {
        text.push_str(chunk);
        return;
    }
    let mut room = max.saturating_sub(text.len());
    while room > 0 && !chunk.is_char_boundary(room) {
        room -= 1;
    }
    text.push_str(&chunk[..room]);
    text.push_str(CUT);
}

#[cfg(test)]
mod tests {
    use super::*;
    use acp::types::{PlanPriority, PlanStatus, ToolCallStatus};

    fn text(t: &str) -> ContentBlock {
        ContentBlock::text(t)
    }

    fn call(id: &str, title: &str) -> ToolCall {
        ToolCall {
            tool_call_id: id.into(),
            title: title.into(),
            kind: ToolKind::Read,
            status: ToolCallStatus::Pending,
            content: Vec::new(),
            locations: Vec::new(),
        }
    }

    fn messages(t: &Timeline) -> Vec<(&'static str, &str)> {
        t.entries()
            .iter()
            .filter_map(|e| match e {
                Entry::User(t, _) => Some(("user", t.as_str())),
                Entry::Agent(t) => Some(("agent", t.as_str())),
                Entry::Thought { text, .. } => Some(("thought", text.as_str())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn chunks_join_into_messages() {
        let mut t = Timeline::default();
        t.push(Entry::User(Text::new("Fix it"), Arc::from([])));
        t.apply(SessionUpdate::AgentThoughtChunk {
            content: text("Let me "),
        });
        t.apply(SessionUpdate::AgentThoughtChunk {
            content: text("look."),
        });
        t.apply(SessionUpdate::AgentMessageChunk {
            content: text("Done"),
        });
        t.apply(SessionUpdate::AgentMessageChunk { content: text(".") });
        t.apply(SessionUpdate::AgentMessageChunk { content: text("") });
        assert_eq!(
            messages(&t),
            [
                ("user", "Fix it"),
                ("thought", "Let me look."),
                ("agent", "Done.")
            ]
        );
    }

    #[test]
    fn changes_name_the_first_entry_to_measure_again() {
        let mut t = Timeline::default();
        t.push(Entry::User(Text::new("a"), Arc::from([])));
        t.apply(SessionUpdate::AgentMessageChunk { content: text("b") });
        assert_eq!(t.take_changes().list, Some(Some(0)));
        assert_eq!(t.take_changes().list, None, "taken once");
        t.apply(SessionUpdate::AgentMessageChunk { content: text("c") });
        assert_eq!(
            t.take_changes().list,
            Some(Some(1)),
            "only the growing message"
        );
        t.clear();
        assert_eq!(t.take_changes().list, Some(None));
    }

    #[test]
    fn tool_calls_are_updated_in_place() {
        let mut t = Timeline::default();
        t.apply(SessionUpdate::ToolCall(call("c1", "Read\nmain.rs")));
        t.apply(SessionUpdate::AgentMessageChunk {
            content: text("Reading"),
        });
        t.apply(SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: "c1".into(),
            status: Some(ToolCallStatus::Completed),
            ..ToolCallUpdate::default()
        }));
        // An update for a call never announced starts it.
        t.update_tool(ToolCallUpdate {
            tool_call_id: "c2".into(),
            title: Some("Run tests".into()),
            ..ToolCallUpdate::default()
        });
        assert!(matches!(
            &t.entries()[0],
            Entry::Tool(c) if c.call.status == ToolCallStatus::Completed
                && c.call.title == "Read main.rs"
        ));
        assert_eq!(t.tool_title("c2"), Some("Run tests"));
        assert_eq!(t.len(), 3);
    }

    #[test]
    fn file_changes_queue_one_diff_and_stale_results_are_ignored() {
        let diff = |new: &str| ToolCallContent::Diff {
            path: "a.rs".into(),
            old_text: Some("x\n".into()),
            new_text: new.into(),
        };
        let mut t = Timeline::default();
        let mut edit = call("e", "Edit a.rs");
        edit.content = vec![diff("y\n")];
        t.apply(SessionUpdate::ToolCall(edit));
        t.update_tool(ToolCallUpdate {
            tool_call_id: "e".into(),
            content: Some(vec![diff("z\n")]),
            ..ToolCallUpdate::default()
        });
        let jobs = t.take_changes().diff_jobs;
        assert_eq!(jobs.len(), 1, "one job per call, for its latest content");
        assert_eq!(jobs[0].generation, 1);
        assert_eq!(jobs[0].inputs[0].new_text, "z\n");

        t.set_diffs("e", 0, Arc::from([]));
        assert!(matches!(&t.entries()[0], Entry::Tool(tool) if tool.diffs.is_none()));
        t.set_diffs("e", 1, Arc::from([]));
        assert!(matches!(&t.entries()[0], Entry::Tool(tool) if tool.diffs.is_some()));

        // A status change keeps the preview.
        t.update_tool(ToolCallUpdate {
            tool_call_id: "e".into(),
            status: Some(ToolCallStatus::Completed),
            ..ToolCallUpdate::default()
        });
        assert!(t.take_changes().diff_jobs.is_empty());
    }

    #[test]
    fn tool_output_is_cleaned_and_bounded() {
        let mut t = Timeline::default();
        let mut run = call("r", "Run");
        run.content = vec![
            ToolCallContent::Content {
                content: text("ok\x07\n"),
            },
            ToolCallContent::Content {
                content: text(&"x".repeat(MAX_TOOL_TEXT * 2)),
            },
        ];
        t.apply(SessionUpdate::ToolCall(run));
        let Entry::Tool(tool) = &t.entries()[0] else {
            panic!("expected a tool call")
        };
        assert_eq!(tool.texts[0].as_ref(), "ok\u{fffd}");
        assert!(tool.texts[1].len() <= MAX_TOOL_TEXT + CUT.len());
        assert!(tool.diffs.is_some(), "nothing to diff");
    }

    #[test]
    fn a_turn_keeps_one_plan() {
        let plan = |status| {
            vec![PlanEntry {
                content: "Step".into(),
                priority: PlanPriority::Medium,
                status,
            }]
        };
        let mut t = Timeline::default();
        t.push(Entry::User(Text::new("one"), Arc::from([])));
        t.apply(SessionUpdate::Plan {
            entries: plan(PlanStatus::Pending),
        });
        t.apply(SessionUpdate::AgentMessageChunk {
            content: text("working"),
        });
        t.apply(SessionUpdate::Plan {
            entries: plan(PlanStatus::Completed),
        });
        assert_eq!(t.len(), 3);
        assert_eq!(t.entries()[1], Entry::Plan(plan(PlanStatus::Completed)));
        t.push(Entry::User(Text::new("two"), Arc::from([])));
        t.apply(SessionUpdate::Plan {
            entries: plan(PlanStatus::Pending),
        });
        assert_eq!(t.len(), 5, "a new turn gets its own plan");
    }

    #[test]
    fn everything_is_bounded() {
        let mut t = Timeline::default();
        t.push(Entry::Permission(Permission {
            id: Value::from(7),
            title: "Edit".into(),
            options: Vec::new(),
            answer: None,
        }));
        for i in 0..MAX_ENTRIES + 10 {
            t.apply(SessionUpdate::ToolCall(call(&format!("c{i}"), "x")));
        }
        assert_eq!(t.len(), MAX_ENTRIES);
        let changes = t.take_changes();
        assert_eq!(changes.list, Some(None));
        assert_eq!(changes.dropped_permissions, [Value::from(7)]);
        // The index still points at the right entries after old ones were dropped.
        t.update_tool(ToolCallUpdate {
            tool_call_id: format!("c{}", MAX_ENTRIES + 9),
            title: Some("last".into()),
            ..ToolCallUpdate::default()
        });
        assert_eq!(t.len(), MAX_ENTRIES);
        assert!(matches!(t.entries().last(), Some(Entry::Tool(c)) if c.call.title == "last"));

        let mut t = Timeline::default();
        let big = "é".repeat(MAX_TEXT / 4);
        for _ in 0..3 {
            t.apply(SessionUpdate::AgentMessageChunk {
                content: text(&big),
            });
        }
        let Entry::Agent(message) = &t.entries()[0] else {
            panic!("expected the agent's message")
        };
        assert!(message.as_str().len() <= MAX_TEXT + CUT.len());
        assert!(message.as_str().ends_with(CUT));
        t.apply(SessionUpdate::AgentMessageChunk {
            content: text("more"),
        });
        assert!(matches!(&t.entries()[0], Entry::Agent(m) if m.as_str().ends_with(CUT)));

        let long = "t".repeat(MAX_TITLE * 2);
        assert_eq!(clean_title(&long).chars().count(), MAX_TITLE + 1);
    }

    #[test]
    fn questions_are_shown_whole_or_marked() {
        let command = format!("Run\n{}\u{202e}", "x".repeat(MAX_TITLE * 2));
        let (shown, whole) = question_text(&command);
        assert!(whole && shown.starts_with("Run\nx") && shown.ends_with("x\u{fffd}"));
        let (shown, whole) = question_text(&"x".repeat(MAX_QUESTION + 1));
        assert!(!whole && shown.chars().count() == MAX_QUESTION + 1);
        assert!(question_text(&"x".repeat(MAX_QUESTION)).1);

        // A question that only names the call gets its title, not the short one in the list.
        let mut t = Timeline::default();
        t.apply(SessionUpdate::ToolCall(call("c", &command)));
        assert_eq!(t.tool_title("c"), Some(command.as_str()));
        t.apply(SessionUpdate::ToolCall(call(
            "c",
            &"y".repeat(MAX_QUESTION * 2),
        )));
        assert!(!question_text(t.tool_title("c").unwrap()).1);
        t.apply(SessionUpdate::ToolCall(call("c", "Run tests")));
        assert_eq!(t.tool_title("c"), Some("Run tests"));
    }

    #[test]
    fn agent_text_is_cleaned() {
        let mut t = Timeline::default();
        t.apply(SessionUpdate::AgentMessageChunk {
            content: text("rm \u{202e}fdp.exe\x1b[2J\r\nok\rdone\t!"),
        });
        assert_eq!(
            messages(&t),
            [("agent", "rm \u{fffd}fdp.exe\u{fffd}[2J\nok\ndone\t!")]
        );
        assert!(matches!(clean("plain\n"), std::borrow::Cow::Borrowed(_)));
    }

    #[test]
    fn cancelling_answers_waiting_permissions_once() {
        let mut t = Timeline::default();
        for id in [1, 2] {
            t.push(Entry::Permission(Permission {
                id: Value::from(id),
                title: "Edit".into(),
                options: Vec::new(),
                answer: (id == 2).then(|| "Allow".into()),
            }));
        }
        assert_eq!(t.cancel_permissions(), vec![Value::from(1)]);
        assert!(t.cancel_permissions().is_empty());
    }
}
