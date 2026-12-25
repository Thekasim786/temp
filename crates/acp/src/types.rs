//! The messages of ACP version 1, as Rust types for both sides: the editor's client
//! and our own agent's server (`knurl-agent acp`) use the same definitions, so
//! what one writes is what the other reads.
//!
//! Only what the editor uses is modelled. Everything else in a message is ignored, and
//! a variant this version does not know (an agent newer than us) decodes as `Unknown`
//! instead of failing the whole message. Large payloads the editor does not show
//! (image and audio data) are never kept: their fields are simply not declared.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The protocol version this client speaks.
pub const PROTOCOL_VERSION: u16 = 1;

// ---- Handshake -------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    pub protocol_version: u16,
    #[serde(default)]
    pub client_capabilities: ClientCapabilities,
    #[serde(default)]
    pub client_info: Implementation,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ClientCapabilities {
    pub fs: FileSystemCapability,
    pub terminal: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct FileSystemCapability {
    pub read_text_file: bool,
    pub write_text_file: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Implementation {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default)]
    pub version: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResponse {
    pub protocol_version: u16,
    #[serde(default)]
    pub agent_capabilities: AgentCapabilities,
    #[serde(default)]
    pub auth_methods: Vec<AuthMethod>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_info: Option<Implementation>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCapabilities {
    #[serde(default)]
    pub load_session: bool,
    #[serde(default)]
    pub prompt_capabilities: PromptCapabilities,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptCapabilities {
    #[serde(default)]
    pub image: bool,
    #[serde(default)]
    pub audio: bool,
    #[serde(default)]
    pub embedded_context: bool,
}

/// A way to sign in that the agent offers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthMethod {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthenticateParams {
    pub method_id: String,
}

// ---- Sessions --------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionParams {
    /// Absolute.
    pub cwd: PathBuf,
    /// MCP servers for the agent to connect to (see [`stdio_server`]).
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
}

/// An MCP server the agent starts itself and speaks to over its standard input and
/// output, which every agent supports. `command` has to be absolute.
pub fn stdio_server(name: &str, command: &str, args: &[String]) -> Value {
    serde_json::json!({ "name": name, "command": command, "args": args, "env": [] })
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NewSessionResponse {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<SessionModeState>,
}

/// `session/load`: an earlier session again, for agents whose handshake says
/// `loadSession`. The agent replays the conversation as `session/update` notifications
/// before it answers.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadSessionParams {
    pub session_id: String,
    /// Absolute.
    pub cwd: PathBuf,
    #[serde(default)]
    pub mcp_servers: Vec<Value>,
}

/// The answer to `session/load`. Agents may answer `null`, which is the same as nothing.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadSessionResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modes: Option<SessionModeState>,
}

/// Longest session id kept to load a session later.
pub const MAX_SESSION_ID: usize = 256;

/// Whether `id` is fit to be kept and sent back to load its session later: 1 to
/// [`MAX_SESSION_ID`] printable ASCII characters, no spaces. ACP says nothing of their
/// form; agents use UUIDs and the like.
pub fn is_session_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_SESSION_ID && id.bytes().all(|b| b.is_ascii_graphic())
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModeState {
    pub current_mode_id: String,
    pub available_modes: Vec<SessionMode>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionMode {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetModeParams {
    pub session_id: String,
    pub mode_id: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptParams {
    pub session_id: String,
    pub prompt: Vec<ContentBlock>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptResponse {
    pub stop_reason: StopReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    MaxTurnRequests,
    Refusal,
    Cancelled,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CancelParams {
    pub session_id: String,
}

// ---- Content ---------------------------------------------------------------------

/// A piece of a message. The editor sends text and links to files; from the agent it
/// shows text and names the rest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    #[serde(rename_all = "camelCase")]
    ResourceLink {
        name: String,
        uri: String,
    },
    Resource {
        resource: EmbeddedResource,
    },
    /// The image data is not kept.
    #[serde(rename_all = "camelCase")]
    Image {
        #[serde(default)]
        mime_type: String,
    },
    /// The audio data is not kept.
    #[serde(rename_all = "camelCase")]
    Audio {
        #[serde(default)]
        mime_type: String,
    },
    #[serde(other)]
    Unknown,
}

impl ContentBlock {
    pub fn text(text: impl Into<String>) -> Self {
        ContentBlock::Text { text: text.into() }
    }

    /// What to show for this block in a chat.
    pub fn display_text(&self) -> std::borrow::Cow<'_, str> {
        match self {
            ContentBlock::Text { text } => text.as_str().into(),
            ContentBlock::ResourceLink { name, .. } => format!("[{name}]").into(),
            ContentBlock::Resource { resource } => match &resource.text {
                Some(text) => text.as_str().into(),
                None => format!("[{}]", resource.uri).into(),
            },
            ContentBlock::Image { .. } => "[image]".into(),
            ContentBlock::Audio { .. } => "[audio]".into(),
            ContentBlock::Unknown => "".into(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EmbeddedResource {
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

// ---- Session updates -------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNotification {
    pub session_id: String,
    pub update: SessionUpdate,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "sessionUpdate", rename_all = "snake_case")]
pub enum SessionUpdate {
    UserMessageChunk {
        content: ContentBlock,
    },
    AgentMessageChunk {
        content: ContentBlock,
    },
    AgentThoughtChunk {
        content: ContentBlock,
    },
    ToolCall(ToolCall),
    ToolCallUpdate(ToolCallUpdate),
    /// The whole plan, replacing the previous one.
    Plan {
        entries: Vec<PlanEntry>,
    },
    #[serde(rename_all = "camelCase")]
    AvailableCommandsUpdate {
        available_commands: Vec<AvailableCommand>,
    },
    #[serde(rename_all = "camelCase")]
    CurrentModeUpdate {
        current_mode_id: String,
    },
    /// How full the context window is, and what the session has cost so far.
    UsageUpdate {
        used: u64,
        size: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost: Option<Cost>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cost {
    pub amount: f64,
    /// An ISO 4217 code, such as "USD".
    pub currency: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCall {
    pub tool_call_id: String,
    pub title: String,
    #[serde(default)]
    pub kind: ToolKind,
    #[serde(default)]
    pub status: ToolCallStatus,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub content: Vec<ToolCallContent>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<ToolCallLocation>,
}

/// Changed fields of a tool call; `None` leaves a field as it was.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallUpdate {
    pub tool_call_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ToolKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<ToolCallStatus>,
    /// Replaces the whole content when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Vec<ToolCallContent>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub locations: Option<Vec<ToolCallLocation>>,
}

impl ToolCall {
    /// Applies `update` (whose id is this call's).
    pub fn apply(&mut self, update: ToolCallUpdate) {
        if let Some(title) = update.title {
            self.title = title;
        }
        if let Some(kind) = update.kind {
            self.kind = kind;
        }
        if let Some(status) = update.status {
            self.status = status;
        }
        if let Some(content) = update.content {
            self.content = content;
        }
        if let Some(locations) = update.locations {
            self.locations = locations;
        }
    }

    /// A call first seen as an update (agents may skip the `tool_call` message).
    pub fn from_update(update: ToolCallUpdate) -> Self {
        let mut call = ToolCall {
            tool_call_id: update.tool_call_id.clone(),
            title: String::new(),
            kind: ToolKind::Other,
            status: ToolCallStatus::Pending,
            content: Vec::new(),
            locations: Vec::new(),
        };
        call.apply(update);
        call
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolKind {
    Read,
    Edit,
    Delete,
    Move,
    Search,
    Execute,
    Think,
    Fetch,
    SwitchMode,
    #[default]
    #[serde(other)]
    Other,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    #[default]
    Pending,
    InProgress,
    Completed,
    Failed,
    /// A status from a newer protocol; shown like `Pending`.
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolCallContent {
    Content {
        content: ContentBlock,
    },
    /// A change to a file: `old_text` is `None` for a new file.
    #[serde(rename_all = "camelCase")]
    Diff {
        path: PathBuf,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        old_text: Option<String>,
        new_text: String,
    },
    #[serde(rename_all = "camelCase")]
    Terminal {
        terminal_id: String,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallLocation {
    pub path: PathBuf,
    /// 1-based.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlanEntry {
    pub content: String,
    #[serde(default)]
    pub priority: PlanPriority,
    #[serde(default)]
    pub status: PlanStatus,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanPriority {
    High,
    Low,
    /// Also any priority from a newer protocol.
    #[default]
    #[serde(other)]
    Medium,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanStatus {
    InProgress,
    Completed,
    /// Also any status from a newer protocol.
    #[default]
    #[serde(other)]
    Pending,
}

/// A slash command the agent offers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AvailableCommand {
    pub name: String,
    #[serde(default)]
    pub description: String,
}

// ---- Requests from the agent -----------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RequestPermissionParams {
    pub session_id: String,
    pub tool_call: ToolCallUpdate,
    pub options: Vec<PermissionOption>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionOption {
    pub option_id: String,
    pub name: String,
    pub kind: PermissionOptionKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionOptionKind {
    AllowOnce,
    AllowAlways,
    RejectOnce,
    RejectAlways,
    #[serde(other)]
    Unknown,
}

impl PermissionOptionKind {
    pub fn allows(self) -> bool {
        matches!(
            self,
            PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways
        )
    }
}

/// The answer to a permission request.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum PermissionOutcome {
    /// The turn was cancelled before the user answered.
    Cancelled,
    #[serde(rename_all = "camelCase")]
    Selected { option_id: String },
}

/// The result of a permission request: `{"outcome": {"outcome": ...}}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RequestPermissionResponse {
    pub outcome: PermissionOutcome,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadTextFileParams {
    pub session_id: String,
    pub path: PathBuf,
    /// 1-based first line.
    #[serde(default)]
    pub line: Option<u32>,
    /// Most lines to return.
    #[serde(default)]
    pub limit: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WriteTextFileParams {
    pub session_id: String,
    pub path: PathBuf,
    pub content: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn session_updates_decode() {
        let update: SessionNotification = serde_json::from_value(json!({
            "sessionId": "s1",
            "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hi"}}
        }))
        .unwrap();
        assert_eq!(
            update.update,
            SessionUpdate::AgentMessageChunk {
                content: ContentBlock::text("Hi")
            }
        );

        let call: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "c1",
            "title": "Edit main.rs",
            "kind": "edit",
            "status": "in_progress",
            "content": [{"type": "diff", "path": "/p/main.rs", "oldText": "a", "newText": "b"},
                        {"type": "content", "content": {"type": "text", "text": "ok"}}],
            "locations": [{"path": "/p/main.rs", "line": 3}],
            "rawInput": {"huge": "ignored"}
        }))
        .unwrap();
        let SessionUpdate::ToolCall(mut call) = call else {
            panic!("{call:?}")
        };
        assert_eq!(call.kind, ToolKind::Edit);
        assert_eq!(call.status, ToolCallStatus::InProgress);
        assert!(
            matches!(&call.content[0], ToolCallContent::Diff { old_text: Some(o), new_text, .. } if o == "a" && new_text == "b")
        );
        assert_eq!(call.locations[0].line, Some(3));

        let update: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed"
        }))
        .unwrap();
        let SessionUpdate::ToolCallUpdate(update) = update else {
            panic!()
        };
        call.apply(update);
        assert_eq!(call.status, ToolCallStatus::Completed);
        assert_eq!(call.title, "Edit main.rs", "unchanged fields stay");
    }

    #[test]
    fn the_agent_side_writes_what_the_client_reads() {
        let update = SessionUpdate::ToolCallUpdate(ToolCallUpdate {
            tool_call_id: "c1".into(),
            status: Some(ToolCallStatus::Failed),
            ..ToolCallUpdate::default()
        });
        let value = serde_json::to_value(&update).unwrap();
        assert_eq!(
            value,
            json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "failed"}),
            "fields left out are not sent as null"
        );
        assert_eq!(
            serde_json::from_value::<SessionUpdate>(value).unwrap(),
            update
        );

        let response = NewSessionResponse {
            session_id: "s1".into(),
            modes: None,
        };
        assert_eq!(
            serde_json::to_value(response).unwrap(),
            json!({"sessionId": "s1"})
        );
        let init: InitializeParams = serde_json::from_value(json!({"protocolVersion": 1})).unwrap();
        assert!(!init.client_capabilities.fs.read_text_file);
        let answer: RequestPermissionResponse =
            serde_json::from_value(json!({"outcome": {"outcome": "selected", "optionId": "ok"}}))
                .unwrap();
        assert_eq!(
            answer.outcome,
            PermissionOutcome::Selected {
                option_id: "ok".into()
            }
        );
    }

    #[test]
    fn newer_variants_do_not_break_decoding() {
        let update: SessionUpdate = serde_json::from_value(json!({
            "sessionUpdate": "usage_update_v9", "used": 1
        }))
        .unwrap();
        assert_eq!(update, SessionUpdate::Unknown);
        let call: ToolCall = serde_json::from_value(json!({
            "toolCallId": "c", "title": "t", "kind": "teleport", "status": "paused",
            "content": [{"type": "hologram"}]
        }))
        .unwrap();
        assert_eq!(call.kind, ToolKind::Other);
        assert_eq!(call.status, ToolCallStatus::Unknown);
        assert_eq!(call.content, vec![ToolCallContent::Unknown]);
        let block: ContentBlock = serde_json::from_value(
            json!({"type": "image", "mimeType": "image/png", "data": "AAAA"}),
        )
        .unwrap();
        assert_eq!(block.display_text(), "[image]");
    }

    #[test]
    fn requests_and_answers_have_the_protocol_shape() {
        let permission: RequestPermissionParams = serde_json::from_value(json!({
            "sessionId": "s1",
            "toolCall": {"toolCallId": "c1"},
            "options": [
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "never", "name": "Never", "kind": "reject_always"}
            ]
        }))
        .unwrap();
        assert!(permission.options[0].kind.allows());
        assert!(!permission.options[1].kind.allows());
        assert_eq!(
            serde_json::to_value(PermissionOutcome::Selected {
                option_id: "allow".into()
            })
            .unwrap(),
            json!({"outcome": "selected", "optionId": "allow"})
        );
        assert_eq!(
            serde_json::to_value(PermissionOutcome::Cancelled).unwrap(),
            json!({"outcome": "cancelled"})
        );
        let init = InitializeParams {
            protocol_version: PROTOCOL_VERSION,
            client_capabilities: ClientCapabilities {
                fs: FileSystemCapability {
                    read_text_file: true,
                    write_text_file: true,
                },
                terminal: false,
            },
            client_info: Implementation {
                name: "knurl".into(),
                title: None,
                version: "0.1.0".into(),
            },
        };
        assert_eq!(
            serde_json::to_value(init).unwrap(),
            json!({"protocolVersion": 1,
                   "clientCapabilities": {"fs": {"readTextFile": true, "writeTextFile": true}, "terminal": false},
                   "clientInfo": {"name": "knurl", "version": "0.1.0"}})
        );
        assert_eq!(
            serde_json::to_value(PromptParams {
                session_id: "s1".into(),
                prompt: vec![ContentBlock::text("Fix it")]
            })
            .unwrap(),
            json!({"sessionId": "s1", "prompt": [{"type": "text", "text": "Fix it"}]})
        );
        let stop: PromptResponse =
            serde_json::from_value(json!({"stopReason": "max_turn_requests"})).unwrap();
        assert_eq!(stop.stop_reason, StopReason::MaxTurnRequests);
    }
}
