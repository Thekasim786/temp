//! Model providers for the agent runtime, without any UI.
//!
//! One request and event shape for every provider ([`ChatRequest`],
//! [`StreamEvent`]); adapters for the protocols that matter, each keeping its own
//! features (Anthropic's prompt caching, reasoning streams); a bounded server-sent
//! events parser; and failures sorted by what to do about them, with a retry policy.
//!
//! - [`anthropic`]: Anthropic's Messages API.
//! - [`openai_compat`]: the OpenAI-compatible Chat Completions API, which covers
//!   OpenRouter, DeepSeek, Ollama, LM Studio, vLLM and custom endpoints.
//!
//! [`models`] knows context windows, output limits and prices.
//!
//! Our own code, written from the providers' public API documentation (ADR-021).

pub mod anthropic;
mod client;
mod decode;
mod error;
pub mod models;
pub mod openai_compat;
pub mod retry;
mod sse;
mod types;

pub use client::{ApiKey, Cancel, Endpoint, EventStream, ProviderKind, stream};
pub use error::{ErrorKind, ProviderError};
pub use types::{ChatRequest, Message, Part, Role, StopReason, StreamEvent, ToolSpec, Usage};
