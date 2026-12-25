//! `knurl-agent acp`: the agent as an Agent Client Protocol (ACP v1) server on
//! standard input and output, so an editor drives it: Knurl's AI panel, or any
//! other ACP client.
//!
//! - One JSON-RPC 2.0 message per line. Standard output carries protocol messages
//!   only; problems are reported on standard error.
//! - Each session is one [`Agent`] with its own log (as in the terminal) and the
//!   client's folder (`cwd`). A session runs one turn at a time, on its own thread,
//!   so cancels and permission answers are read while it works.
//! - Changing files asks the client (`session/request_permission`). A cancelled
//!   turn, a closed connection or an answer that is not understood all mean no.
//! - Ask (read-only) and Agent are ACP session modes, switched between turns.
//! - A session's id is its log's name, so `session/load` finds it again after a
//!   restart: the log is read back, the conversation is replayed to the client as
//!   `session/update` notifications, and the model goes on from all of it.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::Duration;

use acp::types::{
    AgentCapabilities, AvailableCommand, ContentBlock, Cost, Implementation, InitializeParams,
    InitializeResponse, LoadSessionParams, LoadSessionResponse, NewSessionParams,
    NewSessionResponse, PROTOCOL_VERSION, PermissionOption, PermissionOptionKind,
    PermissionOutcome, PromptCapabilities, PromptParams, PromptResponse, RequestPermissionParams,
    RequestPermissionResponse, SessionMode, SessionModeState, SessionNotification, SessionUpdate,
    SetModeParams, StopReason, ToolCall, ToolCallContent, ToolCallLocation, ToolCallStatus,
    ToolCallUpdate, ToolKind,
};
use agent::policy::{Approval, Mode};
use agent::session::{self, Event};
use agent::{Agent, Change, Host, TurnEnd, Update};
use agent_providers::Cancel;
use jsonrpc::transport::{read_line_message, write_line_message};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::run_command;

/// Sessions kept in one connection; past this, the oldest idle one is closed.
const MAX_SESSIONS: usize = 16;
/// Longest message accepted from the client, attachments included, in bytes.
pub const MAX_PROMPT_BYTES: usize = 1024 * 1024;
/// Longest change, old and new text together, that is sent to be shown, in bytes.
const MAX_SHOWN_CHANGE: usize = 1024 * 1024;
/// How often a turn waiting for a permission answer checks for a cancel.
const POLL: Duration = Duration::from_millis(100);
/// Most updates a loaded conversation is replayed with (besides a note and the usage),
/// and the bytes of their text. Past either, its oldest part is left out, and a note
/// says so.
const MAX_REPLAY_UPDATES: usize = 2000;
const MAX_REPLAY_BYTES: usize = 8 * 1024 * 1024;
/// Longest tool result or error replayed, in bytes (the panel shows no more).
const MAX_REPLAYED_TEXT: usize = 32 * 1024;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;

const ALLOW_ONCE: &str = "allow-once";
const ALLOW_SESSION: &str = "allow-session";
const DENY: &str = "deny";

/// What an agent is made for: a new session, or one of the agent's own sessions again
/// (by an id that passed [`session::is_session_id`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Start<'a> {
    New,
    Load(&'a str),
}

/// Makes the agent for a session in a folder, starting in a mode.
pub type NewAgent<'a> = dyn Fn(&Path, Mode, Start) -> Result<Agent, String> + 'a;

type Reply = Result<Value, (i64, String)>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Every guarded value here stays valid if a holder panicked mid-way: a writer, a
    // map of waiting senders, a cancel handle, or an agent whose log is append-only.
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Serves one client until its input ends. Running turns are then cancelled and
/// finished, so every session log is complete when this returns.
pub fn serve(
    mut input: impl BufRead,
    output: Box<dyn Write + Send>,
    mode: Mode,
    new_agent: &NewAgent,
) -> Result<(), String> {
    let mut server = Server {
        peer: Arc::new(Peer {
            output: Mutex::new(output),
            next_id: AtomicU64::new(0),
            waiting: Mutex::new(HashMap::new()),
        }),
        sessions: HashMap::new(),
        next_session: 1,
        mode,
        initialized: false,
        opened: None,
        new_agent,
    };
    let result = loop {
        match read_line_message(&mut input) {
            Ok(Some(line)) => server.handle(&line),
            Ok(None) => break Ok(()),
            Err(e) => break Err(format!("The connection to the editor broke: {e}.")),
        }
    };
    server.shut_down();
    result
}

/// The client's end: where messages go, and our requests waiting for an answer.
struct Peer {
    output: Mutex<Box<dyn Write + Send>>,
    next_id: AtomicU64,
    waiting: Mutex<HashMap<u64, mpsc::Sender<Result<Value, ()>>>>,
}

impl Peer {
    fn send(&self, message: &Value) {
        let Ok(body) = serde_json::to_vec(message) else {
            return;
        };
        // A failed write means the client is gone; reading ends at the same time.
        let _ = write_line_message(&mut *lock(&self.output), &body);
    }

    fn notify(&self, method: &str, params: Value) {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params}));
    }

    fn respond(&self, id: Value, reply: Reply) {
        self.send(&match reply {
            Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
            Err((code, message)) => json!({
                "jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}
            }),
        });
    }

    /// Sends a request; its answer (or `Err` for an error answer) arrives on the
    /// receiver, which is dropped unanswered when the connection ends.
    fn request(&self, method: &str, params: Value) -> (u64, mpsc::Receiver<Result<Value, ()>>) {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = mpsc::channel();
        lock(&self.waiting).insert(id, sender);
        self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}));
        (id, receiver)
    }

    fn answered(&self, id: &Value, answer: Result<Value, ()>) {
        // An id we never sent (or already gave up on) is ignored.
        let sender = id.as_u64().and_then(|id| lock(&self.waiting).remove(&id));
        if let Some(sender) = sender {
            let _ = sender.send(answer);
        }
    }

    /// Tells the client something about a session.
    fn update(&self, session_id: &str, update: SessionUpdate) {
        let notification = SessionNotification {
            session_id: session_id.to_owned(),
            update,
        };
        if let Ok(params) = serde_json::to_value(notification) {
            self.notify("session/update", params);
        }
    }

    fn forget(&self, id: u64) {
        lock(&self.waiting).remove(&id);
    }
}

struct Session {
    /// Opened first; the oldest idle session is the one closed when there are too many.
    serial: u64,
    root: PathBuf,
    agent: Arc<Mutex<Agent>>,
    /// The running turn's cancel handle; `None` between turns.
    running: Arc<Mutex<Option<Cancel>>>,
    thread: Option<JoinHandle<()>>,
}

impl Session {
    fn is_running(&self) -> bool {
        lock(&self.running).is_some()
    }
}

struct Server<'a> {
    peer: Arc<Peer>,
    sessions: HashMap<String, Session>,
    next_session: u64,
    /// The mode new sessions start in.
    mode: Mode,
    initialized: bool,
    /// The session the request being answered opened or loaded, told its commands
    /// right after the answer.
    opened: Option<String>,
    new_agent: &'a NewAgent<'a>,
}

impl Server<'_> {
    fn handle(&mut self, line: &[u8]) {
        let message: Value = match serde_json::from_slice(line) {
            Ok(message) => message,
            Err(_) => {
                return self
                    .peer
                    .respond(Value::Null, Err((PARSE_ERROR, "Not valid JSON.".into())));
            }
        };
        let Some(object) = message.as_object() else {
            return self.peer.respond(
                Value::Null,
                Err((INVALID_REQUEST, "Not a JSON-RPC message.".into())),
            );
        };
        let method = object.get("method").and_then(Value::as_str);
        let id = object.get("id").filter(|id| !id.is_null()).cloned();
        let params = object.get("params").cloned().unwrap_or(Value::Null);
        match (method, id) {
            (Some(method), Some(id)) => {
                self.opened = None;
                if let Some(reply) = self.request(method, id.clone(), params) {
                    self.peer.respond(id, reply);
                    // After the answer: before it, the client does not know the session.
                    if let Some(session_id) = self.opened.take() {
                        self.peer.update(&session_id, commands());
                    }
                }
            }
            (Some(method), None) => self.notification(method, params),
            (None, Some(id)) => {
                let answer = object.get("result").cloned().ok_or(());
                self.peer.answered(&id, answer);
            }
            (None, None) => self.peer.respond(
                Value::Null,
                Err((INVALID_REQUEST, "Not a JSON-RPC message.".into())),
            ),
        }
    }

    /// Answers a request now, or returns `None` when it is answered later (a prompt).
    fn request(&mut self, method: &str, id: Value, params: Value) -> Option<Reply> {
        if method != "initialize" && !self.initialized {
            return Some(Err((
                INVALID_REQUEST,
                "Send initialize before anything else.".into(),
            )));
        }
        Some(match method {
            "initialize" => self.initialize(params),
            "session/new" => self.new_session(params),
            "session/load" => self.load_session(params),
            "session/prompt" => return self.prompt(id, params),
            "session/set_mode" => self.set_mode(params),
            _ => Err((METHOD_NOT_FOUND, format!("{method} is not supported."))),
        })
    }

    fn notification(&mut self, method: &str, params: Value) {
        // Unknown notifications are ignored, as JSON-RPC asks.
        if method == "session/cancel"
            && let Some(session) = params
                .get("sessionId")
                .and_then(Value::as_str)
                .and_then(|id| self.sessions.get(id))
            && let Some(cancel) = lock(&session.running).as_ref()
        {
            cancel.cancel();
        }
    }

    fn initialize(&mut self, params: Value) -> Reply {
        let _: InitializeParams = parse(params)?;
        self.initialized = true;
        to_value(InitializeResponse {
            // Version 1 is the only one; a client that cannot speak it disconnects.
            protocol_version: PROTOCOL_VERSION,
            agent_capabilities: AgentCapabilities {
                load_session: true,
                prompt_capabilities: PromptCapabilities {
                    image: false,
                    audio: false,
                    embedded_context: true,
                },
            },
            auth_methods: Vec::new(),
            agent_info: Some(Implementation {
                name: "knurl-agent".into(),
                title: Some("Knurl Agent".into()),
                version: env!("CARGO_PKG_VERSION").into(),
            }),
        })
    }

    fn new_session(&mut self, params: Value) -> Reply {
        let params: NewSessionParams = parse(params)?;
        if !params.cwd.is_absolute() {
            return Err((INVALID_PARAMS, "cwd must be an absolute path.".into()));
        }
        if !params.mcp_servers.is_empty() {
            eprintln!("knurl-agent: MCP servers are not supported yet; they were ignored.");
        }
        self.make_room()?;
        let agent = (self.new_agent)(&params.cwd, self.mode, Start::New)
            .map_err(|m| (INTERNAL_ERROR, m))?;
        // Named after its log, so it can be loaded again; else it gets a name that is
        // new in this connection, and can't be.
        let serial = self.next_session;
        let id = match session::id_of(agent.log_path()) {
            Some(id) if !self.sessions.contains_key(id) => id.to_owned(),
            _ => format!("unsaved-session-{serial}"),
        };
        if self.sessions.contains_key(&id) {
            return Err((INTERNAL_ERROR, "The session could not be named.".into()));
        }
        self.add_session(id.clone(), params.cwd, agent);
        self.opened = Some(id.clone());
        to_value(NewSessionResponse {
            session_id: id,
            modes: Some(modes(self.mode)),
        })
    }

    /// Opens one of this agent's own earlier sessions again: its log is read back, the
    /// conversation is told to the client, then the request is answered.
    fn load_session(&mut self, params: Value) -> Reply {
        let params: LoadSessionParams = parse(params)?;
        if !params.cwd.is_absolute() {
            return Err((INVALID_PARAMS, "cwd must be an absolute path.".into()));
        }
        // Checked before anything is looked up by it.
        let id = params.session_id;
        if !session::is_session_id(&id) {
            return Err((
                INVALID_PARAMS,
                "That is not the id of a conversation of this agent.".into(),
            ));
        }
        if !params.mcp_servers.is_empty() {
            eprintln!("knurl-agent: MCP servers are not supported yet; they were ignored.");
        }
        // Open in this connection already: one agent at a time continues a log, so the
        // open one is closed first, unless it is working.
        if let Some(open) = self.sessions.get(&id) {
            if open.is_running() {
                return Err((
                    INVALID_REQUEST,
                    "The agent is still working in that conversation.".into(),
                ));
            }
            if let Some(thread) = self.sessions.remove(&id).and_then(|s| s.thread) {
                let _ = thread.join();
            }
        }
        self.make_room()?;
        let agent = (self.new_agent)(&params.cwd, self.mode, Start::Load(&id))
            .map_err(|m| (INTERNAL_ERROR, m))?;
        if session::id_of(agent.log_path()) != Some(id.as_str()) {
            return Err((
                INTERNAL_ERROR,
                "A different conversation was opened than the one asked for.".into(),
            ));
        }
        for update in replay(&agent) {
            self.peer.update(&id, update);
        }
        self.add_session(id.clone(), params.cwd, agent);
        self.opened = Some(id);
        to_value(LoadSessionResponse {
            modes: Some(modes(self.mode)),
        })
    }

    /// Closes the oldest idle session when there are as many as can be.
    fn make_room(&mut self) -> Result<(), (i64, String)> {
        if self.sessions.len() >= MAX_SESSIONS && !self.close_oldest_idle() {
            return Err((
                INVALID_REQUEST,
                format!("{MAX_SESSIONS} sessions are working already."),
            ));
        }
        Ok(())
    }

    fn add_session(&mut self, id: String, root: PathBuf, agent: Agent) {
        let serial = self.next_session;
        self.next_session += 1;
        self.sessions.insert(
            id,
            Session {
                serial,
                root,
                agent: Arc::new(Mutex::new(agent)),
                running: Arc::default(),
                thread: None,
            },
        );
    }

    /// Closes the idle session opened first; false if every session is working.
    fn close_oldest_idle(&mut self) -> bool {
        let oldest = self
            .sessions
            .iter()
            .filter(|(_, session)| !session.is_running())
            .min_by_key(|(_, session)| session.serial)
            .map(|(id, _)| id.clone());
        let Some(session) = oldest.and_then(|id| self.sessions.remove(&id)) else {
            return false;
        };
        if let Some(thread) = session.thread {
            let _ = thread.join();
        }
        true
    }

    fn set_mode(&mut self, params: Value) -> Reply {
        let params: SetModeParams = parse(params)?;
        let mode = match params.mode_id.as_str() {
            "ask" => Mode::Ask,
            "agent" => Mode::Agent,
            other => return Err((INVALID_PARAMS, format!("There is no mode \"{other}\"."))),
        };
        let session = self.session(&params.session_id)?;
        // A prompt cannot start meanwhile: prompts are read on this same thread.
        if session.is_running() {
            return Err((
                INVALID_REQUEST,
                "The mode can be changed when the agent is not working.".into(),
            ));
        }
        lock(&session.agent).set_mode(mode);
        Ok(json!({}))
    }

    fn prompt(&mut self, id: Value, params: Value) -> Option<Reply> {
        let params: PromptParams = match parse(params) {
            Ok(params) => params,
            Err(error) => return Some(Err(error)),
        };
        let peer = self.peer.clone();
        let session = match self.sessions.get_mut(&params.session_id) {
            Some(session) => session,
            None => return Some(Err(no_session())),
        };
        let text = match prompt_text(&params.prompt, &session.root) {
            Ok(text) => text,
            Err(message) => return Some(Err((INVALID_PARAMS, message))),
        };
        let cancel = Cancel::default();
        {
            let mut running = lock(&session.running);
            if running.is_some() {
                return Some(Err((
                    INVALID_REQUEST,
                    "The agent is still working on the last message.".into(),
                )));
            }
            *running = Some(cancel.clone());
        }
        // The previous turn has finished (it cleared `running`); its thread is ending.
        if let Some(thread) = session.thread.take() {
            let _ = thread.join();
        }
        let agent = session.agent.clone();
        let running = session.running.clone();
        let session_id = params.session_id;
        let thread = std::thread::Builder::new()
            .name("acp-turn".into())
            .spawn(move || {
                let host = AcpHost {
                    peer: &peer,
                    session_id: &session_id,
                    cancel: &cancel,
                    changing: Mutex::new(None),
                };
                let end = catch_unwind(AssertUnwindSafe(|| {
                    let mut agent = lock(&agent);
                    match text.trim() {
                        "/context" => {
                            host.update(Update::TextDelta(agent.context_report()));
                            TurnEnd::Done
                        }
                        "/compact" => compact(&mut agent, &host, &cancel),
                        _ => agent.run_turn(&text, &host, &cancel),
                    }
                }));
                *lock(&running) = None;
                let reply = match end {
                    Ok(end) => turn_reply(end),
                    Err(_) => Err((INTERNAL_ERROR, "The agent stopped unexpectedly.".into())),
                };
                peer.respond(id, reply);
            });
        match thread {
            Ok(thread) => {
                session.thread = Some(thread);
                None
            }
            Err(e) => {
                *lock(&session.running) = None;
                Some(Err((
                    INTERNAL_ERROR,
                    format!("The turn could not be started: {e}."),
                )))
            }
        }
    }

    fn session(&self, id: &str) -> Result<&Session, (i64, String)> {
        self.sessions.get(id).ok_or_else(no_session)
    }

    fn shut_down(&mut self) {
        for session in self.sessions.values() {
            if let Some(cancel) = lock(&session.running).as_ref() {
                cancel.cancel();
            }
        }
        // Turns waiting for a permission answer get none: that is a no.
        lock(&self.peer.waiting).clear();
        for session in self.sessions.values_mut() {
            if let Some(thread) = session.thread.take() {
                let _ = thread.join();
            }
        }
    }
}

fn no_session() -> (i64, String) {
    (INVALID_PARAMS, "There is no such session.".into())
}

fn parse<T: DeserializeOwned>(params: Value) -> Result<T, (i64, String)> {
    serde_json::from_value(params).map_err(|e| (INVALID_PARAMS, format!("Invalid parameters: {e}")))
}

fn to_value(value: impl Serialize) -> Reply {
    serde_json::to_value(value).map_err(|e| (INTERNAL_ERROR, e.to_string()))
}

/// The messages that are commands, for clients that list them.
fn commands() -> SessionUpdate {
    let command = |name: &str, description: &str| AvailableCommand {
        name: name.into(),
        description: description.into(),
    };
    SessionUpdate::AvailableCommandsUpdate {
        available_commands: vec![
            command("context", "Show what takes up the model's context window"),
            command(
                "compact",
                "Replace the older part of the conversation by a summary",
            ),
        ],
    }
}

/// Summarizes the older part of the conversation because the user asked for it.
fn compact(agent: &mut Agent, host: &AcpHost, cancel: &Cancel) -> TurnEnd {
    match agent.compact(host, cancel) {
        Ok(true) => TurnEnd::Done,
        Ok(false) => {
            host.update(Update::TextDelta(
                "There is nothing to summarize yet.".into(),
            ));
            TurnEnd::Done
        }
        Err(_) if cancel.is_cancelled() => TurnEnd::Cancelled,
        Err(message) => TurnEnd::Failed(message),
    }
}

/// What a loaded conversation's log says, as the updates the client showed while it
/// went on (bounded by [`bounded`]), then what it has used.
fn replay(agent: &Agent) -> Vec<SessionUpdate> {
    let mut updates: Vec<(SessionUpdate, usize)> = Vec::new();
    let text = |text: &str| ContentBlock::text(text);
    // Calls of the last answer still waiting for a result, as the model is sent them.
    let mut pending: Vec<&str> = Vec::new();
    let interrupted = |updates: &mut Vec<(SessionUpdate, usize)>, pending: &mut Vec<&str>| {
        for id in pending.drain(..) {
            let note = "Interrupted: the session stopped while this ran. It was not run again.";
            let update = ToolCallUpdate {
                tool_call_id: id.to_owned(),
                status: Some(ToolCallStatus::Failed),
                content: Some(vec![ToolCallContent::Content {
                    content: ContentBlock::text(note),
                }]),
                ..ToolCallUpdate::default()
            };
            updates.push((SessionUpdate::ToolCallUpdate(update), note.len()));
        }
    };
    for event in agent.events() {
        match event {
            Event::UserMessage { text: said } => {
                interrupted(&mut updates, &mut pending);
                let update = SessionUpdate::UserMessageChunk {
                    content: text(said),
                };
                updates.push((update, said.len()));
            }
            Event::AssistantMessage {
                text: said,
                tool_calls,
            } => {
                interrupted(&mut updates, &mut pending);
                if !said.is_empty() {
                    let update = SessionUpdate::AgentMessageChunk {
                        content: text(said),
                    };
                    updates.push((update, said.len()));
                }
                for call in tool_calls {
                    let title = agent.describe(call);
                    let size = title.len();
                    let update = SessionUpdate::ToolCall(ToolCall {
                        tool_call_id: call.id.clone(),
                        title,
                        kind: tool_kind(&call.name),
                        status: ToolCallStatus::Pending,
                        content: Vec::new(),
                        locations: Vec::new(),
                    });
                    updates.push((update, size));
                    pending.push(&call.id);
                }
            }
            Event::ToolResult {
                id,
                content,
                is_error,
            } => {
                // Only a result for a call that waits for it, as the model is sent them.
                let Some(at) = pending.iter().position(|p| p == id) else {
                    continue;
                };
                pending.remove(at);
                let shown = cut(content, MAX_REPLAYED_TEXT);
                let size = shown.len();
                let update = ToolCallUpdate {
                    tool_call_id: id.clone(),
                    status: Some(if *is_error {
                        ToolCallStatus::Failed
                    } else {
                        ToolCallStatus::Completed
                    }),
                    content: Some(vec![ToolCallContent::Content {
                        content: ContentBlock::text(shown),
                    }]),
                    ..ToolCallUpdate::default()
                };
                updates.push((SessionUpdate::ToolCallUpdate(update), size));
            }
            Event::Compacted { .. } => {
                let note = "\nThe conversation got long, so its older part was summarized here. The agent goes on from the summary.\n";
                let update = SessionUpdate::AgentThoughtChunk {
                    content: text(note),
                };
                updates.push((update, note.len()));
            }
            Event::Error { message } => {
                interrupted(&mut updates, &mut pending);
                let note = format!(
                    "\n\n(This turn ended with an error: {})",
                    cut(message, MAX_REPLAYED_TEXT)
                );
                let size = note.len();
                let update = SessionUpdate::AgentMessageChunk {
                    content: ContentBlock::text(note),
                };
                updates.push((update, size));
            }
            // The turn is over: no result comes for its calls any more.
            Event::TurnEnd { .. } => interrupted(&mut updates, &mut pending),
            Event::SessionStart { .. } | Event::Usage { .. } => {}
        }
    }
    interrupted(&mut updates, &mut pending);
    let mut updates = bounded(updates);
    // The protocol has no way to say "window not known".
    if let Some(size) = agent.context_window() {
        let usage = agent.usage();
        updates.push(SessionUpdate::UsageUpdate {
            used: usage.context_tokens,
            size: size.into(),
            cost: (usage.unpriced == 0).then(|| Cost {
                amount: usage.cost as f64 / 1e9,
                currency: "USD".into(),
            }),
        });
    }
    updates
}

/// The newest of `updates` (each with the bytes of its text) that fit in
/// [`MAX_REPLAY_UPDATES`] and [`MAX_REPLAY_BYTES`]. When some are left out, what is
/// shown starts at a message of the user if it can, updates of calls that are left
/// out go too, and a note at the top says that the older part is not shown.
fn bounded(mut updates: Vec<(SessionUpdate, usize)>) -> Vec<SessionUpdate> {
    let mut bytes = 0usize;
    let mut start = updates.len();
    while let Some((_, size)) = start.checked_sub(1).map(|i| &updates[i]) {
        if updates.len() - start >= MAX_REPLAY_UPDATES || bytes + size > MAX_REPLAY_BYTES {
            break;
        }
        bytes += size;
        start -= 1;
    }
    if start == 0 {
        return updates.into_iter().map(|(update, _)| update).collect();
    }
    let user = |update: &SessionUpdate| matches!(update, SessionUpdate::UserMessageChunk { .. });
    if let Some(turn) = updates[start..].iter().position(|(u, _)| user(u)) {
        start += turn;
    }
    let kept = updates.split_off(start);
    let calls: HashSet<String> = kept
        .iter()
        .filter_map(|(update, _)| match update {
            SessionUpdate::ToolCall(call) => Some(call.tool_call_id.clone()),
            _ => None,
        })
        .collect();
    let orphan = |update: &SessionUpdate| matches!(update, SessionUpdate::ToolCallUpdate(u) if !calls.contains(u.tool_call_id.as_str()));
    let note = SessionUpdate::AgentMessageChunk {
        content: ContentBlock::text(
            "(The older part of this conversation is not shown: it is too long to show whole. The agent still has it, or a summary of it.)\n\n",
        ),
    };
    let shown = kept
        .into_iter()
        .map(|(update, _)| update)
        .filter(|update| !orphan(update));
    std::iter::once(note).chain(shown).collect()
}

/// `text` up to `max` bytes (on a character boundary), saying when it was cut.
fn cut(text: &str, max: usize) -> Cow<'_, str> {
    if text.len() <= max {
        return Cow::Borrowed(text);
    }
    let end = text.floor_char_boundary(max);
    Cow::Owned(format!(
        "{}\n… (cut: {} bytes in all)",
        &text[..end],
        text.len()
    ))
}

fn mode_id(mode: Mode) -> &'static str {
    match mode {
        Mode::Ask => "ask",
        Mode::Agent => "agent",
    }
}

fn modes(current: Mode) -> SessionModeState {
    SessionModeState {
        current_mode_id: mode_id(current).into(),
        available_modes: vec![
            SessionMode {
                id: mode_id(Mode::Ask).into(),
                name: "Ask".into(),
                description: Some("Reads the code and answers; changes no files.".into()),
            },
            SessionMode {
                id: mode_id(Mode::Agent).into(),
                name: "Agent".into(),
                description: Some(
                    "May change files in the folder, after you allow each kind of change.".into(),
                ),
            },
        ],
    }
}

fn turn_reply(end: TurnEnd) -> Reply {
    let stop_reason = match end {
        TurnEnd::Done => StopReason::EndTurn,
        TurnEnd::Cancelled => StopReason::Cancelled,
        TurnEnd::MaxTokens => StopReason::MaxTokens,
        TurnEnd::ContentFilter => StopReason::Refusal,
        TurnEnd::StepLimit => StopReason::MaxTurnRequests,
        TurnEnd::CostLimit => {
            return Err((
                INVALID_REQUEST,
                "This session reached its cost limit (agent.knurl.maxCost). Start a new chat, or raise the limit."
                    .into(),
            ));
        }
        TurnEnd::Failed(message) => return Err((INTERNAL_ERROR, message)),
    };
    to_value(PromptResponse { stop_reason })
}

/// What a built-in tool does, for the client's icons.
fn tool_kind(tool: &str) -> ToolKind {
    match tool {
        "read_file" | "list_dir" => ToolKind::Read,
        "find_files" | "grep" => ToolKind::Search,
        "edit_file" | "write_file" => ToolKind::Edit,
        run_command::NAME => ToolKind::Execute,
        _ => ToolKind::Other,
    }
}

/// The client as the host of one turn.
struct AcpHost<'a> {
    peer: &'a Peer,
    session_id: &'a str,
    cancel: &'a Cancel,
    /// The call announced last, if it changes a file.
    changing: Mutex<Option<String>>,
}

/// What the client shows of a change, and the file it is in.
fn shown_change(change: Change) -> (Vec<ToolCallContent>, Vec<ToolCallLocation>) {
    let length = change.old.as_ref().map_or(0, String::len) + change.new.len();
    let location = ToolCallLocation {
        path: change.path.clone(),
        line: None,
    };
    let content = match length > MAX_SHOWN_CHANGE {
        true => ToolCallContent::Content {
            content: ContentBlock::text("The change is too long to be shown."),
        },
        false => ToolCallContent::Diff {
            path: change.path,
            old_text: change.old,
            new_text: change.new,
        },
    };
    (vec![content], vec![location])
}

impl AcpHost<'_> {
    fn send(&self, update: SessionUpdate) {
        self.peer.update(self.session_id, update);
    }
}

impl Host for AcpHost<'_> {
    fn update(&self, update: Update) {
        let update = match update {
            Update::TextDelta(text) => SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text(text),
            },
            Update::ThinkingDelta(text) => SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text(text),
            },
            Update::Retrying {
                attempt,
                delay,
                reason,
            } => SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text(format!(
                    "\nRetrying in {} s (attempt {attempt}): {reason}\n",
                    delay.as_secs().max(1)
                )),
            },
            Update::Compacting => SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text(
                    "\nThe conversation is long. Summarizing its older part...\n",
                ),
            },
            Update::Compacted { before, after } => SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text(format!(
                    "\nSummarized: about {before} tokens became {after}.\n"
                )),
            },
            Update::CompactionFailed { reason } => SessionUpdate::AgentThoughtChunk {
                content: ContentBlock::text(format!("\nCould not summarize: {reason}\n")),
            },
            Update::ToolCall {
                id,
                tool,
                description,
                change,
            } => {
                *lock(&self.changing) = change.is_some().then(|| id.clone());
                let (content, locations) = change.map(shown_change).unwrap_or_default();
                SessionUpdate::ToolCall(ToolCall {
                    tool_call_id: id,
                    title: description,
                    kind: tool_kind(&tool),
                    status: ToolCallStatus::Pending,
                    content,
                    locations,
                })
            }
            Update::ToolStarted { id, description } => {
                SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                    tool_call_id: id,
                    // The question may have put its longer text there.
                    title: Some(description),
                    status: Some(ToolCallStatus::InProgress),
                    ..ToolCallUpdate::default()
                })
            }
            Update::ToolFinished { id, output } => SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                // New content takes the place of the old: a change that was made stays shown.
                content: (output.is_error || lock(&self.changing).as_ref() != Some(&id)).then(
                    || {
                        vec![ToolCallContent::Content {
                            content: ContentBlock::text(output.content),
                        }]
                    },
                ),
                tool_call_id: id,
                status: Some(if output.is_error {
                    ToolCallStatus::Failed
                } else {
                    ToolCallStatus::Completed
                }),
                ..ToolCallUpdate::default()
            }),
            Update::Usage {
                session,
                context_window,
                ..
            } => {
                // The protocol has no way to say "window not known".
                let Some(size) = context_window else {
                    return;
                };
                SessionUpdate::UsageUpdate {
                    used: session.context_tokens,
                    size: size.into(),
                    // A partial sum would read as the whole cost.
                    cost: (session.unpriced == 0).then(|| Cost {
                        amount: session.cost as f64 / 1e9,
                        currency: "USD".into(),
                    }),
                }
            }
        };
        self.send(update);
    }

    fn approve(&self, id: &str, tool: &str, description: &str) -> Approval {
        let option = |id: &str, name: &str, kind| PermissionOption {
            option_id: id.into(),
            name: name.into(),
            kind,
        };
        let session = match tool {
            run_command::NAME => "Allow this exact command for this session",
            _ => "Allow for this session",
        };
        let params = RequestPermissionParams {
            session_id: self.session_id.to_owned(),
            tool_call: ToolCallUpdate {
                tool_call_id: id.to_owned(),
                title: Some(description.to_owned()),
                kind: Some(tool_kind(tool)),
                status: Some(ToolCallStatus::Pending),
                ..ToolCallUpdate::default()
            },
            options: vec![
                option(ALLOW_ONCE, "Allow", PermissionOptionKind::AllowOnce),
                option(ALLOW_SESSION, session, PermissionOptionKind::AllowAlways),
                option(DENY, "Deny", PermissionOptionKind::RejectOnce),
            ],
        };
        let Ok(params) = serde_json::to_value(params) else {
            return Approval::Unavailable;
        };
        let (request, answer) = self.peer.request("session/request_permission", params);
        loop {
            match answer.recv_timeout(POLL) {
                Ok(Ok(result)) => return approval(result),
                // The client answered with an error: it cannot ask the user.
                Ok(Err(())) => return Approval::Unavailable,
                Err(RecvTimeoutError::Timeout) if self.cancel.is_cancelled() => {
                    self.peer.forget(request);
                    return Approval::Deny(None);
                }
                Err(RecvTimeoutError::Timeout) => {}
                // The connection ended without an answer.
                Err(RecvTimeoutError::Disconnected) => return Approval::Deny(None),
            }
        }
    }
}

/// The user's answer; anything but one of our allow options is a no.
fn approval(result: Value) -> Approval {
    match serde_json::from_value(result) {
        Ok(RequestPermissionResponse {
            outcome: PermissionOutcome::Selected { option_id },
        }) => match option_id.as_str() {
            ALLOW_ONCE => Approval::Once,
            ALLOW_SESSION => Approval::ForSession,
            _ => Approval::Deny(None),
        },
        _ => Approval::Deny(None),
    }
}

/// The client's message as text for the model. Attached files are named (the model
/// reads them with its tools, inside the folder only); attached text is quoted.
pub fn prompt_text(blocks: &[ContentBlock], root: &Path) -> Result<String, String> {
    let mut text = String::new();
    for block in blocks {
        let piece = match block {
            ContentBlock::Text { text } => text.clone(),
            ContentBlock::ResourceLink { name, uri } => {
                format!(
                    "[Attached file: {}]",
                    shown(uri, root).unwrap_or_else(|| name.clone())
                )
            }
            ContentBlock::Resource { resource } => {
                let place = shown(&resource.uri, root).unwrap_or_else(|| resource.uri.clone());
                match &resource.text {
                    Some(body) => {
                        let fence = fence_for(body);
                        format!("Attached {place}:\n{fence}\n{body}\n{fence}")
                    }
                    None => format!("[Attached: {place}]"),
                }
            }
            ContentBlock::Image { .. } | ContentBlock::Audio { .. } => {
                "[An attachment was left out: this agent reads text only.]".into()
            }
            ContentBlock::Unknown => continue,
        };
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(&piece);
        if text.len() > MAX_PROMPT_BYTES {
            return Err(format!(
                "The message is longer than {} MB.",
                MAX_PROMPT_BYTES / (1024 * 1024)
            ));
        }
    }
    if text.trim().is_empty() {
        return Err("The message is empty.".into());
    }
    Ok(text)
}

/// A `file:` URI as a path inside `root` (or as it is, outside), with the lines of a
/// `#L3-L5` fragment. `None` for other URIs.
fn shown(uri: &str, root: &Path) -> Option<String> {
    let url = url::Url::parse(uri).ok()?;
    if url.scheme() != "file" {
        return None;
    }
    let path = url.to_file_path().ok()?;
    let mut place = match path.strip_prefix(root) {
        Ok(relative) if !relative.as_os_str().is_empty() => {
            relative.to_string_lossy().replace('\\', "/")
        }
        _ => path.to_string_lossy().into_owned(),
    };
    match url.fragment().and_then(lines) {
        Some((first, last)) if first == last => place.push_str(&format!(" (line {first})")),
        Some((first, last)) => place.push_str(&format!(" (lines {first}-{last})")),
        None => {}
    }
    Some(place)
}

/// `L3` or `L3-L5` (1-based, in order).
fn lines(fragment: &str) -> Option<(u32, u32)> {
    let number = |part: &str| {
        part.strip_prefix('L')?
            .parse::<u32>()
            .ok()
            .filter(|n| *n > 0)
    };
    let (first, last) = match fragment.split_once('-') {
        Some((first, last)) => (number(first)?, number(last)?),
        None => (number(fragment)?, number(fragment)?),
    };
    (first <= last).then_some((first, last))
}

/// A backtick fence longer than any run of backticks in `body`.
fn fence_for(body: &str) -> String {
    let mut longest = 0;
    let mut run = 0;
    for c in body.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    "`".repeat((longest + 1).max(3))
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::io::{self, Read};
    use std::sync::mpsc::{Receiver, Sender};

    use acp::types::EmbeddedResource;
    use agent::Model;
    use agent::Workspace;
    use agent::policy::Policy;
    use agent::session::SessionLog;
    use agent::tools::Registry;
    use agent_providers::{ChatRequest, EventStream, StreamEvent};

    use super::*;

    /// Answers each request from a script, then says "(done)"; keeps the requests.
    struct Scripted(Mutex<VecDeque<Vec<StreamEvent>>>, Requests);

    type Requests = Arc<Mutex<Vec<ChatRequest>>>;

    impl Model for Scripted {
        fn name(&self) -> &str {
            "scripted"
        }

        fn stream(&self, request: ChatRequest, _: Cancel) -> EventStream {
            lock(&self.1).push(request);
            let events = lock(&self.0).pop_front().unwrap_or_else(|| {
                vec![
                    StreamEvent::TextDelta("(done)".into()),
                    StreamEvent::Done(agent_providers::StopReason::EndTurn),
                ]
            });
            let (mut sender, receiver) = futures::channel::mpsc::channel(events.len().max(1));
            for event in events {
                sender.try_send(Ok(event)).unwrap();
            }
            receiver
        }
    }

    /// Standard input fed line by line from the test.
    struct Input {
        lines: Receiver<Vec<u8>>,
        buffer: Vec<u8>,
        at: usize,
    }

    impl Read for Input {
        fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
            if self.at == self.buffer.len() {
                match self.lines.recv() {
                    Ok(line) => {
                        self.buffer = line;
                        self.at = 0;
                    }
                    Err(_) => return Ok(0),
                }
            }
            let n = out.len().min(self.buffer.len() - self.at);
            out[..n].copy_from_slice(&self.buffer[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    /// Standard output, as messages for the test.
    struct Output {
        partial: Vec<u8>,
        messages: Sender<Value>,
    }

    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.partial.extend_from_slice(bytes);
            while let Some(end) = self.partial.iter().position(|&b| b == b'\n') {
                let line: Vec<u8> = self.partial.drain(..=end).collect();
                let _ = self.messages.send(serde_json::from_slice(&line).unwrap());
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct Client {
        input: Option<Sender<Vec<u8>>>,
        output: Receiver<Value>,
        server: Option<std::thread::JoinHandle<Result<(), String>>>,
        _dir: TempDir,
        root: PathBuf,
        /// What the model was sent, by every session.
        requests: Requests,
    }

    struct TempDir(PathBuf);

    impl Drop for TempDir {
        fn drop(&mut self) {
            if !self.0.as_os_str().is_empty() {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    impl Client {
        /// A server whose sessions answer from `script`, in a new folder.
        fn start(script: Vec<Vec<StreamEvent>>) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "knurl-acp-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            std::fs::create_dir_all(dir.join("logs")).unwrap();
            std::fs::write(dir.join("a.txt"), "old\n").unwrap();
            Self::start_in(TempDir(dir), script)
        }

        /// The same in the folder of an earlier one, as after a restart.
        fn start_in(dir: TempDir, script: Vec<Vec<StreamEvent>>) -> Self {
            // Unique among all servers, as the real names are.
            static SERIAL: AtomicU64 = AtomicU64::new(0);
            let root = std::fs::canonicalize(&dir.0).unwrap();
            let (input, lines) = mpsc::channel();
            let (messages, output) = mpsc::channel();
            let script = Arc::new(Mutex::new(Some(script)));
            let requests = Requests::default();
            let sent = requests.clone();
            let logs = root.join("logs");
            let server = std::thread::spawn(move || {
                let new_agent = |cwd: &Path, mode: Mode, start: Start| -> Result<Agent, String> {
                    let workspace = Workspace::new(cwd)?;
                    let (log, events) = match start {
                        Start::Load(id) => session::resume_session(&logs, id, workspace.root())?,
                        Start::New => {
                            let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
                            let path = logs.join(format!("s{serial}.jsonl"));
                            SessionLog::create(&path, "scripted", mode, workspace.root())?
                        }
                    };
                    let mut tools = Registry::builtin();
                    tools.add(Box::new(run_command::RunCommand::new(|command, _| {
                        Ok(sandbox::Outcome {
                            end: sandbox::End::Exited(0),
                            output: format!("ran {:?}", command.argv),
                            notes: Vec::new(),
                        })
                    })));
                    let script = lock(&script).take().unwrap_or_default();
                    Ok(Agent::new(
                        Box::new(Scripted(Mutex::new(script.into()), sent.clone())),
                        workspace,
                        Policy::new(mode),
                        tools,
                        log,
                        events,
                    ))
                };
                let input = io::BufReader::new(Input {
                    lines,
                    buffer: Vec::new(),
                    at: 0,
                });
                let output = Output {
                    partial: Vec::new(),
                    messages,
                };
                serve(input, Box::new(output), Mode::Ask, &new_agent)
            });
            Client {
                input: Some(input),
                output,
                server: Some(server),
                _dir: dir,
                root,
                requests,
            }
        }

        fn send(&self, message: Value) {
            let mut line = serde_json::to_vec(&message).unwrap();
            line.push(b'\n');
            self.input.as_ref().unwrap().send(line).unwrap();
        }

        fn next(&self) -> Value {
            self.output
                .recv_timeout(Duration::from_secs(10))
                .expect("a message from the server")
        }

        /// Messages up to and including the answer to request `id`.
        fn until_answer(&self, id: u64) -> Vec<Value> {
            let mut seen = Vec::new();
            loop {
                let message = self.next();
                let done = message.get("id") == Some(&json!(id)) && message.get("method").is_none();
                seen.push(message);
                if done {
                    return seen;
                }
            }
        }

        fn initialize(&self) {
            self.send(json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                             "params": {"protocolVersion": 1, "clientCapabilities": {}}}));
            let init = self.next();
            assert_eq!(init["result"]["protocolVersion"], 1);
            assert_eq!(
                init["result"]["agentCapabilities"]["promptCapabilities"]["embeddedContext"],
                true
            );
            assert_eq!(init["result"]["agentCapabilities"]["loadSession"], true);
        }

        fn open(&self) -> String {
            self.initialize();
            self.send(json!({"jsonrpc": "2.0", "id": 2, "method": "session/new",
                             "params": {"cwd": self.root, "mcpServers": []}}));
            let session = self.next();
            let decoded: NewSessionResponse =
                serde_json::from_value(session["result"].clone()).unwrap();
            assert_eq!(decoded.modes.unwrap().current_mode_id, "ask");
            // Only now does the client know the session its commands are for.
            assert_eq!(updates(&[self.next()]), [commands()]);
            decoded.session_id
        }

        /// Closes the connection and waits for the server; the folder lives on in
        /// what is returned.
        fn finish(mut self) -> TempDir {
            self.input = None;
            self.server.take().unwrap().join().unwrap().unwrap();
            std::mem::replace(&mut self._dir, TempDir(PathBuf::new()))
        }
    }

    fn updates(messages: &[Value]) -> Vec<SessionUpdate> {
        messages
            .iter()
            .filter(|m| m["method"] == "session/update")
            .map(|m| {
                serde_json::from_value::<SessionNotification>(m["params"].clone())
                    .unwrap()
                    .update
            })
            .collect()
    }

    /// Reads a.txt (edits need a fresh read), then changes it.
    fn edit_call() -> Vec<StreamEvent> {
        vec![
            StreamEvent::ToolCall {
                id: "r1".into(),
                name: "read_file".into(),
                input: json!({"path": "a.txt"}),
            },
            StreamEvent::ToolCall {
                id: "e1".into(),
                name: "edit_file".into(),
                input: json!({"path": "a.txt", "old_text": "old", "new_text": "new"}),
            },
            StreamEvent::Done(agent_providers::StopReason::ToolUse),
        ]
    }

    fn done() -> Vec<StreamEvent> {
        vec![
            StreamEvent::TextDelta("ok".into()),
            StreamEvent::Done(agent_providers::StopReason::EndTurn),
        ]
    }

    #[test]
    fn a_turn_streams_text_and_tools_then_ends() {
        let client = Client::start(vec![
            vec![
                StreamEvent::TextDelta("Looking.".into()),
                StreamEvent::ToolCall {
                    id: "r1".into(),
                    name: "read_file".into(),
                    input: json!({"path": "a.txt"}),
                },
                StreamEvent::Done(agent_providers::StopReason::ToolUse),
            ],
            vec![
                StreamEvent::TextDelta("It says old.".into()),
                StreamEvent::Done(agent_providers::StopReason::EndTurn),
            ],
        ]);
        let session = client.open();
        client.send(json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
                           "params": {"sessionId": session, "prompt": [{"type": "text", "text": "What is in a.txt?"}]}}));
        let messages = client.until_answer(3);
        let answer: PromptResponse =
            serde_json::from_value(messages.last().unwrap()["result"].clone()).unwrap();
        assert_eq!(answer.stop_reason, StopReason::EndTurn);
        let updates = updates(&messages);
        assert_eq!(
            updates[0],
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("Looking.")
            }
        );
        let SessionUpdate::ToolCall(call) = &updates[1] else {
            panic!("{updates:?}")
        };
        assert_eq!(
            (call.tool_call_id.as_str(), call.kind, call.status),
            ("r1", ToolKind::Read, ToolCallStatus::Pending)
        );
        assert!(call.title.contains("a.txt"), "{}", call.title);
        let SessionUpdate::ToolCallUpdate(started) = &updates[2] else {
            panic!("{updates:?}")
        };
        assert_eq!(started.status, Some(ToolCallStatus::InProgress));
        let SessionUpdate::ToolCallUpdate(finished) = &updates[3] else {
            panic!("{updates:?}")
        };
        assert_eq!(finished.status, Some(ToolCallStatus::Completed));
        assert!(matches!(
            &finished.content.as_deref().unwrap()[0],
            ToolCallContent::Content { content: ContentBlock::Text { text } } if text.contains("old")
        ));
        client.finish();
    }

    #[test]
    fn commands_are_answered_without_the_model() {
        // The script is empty: a request to the model would not say this.
        let client = Client::start(Vec::new());
        let session = client.open();
        for (id, text, says) in [
            (3, "/context", "context window"),
            (4, " /compact ", "nothing to summarize"),
        ] {
            client.send(json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
                               "params": {"sessionId": session, "prompt": [{"type": "text", "text": text}]}}));
            let updates = updates(&client.until_answer(id));
            assert!(
                updates.iter().any(|u| matches!(
                    u,
                    SessionUpdate::AgentMessageChunk { content: ContentBlock::Text { text } }
                        if text.contains(says)
                )),
                "{text}: {updates:?}"
            );
        }
        client.finish();
    }

    #[test]
    fn changes_need_agent_mode_and_the_users_answer() {
        let client = Client::start(vec![edit_call(), done(), edit_call(), done()]);
        let session = client.open();
        let file = client.root.join("a.txt");

        // Ask mode refuses without asking.
        client.send(json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
                           "params": {"sessionId": session, "prompt": [{"type": "text", "text": "Edit it"}]}}));
        let messages = client.until_answer(3);
        assert!(
            messages
                .iter()
                .all(|m| m["method"] != "session/request_permission")
        );
        assert!(updates(&messages).iter().any(|u| matches!(
            u,
            SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                status: Some(ToolCallStatus::Failed),
                ..
            })
        )));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old\n");

        client.send(
            json!({"jsonrpc": "2.0", "id": 4, "method": "session/set_mode",
                           "params": {"sessionId": session, "modeId": "agent"}}),
        );
        assert_eq!(client.next()["result"], json!({}));

        // Agent mode asks; "Deny" keeps the file.
        client.send(json!({"jsonrpc": "2.0", "id": 5, "method": "session/prompt",
                           "params": {"sessionId": session, "prompt": [{"type": "text", "text": "Edit it"}]}}));
        let ask = loop {
            let message = client.next();
            if message["method"] == "session/request_permission" {
                break message;
            }
        };
        let params: RequestPermissionParams =
            serde_json::from_value(ask["params"].clone()).unwrap();
        assert_eq!(params.tool_call.tool_call_id, "e1");
        assert_eq!(params.tool_call.kind, Some(ToolKind::Edit));
        assert!(params.options.iter().any(|o| o.kind.allows()));
        client.send(json!({"jsonrpc": "2.0", "id": ask["id"],
                           "result": {"outcome": {"outcome": "selected", "optionId": DENY}}}));
        client.until_answer(5);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old\n");
        client.finish();
    }

    #[test]
    fn a_command_is_shown_whole_and_allowed_for_that_command_only() {
        let run = |id: &str, argv: &[&str]| {
            vec![
                StreamEvent::ToolCall {
                    id: id.into(),
                    name: run_command::NAME.into(),
                    input: json!({ "argv": argv }),
                },
                StreamEvent::Done(agent_providers::StopReason::ToolUse),
            ]
        };
        let client = Client::start(vec![
            run("c1", &["npm", "test"]),
            run("c2", &["npm", "test"]),
            run("c3", &["npm", "test", "--fix it"]),
            done(),
        ]);
        let session = client.open();
        client.send(
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/set_mode",
                           "params": {"sessionId": session, "modeId": "agent"}}),
        );
        client.next();
        client.send(json!({"jsonrpc": "2.0", "id": 4, "method": "session/prompt",
                           "params": {"sessionId": session, "prompt": [{"type": "text", "text": "Test it"}]}}));
        let question = || loop {
            let message = client.next();
            assert_ne!(message["id"], 4, "it ended without asking");
            if message["method"] == "session/request_permission" {
                break message;
            }
        };
        let ask = question();
        let params: RequestPermissionParams =
            serde_json::from_value(ask["params"].clone()).unwrap();
        assert_eq!(params.tool_call.tool_call_id, "c1");
        assert_eq!(params.tool_call.kind, Some(ToolKind::Execute));
        assert!(params.tool_call.title.unwrap().contains("\nnpm test\n"));
        assert!(
            (params.options.iter()).any(|o| o.name == "Allow this exact command for this session")
        );
        client.send(json!({"jsonrpc": "2.0", "id": ask["id"],
                           "result": {"outcome": {"outcome": "selected", "optionId": ALLOW_SESSION}}}));
        // The same command runs again without a question; one more argument asks.
        let ask = question();
        assert_eq!(ask["params"]["toolCall"]["toolCallId"], "c3");
        let title = ask["params"]["toolCall"]["title"].as_str().unwrap();
        assert!(title.contains(r#"npm test "--fix it""#), "{title}");
        client.send(json!({"jsonrpc": "2.0", "id": ask["id"],
                           "result": {"outcome": {"outcome": "selected", "optionId": DENY}}}));
        client.until_answer(4);
        client.finish();
    }

    #[test]
    fn an_allowed_change_is_made_and_a_cancel_ends_a_wait() {
        let client = Client::start(vec![edit_call(), done(), edit_call(), done()]);
        let session = client.open();
        client.send(
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/set_mode",
                           "params": {"sessionId": session, "modeId": "agent"}}),
        );
        client.next();
        let prompt = |id: u64| {
            client.send(json!({"jsonrpc": "2.0", "id": id, "method": "session/prompt",
                               "params": {"sessionId": session, "prompt": [{"type": "text", "text": "Edit it"}]}}));
            // What is changed is shown before the question.
            let mut shown = false;
            loop {
                let message = client.next();
                let content = &message["params"]["update"]["content"][0];
                if content["type"] == "diff" {
                    assert_eq!(content["oldText"], "old");
                    assert_eq!(content["newText"], "new");
                    shown = true;
                }
                if message["method"] == "session/request_permission" {
                    assert!(shown);
                    break message;
                }
            }
        };

        let ask = prompt(4);
        // One turn at a time, and no mode change while it works.
        client.send(json!({"jsonrpc": "2.0", "id": 5, "method": "session/prompt",
                           "params": {"sessionId": session, "prompt": [{"type": "text", "text": "Again"}]}}));
        assert!(
            client.next()["error"]["message"]
                .as_str()
                .unwrap()
                .contains("still working")
        );
        client.send(
            json!({"jsonrpc": "2.0", "id": 6, "method": "session/set_mode",
                           "params": {"sessionId": session, "modeId": "ask"}}),
        );
        assert!(client.next()["error"].is_object());
        client.send(json!({"jsonrpc": "2.0", "id": ask["id"],
                           "result": {"outcome": {"outcome": "selected", "optionId": ALLOW_ONCE}}}));
        client.until_answer(4);
        assert_eq!(
            std::fs::read_to_string(client.root.join("a.txt")).unwrap(),
            "new\n"
        );

        // A cancel while the user is being asked ends the turn without the change.
        std::fs::write(client.root.join("a.txt"), "old\n").unwrap();
        prompt(7);
        client.send(json!({"jsonrpc": "2.0", "method": "session/cancel",
                           "params": {"sessionId": session}}));
        let messages = client.until_answer(7);
        let answer: PromptResponse =
            serde_json::from_value(messages.last().unwrap()["result"].clone()).unwrap();
        assert_eq!(answer.stop_reason, StopReason::Cancelled);
        assert_eq!(
            std::fs::read_to_string(client.root.join("a.txt")).unwrap(),
            "old\n"
        );
        client.finish();
    }

    #[test]
    fn a_closed_connection_ends_a_waiting_turn() {
        let client = Client::start(vec![edit_call()]);
        let session = client.open();
        client.send(
            json!({"jsonrpc": "2.0", "id": 3, "method": "session/set_mode",
                           "params": {"sessionId": session, "modeId": "agent"}}),
        );
        client.next();
        client.send(json!({"jsonrpc": "2.0", "id": 4, "method": "session/prompt",
                           "params": {"sessionId": session, "prompt": [{"type": "text", "text": "Edit it"}]}}));
        while client.next()["method"] != "session/request_permission" {}
        // The server returns (the test would hang otherwise) and nothing changed.
        let root = client.root.clone();
        let _dir = client.finish();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "old\n"
        );
    }

    #[test]
    fn bad_messages_get_errors_not_crashes() {
        let client = Client::start(Vec::new());
        client.send(json!({"jsonrpc": "2.0", "id": 1, "method": "session/new",
                           "params": {"cwd": client.root}}));
        assert!(
            client.next()["error"]["message"]
                .as_str()
                .unwrap()
                .contains("initialize")
        );
        let session = client.open();
        client
            .input
            .as_ref()
            .unwrap()
            .send(b"{not json\n".to_vec())
            .unwrap();
        assert_eq!(client.next()["error"]["code"], PARSE_ERROR);
        for (params, method) in [
            (json!({"cwd": "relative"}), "session/new"),
            (json!({"sessionId": "nope", "prompt": []}), "session/prompt"),
            (
                json!({"sessionId": session, "prompt": []}),
                "session/prompt",
            ),
            (
                json!({"sessionId": session, "modeId": "yolo"}),
                "session/set_mode",
            ),
            (json!({"sessionId": 5}), "session/prompt"),
            (json!({}), "session/load"),
            (
                json!({"sessionId": session, "cwd": "relative", "mcpServers": []}),
                "session/load",
            ),
        ] {
            client.send(json!({"jsonrpc": "2.0", "id": 9, "method": method, "params": params}));
            let reply = client.next();
            assert!(
                reply["error"]["code"].is_i64(),
                "{method} {params}: {reply}"
            );
            assert_eq!(reply["id"], 9);
        }
        // An answer to nothing, and unknown notifications, are ignored.
        client.send(json!({"jsonrpc": "2.0", "id": 77, "result": {}}));
        client.send(json!({"jsonrpc": "2.0", "method": "something/new", "params": {}}));
        client.send(
            json!({"jsonrpc": "2.0", "id": 10, "method": "session/set_mode",
                           "params": {"sessionId": session, "modeId": "agent"}}),
        );
        assert_eq!(client.next()["id"], 10);
        client.finish();
    }

    /// The first turn of a conversation: a.txt is read, then answered about.
    fn first_turn() -> Vec<Vec<StreamEvent>> {
        vec![
            vec![
                StreamEvent::TextDelta("Looking.".into()),
                StreamEvent::ToolCall {
                    id: "r1".into(),
                    name: "read_file".into(),
                    input: json!({"path": "a.txt"}),
                },
                StreamEvent::Done(agent_providers::StopReason::ToolUse),
            ],
            vec![
                StreamEvent::TextDelta("It says old.".into()),
                StreamEvent::Done(agent_providers::StopReason::EndTurn),
            ],
        ]
    }

    #[test]
    fn a_conversation_is_loaded_after_a_restart_and_goes_on() {
        let client = Client::start(first_turn());
        let session = client.open();
        assert!(session::is_session_id(&session), "{session}");
        client.send(json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
                           "params": {"sessionId": session, "prompt": [{"type": "text", "text": "What is in a.txt?"}]}}));
        client.until_answer(3);
        let dir = client.finish();

        // A new process, as after a restart.
        let client = Client::start_in(dir, vec![done()]);
        client.initialize();
        let load = |id: u64| {
            client.send(json!({"jsonrpc": "2.0", "id": id, "method": "session/load",
                               "params": {"sessionId": session, "cwd": client.root, "mcpServers": []}}));
            let messages = client.until_answer(id);
            let answer = &messages.last().unwrap()["result"];
            let answer: LoadSessionResponse = serde_json::from_value(answer.clone()).unwrap();
            assert_eq!(answer.modes.unwrap().current_mode_id, "ask");
            // Every update came before the answer, and is for that session.
            assert!(
                messages[..messages.len() - 1]
                    .iter()
                    .all(|m| m["method"] == "session/update" && m["params"]["sessionId"] == session)
            );
            // Its commands come right after.
            assert_eq!(updates(&[client.next()]), [commands()]);
            updates(&messages)
        };
        let replayed = load(2);
        assert_eq!(replayed.len(), 5, "{replayed:?}");
        assert_eq!(
            replayed[0],
            SessionUpdate::UserMessageChunk {
                content: ContentBlock::text("What is in a.txt?")
            }
        );
        assert_eq!(
            replayed[1],
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("Looking.")
            }
        );
        let SessionUpdate::ToolCall(call) = &replayed[2] else {
            panic!("{replayed:?}")
        };
        assert_eq!(
            (call.tool_call_id.as_str(), call.kind),
            ("r1", ToolKind::Read)
        );
        assert!(call.title.contains("a.txt"), "{}", call.title);
        let SessionUpdate::ToolCallUpdate(result) = &replayed[3] else {
            panic!("{replayed:?}")
        };
        assert_eq!(result.status, Some(ToolCallStatus::Completed));
        assert!(matches!(
            &result.content.as_deref().unwrap()[0],
            ToolCallContent::Content { content: ContentBlock::Text { text } } if text.contains("old")
        ));
        assert_eq!(
            replayed[4],
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("It says old.")
            }
        );

        // The next message goes on with all of it.
        client.send(json!({"jsonrpc": "2.0", "id": 3, "method": "session/prompt",
                           "params": {"sessionId": session, "prompt": [{"type": "text", "text": "And now?"}]}}));
        let answer = client.until_answer(3);
        assert_eq!(answer.last().unwrap()["result"]["stopReason"], "end_turn");
        {
            let requests = lock(&client.requests);
            let sent = &requests[0].messages;
            assert_eq!(sent.len(), 5, "{sent:?}");
            assert_eq!(sent[0], agent_providers::Message::user("What is in a.txt?"));
            assert_eq!(sent[4], agent_providers::Message::user("And now?"));
        }

        // Loaded again while it is open: the same session, with the new turn too.
        let replayed = load(4);
        assert_eq!(replayed.len(), 7, "{replayed:?}");
        assert_eq!(
            replayed[5],
            SessionUpdate::UserMessageChunk {
                content: ContentBlock::text("And now?")
            }
        );
        let dir = client.finish();
        let logs = std::fs::read_dir(dir.0.join("logs")).unwrap().count();
        assert_eq!(logs, 1, "no second log was begun");
    }

    #[test]
    fn loads_that_cannot_be_done_are_errors() {
        let client = Client::start(Vec::new());
        client.initialize();
        let logs = client.root.join("logs");
        // A log with a broken line in the middle, and a file outside the logs folder.
        std::fs::write(
            logs.join("bad.jsonl"),
            "{\"type\":\"session_start\",\"version\":2,\"model\":\"m\",\"mode\":\"ask\"}\nnot json\n{\"type\":\"turn_end\",\"reason\":\"done\"}\n",
        )
        .unwrap();
        std::fs::write(client.root.join("x.jsonl"), "{}\n").unwrap();
        let other = client.root.join("logs");
        for (id, cwd, says) in [
            ("..\\x", &client.root, "not the id"),
            ("../x", &client.root, "not the id"),
            ("a/b", &client.root, "not the id"),
            ("", &client.root, "not the id"),
            ("nope", &client.root, "no saved conversation"),
            ("bad", &client.root, "damaged at line 2"),
        ] {
            client.send(json!({"jsonrpc": "2.0", "id": 9, "method": "session/load",
                               "params": {"sessionId": id, "cwd": cwd, "mcpServers": []}}));
            let reply = client.next();
            assert_eq!(reply["id"], 9, "{id}: nothing is replayed first");
            let message = reply["error"]["message"].as_str().unwrap_or_default();
            assert!(message.contains(says), "{id}: {reply}");
        }
        // Another folder than its own.
        let session = {
            client.send(json!({"jsonrpc": "2.0", "id": 10, "method": "session/new",
                               "params": {"cwd": client.root, "mcpServers": []}}));
            let reply = client.next();
            client.next(); // its commands
            reply["result"]["sessionId"].as_str().unwrap().to_owned()
        };
        client.send(json!({"jsonrpc": "2.0", "id": 11, "method": "session/load",
                           "params": {"sessionId": session, "cwd": other, "mcpServers": []}}));
        let reply = client.next();
        assert!(
            reply["error"]["message"]
                .as_str()
                .unwrap()
                .contains("was held in"),
            "{reply}"
        );
        // Nothing was harmed, and the server goes on.
        assert!(
            std::fs::read_to_string(logs.join("bad.jsonl"))
                .unwrap()
                .contains("not json")
        );
        client.send(
            json!({"jsonrpc": "2.0", "id": 12, "method": "session/set_mode",
                           "params": {"sessionId": "nope", "modeId": "agent"}}),
        );
        assert_eq!(client.next()["id"], 12);
        client.finish();
    }

    #[test]
    fn a_replay_says_what_was_cut_short_summarized_or_failed() {
        let client = Client::start(Vec::new());
        client.initialize();
        let lines = [
            json!({"type": "session_start", "version": 2, "model": "m", "mode": "agent"}),
            json!({"type": "user_message", "text": "Fix it"}),
            json!({"type": "assistant_message", "text": "", "tool_calls": [
                {"id": "c1", "name": "read_file", "input": {"path": "a.txt"}},
                {"id": "c2", "name": "no_such_tool", "input": {}}]}),
            json!({"type": "tool_result", "id": "c1", "content": "x".repeat(MAX_REPLAYED_TEXT * 2), "is_error": false}),
            // A result for no call that waits for it is not shown.
            json!({"type": "tool_result", "id": "zz", "content": "stray", "is_error": false}),
            json!({"type": "error", "message": "The provider refused."}),
            json!({"type": "turn_end", "reason": "error"}),
            json!({"type": "compacted", "summary": "S", "kept_from": 1, "context_tokens": 5}),
        ];
        let mut log = String::new();
        for line in lines {
            log.push_str(&line.to_string());
            log.push('\n');
        }
        std::fs::write(client.root.join("logs").join("old.jsonl"), log).unwrap();
        client.send(json!({"jsonrpc": "2.0", "id": 2, "method": "session/load",
                           "params": {"sessionId": "old", "cwd": client.root, "mcpServers": []}}));
        let replayed = updates(&client.until_answer(2));
        assert_eq!(replayed.len(), 7, "{replayed:?}");
        let SessionUpdate::ToolCall(c2) = &replayed[2] else {
            panic!("{replayed:?}")
        };
        assert_eq!(
            (c2.tool_call_id.as_str(), c2.title.as_str()),
            ("c2", "no_such_tool")
        );
        let SessionUpdate::ToolCallUpdate(c1) = &replayed[3] else {
            panic!("{replayed:?}")
        };
        assert_eq!(c1.tool_call_id, "c1");
        let shown = serde_json::to_string(&c1.content).unwrap();
        assert!(shown.len() < MAX_REPLAYED_TEXT + 200 && shown.contains("cut:"));
        // The call that never got a result was not run again, and says so.
        let SessionUpdate::ToolCallUpdate(c2) = &replayed[4] else {
            panic!("{replayed:?}")
        };
        assert_eq!(
            (c2.tool_call_id.as_str(), c2.status),
            ("c2", Some(ToolCallStatus::Failed))
        );
        assert!(
            serde_json::to_string(&c2.content)
                .unwrap()
                .contains("Interrupted")
        );
        assert!(matches!(
            &replayed[5],
            SessionUpdate::AgentMessageChunk { content: ContentBlock::Text { text } } if text.contains("The provider refused.")
        ));
        assert!(matches!(
            &replayed[6],
            SessionUpdate::AgentThoughtChunk { content: ContentBlock::Text { text } } if text.contains("summarized")
        ));
        client.finish();
    }

    #[test]
    fn a_long_replay_keeps_its_newest_part_and_says_so() {
        let user = |n: usize| {
            (
                SessionUpdate::UserMessageChunk {
                    content: ContentBlock::text(format!("q{n}")),
                },
                2,
            )
        };
        let call = |id: &str| {
            (
                SessionUpdate::ToolCall(ToolCall {
                    tool_call_id: id.into(),
                    title: "t".into(),
                    kind: ToolKind::Other,
                    status: ToolCallStatus::Pending,
                    content: Vec::new(),
                    locations: Vec::new(),
                }),
                1,
            )
        };
        let result = |id: &str| {
            (
                SessionUpdate::ToolCallUpdate(ToolCallUpdate {
                    tool_call_id: id.into(),
                    status: Some(ToolCallStatus::Completed),
                    ..ToolCallUpdate::default()
                }),
                1,
            )
        };
        // Short enough: all of it, as it was.
        let short = vec![user(0), call("a"), result("a")];
        assert_eq!(
            bounded(short.clone()),
            short.into_iter().map(|(u, _)| u).collect::<Vec<_>>()
        );

        // Too many: the newest, from a question on, with a note first.
        let mut many = Vec::new();
        for n in 0..MAX_REPLAY_UPDATES {
            many.push(user(n));
        }
        many.push(call("old"));
        many.push(user(MAX_REPLAY_UPDATES));
        let shown = bounded(many);
        assert!(shown.len() <= MAX_REPLAY_UPDATES + 1);
        assert!(matches!(
            &shown[0],
            SessionUpdate::AgentMessageChunk { content: ContentBlock::Text { text } } if text.contains("not shown")
        ));
        assert!(matches!(&shown[1], SessionUpdate::UserMessageChunk { .. }));
        assert_eq!(
            shown.last(),
            Some(&user(MAX_REPLAY_UPDATES).0),
            "the newest is kept"
        );

        // Too large, and nothing is left to start at but a result of a call cut off.
        let big = MAX_REPLAY_BYTES / 2 + 1;
        let shown = bounded(vec![
            (call("a").0, big),
            (result("a").0, 1),
            (call("b").0, big),
            (result("b").0, 1),
        ]);
        assert_eq!(shown.len(), 3, "{shown:?}");
        assert_eq!(shown[1], call("b").0);
        assert_eq!(shown[2], result("b").0);

        // Long texts are cut on a character boundary and say so.
        let text = "é".repeat(MAX_REPLAYED_TEXT);
        let shown = cut(&text, MAX_REPLAYED_TEXT);
        assert!(shown.len() < MAX_REPLAYED_TEXT + 100);
        assert!(shown.ends_with(&format!("(cut: {} bytes in all)", text.len())));
        assert_eq!(cut("short", MAX_REPLAYED_TEXT), "short");
    }

    #[test]
    fn messages_become_text_with_attachments_named() {
        let root = std::env::temp_dir().join("project");
        let file = url::Url::from_file_path(root.join("src").join("main.rs"))
            .unwrap()
            .to_string();
        let text = prompt_text(
            &[
                ContentBlock::text("Fix this"),
                ContentBlock::ResourceLink {
                    name: "main.rs".into(),
                    uri: file.clone(),
                },
                ContentBlock::Resource {
                    resource: EmbeddedResource {
                        uri: format!("{file}#L3-L5"),
                        text: Some("let a = ```x```;".into()),
                    },
                },
                ContentBlock::Image {
                    mime_type: "image/png".into(),
                },
                ContentBlock::Unknown,
            ],
            &root,
        )
        .unwrap();
        assert_eq!(
            text,
            "Fix this\n\n[Attached file: src/main.rs]\n\n\
             Attached src/main.rs (lines 3-5):\n````\nlet a = ```x```;\n````\n\n\
             [An attachment was left out: this agent reads text only.]"
        );
        assert!(prompt_text(&[ContentBlock::text("  ")], &root).is_err());
        let huge = ContentBlock::text("x".repeat(MAX_PROMPT_BYTES + 1));
        assert!(prompt_text(&[huge], &root).is_err());
        assert_eq!(lines("L4"), Some((4, 4)));
        assert_eq!(lines("L5-L3"), None);
        assert_eq!(lines("L0"), None);
        assert_eq!(
            shown("untitled:Untitled-1", &root),
            None,
            "other schemes are shown as they are"
        );
    }

    #[test]
    fn every_built_in_tool_has_a_kind() {
        for spec in Registry::builtin().specs() {
            assert_ne!(tool_kind(&spec.name), ToolKind::Other, "{}", spec.name);
        }
    }
}
