//! Tasks: tasks.json in VS Code's format, so existing projects work as they are, and
//! the tasks a project has by itself (Cargo, npm scripts, Make and so on).
//!
//! - [`parse`]: tasks.json. It comes with the folder and names programs to run, so it
//!   is untrusted: the workbench reads it only in trusted folders, and runs something
//!   from it only when the user asks. Its size and number of tasks are bounded.
//! - [`detect`]: tasks for the project files found in the folder.
//! - [`order`]: a task and the ones it depends on, in the order they run.
//! - [`command`]: the program a task starts, with its arguments as a list.
//! - [`matcher`]: the errors and warnings in what a task prints.
//! - [`variables`]: the `${...}` in all of these (and in launch.json).
//! - [`provided`]: tasks made by VS Code extensions, which are not trusted at all.

pub mod command;
pub mod detect;
pub mod matcher;
pub mod order;
pub mod provided;
pub mod variables;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

pub use command::{Shell, Start};
pub use variables::Variables;

/// Largest tasks.json read.
pub const MAX_TASKS_BYTES: u64 = 1024 * 1024;
/// Most tasks listed from one file.
pub const MAX_TASKS: usize = 500;

/// Where tasks.json lives in a folder.
pub fn tasks_json_path(folder: &Path) -> PathBuf {
    folder.join(".vscode").join("tasks.json")
}

/// The key of this system's overrides in launch.json and tasks.json.
pub fn os_key() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "osx"
    } else {
        "linux"
    }
}

/// A word of a command, and whether it is to be taken as it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    /// The file asked for quoting: nothing in it means anything to a shell.
    pub literal: bool,
}

impl Word {
    fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            literal: false,
        }
    }

    pub(crate) fn literal(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            literal: true,
        }
    }
}

/// How a task's command is started.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A program with its arguments.
    Process,
    /// A line for a shell. One a shell adds nothing to is started like a program.
    Shell,
    /// Run by the VS Code extension that made it (`CustomExecution`): no program starts,
    /// the extension writes what its terminal shows. See ADR-046.
    Custom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Build,
    Test,
}

/// When a task's terminal is brought up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Reveal {
    #[default]
    Always,
    /// Only if the task fails.
    Silent,
    Never,
}

/// A shell named by the file instead of the user's own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellChoice {
    pub executable: Option<String>,
    pub args: Option<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Task {
    pub label: String,
    /// Where it comes from when not from tasks.json ("cargo", "npm").
    pub source: Option<&'static str>,
    pub detail: Option<String>,
    pub kind: Kind,
    /// `None` for a task that only runs others.
    pub command: Option<Word>,
    pub args: Vec<Word>,
    /// The folder to run in, as written.
    pub cwd: Option<String>,
    pub env: BTreeMap<String, String>,
    pub shell: ShellChoice,
    pub group: Option<Group>,
    /// It is its group's default.
    pub is_default: bool,
    pub depends_on: Vec<String>,
    /// The tasks it depends on run one after another instead of all at once.
    pub in_sequence: bool,
    /// It keeps running (a watcher): what depends on it does not wait for its end.
    pub background: bool,
    pub reveal: Reveal,
    /// Left out of lists: only other tasks use it.
    pub hidden: bool,
    /// Finds the problems in its output. `None` when the file says nothing about it.
    pub matchers: Option<Vec<matcher::Matcher>>,
    /// An entry of tasks.json whose `type` is none of ours: as written, `type` included.
    /// A VS Code extension makes such tasks; until it has filled in what to run (see
    /// [`provided::complete`]), the task runs nothing and [`command::resolve`] refuses it.
    pub definition: Option<Map<String, Value>>,
}

impl Task {
    fn new(label: impl Into<String>, kind: Kind) -> Self {
        Self {
            label: label.into(),
            source: None,
            detail: None,
            kind,
            command: None,
            args: Vec::new(),
            cwd: None,
            env: BTreeMap::new(),
            shell: ShellChoice::default(),
            group: None,
            is_default: false,
            depends_on: Vec::new(),
            in_sequence: false,
            background: false,
            reveal: Reveal::default(),
            hidden: false,
            matchers: None,
            definition: None,
        }
    }

    /// The `type` of a task an extension has yet to fill in.
    pub fn extension_type(&self) -> Option<&str> {
        self.definition.as_ref()?.get("type")?.as_str()
    }

    /// What finds the problems in its output: as the file says, or else what its
    /// program is known to print.
    pub fn problem_matchers(&self) -> Vec<matcher::Matcher> {
        match (&self.matchers, &self.command) {
            (Some(matchers), _) => matchers.clone(),
            (None, Some(command)) => {
                let program = match self.kind {
                    Kind::Process => command.text.as_str(),
                    // The whole line may be the command.
                    Kind::Shell => command.text.split_whitespace().next().unwrap_or_default(),
                    Kind::Custom => return Vec::new(),
                };
                matcher::for_program(program)
            }
            (None, None) => Vec::new(),
        }
    }

    /// The command as it is shown in a list.
    pub fn command_text(&self) -> String {
        let mut text = String::new();
        for word in self.command.iter().chain(&self.args) {
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(&word.text);
        }
        text
    }

    /// The questions its strings need answered.
    pub fn needed_inputs(&self, found: &mut Vec<String>) {
        let words = self.command.iter().chain(&self.args).map(|w| &w.text);
        let shell = self.shell.executable.iter();
        let shell = shell.chain(self.shell.args.iter().flatten());
        for text in words.chain(&self.cwd).chain(self.env.values()).chain(shell) {
            variables::needed_inputs(text, found);
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TasksFile {
    pub tasks: Vec<Task>,
    pub inputs: Vec<variables::Input>,
    /// Entries that were skipped, and why.
    pub problems: Vec<String>,
}

/// Reads tasks.json's text (JSON with comments and trailing commas).
pub fn parse(text: &str) -> Result<TasksFile, String> {
    let root: Value =
        settings::jsonc::parse(text).map_err(|e| format!("tasks.json is not valid: {e}"))?;
    let Value::Object(root) = root else {
        return Err("tasks.json must hold an object".into());
    };
    let root = with_os_overrides(root, os_key());
    let mut file = TasksFile {
        inputs: variables::inputs(&root),
        ..TasksFile::default()
    };
    let list = match root.get("tasks") {
        None => return Ok(file),
        Some(Value::Array(list)) => list,
        Some(_) => return Err("\"tasks\" in tasks.json must be a list".into()),
    };
    for (i, item) in list.iter().enumerate() {
        if file.tasks.len() == MAX_TASKS {
            file.problems
                .push(format!("Only the first {MAX_TASKS} tasks are listed."));
            break;
        }
        match task_from(item, &root, os_key()) {
            Ok(task) if file.tasks.iter().any(|t| t.label == task.label) => {
                file.problems
                    .push(format!("There are several tasks named “{}”.", task.label));
            }
            Ok(mut task) => {
                if let Some(value) = item.get("problemMatcher").or(root.get("problemMatcher")) {
                    let (matchers, problems) = matcher::read(value);
                    let label = &task.label;
                    (file.problems).extend(problems.iter().map(|p| format!("“{label}”: {p}")));
                    task.matchers = Some(matchers);
                }
                file.tasks.push(task)
            }
            Err(problem) => file.problems.push(format!("Task {}: {problem}", i + 1)),
        }
    }
    Ok(file)
}

/// `map` with this system's section merged over it, options key by key.
fn with_os_overrides(mut map: Map<String, Value>, os: &str) -> Map<String, Value> {
    for key in ["windows", "osx", "linux"] {
        if let Some(Value::Object(over)) = map.remove(key)
            && key == os
        {
            for (name, value) in over {
                match (map.get_mut(&name), value) {
                    (Some(Value::Object(old)), Value::Object(new)) if name == "options" => {
                        old.extend(new)
                    }
                    (_, value) => {
                        map.insert(name, value);
                    }
                }
            }
        }
    }
    map
}

fn task_from(item: &Value, root: &Map<String, Value>, os: &str) -> Result<Task, String> {
    let Value::Object(item) = item else {
        return Err("not an object".into());
    };
    let item = with_os_overrides(item.clone(), os);
    let text = |key: &str| match item.get(key) {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        _ => None,
    };
    let label = text("label").or_else(|| text("taskName"));
    let named = |default: String| label.clone().unwrap_or(default);
    let command = item.get("command").and_then(word);
    let kind = text("type");
    // An extension's own keys may mean something else.
    let ours = kind.as_deref().is_none_or(|kind| OWN_TYPES.contains(&kind));
    let mut args = item
        .get("args")
        .and_then(Value::as_array)
        .filter(|_| ours)
        .into_iter()
        .flatten()
        .map(|arg| word(arg).ok_or("an argument is not text"))
        .collect::<Result<Vec<_>, _>>()?;

    let mut task = match kind.as_deref() {
        None | Some("shell") => Task::new(named(String::new()), Kind::Shell),
        Some("process" | "cppbuild") => Task::new(named(String::new()), Kind::Process),
        Some("cargo") => {
            let sub = command.as_ref().ok_or("\"command\" is missing")?;
            args.insert(0, Word::literal(sub.text.clone()));
            let mut task = Task::new(named(format!("cargo {}", sub.text)), Kind::Process);
            task.command = Some(Word::literal("cargo"));
            task
        }
        Some("npm") => {
            let script = text("script").ok_or("\"script\" is missing")?;
            let mut task = Task::new(named(format!("npm: {script}")), Kind::Process);
            task.command = Some(Word::literal("npm"));
            let mut npm = match script.as_str() {
                "install" => vec![Word::literal("install")],
                _ => vec![Word::literal("run"), Word::literal(script)],
            };
            npm.append(&mut args);
            args = npm;
            task
        }
        // One an extension makes: it fills in what to run before it runs.
        Some(other) => {
            let mut task = Task::new(named(derived_label(other, &item)), Kind::Process);
            task.definition = Some(item.clone());
            task
        }
    };
    // What an extension's task runs is the extension's to say.
    if task.definition.is_none() {
        if task.command.is_none() {
            task.command = command;
        }
        task.args = args;
    }
    task.depends_on = match item.get("dependsOn") {
        None => Vec::new(),
        Some(Value::String(one)) => vec![one.clone()],
        Some(Value::Array(list)) => list
            .iter()
            .map(|d| match d {
                Value::String(s) => Ok(s.clone()),
                _ => Err("\"dependsOn\" can only name tasks by their label"),
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err("\"dependsOn\" can only name tasks by their label".into()),
    };
    task.in_sequence = text("dependsOrder").as_deref() == Some("sequence");
    if task.command.is_none() && task.depends_on.is_empty() && task.definition.is_none() {
        return Err(match label {
            Some(label) => format!("“{label}”: \"command\" is missing"),
            None => "\"command\" is missing".into(),
        });
    }
    if task.label.is_empty() {
        task.label = task.command_text();
    }
    if task.label.is_empty() {
        return Err("\"label\" is missing".into());
    }

    // The file's own options are the defaults for every task.
    if let Some(options) = root.get("options") {
        read_options(options, &mut task)?;
    }
    if let (Some("npm"), Some(path)) = (kind.as_deref(), text("path")) {
        task.cwd = Some(format!("${{workspaceFolder}}/{path}"));
    }
    if let Some(options) = item.get("options") {
        read_options(options, &mut task)?;
    }
    (task.group, task.is_default) = group(item.get("group"));
    task.detail = text("detail");
    task.background = item.get("isBackground").and_then(Value::as_bool) == Some(true);
    task.hidden = item.get("hide").and_then(Value::as_bool) == Some(true);
    let presentation = item
        .get("presentation")
        .or_else(|| root.get("presentation"));
    task.reveal = match presentation.and_then(|p| p.get("reveal")?.as_str()) {
        Some("silent") => Reveal::Silent,
        Some("never") => Reveal::Never,
        _ => Reveal::Always,
    };
    Ok(task)
}

/// The types of tasks.json entries Knurl runs by itself; others come from extensions.
const OWN_TYPES: [&str; 5] = ["shell", "process", "cppbuild", "cargo", "npm"];

/// Keys of an entry of tasks.json that say how it runs, not which task an extension makes.
const TASK_KEYS: [&str; 17] = [
    "type",
    "label",
    "taskName",
    "detail",
    "group",
    "problemMatcher",
    "presentation",
    "options",
    "dependsOn",
    "dependsOrder",
    "isBackground",
    "hide",
    "command",
    "args",
    "runOptions",
    "promptOnClose",
    "icon",
];

/// A label for an extension's task without one: its type and the first text that names
/// it (`"gulp: build"` for `{"type": "gulp", "task": "build"}`).
fn derived_label(kind: &str, item: &Map<String, Value>) -> String {
    let name = (item.iter())
        .filter(|(key, _)| !TASK_KEYS.contains(&key.as_str()))
        .find_map(|(_, value)| value.as_str().filter(|text| !text.trim().is_empty()));
    match name {
        Some(name) => format!("{kind}: {name}"),
        None => kind.to_owned(),
    }
}

fn word(value: &Value) -> Option<Word> {
    match value {
        Value::String(s) if !s.is_empty() => Some(Word::plain(s)),
        Value::String(_) => Some(Word::literal("")),
        Value::Object(o) => {
            // Text written as a list is one word.
            let text = match o.get("value")? {
                Value::String(s) => s.clone(),
                Value::Array(parts) => parts
                    .iter()
                    .map(Value::as_str)
                    .collect::<Option<Vec<_>>>()?
                    .join(" "),
                _ => return None,
            };
            Some(Word {
                text,
                literal: o.contains_key("quoting"),
            })
        }
        _ => None,
    }
}

fn read_options(options: &Value, task: &mut Task) -> Result<(), String> {
    if let Some(cwd) = options.get("cwd").and_then(Value::as_str) {
        task.cwd = Some(cwd.to_owned());
    }
    if let Some(Value::Object(env)) = options.get("env") {
        for (name, value) in env {
            let value = match value {
                Value::String(s) => s.clone(),
                Value::Number(n) => n.to_string(),
                Value::Bool(b) => b.to_string(),
                _ => return Err(format!("the variable {name} in \"env\" is not text")),
            };
            if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') {
                return Err(format!(
                    "{name:?} in \"env\" cannot be an environment variable"
                ));
            }
            task.env.insert(name.clone(), value);
        }
    }
    if let Some(shell) = options.get("shell") {
        let executable = shell.get("executable").and_then(Value::as_str);
        if let Some(executable) = executable {
            // Arguments belong to the shell they were written for.
            task.shell = ShellChoice {
                executable: Some(executable.to_owned()),
                args: None,
            };
        }
        if let Some(args) = shell.get("args").and_then(Value::as_array) {
            let args = args.iter().map(|a| a.as_str().map(str::to_owned)).collect();
            task.shell.args = Some(Option::<Vec<_>>::ok_or(
                args,
                "the shell's \"args\" must be a list of texts",
            )?);
        }
    }
    Ok(())
}

fn group(value: Option<&Value>) -> (Option<Group>, bool) {
    let named = |name: Option<&str>| match name {
        Some("build") => Some(Group::Build),
        Some("test") => Some(Group::Test),
        _ => None,
    };
    match value {
        Some(Value::String(name)) => (named(Some(name)), false),
        Some(Value::Object(o)) => {
            let group = named(o.get("kind").and_then(Value::as_str));
            let default = o.get("isDefault").and_then(Value::as_bool) == Some(true);
            (group, default && group.is_some())
        }
        _ => (None, false),
    }
}

/// A starting tasks.json: `first` (a task the project has by itself) written out as
/// an example, or a general one.
pub fn template(first: Option<&Task>) -> String {
    let example = match first {
        Some(task) => serde_json::json!({
            "label": task.label,
            "type": "process",
            "command": task.command.as_ref().map_or("", |c| c.text.as_str()),
            "args": task.args.iter().map(|a| a.text.as_str()).collect::<Vec<_>>(),
            "group": { "kind": "build", "isDefault": true },
        }),
        None => serde_json::json!({
            "label": "echo",
            "type": "shell",
            "command": "echo Hello",
            "group": { "kind": "build", "isDefault": true },
        }),
    };
    let example = serde_json::to_string_pretty(&example).unwrap_or_default();
    let example = example.replace('\n', "\n        ");
    format!(
        "{{\n    // Tasks, in VS Code's format. Ctrl+Shift+B runs the default build task.\n    \
         // \"process\" starts a program with its arguments; \"shell\" gives the line to\n    \
         // your shell.\n    \"version\": \"2.0.0\",\n    \"tasks\": [\n        {example}\n    ]\n}}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_are_read_with_defaults_and_overrides() {
        let file = parse(
            r#"{
            // comment
            "version": "2.0.0",
            "options": {"cwd": "root", "env": {"A": "1", "B": 2}},
            "tasks": [
                {"label": "build", "type": "shell", "command": "make", "args": ["all", {"value": "a b", "quoting": "strong"}],
                 "group": {"kind": "build", "isDefault": true}, "presentation": {"reveal": "silent"},
                 "options": {"env": {"B": "3"}, "shell": {"executable": "bash", "args": ["-c"]}}},
                {"label": "os", "type": "process", "command": "x",
                 "windows": {"command": "w"}, "linux": {"command": "l"}, "osx": {"command": "m"}},
                {"type": "npm", "script": "build", "path": "web"},
                {"type": "cargo", "command": "build", "args": ["--release"]},
                {"label": "all", "dependsOn": ["build", "os"], "dependsOrder": "sequence"},
                {"label": "watch", "command": "tsc -w", "isBackground": true, "group": "test", "hide": true},
            ],
            }"#,
        )
        .unwrap();
        assert!(file.problems.is_empty(), "{:?}", file.problems);
        let [build, os, npm, cargo, all, watch] = &file.tasks[..] else {
            panic!("{:?}", file.tasks);
        };
        assert_eq!((build.group, build.is_default), (Some(Group::Build), true));
        assert_eq!(build.args, [Word::plain("all"), Word::literal("a b")]);
        assert_eq!(build.cwd.as_deref(), Some("root"));
        assert_eq!(build.env["A"], "1");
        assert_eq!(build.env["B"], "3");
        assert_eq!(build.shell.executable.as_deref(), Some("bash"));
        assert_eq!(build.reveal, Reveal::Silent);
        let expected = match os_key() {
            "windows" => "w",
            "osx" => "m",
            _ => "l",
        };
        assert_eq!(os.command, Some(Word::plain(expected)));
        assert_eq!(
            (npm.label.as_str(), npm.kind),
            ("npm: build", Kind::Process)
        );
        assert_eq!(npm.command_text(), "npm run build");
        assert_eq!(npm.cwd.as_deref(), Some("${workspaceFolder}/web"));
        assert_eq!(cargo.label, "cargo build");
        assert_eq!(cargo.command_text(), "cargo build --release");
        assert!(all.in_sequence && all.command.is_none());
        assert_eq!(all.depends_on, ["build", "os"]);
        assert!(watch.background && watch.hidden);
        assert_eq!((watch.group, watch.is_default), (Some(Group::Test), false));
    }

    #[test]
    fn bad_entries_are_reported_and_the_rest_kept() {
        let file = parse(
            r#"{"tasks": [
                "junk", {"label": "empty"}, {"label": "g", "type": "gulp", "task": "x"},
                {"label": "deps", "dependsOn": [{"type": "npm"}]},
                {"label": "env", "command": "x", "options": {"env": {"A=B": "1"}}},
                {"label": "args", "command": "x", "args": [1]},
                {"label": "ok", "command": "x"}, {"label": "ok", "command": "y"}
            ]}"#,
        )
        .unwrap();
        // The one of an extension waits for it.
        let [gulp, ok] = &file.tasks[..] else {
            panic!("{:?}", file.tasks);
        };
        assert_eq!(
            (gulp.extension_type(), ok.label.as_str()),
            (Some("gulp"), "ok")
        );
        assert_eq!(file.problems.len(), 6, "{:?}", file.problems);
        assert!(parse("[]").is_err());
        assert!(parse("{").is_err());
        assert!(parse(r#"{"tasks": {}}"#).is_err());
        assert_eq!(parse("{}").unwrap(), TasksFile::default());
    }

    #[test]
    fn questions_are_found_in_every_part() {
        let file = parse(
            r#"{"tasks": [{"command": "${input:a}", "args": ["${input:b}"],
                "options": {"cwd": "${input:c}", "env": {"X": "${input:d}"},
                            "shell": {"executable": "${input:e}"}}}]}"#,
        )
        .unwrap();
        let mut found = Vec::new();
        file.tasks[0].needed_inputs(&mut found);
        assert_eq!(found, ["a", "b", "c", "d", "e"]);
    }

    #[test]
    fn templates_parse() {
        let detected = {
            let mut task = Task::new("cargo: build", Kind::Process);
            task.command = Some(Word::literal("cargo"));
            task.args = vec![Word::literal("build")];
            task
        };
        for first in [None, Some(&detected)] {
            let file = parse(&template(first)).unwrap();
            assert_eq!(file.tasks.len(), 1);
            assert!(file.problems.is_empty() && file.tasks[0].is_default);
        }
        let text = template(Some(&detected));
        assert!(text.contains("\"cargo: build\""), "{text}");
    }
}
