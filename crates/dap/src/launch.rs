//! Launch configurations: `.vscode/launch.json` in VS Code's format, so existing
//! projects work as they are, and the `${...}` variables in them.
//!
//! launch.json comes with the folder, so it is untrusted: it names programs to run.
//! The workbench reads it only in trusted folders, and only when the user starts a
//! session. Its size and number of configurations are bounded, and a variable we
//! cannot resolve is an error, never passed on as literal text.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use tasks::os_key;
use tasks::variables::{self, Input, Variables};

/// Largest launch.json read.
pub const MAX_LAUNCH_BYTES: u64 = 1024 * 1024;
/// Most configurations listed from one file.
pub const MAX_CONFIGURATIONS: usize = 200;

/// Most compounds listed from one file, and configurations started by one.
pub const MAX_COMPOUNDS: usize = 100;
pub const MAX_MEMBERS: usize = 16;

/// Where launch.json lives in a folder.
pub fn launch_json_path(folder: &Path) -> PathBuf {
    folder.join(".vscode").join("launch.json")
}

/// One configuration from launch.json.
#[derive(Clone, Debug, PartialEq)]
pub struct LaunchConfig {
    pub name: String,
    /// Which debugger (`"type"`): "debugpy", "lldb", "go", ...
    pub kind: String,
    /// "launch" or "attach".
    pub request: String,
    /// Everything, as written (with this system's overrides merged in), still with
    /// its variables.
    pub body: Map<String, Value>,
}

impl LaunchConfig {
    pub fn is_attach(&self) -> bool {
        self.request == "attach"
    }

    /// The task to run before starting.
    pub fn pre_launch_task(&self) -> Option<&str> {
        self.task("preLaunchTask")
    }

    /// The task to run once the session has ended.
    pub fn post_debug_task(&self) -> Option<&str> {
        self.task("postDebugTask")
    }

    fn task(&self, key: &str) -> Option<&str> {
        let name = self.body.get(key)?.as_str()?;
        (!name.trim().is_empty()).then_some(name)
    }

    /// Whether it asks for a running process (`${command:pickProcess}`).
    pub fn needs_process(&self) -> bool {
        self.body.values().any(variables::needs_process)
    }

    /// The questions it asks when it starts, by id.
    pub fn needed_inputs(&self) -> Vec<String> {
        let mut found = Vec::new();
        for value in self.body.values() {
            variables::needed_inputs_in(value, &mut found);
        }
        found
    }
}

/// Several configurations started together.
#[derive(Clone, Debug, PartialEq)]
pub struct Compound {
    pub name: String,
    pub configurations: Vec<LaunchConfig>,
    /// The task to run once, before any of them starts.
    pub pre_launch_task: Option<String>,
    /// Stopping one stops the others too.
    pub stop_all: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct LaunchFile {
    pub configurations: Vec<LaunchConfig>,
    pub compounds: Vec<Compound>,
    /// The questions configurations may ask.
    pub inputs: Vec<Input>,
    /// Entries that were skipped, and why.
    pub problems: Vec<String>,
}

/// Reads launch.json's text (JSON with comments and trailing commas).
pub fn parse(text: &str) -> Result<LaunchFile, String> {
    let root: Value =
        settings::jsonc::parse(text).map_err(|e| format!("launch.json is not valid: {e}"))?;
    let Some(root) = root.as_object() else {
        return Err("launch.json must hold an object".into());
    };
    let mut file = LaunchFile {
        inputs: variables::inputs(root),
        ..LaunchFile::default()
    };
    let Some(list) = root.get("configurations") else {
        return Ok(file);
    };
    let Some(list) = list.as_array() else {
        return Err("\"configurations\" in launch.json must be a list".into());
    };
    for (i, item) in list.iter().enumerate() {
        if file.configurations.len() == MAX_CONFIGURATIONS {
            file.problems.push(format!(
                "Only the first {MAX_CONFIGURATIONS} configurations are listed."
            ));
            break;
        }
        match config_from(item, os_key()) {
            Ok(config) => file.configurations.push(config),
            Err(problem) => file
                .problems
                .push(format!("Configuration {}: {problem}", i + 1)),
        }
    }
    let compounds = root.get("compounds").and_then(Value::as_array);
    for (i, item) in compounds.into_iter().flatten().enumerate() {
        if i == MAX_COMPOUNDS {
            file.problems.push(format!(
                "Only the first {MAX_COMPOUNDS} compounds are listed."
            ));
            break;
        }
        match compound_from(item, &file.configurations) {
            Ok(compound) => file.compounds.push(compound),
            Err(problem) => file.problems.push(format!("Compound {}: {problem}", i + 1)),
        }
    }
    Ok(file)
}

fn compound_from(item: &Value, known: &[LaunchConfig]) -> Result<Compound, String> {
    let text = |key: &str| {
        let text = item.get(key).and_then(Value::as_str);
        text.filter(|t| !t.trim().is_empty()).map(str::to_owned)
    };
    let name = text("name").ok_or("\"name\" is missing")?;
    let members = item.get("configurations").and_then(Value::as_array);
    let members = members.ok_or("\"configurations\" is missing")?;
    if members.is_empty() || members.len() > MAX_MEMBERS {
        return Err(format!(
            "\"configurations\" must name 1 to {MAX_MEMBERS} configurations"
        ));
    }
    let configurations = members
        .iter()
        .map(|member| {
            // Also written {"name", "folder"} where several folders are open.
            let name = member.as_str().or_else(|| member.get("name")?.as_str());
            let name = name.ok_or("a configuration in it has no name")?;
            known
                .iter()
                .find(|c| c.name == name)
                .cloned()
                .ok_or_else(|| format!("there is no configuration \"{name}\""))
        })
        .collect::<Result<_, String>>()?;
    Ok(Compound {
        name,
        configurations,
        pre_launch_task: text("preLaunchTask"),
        stop_all: item.get("stopAll").and_then(Value::as_bool) == Some(true),
    })
}

/// One configuration given as JSON elsewhere than in launch.json (by an extension): read
/// as an entry of launch.json is, this system's overrides merged in.
pub fn config(item: &Value) -> Result<LaunchConfig, String> {
    config_from(item, os_key())
}

fn config_from(item: &Value, os: &str) -> Result<LaunchConfig, String> {
    let Some(object) = item.as_object() else {
        return Err("not an object".into());
    };
    let mut body = object.clone();
    // This system's overrides replace the general values, key by key.
    for key in ["windows", "osx", "linux"] {
        if let Some(over) = body.remove(key)
            && key == os
            && let Value::Object(over) = over
        {
            body.extend(over);
        }
    }
    let text = |key: &str| -> Result<String, String> {
        match body.get(key) {
            Some(Value::String(s)) if !s.trim().is_empty() => Ok(s.clone()),
            _ => Err(format!("\"{key}\" is missing")),
        }
    };
    let name = text("name")?;
    let kind = text("type")?;
    let request = text("request")?;
    if request != "launch" && request != "attach" {
        return Err(format!(
            "\"request\" must be \"launch\" or \"attach\", not \"{request}\""
        ));
    }
    Ok(LaunchConfig {
        name,
        kind,
        request,
        body,
    })
}

/// The configuration with every variable in its strings resolved, without the keys
/// that are for the editor.
pub fn resolve(config: &LaunchConfig, vars: &Variables) -> Result<Map<String, Value>, String> {
    let mut body = config.body.clone();
    for key in ["preLaunchTask", "postDebugTask"] {
        body.remove(key);
    }
    let mut body = Value::Object(body);
    variables::resolve(&mut body, vars)?;
    match body {
        Value::Object(map) => Ok(map),
        _ => unreachable!("an object stays an object"),
    }
}

/// A starting launch.json for a folder, picked by the active file's language.
pub fn template(language: &str) -> &'static str {
    match language {
        "Python" => PYTHON_TEMPLATE,
        "Rust" | "C" | "C++" | "Objective-C" | "Objective-C++" | "Swift" | "Zig" | "D" | "Nim"
        | "Crystal" | "Odin" | "V" | "Fortran" | "Ada" | "Pascal" | "Assembly" => NATIVE_TEMPLATE,
        "Go" => GO_TEMPLATE,
        "JavaScript" | "TypeScript" | "TSX" => JS_TEMPLATE,
        "Dart" => DART_TEMPLATE,
        "C#" | "F#" | "Visual Basic" => DOTNET_TEMPLATE,
        _ => GENERAL_TEMPLATE,
    }
}

const PYTHON_TEMPLATE: &str = r#"{
    // Debug configurations, in VS Code's format. Start one with F5.
    // ${file} is the file open in the editor. The adapter is debugpy:
    // python -m pip install debugpy
    "version": "0.2.0",
    "configurations": [
        {
            "name": "Python: Current File",
            "type": "debugpy",
            "request": "launch",
            "program": "${file}",
            "console": "integratedTerminal"
        }
    ]
}
"#;

const NATIVE_TEMPLATE: &str = r#"{
    // Debug configurations, in VS Code's format. Start one with F5.
    // "lldb" uses CodeLLDB's codelldb, "lldb-dap" LLVM's lldb-dap, "gdb" GDB 14 or
    // newer; the one you use must be on PATH. Build the program first.
    "version": "0.2.0",
    "configurations": [
        {
            "name": "Debug executable",
            "type": "lldb",
            "request": "launch",
            "program": "${workspaceFolder}/target/debug/${workspaceFolderBasename}",
            "args": [],
            "cwd": "${workspaceFolder}"
        }
    ]
}
"#;

const GO_TEMPLATE: &str = r#"{
    // Debug configurations, in VS Code's format. Start one with F5.
    // The adapter is Delve: go install github.com/go-delve/delve/cmd/dlv@latest
    "version": "0.2.0",
    "configurations": [
        {
            "name": "Go: Launch Package",
            "type": "go",
            "request": "launch",
            "mode": "debug",
            "program": "${fileDirname}"
        }
    ]
}
"#;

const JS_TEMPLATE: &str = r#"{
    // Debug configurations, in VS Code's format. Start one with F5.
    // The adapter is js-debug: unpack js-debug-dap from
    // github.com/microsoft/vscode-js-debug/releases, and set
    // "debug.javascript.adapter" in your settings to its folder.
    "version": "0.2.0",
    "configurations": [
        {
            "name": "Node: Current File",
            "type": "node",
            "request": "launch",
            "program": "${file}",
            "skipFiles": ["<node_internals>/**"]
        }
    ]
}
"#;

const DART_TEMPLATE: &str = r#"{
    // Debug configurations, in VS Code's format. Start one with F5.
    // Flutter projects run with Flutter's debugger, others with Dart's; both come
    // with their SDK. "toolArgs": ["-d", "chrome"] picks a Flutter device.
    "version": "0.2.0",
    "configurations": [
        {
            "name": "Dart: Current File",
            "type": "dart",
            "request": "launch",
            "program": "${file}"
        },
        {
            "name": "Flutter: App",
            "type": "dart",
            "request": "launch",
            "program": "lib/main.dart"
        }
    ]
}
"#;

const DOTNET_TEMPLATE: &str = r#"{
    // Debug configurations, in VS Code's format. Start one with F5.
    // The adapter is netcoredbg, which must be on PATH. Build first (dotnet build),
    // and set the framework folder below to your project's.
    "version": "0.2.0",
    "configurations": [
        {
            "name": ".NET: Launch",
            "type": "coreclr",
            "request": "launch",
            "program": "${workspaceFolder}/bin/Debug/net8.0/${workspaceFolderBasename}.dll",
            "args": [],
            "cwd": "${workspaceFolder}"
        }
    ]
}
"#;

const GENERAL_TEMPLATE: &str = r#"{
    // Debug configurations, in VS Code's format. Start one with F5.
    // Supported "type"s: debugpy (Python), lldb (CodeLLDB), lldb-dap, gdb, go (Delve),
    // node, chrome and msedge (js-debug), dart (Dart and Flutter), coreclr (.NET),
    // kotlin.
    "version": "0.2.0",
    "configurations": [
        {
            "name": "Python: Current File",
            "type": "debugpy",
            "request": "launch",
            "program": "${file}",
            "console": "integratedTerminal"
        }
    ]
}
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn configurations_are_read_with_this_systems_overrides() {
        let text = r#"{
            // a comment
            "version": "0.2.0",
            "configurations": [
                {"name": "A", "type": "debugpy", "request": "launch", "program": "a.py",
                 "windows": {"program": "w.py"}, "linux": {"program": "l.py"}, "osx": {"program": "m.py"}},
                {"name": "B", "type": "go"},
                {"name": "C", "type": "go", "request": "run"},
                "junk",
            ],
            "compounds": [],
        }"#;
        let file = parse(text).unwrap();
        assert_eq!(file.configurations.len(), 1);
        let a = &file.configurations[0];
        let expected = match os_key() {
            "windows" => "w.py",
            "osx" => "m.py",
            _ => "l.py",
        };
        assert_eq!(a.body["program"], expected);
        assert!(!a.body.contains_key("windows") && !a.body.contains_key("linux"));
        assert_eq!(file.problems.len(), 3, "{:?}", file.problems);
        assert!(parse("[]").is_err());
        assert!(parse("{").is_err());
        assert_eq!(parse("{}").unwrap(), LaunchFile::default());
    }

    #[test]
    fn compounds_name_known_configurations() {
        let file = parse(
            r#"{"configurations": [
                {"name": "server", "type": "node", "request": "launch"},
                {"name": "client", "type": "chrome", "request": "launch"}],
              "compounds": [
                {"name": "both", "configurations": ["client", {"name": "server", "folder": "x"}],
                 "stopAll": true, "preLaunchTask": "build"},
                {"name": "typo", "configurations": ["servr"]},
                {"name": "none", "configurations": []},
                {"configurations": ["server"]}]}"#,
        )
        .unwrap();
        assert_eq!(file.compounds.len(), 1);
        let both = &file.compounds[0];
        let names: Vec<_> = both.configurations.iter().map(|c| &c.name).collect();
        assert_eq!(names, ["client", "server"]);
        assert!(both.stop_all);
        assert_eq!(both.pre_launch_task.as_deref(), Some("build"));
        assert_eq!(file.problems.len(), 3, "{:?}", file.problems);
        assert!(file.problems[0].contains("\"servr\""));
    }

    #[test]
    fn variables_and_questions_are_filled_in() {
        let file = parse(
            r#"{"configurations": [{"name": "n", "type": "t", "request": "launch",
                "preLaunchTask": "build", "postDebugTask": " ",
                "args": ["${lineNumber}", {"deep": "${input:who}"}], "port": 5}],
                "inputs": [{"id": "who", "type": "promptString"}]}"#,
        )
        .unwrap();
        let config = &file.configurations[0];
        assert_eq!(config.pre_launch_task(), Some("build"));
        assert_eq!(config.post_debug_task(), None);
        assert_eq!(config.needed_inputs(), ["who"]);
        assert_eq!(file.inputs.len(), 1);
        let mut vars = Variables {
            line: Some(7),
            ..Variables::default()
        };
        assert!(resolve(config, &vars).is_err());
        vars.inputs.insert("who".into(), "me".into());
        let resolved = resolve(config, &vars).unwrap();
        assert_eq!(resolved["args"], json!(["7", {"deep": "me"}]));
        assert_eq!(resolved["port"], 5);
    }

    #[test]
    fn templates_parse() {
        for language in ["Python", "Rust", "Go", "TypeScript", "Other"] {
            let file = parse(template(language)).unwrap();
            assert_eq!(file.configurations.len(), 1, "{language}");
            assert!(file.problems.is_empty());
        }
    }
}
