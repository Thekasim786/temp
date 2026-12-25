//! Claude Code's output, one JSON message per line, decoded into what the editor
//! acts on. No input or output happens here, so every case is tested directly.
//!
//! The messages, as the `claude` program writes them with `--output-format
//! stream-json --verbose --include-partial-messages`:
//!
//! - `system` (`init` names the session, model and permission mode; others report
//!   status, retries and compaction),
//! - `stream_event`: pieces of the model's answer as they arrive (text and thinking
//!   are shown from these),
//! - `assistant`: each finished block of the answer (tool calls are taken from these,
//!   with their complete input),
//! - `user`: the results of tool calls,
//! - `result`: the end of a turn,
//! - `control_request` / `control_response` / `control_cancel_request`: the control
//!   protocol (permission prompts, and answers to the editor's own requests).
//!
//! Everything is untrusted: fields of the wrong type are ignored, identifiers and
//! texts are bounded, and the state kept between messages has fixed limits.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::PathBuf;

use acp::types::{
    ContentBlock, PermissionOption, PermissionOptionKind, SessionUpdate, StopReason, ToolCall,
    ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolKind,
};
use serde_json::{Map, Value};

use crate::question::{self, Question};
use crate::tools::{self, cut};

/// Longest identifier accepted (request and tool call ids).
const MAX_ID: usize = 256;
/// Tool calls remembered until their result arrives.
const MAX_OPEN_TOOLS: usize = 512;
/// Message ids remembered as streamed (only the last few matter).
const MAX_STREAMED: usize = 8;
/// Longest tool output kept.
const MAX_RESULT_TEXT: usize = 32 * 1024;
/// Suggestions of one permission prompt kept.
const MAX_SUGGESTIONS: usize = 8;
/// Longest error text kept.
const MAX_ERROR: usize = 2000;

/// What the editor shows or acts on.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The session started (Claude Code's `system/init`).
    Started {
        session_id: String,
        model: Option<String>,
        permission_mode: Option<String>,
    },
    /// A change to the conversation, in the editor's agent terms.
    Update(SessionUpdate),
    /// Claude Code switched its permission mode.
    ModeChanged(String),
    /// A tool needs the user's permission. Answer it with
    /// [`crate::ClaudeClient::answer_permission`].
    Permission {
        id: String,
        tool_call: ToolCallUpdate,
        options: Vec<PermissionOption>,
    },
    /// Claude asks the user something. Answer it with
    /// [`crate::ClaudeClient::answer_questions`], or decline it like a permission.
    Questions {
        id: String,
        questions: Vec<Question>,
    },
    /// Claude Code no longer needs the answer to prompt `id`.
    PermissionCancelled(String),
    /// Something to tell the user that is not part of the answer.
    Notice {
        text: String,
        error: bool,
    },
    TurnEnded(TurnEnd),
    /// The program exited or its output broke.
    Closed {
        error: Option<String>,
    },
}

/// How a turn ended.
#[derive(Clone, Debug, PartialEq)]
pub struct TurnEnd {
    pub stop_reason: StopReason,
    /// Why the turn failed, if it did.
    pub error: Option<String>,
}

/// Option ids of the permission prompts.
pub const ALLOW: &str = "allow";
pub const ALLOW_FOR_SESSION: &str = "allow_session";
pub const DENY: &str = "deny";

/// One decoded message.
#[derive(Debug, PartialEq)]
pub(crate) enum Inbound {
    Event(Event),
    /// The answer to one of the editor's control requests.
    ControlResponse {
        request_id: String,
        result: Result<Value, String>,
    },
    /// A permission prompt: the event to show, and what answering it needs.
    Permission {
        event: Event,
        request_id: String,
        input: Value,
        suggestions: Vec<Value>,
    },
    /// A control request the editor does not support; it is answered with an error.
    Unsupported {
        request_id: String,
        subtype: String,
    },
}

/// Decodes Claude Code's messages; keeps what is needed between them.
pub(crate) struct Decoder {
    root: PathBuf,
    /// Tokens of the context window in use, and its size (0 while not known).
    context: (u64, u64),
    /// Messages whose text arrived in pieces, so their finished blocks are not shown
    /// again.
    streamed: VecDeque<String>,
    /// The last thing shown was answer text: a new text block starts a new paragraph.
    after_text: bool,
    /// Tool calls waiting for their result: their kind and what is shown for them.
    open_tools: HashMap<String, (ToolKind, Vec<ToolCallContent>)>,
    open_order: VecDeque<String>,
    /// Tool calls shown another way (a to-do list is shown as the plan).
    hidden_tools: HashSet<String>,
    /// Tool calls the user did not allow.
    denied_tools: HashSet<String>,
    /// A retry was already reported this turn.
    retried: bool,
}

impl Decoder {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self {
            root,
            context: (0, 0),
            streamed: VecDeque::new(),
            after_text: false,
            open_tools: HashMap::new(),
            open_order: VecDeque::new(),
            hidden_tools: HashSet::new(),
            denied_tools: HashSet::new(),
            retried: false,
        }
    }

    /// Decodes one line of output. Lines that are not JSON objects, and messages the
    /// editor does not use, give nothing.
    /// The user did not allow tool call `id`: its failure is shown as "not run".
    pub(crate) fn denied(&mut self, id: String) {
        if self.denied_tools.len() >= MAX_OPEN_TOOLS {
            self.denied_tools.clear();
        }
        self.denied_tools.insert(id);
    }

    /// Decodes a message of a saved conversation ([`crate::history`]): only what is
    /// shown comes out.
    pub(crate) fn replay(&mut self, m: &Map<String, Value>) -> Vec<Event> {
        self.message(m)
            .into_iter()
            .filter_map(|inbound| match inbound {
                Inbound::Event(event @ (Event::Update(_) | Event::Notice { .. })) => Some(event),
                _ => None,
            })
            .collect()
    }

    /// The user wrote: the next answer text starts a new message, not a paragraph.
    pub(crate) fn user_spoke(&mut self) {
        self.after_text = false;
    }

    /// Tool calls still waiting for their result, oldest first; forgets them.
    pub(crate) fn unfinished_tools(&mut self) -> Vec<String> {
        self.open_tools.clear();
        self.open_order.drain(..).collect()
    }

    pub(crate) fn line(&mut self, line: &[u8]) -> Vec<Inbound> {
        match serde_json::from_slice::<Value>(line) {
            Ok(Value::Object(message)) => self.message(&message),
            _ => Vec::new(),
        }
    }

    fn message(&mut self, m: &Map<String, Value>) -> Vec<Inbound> {
        let mut out = Vec::new();
        match str_of(m, "type") {
            Some("stream_event") if is_main(m) => {
                if let Some(event) = m.get("event").and_then(Value::as_object) {
                    self.stream_event(event, &mut out);
                }
            }
            Some("assistant") => {
                if let Some(message) = m.get("message").and_then(Value::as_object) {
                    if is_main(m) {
                        self.context_used(message, &mut out);
                    }
                    self.assistant(message, is_main(m), &mut out);
                }
            }
            Some("user") => {
                if let Some(message) = m.get("message").and_then(Value::as_object) {
                    self.tool_results(message, &mut out);
                }
            }
            Some("system") => self.system(m, &mut out),
            Some("result") => {
                self.context_window(m, &mut out);
                out.push(Inbound::Event(self.result(m)));
            }
            Some("control_request") => {
                if let Some(inbound) = self.control_request(m) {
                    out.push(inbound);
                }
            }
            Some("control_response") => {
                if let Some(inbound) = control_response(m) {
                    out.push(inbound);
                }
            }
            Some("control_cancel_request") => {
                if let Some(id) = id_of(m, "request_id") {
                    out.push(Inbound::Event(Event::PermissionCancelled(id)));
                }
            }
            _ => {}
        }
        out
    }

    fn stream_event(&mut self, event: &Map<String, Value>, out: &mut Vec<Inbound>) {
        match str_of(event, "type") {
            Some("message_start") => {
                let id = event
                    .get("message")
                    .and_then(Value::as_object)
                    .and_then(|m| id_of(m, "id"));
                if let Some(id) = id {
                    if self.streamed.len() == MAX_STREAMED {
                        self.streamed.pop_front();
                    }
                    self.streamed.push_back(id);
                }
            }
            Some("content_block_start") => {
                let kind = event
                    .get("content_block")
                    .and_then(Value::as_object)
                    .and_then(|b| str_of(b, "type"));
                if kind == Some("text") && self.after_text {
                    out.push(update(SessionUpdate::AgentMessageChunk {
                        content: ContentBlock::text("\n\n"),
                    }));
                }
            }
            Some("content_block_delta") => {
                let Some(delta) = event.get("delta").and_then(Value::as_object) else {
                    return;
                };
                match str_of(delta, "type") {
                    Some("text_delta") => {
                        if let Some(text) = str_of(delta, "text") {
                            self.text(text, out);
                        }
                    }
                    Some("thinking_delta") => {
                        if let Some(text) = str_of(delta, "thinking") {
                            self.thought(text, out);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, text: &str, out: &mut Vec<Inbound>) {
        if text.is_empty() {
            return;
        }
        self.after_text = true;
        out.push(update(SessionUpdate::AgentMessageChunk {
            content: ContentBlock::text(text),
        }));
    }

    fn thought(&mut self, text: &str, out: &mut Vec<Inbound>) {
        // With thinking hidden (the default on newer models) only empty pieces come.
        if text.is_empty() {
            return;
        }
        self.after_text = false;
        out.push(update(SessionUpdate::AgentThoughtChunk {
            content: ContentBlock::text(text),
        }));
    }

    /// A finished block of the answer. Text and thinking are shown from here only if
    /// they did not arrive in pieces; a subagent's text is not shown, its tool calls
    /// are.
    fn assistant(&mut self, message: &Map<String, Value>, main: bool, out: &mut Vec<Inbound>) {
        let streamed = id_of(message, "id").is_some_and(|id| self.streamed.contains(&id));
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            return;
        };
        for block in blocks.iter().filter_map(Value::as_object) {
            match str_of(block, "type") {
                Some("text") if main && !streamed => {
                    if let Some(text) = str_of(block, "text") {
                        if self.after_text {
                            self.text("\n\n", out);
                        }
                        self.text(text, out);
                    }
                }
                Some("thinking") if main && !streamed => {
                    if let Some(text) = str_of(block, "thinking") {
                        self.thought(text, out);
                    }
                }
                Some("tool_use") => self.tool_use(block, out),
                _ => {}
            }
        }
    }

    fn tool_use(&mut self, block: &Map<String, Value>, out: &mut Vec<Inbound>) {
        let (Some(id), Some(name)) = (id_of(block, "id"), str_of(block, "name")) else {
            return;
        };
        let input = block.get("input").unwrap_or(&Value::Null);
        self.after_text = false;
        if name == "TodoWrite"
            && let Some(entries) = tools::plan(input)
        {
            self.remember_hidden(id);
            out.push(update(SessionUpdate::Plan { entries }));
            return;
        }
        if name == question::TOOL && question::read(input).is_some() {
            // Shown as the question itself.
            self.remember_hidden(id);
            return;
        }
        let d = tools::describe(name, input, &self.root);
        self.remember_tool(id.clone(), d.kind, d.content.clone());
        out.push(update(SessionUpdate::ToolCall(ToolCall {
            tool_call_id: id,
            title: d.title,
            kind: d.kind,
            status: ToolCallStatus::InProgress,
            content: d.content,
            locations: d.locations,
        })));
    }

    fn remember_tool(&mut self, id: String, kind: ToolKind, content: Vec<ToolCallContent>) {
        if self.open_tools.len() >= MAX_OPEN_TOOLS
            && let Some(oldest) = self.open_order.pop_front()
        {
            self.open_tools.remove(&oldest);
        }
        if self
            .open_tools
            .insert(id.clone(), (kind, content))
            .is_none()
        {
            self.open_order.push_back(id);
        }
    }

    fn remember_hidden(&mut self, id: String) {
        if self.hidden_tools.len() >= MAX_OPEN_TOOLS {
            self.hidden_tools.clear();
        }
        self.hidden_tools.insert(id);
    }

    /// Tool results (in a `user` message) complete their tool calls.
    fn tool_results(&mut self, message: &Map<String, Value>, out: &mut Vec<Inbound>) {
        let Some(blocks) = message.get("content").and_then(Value::as_array) else {
            return;
        };
        for block in blocks.iter().filter_map(Value::as_object) {
            if str_of(block, "type") != Some("tool_result") {
                continue;
            }
            let Some(id) = id_of(block, "tool_use_id") else {
                continue;
            };
            if self.hidden_tools.remove(&id) {
                continue;
            }
            let failed = block.get("is_error") == Some(&Value::Bool(true));
            let (kind, mut content) = match self.open_tools.remove(&id) {
                Some(open) => {
                    self.open_order.retain(|o| *o != id);
                    open
                }
                None => (ToolKind::Other, Vec::new()),
            };
            let output = if failed && self.denied_tools.remove(&id) {
                // Claude Code's own text here is addressed to the model.
                "Not run: permission was not given.".to_string()
            } else {
                result_text(block.get("content"))
            };
            // A file read or changed is shown by its location and diff; its output is
            // only worth showing when it failed.
            let quiet = matches!(kind, ToolKind::Read | ToolKind::Edit) && !failed;
            let new_content = if quiet || output.trim().is_empty() {
                None
            } else {
                content.push(tools::plain(cut(&output, MAX_RESULT_TEXT)));
                Some(content)
            };
            out.push(update(SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                tool_call_id: id,
                status: Some(if failed {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                }),
                content: new_content,
                ..Default::default()
            })));
        }
    }

    fn system(&mut self, m: &Map<String, Value>, out: &mut Vec<Inbound>) {
        let mode = str_of(m, "permissionMode").map(|s| cut(s, 64).to_string());
        match str_of(m, "subtype") {
            Some("init") => {
                out.push(Inbound::Event(Event::Started {
                    session_id: id_of(m, "session_id").unwrap_or_default(),
                    model: str_of(m, "model").map(|s| cut(s, 128).to_string()),
                    permission_mode: mode,
                }));
                return;
            }
            Some("api_retry") if !self.retried => {
                self.retried = true;
                out.push(Inbound::Event(Event::Notice {
                    text: "Claude's API returned an error; Claude Code is retrying.".into(),
                    error: false,
                }));
            }
            Some("compact_boundary") => {
                out.push(Inbound::Event(Event::Notice {
                    text: "Claude Code summarized the conversation so far to make room.".into(),
                    error: false,
                }));
            }
            _ => {}
        }
        if let Some(mode) = mode {
            out.push(Inbound::Event(Event::ModeChanged(mode)));
        }
    }

    /// What the conversation takes up in the context window, from the last answer.
    fn context_used(&mut self, message: &Map<String, Value>, out: &mut Vec<Inbound>) {
        let Some(usage) = message.get("usage") else {
            return;
        };
        let used = [
            "input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "output_tokens",
        ]
        .iter()
        .filter_map(|key| usage.get(key)?.as_u64())
        .fold(0u64, u64::saturating_add);
        if used > 0 && used != self.context.0 {
            self.context.0 = used;
            self.report_context(out);
        }
    }

    /// The window's size comes with each turn's result, per model used; the largest is
    /// the main conversation's (helpers run on smaller models).
    fn context_window(&mut self, result: &Map<String, Value>, out: &mut Vec<Inbound>) {
        let size = result
            .get("modelUsage")
            .and_then(Value::as_object)
            .into_iter()
            .flat_map(|models| models.values())
            .filter_map(|model| model.get("contextWindow")?.as_u64())
            .max();
        if let Some(size) = size.filter(|size| *size != self.context.1) {
            self.context.1 = size;
            self.report_context(out);
        }
    }

    /// No cost: Claude Code's figure is what the API would charge, which is not what
    /// a subscription pays.
    fn report_context(&self, out: &mut Vec<Inbound>) {
        let (used, size) = self.context;
        if used > 0 && size > 0 {
            out.push(update(SessionUpdate::UsageUpdate {
                used,
                size,
                cost: None,
            }));
        }
    }

    fn result(&mut self, m: &Map<String, Value>) -> Event {
        self.after_text = false;
        self.retried = false;
        let failed = m.get("is_error") == Some(&Value::Bool(true));
        let reported = || {
            let errors = m
                .get("errors")
                .and_then(Value::as_array)
                .map(|e| {
                    e.iter()
                        .filter_map(Value::as_str)
                        .take(4)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .filter(|e| !e.is_empty());
            errors
                .or_else(|| str_of(m, "result").map(str::to_owned))
                .map(|e| cut(&e, MAX_ERROR).to_string())
        };
        let (stop_reason, error) = match str_of(m, "subtype") {
            Some("success") => {
                let stop = match str_of(m, "stop_reason") {
                    Some("max_tokens") => StopReason::MaxTokens,
                    Some("refusal") => StopReason::Refusal,
                    _ => StopReason::EndTurn,
                };
                (stop, if failed { reported() } else { None })
            }
            Some("error_max_turns") => (StopReason::MaxTurnRequests, None),
            Some("error_max_budget_usd") => (
                StopReason::EndTurn,
                Some(
                    "Claude Code stopped: the spending limit for this session was reached.".into(),
                ),
            ),
            _ => (
                StopReason::EndTurn,
                Some(reported().unwrap_or_else(|| "Claude Code stopped with an error.".into())),
            ),
        };
        Event::TurnEnded(TurnEnd { stop_reason, error })
    }

    fn control_request(&mut self, m: &Map<String, Value>) -> Option<Inbound> {
        let request_id = id_of(m, "request_id")?;
        let request = m.get("request").and_then(Value::as_object);
        let subtype = request.and_then(|r| str_of(r, "subtype")).unwrap_or("");
        let request = match (subtype, request) {
            ("can_use_tool", Some(r)) => r,
            _ => {
                return Some(Inbound::Unsupported {
                    request_id,
                    subtype: cut(subtype, 64).into(),
                });
            }
        };
        let (Some(name), Some(input)) = (str_of(request, "tool_name"), request.get("input")) else {
            return Some(Inbound::Unsupported {
                request_id,
                subtype: subtype.into(),
            });
        };
        if name == question::TOOL
            && let Some(questions) = question::read(input)
        {
            return Some(Inbound::Permission {
                event: Event::Questions {
                    id: request_id.clone(),
                    questions,
                },
                request_id,
                input: input.clone(),
                suggestions: Vec::new(),
            });
        }
        let d = tools::describe(name, input, &self.root);
        let mut title = d.title;
        if let Some(path) = &d.changes
            && !tools::inside(path, &self.root)
        {
            title = format!("Outside the folder: {title}");
        }
        if let Some(blocked) = str_of(request, "blocked_path") {
            title.push_str(&format!(" (needs access to {})", cut(blocked, 500)));
        }
        // Every suggestion is narrowed to this session: a click in the editor never
        // writes rules into the user's or the project's settings files.
        let suggestions: Vec<Value> = request
            .get("permission_suggestions")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_object)
            .take(MAX_SUGGESTIONS)
            .map(|s| {
                let mut s = s.clone();
                s.insert("destination".into(), Value::String("session".into()));
                Value::Object(s)
            })
            .collect();
        let mut options = vec![option(ALLOW, "Allow", PermissionOptionKind::AllowOnce)];
        if !suggestions.is_empty() {
            let accepts_edits = suggestions.iter().any(|s| {
                s.get("type").and_then(Value::as_str) == Some("setMode")
                    && s.get("mode").and_then(Value::as_str) == Some("acceptEdits")
            });
            let mut name = if accepts_edits {
                "Allow, and accept edits for this session".to_owned()
            } else {
                "Allow for this session".to_owned()
            };
            // What else it allows is said on the button: the user sees what they agree to.
            let granted = granted(&suggestions);
            if !granted.is_empty() {
                name.push_str(": ");
                name.push_str(&granted);
            }
            options.push(option(
                ALLOW_FOR_SESSION,
                &name,
                PermissionOptionKind::AllowAlways,
            ));
        }
        options.push(option(DENY, "Deny", PermissionOptionKind::RejectOnce));
        let tool_call_id = id_of(request, "tool_use_id").unwrap_or_else(|| request_id.clone());
        Some(Inbound::Permission {
            event: Event::Permission {
                id: request_id.clone(),
                tool_call: ToolCallUpdate {
                    tool_call_id,
                    title: Some(title),
                    kind: Some(d.kind),
                    status: None,
                    content: (!d.content.is_empty()).then_some(d.content),
                    locations: (!d.locations.is_empty()).then_some(d.locations),
                },
                options,
            },
            request_id,
            input: input.clone(),
            suggestions,
        })
    }
}

/// What suggestions allow, in words: rules (`Bash(npm test:*)`) and folders. The mode
/// they set is named by the button itself. Cut to fit on it.
fn granted(suggestions: &[Value]) -> String {
    const MAX_SHOWN: usize = 200;
    let mut parts: Vec<String> = Vec::new();
    for suggestion in suggestions {
        match suggestion.get("type").and_then(Value::as_str) {
            Some("addRules" | "replaceRules") => {
                let rules = suggestion.get("rules").and_then(Value::as_array);
                for rule in rules.into_iter().flatten() {
                    let Some(tool) = rule.get("toolName").and_then(Value::as_str) else {
                        continue;
                    };
                    parts.push(match rule.get("ruleContent").and_then(Value::as_str) {
                        Some(content) => format!("{tool}({content})"),
                        None => format!("every {tool}"),
                    });
                }
            }
            Some("addDirectories") => {
                let folders = suggestion.get("directories").and_then(Value::as_array);
                for folder in folders.into_iter().flatten().filter_map(Value::as_str) {
                    parts.push(format!("the folder {folder}"));
                }
            }
            _ => {}
        }
    }
    // One line; the panel cleans what it shows of option names further.
    let text: String = (parts.join(", ").chars())
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    match tools::cut(&text, MAX_SHOWN) {
        shown if shown.len() < text.len() => format!("{shown}…"),
        shown => shown.to_owned(),
    }
}

fn control_response(m: &Map<String, Value>) -> Option<Inbound> {
    let response = m.get("response")?.as_object()?;
    let request_id = id_of(response, "request_id")?;
    let result = match str_of(response, "subtype") {
        Some("success") => Ok(response.get("response").cloned().unwrap_or(Value::Null)),
        _ => Err(str_of(response, "error")
            .map(|e| cut(e, MAX_ERROR).to_string())
            .unwrap_or_else(|| "Claude Code refused the request.".into())),
    };
    Some(Inbound::ControlResponse { request_id, result })
}

/// The text of a tool result: a string, or a list of blocks of which text is kept.
fn result_text(content: Option<&Value>) -> String {
    match content {
        Some(Value::String(text)) => cut(text, MAX_RESULT_TEXT).to_string(),
        Some(Value::Array(blocks)) => {
            let mut text = String::new();
            for block in blocks {
                let piece = match block.get("type").and_then(Value::as_str) {
                    Some("text") => block.get("text").and_then(Value::as_str).unwrap_or(""),
                    Some("image") => "[image]",
                    _ => "",
                };
                if !text.is_empty() && !piece.is_empty() {
                    text.push('\n');
                }
                text.push_str(cut(piece, MAX_RESULT_TEXT.saturating_sub(text.len())));
                if text.len() >= MAX_RESULT_TEXT {
                    break;
                }
            }
            text
        }
        _ => String::new(),
    }
}

fn option(id: &str, name: &str, kind: PermissionOptionKind) -> PermissionOption {
    PermissionOption {
        option_id: id.into(),
        name: name.into(),
        kind,
    }
}

fn update(update: SessionUpdate) -> Inbound {
    Inbound::Event(Event::Update(update))
}

/// Whether a message belongs to the main conversation (not to a subagent).
fn is_main(m: &Map<String, Value>) -> bool {
    m.get("parent_tool_use_id").is_none_or(Value::is_null)
}

fn str_of<'a>(m: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    m.get(key).and_then(Value::as_str)
}

/// An identifier: non-empty and bounded.
fn id_of(m: &Map<String, Value>, key: &str) -> Option<String> {
    str_of(m, key)
        .filter(|id| !id.is_empty() && id.len() <= MAX_ID)
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn decoder() -> Decoder {
        Decoder::new(PathBuf::from(if cfg!(windows) { r"C:\p" } else { "/p" }))
    }

    fn file(name: &str) -> String {
        if cfg!(windows) {
            format!(r"C:\p\{name}")
        } else {
            format!("/p/{name}")
        }
    }

    fn feed(d: &mut Decoder, m: Value) -> Vec<Inbound> {
        d.line(m.to_string().as_bytes())
    }

    fn events(d: &mut Decoder, messages: Vec<Value>) -> Vec<Event> {
        messages
            .into_iter()
            .flat_map(|m| feed(d, m))
            .filter_map(|i| match i {
                Inbound::Event(e) => Some(e),
                _ => None,
            })
            .collect()
    }

    fn texts(events: &[Event]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Update(SessionUpdate::AgentMessageChunk {
                    content: ContentBlock::Text { text },
                }) => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn stream(kind: &str, event: Value) -> Value {
        let mut event = event;
        event["type"] = json!(kind);
        json!({"type": "stream_event", "event": event, "parent_tool_use_id": null})
    }

    #[test]
    fn context_use_is_reported_once_its_size_is_known() {
        let mut d = decoder();
        let answer = |id: &str, parent: Value, read: u64| {
            json!({"type": "assistant", "parent_tool_use_id": parent, "message": {
                "id": id, "content": [],
                "usage": {"input_tokens": 10, "cache_read_input_tokens": read,
                    "cache_creation_input_tokens": 0, "output_tokens": 5}}})
        };
        let result = json!({"type": "result", "subtype": "success", "is_error": false,
            "modelUsage": {"main": {"contextWindow": 1000000}, "small": {"contextWindow": 200000}}});
        let reports = |d: &mut Decoder, messages| -> Vec<(u64, u64)> {
            events(d, messages)
                .iter()
                .filter_map(|e| match e {
                    Event::Update(SessionUpdate::UsageUpdate { used, size, cost }) => {
                        assert_eq!(*cost, None);
                        Some((*used, *size))
                    }
                    _ => None,
                })
                .collect()
        };
        // A subagent's context is its own.
        let first = vec![
            answer("m1", Value::Null, 1_000),
            answer("m2", json!("t1"), 9_000),
            result.clone(),
        ];
        assert_eq!(reports(&mut d, first), [(1_015, 1_000_000)]);
        let second = vec![answer("m3", Value::Null, 2_000), result];
        assert_eq!(reports(&mut d, second), [(2_015, 1_000_000)]);
    }

    #[test]
    fn streamed_text_is_shown_once() {
        let mut d = decoder();
        let got = events(
            &mut d,
            vec![
                stream("message_start", json!({"message": {"id": "m1"}})),
                stream(
                    "content_block_start",
                    json!({"index": 0, "content_block": {"type": "thinking"}}),
                ),
                stream(
                    "content_block_delta",
                    json!({"delta": {"type": "thinking_delta", "thinking": ""}}),
                ),
                stream(
                    "content_block_start",
                    json!({"index": 1, "content_block": {"type": "text"}}),
                ),
                stream(
                    "content_block_delta",
                    json!({"delta": {"type": "text_delta", "text": "Hel"}}),
                ),
                stream(
                    "content_block_delta",
                    json!({"delta": {"type": "text_delta", "text": "lo"}}),
                ),
                json!({"type": "assistant", "parent_tool_use_id": null,
                       "message": {"id": "m1", "content": [{"type": "text", "text": "Hello"}]}}),
                stream(
                    "content_block_start",
                    json!({"index": 2, "content_block": {"type": "text"}}),
                ),
                stream(
                    "content_block_delta",
                    json!({"delta": {"type": "text_delta", "text": "Next"}}),
                ),
            ],
        );
        assert_eq!(texts(&got), "Hello\n\nNext");
        assert!(
            !got.iter()
                .any(|e| matches!(e, Event::Update(SessionUpdate::AgentThoughtChunk { .. }))),
            "empty thinking is not shown"
        );
    }

    #[test]
    fn unstreamed_text_is_shown_from_the_finished_message() {
        let mut d = decoder();
        let got = events(
            &mut d,
            vec![
                json!({"type": "assistant", "message": {"id": "m9", "content": [
                    {"type": "thinking", "thinking": "Hmm"}, {"type": "text", "text": "Done"}]}}),
                // A subagent's text is not part of the conversation.
                json!({"type": "assistant", "parent_tool_use_id": "t1",
                       "message": {"id": "m10", "content": [{"type": "text", "text": "sub"}]}}),
            ],
        );
        assert_eq!(texts(&got), "Done");
        assert!(got.iter().any(|e| matches!(e,
            Event::Update(SessionUpdate::AgentThoughtChunk { content: ContentBlock::Text { text } }) if text == "Hmm")));
    }

    #[test]
    fn tool_calls_run_and_complete() {
        let mut d = decoder();
        let got = events(
            &mut d,
            vec![
                json!({"type": "assistant", "message": {"id": "m1", "content": [
                    {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}},
                    {"type": "tool_use", "id": "t2", "name": "Edit", "input": {
                        "file_path": file("a.rs"), "old_string": "a", "new_string": "b"}},
                    {"type": "tool_use", "id": "t3", "name": "TodoWrite", "input": {"todos": [
                        {"content": "Fix", "status": "in_progress"}]}}
                ]}}),
                json!({"type": "user", "message": {"role": "user", "content": [
                    {"type": "tool_result", "tool_use_id": "t1", "content": [{"type": "text", "text": "ok"}]},
                    {"type": "tool_result", "tool_use_id": "t2", "content": "Updated"},
                    {"type": "tool_result", "tool_use_id": "t3", "content": "Todos updated"},
                    {"type": "tool_result", "tool_use_id": "zz", "is_error": true, "content": "boom"}
                ]}}),
            ],
        );
        let Event::Update(SessionUpdate::ToolCall(bash)) = &got[0] else {
            panic!("{got:?}")
        };
        assert_eq!(
            (bash.title.as_str(), bash.status),
            ("Run cargo test", ToolCallStatus::InProgress)
        );
        assert!(
            matches!(&got[2], Event::Update(SessionUpdate::Plan { entries }) if entries.len() == 1)
        );
        let updates: Vec<_> = got
            .iter()
            .filter_map(|e| match e {
                Event::Update(SessionUpdate::ToolCallUpdate(u)) => Some(u),
                _ => None,
            })
            .collect();
        assert_eq!(updates.len(), 3, "the to-do list's result is not shown");
        let mut d = decoder();
        d.denied("t9".into());
        let got = events(
            &mut d,
            vec![
                json!({"type": "assistant", "message": {"content": [
                    {"type": "tool_use", "id": "t9", "name": "Bash", "input": {"command": "rm x"}}]}}),
                json!({"type": "user", "message": {"content": [
                    {"type": "tool_result", "tool_use_id": "t9", "is_error": true,
                     "content": "The user doesn't want to proceed with this tool use."}]}}),
            ],
        );
        let Some(Event::Update(SessionUpdate::ToolCallUpdate(denied))) = got.last() else {
            panic!("{got:?}")
        };
        assert!(
            matches!(denied.content.as_deref(), Some([_, ToolCallContent::Content {
            content: ContentBlock::Text { text } }]) if text == "Not run: permission was not given.")
        );
        // The command's output is added after the command.
        assert_eq!(updates[0].status, Some(ToolCallStatus::Completed));
        assert_eq!(updates[0].content.as_ref().map(Vec::len), Some(2));
        // An edit keeps its diff; its output is not shown.
        assert_eq!(updates[1].content, None);
        assert_eq!(
            (updates[2].tool_call_id.as_str(), updates[2].status),
            ("zz", Some(ToolCallStatus::Failed))
        );
    }

    #[test]
    fn permission_prompts_offer_session_scoped_answers() {
        let mut d = decoder();
        let got = feed(
            &mut d,
            json!({"type": "control_request", "request_id": "r1", "request": {
                "subtype": "can_use_tool", "tool_name": "Write", "tool_use_id": "t1",
                "input": {"file_path": file("hello.txt"), "content": "hi"},
                "permission_suggestions": [
                    {"type": "setMode", "mode": "acceptEdits", "destination": "userSettings"}]}}),
        );
        let [
            Inbound::Permission {
                event:
                    Event::Permission {
                        id,
                        tool_call,
                        options,
                    },
                request_id,
                input,
                suggestions,
            },
        ] = got.as_slice()
        else {
            panic!("{got:?}")
        };
        assert_eq!((id.as_str(), request_id.as_str()), ("r1", "r1"));
        assert_eq!(tool_call.tool_call_id, "t1");
        assert_eq!(tool_call.title.as_deref(), Some("Write hello.txt"));
        assert_eq!(input["content"], "hi");
        assert_eq!(suggestions[0]["destination"], "session");
        let ids: Vec<_> = options.iter().map(|o| o.option_id.as_str()).collect();
        assert_eq!(ids, [ALLOW, ALLOW_FOR_SESSION, DENY]);
        assert_eq!(options[1].name, "Allow, and accept edits for this session");
    }

    /// The button says what else it allows (review finding: rules were granted unseen).
    #[test]
    fn allowing_for_the_session_names_what_it_allows() {
        let suggestions = [
            json!({ "type": "addRules", "behavior": "allow",
                    "rules": [{ "toolName": "Bash", "ruleContent": "npm test:*" }, { "toolName": "WebFetch" }] }),
            json!({ "type": "addDirectories", "directories": ["/tmp/x\ny"] }),
            json!({ "type": "setMode", "mode": "acceptEdits" }),
        ];
        assert_eq!(
            granted(&suggestions),
            "Bash(npm test:*), every WebFetch, the folder /tmp/x y"
        );
        let many = [json!({ "type": "addRules",
            "rules": vec![json!({ "toolName": "Bash", "ruleContent": "x".repeat(50) }); 10] })];
        assert!(granted(&many).ends_with('…') && granted(&many).len() < 220);
        assert_eq!(granted(&[]), "");
    }

    #[test]
    fn permission_prompts_warn_about_changes_outside_the_folder() {
        let mut d = decoder();
        let outside = if cfg!(windows) { r"C:\etc\x" } else { "/etc/x" };
        let got = feed(
            &mut d,
            json!({"type": "control_request", "request_id": "r1", "request": {
                "subtype": "can_use_tool", "tool_name": "Edit", "blocked_path": outside,
                "input": {"file_path": outside, "old_string": "a", "new_string": "b"}}}),
        );
        let Some(Inbound::Permission {
            event: Event::Permission {
                tool_call, options, ..
            },
            ..
        }) = got.first()
        else {
            panic!("{got:?}")
        };
        let title = tool_call.title.as_deref().unwrap();
        assert!(title.starts_with("Outside the folder: Edit"), "{title}");
        assert!(title.ends_with(&format!("(needs access to {outside})")));
        assert_eq!(options.len(), 2, "no session option without suggestions");
    }

    #[test]
    fn control_messages_are_matched_or_refused() {
        let mut d = decoder();
        assert_eq!(
            feed(
                &mut d,
                json!({"type": "control_response", "response": {
                "subtype": "success", "request_id": "q1", "response": {"commands": []}}})
            ),
            [Inbound::ControlResponse {
                request_id: "q1".into(),
                result: Ok(json!({"commands": []}))
            }]
        );
        assert_eq!(
            feed(
                &mut d,
                json!({"type": "control_response", "response": {
                "subtype": "error", "request_id": "q2", "error": "nope"}})
            ),
            [Inbound::ControlResponse {
                request_id: "q2".into(),
                result: Err("nope".into())
            }]
        );
        assert_eq!(
            feed(
                &mut d,
                json!({"type": "control_request", "request_id": "r2",
                "request": {"subtype": "hook_callback", "callback_id": "x"}})
            ),
            [Inbound::Unsupported {
                request_id: "r2".into(),
                subtype: "hook_callback".into()
            }]
        );
        assert_eq!(
            feed(
                &mut d,
                json!({"type": "control_request", "request_id": "r3",
                "request": {"subtype": "can_use_tool", "tool_name": "Bash"}})
            ),
            [Inbound::Unsupported {
                request_id: "r3".into(),
                subtype: "can_use_tool".into()
            }],
            "a prompt without input is refused, not shown"
        );
        assert_eq!(
            feed(
                &mut d,
                json!({"type": "control_cancel_request", "request_id": "r1"})
            ),
            [Inbound::Event(Event::PermissionCancelled("r1".into()))]
        );
        let long = "x".repeat(MAX_ID + 1);
        assert!(
            feed(
                &mut d,
                json!({"type": "control_cancel_request", "request_id": long})
            )
            .is_empty()
        );
    }

    #[test]
    fn turns_end_with_their_reason() {
        let mut d = decoder();
        let end = |d: &mut Decoder, m: Value| match feed(d, m).pop() {
            Some(Inbound::Event(Event::TurnEnded(end))) => end,
            other => panic!("{other:?}"),
        };
        let ok = end(
            &mut d,
            json!({"type": "result", "subtype": "success", "is_error": false, "stop_reason": "end_turn", "result": "done"}),
        );
        assert_eq!(
            ok,
            TurnEnd {
                stop_reason: StopReason::EndTurn,
                error: None
            }
        );
        let login = end(
            &mut d,
            json!({"type": "result", "subtype": "success", "is_error": true, "result": "Invalid API key · Please run /login"}),
        );
        assert_eq!(
            login.error.as_deref(),
            Some("Invalid API key · Please run /login")
        );
        let turns = end(
            &mut d,
            json!({"type": "result", "subtype": "error_max_turns", "is_error": true}),
        );
        assert_eq!(turns.stop_reason, StopReason::MaxTurnRequests);
        let failed = end(
            &mut d,
            json!({"type": "result", "subtype": "error_during_execution", "errors": ["a", "b"]}),
        );
        assert_eq!(failed.error.as_deref(), Some("a; b"));
    }

    #[test]
    fn the_session_and_mode_are_reported() {
        let mut d = decoder();
        let got = events(
            &mut d,
            vec![
                json!({"type": "system", "subtype": "init", "session_id": "s1",
                       "model": "claude-opus-5-5", "permissionMode": "default", "tools": []}),
                json!({"type": "system", "subtype": "status", "permissionMode": "plan"}),
                json!({"type": "system", "subtype": "api_retry", "attempt": 1}),
                json!({"type": "system", "subtype": "api_retry", "attempt": 2}),
                json!("not an object"),
                json!({"type": "rate_limit_event"}),
            ],
        );
        assert_eq!(
            got[0],
            Event::Started {
                session_id: "s1".into(),
                model: Some("claude-opus-5-5".into()),
                permission_mode: Some("default".into())
            }
        );
        assert_eq!(got[1], Event::ModeChanged("plan".into()));
        assert_eq!(
            got.len(),
            3,
            "one retry notice per turn, unknown messages ignored"
        );
        assert!(d.line(b"{not json").is_empty());
    }

    #[test]
    fn remembered_tool_calls_are_bounded() {
        let mut d = decoder();
        for i in 0..MAX_OPEN_TOOLS + 10 {
            feed(
                &mut d,
                json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": format!("t{i}"), "name": "Glob", "input": {}}]}}),
            );
        }
        assert_eq!(d.open_tools.len(), MAX_OPEN_TOOLS);
        assert_eq!(d.open_order.len(), MAX_OPEN_TOOLS);
    }
}
