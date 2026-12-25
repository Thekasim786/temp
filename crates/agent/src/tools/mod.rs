//! Tools an agent can call: each has a name, a JSON schema for its arguments, an
//! access class (what the policy decides on), a plain description of a call (what
//! an approval prompt shows) and a bounded, model-facing result.
//!
//! Arguments are checked against the tool's own types before anything runs; a call
//! with unknown or missing fields is answered with an error and does nothing.

mod files;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use agent_providers::ToolSpec;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::workspace::Workspace;

pub use files::{EditFile, FindFiles, Grep, ListDir, ReadFile, WriteFile};

/// Largest result sent to the model from one call; longer ones keep their start and
/// end.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// What a tool does, for the policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    /// Reads files in the workspace.
    Read,
    /// Creates or changes files in the workspace.
    Write,
    /// Runs a program. What the user allows covers that exact call only.
    Execute,
}

/// What a call gave back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolOutput {
    /// What the model reads (bounded).
    pub content: String,
    pub is_error: bool,
}

impl ToolOutput {
    pub fn ok(content: impl Into<String>) -> Self {
        Self {
            content: bound(content.into()),
            is_error: false,
        }
    }

    pub fn error(content: impl Into<String>) -> Self {
        Self {
            content: bound(content.into()),
            is_error: true,
        }
    }
}

/// Text of a file before and after a call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: PathBuf,
    /// The text that is replaced: a piece of the file, or all of it. `None` for a new file.
    pub old: Option<String>,
    pub new: String,
}

/// What a tool runs with.
pub struct ToolContext<'a> {
    pub workspace: &'a Workspace,
    pub cancel: &'a AtomicBool,
}

pub trait Tool: Send + Sync {
    fn name(&self) -> &str;
    fn spec(&self) -> ToolSpec;
    fn access(&self) -> Access;
    /// The call in plain words with its exact target ("Edit src/main.rs"), for
    /// approval prompts and the activity log. Called only with valid arguments.
    fn describe(&self, input: &Value) -> String;
    /// What the user is asked before a call that needs them, when that takes more words than
    /// [`Self::describe`].
    fn question(&self, input: &Value, _workspace: &Workspace) -> String {
        self.describe(input)
    }
    /// Looks at the arguments before the user is asked, so nobody is asked about a call that
    /// can't run or can't be shown in full.
    fn check(&self, _input: &Value) -> Result<(), ToolOutput> {
        Ok(())
    }
    /// What the call would do to a file, to show it before the user is asked. `None` for
    /// tools that change nothing, and for calls that will fail anyway.
    fn change(&self, _input: &Value, _workspace: &Workspace) -> Option<Change> {
        None
    }
    fn run(&self, input: &Value, context: &ToolContext) -> ToolOutput;
}

/// The arguments of a call as the tool's own type; unknown or missing fields are an
/// error worded for the model.
pub fn arguments<T: DeserializeOwned>(tool: &str, input: &Value) -> Result<T, ToolOutput> {
    serde_json::from_value(input.clone())
        .map_err(|e| ToolOutput::error(format!("Invalid arguments for {tool}: {e}")))
}

/// The tools a session offers, by name.
#[derive(Default)]
pub struct Registry {
    tools: Vec<Box<dyn Tool>>,
    by_name: HashMap<String, usize>,
}

impl Registry {
    /// Every built-in tool.
    pub fn builtin() -> Self {
        let mut registry = Self::default();
        registry.add(Box::new(ReadFile));
        registry.add(Box::new(ListDir));
        registry.add(Box::new(FindFiles));
        registry.add(Box::new(Grep));
        registry.add(Box::new(EditFile));
        registry.add(Box::new(WriteFile));
        registry
    }

    /// Adds `tool`, replacing one with the same name.
    pub fn add(&mut self, tool: Box<dyn Tool>) {
        match self.by_name.get(tool.name()) {
            Some(&i) => self.tools[i] = tool,
            None => {
                self.by_name
                    .insert(tool.name().to_owned(), self.tools.len());
                self.tools.push(tool);
            }
        }
    }

    pub fn get(&self, name: &str) -> Option<&dyn Tool> {
        self.by_name.get(name).map(|&i| self.tools[i].as_ref())
    }

    /// The first tool that does `access`.
    pub fn first(&self, access: Access) -> Option<&dyn Tool> {
        (self.tools.iter())
            .find(|tool| tool.access() == access)
            .map(AsRef::as_ref)
    }

    /// The tools as the model is told about them, in a stable order (so the prompt
    /// prefix stays cacheable).
    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools.iter().map(|t| t.spec()).collect()
    }
}

/// `text` cut to [`MAX_OUTPUT_BYTES`], keeping its start and its end (where errors
/// and summaries usually are), with a note of what was left out.
fn bound(text: String) -> String {
    if text.len() <= MAX_OUTPUT_BYTES {
        return text;
    }
    let keep_head = MAX_OUTPUT_BYTES * 2 / 3;
    let keep_tail = MAX_OUTPUT_BYTES - keep_head;
    let mut head_end = keep_head;
    while !text.is_char_boundary(head_end) {
        head_end -= 1;
    }
    let mut tail_start = text.len() - keep_tail;
    while !text.is_char_boundary(tail_start) {
        tail_start += 1;
    }
    let omitted = tail_start - head_end;
    format!(
        "{}\n… [{omitted} bytes left out] …\n{}",
        &text[..head_end],
        &text[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let text = format!(
            "START{}é{}END",
            "a".repeat(MAX_OUTPUT_BYTES),
            "b".repeat(MAX_OUTPUT_BYTES)
        );
        let out = ToolOutput::ok(text).content;
        assert!(out.len() < MAX_OUTPUT_BYTES + 100);
        assert!(out.starts_with("START") && out.ends_with("END"));
        assert!(out.contains("bytes left out"));
        assert_eq!(ToolOutput::ok("short").content, "short");
    }

    #[test]
    fn the_builtin_tools_are_registered_once_each() {
        let registry = Registry::builtin();
        let names: Vec<String> = registry.specs().into_iter().map(|s| s.name).collect();
        assert_eq!(
            names,
            [
                "read_file",
                "list_dir",
                "find_files",
                "grep",
                "edit_file",
                "write_file"
            ]
        );
        assert_eq!(registry.get("grep").map(Tool::access), Some(Access::Read));
        assert_eq!(
            registry.get("edit_file").map(Tool::access),
            Some(Access::Write)
        );
        for spec in registry.specs() {
            assert_eq!(spec.schema["type"], "object", "{}", spec.name);
            assert_eq!(spec.schema["additionalProperties"], false, "{}", spec.name);
        }
    }
}
