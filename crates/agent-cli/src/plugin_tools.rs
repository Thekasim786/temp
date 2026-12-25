//! Tools that Knurl's plugins bring for the agent, and over MCP for others (`mcp`).
//!
//! The user agreed to them when installing the plugin. They count as reading: a plugin has
//! no way to write, to reach the network or to start a program, and it may read the
//! workspace only with the permission for it. The workspace is one the user chose to run
//! an agent in. What a tool answers is as untrusted as a file's text, and as limited.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use agent::tools::{Access, Registry, Tool, ToolContext, ToolOutput};
use agent_providers::ToolSpec;
use plugins::{Answer, Call, Permission, Plugin, Request};
use serde_json::Value;

/// Most tools of all plugins together: the model reads each one's description with every
/// request.
const MAX_TOOLS: usize = 40;
/// Longest arguments shown with a call, in characters.
const MAX_SHOWN: usize = 120;

/// The agent's own tools and those of the installed plugins.
pub fn registry() -> Registry {
    let mut registry = Registry::builtin();
    for tool in installed() {
        registry.add(Box::new(tool));
    }
    registry
}

/// The tools of the installed plugins. Reads them from disk; their code is only started
/// when a tool is called.
pub fn installed() -> Vec<PluginTool> {
    let Some(folder) = plugins::folder() else {
        return Vec::new();
    };
    let (installed, problems) = plugins::list(&folder);
    for problem in problems {
        eprintln!("knurl-agent: {}", crate::terminal::clean(&problem));
    }
    let mut tools: Vec<_> = installed.iter().flat_map(tools_of).collect();
    if tools.is_empty() {
        return tools;
    }
    let helper = match plugins::helper() {
        Ok(helper) => helper,
        Err(problem) => {
            eprintln!("knurl-agent: plugins are left out: {problem}");
            return Vec::new();
        }
    };
    if tools.len() > MAX_TOOLS {
        eprintln!("knurl-agent: only the first {MAX_TOOLS} tools of plugins are used");
    }
    tools.truncate(MAX_TOOLS);
    for tool in &mut tools {
        tool.helper = helper.clone();
    }
    tools
}

pub struct PluginTool {
    helper: PathBuf,
    code: PathBuf,
    /// The plugin's name, for the user.
    pub plugin: String,
    /// What the plugin calls it.
    pub own_name: String,
    may_read: bool,
    pub spec: ToolSpec,
}

impl PluginTool {
    /// Runs it. `root` is the folder it may read, if its plugin may read one.
    pub fn call(
        &self,
        root: Option<&Path>,
        arguments: &Value,
        cancel: &AtomicBool,
    ) -> Result<String, String> {
        let request = Request {
            root: root.filter(|_| self.may_read).map(Path::to_owned),
            call: Call::Tool {
                name: self.own_name.clone(),
                arguments: arguments.to_string(),
            },
        };
        let reply = plugins::call(&self.helper, &self.code, &request, cancel);
        match reply.and_then(|reply| reply.result) {
            Ok(Answer::Tool(text)) => Ok(text),
            Ok(_) => Err("The plugin gave no answer.".into()),
            Err(problem) => Err(format!("The plugin {}: {problem}", self.plugin)),
        }
    }
}

fn tools_of(plugin: &Plugin) -> Vec<PluginTool> {
    let (manifest, Some(code)) = (&plugin.manifest, &plugin.code) else {
        return Vec::new();
    };
    let tools = manifest.tools.iter().map(|tool| PluginTool {
        helper: PathBuf::new(),
        code: code.clone(),
        plugin: manifest.name.clone(),
        own_name: tool.name.clone(),
        may_read: manifest.asks_for(Permission::WorkspaceRead),
        spec: ToolSpec {
            name: manifest.tool_name(tool),
            description: tool.description.clone(),
            schema: tool.parameters.clone(),
        },
    });
    tools.collect()
}

impl Tool for PluginTool {
    fn name(&self) -> &str {
        &self.spec.name
    }

    fn spec(&self) -> ToolSpec {
        self.spec.clone()
    }

    fn access(&self) -> Access {
        Access::Read
    }

    fn describe(&self, input: &Value) -> String {
        let arguments = input.to_string();
        let mut shown: String = arguments.chars().take(MAX_SHOWN).collect();
        if shown.len() < arguments.len() {
            shown.push('\u{2026}');
        }
        format!("{}: {} {shown}", self.plugin, self.own_name)
    }

    fn run(&self, input: &Value, context: &ToolContext) -> ToolOutput {
        match self.call(Some(context.workspace.root()), input, context.cancel) {
            Ok(text) => ToolOutput::ok(text),
            Err(problem) => ToolOutput::error(problem),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use plugins::Manifest;

    #[test]
    fn a_plugins_tools_are_named_after_it_and_read_only_with_permission() {
        let manifest = |permissions: &str| {
            let text = format!(
                r#"{{ "id": "notes", "name": "Notes", "version": "1", "api": 1,
                    "wasm": "a.wasm", "permissions": [{permissions}],
                    "tools": [{{ "name": "read_file", "description": "Reads a note.",
                                 "parameters": {{ "type": "object" }} }}] }}"#
            );
            Plugin {
                manifest: Manifest::parse(text.as_bytes()).unwrap(),
                code: Some("a.wasm".into()),
            }
        };
        let tool = tools_of(&manifest("")).remove(0);
        assert!(!tool.may_read);
        let shown = tool.describe(&serde_json::json!({ "a": "x".repeat(500) }));
        assert!(shown.starts_with("Notes: read_file {") && shown.chars().count() < 160);
        // The agent's own tool of that name stays what it is.
        let mut registry = Registry::builtin();
        let own = registry.specs().len();
        registry.add(Box::new(tool));
        assert_eq!(registry.specs().len(), own + 1);
        assert!(registry.get("notes__read_file").is_some());
        assert!(tools_of(&manifest("\"workspace:read\""))[0].may_read);
    }
}
