//! The OpenAI-compatible Chat Completions API: one adapter for OpenRouter,
//! DeepSeek, Ollama, LM Studio, vLLM, llama.cpp's server, company gateways and any
//! other endpoint that speaks it.
//!
//! Servers differ in small ways, which the decoder accepts: tool-call ids may be
//! missing, reasoning arrives as `reasoning_content` (DeepSeek) or `reasoning`
//! (OpenRouter), usage may come in its own final chunk or not at all, and some
//! servers end without `[DONE]` after the finish reason.

use serde_json::{Map, Value, json};

use crate::decode::{Decoder, MAX_TOOL_CALLS, MAX_TOOL_INPUT_BYTES, parse_tool_input};
use crate::error::{ErrorKind, ProviderError, kind_for_status};
use crate::sse::SseEvent;
use crate::types::{ChatRequest, Part, Role, StopReason, StreamEvent, Usage};

pub fn request_body(request: &ChatRequest) -> Value {
    let mut messages = Vec::with_capacity(request.messages.len() + 1);
    if !request.system.is_empty() {
        messages.push(json!({"role": "system", "content": request.system}));
    }
    for message in &request.messages {
        let text: String = message
            .parts
            .iter()
            .filter_map(|p| match p {
                Part::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n\n");
        match message.role {
            Role::User => {
                // Tool results are messages of their own, right after the assistant
                // message that called the tools; any text follows them.
                for p in &message.parts {
                    if let Part::ToolResult {
                        id,
                        content,
                        is_error,
                    } = p
                    {
                        let content = if *is_error {
                            format!("Error: {content}")
                        } else {
                            content.clone()
                        };
                        messages
                            .push(json!({"role": "tool", "tool_call_id": id, "content": content}));
                    }
                }
                if !text.is_empty() {
                    messages.push(json!({"role": "user", "content": text}));
                }
            }
            Role::Assistant => {
                let calls: Vec<Value> = message
                    .parts
                    .iter()
                    .filter_map(|p| match p {
                        Part::ToolCall { id, name, input } => Some(json!({
                            "id": id,
                            "type": "function",
                            "function": {"name": name, "arguments": input.to_string()},
                        })),
                        _ => None,
                    })
                    .collect();
                let mut m = Map::new();
                m.insert("role".into(), json!("assistant"));
                m.insert(
                    "content".into(),
                    if text.is_empty() {
                        Value::Null
                    } else {
                        json!(text)
                    },
                );
                if !calls.is_empty() {
                    m.insert("tool_calls".into(), Value::Array(calls));
                } else if text.is_empty() {
                    continue; // nothing to send
                }
                messages.push(Value::Object(m));
            }
        }
    }
    let mut body = Map::new();
    body.insert("model".into(), json!(request.model));
    body.insert("messages".into(), Value::Array(messages));
    body.insert("max_tokens".into(), json!(request.max_tokens));
    body.insert("stream".into(), json!(true));
    body.insert("stream_options".into(), json!({"include_usage": true}));
    if let Some(t) = request.temperature {
        body.insert("temperature".into(), json!(t));
    }
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "function": {
                        "name": t.name,
                        "description": t.description,
                        "parameters": t.schema,
                    },
                })
            })
            .collect();
        body.insert("tools".into(), Value::Array(tools));
    }
    Value::Object(body)
}

/// A tool call being streamed: its pieces arrive by index.
#[derive(Default)]
struct PendingCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
pub struct OpenAiCompatDecoder {
    calls: Vec<PendingCall>,
    usage: Option<Usage>,
    stop: Option<StopReason>,
    done: bool,
}

impl Decoder for OpenAiCompatDecoder {
    fn event(&mut self, event: SseEvent, out: &mut Vec<StreamEvent>) -> Result<(), ProviderError> {
        if self.done {
            return Ok(());
        }
        let data = event.data.trim();
        if data == "[DONE]" {
            return self.complete(out);
        }
        let value: Value = serde_json::from_str(data).map_err(|e| {
            ProviderError::new(
                ErrorKind::Protocol,
                format!("Unreadable event from the provider: {e}"),
            )
        })?;
        if let Some(error) = value.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| error.as_str())
                .unwrap_or("The provider reported an error.");
            // `code` is an HTTP status on most servers, a word on some.
            let status = error
                .get("code")
                .and_then(Value::as_u64)
                .and_then(|c| u16::try_from(c).ok())
                .unwrap_or(500);
            return Err(ProviderError::new(
                kind_for_status(status, message),
                message,
            ));
        }
        if let Some(usage) = value.get("usage").filter(|u| u.is_object()) {
            self.usage = Some(read_usage(usage));
        }
        let Some(choice) = value.pointer("/choices/0") else {
            return Ok(());
        };
        if let Some(delta) = choice.get("delta") {
            if let Some(text) = delta.get("content").and_then(Value::as_str)
                && !text.is_empty()
            {
                out.push(StreamEvent::TextDelta(text.to_owned()));
            }
            let reasoning = delta
                .get("reasoning_content")
                .or_else(|| delta.get("reasoning"))
                .and_then(Value::as_str);
            if let Some(text) = reasoning
                && !text.is_empty()
            {
                out.push(StreamEvent::ThinkingDelta(text.to_owned()));
            }
            if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    self.call_delta(call)?;
                }
            }
        }
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.stop = Some(stop_reason(reason));
            // Tool calls are complete once the choice finishes.
            for (index, call) in std::mem::take(&mut self.calls).into_iter().enumerate() {
                if call.name.is_empty() {
                    continue; // an index the server skipped
                }
                let input = parse_tool_input(&call.name, &call.arguments)?;
                let id = if call.id.is_empty() {
                    format!("call_{index}")
                } else {
                    call.id
                };
                out.push(StreamEvent::ToolCall {
                    id,
                    name: call.name,
                    input,
                });
            }
        }
        Ok(())
    }

    fn finish(&mut self, out: &mut Vec<StreamEvent>) -> Result<(), ProviderError> {
        if self.done {
            return Ok(());
        }
        // Some servers end after the finish reason without `[DONE]`.
        if self.stop.is_some() {
            return self.complete(out);
        }
        Err(ProviderError::new(
            ErrorKind::Incomplete,
            "The provider's stream ended before the response was complete.",
        ))
    }
}

impl OpenAiCompatDecoder {
    fn call_delta(&mut self, call: &Value) -> Result<(), ProviderError> {
        let index = call
            .get("index")
            .and_then(Value::as_u64)
            .and_then(|i| usize::try_from(i).ok())
            .unwrap_or(0);
        if index >= MAX_TOOL_CALLS {
            return Err(ProviderError::new(
                ErrorKind::Protocol,
                format!("The provider sent more than {MAX_TOOL_CALLS} tool calls."),
            ));
        }
        if self.calls.len() <= index {
            self.calls.resize_with(index + 1, PendingCall::default);
        }
        let pending = &mut self.calls[index];
        if let Some(id) = call.get("id").and_then(Value::as_str) {
            pending.id = id.to_owned();
        }
        if let Some(function) = call.get("function") {
            if let Some(name) = function.get("name").and_then(Value::as_str) {
                pending.name.push_str(name);
            }
            if let Some(args) = function.get("arguments").and_then(Value::as_str) {
                if pending.arguments.len() + args.len() > MAX_TOOL_INPUT_BYTES {
                    return Err(ProviderError::new(
                        ErrorKind::Protocol,
                        "A tool call's arguments were larger than 4 MB.",
                    ));
                }
                pending.arguments.push_str(args);
            }
        }
        Ok(())
    }

    fn complete(&mut self, out: &mut Vec<StreamEvent>) -> Result<(), ProviderError> {
        let Some(stop) = self.stop.take() else {
            return Err(ProviderError::new(
                ErrorKind::Incomplete,
                "The provider ended the stream without saying why it stopped.",
            ));
        };
        self.done = true;
        out.push(StreamEvent::Usage(self.usage.unwrap_or_default()));
        out.push(StreamEvent::Done(stop));
        Ok(())
    }
}

fn read_usage(usage: &Value) -> Usage {
    let count = |path: &str| usage.pointer(path).and_then(Value::as_u64).unwrap_or(0);
    let prompt = count("/prompt_tokens");
    // OpenAI and OpenRouter report cached tokens here; DeepSeek as cache hits.
    let cached =
        count("/prompt_tokens_details/cached_tokens").max(count("/prompt_cache_hit_tokens"));
    Usage {
        input_tokens: prompt.saturating_sub(cached),
        output_tokens: count("/completion_tokens"),
        cache_read_tokens: cached,
        cache_write_tokens: 0,
        // OpenRouter says what each request cost, in dollars.
        cost: usage
            .get("cost")
            .and_then(Value::as_f64)
            .filter(|dollars| (0.0..1e9).contains(dollars))
            .map(|dollars| (dollars * 1e9).round() as u64),
    }
}

fn stop_reason(reason: &str) -> StopReason {
    match reason {
        "stop" => StopReason::EndTurn,
        "tool_calls" | "function_call" => StopReason::ToolUse,
        "length" => StopReason::MaxTokens,
        "content_filter" => StopReason::ContentFilter,
        other => StopReason::Other(other.to_owned()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decode::decode_all;
    use crate::types::{Message, ToolSpec};

    #[test]
    fn the_request_puts_tool_results_in_their_own_messages() {
        let request = ChatRequest {
            model: "deepseek-chat".into(),
            system: "Be brief.".into(),
            messages: vec![
                Message::user("What is in src?"),
                Message {
                    role: Role::Assistant,
                    parts: vec![Part::ToolCall {
                        id: "c1".into(),
                        name: "list_dir".into(),
                        input: json!({"path": "src"}),
                    }],
                },
                Message {
                    role: Role::User,
                    parts: vec![
                        Part::ToolResult {
                            id: "c1".into(),
                            content: "no such folder".into(),
                            is_error: true,
                        },
                        Part::Text("Try again.".into()),
                    ],
                },
            ],
            tools: vec![ToolSpec {
                name: "list_dir".into(),
                description: "Lists a folder.".into(),
                schema: json!({"type": "object"}),
            }],
            max_tokens: 512,
            temperature: Some(0.2),
        };
        let body = request_body(&request);
        let messages = body["messages"].as_array().unwrap();
        let roles: Vec<&str> = messages
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, ["system", "user", "assistant", "tool", "user"]);
        assert_eq!(messages[2]["content"], Value::Null);
        assert_eq!(
            messages[2]["tool_calls"][0]["function"]["arguments"],
            r#"{"path":"src"}"#
        );
        assert_eq!(messages[3]["tool_call_id"], "c1");
        assert_eq!(messages[3]["content"], "Error: no such folder");
        assert_eq!(body["tools"][0]["function"]["name"], "list_dir");
        assert_eq!(body["stream_options"]["include_usage"], true);
        assert!((body["temperature"].as_f64().unwrap() - 0.2).abs() < 1e-6);
    }

    #[test]
    fn tool_calls_split_across_chunks_are_put_together() {
        let stream = [
            r#"{"choices":[{"index":0,"delta":{"role":"assistant","reasoning_content":"Check src."}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"Looking"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"list_dir","arguments":""}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"function":{"name":"read_file","arguments":"{\"path\":\"a\"}"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"src\"}"}}]}}]}"#,
            r#"{"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":1000,"completion_tokens":30,"prompt_tokens_details":{"cached_tokens":800}}}"#,
            "[DONE]",
        ];
        let events = decode_all(&mut OpenAiCompatDecoder::default(), &stream).unwrap();
        assert_eq!(
            events,
            vec![
                StreamEvent::ThinkingDelta("Check src.".into()),
                StreamEvent::TextDelta("Looking".into()),
                StreamEvent::ToolCall {
                    id: "call_a".into(),
                    name: "list_dir".into(),
                    input: json!({"path": "src"}),
                },
                StreamEvent::ToolCall {
                    id: "call_1".into(),
                    name: "read_file".into(),
                    input: json!({"path": "a"}),
                },
                StreamEvent::Usage(Usage {
                    input_tokens: 200,
                    output_tokens: 30,
                    cache_read_tokens: 800,
                    cache_write_tokens: 0,
                    ..Usage::default()
                }),
                StreamEvent::Done(StopReason::ToolUse),
            ]
        );
    }

    #[test]
    fn a_stream_without_done_or_usage_still_completes_after_the_finish_reason() {
        let stream = [
            r#"{"choices":[{"delta":{"content":"Hi"}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        ];
        let events = decode_all(&mut OpenAiCompatDecoder::default(), &stream).unwrap();
        assert_eq!(
            events,
            vec![
                StreamEvent::TextDelta("Hi".into()),
                StreamEvent::Usage(Usage::default()),
                StreamEvent::Done(StopReason::EndTurn),
            ]
        );
    }

    #[test]
    fn errors_and_cut_off_streams_are_reported() {
        let err = decode_all(
            &mut OpenAiCompatDecoder::default(),
            &[r#"{"error":{"message":"Rate limit exceeded","code":429}}"#],
        )
        .unwrap_err();
        assert_eq!(
            (err.kind, err.message.as_str()),
            (ErrorKind::RateLimited, "Rate limit exceeded")
        );

        let err = decode_all(
            &mut OpenAiCompatDecoder::default(),
            &[r#"{"choices":[{"delta":{"content":"Hi"}}]}"#],
        )
        .unwrap_err();
        assert_eq!(err.kind, ErrorKind::Incomplete);

        let err = decode_all(&mut OpenAiCompatDecoder::default(), &["[DONE]"]).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Incomplete);
    }
}
