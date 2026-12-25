//! A running `claude` program: starting it, writing to it and reading from it.
//!
//! Two threads per program, like the editor's other protocol clients: a writer that
//! drains a bounded queue into the program's input (the UI never blocks on a full
//! pipe) and a reader that decodes its output, completes the editor's control
//! requests, refuses control requests the editor does not support, and passes events
//! on through a bounded channel (a program that floods us is slowed down rather than
//! buffered without limit).

use std::collections::HashMap;
use std::future::Future;
use std::io::{BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use acp::types::PermissionOutcome;
use base64::Engine;
use futures::channel::{mpsc, oneshot};
use jsonrpc::process::{self, ServerProcess};
use jsonrpc::{Error, Framing, ResponseError};
use serde_json::{Value, json};

use crate::catalog::{Applied, Catalog};
use crate::decode::{ALLOW, ALLOW_FOR_SESSION, DENY, Decoder, Event, Inbound};

/// Messages waiting to be written before the program is considered hung.
const MAX_QUEUED_OUT: usize = 1024;
/// Events waiting for the UI.
const EVENTS_BOUND: usize = 1024;
/// The editor's control requests waiting for an answer at once.
const MAX_PENDING: usize = 64;
/// Permission prompts waiting for the user at once; more are denied.
const MAX_PROMPTS: usize = 64;
/// Denied tool calls waiting to be told to the decoder (it takes them at once).
const MAX_DENIED: usize = 64;

/// The arguments that make `claude` speak this protocol: one JSON message per line
/// both ways, partial answers included, permission prompts and questions sent to the
/// editor.
const PROTOCOL_ARGS: &[&str] = &[
    "-p",
    "--input-format",
    "stream-json",
    "--output-format",
    "stream-json",
    "--verbose",
    "--include-partial-messages",
    "--permission-prompt-tool",
    "stdio",
];

/// Variables not passed on: they tell `claude` it runs inside another Claude Code
/// session (as when the editor was started from one), which changes how it behaves
/// and would connect it to that session.
pub(crate) const REMOVED_ENV: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_PID",
];

/// One part of a message from the user.
#[derive(Clone, Debug)]
pub enum Part {
    Text(String),
    /// `media_type` is one the API takes: PNG, JPEG, GIF or WebP.
    Image {
        media_type: &'static str,
        data: Arc<[u8]>,
    },
}

impl Part {
    fn block(&self) -> Value {
        match self {
            Part::Text(text) => json!({"type": "text", "text": text}),
            Part::Image { media_type, data } => json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": media_type,
                    "data": base64::engine::general_purpose::STANDARD.encode(data),
                }
            }),
        }
    }
}

/// A program that offers tools over MCP on its standard input and output.
#[derive(Clone, Copy)]
pub struct ToolServer<'a> {
    pub name: &'a str,
    pub command: &'a str,
    pub args: &'a [String],
}

/// How to start Claude Code.
pub struct StartOptions<'a> {
    /// The permission mode to start in (see [`crate::MODES`]).
    pub mode: &'a str,
    /// More arguments from the user's own settings (a model, say), after ours.
    pub extra_args: &'a [String],
    /// An MCP server for it to start, besides the user's own.
    pub server: Option<ToolServer<'a>>,
    /// Variables added to the inherited environment.
    pub env: &'a [(String, String)],
    /// A saved conversation to continue (a session id; see [`crate::history`]).
    pub resume: Option<&'a str>,
}

/// A started program.
pub struct Connection {
    pub client: ClaudeClient,
    pub process: ServerProcess,
    pub events: mpsc::Receiver<Event>,
}

/// Starts `program` (the `claude` executable) in `cwd`, the project folder.
pub fn start(program: &Path, cwd: &Path, options: StartOptions) -> std::io::Result<Connection> {
    if options
        .resume
        .is_some_and(|id| !crate::history::is_session_id(id))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a conversation id",
        ));
    }
    let args = arguments(
        options.mode,
        options.resume,
        options.server,
        options.extra_args,
    );
    let spawned = process::spawn_with_env_removed(program, &args, cwd, options.env, REMOVED_ENV)?;
    let (client, events) = ClaudeClient::start(spawned.stdout, spawned.stdin, cwd.into())?;
    Ok(Connection {
        client,
        process: spawned.process,
        events,
    })
}

fn arguments(
    mode: &str,
    resume: Option<&str>,
    server: Option<ToolServer>,
    extra: &[String],
) -> Vec<String> {
    let server = server.map(|server| {
        let about = json!({ "type": "stdio", "command": server.command, "args": server.args });
        json!({ "mcpServers": { server.name: about } }).to_string()
    });
    PROTOCOL_ARGS
        .iter()
        .map(|a| a.to_string())
        // It takes everything up to the next option, so one of ours has to follow.
        .chain(
            server
                .into_iter()
                .flat_map(|about| ["--mcp-config".into(), about]),
        )
        .chain(["--permission-mode".into(), mode.into()])
        .chain(
            resume
                .into_iter()
                .flat_map(|id| ["--resume".into(), id.to_owned()]),
        )
        .chain(extra.iter().cloned())
        .collect()
}

/// What answering a permission prompt needs: the tool's input, sent back unchanged,
/// and the session-scoped rules to add if the user allows for the session.
struct Prompt {
    input: Value,
    suggestions: Vec<Value>,
    /// The tool call the prompt is about.
    tool_call_id: String,
}

struct Inner {
    out: SyncSender<Vec<u8>>,
    closed: AtomicBool,
    next_id: AtomicU64,
    pending: Mutex<HashMap<String, oneshot::Sender<Result<Value, String>>>>,
    prompts: Mutex<HashMap<String, Prompt>>,
    /// Tool calls the user denied (or whose prompt was cancelled), for the reader to
    /// pass to the decoder: their failure is then shown as "not run", not as Claude
    /// Code's message to the model.
    denied: Mutex<Vec<String>>,
}

impl Inner {
    fn send(&self, message: &Value) -> Result<(), Error> {
        if self.closed.load(Ordering::Acquire) {
            return Err(Error::Closed);
        }
        let body = serde_json::to_vec(message).map_err(Error::Decode)?;
        match self.out.try_send(body) {
            Ok(()) => Ok(()),
            Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) => {
                // Not reading its input: treated as hung.
                self.close();
                Err(Error::Closed)
            }
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        // Dropping the senders completes every waiting request with `Closed`.
        if let Ok(mut pending) = self.pending.lock() {
            pending.clear();
        }
        if let Ok(mut prompts) = self.prompts.lock() {
            prompts.clear();
        }
    }

    fn answer(&self, request_id: &str, response: Value) -> Result<(), Error> {
        self.send(&json!({
            "type": "control_response",
            "response": {"subtype": "success", "request_id": request_id, "response": response}
        }))
    }

    fn refuse(&self, request_id: &str, error: &str) -> Result<(), Error> {
        self.send(&json!({
            "type": "control_response",
            "response": {"subtype": "error", "request_id": request_id, "error": error}
        }))
    }
}

/// The editor's side of a conversation with Claude Code. Cheap to clone.
#[derive(Clone)]
pub struct ClaudeClient {
    inner: Arc<Inner>,
}

impl ClaudeClient {
    /// Starts the reader and writer threads over `reader` (the program's output) and
    /// `writer` (its input); `root` is the project folder, for showing paths.
    pub fn start(
        reader: impl Read + Send + 'static,
        writer: impl Write + Send + 'static,
        root: PathBuf,
    ) -> std::io::Result<(Self, mpsc::Receiver<Event>)> {
        let (out_tx, out_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(MAX_QUEUED_OUT);
        let (events_tx, events_rx) = mpsc::channel(EVENTS_BOUND);
        let inner = Arc::new(Inner {
            out: out_tx,
            closed: AtomicBool::new(false),
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            prompts: Mutex::new(HashMap::new()),
            denied: Mutex::new(Vec::new()),
        });

        let writer_inner = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("claude-writer".into())
            .spawn(move || {
                let mut writer = writer;
                while let Ok(body) = out_rx.recv() {
                    if Framing::Lines.write(&mut writer, &body).is_err() {
                        if let Some(inner) = writer_inner.upgrade() {
                            inner.close();
                        }
                        break;
                    }
                }
                // Dropping the writer closes the program's input: it exits on that.
            })?;

        let reader_inner = Arc::downgrade(&inner);
        std::thread::Builder::new()
            .name("claude-reader".into())
            .spawn(move || read_loop(reader, Decoder::new(root), reader_inner, events_tx))?;

        Ok((Self { inner }, events_rx))
    }

    /// The handshake: tells Claude Code the editor answers control requests. Returns
    /// what it offers.
    pub fn initialize(&self) -> impl Future<Output = Result<Catalog, Error>> + use<> {
        let answer = self.control(json!({"subtype": "initialize", "hooks": null}));
        async move { answer.await.map(|a| Catalog::read(&a)) }
    }

    /// The model and effort the conversation runs with.
    pub fn applied(&self) -> impl Future<Output = Result<Applied, Error>> + use<> {
        let answer = self.control(json!({"subtype": "get_settings"}));
        async move { answer.await.map(|a| Applied::read(&a)) }
    }

    /// Uses another model from the next message on.
    pub fn set_model(&self, model: &str) -> impl Future<Output = Result<Value, Error>> + use<> {
        self.control(json!({"subtype": "set_model", "model": model}))
    }

    /// Uses another effort level, for this conversation only.
    pub fn set_effort(&self, level: &str) -> impl Future<Output = Result<Value, Error>> + use<> {
        self.control(json!({"subtype": "apply_flag_settings", "settings": {"effortLevel": level}}))
    }

    /// Sends the user's message: what they wrote, then what they attached. The turn's
    /// progress and end arrive as events.
    pub fn prompt(&self, parts: &[Part]) -> Result<(), Error> {
        let content: Vec<Value> = parts.iter().map(Part::block).collect();
        self.inner.send(&json!({
            "type": "user",
            "message": {"role": "user", "content": content},
            "parent_tool_use_id": null,
            "session_id": ""
        }))
    }

    /// Stops the running turn; it ends with a `result` as usual.
    pub fn interrupt(&self) -> impl Future<Output = Result<Value, Error>> + use<> {
        self.control(json!({"subtype": "interrupt"}))
    }

    pub fn set_permission_mode(
        &self,
        mode: &str,
    ) -> impl Future<Output = Result<Value, Error>> + use<> {
        self.control(json!({"subtype": "set_permission_mode", "mode": mode}))
    }

    /// Answers permission prompt `id`. Returns the permission mode the answer switched
    /// to, if it did (allowing for the session can mean "accept edits from now on").
    pub fn answer_permission(
        &self,
        id: &str,
        outcome: &PermissionOutcome,
    ) -> Result<Option<String>, Error> {
        let prompt = self
            .inner
            .prompts
            .lock()
            .ok()
            .and_then(|mut p| p.remove(id));
        let Some(prompt) = prompt else {
            // Answered already, or cancelled by Claude Code.
            return Ok(None);
        };
        let (response, mode) = match outcome {
            PermissionOutcome::Selected { option_id } if option_id == ALLOW => (
                json!({"behavior": "allow", "updatedInput": prompt.input}),
                None,
            ),
            PermissionOutcome::Selected { option_id } if option_id == ALLOW_FOR_SESSION => {
                let mode = prompt.suggestions.iter().find_map(|s| {
                    (s.get("type").and_then(Value::as_str) == Some("setMode"))
                        .then(|| s.get("mode").and_then(Value::as_str))
                        .flatten()
                        .map(str::to_owned)
                });
                (
                    json!({"behavior": "allow", "updatedInput": prompt.input,
                           "updatedPermissions": prompt.suggestions}),
                    mode,
                )
            }
            PermissionOutcome::Selected { option_id } if option_id == DENY => (
                json!({"behavior": "deny", "message": "The user denied this in the editor."}),
                None,
            ),
            // Cancelled, or an option this client never offered.
            _ => (
                json!({"behavior": "deny", "message": "The request was cancelled in the editor."}),
                None,
            ),
        };
        if response["behavior"] == "deny"
            && let Ok(mut denied) = self.inner.denied.lock()
            && denied.len() < MAX_DENIED
        {
            denied.push(prompt.tool_call_id);
        }
        self.inner.answer(id, response)?;
        Ok(mode)
    }

    /// Answers Claude's questions (prompt `id`), one answer per question in order.
    pub fn answer_questions(&self, id: &str, answers: &[String]) -> Result<(), Error> {
        let prompt = self
            .inner
            .prompts
            .lock()
            .ok()
            .and_then(|mut p| p.remove(id));
        let Some(prompt) = prompt else {
            // Withdrawn by Claude Code meanwhile.
            return Ok(());
        };
        let input = crate::question::answered(prompt.input, answers);
        self.inner
            .answer(id, json!({"behavior": "allow", "updatedInput": input}))
    }

    /// Closes the program's input (it exits on that) and fails waiting requests.
    pub fn close(&self) {
        self.inner.close();
    }

    fn control(&self, request: Value) -> impl Future<Output = Result<Value, Error>> + use<> {
        let id = format!(
            "knurl-{}",
            self.inner.next_id.fetch_add(1, Ordering::Relaxed)
        );
        let (tx, rx) = oneshot::channel();
        let queued = match self.inner.pending.lock() {
            Ok(mut pending) if pending.len() < MAX_PENDING => {
                pending.insert(id.clone(), tx);
                Ok(())
            }
            Ok(_) => Err(Error::Busy),
            Err(_) => Err(Error::Closed),
        };
        let sent = queued.and_then(|()| {
            self.inner.send(&json!({
                "type": "control_request", "request_id": id, "request": request
            }))
        });
        if sent.is_err()
            && let Ok(mut pending) = self.inner.pending.lock()
        {
            pending.remove(&id);
        }
        async move {
            sent?;
            match rx.await {
                Ok(Ok(value)) => Ok(value),
                Ok(Err(message)) => Err(Error::Server(ResponseError::new(-32603, message))),
                Err(_) => Err(Error::Closed),
            }
        }
    }
}

fn read_loop(
    reader: impl Read,
    mut decoder: Decoder,
    inner: std::sync::Weak<Inner>,
    mut events: mpsc::Sender<Event>,
) {
    let mut reader = BufReader::with_capacity(64 * 1024, reader);
    let mut emit = |event: Event| {
        futures::executor::block_on(futures::SinkExt::send(&mut events, event)).is_ok()
    };
    let error = loop {
        let line = match Framing::Lines.read(&mut reader) {
            Ok(Some(line)) => line,
            Ok(None) => break None,
            Err(err) => break Some(err.to_string()),
        };
        // Denials are recorded before their answer is sent, so a tool's result never
        // arrives before the decoder knows it was denied.
        if let Some(inner) = inner.upgrade()
            && let Ok(mut denied) = inner.denied.lock()
        {
            for id in denied.drain(..) {
                decoder.denied(id);
            }
        }
        for inbound in decoder.line(&line) {
            let Some(inner) = inner.upgrade() else {
                return;
            };
            let event = match inbound {
                Inbound::Event(event) => {
                    if let Event::PermissionCancelled(id) = &event
                        && let Ok(mut prompts) = inner.prompts.lock()
                    {
                        prompts.remove(id);
                    }
                    Some(event)
                }
                Inbound::ControlResponse { request_id, result } => {
                    let waiting = inner
                        .pending
                        .lock()
                        .ok()
                        .and_then(|mut p| p.remove(&request_id));
                    if let Some(tx) = waiting {
                        let _ = tx.send(result);
                    }
                    None
                }
                Inbound::Permission {
                    event,
                    request_id,
                    input,
                    suggestions,
                } => {
                    let tool_call_id = match &event {
                        Event::Permission { tool_call, .. } => tool_call.tool_call_id.clone(),
                        _ => request_id.clone(),
                    };
                    let kept = match inner.prompts.lock() {
                        Ok(mut prompts) if prompts.len() < MAX_PROMPTS => {
                            let prompt = Prompt {
                                input,
                                suggestions,
                                tool_call_id,
                            };
                            prompts.insert(request_id.clone(), prompt);
                            true
                        }
                        _ => false,
                    };
                    if kept {
                        Some(event)
                    } else {
                        let _ = inner.answer(
                            &request_id,
                            json!({"behavior": "deny",
                                   "message": "Too many permission prompts are waiting."}),
                        );
                        None
                    }
                }
                Inbound::Unsupported {
                    request_id,
                    subtype,
                } => {
                    let _ = inner.refuse(
                        &request_id,
                        &format!("Knurl does not support the control request {subtype:?}"),
                    );
                    None
                }
            };
            drop(inner);
            if let Some(event) = event
                && !emit(event)
            {
                return;
            }
        }
    };
    if let Some(inner) = inner.upgrade() {
        inner.close();
    }
    emit(Event::Closed { error });
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use std::io::BufRead;

    /// A scripted `claude` on the other end of two pipes: answers `initialize`, and on
    /// a user message streams an answer, asks to run a command, and ends the turn
    /// once the prompt is answered. Records what it received.
    fn fake_claude() -> (ClaudeClient, mpsc::Receiver<Event>, Arc<Mutex<Vec<Value>>>) {
        let (client_read, mut claude_write) = std::io::pipe().unwrap();
        let (claude_read, client_write) = std::io::pipe().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut send = |m: Value| {
                Framing::Lines
                    .write(&mut claude_write, m.to_string().as_bytes())
                    .unwrap()
            };
            for line in BufReader::new(claude_read).lines() {
                let msg: Value = serde_json::from_str(&line.unwrap()).unwrap();
                log.lock().unwrap().push(msg.clone());
                match (msg["type"].as_str(), msg["request"]["subtype"].as_str()) {
                    (Some("control_request"), Some("initialize")) => {
                        send(json!({"type": "control_response", "response": {
                            "subtype": "success", "request_id": msg["request_id"], "response": {}}}));
                        send(
                            json!({"type": "system", "subtype": "init", "session_id": "s1",
                            "permissionMode": "default"}),
                        );
                    }
                    (Some("control_request"), Some("set_permission_mode")) => {
                        send(json!({"type": "control_response", "response": {
                            "subtype": "error", "request_id": msg["request_id"], "error": "not now"}}));
                    }
                    (Some("user"), _) => {
                        send(
                            json!({"type": "assistant", "message": {"id": "m1", "content": [
                            {"type": "text", "text": "Running"},
                            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "ls"}}]}}),
                        );
                        send(json!({"type": "control_request", "request_id": "p0",
                            "request": {"subtype": "mcp_message"}}));
                        send(
                            json!({"type": "control_request", "request_id": "p1", "request": {
                            "subtype": "can_use_tool", "tool_name": "Bash", "tool_use_id": "t1",
                            "input": {"command": "ls"},
                            "permission_suggestions": [{"type": "addRules", "destination": "localSettings",
                                "rules": [{"toolName": "Bash", "ruleContent": "ls"}], "behavior": "allow"}]}}),
                        );
                    }
                    (Some("control_response"), _) if msg["response"]["request_id"] == "p1" => {
                        send(json!({"type": "user", "message": {"content": [
                            {"type": "tool_result", "tool_use_id": "t1", "content": "a.txt"}]}}));
                        send(
                            json!({"type": "result", "subtype": "success", "is_error": false,
                            "stop_reason": "end_turn"}),
                        );
                    }
                    _ => {}
                }
            }
        });
        let (client, events) =
            ClaudeClient::start(client_read, client_write, PathBuf::from("/p")).unwrap();
        (client, events, seen)
    }

    #[test]
    fn a_turn_with_a_permission_prompt() {
        let (client, mut events, seen) = fake_claude();
        futures::executor::block_on(async {
            client.initialize().await.unwrap();
            let Event::Started { session_id, .. } = events.next().await.unwrap() else {
                panic!()
            };
            assert_eq!(session_id, "s1");
            let refused = client.set_permission_mode("plan").await.unwrap_err();
            assert!(refused.to_string().contains("not now"), "{refused}");

            client.prompt(&[Part::Text("List files".into())]).unwrap();
            let permission = loop {
                match events.next().await.unwrap() {
                    Event::Permission {
                        id,
                        options,
                        tool_call,
                    } => {
                        assert_eq!(tool_call.title.as_deref(), Some("Run ls"));
                        break (id, options);
                    }
                    Event::Update(_) => {}
                    other => panic!("{other:?}"),
                }
            };
            let (id, options) = permission;
            assert_eq!(options[1].option_id, ALLOW_FOR_SESSION);
            let mode = client
                .answer_permission(
                    &id,
                    &PermissionOutcome::Selected {
                        option_id: ALLOW_FOR_SESSION.into(),
                    },
                )
                .unwrap();
            assert_eq!(mode, None);
            // A second answer to the same prompt is not sent.
            client
                .answer_permission(&id, &PermissionOutcome::Cancelled)
                .unwrap();
            loop {
                if let Event::TurnEnded(end) = events.next().await.unwrap() {
                    assert_eq!(end.error, None);
                    break;
                }
            }
        });
        client.close();
        let seen = seen.lock().unwrap();
        let answers: Vec<_> = seen
            .iter()
            .filter(|m| m["type"] == "control_response")
            .collect();
        assert_eq!(answers.len(), 2, "{answers:?}");
        assert_eq!(answers[0]["response"]["request_id"], "p0");
        assert_eq!(answers[0]["response"]["subtype"], "error");
        let allow = &answers[1]["response"]["response"];
        assert_eq!(allow["behavior"], "allow");
        assert_eq!(allow["updatedInput"], json!({"command": "ls"}));
        assert_eq!(
            allow["updatedPermissions"][0]["destination"], "session",
            "rules stay in this session"
        );
        let user = seen.iter().find(|m| m["type"] == "user").unwrap();
        assert_eq!(user["message"]["content"][0]["text"], "List files");
    }

    #[test]
    fn a_closed_program_fails_requests_and_says_so() {
        let (client_read, claude_write) = std::io::pipe().unwrap();
        let (_claude_read, client_write) = std::io::pipe().unwrap();
        let (client, mut events) =
            ClaudeClient::start(client_read, client_write, PathBuf::from("/p")).unwrap();
        let waiting = client.initialize();
        drop(claude_write);
        futures::executor::block_on(async {
            assert!(matches!(
                events.next().await,
                Some(Event::Closed { error: None })
            ));
            assert!(matches!(waiting.await, Err(Error::Closed)));
            assert!(matches!(
                client.prompt(&[Part::Text("x".into())]),
                Err(Error::Closed)
            ));
        });
    }

    #[test]
    fn the_protocol_arguments_come_first() {
        let args = arguments("plan", None, None, &["--model".into(), "sonnet".into()]);
        assert_eq!(args[0], "-p");
        assert!(!args.iter().any(|a| a == "--resume"));
        let mode = args.iter().position(|a| a == "--permission-mode").unwrap();
        assert_eq!(args[mode + 1], "plan");
        assert_eq!(&args[args.len() - 2..], ["--model", "sonnet"]);
        assert!(
            args.windows(2)
                .any(|w| w == ["--permission-prompt-tool", "stdio"])
        );

        let id = "dce61054-b33e-43c8-aebc-4111ebac09ee";
        let args = arguments("default", Some(id), None, &[]);
        assert!(args.windows(2).any(|w| w == ["--resume", id]));
        assert!(!args.iter().any(|a| a == "--mcp-config"));

        let server = ToolServer {
            name: "knurl",
            command: r"C:\a b\agent.exe",
            args: &["mcp".into()],
        };
        let args = arguments("default", None, Some(server), &["word".into()]);
        let at = args.iter().position(|a| a == "--mcp-config").unwrap();
        let about: Value = serde_json::from_str(&args[at + 1]).unwrap();
        let about = &about["mcpServers"]["knurl"];
        assert_eq!(about["command"], server.command);
        assert_eq!(about["args"], json!(["mcp"]));
        assert_eq!(args[at + 2], "--permission-mode");
    }

    #[test]
    fn images_are_sent_as_base64() {
        let part = Part::Image {
            media_type: "image/png",
            data: Arc::from(&b"\x89PNG"[..]),
        };
        assert_eq!(
            part.block(),
            json!({"type": "image", "source": {
                "type": "base64", "media_type": "image/png", "data": "iVBORw=="}})
        );
    }

    #[test]
    fn only_a_conversation_id_is_resumed() {
        let options = StartOptions {
            mode: "default",
            extra_args: &[],
            env: &[],
            server: None,
            resume: Some("--dangerously-skip-permissions"),
        };
        let err = start(Path::new("claude-not-run"), Path::new("."), options)
            .err()
            .unwrap();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
    }
}
