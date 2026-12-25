//! An Agent Client Protocol (ACP) client, without any UI: the editor's side of a
//! conversation with a coding agent that runs as a separate program (OpenCode,
//! Gemini CLI, Codex, Claude Code through its ACP adapter, or our own agent).
//!
//! - [`types`]: ACP version 1 messages, for both sides (our own agent's server,
//!   `knurl-agent acp`, uses them too).
//! - [`connection`]: starting an agent, the handshake, requests, and the agent's
//!   messages decoded for the UI.
//! - [`files`]: helpers for the agent's file requests.
//! - [`inline_edit`]: the editor's own exchange with `knurl-agent edit`.
//!
//! JSON-RPC, framing and the process come from the shared `jsonrpc` crate.

pub mod connection;
pub mod files;
pub mod inline_edit;
pub mod types;

pub use connection::{AgentClient, AgentMessage, Connection, decode, start};
