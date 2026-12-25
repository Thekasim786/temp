//! Run and Debug: breakpoints, and debug sessions over the Debug Adapter Protocol (the
//! `dap` crate).
//!
//! - **Breakpoints** live in each open document's [`Buffer`] (so they move with edits)
//!   and here for every file, open or not, saved to `breakpoints.json` a moment after
//!   they change. While a session runs, a file's breakpoints are sent to the adapter
//!   shortly after they change; the adapter's answer marks each as placed or not.
//! - **Sessions** start only in trusted folders (the workspace asks): a configuration
//!   names programs to run. The adapter starts off the UI thread; its replies are
//!   decoded off the UI thread too. Everything shown is bounded: frames, variables
//!   per level, threads, console lines, watch expressions.
//! - **Stopping** asks the adapter to end the program, and kills the adapter's whole
//!   process tree if it has not finished a few seconds later.

pub mod console;
mod extension;
mod inspect;
mod placing;
mod sessions;
pub mod store;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use dap::types::*;
use dap::{Client, Incoming, LaunchConfig, Variables as LaunchVariables};
use editor::{Breakpoint, Buffer, BufferEvent, ExecutionLine};
use futures::StreamExt;
use futures::channel::oneshot;
use gpui::{
    App, AppContext, AsyncApp, Context, Entity, EventEmitter, Global, SharedString, Subscription,
    Task, WeakEntity,
};
use serde_json::{Map, Value, json};

use crate::language_servers::ExtensionDebugger;
pub use console::{Console, Kind as ConsoleKind, Shown as ConsoleShown};
use placing::Placed;
use sessions::Connecting;
pub use sessions::Session;

/// Frames of the stopped thread fetched.
pub const MAX_FRAMES: u32 = 200;
/// Variables shown per level.
pub const MAX_CHILDREN: usize = 1000;
/// Threads listed.
const MAX_THREADS: usize = 1000;
/// Watch expressions kept.
pub const MAX_WATCHES: usize = 100;
/// Longest value shown (longer ones are cut).
const MAX_VALUE_CHARS: usize = 1000;
/// Longest name of code shown, and the longest code without a file that is shown.
const MAX_NAME_CHARS: usize = 200;
const MAX_SOURCE_BYTES: usize = 8 * 1024 * 1024;
/// How deep expanded variables are fetched again after each stop.
const MAX_EXPAND_DEPTH: usize = 16;
/// Breakpoint changes are sent to the adapter this long after the last one.
const SEND_DELAY: Duration = Duration::from_millis(150);
/// Breakpoints are saved this long after the last change.
const SAVE_DELAY: Duration = Duration::from_secs(1);
/// How long the adapter may take to answer `initialize`.
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the adapter may take to announce it is ready for breakpoints.
const INITIALIZED_TIMEOUT: Duration = Duration::from_secs(15);
/// After asking the program to stop, how long before the adapter is killed.
const STOP_GRACE: Duration = Duration::from_secs(3);

/// What to start: a configuration, with what its variables stand for.
#[derive(Clone, Debug)]
pub struct StartRequest {
    pub config: LaunchConfig,
    pub vars: LaunchVariables,
    /// Run without stopping at breakpoints (Run Without Debugging).
    pub no_debug: bool,
    /// Sessions with the same number (from [`Debugger::new_group`]) stop together: a
    /// compound's with `stopAll`.
    pub group: Option<u64>,
    /// The extension whose adapter serves it (ADR-045); `None` for the editor's own.
    pub extension: Option<ExtensionDebugger>,
    /// The configuration with its variables substituted, when the workspace did that (and
    /// extensions completed it). Otherwise [`Debugger::start`] substitutes them.
    pub resolved: Option<Map<String, Value>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    Starting,
    Running,
    Stopped,
}

/// Children of a scope, variable or watch result, as fetched.
#[derive(Clone, Debug)]
pub enum Children {
    Loading,
    Loaded(Vec<Variable>, /* more than shown */ bool),
    Failed(SharedString),
}

/// A watch expression's value at the current stop.
#[derive(Clone, Debug)]
pub enum WatchValue {
    Pending,
    Value(SharedString, /* children reference */ i64),
    Error(SharedString),
}

pub enum DebuggerEvent {
    /// Show this line of this file (where the program stopped, or a chosen frame).
    ShowLocation {
        path: PathBuf,
        line: usize,
    },
    /// The same for code that has no file: a document to read.
    ShowSource {
        source: Entity<Buffer>,
        line: usize,
    },
    /// The adapter asks to run its command in a terminal; answer with
    /// [`Debugger::answer_run_in_terminal`].
    RunInTerminal {
        session: u64,
        seq: i64,
        args: RunInTerminalArguments,
    },
    Message(String),
    /// A JavaScript session can't start: js-debug is not there. The user is asked whether
    /// to download it ([`Debugger::download_js_debug`]).
    NeedsJsDebug,
    /// A session started (show the Debug Console).
    SessionStarted,
    /// The session [`Debugger::start`] gave this id is over. `restart`: it was ended to
    /// start the same configuration again (Restart).
    SessionEnded {
        id: u64,
        restart: bool,
    },
}

struct FileEntry {
    breakpoints: Vec<Breakpoint>,
    buffer: Option<WeakEntity<Buffer>>,
    _subscription: Option<Subscription>,
    send_task: Option<Task<()>>,
}

impl FileEntry {
    fn new(breakpoints: Vec<Breakpoint>) -> Self {
        Self {
            breakpoints,
            buffer: None,
            _subscription: None,
            send_task: None,
        }
    }
}

pub struct Debugger {
    files: HashMap<PathBuf, FileEntry>,
    save_task: Option<Task<()>>,
    /// Breakpoints read from disk are in.
    loaded: bool,
    /// The breakpoints as last read from or written to disk.
    saved: HashMap<PathBuf, Vec<Breakpoint>>,
    /// The running sessions, in the order they started.
    sessions: Vec<Session>,
    connecting: Vec<Connecting>,
    /// The session the views show and the commands go to.
    focus: Option<u64>,
    /// The last id given to a session or a group of them.
    last_id: u64,
    /// Families being ended to be started again (Restart).
    restart: HashSet<u64>,
    pub console: Console,
    pub watches: Vec<SharedString>,
    /// Expanded scopes and variables, by their path of names (kept across stops).
    expanded: HashSet<String>,
    /// Where the focused program is stopped (or the chosen frame), and which buffer shows it.
    execution: Option<(Place, ExecutionLine)>,
    /// The configuration chosen in the Run and Debug view, by name.
    pub selected_config: Option<String>,
    /// Bumped on every change the views show.
    pub generation: u64,
    /// js-debug is being downloaded.
    js_debug: Option<Task<()>>,
    /// The focused session as extensions were told.
    told_focus: Option<u64>,
    /// Tells extensions of the breakpoints a moment after they change.
    tell_task: Option<Task<()>>,
    /// Gives the adapters of extensions in place of their hosts.
    #[cfg(test)]
    stand_in: Option<extension::StandIn>,
}

struct GlobalDebugger(Entity<Debugger>);
impl Global for GlobalDebugger {}

impl EventEmitter<DebuggerEvent> for Debugger {}

impl Debugger {
    /// Creates the app-wide debugger and reads saved breakpoints in the background.
    pub fn init(cx: &mut App) -> Entity<Self> {
        if let Some(existing) = Self::global(cx) {
            return existing;
        }
        let debugger = cx.new(|cx: &mut Context<Self>| {
            cx.spawn(async move |this, cx| {
                let saved = cx.background_spawn(async { store::load() }).await;
                this.update(cx, |this, cx| this.adopt_saved(saved, cx)).ok();
            })
            .detach();
            Self::empty()
        });
        cx.set_global(GlobalDebugger(debugger.clone()));
        debugger
    }

    fn empty() -> Self {
        Self {
            files: HashMap::new(),
            save_task: None,
            loaded: false,
            saved: HashMap::new(),
            sessions: Vec::new(),
            connecting: Vec::new(),
            focus: None,
            last_id: 0,
            restart: HashSet::new(),
            console: Console::default(),
            watches: Vec::new(),
            expanded: HashSet::new(),
            execution: None,
            selected_config: None,
            generation: 0,
            js_debug: None,
            told_focus: None,
            tell_task: None,
            #[cfg(test)]
            stand_in: None,
        }
    }

    /// Downloads js-debug (one fixed release, checked against its checksum) into the
    /// editor's own folder, off the UI thread, and says how it went.
    pub fn download_js_debug(&mut self, cx: &mut Context<Self>) {
        if self.js_debug.is_some() {
            return cx.emit(DebuggerEvent::Message(
                "The JavaScript debugger is being downloaded.".into(),
            ));
        }
        let Some(folder) = sessions::js_debug_folder() else {
            return cx.emit(DebuggerEvent::Message(
                "This system has no configuration folder to keep the JavaScript debugger in."
                    .into(),
            ));
        };
        cx.emit(DebuggerEvent::Message(format!(
            "Downloading the JavaScript debugger (js-debug {})…",
            extensions::js_debug::VERSION
        )));
        self.js_debug = Some(cx.spawn(async move |this, cx| {
            let done = cx
                .background_spawn(async move { extensions::js_debug::install(&folder) })
                .await;
            this.update(cx, |this, cx| {
                this.js_debug = None;
                cx.emit(DebuggerEvent::Message(match done {
                    Ok(_) => format!(
                        "The JavaScript debugger (js-debug {}) is ready: start debugging again.",
                        extensions::js_debug::VERSION
                    ),
                    Err(err) => format!("The JavaScript debugger was not installed: {err:#}."),
                }));
            })
            .ok();
        }));
    }

    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalDebugger>().map(|g| g.0.clone())
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.generation += 1;
        if self.told_focus != self.focus {
            self.told_focus = self.focus;
            let focus = self.focus;
            extension::tell_hosts(cx, move |_, servers| servers.tell_debug_focus(focus));
        }
        cx.notify();
    }

    // ---------------------------------------------------------------- breakpoints

    /// Saved breakpoints arrived: files opened meanwhile keep what they have now.
    fn adopt_saved(&mut self, saved: HashMap<PathBuf, Vec<Breakpoint>>, cx: &mut Context<Self>) {
        self.loaded = true;
        self.schedule_tell(cx);
        self.saved = saved.clone();
        for (path, list) in saved {
            match self.files.get(&path) {
                Some(entry) if entry.buffer.is_some() || !entry.breakpoints.is_empty() => {}
                _ => {
                    self.files.insert(path, FileEntry::new(list));
                }
            }
        }
        // Files opened before the list was read get their saved breakpoints now.
        let open: Vec<(PathBuf, Entity<Buffer>)> = self
            .files
            .iter()
            .filter_map(|(p, e)| Some((p.clone(), e.buffer.as_ref()?.upgrade()?)))
            .collect();
        for (path, buffer) in open {
            let list = self.files[&path].breakpoints.clone();
            if buffer.read(cx).breakpoints().is_empty() && !list.is_empty() {
                buffer.update(cx, |b, cx| b.set_breakpoints(list, cx));
            }
        }
        self.changed(cx);
    }

    /// Follows an open document: it shows this file's breakpoints (and the stopped
    /// line), and changes made there come back here.
    pub fn register(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let Some(path) = buffer.read(cx).doc().path.clone() else {
            return;
        };
        let path = text::normalize_path(&path);
        let entry = self
            .files
            .entry(path.clone())
            .or_insert_with(|| FileEntry::new(Vec::new()));
        if entry
            .buffer
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some_and(|b| b == *buffer)
        {
            return;
        }
        entry.buffer = Some(buffer.downgrade());
        let watched = path.clone();
        entry._subscription = Some(cx.subscribe(buffer, move |this, buffer, event, cx| {
            match event {
                BufferEvent::BreakpointsChanged => {
                    this.buffer_breakpoints_changed(&watched, &buffer, cx)
                }
                // Saved under another name: follow it there.
                BufferEvent::FileChanged => {
                    let now = buffer
                        .read(cx)
                        .doc()
                        .path
                        .as_deref()
                        .map(text::normalize_path);
                    if now.as_ref() != Some(&watched) {
                        if let Some(entry) = this.files.get_mut(&watched) {
                            entry.buffer = None;
                            entry._subscription = None;
                        }
                        this.register(&buffer, cx);
                    }
                }
                _ => {}
            }
        }));
        let list = entry.breakpoints.clone();
        let execution = self
            .execution
            .as_ref()
            .filter(|(p, _)| matches!(p, Place::File(p) if *p == path))
            .map(|(_, e)| *e);
        buffer.update(cx, |b, cx| {
            if !list.is_empty() || !b.breakpoints().is_empty() {
                b.set_breakpoints(list, cx);
            }
            b.set_execution(execution, cx);
        });
    }

    fn buffer_breakpoints_changed(
        &mut self,
        path: &Path,
        buffer: &Entity<Buffer>,
        cx: &mut Context<Self>,
    ) {
        let list = buffer.read(cx).breakpoints().to_vec();
        let Some(entry) = self.files.get_mut(path) else {
            return;
        };
        if entry.breakpoints == list {
            return;
        }
        // A change in what the debugger said is not the user's change.
        let user_change = strip_verified(&entry.breakpoints) != strip_verified(&list);
        entry.breakpoints = list;
        if user_change {
            self.schedule_save(cx);
            self.schedule_send(path.to_path_buf(), cx);
        }
        self.changed(cx);
    }

    /// The breakpoints that belong with `folder`: those of its files, and of files open
    /// in an editor. Breakpoints are kept for every folder ever used, but a window and a
    /// session only deal with their own. Sorted by path.
    pub fn all_breakpoints(&self, folder: Option<&Path>) -> Vec<(PathBuf, Vec<Breakpoint>)> {
        let mut all: Vec<(PathBuf, Vec<Breakpoint>)> = self
            .files
            .iter()
            .filter(|(p, e)| !e.breakpoints.is_empty() && in_scope(p, e, folder))
            .map(|(p, e)| (p.clone(), e.breakpoints.clone()))
            .collect();
        all.sort_by(|a, b| a.0.cmp(&b.0));
        all
    }

    /// One file's breakpoints.
    pub fn file_breakpoints(&self, path: &Path) -> Vec<Breakpoint> {
        self.files
            .get(path)
            .map(|e| e.breakpoints.clone())
            .unwrap_or_default()
    }

    /// Replaces a file's breakpoints (from the Breakpoints list or a menu), in its open
    /// document too.
    pub fn set_file_breakpoints(
        &mut self,
        path: &Path,
        mut list: Vec<Breakpoint>,
        cx: &mut Context<Self>,
    ) {
        let path = text::normalize_path(path);
        let entry = self
            .files
            .entry(path.clone())
            .or_insert_with(|| FileEntry::new(Vec::new()));
        if let Some(buffer) = entry.buffer.as_ref().and_then(WeakEntity::upgrade) {
            // The buffer cleans the list and reports back through its event.
            buffer.update(cx, |b, cx| b.set_breakpoints(list, cx));
            return;
        }
        editor::normalize_breakpoints(&mut list, usize::MAX);
        if entry.breakpoints != list {
            entry.breakpoints = list;
            self.schedule_save(cx);
            self.schedule_send(path, cx);
            self.changed(cx);
        }
    }

    /// Turns every breakpoint of `folder` (see [`Self::all_breakpoints`]) on or off.
    pub fn enable_all(&mut self, folder: Option<&Path>, enabled: bool, cx: &mut Context<Self>) {
        for (path, mut list) in self.all_breakpoints(folder) {
            for b in &mut list {
                b.enabled = enabled;
            }
            self.set_file_breakpoints(&path, list, cx);
        }
    }

    /// Removes every breakpoint of `folder` (see [`Self::all_breakpoints`]).
    pub fn remove_all(&mut self, folder: Option<&Path>, cx: &mut Context<Self>) {
        for (path, _) in self.all_breakpoints(folder) {
            self.set_file_breakpoints(&path, Vec::new(), cx);
        }
    }

    fn schedule_save(&mut self, cx: &mut Context<Self>) {
        self.schedule_tell(cx);
        if !self.loaded {
            // Saving now would drop the breakpoints still being read; they are
            // saved together once read.
            self.save_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(SAVE_DELAY).await;
                this.update(cx, |this, cx| this.schedule_save(cx)).ok();
            }));
            return;
        }
        self.save_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Ok((before, files)) = this.update(cx, |this, _| {
                let files = this
                    .files
                    .iter()
                    .map(|(p, e)| (p.clone(), strip_verified(&e.breakpoints)))
                    .collect::<HashMap<_, _>>();
                (this.saved.clone(), files)
            }) else {
                return;
            };
            let saved = cx
                .background_spawn(async move { store::save(&before, &files).map(|_| files) })
                .await;
            this.update(cx, |this, cx| match saved {
                Ok(files) => this.saved = files,
                Err(err) => cx.emit(DebuggerEvent::Message(format!(
                    "Could not save the breakpoints: {err:#}"
                ))),
            })
            .ok();
        }));
    }
}

/// Reads `folder`'s launch.json. Blocks: call it off the UI thread. `Ok(None)` when
/// there is none.
pub fn read_launch(folder: &Path) -> Result<Option<dap::LaunchFile>, String> {
    let path = dap::launch::launch_json_path(folder);
    let meta = match std::fs::metadata(&path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(format!("Could not read launch.json: {err}")),
    };
    if meta.len() > dap::launch::MAX_LAUNCH_BYTES {
        return Err("launch.json is too large to read.".into());
    }
    let text =
        std::fs::read_to_string(&path).map_err(|e| format!("Could not read launch.json: {e}"))?;
    dap::launch::parse(&text).map(Some)
}

/// A configuration for debugging the current file without a launch.json, for the
/// languages that have an obvious one.
pub fn current_file_config(language: &str) -> Option<LaunchConfig> {
    let body = match language {
        "Python" => json!({
            "name": "Python: Current File",
            "type": "debugpy",
            "request": "launch",
            "program": "${file}",
            "console": "integratedTerminal",
        }),
        "Dart" => json!({
            "name": "Dart: Current File",
            "type": "dart",
            "request": "launch",
            "program": "${file}",
        }),
        // Node runs TypeScript as it is from version 22.18 on.
        "JavaScript" | "TypeScript" => json!({
            "name": "Node: Current File",
            "type": "node",
            "request": "launch",
            "program": "${file}",
            "skipFiles": ["<node_internals>/**"],
        }),
        _ => return None,
    };
    let Value::Object(body) = body else {
        return None;
    };
    Some(LaunchConfig {
        name: body["name"].as_str()?.to_string(),
        kind: body["type"].as_str()?.to_string(),
        request: "launch".into(),
        body,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StepCommand {
    Continue,
    StepOver,
    StepInto,
    StepOut,
    Pause,
}

/// Whether an adapter's error line says Python has no debugpy.
fn missing_debugpy(line: &str) -> bool {
    line.contains("No module named") && line.contains("debugpy")
}

/// Whether a file's breakpoints belong with `folder`: it is inside, or open.
fn in_scope(path: &Path, entry: &FileEntry, folder: Option<&Path>) -> bool {
    folder.is_some_and(|f| path.starts_with(f))
        || entry.buffer.as_ref().is_some_and(|b| b.upgrade().is_some())
}

/// Where a line the program is stopped at is shown.
#[derive(Clone, Debug, PartialEq)]
enum Place {
    File(PathBuf),
    Source(Entity<Buffer>),
}

/// The code of a stack frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameCode {
    File(PathBuf),
    /// Has no file; the adapter gives its text for this reference.
    Source(i64),
}

/// Where a frame's code is, if it has any.
pub fn frame_code(frame: &StackFrame) -> Option<FrameCode> {
    if frame.line == 0 {
        return None;
    }
    let source = frame.source.as_ref()?;
    // As the protocol says: the adapter's text goes before a path.
    if let Some(reference) = source.source_reference.filter(|r| *r > 0) {
        return Some(FrameCode::Source(reference));
    }
    let path = Path::new(source.path.as_deref()?);
    (path.is_absolute()).then(|| FrameCode::File(text::normalize_path(path)))
}

/// The name of a frame's file or other code, without folders.
pub fn frame_file_name(frame: &StackFrame) -> String {
    let source = frame.source.as_ref();
    let named = source.and_then(|s| s.path.as_deref().or(s.name.as_deref()));
    let last = named.and_then(|n| n.rsplit(['/', '\\']).find(|part| !part.is_empty()));
    let last = last.unwrap_or("code").chars().take(MAX_NAME_CHARS);
    last.filter(|c| !c.is_control()).collect()
}

/// The frame to show after a stop: the first with code the adapter does not play down
/// (js-debug does that for what `skipFiles` names), or else the first with code. A
/// "subtle" frame counts: debugpy calls all code outside the project that, and stepping
/// into a library must show the library.
fn first_shown(frames: &[StackFrame]) -> usize {
    let played_down = |f: &StackFrame| {
        let source = f
            .source
            .as_ref()
            .and_then(|s| s.presentation_hint.as_deref());
        source == Some("deemphasize")
    };
    let code = |f: &StackFrame| frame_code(f).is_some();
    (frames.iter().position(|f| code(f) && !played_down(f)))
        .or_else(|| frames.iter().position(code))
        .unwrap_or(0)
}

/// Keys for expanded entries: a path of names, separated by a character no name has.
pub fn scope_key(scope: &Scope) -> String {
    format!("scope\u{1f}{}", scope.name)
}

pub fn watch_key(index: usize) -> String {
    format!("watch\u{1f}{index}")
}

pub fn child_key(parent: &str, name: &str) -> String {
    format!("{parent}\u{1f}{name}")
}

fn strip_verified(list: &[Breakpoint]) -> Vec<Breakpoint> {
    list.iter()
        .map(|b| Breakpoint {
            verified: None,
            ..b.clone()
        })
        .collect()
}

/// A value from the adapter as one row shows it: a run of white space with a line break,
/// tab or other control character in it becomes one space, and it is cut at
/// [`MAX_VALUE_CHARS`].
fn cut(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_VALUE_CHARS * 4));
    let mut count = 0;
    let mut gap = false;
    for c in text.chars() {
        if c.is_control() {
            if !gap {
                let kept = out.trim_end_matches(' ').len();
                count -= out.len() - kept;
                out.truncate(kept);
            }
            gap = true;
            continue;
        }
        if gap && c == ' ' {
            continue;
        }
        if count + usize::from(gap) >= MAX_VALUE_CHARS {
            out.push('…');
            return out;
        }
        if std::mem::take(&mut gap) && !out.is_empty() {
            out.push(' ');
            count += 1;
        }
        out.push(c);
        count += 1;
    }
    out
}

fn stop_reason_text(reason: &str) -> String {
    match reason {
        "breakpoint" | "function breakpoint" | "data breakpoint" | "instruction breakpoint" => {
            "Paused on breakpoint".into()
        }
        "step" => "Paused after a step".into(),
        "exception" => "Paused on exception".into(),
        "pause" => "Paused".into(),
        "entry" => "Paused on entry".into(),
        "goto" => "Paused".into(),
        other if !other.is_empty() => format!("Paused ({other})"),
        _ => "Paused".into(),
    }
}

#[cfg(test)]
#[path = "debugger/tests.rs"]
mod session_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_texts() {
        let scope = Scope {
            name: "Locals".into(),
            variables_reference: 3,
            expensive: false,
        };
        assert_eq!(
            child_key(&scope_key(&scope), "x"),
            "scope\u{1f}Locals\u{1f}x"
        );
        assert_eq!(stop_reason_text("breakpoint"), "Paused on breakpoint");
        assert_eq!(stop_reason_text("odd"), "Paused (odd)");
        assert_eq!(
            cut(&"a".repeat(MAX_VALUE_CHARS + 3)).chars().count(),
            MAX_VALUE_CHARS + 1
        );
        let exact = "é".repeat(MAX_VALUE_CHARS);
        assert_eq!(cut(&exact), exact);
        assert_eq!(
            cut("ƒ require(path) {\r\n  …\n}"),
            "ƒ require(path) { …\n}".replace('\n', " ")
        );
        assert_eq!(cut("a\tb\u{7}c  d\n"), "a b c  d");
        assert_eq!(cut("\n  x"), "x");
        let frame = StackFrame {
            source: Some(Source {
                path: Some("relative.py".into()),
                ..Source::default()
            }),
            ..StackFrame::default()
        };
        assert_eq!(frame_code(&frame), None);
    }

    #[test]
    fn frames_with_code_of_interest_come_first() {
        let path = std::env::temp_dir().join("app.js");
        let frame = |path: Option<&Path>, reference: i64, hint: &str| StackFrame {
            line: 3,
            source: Some(Source {
                name: Some("<node_internals>/a/loader\u{7}".into()),
                path: path.map(|p| p.to_string_lossy().into_owned()),
                source_reference: Some(reference),
                presentation_hint: Some(hint.into()),
            }),
            ..StackFrame::default()
        };
        let app = frame(Some(&path), 0, "normal");
        let internal = frame(None, 8, "deemphasize");
        let nothing = StackFrame::default();
        assert_eq!(frame_code(&app), Some(FrameCode::File(path.clone())));
        assert_eq!(
            frame_code(&frame(Some(&path), 8, "")),
            Some(FrameCode::Source(8))
        );
        assert_eq!(frame_code(&nothing), None);
        assert_eq!(frame_file_name(&app), "app.js");
        assert_eq!(frame_file_name(&internal), "loader");
        assert_eq!(frame_file_name(&nothing), "code");
        let stack = [nothing.clone(), internal.clone(), app];
        assert_eq!(first_shown(&stack), 2);
        assert_eq!(first_shown(&stack[..2]), 1);
        assert_eq!(first_shown(&stack[..1]), 0);
        let mut library = frame(Some(&path), 0, "");
        library.presentation_hint = Some("subtle".into());
        assert_eq!(first_shown(&[library, stack[2].clone()]), 0);
    }

    #[test]
    fn breakpoints_stay_with_their_folder() {
        let entry = FileEntry::new(vec![Breakpoint::new(1)]);
        let root = std::env::temp_dir().join("proj");
        let inside = root.join("src").join("main.py");
        let other = std::env::temp_dir().join("proj2").join("main.py");
        assert!(in_scope(&inside, &entry, Some(&root)));
        // A sibling folder whose name starts the same is not inside.
        assert!(!in_scope(&other, &entry, Some(&root)));
        assert!(!in_scope(&inside, &entry, None));
    }

    #[test]
    fn missing_debugpy_is_recognized() {
        assert!(missing_debugpy(
            "python.exe: Error while finding module specification for 'debugpy.adapter' \
             (ModuleNotFoundError: No module named 'debugpy')"
        ));
        assert!(!missing_debugpy("No module named 'requests'"));
    }
}
