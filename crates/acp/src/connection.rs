//! A connection to an agent: starting its process, the handshake, the editor's
//! requests, and the agent's messages decoded for the UI.
//!
//! The agent is a separate program, and everything it sends is untrusted. Its requests
//! are decoded here; one with missing or malformed fields, or for a method the editor
//! did not offer (terminals), is answered with an error at once, so the UI only sees
//! requests it can act on.

use std::path::Path;

use futures::channel::mpsc;
use jsonrpc::process::{self, ServerProcess};
use jsonrpc::{Client, Error, Framing, Incoming, Options, Request, ResponseError};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::types::*;

/// How ACP uses JSON-RPC: one message per line. Version 1 has no way to cancel one
/// request (a whole turn is cancelled with `session/cancel`).
pub const OPTIONS: Options = Options {
    framing: Framing::Lines,
    cancel_method: None,
    answer: jsonrpc::client::answer_none,
    thread_name: "acp",
};

/// The "authentication required" error an agent answers `session/new` with.
pub const AUTH_REQUIRED: i64 = -32000;
/// The "resource not found" error (a missing file).
pub const RESOURCE_NOT_FOUND: i64 = -32002;

/// A running agent, before or after the handshake.
pub struct Connection {
    pub client: AgentClient,
    pub process: ServerProcess,
    pub incoming: mpsc::Receiver<Incoming>,
}

/// Starts `program` with `args` and `env` in `cwd` (the project folder).
pub fn start(
    program: &Path,
    args: &[String],
    env: &[(String, String)],
    cwd: &Path,
) -> std::io::Result<Connection> {
    let spawned = process::spawn_with_env(program, args, cwd, env)?;
    let (client, incoming) = Client::start(spawned.stdout, spawned.stdin, OPTIONS)?;
    Ok(Connection {
        client: AgentClient(client),
        process: spawned.process,
        incoming,
    })
}

/// The editor's side of the conversation with an agent. Cheap to clone.
#[derive(Clone)]
pub struct AgentClient(pub Client);

impl AgentClient {
    fn request<P: Serialize, T>(&self, method: &str, params: P) -> Request<T> {
        self.0
            .request_raw(method, serde_json::to_value(params).unwrap_or(Value::Null))
    }

    /// The handshake. Fails if the agent speaks another protocol version.
    pub async fn initialize(&self, client_version: &str) -> Result<InitializeResponse, String> {
        let params = InitializeParams {
            protocol_version: PROTOCOL_VERSION,
            client_capabilities: ClientCapabilities {
                // Files are read through the editor (unsaved changes included) and
                // written through it (checked against the project folder).
                fs: FileSystemCapability {
                    read_text_file: true,
                    write_text_file: true,
                },
                // Agents run their own commands, behind their own permission prompts.
                terminal: false,
            },
            client_info: Implementation {
                name: "knurl".into(),
                title: Some("Knurl".into()),
                version: client_version.into(),
            },
        };
        let response: InitializeResponse = self
            .request("initialize", params)
            .await
            .map_err(|e| format!("The agent did not start: {e}"))?;
        if response.protocol_version != PROTOCOL_VERSION {
            return Err(format!(
                "The agent speaks ACP version {}; Knurl speaks version {PROTOCOL_VERSION}.",
                response.protocol_version
            ));
        }
        Ok(response)
    }

    pub fn authenticate(&self, method_id: &str) -> Request<Value> {
        self.request(
            "authenticate",
            AuthenticateParams {
                method_id: method_id.into(),
            },
        )
    }

    /// A new session in `cwd` (absolute), with these MCP servers.
    pub fn new_session(&self, cwd: &Path, servers: Vec<Value>) -> Request<NewSessionResponse> {
        self.request(
            "session/new",
            NewSessionParams {
                cwd: cwd.to_path_buf(),
                mcp_servers: servers,
            },
        )
    }

    /// Loads session `session_id` in `cwd` (absolute) again, with these MCP servers: only
    /// for an agent whose handshake said `loadSession`. Its conversation arrives first,
    /// as `session/update` notifications for that session; then the answer. An answer the
    /// editor can't read is taken as one without modes: the session was loaded.
    pub fn load_session(
        &self,
        session_id: &str,
        cwd: &Path,
        servers: Vec<Value>,
    ) -> impl Future<Output = Result<LoadSessionResponse, Error>> + use<> {
        let request: Request<Value> = self.request(
            "session/load",
            LoadSessionParams {
                session_id: session_id.into(),
                cwd: cwd.to_path_buf(),
                mcp_servers: servers,
            },
        );
        async move {
            let answer = request.await?;
            Ok(serde_json::from_value(answer).unwrap_or_default())
        }
    }

    /// Sends the user's message; resolves when the agent's turn ends.
    pub fn prompt(&self, session_id: &str, prompt: Vec<ContentBlock>) -> Request<PromptResponse> {
        self.request(
            "session/prompt",
            PromptParams {
                session_id: session_id.into(),
                prompt,
            },
        )
    }

    /// Asks the agent to stop the running turn. Pending permission requests must then
    /// be answered with [`PermissionOutcome::Cancelled`].
    pub fn cancel(&self, session_id: &str) -> Result<(), Error> {
        let params = serde_json::to_value(CancelParams {
            session_id: session_id.into(),
        })
        .unwrap_or(Value::Null);
        self.0.notify_raw("session/cancel", params)
    }

    pub fn set_mode(&self, session_id: &str, mode_id: &str) -> Request<Value> {
        self.request(
            "session/set_mode",
            SetModeParams {
                session_id: session_id.into(),
                mode_id: mode_id.into(),
            },
        )
    }

    pub fn answer_permission(&self, id: Value, outcome: PermissionOutcome) -> Result<(), Error> {
        self.0.respond(id, Ok(json!({ "outcome": outcome })))
    }

    pub fn answer_read(
        &self,
        id: Value,
        reply: Result<String, ResponseError>,
    ) -> Result<(), Error> {
        self.0
            .respond(id, reply.map(|content| json!({ "content": content })))
    }

    pub fn answer_write(&self, id: Value, reply: Result<(), ResponseError>) -> Result<(), Error> {
        self.0.respond(id, reply.map(|()| json!({})))
    }

    pub fn close(&self) {
        self.0.close();
    }
}

/// A message from the agent that the UI acts on.
#[derive(Debug)]
pub enum AgentMessage {
    Update(SessionNotification),
    RequestPermission {
        id: Value,
        params: RequestPermissionParams,
    },
    ReadTextFile {
        id: Value,
        params: ReadTextFileParams,
    },
    WriteTextFile {
        id: Value,
        params: WriteTextFileParams,
    },
    /// The agent exited or its connection broke.
    Closed {
        error: Option<String>,
    },
}

/// Decodes one incoming message. Requests the UI cannot act on are answered here and
/// `None` is returned; so are notifications the editor does not use.
pub fn decode(incoming: Incoming, client: &AgentClient) -> Option<AgentMessage> {
    match incoming {
        Incoming::Notification { method, params } => match method.as_str() {
            // A malformed update is dropped: one bad message must not end the session.
            "session/update" => serde_json::from_value(params)
                .ok()
                .map(AgentMessage::Update),
            _ => None,
        },
        Incoming::Request { id, method, params } => {
            let message = match method.as_str() {
                "session/request_permission" => {
                    parse(params).map(|params| AgentMessage::RequestPermission {
                        id: id.clone(),
                        params,
                    })
                }
                "fs/read_text_file" => parse(params).map(|params| AgentMessage::ReadTextFile {
                    id: id.clone(),
                    params,
                }),
                "fs/write_text_file" => parse(params).map(|params| AgentMessage::WriteTextFile {
                    id: id.clone(),
                    params,
                }),
                _ => Err(ResponseError::new(
                    ResponseError::METHOD_NOT_FOUND,
                    format!("Knurl does not offer {method}"),
                )),
            };
            match message {
                Ok(message) => Some(message),
                Err(error) => {
                    let _ = client.0.respond(id, Err(error));
                    None
                }
            }
        }
        Incoming::Closed { error } => Some(AgentMessage::Closed { error }),
    }
}

fn parse<T: DeserializeOwned>(params: Value) -> Result<T, ResponseError> {
    serde_json::from_value(params)
        .map_err(|e| ResponseError::new(-32602, format!("invalid params: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use std::io::BufReader;
    use std::sync::{Arc, Mutex};

    /// A scripted agent on the other end of two pipes: answers `initialize` with
    /// `version`, and on `session/prompt` sends an update, a permission request, an
    /// unsupported request and a malformed one, then ends the turn once the
    /// permission is answered.
    fn fake_agent(
        version: u16,
    ) -> (
        AgentClient,
        mpsc::Receiver<Incoming>,
        Arc<Mutex<Vec<Value>>>,
    ) {
        let (client_read, mut agent_write) = std::io::pipe().unwrap();
        let (agent_read, client_write) = std::io::pipe().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(agent_read);
            let mut send = |m: Value| {
                Framing::Lines
                    .write(&mut agent_write, m.to_string().as_bytes())
                    .unwrap()
            };
            let mut prompt_id = Value::Null;
            while let Ok(Some(body)) = Framing::Lines.read(&mut reader) {
                let msg: Value = serde_json::from_slice(&body).unwrap();
                log.lock().unwrap().push(msg.clone());
                match msg["method"].as_str() {
                    Some("initialize") => send(json!({"jsonrpc": "2.0", "id": msg["id"],
                        "result": {"protocolVersion": version, "agentCapabilities": {"loadSession": true},
                                   "authMethods": [{"id": "login", "name": "Log in"}]}})),
                    Some("session/new") => send(json!({"jsonrpc": "2.0", "id": msg["id"],
                        "result": {"sessionId": "s1"}})),
                    // The conversation of s1 again, then a `null` answer; others are unknown.
                    Some("session/load") if msg["params"]["sessionId"] == "s1" => {
                        for (kind, text) in [
                            ("user_message_chunk", "Do it"),
                            ("agent_message_chunk", "Done"),
                        ] {
                            send(
                                json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1",
                                "update": {"sessionUpdate": kind, "content": {"type": "text", "text": text}}}}),
                            );
                        }
                        send(json!({"jsonrpc": "2.0", "id": msg["id"], "result": null}));
                    }
                    Some("session/load") => send(json!({"jsonrpc": "2.0", "id": msg["id"],
                        "error": {"code": RESOURCE_NOT_FOUND, "message": "no such session"}})),
                    Some("session/prompt") => {
                        prompt_id = msg["id"].clone();
                        send(
                            json!({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "s1",
                            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Working"}}}}),
                        );
                        send(
                            json!({"jsonrpc": "2.0", "method": "session/update", "params": {"garbage": true}}),
                        );
                        send(
                            json!({"jsonrpc": "2.0", "id": 100, "method": "terminal/create", "params": {}}),
                        );
                        send(
                            json!({"jsonrpc": "2.0", "id": 101, "method": "fs/read_text_file", "params": {"path": 5}}),
                        );
                        send(
                            json!({"jsonrpc": "2.0", "id": 102, "method": "session/request_permission", "params": {
                            "sessionId": "s1", "toolCall": {"toolCallId": "c1", "title": "Run tests"},
                            "options": [{"optionId": "ok", "name": "Allow", "kind": "allow_once"}]}}),
                        );
                    }
                    None if msg["id"] == 102 => send(json!({"jsonrpc": "2.0", "id": prompt_id,
                        "result": {"stopReason": "end_turn"}})),
                    _ => {}
                }
            }
        });
        let (client, incoming) = Client::start(client_read, client_write, OPTIONS).unwrap();
        (AgentClient(client), incoming, seen)
    }

    #[test]
    fn a_turn_with_a_permission_request() {
        let (client, mut incoming, seen) = fake_agent(1);
        futures::executor::block_on(async {
            let init = client.initialize("0.1.0").await.unwrap();
            assert!(init.agent_capabilities.load_session);
            assert_eq!(init.auth_methods[0].id, "login");
            let session = client
                .new_session(Path::new("/project"), Vec::new())
                .await
                .unwrap();
            assert_eq!(session.session_id, "s1");

            let turn = client.prompt("s1", vec![ContentBlock::text("Go")]);
            let mut messages = Vec::new();
            while messages.len() < 2 {
                if let Some(m) = decode(incoming.next().await.unwrap(), &client) {
                    messages.push(m);
                }
            }
            assert!(matches!(&messages[0], AgentMessage::Update(n)
                if n.update == SessionUpdate::AgentMessageChunk { content: ContentBlock::text("Working") }));
            let AgentMessage::RequestPermission { id, params } = messages.remove(1) else {
                panic!("{messages:?}")
            };
            assert_eq!(params.tool_call.title.as_deref(), Some("Run tests"));
            client
                .answer_permission(
                    id,
                    PermissionOutcome::Selected {
                        option_id: "ok".into(),
                    },
                )
                .unwrap();
            assert_eq!(turn.await.unwrap().stop_reason, StopReason::EndTurn);
        });
        let seen = seen.lock().unwrap();
        let answer = |id: i64| {
            seen.iter()
                .find(|m| m["id"] == id && m.get("method").is_none())
                .cloned()
        };
        assert_eq!(
            answer(100).unwrap()["error"]["code"],
            ResponseError::METHOD_NOT_FOUND
        );
        assert_eq!(answer(101).unwrap()["error"]["code"], -32602);
        assert_eq!(
            answer(102).unwrap()["result"],
            json!({"outcome": {"outcome": "selected", "optionId": "ok"}})
        );
        assert_eq!(seen[0]["params"]["clientCapabilities"]["terminal"], false);
    }

    #[test]
    fn an_earlier_session_is_loaded_with_its_conversation() {
        let (client, mut incoming, seen) = fake_agent(1);
        futures::executor::block_on(async {
            client.initialize("0.1.0").await.unwrap();
            let servers = vec![stdio_server("tools", "/bin/tools", &[])];
            let loaded = client
                .load_session("s1", Path::new("/project/copy"), servers)
                .await
                .unwrap();
            // `null` is an answer without modes.
            assert!(loaded.modes.is_none());
            // What was said came before the answer, for the session loaded.
            let mut said = Vec::new();
            while said.len() < 2 {
                if let Some(AgentMessage::Update(n)) =
                    decode(incoming.next().await.unwrap(), &client)
                {
                    assert_eq!(n.session_id, "s1");
                    said.push(n.update);
                }
            }
            assert_eq!(
                said,
                [
                    SessionUpdate::UserMessageChunk {
                        content: ContentBlock::text("Do it")
                    },
                    SessionUpdate::AgentMessageChunk {
                        content: ContentBlock::text("Done")
                    }
                ]
            );
            let gone = client
                .load_session("s9", Path::new("/project/copy"), Vec::new())
                .await
                .unwrap_err();
            assert!(
                matches!(&gone, Error::Server(e) if e.code == RESOURCE_NOT_FOUND),
                "{gone:?}"
            );
        });
        let seen = seen.lock().unwrap();
        let load = seen.iter().find(|m| m["method"] == "session/load").unwrap();
        assert_eq!(
            load["params"],
            json!({"sessionId": "s1", "cwd": "/project/copy",
                   "mcpServers": [{"name": "tools", "command": "/bin/tools", "args": [], "env": []}]})
        );
    }

    #[test]
    fn only_a_plain_session_id_is_kept() {
        assert!(is_session_id("s1"));
        assert!(is_session_id("0a1b2c3d-0000-4000-8000-000000000000"));
        assert!(is_session_id(&"a".repeat(MAX_SESSION_ID)));
        for bad in ["", "a b", "a\nb", "é", "a\u{202e}b"] {
            assert!(!is_session_id(bad), "{bad:?}");
        }
        assert!(!is_session_id(&"a".repeat(MAX_SESSION_ID + 1)));
    }

    #[test]
    fn another_protocol_version_is_refused() {
        let (client, _incoming, _) = fake_agent(2);
        let error = futures::executor::block_on(client.initialize("0.1.0")).unwrap_err();
        assert!(error.contains("version 2"), "{error}");
    }
}
