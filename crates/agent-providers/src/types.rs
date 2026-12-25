//! What goes to a model and what comes back, the same for every provider.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

/// One piece of a message.
#[derive(Clone, Debug, PartialEq)]
pub enum Part {
    Text(String),
    /// A tool the model asked to run, with its arguments (a JSON object).
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    /// What running a tool gave, answering the call with the same `id`. Sent in a
    /// user message.
    ToolResult {
        id: String,
        content: String,
        is_error: bool,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self {
            role: Role::User,
            parts: vec![Part::Text(text.into())],
        }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self {
            role: Role::Assistant,
            parts: vec![Part::Text(text.into())],
        }
    }
}

/// A tool the model may call.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments (an object schema).
    pub schema: Value,
}

/// One request to a model.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatRequest {
    pub model: String,
    /// Instructions that come before the conversation; empty for none.
    pub system: String,
    pub messages: Vec<Message>,
    pub tools: Vec<ToolSpec>,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
}

/// Token counts for one request. `input_tokens` excludes tokens read from or written
/// to the provider's prompt cache, which are counted separately (they are billed
/// differently).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    /// What the provider says the request cost, in billionths of a dollar.
    pub cost: Option<u64>,
}

impl Usage {
    /// Everything the model was sent, cached or not.
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.cache_write_tokens)
    }
}

/// Why the model stopped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StopReason {
    /// It finished its answer.
    EndTurn,
    /// It wants the tool calls it sent to be run.
    ToolUse,
    /// It ran out of output tokens.
    MaxTokens,
    /// The provider stopped it (a safety filter or refusal). Final: not retried.
    ContentFilter,
    /// A reason this layer does not know, as the provider named it.
    Other(String),
}

/// What a streamed response delivers, in order. A stream that completes ends with
/// exactly one `Usage` followed by one `Done`.
#[derive(Clone, Debug, PartialEq)]
pub enum StreamEvent {
    TextDelta(String),
    /// The model's visible reasoning, for display only (never sent back).
    ThinkingDelta(String),
    /// A complete tool call, sent once its arguments have all arrived and parsed.
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    Usage(Usage),
    Done(StopReason),
}
