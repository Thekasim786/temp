//! Claude Code, driven natively: the official `claude` program in its stream-json
//! mode, with no adapter in between. Without any UI.
//!
//! The editor starts `claude -p --input-format stream-json --output-format
//! stream-json …` in the project folder and talks to it one JSON message per line:
//! user messages in; the answer, tool calls and their results, and the end of each
//! turn out. Permission prompts come to the editor as control requests
//! (`--permission-prompt-tool stdio`) and are answered there, so nothing runs without
//! the user's say-so beyond what their own Claude Code settings already allow.
//!
//! What it shows is translated into the editor's agent updates (the ACP types), so
//! the agent panel shows Claude Code like any other agent.
//!
//! - [`decode`]: Claude Code's messages decoded into [`Event`]s, without input or output.
//! - [`tools`]: Claude Code's tools described for the editor.
//! - [`auth`]: signing in and out, with Claude Code's own commands.
//! - [`catalog`]: the models, effort levels and slash commands it offers.
//! - [`question`]: its questions to the user.
//! - [`connection`]: starting the program, the reader and writer, control requests.
//! - [`history`]: conversations Claude Code saved, listed and read to resume one.
//! - [`notes`]: how attached files and selections are written into a message.

pub mod auth;
pub mod catalog;
pub mod connection;
pub mod decode;
pub mod history;
mod install;
pub mod notes;
pub mod question;
pub mod tools;

pub use connection::{ClaudeClient, Connection, Part, StartOptions, ToolServer, start};
pub use decode::{Event, TurnEnd};
pub use install::find_in_vscode;

/// The program, looked up on PATH.
pub const PROGRAM: &str = "claude";

/// Where Claude Code's own installers put the program, relative to the user's home
/// folder, for when it is not on PATH.
pub const HOME_LOCATIONS: &[&str] = if cfg!(windows) {
    &[".local/bin/claude.exe", ".claude/local/claude.exe"]
} else {
    &[".local/bin/claude", ".claude/local/claude"]
};

/// The permission modes offered, as (id, name). Bypassing permissions is left out on
/// purpose: it can only be chosen in the user's own settings.
pub const MODES: &[(&str, &str)] = &[
    ("default", "Ask"),
    ("acceptEdits", "Accept edits"),
    ("plan", "Plan"),
];

/// The mode in which Claude Code itself decides which actions need asking. Offered
/// after [`MODES`], for models that support it.
pub const AUTO_MODE: (&str, &str) = ("auto", "Auto");

/// A readable name for permission mode `id`, for modes not in [`MODES`].
pub fn mode_name(id: &str) -> &str {
    match id {
        "bypassPermissions" => "Bypass permissions",
        "dontAsk" => "Don't ask",
        "auto" => "Auto",
        "manual" => "Ask",
        other => MODES
            .iter()
            .find(|(m, _)| *m == other)
            .map_or(other, |(_, name)| name),
    }
}
