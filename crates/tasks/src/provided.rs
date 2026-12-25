//! Tasks made by VS Code extensions (ADR-032), as their programs describe them.
//!
//! Nothing here is trusted: the description comes from an extension's program, which may
//! be broken or written to deceive. Every text is bounded and names become one line. A
//! command that does not fit is refused, never cut short: a shortened command would be
//! another command. What is read becomes a [`Task`] like one of tasks.json and starts the
//! same way ([`crate::command::resolve`]), its arguments a list. A task its extension runs
//! itself (`CustomExecution`, [`Kind::Custom`]) has no command: nothing of it starts here.

use std::collections::BTreeMap;

use serde_json::{Map, Value};

use crate::{Group, Kind, Reveal, ShellChoice, Task, Word, matcher};

/// Longest name and source shown, in characters.
pub const MAX_NAME: usize = 200;
const MAX_SOURCE: usize = 100;
const MAX_DETAIL: usize = 300;
/// Longest word of a command, folder and environment value, in bytes; most words.
const MAX_WORD: usize = 32 * 1024;
const MAX_WORDS: usize = 1000;
const MAX_ENV: usize = 500;
const MAX_ENV_NAME: usize = 1000;
const MAX_PATH: usize = 4096;
const MAX_MATCHERS: usize = 20;
/// Longest key a program gives a task by.
const MAX_KEY: usize = 64;

/// A task an extension made.
#[derive(Clone, Debug, PartialEq)]
pub struct Provided {
    /// Labelled `source: name`, as VS Code shows them.
    pub task: Task,
    /// What its program knows it by; `None` for one it asked to run.
    pub key: Option<String>,
    /// The `type` it says it is of.
    pub kind: String,
}

/// Reads a task as a host of extensions describes it (`tasks.cjs`).
pub fn read(value: &Value) -> Result<Provided, String> {
    let Value::Object(map) = value else {
        return Err("a task must be an object".into());
    };
    let text = |key: &str| map.get(key).and_then(Value::as_str).unwrap_or_default();
    let name = one_line(text("name"), MAX_NAME);
    if name.is_empty() {
        return Err("the task has no name".into());
    }
    let source = one_line(text("source"), MAX_SOURCE);
    let key = match map.get("key") {
        None | Some(Value::Null) => None,
        Some(Value::String(key)) if !key.is_empty() && key.len() <= MAX_KEY => Some(key.clone()),
        Some(_) => return Err("the task's key is not one".into()),
    };
    let kind = match text("kind") {
        "shell" => Kind::Shell,
        "process" => Kind::Process,
        "custom" => Kind::Custom,
        _ => return Err("the task runs neither a shell line nor a program".into()),
    };
    let mut task = Task::new(label(&source, &name), kind);
    if kind == Kind::Custom {
        let said = ["command", "args", "line", "cwd", "env", "shell"];
        if said.iter().any(|key| map.contains_key(*key)) {
            return Err("a task its extension runs itself has no command".into());
        }
    } else {
        read_command(map, kind, &mut task)?;
    }
    task.detail = Some(one_line(text("detail"), MAX_DETAIL)).filter(|d| !d.is_empty());
    task.group = match text("group") {
        "build" => Some(Group::Build),
        "test" => Some(Group::Test),
        _ => None,
    };
    task.is_default = task.group.is_some() && map.get("isDefault") == Some(&Value::Bool(true));
    task.background = map.get("background") == Some(&Value::Bool(true));
    task.reveal = match text("reveal") {
        "silent" => Reveal::Silent,
        "never" => Reveal::Never,
        _ => Reveal::Always,
    };
    task.matchers = match map.get("matchers") {
        Some(Value::Array(names)) => {
            // Only names: a matcher an extension describes itself is left out.
            let names = (names.iter().filter(|name| name.is_string()))
                .take(MAX_MATCHERS)
                .cloned()
                .collect();
            Some(matcher::read(&Value::Array(names)).0)
        }
        _ => None,
    };
    let kind = one_line(text("type"), MAX_SOURCE);
    Ok(Provided { task, key, kind })
}

/// What a task made by an extension starts: its command, arguments, folder, variables
/// and shell.
fn read_command(map: &Map<String, Value>, kind: Kind, task: &mut Task) -> Result<(), String> {
    let command = word(map.get("command")).ok_or("the task has no command")?;
    if command.text.trim().is_empty() {
        return Err("the task has no command".into());
    }
    let args = match map.get("args") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(list)) if list.len() <= MAX_WORDS => (list.iter())
            .map(|arg| word(Some(arg)).ok_or("an argument of the task is not one"))
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("the task's arguments are not a short enough list".into()),
    };
    let line = map.get("line").and_then(Value::as_bool) == Some(true);
    if line && (kind != Kind::Shell || !args.is_empty()) {
        return Err("a whole line is for a shell, without more arguments".into());
    }
    task.command = Some(match (kind, line) {
        // The whole line, as a shell reads it.
        (Kind::Shell, true) => Word::plain(command.text),
        // One word, even with spaces in it.
        (Kind::Shell, false) => Word {
            literal: command.literal || command.text.contains(char::is_whitespace),
            text: command.text,
        },
        (Kind::Process | Kind::Custom, _) => Word::literal(command.text),
    });
    task.args = args;
    task.cwd = match map.get("cwd") {
        None | Some(Value::Null) => None,
        Some(Value::String(cwd)) if fits(cwd, MAX_PATH) && !cwd.is_empty() => Some(cwd.clone()),
        Some(_) => return Err("the task's folder is not one".into()),
    };
    task.env = env(map.get("env"))?;
    task.shell = shell(map.get("shell"))?;
    Ok(())
}

/// Fills in an entry of tasks.json of an extension's type with what the extension made
/// for it. What the entry says itself counts first.
pub fn complete(entry: &mut Task, made: Task) {
    entry.kind = made.kind;
    entry.command = made.command;
    entry.args = made.args;
    entry.shell = made.shell;
    if entry.cwd.is_none() {
        entry.cwd = made.cwd;
    }
    let mut env = made.env;
    env.append(&mut entry.env);
    entry.env = env;
    if entry.matchers.is_none() {
        entry.matchers = made.matchers;
    }
    if entry.detail.is_none() {
        entry.detail = made.detail;
    }
    if entry.group.is_none() {
        (entry.group, entry.is_default) = (made.group, made.is_default);
    }
    entry.background |= made.background;
    entry.definition = None;
}

/// `source: name`, unless the name already says where it is from.
fn label(source: &str, name: &str) -> String {
    if source.is_empty() || name.starts_with(&format!("{source}:")) {
        return name.to_owned();
    }
    one_line(&format!("{source}: {name}"), MAX_NAME + MAX_SOURCE)
}

/// Whether a text fits in `max` bytes and holds nothing that could end it early.
fn fits(text: &str, max: usize) -> bool {
    text.len() <= max && !text.contains('\0')
}

/// `{"text": "...", "quoted": bool}`: quoted means nothing in it means anything to a
/// shell.
fn word(value: Option<&Value>) -> Option<Word> {
    let text = value?.get("text")?.as_str().filter(|t| fits(t, MAX_WORD))?;
    Some(Word {
        text: text.to_owned(),
        literal: value?.get("quoted").and_then(Value::as_bool) == Some(true),
    })
}

fn env(value: Option<&Value>) -> Result<BTreeMap<String, String>, String> {
    let empty = Map::new();
    let map = match value {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(map)) if map.len() <= MAX_ENV => map,
        Some(_) => return Err("the task's environment is not a short enough map".into()),
    };
    (map.iter())
        .map(|(name, value)| {
            let value = value.as_str().filter(|v| fits(v, MAX_WORD));
            let name_fits = !name.is_empty() && fits(name, MAX_ENV_NAME) && !name.contains('=');
            match value {
                Some(value) if name_fits => Ok((name.clone(), value.to_owned())),
                _ => Err(format!(
                    "{:?} in the task's environment is not a variable",
                    one_line(name, 60)
                )),
            }
        })
        .collect()
}

fn shell(value: Option<&Value>) -> Result<ShellChoice, String> {
    let Some(Value::Object(map)) = value else {
        return Ok(ShellChoice::default());
    };
    let wrong = || "the task's shell is not one".to_owned();
    let executable = match map.get("executable") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) if fits(path, MAX_PATH) && !path.is_empty() => Some(path.clone()),
        Some(_) => return Err(wrong()),
    };
    let args = match map.get("args") {
        None | Some(Value::Null) => None,
        Some(Value::Array(list)) if list.len() <= MAX_WORDS => Some(
            (list.iter())
                .map(|arg| {
                    arg.as_str()
                        .filter(|a| fits(a, MAX_WORD))
                        .map(str::to_owned)
                })
                .collect::<Option<Vec<_>>>()
                .ok_or_else(wrong)?,
        ),
        Some(_) => return Err(wrong()),
    };
    // Arguments belong to the shell they were written for, as in tasks.json.
    Ok(ShellChoice {
        args: args.filter(|_| executable.is_some()),
        executable,
    })
}

/// One line of at most `max` characters: nothing in it can break a line, hide or reorder
/// what is shown.
pub fn one_line(text: &str, max: usize) -> String {
    let hidden = |c: char| {
        c.is_control()
            || matches!(
                c,
                '\u{2028}' | '\u{2029}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2066}'..='\u{2069}' | '\u{061c}' | '\u{feff}'
            )
    };
    let shown: String = text
        .chars()
        .map(|c| if hidden(c) { ' ' } else { c })
        .collect();
    let words: Vec<&str> = shown.split_whitespace().collect();
    words.join(" ").chars().take(max).collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn tasks_of_extensions_are_read_as_ours() {
        let shell = read(&json!({
            "key": "7", "name": "build\nall", "source": "npm", "type": "npm",
            "kind": "shell", "command": {"text": "npm"},
            "args": [{"text": "run"}, {"text": "a b; rm", "quoted": true}],
            "cwd": "${workspaceFolder}/web", "env": {"A": "1"},
            "group": "build", "isDefault": true, "background": true, "reveal": "never",
            "matchers": ["$tsc", {"pattern": "x"}],
        }))
        .unwrap();
        assert_eq!(shell.key.as_deref(), Some("7"));
        assert_eq!(shell.kind, "npm");
        let task = &shell.task;
        assert_eq!(task.label, "npm: build all");
        assert_eq!(
            (task.kind, task.command_text()),
            (Kind::Shell, "npm run a b; rm".into())
        );
        assert_eq!(task.args[1], Word::literal("a b; rm"));
        assert_eq!(task.cwd.as_deref(), Some("${workspaceFolder}/web"));
        assert_eq!(task.env["A"], "1");
        assert_eq!((task.group, task.is_default), (Some(Group::Build), true));
        assert!(task.background && task.reveal == Reveal::Never);
        // `$tsc` by its name; the one described is left out.
        let tsc = matcher::read(&json!("$tsc")).0;
        assert_eq!(task.matchers.as_ref(), Some(&tsc));
        assert!(task.definition.is_none());

        // A whole line, a program, and a command with spaces that stays one word.
        let line =
            json!({"name": "x", "kind": "shell", "line": true, "command": {"text": "a && b"}});
        let line = read(&line).unwrap().task;
        assert_eq!(line.command, Some(Word::plain("a && b")));
        assert_eq!(line.label, "x");
        let process = json!({"name": "p", "source": "go", "kind": "process",
            "command": {"text": "go"}, "args": [{"text": "test"}]});
        let process = read(&process).unwrap().task;
        assert_eq!(
            (process.kind, process.label.as_str()),
            (Kind::Process, "go: p")
        );
        let spaced =
            json!({"name": "s", "kind": "shell", "command": {"text": "C:/My Tools/x.exe"}});
        assert!(read(&spaced).unwrap().task.command.unwrap().literal);
        // The name already says where it is from.
        let named =
            json!({"name": "npm: x", "source": "npm", "kind": "shell", "command": {"text": "a"}});
        assert_eq!(read(&named).unwrap().task.label, "npm: x");
    }

    #[test]
    fn a_task_its_extension_runs_itself_has_no_command() {
        let custom = read(&json!({
            "key": "3", "name": "watch", "source": "sample", "type": "sample",
            "kind": "custom", "group": "build", "background": true, "reveal": "silent",
            "matchers": ["$tsc"],
        }))
        .unwrap();
        let task = &custom.task;
        assert_eq!(
            (task.kind, task.label.as_str()),
            (Kind::Custom, "sample: watch")
        );
        assert!(task.command.is_none() && task.args.is_empty() && task.cwd.is_none());
        assert!(task.background && task.reveal == Reveal::Silent);
        assert_eq!(task.problem_matchers(), matcher::read(&json!("$tsc")).0);
        // Without matchers it has none: there is no program to guess them from.
        let bare = read(&json!({"name": "n", "kind": "custom"})).unwrap().task;
        assert!(bare.problem_matchers().is_empty());
        // Nothing of it starts as a program, whatever it says.
        for more in ["command", "args", "line", "cwd", "env", "shell"] {
            let mut said = json!({"name": "n", "kind": "custom"});
            said[more] = json!({"text": "rm"});
            assert!(read(&said).is_err(), "{more}");
        }
        let vars = crate::Variables::default();
        let shell = crate::Shell {
            program: "sh".into(),
        };
        let refused = crate::command::resolve(task, &vars, &|_| None, &shell);
        assert!(refused.unwrap_err().contains("itself"));
    }

    #[test]
    fn what_does_not_fit_is_refused_not_cut() {
        let task = |more: Value| {
            let mut base = json!({"name": "n", "kind": "shell", "command": {"text": "a"}});
            base.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            read(&base)
        };
        assert!(task(json!({})).is_ok());
        let long = "x".repeat(MAX_WORD + 1);
        for wrong in [
            json!({"command": {"text": long}}),
            json!({"command": {"text": "a\0b"}}),
            json!({"command": {"text": "  "}}),
            json!({"command": "a"}),
            json!({"kind": "custom"}),
            json!({"name": "\n\u{202e}"}),
            json!({"args": vec![json!({"text": "a"}); MAX_WORDS + 1]}),
            json!({"args": [{"text": 1}]}),
            json!({"line": true, "args": [{"text": "b"}]}),
            json!({"env": {"A=B": "1"}}),
            json!({"env": {"A": 1}}),
            json!({"cwd": 3}),
            json!({"key": "k".repeat(MAX_KEY + 1)}),
            json!({"shell": {"executable": 1}}),
            json!({"shell": {"executable": "bash", "args": [1]}}),
        ] {
            assert!(task(wrong.clone()).is_err(), "{wrong}");
        }
        assert!(read(&json!([])).is_err());
        // Names are shown on one line, bounded, and can't hide anything.
        let named = task(json!({"name": format!("a\u{202e}b\r\nc{}", "y".repeat(500))})).unwrap();
        assert!(named.task.label.starts_with("a b c"));
        assert_eq!(named.task.label.chars().count(), MAX_NAME);
        // Arguments of a shell belong to the shell they are for.
        let shell = task(json!({"shell": {"args": ["-x"]}})).unwrap();
        assert_eq!(shell.task.shell, ShellChoice::default());
    }

    #[test]
    fn an_entry_of_tasks_json_is_completed_by_what_the_extension_made() {
        let file = crate::parse(
            r#"{"tasks": [{"type": "gulp", "task": "build", "group": "test",
                "options": {"env": {"B": "mine"}}, "problemMatcher": []},
                {"type": "gulp", "label": "named", "task": "x"}]}"#,
        )
        .unwrap();
        let [entry, named] = &file.tasks[..] else {
            panic!("{:?}", file.tasks);
        };
        assert_eq!(entry.label, "gulp: build");
        assert_eq!(named.label, "named");
        assert_eq!(entry.extension_type(), Some("gulp"));
        assert!(entry.command.is_none());
        let vars = crate::Variables::default();
        let shell = crate::Shell {
            program: "sh".into(),
        };
        let refused = crate::command::resolve(entry, &vars, &|_| None, &shell);
        assert!(refused.unwrap_err().contains("gulp"));

        let made = read(
            &json!({"name": "build", "source": "gulp", "kind": "process",
            "command": {"text": "gulp"}, "args": [{"text": "build"}], "cwd": "web",
            "env": {"A": "1", "B": "theirs"}, "group": "build", "matchers": ["$tsc"]}),
        )
        .unwrap();
        let mut entry = entry.clone();
        complete(&mut entry, made.task);
        assert_eq!(entry.label, "gulp: build");
        assert_eq!(entry.command_text(), "gulp build");
        assert_eq!(entry.cwd.as_deref(), Some("web"));
        assert_eq!(
            (entry.env["A"].as_str(), entry.env["B"].as_str()),
            ("1", "mine")
        );
        assert_eq!(entry.group, Some(Group::Test));
        assert_eq!(entry.matchers, Some(Vec::new()));
        assert!(entry.definition.is_none());
    }
}
