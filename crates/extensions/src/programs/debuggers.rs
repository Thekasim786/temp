//! Debuggers an extension brings (`contributes.debuggers`), read without running anything.
//!
//! What is kept: the type and its name, the languages it debugs, how its adapter starts
//! (for this system, its program checked to be in the package), the configurations it
//! offers for a new launch.json and its snippets (as data), and its command variables.
//! `configurationAttributes` (a schema for completions) is left out. Everything is
//! bounded; the adapter starts only for an extension with full access (ADR-045).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{MAX_WORD, list, word};
use crate::package::resolve;

const MAX_DEBUGGERS: usize = 20;
const MAX_ARGS: usize = 100;
const MAX_ARG: usize = 1000;
const MAX_LANGUAGES: usize = 50;
const MAX_CONFIGURATIONS: usize = 50;
const MAX_SNIPPETS: usize = 100;
/// Largest configuration or snippet kept, as JSON.
const MAX_CONFIGURATION_BYTES: usize = 64 * 1024;
const MAX_VARIABLES: usize = 50;

/// A debugger of an extension.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ProgramDebugger {
    /// The configuration `"type"` it serves.
    pub kind: String,
    /// Its name, if it gives one. An entry without a name, program or runtime only adds
    /// to a debugger defined elsewhere (snippets for `node`, say).
    pub label: Option<String>,
    /// Language ids it debugs, for choosing it when there is no launch.json.
    pub languages: Vec<String>,
    /// Its adapter's program, as a path inside the extension.
    pub program: Option<String>,
    /// What runs the program: `node`, or another program found on PATH.
    pub runtime: Option<String>,
    pub args: Vec<String>,
    pub runtime_args: Vec<String>,
    /// `initialConfigurations`: what a new launch.json starts with.
    pub initial: Vec<Value>,
    /// `configurationSnippets`, kept as they are.
    pub snippets: Vec<Value>,
    /// `variables`: `${command:name}` stands for the extension's command.
    pub variables: Vec<(String, String)>,
}

impl ProgramDebugger {
    /// Whether it defines the type, rather than adding to one.
    pub fn defines(&self) -> bool {
        self.label.is_some() || self.program.is_some() || self.runtime.is_some()
    }

    /// The command a variable of its configurations stands for.
    pub fn variable(&self, name: &str) -> Option<&str> {
        let found = self.variables.iter().find(|(n, _)| n == name);
        found.map(|(_, command)| command.as_str())
    }

    /// How its adapter starts: the program and its arguments. `program_folder` is where
    /// the extension's program is kept, `node` the Node.js extensions run with, `find`
    /// looks a program up on PATH. Disk I/O.
    pub fn command(
        &self,
        program_folder: &Path,
        node: Option<&Path>,
        find: impl Fn(&str) -> Option<PathBuf>,
    ) -> Result<(PathBuf, Vec<String>), String> {
        let program = match &self.program {
            Some(relative) => {
                let path = inside(program_folder, relative)
                    .ok_or("its debugger's program is not in the extension")?;
                if !path.is_file() {
                    return Err("its debugger's program is missing".into());
                }
                Some(path)
            }
            None => None,
        };
        let script = (program.as_deref())
            .and_then(|p| p.extension())
            .is_some_and(|e| {
                ["js", "cjs", "mjs"]
                    .iter()
                    .any(|s| e.eq_ignore_ascii_case(s))
            });
        let runtime = match self.runtime.as_deref() {
            Some("node") => Some(node.ok_or("its debugger needs Node.js")?.to_path_buf()),
            Some(name) => {
                let plain = !name.is_empty() && !name.contains(['/', '\\', ':']);
                let found = plain.then(|| find(name)).flatten();
                Some(found.ok_or_else(|| format!("its debugger needs {name}, not found on PATH"))?)
            }
            None if script => Some(node.ok_or("its debugger needs Node.js")?.to_path_buf()),
            None => None,
        };
        match (runtime, program) {
            (Some(runtime), program) => {
                let mut args = self.runtime_args.clone();
                args.extend(program.map(|p| p.to_string_lossy().into_owned()));
                args.extend(self.args.iter().cloned());
                Ok((runtime, args))
            }
            (None, Some(program)) => Ok((program, self.args.clone())),
            (None, None) => Err("its debugger names no program to start".into()),
        }
    }
}

/// `relative` (with `/`) inside `folder`, if it stays there.
fn inside(folder: &Path, relative: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = relative.split('/').collect();
    let plain = |part: &&str| !part.is_empty() && *part != ".." && !part.contains([':', '\\']);
    parts.iter().all(plain).then(|| {
        parts
            .iter()
            .fold(folder.to_path_buf(), |p, part| p.join(part))
    })
}

/// This system's key in a manifest's overrides.
fn system() -> &'static str {
    match std::env::consts::OS {
        "macos" => "osx",
        "windows" => "windows",
        _ => "linux",
    }
}

fn words(value: Option<&Value>) -> Vec<String> {
    let all = value.and_then(Value::as_array).into_iter().flatten();
    let plain = all
        .filter_map(|w| w.as_str())
        .filter(|w| w.len() <= MAX_ARG);
    plain.take(MAX_ARGS).map(str::to_owned).collect()
}

/// Configurations kept as they are, if each is an object and not too large.
fn configurations(value: Option<&Value>, most: usize) -> Vec<Value> {
    let fits = |v: &&Value| {
        v.is_object() && serde_json::to_vec(v).is_ok_and(|b| b.len() <= MAX_CONFIGURATION_BYTES)
    };
    let all = value.and_then(Value::as_array).into_iter().flatten();
    all.filter(fits).take(most).cloned().collect()
}

/// Reads `contributes.debuggers`. `has` says whether a file is in the extension.
pub(crate) fn read(
    manifest: &Value,
    tr: &impl Fn(&str, usize) -> String,
    has: impl Fn(&str) -> bool,
) -> Vec<ProgramDebugger> {
    let entries = list(manifest["contributes"].get("debuggers")).take(MAX_DEBUGGERS);
    entries.filter_map(|entry| one(entry, tr, &has)).collect()
}

fn one(
    entry: &Value,
    tr: &impl Fn(&str, usize) -> String,
    has: &impl Fn(&str) -> bool,
) -> Option<ProgramDebugger> {
    let kind = word(entry.get("type")).filter(|k| k.len() <= 100 && k != "*")?;
    // This system's values replace the general ones, key by key.
    let mut how: Map<String, Value> = Map::new();
    for key in ["program", "runtime", "args", "runtimeArgs"] {
        if let Some(value) = entry.get(key) {
            how.insert(key.into(), value.clone());
        }
    }
    if let Some(Value::Object(over)) = entry.get(system()) {
        for (key, value) in over {
            if ["program", "runtime", "args", "runtimeArgs"].contains(&key.as_str()) {
                how.insert(key.clone(), value.clone());
            }
        }
    }
    let program = word(how.get("program"))
        .and_then(|p| resolve("package.json", &p))
        .filter(|p| inside(Path::new(""), p).is_some() && has(p));
    let runtime = word(how.get("runtime")).filter(|r| r.len() <= MAX_WORD);
    let label = entry["label"]
        .as_str()
        .map(|l| tr(l, 100))
        .filter(|l| !l.is_empty());
    let languages = (list(entry.get("languages")).filter_map(|l| word(Some(l))))
        .take(MAX_LANGUAGES)
        .collect();
    let variables = entry["variables"].as_object().into_iter().flatten();
    let variables = (variables.filter_map(|(name, command)| {
        let plain = !name.is_empty() && name.len() <= MAX_WORD && !name.contains(char::is_control);
        Some((plain.then(|| name.clone())?, word(Some(command))?))
    }))
    .take(MAX_VARIABLES)
    .collect();
    Some(ProgramDebugger {
        kind,
        label,
        languages,
        program,
        runtime,
        args: words(how.get("args")),
        runtime_args: words(how.get("runtimeArgs")),
        initial: configurations(entry.get("initialConfigurations"), MAX_CONFIGURATIONS),
        snippets: configurations(entry.get("configurationSnippets"), MAX_SNIPPETS),
        variables,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tr(text: &str, max: usize) -> String {
        crate::clean(text, max)
    }

    #[test]
    fn debuggers_are_read_for_this_system() {
        let manifest = json!({"contributes": {"debuggers": [
            {"type": "mock", "label": "Mock\u{202e}", "program": "./out/adapter.js",
             "runtime": "node", "runtimeArgs": ["--x"], "args": ["--stdio", 5],
             "languages": ["markdown", "", 3],
             "windows": {"program": "./bin/win.exe", "runtime": null},
             "osx": {"program": "./bin/mac"}, "linux": {"program": "./bin/linux"},
             "initialConfigurations": [{"type": "mock", "request": "launch", "name": "Ask"}, "x"],
             "configurationSnippets": [{"label": "Mock", "body": {"type": "mock"}}],
             "configurationAttributes": {"launch": {"properties": {}}},
             "variables": {"AskForProgramName": "extension.mock.getProgramName", "": "x"}},
            {"type": "node", "configurationSnippets": [{"label": "More"}]},
            {"type": "*"},
            {"type": "gone", "label": "Gone", "program": "../../outside.js"},
            {"label": "no type"}
        ]}});
        let has = |path: &str| path.starts_with("out/") || path.starts_with("bin/");
        let found = read(&manifest, &tr, has);
        let [mock, node, gone] = found.as_slice() else {
            panic!("{found:?}")
        };
        let program = match system() {
            "windows" => "bin/win.exe",
            "osx" => "bin/mac",
            _ => "bin/linux",
        };
        assert_eq!(mock.program.as_deref(), Some(program));
        assert_eq!(mock.label.as_deref(), Some("Mock"));
        assert_eq!(mock.languages, ["markdown"]);
        assert_eq!(mock.args, ["--stdio"]);
        assert_eq!(mock.initial.len(), 1);
        assert_eq!(mock.snippets.len(), 1);
        assert_eq!(
            mock.variable("AskForProgramName"),
            Some("extension.mock.getProgramName")
        );
        assert!(mock.defines() && !node.defines());
        // A program outside the extension is not one.
        assert_eq!(gone.program, None);
        assert!(gone.defines());
    }

    #[test]
    fn adapters_start_from_the_extension_only() {
        let base = std::env::temp_dir().join(format!("ext-debuggers-{}", std::process::id()));
        std::fs::create_dir_all(base.join("out")).unwrap();
        std::fs::write(base.join("out").join("adapter.js"), "").unwrap();
        std::fs::write(base.join("native"), "").unwrap();
        let node = base.join("node.exe");
        let found = |name: &str| (name == "php").then(|| base.join("php.exe"));
        let debugger = |program: Option<&str>, runtime: Option<&str>| ProgramDebugger {
            kind: "x".into(),
            program: program.map(str::to_owned),
            runtime: runtime.map(str::to_owned),
            runtime_args: vec!["--r".into()],
            args: vec!["--a".into()],
            ..ProgramDebugger::default()
        };
        let script = base
            .join("out")
            .join("adapter.js")
            .to_string_lossy()
            .into_owned();
        // A script runs with Node.js, with or without saying so.
        for runtime in [None, Some("node")] {
            let (program, args) = (debugger(Some("out/adapter.js"), runtime))
                .command(&base, Some(&node), found)
                .unwrap();
            assert_eq!(program, node);
            assert_eq!(args, ["--r", script.as_str(), "--a"]);
        }
        let (program, args) = (debugger(Some("native"), None))
            .command(&base, None, found)
            .unwrap();
        assert_eq!(
            (program, args),
            (base.join("native"), vec!["--a".to_string()])
        );
        let (program, _) = (debugger(None, Some("php")))
            .command(&base, None, found)
            .unwrap();
        assert_eq!(program, base.join("php.exe"));
        for (program, runtime, why) in [
            (Some("out/adapter.js"), None, "Node.js"),
            (Some("../x.js"), None, "not in the extension"),
            (Some("C:/x.exe"), None, "not in the extension"),
            (Some("missing.exe"), None, "missing"),
            (None, Some("C:\\bin\\php"), "not found"),
            (None, Some("python"), "not found"),
            (None, None, "no program"),
        ] {
            let error = debugger(program, runtime)
                .command(&base, None, found)
                .unwrap_err();
            assert!(error.contains(why), "{program:?} {runtime:?}: {error}");
        }
        std::fs::remove_dir_all(&base).ok();
    }
}
