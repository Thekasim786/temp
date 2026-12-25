//! Knurl's own plugins: WebAssembly programs that can do only what the editor lets
//! them (docs/architecture/PLUGIN_ARCHITECTURE.md, ADR-030).
//!
//! A plugin is a folder with a `plugin.json` ([`Manifest`]) and a `.wasm` file. This crate
//! reads, installs and lists them, and starts and talks to `knurl-plugin`
//! (crates/plugin-host), the program that runs them. It has no WebAssembly engine itself,
//! so an editor without plugins carries none.
//!
//! Everything in a plugin is untrusted: its manifest, its code and its answers.

mod manifest;
mod message;
mod store;
mod view;
mod worker;

pub use manifest::{
    API, Command, Formatter, Language, Manifest, Permission, Quotes, StatusItem, Tool, View, ViewOf,
};
pub use message::{
    Answer, Call, Edit, Entry, Input, MAX_ANSWER, MAX_REQUEST, MAX_TEXT, Output, Reply, Request,
    Selection, checked_edits, read_message, write_message,
};
pub use store::{MAX_WASM, Package, Plugin, folder, list, remove};
pub use view::{Click, MAX_ROWS, Row, checked_rows};
pub use worker::{call, forget, helper};

/// The file that describes a plugin.
pub const MANIFEST: &str = "plugin.json";
/// The plugin's code, once installed.
pub const CODE: &str = "plugin.wasm";
