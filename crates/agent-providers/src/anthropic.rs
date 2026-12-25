//! Anthropic's Messages API: the request body and the decoder for its stream.
//!
//! The system prompt and the tool list are marked for prompt caching: they are the
//! stable start of every request in a session, so later requests read them from the
//! cache at a fraction of the cost.

use serde_json::{Map, Value, json};

use crate::decode::{Decoder, MAX_TOOL_INPUT_BYTES, parse_tool_input};
use crate::error::{ErrorKind, ProviderError};
use crate::sse::SseEvent;
use crate::types::{ChatRequest, Part, Role, StopReason, StreamEvent, Usage};

pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
pub const API_VERSION: &str = "2023-06-01";
/// Content blocks accepted in one response.
const MAX_BLOCKS: usize = 256;

pub fn request_body(request: &ChatRequest) -> Value {
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("max_tokens".into(), json!(request.max_tokens));
    body.insert("stream".into(), json!(true));
    if let Some(t) = request.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if !request.system.is_empty() {
        body.insert(
            "system".into(),
            json!([{
                "type": "text",
                "text": request.system,
                "cache_control": {"type": "ephemeral"},
            }]),
        );
    }
    let messages: Vec<Value> = request
        .messages
        .iter()
        .filter_map(|m| {
            let content: Vec<Value> = m.parts.iter().filter_map(part).collect();
            (!content.is_empty()).then(|| {
                json!({
                    "role": match m.role { Role::User => "user", Role::Assistant => "assistant" },
                    "content": content,
                })
            })
        })
        .collect();
    body.insert("messages".into(), Value::Array(messages));
    if !request.tools.is_empty() {
        let mut tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "input_schema": t.schema,
                })
            })
            .collect();
        // A cache breakpoint on the last tool caches the system prompt and all tools.
        if let Some(Value::Object(last)) = tools.last_mut() {
            last.insert("cache_control".into(), json!({"type": "ephemeral"}));
        }
        body.insert("tools".into(), Value::Array(tools));
    }
    Value::Object(body)
}

fn part(part: &Part) -> Option<Value> {
    Some(match part {
        // The API refuses empty text blocks.
        Part::Text(text) if text.is_empty() => return None,
        Part::Text(text) => json!({"type": "text", "text": text}),
        Part::ToolCall { id, name, input } => {
            json!({"type": "tool_use", "id": id, "name": name, "input": input})
        }
        Part::ToolResult {
            id,
            content,
            is_error,
        } => json!({
            "type": "tool_result",
            "tool_use_id": id,
            "content": content,
            "is_error": is_error,
        }),
    })
}

enum Block {
    Text,
    Thinking,
    Tool {
        id: String,
        name: String,
        json: String,
    },
    Other,
}

#[derive(Default)]
pub struct AnthropicDecoder {
    /// Content blocks by index.
    blocks: Vec<Option<Block>>,
    usage: Usage,
    stop: Option<StopReason>,
    done: bool,
}

impl Decoder for AnthropicDecoder {
    fn event(&mut self, event: SseEvent, out: &mut Vec<StreamEvent>) -> Result<(), ProviderError> {
        if self.done {
            return Ok(());
        }
        let value: Value = serde_json::from_str(&event.data).map_err(|e| {
            ProviderError::new(
                ErrorKind::Protocol,
                format!("Unreadable event from Anthropic: {e}"),
            )
        })?;
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match kind {
            "message_start" => {
                if let Some(usage) = value.pointer("/message/usage") {
                    self.read_usage(usage);
                }
            }
            "content_block_start" => {
                let index = index(&value)?;
                let block = value.get("content_block").unwrap_or(&Value::Null);
                let block = match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let text = str_at(block, "text");
                        if !text.is_empty() {
                            out.push(StreamEvent::TextDelta(text.to_owned()));
                        }
                        Block::Text
                    }
                    Some("thinking") => Block::Thinking,
                    Some("tool_use") => Block::Tool {
                        id: str_at(block, "id").to_owned(),
                        name: str_at(block, "name").to_owned(),
                        json: String::new(),
                    },
                    _ => Block::Other,
                };
                if self.blocks.len() <= index {
                    self.blocks.resize_with(index + 1, || None);
                }
                self.blocks[index] = Some(block);
            }
            "content_block_delta" => {
                let index = index(&value)?;
                let delta = value.get("delta").unwrap_or(&Value::Null);
                match (
                    self.blocks.get_mut(index).and_then(Option::as_mut),
                    delta.get("type").and_then(Value::as_str),
                ) {
                    (Some(Block::Text), Some("text_delta")) => {
                        out.push(StreamEvent::TextDelta(str_at(delta, "text").to_owned()));
                    }
                    (Some(Block::Thinking), Some("thinking_delta")) => {
                        out.push(StreamEvent::ThinkingDelta(
                            str_at(delta, "thinking").to_owned(),
                        ));
                    }
                    (Some(Block::Tool { json, .. }), Some("input_json_delta")) => {
                        let part = str_at(delta, "partial_json");
                        if json.len() + part.len() > MAX_TOOL_INPUT_BYTES {
                            return Err(ProviderError::new(
                                ErrorKind::Protocol,
                                "A tool call's arguments were larger than 4 MB.",
                            ));
                        }
                        json.push_str(part);
                    }
                    // Signatures and block kinds this layer does not show.
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = index(&value)?;
                if let Some(Block::Tool { id, name, json }) =
                    self.blocks.get_mut(index).and_then(Option::take)
                {
                    let input = parse_tool_input(&name, &json)?;
                    out.push(StreamEvent::ToolCall { id, name, input });
                }
            }
            "message_delta" => {
                if let Some(reason) = value.pointer("/delta/stop_reason").and_then(Value::as_str) {
                    self.stop = Some(stop_reason(reason));
                }
                if let Some(usage) = value.get("usage") {
                    self.read_usage(usage);
                }
            }
            "message_stop" => {
                self.done = true;
                out.push(StreamEvent::Usage(self.usage));
                out.push(StreamEvent::Done(
                    self.stop.take().unwrap_or(StopReason::EndTurn),
                ));
            }
            "error" => return Err(stream_error(&value)),
            // "ping" and event types added later.
            _ => {}
        }
        Ok(())
    }

    fn finish(&mut self, _: &mut Vec<StreamEvent>) -> Result<(), ProviderError> {
        if self.done {
            Ok(())
        } else {
            Err(ProviderError::new(
                ErrorKind::Incomplete,
                "Anthropic's stream ended before the response was complete.",
            ))
        }
    }
}

impl AnthropicDecoder {
    /// Usage fields arrive in pieces (input at the start, output at the end); each
    /// one present replaces the count so far.
    fn read_usage(&mut self, usage: &Value) {
        let count = |key| usage.get(key).and_then(Value::as_u64);
        if let Some(n) = count("input_tokens") {
            self.usage.input_tokens = n;
        }
        if let Some(n) = count("output_tokens") {
            self.usage.output_tokens = n;
        }
        if let Some(n) = count("cache_read_input_tokens") {
            self.usage.cache_read_tokens = n;
        }
        if let Some(n) = count("cache_creation_input_tokens") {
            self.usage.cache_write_tokens = n;
        }
    }
}

fn index(value: &Value) -> Result<usize, ProviderError> {
    value
        .get("index")
        .and_then(Value::as_u64)
        .and_then(|i| usize::try_from(i).ok())
        .filter(|&i| i < MAX_BLOCKS)
        .ok_or_else(|| {
            ProviderError::new(
                ErrorKind::Protocol,
                "Anthropic sent a content block without a usable index.",
            )
        })
}

fn str_at<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "end_turn" | "stop_sequence" => StopReason::EndTurn,
        "tool_use" => StopReason::ToolUse,
        "max_tokens" => StopReason::MaxTokens,
        "refusal" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_owned()),
    }
}

/// An `error` event sent inside the stream (after a success status).
fn stream_error(value: &Value) -> ProviderError {
    let kind = match value.pointer("/error/type").and_then(Value::as_str) {
        Some("overloaded_error") => ErrorKind::Overloaded,
        Some("rate_limit_error") => ErrorKind::RateLimited,
        Some("authentication_error" | "permission_error") => ErrorKind::Auth,
        Some("invalid_request_error") => ErrorKind::BadRequest,
        _ => ErrorKind::Server,
    };
    let message = value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .unwrap_or("Anthropic reported an error.");
    ProviderError::new(kind, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode_all;
    use crate::types::{Message, ToolSpec};

    fn request() -> ChatRequest {
        ChatRequest {
            model: "claude-test".into(),
            system: "Be brief.".into(),
            messages: vec![
                Message::user("What is in src?"),
                Message {
                    role: Role::Assistant,
                    parts: vec![
                        Part::Text(String::new()),
                        Part::ToolCall {
                            id: "t1".into(),
                            name: "list_dir".into(),
                            input: json!({"path": "src"}),
                        },
                    ],
                },
                Message {
                    role: Role::User,
                    parts: vec![Part::ToolResult {
                        id: "t1".into(),
                        content: "main.rs".into(),
                        is_error: false,
                    }],
                },
            ],
            tools: vec![
                ToolSpec {
                    name: "list_dir".into(),
                    description: "Lists a folder.".into(),
                    schema: json!({"type": "object"}),
                },
                ToolSpec {
                    name: "read_file".into(),
                    description: "Reads a file.".into(),
                    schema: json!({"type": "object"}),
                },
            ],
            max_tokens: 1024,
            temperature: None,
        }
    }

    #[test]
    fn the_request_marks_the_stable_prefix_for_caching() {
        let body = request_body(&request());
        assert_eq!(body["stream"], json!(true));
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert!(body["tools"][0].get("cache_control").is_none());
        assert_eq!(body["tools"][1]["cache_control"]["type"], "ephemeral");
        assert!(body.get("temperature").is_none());
        // The empty text part is left out; the tool call and result keep their id.
        assert_eq!(body["messages"][1]["content"].as_array().unwrap().len(), 1);
        assert_eq!(body["messages"][1]["content"][0]["type"], "tool_use");
        assert_eq!(body["messages"][2]["content"][0]["tool_use_id"], "t1");
    }

    #[test]
    fn a_stream_with_text_and_a_tool_call_is_decoded() {
        let stream = [
            r#"{"type":"message_start","message":{"usage":{"input_tokens":120,"cache_read_input_tokens":900,"cache_creation_input_tokens":0,"output_tokens":1}}}"#,
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Look first."}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"abc"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"ping"}"#,
            r#"{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Let me "}}"#,
            r#"{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"look."}}"#,
            r#"{"type":"content_block_stop","index":1}"#,
            r#"{"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_1","name":"list_dir","input":{}}}"#,
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"pa"}}"#,
            r#"{"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"th\": \"src\"}"}}"#,
            r#"{"type":"content_block_stop","index":2}"#,
            r#"{"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42}}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let events = decode_all(&mut AnthropicDecoder::default(), &stream).unwrap();
        assert_eq!(
            events,
            vec![
                StreamEvent::ThinkingDelta("Look first.".into()),
                StreamEvent::TextDelta("Let me ".into()),
                StreamEvent::TextDelta("look.".into()),
                StreamEvent::ToolCall {
                    id: "toolu_1".into(),
                    name: "list_dir".into(),
                    input: json!({"path": "src"}),
                },
                StreamEvent::Usage(Usage {
                    input_tokens: 120,
                    output_tokens: 42,
                    cache_read_tokens: 900,
                    cache_write_tokens: 0,
                    ..Usage::default()
                }),
                StreamEvent::Done(StopReason::ToolUse),
            ]
        );
    }

    #[test]
    fn a_tool_call_without_arguments_gets_an_empty_object() {
        let stream = [
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"status","input":{}}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
            r#"{"type":"message_stop"}"#,
        ];
        let events = decode_all(&mut AnthropicDecoder::default(), &stream).unwrap();
        assert_eq!(
            events[0],
            StreamEvent::ToolCall {
                id: "t".into(),
                name: "status".into(),
                input: json!({}),
            }
        );
    }

    #[test]
    fn errors_and_cut_off_streams_are_reported() {
        let overloaded =
            [r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#];
        let err = decode_all(&mut AnthropicDecoder::default(), &overloaded).unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::Overloaded, "Overloaded")
        );

        let cut = [
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"text","text":"Hi"}}"#,
        ];
        let err = decode_all(&mut AnthropicDecoder::default(), &cut).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Incomplete);

        let bad_json = [
            r#"{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"x"}}"#,
            r#"{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{oops"}}"#,
            r#"{"type":"content_block_stop","index":0}"#,
        ];
        let err = decode_all(&mut AnthropicDecoder::default(), &bad_json).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Protocol);
    }
}
