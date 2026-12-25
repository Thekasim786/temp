//! Programs of extensions, for the user who turned them on (ADR-032).
//!
//! They run in Node.js, in a program of our own (`host/`) that gives them the `vscode`
//! module and speaks the Language Server Protocol to the editor. There are two of it at
//! most. Extensions run in the one with limits: Node.js lets it read the extensions and
//! the open project, write its own data, and neither start programs nor use the network.
//! The ones the user gave full access run in the other.
//!
//! What the two write is apart, so an extension with limits can't leave something behind
//! for one without.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

use crate::package::{Limits, Package, resolve};
use crate::servers::{NodeLimits, access, preload};
use crate::{Scratch, clean, file_of};

mod debuggers;
mod editors;
pub use debuggers::ProgramDebugger;
pub use editors::{CUSTOM_EDITOR, ProgramEditor, fits_file};

/// Largest file of a program, and largest program.
const LARGEST: Limits = Limits {
    file: 64 * 1024 * 1024,
    total: 384 * 1024 * 1024,
};
const MAX_EVENTS: usize = 1000;
const MAX_COMMANDS: usize = 1000;
const MAX_KEYS: usize = 500;
const MAX_VIEWS: usize = 50;
const MAX_MENU_ITEMS: usize = 1000;
const MAX_WELCOME: usize = 2000;
const MAX_SETTINGS: usize = 5000;
const MAX_WORD: usize = 300;
const MAX_MANIFEST: u64 = 4 * 1024 * 1024;
/// Megabytes for the objects of all extensions in one host.
const MAX_MEMORY: u32 = 2048;
/// Files looked at to find out whether a project has one an extension waits for.
const MAX_LOOKED: usize = 20_000;
const MAX_TASK_TYPES: usize = 50;
const MAX_TASK_TYPE: usize = 100;

const PROGRAMS: &str = "programs";
const DATA: &str = "program-data";
const CACHE: &str = "program-cache";
const HOST: &str = "host";
/// Before the name of a folder: no extension can then be named like a Windows device.
const PREFIX: &str = "vsix-";

/// Our own program around the extensions.
const HOST_FILES: [(&str, &str); 16] = [
    ("api.cjs", include_str!("../host/api.cjs")),
    ("custom.cjs", include_str!("../host/custom.cjs")),
    ("debug.cjs", include_str!("../host/debug.cjs")),
    ("documents.cjs", include_str!("../host/documents.cjs")),
    ("editors.cjs", include_str!("../host/editors.cjs")),
    ("glob.cjs", include_str!("../host/glob.cjs")),
    ("languages.cjs", include_str!("../host/languages.cjs")),
    ("main.cjs", include_str!("../host/main.cjs")),
    ("pages.cjs", include_str!("../host/pages.cjs")),
    ("rpc.cjs", include_str!("../host/rpc.cjs")),
    ("settings.cjs", include_str!("../host/settings.cjs")),
    ("storage.cjs", include_str!("../host/storage.cjs")),
    ("tasks.cjs", include_str!("../host/tasks.cjs")),
    ("terminals.cjs", include_str!("../host/terminals.cjs")),
    ("types.cjs", include_str!("../host/types.cjs")),
    ("views.cjs", include_str!("../host/views.cjs")),
];

/// What the editor has to know of an extension's program without running it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Program {
    /// What it waits for, also what need not be written down (its commands and languages).
    pub events: Vec<String>,
    pub commands: Vec<ProgramCommand>,
    pub keys: Vec<ProgramKey>,
    /// The settings it declares: the only ones it may change.
    pub settings: Vec<String>,
    /// The extensions it builds on, by id.
    pub needs: Vec<String>,
    /// Its views in the side bar, what they say while they are empty, and its items in
    /// menus. Older conversions don't have them.
    #[serde(default)]
    pub views: Vec<ProgramView>,
    #[serde(default)]
    pub welcome: Vec<ProgramWelcome>,
    #[serde(default)]
    pub menus: Vec<ProgramMenu>,
    /// The `type`s of tasks it makes (`contributes.taskDefinitions`).
    #[serde(default)]
    pub task_types: Vec<String>,
    /// Its debuggers (`contributes.debuggers`).
    #[serde(default)]
    pub debuggers: Vec<ProgramDebugger>,
    /// Its editors of its own for some files (`contributes.customEditors`).
    #[serde(default)]
    pub editors: Vec<ProgramEditor>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgramView {
    pub id: String,
    pub name: String,
    pub when: Option<String>,
    /// It is a web page, not a tree.
    #[serde(default)]
    pub page: bool,
}

/// Text for a view without items. Links with `command:` run a command.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgramWelcome {
    pub view: String,
    pub text: String,
    pub when: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgramMenu {
    /// One of [`MENUS`].
    pub menu: String,
    pub command: String,
    pub when: Option<String>,
    pub group: String,
}

/// The menus extensions can add their commands to. `commandPalette` is where they say when
/// a command is listed there.
pub const MENUS: [&str; 7] = [
    "commandPalette",
    "editor/context",
    "editor/title",
    "editor/title/run",
    "explorer/context",
    "view/item/context",
    "view/title",
];

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgramCommand {
    pub id: String,
    /// As the palette lists it, with its category.
    pub title: String,
}

/// A shortcut an extension asks for, for this system.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgramKey {
    pub key: String,
    pub command: String,
    pub when: Option<String>,
}

/// Contributions that have no place here, in words for the user.
const NO_PLACE: [(&str, &str); 8] = [
    ("notebooks", "Notebooks"),
    ("terminal", "Its terminals"),
    ("walkthroughs", "Its introduction pages"),
    ("authentication", "Signing in through it"),
    ("semanticTokenScopes", "Its own code colors"),
    ("chatParticipants", "Its part in chats"),
    ("languageModelTools", "Its tools for chats"),
    ("mcpServerDefinitionProviders", "Its MCP servers"),
];

fn list(value: Option<&Value>) -> impl Iterator<Item = &Value> {
    // One thing may stand without the list around it.
    match value {
        Some(Value::Array(list)) => list.as_slice(),
        Some(one @ Value::Object(_)) => std::slice::from_ref(one),
        _ => &[],
    }
    .iter()
}

/// A text of several lines, each translated and cleaned by itself.
fn tr_lines(text: &str, tr: &impl Fn(&str, usize) -> String) -> String {
    // A name of a translation stands for all of it.
    if text.starts_with('%') && text.ends_with('%') {
        return tr(text, MAX_WELCOME);
    }
    let text: String = text.chars().take(MAX_WELCOME).collect();
    let lines: Vec<String> = text.lines().map(|line| tr(line, MAX_WELCOME)).collect();
    lines.join("\n")
}

fn word(value: Option<&Value>) -> Option<String> {
    let word = value?.as_str()?;
    let plain = !word.is_empty() && word.len() <= MAX_WORD && !word.contains(char::is_control);
    plain.then(|| word.to_owned())
}

/// Reads what an extension says of its program. `tr` looks a text up in its translations.
/// `None` if it has no program that could run here.
pub(crate) fn read(
    manifest: &Value,
    package: &Package,
    tr: impl Fn(&str, usize) -> String,
    problems: &mut Vec<String>,
) -> Option<Program> {
    let main = resolve("package.json", manifest["main"].as_str()?)?;
    let there = ["", ".js", ".cjs", ".mjs", "/index.js"];
    if !there.iter().any(|end| package.has(&format!("{main}{end}"))) {
        return None;
    }
    let contributes = &manifest["contributes"];
    let get = |key: &str| contributes.get(key);

    let mut events: Vec<String> = (list(manifest.get("activationEvents")))
        .filter_map(|event| word(Some(event)))
        .collect();
    let mut commands = Vec::new();
    for command in list(get("commands")).take(MAX_COMMANDS) {
        let Some(id) = word(command.get("command")) else {
            continue;
        };
        let text = |key: &str| match &command[key] {
            Value::String(text) => tr(text, 100),
            // Newer manifests may give a text with its original.
            other => tr(other["value"].as_str().unwrap_or_default(), 100),
        };
        let (title, category) = (text("title"), text("category"));
        events.push(format!("onCommand:{id}"));
        if title.is_empty() {
            continue;
        }
        let title = match category.is_empty() {
            true => title,
            false => format!("{category}: {title}"),
        };
        commands.push(ProgramCommand { id, title });
    }
    let languages = list(get("languages")).filter_map(|language| word(language.get("id")));
    events.extend(languages.map(|id| format!("onLanguage:{id}")));
    events.truncate(MAX_EVENTS);

    let system = match std::env::consts::OS {
        "macos" => "mac",
        "windows" => "win",
        _ => "linux",
    };
    let keys = (list(get("keybindings")).take(MAX_KEYS))
        .filter_map(|key| {
            Some(ProgramKey {
                key: word(key.get(system)).or_else(|| word(key.get("key")))?,
                command: word(key.get("command"))?,
                when: word(key.get("when")),
            })
        })
        // Only its own commands: it can't put a new meaning on the editor's.
        .filter(|key| commands.iter().any(|c| c.id == key.command))
        .collect();
    let settings = list(get("configuration"))
        .filter_map(|part| part["properties"].as_object())
        .flat_map(|properties| properties.keys())
        .filter(|key| key.len() <= MAX_WORD && !key.contains(char::is_control))
        .take(MAX_SETTINGS)
        .cloned()
        .collect();
    let needs = list(manifest.get("extensionDependencies"))
        .filter_map(|id| Some(word(Some(id))?.to_ascii_lowercase()))
        .collect();

    let views = read_views(manifest, &tr);
    events.extend(views.iter().map(|view| format!("onView:{}", view.id)));
    let task_types = read_task_types(manifest);
    events.extend(task_types.iter().map(|kind| format!("{TASK_TYPE}{kind}")));
    let debuggers = debuggers::read(manifest, &tr, |path| package.has(path));
    events.extend(debugger_events(&debuggers));
    let editors = editors::read(manifest, &tr);
    events.extend(
        editors
            .iter()
            .map(|e| format!("{CUSTOM_EDITOR}{}", e.view_type)),
    );
    let welcome = list(get("viewsWelcome"))
        .filter_map(|welcome| {
            let text = tr_lines(welcome["contents"].as_str()?, &tr);
            Some(ProgramWelcome {
                view: word(welcome.get("view"))?,
                text,
                when: word(welcome.get("when")),
            })
        })
        .filter(|welcome| views.iter().any(|view| view.id == welcome.view))
        .take(MAX_VIEWS)
        .collect();
    let mut menus = Vec::new();
    let mut elsewhere = false;
    let given = get("menus").and_then(Value::as_object);
    for (menu, items) in given.into_iter().flatten() {
        let known = MENUS.contains(&menu.as_str());
        for item in list(Some(items)) {
            // Submenus have no command.
            let command = word(item.get("command"));
            let Some(command) = command.filter(|_| known && menus.len() < MAX_MENU_ITEMS) else {
                elsewhere = true;
                continue;
            };
            menus.push(ProgramMenu {
                menu: menu.clone(),
                command,
                when: word(item.get("when")),
                group: word(item.get("group")).unwrap_or_default(),
            });
        }
    }
    // Only its own: it can't put a new name on what the editor does.
    menus.retain(|item| commands.iter().any(|c| c.id == item.command));
    if elsewhere {
        problems.push(
            "Some of its items in menus (its commands are in the command palette)".to_owned(),
        );
    }

    for (key, words) in NO_PLACE {
        let is_empty = match get(key) {
            Some(Value::Array(list)) => list.is_empty(),
            Some(Value::Object(map)) => map.is_empty(),
            _ => true,
        };
        if !is_empty {
            problems.push(words.to_owned());
        }
    }
    Some(Program {
        events,
        commands,
        keys,
        settings,
        needs,
        views,
        welcome,
        menus,
        task_types,
        debuggers,
        editors,
    })
}

/// What a debugger's extension waits for without saying so, as in VS Code.
fn debugger_events(debuggers: &[ProgramDebugger]) -> Vec<String> {
    let defined = debuggers.iter().filter(|d| d.defines());
    let kinds = defined.map(|d| d.kind.as_str());
    kinds
        .flat_map(|kind| {
            [
                format!("{DEBUG_RESOLVE}{kind}"),
                format!("{DEBUG_DYNAMIC}{kind}"),
            ]
        })
        .collect()
}

/// What happens before a session of a type starts, and when configurations of a type are
/// asked for; before the type.
pub const DEBUG_RESOLVE: &str = "onDebugResolve:";
pub const DEBUG_DYNAMIC: &str = "onDebugDynamicConfigurations:";
/// What happens when any session starts, and when a new launch.json is made.
pub const DEBUG: &str = "onDebug";
pub const DEBUG_INITIAL: &str = "onDebugInitialConfigurations";

/// The types of tasks it makes, at most [`MAX_TASK_TYPES`].
fn read_task_types(manifest: &Value) -> Vec<String> {
    let mut types: Vec<String> = list(manifest["contributes"].get("taskDefinitions"))
        .filter_map(|definition| word(definition.get("type")))
        .filter(|kind| kind.len() <= MAX_TASK_TYPE)
        .take(MAX_TASK_TYPES)
        .collect();
    types.dedup();
    types
}

/// What happens when tasks of a type are wanted, before the type. The extensions that
/// make them start then.
pub const TASK_TYPE: &str = "onTaskType:";
/// What VS Code's extensions wait for to make their tasks.
pub const RUN_TASK: &str = "onCommand:workbench.action.tasks.runTask";

fn read_views(manifest: &Value, tr: &impl Fn(&str, usize) -> String) -> Vec<ProgramView> {
    let places = manifest["contributes"]["views"].as_object();
    (places.into_iter().flatten())
        .flat_map(|(_, views)| list(Some(views)))
        .filter_map(|view| {
            let id = word(view.get("id"))?;
            Some(ProgramView {
                name: tr(view["name"].as_str().unwrap_or(&id), 100),
                when: word(view.get("when")),
                page: view["type"].as_str() == Some("webview"),
                id,
            })
        })
        .take(MAX_VIEWS)
        .collect()
}

/// What was said of an extension converted by a Knurl without web pages, and of one
/// converted by a Knurl without tasks of extensions.
const OLD_PAGES: &str = "Its views made of web pages";
const OLD_TASKS: &str = "Its kinds of tasks";
/// What was said of an extension's debuggers by a Knurl without them.
pub(crate) const OLD_DEBUGGERS: &str = "Debugging";
/// What was said of an extension's own editors by a Knurl without them.
const OLD_EDITORS: &str = "Its own editors for some files";

/// Gives an extension converted by an older Knurl what it left out then and has now:
/// views made of web pages, kinds of tasks. Disk I/O, for such an extension only.
pub(crate) fn add_page_views(folder: &Path, extension: &mut crate::Extension) {
    let Some(program) = &mut extension.program else {
        return;
    };
    let old = |note: &str| extension.left_out.iter().any(|w| w == note);
    let (pages, tasks, debugging) = (old(OLD_PAGES), old(OLD_TASKS), old(OLD_DEBUGGERS));
    let editing = old(OLD_EDITORS);
    if !pages && !tasks && !debugging && !editing {
        return;
    }
    let read = |name: &str| -> Option<Value> {
        let path = program_folder(folder, &extension.id)?.join(name);
        let size = std::fs::metadata(&path).ok()?.len();
        (size <= MAX_MANIFEST).then(|| serde_json::from_slice(&std::fs::read(&path).ok()?).ok())?
    };
    let Some(manifest) = read("package.json") else {
        return;
    };
    if pages {
        let words = read("package.nls.json").unwrap_or_default();
        let tr = |text: &str, max: usize| {
            let key = text.strip_prefix('%').and_then(|t| t.strip_suffix('%'));
            let word = key.and_then(|key| words[key].as_str());
            clean(word.unwrap_or(text), max)
        };
        for view in read_views(&manifest, &tr) {
            if view.page && !program.views.iter().any(|known| known.id == view.id) {
                program.events.push(format!("onView:{}", view.id));
                program.views.push(view);
            }
        }
    }
    if tasks && program.task_types.is_empty() {
        program.task_types = read_task_types(&manifest);
        let events = program
            .task_types
            .iter()
            .map(|kind| format!("{TASK_TYPE}{kind}"));
        program.events.extend(events);
    }
    if debugging && program.debuggers.is_empty() {
        let words = read("package.nls.json").unwrap_or_default();
        let tr = |text: &str, max: usize| {
            let key = text.strip_prefix('%').and_then(|t| t.strip_suffix('%'));
            clean(key.and_then(|key| words[key].as_str()).unwrap_or(text), max)
        };
        let kept = program_folder(folder, &extension.id);
        let has = |path: &str| kept.as_ref().is_some_and(|k| k.join(path).is_file());
        program.debuggers = debuggers::read(&manifest, &tr, has);
        program.events.extend(debugger_events(&program.debuggers));
    }
    if editing && program.editors.is_empty() {
        let words = read("package.nls.json").unwrap_or_default();
        let tr = |text: &str, max: usize| {
            let key = text.strip_prefix('%').and_then(|t| t.strip_suffix('%'));
            clean(key.and_then(|key| words[key].as_str()).unwrap_or(text), max)
        };
        program.editors = editors::read(&manifest, &tr);
        let events = (program.editors.iter()).map(|e| format!("{CUSTOM_EDITOR}{}", e.view_type));
        program.events.extend(events);
    }
    let gone = [OLD_PAGES, OLD_TASKS, OLD_DEBUGGERS, OLD_EDITORS];
    extension
        .left_out
        .retain(|note| !gone.contains(&note.as_str()));
}

/// Where the program of extension `id` is kept, if `id` is a valid name.
pub fn kept_at(folder: &Path, id: &str) -> Option<PathBuf> {
    program_folder(folder, id)
}

impl Program {
    /// Whether it waits for `event`, such as `onLanguage:python`.
    pub fn waits_for(&self, event: &str) -> bool {
        let any = event.split_once(':').map(|(kind, _)| kind);
        self.events.iter().any(|waited| {
            waited == event
                || (any == Some("onLanguage") && waited == "onLanguage")
                || (event == STARTED && waited == "*")
        })
    }

    /// The files it waits for: it starts in a project that has one.
    pub fn wanted_files(&self) -> impl Iterator<Item = &str> {
        (self.events.iter()).filter_map(|event| event.strip_prefix(CONTAINS))
    }
}

/// What happens once a window is open and quiet.
pub const STARTED: &str = "onStartupFinished";
/// Before the files of [`Program::wanted_files`] in an event.
pub const CONTAINS: &str = "workspaceContains:";

/// Those of `patterns` that a file in the project at `root` fits. Disk I/O, but never more
/// than a little: a file deep in a large project may be missed.
pub fn found_in(root: &Path, patterns: &[String]) -> Vec<String> {
    let mut left: Vec<&String> = patterns.iter().collect();
    let mut found = Vec::new();
    // Most are the name of one file.
    left.retain(|pattern| {
        let plain = !pattern.contains(['*', '?', '{', '[']);
        if plain && resolve("", pattern).is_some_and(|path| root.join(path).exists()) {
            found.push((*pattern).clone());
        }
        !plain
    });
    if left.is_empty() {
        return found;
    }
    let mut folders = std::collections::VecDeque::from([(root.to_path_buf(), String::new())]);
    let mut looked = 0;
    while let Some((folder, inside)) = folders.pop_front() {
        let Ok(entries) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in entries.flatten() {
            looked += 1;
            if looked > MAX_LOOKED || left.is_empty() {
                return found;
            }
            let (Some(name), Ok(kind)) = (
                entry.file_name().to_str().map(str::to_owned),
                entry.file_type(),
            ) else {
                continue;
            };
            let path = format!("{inside}{name}");
            if kind.is_dir() {
                if name != "node_modules" && name != ".git" && name != "target" {
                    folders.push_back((entry.path(), format!("{path}/")));
                }
                continue;
            }
            left.retain(|pattern| {
                let fits = fits(pattern, &path);
                if fits {
                    found.push((*pattern).clone());
                }
                !fits
            });
        }
    }
    found
}

/// Whether `path` (with `/`) fits a glob of `*`, `**`, `?` and `{a,b}`.
fn fits(pattern: &str, path: &str) -> bool {
    /// Most ways one pattern is written out in.
    const MAX_WAYS: usize = 64;
    let mut ways = vec![pattern.to_owned()];
    let mut whole = Vec::new();
    while let Some(way) = ways.pop() {
        let group = way
            .find('{')
            .and_then(|start| Some((start, start + way[start..].find('}')?)));
        match group {
            Some((start, end)) if ways.len() + whole.len() < MAX_WAYS => {
                let (before, after) = (&way[..start], &way[end + 1..]);
                let inner = way[start + 1..end].split(',');
                ways.extend(inner.map(|one| format!("{before}{one}{after}")));
            }
            Some(_) => return false,
            None => whole.push(way),
        }
    }
    let path: Vec<&str> = path.split('/').collect();
    whole.iter().any(|way| {
        let pattern: Vec<&str> = way.trim_start_matches("./").split('/').collect();
        fits_parts(&pattern, &path)
    })
}

/// Both without recursion that could take for ever: a table of what fits what.
fn fits_parts(pattern: &[&str], path: &[&str]) -> bool {
    wild(
        pattern,
        path,
        |part| *part == "**",
        |part, name| {
            let (part, name): (Vec<char>, Vec<char>) =
                (part.chars().collect(), name.chars().collect());
            wild(&part, &name, |c| *c == '*', |a, b| *a == '?' || a == b)
        },
    )
}

fn wild<P, T>(
    pattern: &[P],
    text: &[T],
    is_any: impl Fn(&P) -> bool,
    same: impl Fn(&P, &T) -> bool,
) -> bool {
    // `fits[i]`: the pattern so far fits the first `i` of the text.
    let mut fits = vec![false; text.len() + 1];
    fits[0] = true;
    for part in pattern {
        if is_any(part) {
            for i in 1..fits.len() {
                fits[i] |= fits[i - 1];
            }
            continue;
        }
        for i in (1..fits.len()).rev() {
            fits[i] = fits[i - 1] && same(part, &text[i - 1]);
        }
        fits[0] = false;
    }
    fits[text.len()]
}

/// Where the program of extension `id` is kept.
fn program_folder(folder: &Path, id: &str) -> Option<PathBuf> {
    file_of(folder, id)?;
    Some(folder.join(PROGRAMS).join(format!("{PREFIX}{id}")))
}

pub(crate) fn is_kept(folder: &Path, id: &str) -> bool {
    program_folder(folder, id).is_some_and(|folder| folder.join("package.json").is_file())
}

/// Unpacks the program of extension `id` from the package at `path`, in place of another
/// version of it.
pub(crate) fn keep(folder: &Path, id: &str, path: &Path) -> Result<()> {
    let to = program_folder(folder, id).context("the extension has no valid name")?;
    // Whole or not at all: unpacked beside its place, then moved there.
    let scratch = Scratch::new(folder)?;
    let unpacked = scratch.path().join("program");
    std::fs::create_dir(&unpacked)?;
    Package::open(path)?
        .with_limits(LARGEST)
        .unpack(&unpacked, |path| !path.ends_with(".map"))
        .context("its program can't be used")?;
    remove_folder(&to)?;
    std::fs::create_dir_all(folder.join(PROGRAMS))?;
    std::fs::rename(&unpacked, &to).with_context(|| format!("could not write {}", to.display()))
}

/// Removes the program of extension `id`, and with `data` what it stored.
pub(crate) fn remove(folder: &Path, id: &str, data: bool) -> Result<()> {
    let program = program_folder(folder, id).context("there is no such extension")?;
    remove_folder(&program)?;
    if data {
        for access in [Access::Limited, Access::Full] {
            remove_folder(&storage(folder, access, id))?;
        }
    }
    Ok(())
}

fn remove_folder(path: &Path) -> Result<()> {
    match std::fs::remove_dir_all(path) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
            Err(err).with_context(|| format!("could not remove {}", path.display()))
        }
        _ => Ok(()),
    }
}

/// The folders of extension `id` itself whose files its web pages may show: its program and
/// what it stores.
pub fn own_folders(folder: &Path, access: Access, id: &str) -> Vec<PathBuf> {
    let program = program_folder(folder, id);
    let storage = program.is_some().then(|| storage(folder, access, id));
    program.into_iter().chain(storage).collect()
}

fn storage(folder: &Path, access: Access, id: &str) -> PathBuf {
    (folder.join(DATA).join(access.name())).join(format!("{PREFIX}{id}"))
}

/// Which of the two hosts an extension runs in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Access {
    /// It reads the project, and does nothing outside the editor.
    Limited,
    /// Everything the user's own programs may do.
    Full,
}

impl Access {
    fn name(self) -> &'static str {
        match self {
            Self::Limited => "limited",
            Self::Full => "full",
        }
    }
}

/// How to start a host: arguments for Node.js, and what it is told first.
pub struct Start {
    pub arguments: Vec<String>,
    /// For `initializationOptions`; the user's settings are still to be added, as
    /// `settings`, and `dark`.
    pub options: BTreeMap<&'static str, Value>,
}

/// Readies the host with `access` for the extensions `ids` and the project at `root`.
/// Disk I/O.
pub fn start(
    folder: &Path,
    access: Access,
    ids: &[String],
    root: Option<&Path>,
    limits: Option<NodeLimits>,
) -> Result<Start> {
    let host = write_host(folder)?;
    let data = folder.join(DATA).join(access.name());
    let cache = folder.join(CACHE).join(access.name());
    let temporary = data.join("tmp");
    clear_old(&temporary);
    for path in [&data, &cache, &temporary] {
        std::fs::create_dir_all(path)
            .with_context(|| format!("could not create {}", path.display()))?;
    }
    let extensions = ids
        .iter()
        .map(|id| {
            let program = program_folder(folder, id).context("an extension has no valid name")?;
            let storage = storage(folder, access, id);
            Ok(json!({ "id": id, "folder": program, "storage": storage }))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut arguments = vec![format!("--max-old-space-size={MAX_MEMORY}")];
    if access == Access::Limited {
        let Some(_) = limits else {
            bail!("extensions need Node.js 22.13 or later, which can limit what they do");
        };
        let programs = folder.join(PROGRAMS);
        let read: Vec<String> = [host.as_path(), &programs, &data, &cache]
            .into_iter()
            .chain(root)
            .map(|path| path.to_string_lossy().into_owned())
            // A star means "everything that starts so" to Node.js. Without its permission
            // the host can't read such a folder, which is the safe way to fail.
            .filter(|path| !path.contains('*'))
            .collect();
        arguments.push("--permission".into());
        arguments.push(preload(&json!({ "roots": read, "network": false })));
        arguments.extend(access_to("read", &read));
        let write = [&data, &cache].map(|path| path.to_string_lossy().into_owned());
        if !write.iter().any(|path| path.contains('*')) {
            arguments.extend(access_to("write", &write));
        }
    }
    arguments.push(host.join("main.cjs").to_string_lossy().into_owned());
    arguments.push(cache.to_string_lossy().into_owned());
    let options = BTreeMap::from([
        ("root", json!(root)),
        ("full", json!(access == Access::Full)),
        ("temporary", json!(temporary)),
        ("extensions", Value::Array(extensions)),
    ]);
    Ok(Start { arguments, options })
}

/// Removes what extensions left behind a day ago or longer; nobody else does. What is
/// newer another window may still use.
fn clear_old(folder: &Path) {
    const OLD: Duration = Duration::from_secs(24 * 60 * 60);
    for entry in std::fs::read_dir(folder).into_iter().flatten().flatten() {
        let age = entry.metadata().and_then(|meta| meta.modified()).ok();
        if age
            .and_then(|time| time.elapsed().ok())
            .is_some_and(|age| age > OLD)
        {
            let path = entry.path();
            std::fs::remove_file(&path)
                .or_else(|_| std::fs::remove_dir_all(&path))
                .ok();
        }
    }
}

fn access_to<'a>(what: &'a str, paths: &'a [String]) -> impl Iterator<Item = String> + 'a {
    paths.iter().flat_map(move |path| access(what, path))
}

/// Writes our own program, unless it is there unchanged. A new version has a folder of its
/// own, so windows of an older one go on with theirs.
fn write_host(folder: &Path) -> Result<PathBuf> {
    let mut hash = Sha256::new();
    for (name, text) in HOST_FILES {
        hash.update(name);
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text);
    }
    let name: String = (hash.finalize().iter().take(8))
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let host = folder.join(HOST).join(name);
    for (name, text) in HOST_FILES {
        let path = host.join(name);
        // Compared as a whole: it runs with the user's rights.
        if std::fs::read(&path).is_ok_and(|there| there == text.as_bytes()) {
            continue;
        }
        // Both hosts, or another window, may be about to do the same.
        settings::edit_config_file(&path, |_| Ok(text.to_owned()))?;
    }
    Ok(host)
}

/// One line for the user out of an extension's text.
pub fn one_line(text: &str, max: usize) -> String {
    clean(text, max)
}

#[cfg(test)]
mod debug_tests;
#[cfg(test)]
mod tests;
