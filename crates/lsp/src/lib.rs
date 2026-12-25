//! A Language Server Protocol client, without any UI.
//!
//! - JSON-RPC, framing and server processes come from the shared [`jsonrpc`] crate;
//!   [`OPTIONS`] is what LSP sets there (`Content-Length` framing, `$/cancelRequest`).
//! - [`server`]: the `initialize` handshake and a summary of what the server can do.
//! - [`registry`]: which server serves which language, and project roots.
//! - [`position`], [`uri`], [`sync`]: converting the editor's offsets, paths and edits.
//! - [`edits`]: server edits made safe to apply, for one file or many.
//! - [`vue`]: how Vue's server and TypeScript's work on a file together.
//! - [`config`]: server settings from the user's settings, in VS Code's shape.
//!
//! The editor-side manager (which documents are open where, diagnostics, the UI)
//! lives in the workbench.

pub mod config;
pub mod edits;
pub mod position;
pub mod registry;
pub mod server;
pub mod sync;
pub mod uri;
pub mod vue;

pub use jsonrpc::{Client, Error, Incoming, ResponseError};
pub use lsp_types;
pub use position::Encoding;
pub use registry::{SERVERS, ServerSpec};
pub use server::{Connection, Features, OPTIONS, SyncKind};
