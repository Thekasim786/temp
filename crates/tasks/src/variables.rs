//! The `${...}` variables in tasks.json and launch.json, and the questions
//! (`${input:...}`) they ask.
//!
//! A variable that cannot be resolved is an error, never passed on as literal text,
//! and a value is never expanded again: text from a file name or the user stays text.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// Longest string a variable substitution may produce.
const MAX_RESOLVED_BYTES: usize = 256 * 1024;
/// Questions read from one file, and choices kept of one.
const MAX_INPUTS: usize = 200;
const MAX_CHOICES: usize = 1000;

/// What `${...}` variables stand for when something starts.
#[derive(Clone, Debug, Default)]
pub struct Variables {
    pub workspace_folder: PathBuf,
    /// The file in the active editor.
    pub file: Option<PathBuf>,
    /// The cursor's line there, 1-based.
    pub line: Option<usize>,
    pub selected_text: Option<String>,
    /// The user's settings, for `${config:...}`.
    pub settings: Map<String, Value>,
    /// The answers to the questions asked, by the question's id.
    pub inputs: BTreeMap<String, String>,
    /// The process picked for `${command:pickProcess}`.
    pub process: Option<u32>,
    /// The label of the task Run Build Task starts, if there is one.
    pub default_build_task: Option<String>,
    /// What extensions answered for `${command:name}`, by the name.
    pub commands: BTreeMap<String, String>,
}

/// A question a configuration asks when it starts.
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub id: String,
    pub description: String,
    pub default: Option<String>,
    pub kind: InputKind,
}

#[derive(Clone, Debug, PartialEq)]
pub enum InputKind {
    Text {
        password: bool,
    },
    /// Choices: what is shown and what it stands for.
    Pick(Vec<(String, String)>),
    /// A kind that cannot be asked here, and why.
    Unsupported(String),
}

/// Reads the `"inputs"` list of launch.json or tasks.json. Entries without an id are
/// left out: nothing could refer to them.
pub fn inputs(root: &Map<String, Value>) -> Vec<Input> {
    let Some(list) = root.get("inputs").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .take(MAX_INPUTS)
        .filter_map(|item| {
            let text = |key: &str| item.get(key).and_then(Value::as_str).map(str::to_owned);
            let id = text("id")?;
            let kind = match item.get("type").and_then(Value::as_str) {
                Some("promptString") => InputKind::Text {
                    password: item.get("password").and_then(Value::as_bool) == Some(true),
                },
                Some("pickString") => InputKind::Pick(choices(item)),
                Some(other) => InputKind::Unsupported(format!(
                    "\"{other}\" questions need a VS Code extension's command"
                )),
                None => InputKind::Unsupported("its \"type\" is missing".into()),
            };
            Some(Input {
                description: text("description").unwrap_or_else(|| id.clone()),
                default: text("default"),
                id,
                kind,
            })
        })
        .collect()
}

fn choices(item: &Value) -> Vec<(String, String)> {
    let options = item.get("options").and_then(Value::as_array);
    options
        .into_iter()
        .flatten()
        .take(MAX_CHOICES)
        .filter_map(|option| match option {
            Value::String(s) => Some((s.clone(), s.clone())),
            Value::Object(o) => {
                let value = o.get("value")?.as_str()?.to_owned();
                let label = o.get("label").and_then(Value::as_str);
                Some((label.map_or_else(|| value.clone(), str::to_owned), value))
            }
            _ => None,
        })
        .collect()
}

/// The ids of the questions `text` needs answered, added to `found` once each.
pub fn needed_inputs(text: &str, found: &mut Vec<String>) {
    for piece in pieces(text).flatten() {
        if let Piece::Variable(name) = piece
            && let Some(id) = name.strip_prefix("input:")
            && !found.iter().any(|f| f == id)
        {
            found.push(id.to_owned());
        }
    }
}

/// [`needed_inputs`] for every string inside `value`.
pub fn needed_inputs_in(value: &Value, found: &mut Vec<String>) {
    match value {
        Value::String(s) => needed_inputs(s, found),
        Value::Array(items) => items.iter().for_each(|v| needed_inputs_in(v, found)),
        Value::Object(map) => map.values().for_each(|v| needed_inputs_in(v, found)),
        _ => {}
    }
}

/// Whether `name` is VS Code's command, or one of its extensions', that asks for a
/// running process.
fn picks_process(name: &str) -> bool {
    let Some(command) = name.strip_prefix("command:") else {
        return false;
    };
    let last = command.rsplit('.').next().unwrap_or(command);
    matches!(
        last.to_ascii_lowercase().as_str(),
        "pickprocess" | "pickmyprocess" | "picknativeprocess" | "picknodeprocess"
    )
}

/// The names of the `${command:...}` variables inside `value` that something else than
/// the process picker has to answer, added to `found` once each, at most `most`.
pub fn needed_commands_in(value: &Value, found: &mut Vec<String>, most: usize) {
    match value {
        Value::String(s) => {
            for piece in pieces(s).flatten() {
                if let Piece::Variable(name) = piece
                    && !picks_process(name)
                    && let Some(command) = name.strip_prefix("command:")
                    && !found.iter().any(|f| f == command)
                    && found.len() < most
                {
                    found.push(command.to_owned());
                }
            }
        }
        Value::Array(items) => items
            .iter()
            .for_each(|v| needed_commands_in(v, found, most)),
        Value::Object(map) => map
            .values()
            .for_each(|v| needed_commands_in(v, found, most)),
        _ => {}
    }
}

/// Whether a string inside `value` asks for a running process.
pub fn needs_process(value: &Value) -> bool {
    match value {
        Value::String(s) => (pieces(s).flatten())
            .any(|piece| matches!(piece, Piece::Variable(name) if picks_process(name))),
        Value::Array(items) => items.iter().any(needs_process),
        Value::Object(map) => map.values().any(needs_process),
        _ => false,
    }
}

/// Replaces the variables in every string inside `value`. A string that is nothing but
/// a picked process becomes its number, as debuggers want it.
pub fn resolve(value: &mut Value, vars: &Variables) -> Result<(), String> {
    match value {
        Value::String(s) => {
            let only = s.strip_prefix("${").and_then(|s| s.strip_suffix('}'));
            if let Some(pid) = vars.process
                && only.is_some_and(picks_process)
            {
                *value = pid.into();
                return Ok(());
            }
            if s.contains("${") {
                *s = substitute(s, vars)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                resolve(item, vars)?;
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                resolve(item, vars)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Replaces each `${name}` in `text`, in one pass: a value is never expanded again.
pub fn substitute(text: &str, vars: &Variables) -> Result<String, String> {
    substitute_checked(text, vars, |_, _, _| Ok(()))
}

/// [`substitute`], asking `check` about each value before it goes in: it gets the text
/// before it, the variable's name and the value.
pub fn substitute_checked(
    text: &str,
    vars: &Variables,
    check: impl Fn(&str, &str, &str) -> Result<(), String>,
) -> Result<String, String> {
    let mut out = String::with_capacity(text.len());
    for piece in pieces(text) {
        match piece? {
            Piece::Text(s) => out.push_str(s),
            Piece::Variable(name) => {
                let value = variable(name, vars)?;
                check(&out, name, &value)?;
                out.push_str(&value);
            }
        }
        if out.len() > MAX_RESOLVED_BYTES {
            return Err("a value in the configuration is too long once resolved".into());
        }
    }
    Ok(out)
}

pub(crate) enum Piece<'a> {
    Text(&'a str),
    Variable(&'a str),
}

/// `text` as its literal parts and variables; ends after an error (a `${` that is not
/// closed).
pub(crate) fn pieces(text: &str) -> impl Iterator<Item = Result<Piece<'_>, String>> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let open = rest.find("${").unwrap_or(rest.len());
        if open > 0 {
            let (literal, after) = rest.split_at(open);
            rest = after;
            return Some(Ok(Piece::Text(literal)));
        }
        let Some(close) = rest.find('}') else {
            rest = "";
            return Some(Err(format!("\"{text}\" has a \"${{\" without its \"}}\"")));
        };
        let name = &rest[2..close];
        rest = &rest[close + 1..];
        Some(Ok(Piece::Variable(name)))
    })
}

fn variable(name: &str, vars: &Variables) -> Result<String, String> {
    let path = |p: &Path| p.to_string_lossy().into_owned();
    let name_of = |p: &Path| {
        p.file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
    };
    let file = || {
        vars.file
            .as_deref()
            .ok_or_else(|| format!("${{{name}}} needs a file open in the editor"))
    };
    let folder = &vars.workspace_folder;
    let relative = |p: &Path| p.strip_prefix(folder).unwrap_or(p).to_path_buf();
    Ok(match name {
        "workspaceFolder" | "workspaceRoot" | "cwd" | "fileWorkspaceFolder" => path(folder),
        "workspaceFolderBasename" => name_of(folder),
        "file" => path(file()?),
        "fileBasename" => name_of(file()?),
        "fileBasenameNoExtension" => file()?
            .file_stem()
            .map_or_else(String::new, |s| s.to_string_lossy().into_owned()),
        "fileExtname" => file()?
            .extension()
            .map_or_else(String::new, |e| format!(".{}", e.to_string_lossy())),
        "fileDirname" => file()?.parent().map(path).unwrap_or_default(),
        "fileDirnameBasename" => file()?.parent().map(name_of).unwrap_or_default(),
        "relativeFile" => path(&relative(file()?)),
        "relativeFileDirname" => match relative(file()?).parent() {
            Some(p) if !p.as_os_str().is_empty() => path(p),
            _ => ".".into(),
        },
        "lineNumber" => vars
            .line
            .ok_or_else(|| format!("${{{name}}} needs a file open in the editor"))?
            .to_string(),
        "selectedText" => vars.selected_text.clone().unwrap_or_default(),
        "pathSeparator" | "/" => std::path::MAIN_SEPARATOR.to_string(),
        "defaultBuildTask" => vars
            .default_build_task
            .clone()
            .ok_or("${defaultBuildTask}: no task is the default build task")?,
        "userHome" => dirs::home_dir()
            .map(|h| path(&h))
            .ok_or("the home folder is not known")?,
        _ => match name.split_once(':') {
            Some(("env", var)) => std::env::var(var).unwrap_or_default(),
            Some(("config", key)) => setting(&vars.settings, key)?,
            Some(("input", id)) => vars
                .inputs
                .get(id)
                .cloned()
                .ok_or_else(|| format!("${{{name}}}: \"inputs\" has no question \"{id}\""))?,
            Some(("command", _)) if picks_process(name) => (vars.process)
                .ok_or_else(|| format!("${{{name}}} is only asked when debugging starts"))?
                .to_string(),
            Some(("command", command)) => match vars.commands.get(command) {
                Some(value) => value.clone(),
                None => {
                    return Err(format!(
                        "${{{name}}}: no extension that runs here answers this command"
                    ));
                }
            },
            _ => return Err(format!("${{{name}}} is not a known variable")),
        },
    })
}

/// A setting by its name, whole (`"a.b": 1`) or nested (`"a": {"b": 1}`).
fn setting(settings: &Map<String, Value>, key: &str) -> Result<String, String> {
    let nested = || {
        let mut parts = key.split('.');
        let first = settings.get(parts.next()?)?;
        parts.try_fold(first, |value, part| value.get(part))
    };
    match settings.get(key).or_else(nested) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(Value::Number(n)) => Ok(n.to_string()),
        Some(Value::Bool(b)) => Ok(b.to_string()),
        Some(_) => Err(format!("${{config:{key}}}: that setting is not plain text")),
        None => Err(format!("${{config:{key}}}: that setting is not set")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn vars() -> Variables {
        let folder = std::env::temp_dir().join("proj");
        Variables {
            file: Some(folder.join("src").join("main.py")),
            workspace_folder: folder,
            line: Some(7),
            selected_text: Some("${file}".into()),
            ..Variables::default()
        }
    }

    #[test]
    fn a_picked_process_is_a_number() {
        let mut body = json!({"processId": "${command:pickProcess}",
            "deep": ["pid ${command:extension.js-debug.PickNodeProcess}"]});
        assert!(needs_process(&body));
        assert!(!needs_process(
            &json!({"a": "${command:other}", "b": "pickProcess"})
        ));
        let nobody = resolve(&mut body.clone(), &vars()).unwrap_err();
        assert!(nobody.contains("when debugging starts"), "{nobody}");
        let picked = Variables {
            process: Some(42),
            ..vars()
        };
        resolve(&mut body, &picked).unwrap();
        assert_eq!(body, json!({"processId": 42, "deep": ["pid 42"]}));
    }

    #[test]
    fn commands_of_extensions_are_answered_before() {
        let body = json!({"a": "${command:PickPort} ${command:pickProcess}",
            "b": ["${command:ext.cmd}", "${command:PickPort}"], "c": "${env:X}"});
        let mut found = Vec::new();
        needed_commands_in(&body, &mut found, 10);
        assert_eq!(found, ["PickPort", "ext.cmd"]);
        let mut few = Vec::new();
        needed_commands_in(&body, &mut few, 1);
        assert_eq!(few, ["PickPort"]);
        let mut vars = vars();
        vars.commands.insert("PickPort".into(), "${file}".into());
        // An answer is text, never expanded again.
        assert_eq!(
            substitute("[${command:PickPort}]", &vars).unwrap(),
            "[${file}]"
        );
        assert!(substitute("${command:ext.cmd}", &vars).is_err());
    }

    #[test]
    fn variables_are_resolved_once_and_unknown_ones_refused() {
        let vars = vars();
        let sep = std::path::MAIN_SEPARATOR;
        let ok = |text: &str| substitute(text, &vars).unwrap();
        let error = |text: &str| substitute(text, &vars).unwrap_err();
        assert_eq!(
            ok("${fileBasenameNoExtension}${fileExtname}:${lineNumber}"),
            "main.py:7"
        );
        assert_eq!(ok("${relativeFile}"), format!("src{sep}main.py"));
        assert_eq!(ok("${workspaceFolderBasename}"), "proj");
        // A value that looks like a variable is not expanded again.
        assert_eq!(ok("[${selectedText}]"), "[${file}]");
        assert!(error("${command:pick}").contains("no extension"));
        assert!(error("${input:pick}").contains("no question"));
        assert!(error("${nope}").contains("not a known"));
        assert!(error("${nope:x}").contains("not a known"));
        assert!(error("${defaultBuildTask}").contains("no task"));
        assert!(error("${file").contains("without its"));
        assert_eq!(ok("plain $ {x}"), "plain $ {x}");
        let no_file = Variables::default();
        assert!(
            substitute("${file}", &no_file)
                .unwrap_err()
                .contains("needs a file")
        );
    }

    #[test]
    fn settings_and_answers_are_filled_in() {
        let mut vars = vars();
        vars.settings = json!({"a.b": "whole", "c": {"d": 5}, "list": [1]})
            .as_object()
            .unwrap()
            .clone();
        vars.inputs.insert("port".into(), "80".into());
        assert_eq!(
            substitute("${config:a.b} ${config:c.d} ${input:port}", &vars).unwrap(),
            "whole 5 80"
        );
        assert!(substitute("${config:list}", &vars).is_err());
        assert!(substitute("${config:none.x}", &vars).is_err());
    }

    #[test]
    fn questions_are_read_and_found_once() {
        let root = json!({"inputs": [
            {"id": "name", "type": "promptString", "description": "Who?", "default": "me"},
            {"id": "key", "type": "promptString", "password": true},
            {"id": "env", "type": "pickString", "options": ["dev", {"label": "Live", "value": "prod"}, 3]},
            {"id": "x", "type": "command", "command": "ext.pick"},
            {"type": "promptString"},
        ]});
        let inputs = inputs(root.as_object().unwrap());
        assert_eq!(inputs.len(), 4);
        assert_eq!(inputs[0].description, "Who?");
        assert_eq!(inputs[0].default.as_deref(), Some("me"));
        assert_eq!(inputs[1].kind, InputKind::Text { password: true });
        assert_eq!(
            inputs[2].kind,
            InputKind::Pick(vec![
                ("dev".into(), "dev".into()),
                ("Live".into(), "prod".into())
            ])
        );
        assert!(matches!(inputs[3].kind, InputKind::Unsupported(_)));

        let mut found = Vec::new();
        needed_inputs_in(
            &json!({"a": ["${input:x} ${input:y}", {"b": "${input:x}"}], "c": "${file} ${input:"}),
            &mut found,
        );
        assert_eq!(found, ["x", "y"]);
    }
}
