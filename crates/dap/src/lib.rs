//! A Debug Adapter Protocol client, without any UI.
//!
//! - [`client`]: requests, responses, events and the adapter's own requests, over two
//!   threads per adapter, with the `lsp` crate's bounded `Content-Length` framing.
//! - [`types`]: the protocol messages we use, written from the specification.
//! - [`adapter`]: the adapters we know (debugpy, CodeLLDB, js-debug, GDB, Delve
//!   and others), starting one safely, or connecting to one already running.
//! - [`relay`]: an adapter reached through messages passed on by someone else (an
//!   extension's inline adapter).
//! - [`launch`]: launch.json in VS Code's format and its `${...}` variables.
//!
//! The session itself (breakpoints, stopping, stepping, the UI) lives in the
//! workbench.

pub mod adapter;
pub mod client;
pub mod launch;
pub mod relay;
pub mod types;

pub use adapter::{
    AdapterSpec, Connection, Places, adapter_for, connect, connect_child, connect_server,
    local_addresses, misses_js_debug, start_program,
};
pub use client::{Client, Error, Incoming};
pub use launch::{Compound, LaunchConfig, LaunchFile};
pub use tasks::Variables;
