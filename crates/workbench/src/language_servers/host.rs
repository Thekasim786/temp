//! Programs of VS Code extensions, for the user who turned them on (ADR-032).
//!
//! They run in at most two programs of our own ([`extensions::programs`]): one with limits,
//! one for the extensions the user gave full access. Each talks to the editor as a language
//! server does, so it is one here: beside the others of every file in the open folder, with
//! what it offers told per file as extensions register it. What they ask besides (messages,
//! choices, commands) goes to the workspace as a [`HostRequest`].
//!
//! - **Only when needed.** A host starts when something one of its extensions waits for
//!   happens: a file of a language, a command, a file in the project.
//! - **Trusted folders only**, and only files in the open folder are told.
//! - **Limited extensions change no more than the user sees**: out of the blue, only files
//!   open in the editor.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use editor::{Decoration, Look, SignatureTriggers};
use extensions::programs::{self, CONTAINS, RUN_TASK, STARTED, one_line};
use extensions::{Access, NodeLimits};
use futures::channel::oneshot;
use futures::future::{Either, select};
use gpui::{AppContext as _, Context, EntityId, Hsla, SharedString, Task};
use keymap::Fact;
use lsp::edits::{FileOp, Step};
use lsp::lsp_types::{Position, Range, ServerCapabilities};
use lsp::position::{Encoding, range_from_lsp, to_lsp};
use lsp::registry::Role;
use lsp::server::Features;
use lsp::{Client, ResponseError, ServerSpec, registry, uri};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use text::Selection;
use ui::theme;

use super::web_pages::{PageEvent, PageKey};
use super::{
    Doc, Kind, LanguageServers, MAX_SERVERS, MAX_SYNC_BYTES, Output, Program, ServerMessage,
    ServerState, triggers_of,
};
use crate::extensions::{Extensions, InstalledProgram};
use crate::output::EXTENSIONS;

mod debug;

pub use debug::{AdapterAsk, Answered, Completed, ExtensionAdapter, ExtensionDebugger, Stage};
pub(crate) use debug::{denied_adapter, told_breakpoints};

const fn spec(id: &'static str) -> ServerSpec {
    ServerSpec {
        id,
        program: "node",
        args: &[],
        languages: &[],
        root_markers: &[],
        role: Role::Own,
    }
}

static LIMITED: ServerSpec = spec(EXTENSIONS);
static FULL: ServerSpec = spec("Extensions with full access");

/// How long the window has to be open before extensions that wait for that start.
const QUIET: Duration = Duration::from_millis(1500);
/// How often a host is asked whether it still answers, and how long that may take. An
/// extension that works without a pause keeps all others waiting.
const PING_EVERY: Duration = Duration::from_secs(30);
const PING_PATIENCE: Duration = Duration::from_secs(60);
/// How long "Run Task" waits for the tasks of extensions: their providers have a time of
/// their own in the host, but starting the extensions does not.
const TASKS_PATIENCE: Duration = Duration::from_secs(20);
/// Most cursors told, status items and notes kept, and changed files told at once.
const MAX_CURSORS: usize = 1000;
const MAX_ITEMS: usize = 10;
const MAX_NOTES: usize = 20;
const MAX_CHANGES: usize = 1000;
/// Most facts extensions tell for conditions, names in one, and items of one branch.
const MAX_CONTEXTS: usize = 2000;
const MAX_NAMES: usize = 1000;
const MAX_VIEW_ITEMS: usize = 2000;
const MAX_VIEWS: usize = 200;
/// Longest text of a status item, in characters.
const MAX_ITEM_TEXT: usize = 60;
/// The one command hosts run for code actions.
pub(super) const RUN_ACTION: &str = "knurl.runCodeAction";

/// What runs in a host.
#[derive(Clone, PartialEq)]
pub(super) struct HostProgram {
    pub access: Access,
    /// Ids and versions.
    extensions: Vec<(String, String)>,
    node: PathBuf,
    limits: NodeLimits,
    /// Why they can't show web pages, if they can't.
    no_pages: Option<&'static str>,
}

impl HostProgram {
    fn spec(&self) -> &'static ServerSpec {
        match self.access {
            Access::Limited => &LIMITED,
            Access::Full => &FULL,
        }
    }

    /// The program, its arguments and what it is told first. Disk I/O.
    pub fn command(&self, root: &Path) -> std::io::Result<(PathBuf, Vec<String>, Value)> {
        let ids: Vec<String> = self.extensions.iter().map(|(id, _)| id.clone()).collect();
        let folder = extensions::folder()
            .ok_or_else(|| std::io::Error::other("this system has no configuration folder"))?;
        let mut start = programs::start(&folder, self.access, &ids, Some(root), Some(self.limits))
            .map_err(|err| std::io::Error::other(format!("{err:#}")))?;
        if let Some(why) = self.no_pages {
            start.options.insert("noPages", json!(why));
        } else if let Some(Value::Array(extensions)) = start.options.get_mut("extensions") {
            for extension in extensions {
                let id = extension["id"].as_str().unwrap_or_default();
                let site = pages::Site::new(id, self.access == Access::Full);
                extension["site"] = json!(site.origin());
            }
        }
        Ok((self.node.clone(), start.arguments, json!(start.options)))
    }
}

/// What extensions offer for one document.
pub(super) struct Offers {
    said: Value,
    pub features: Arc<Features>,
    pub triggers: Rc<[SharedString]>,
    pub signature_triggers: Option<SignatureTriggers>,
}

/// What an extension shows in the status bar.
#[derive(Clone, Debug, PartialEq)]
pub struct HostItem {
    pub server: u64,
    pub id: u64,
    pub text: SharedString,
    pub tooltip: SharedString,
    pub click: bool,
    left: bool,
    priority: f64,
}

/// What an extension says of a view beside its items.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewState {
    pub view: String,
    pub title: Option<SharedString>,
    pub description: Option<SharedString>,
    pub message: Option<SharedString>,
    pub badge: Option<u64>,
}

/// One item of a view.
#[derive(Clone, Debug, PartialEq)]
pub struct ViewItem {
    pub key: SharedString,
    pub label: SharedString,
    pub description: SharedString,
    pub tooltip: SharedString,
    /// Whether it has items below it, and then whether it is open at first.
    pub open: Option<bool>,
    /// For conditions: `viewItem`.
    pub context: String,
    /// The file or folder whose icon it has.
    pub file: Option<SharedString>,
    pub folder: bool,
}

/// The items below one.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ViewItems {
    pub items: Vec<ViewItem>,
    /// How many more there are than can be shown.
    pub more: u64,
    /// The extension has not made the view yet.
    pub waiting: bool,
    /// It is a web page, this one.
    pub page: Option<PageKey>,
}

/// The items of `view` below `item` (all of them without one) are not the ones told.
#[derive(Clone, Debug, PartialEq)]
pub enum ViewChange {
    Items {
        view: String,
        item: String,
    },
    /// The program behind the views stopped.
    Gone,
}

impl gpui::EventEmitter<ViewChange> for LanguageServers {}

/// What a command of an extension is run on.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum RunOn {
    #[default]
    Nothing,
    File(PathBuf),
    Item {
        view: String,
        item: String,
    },
    /// What a `command:` link gives it, as JSON values.
    Arguments(Vec<Value>),
}

/// The editors as extensions know them.
#[derive(Clone, Debug, PartialEq)]
pub struct EditorState {
    pub active: Option<ActiveEditor>,
    pub visible: Vec<EntityId>,
    pub dark: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ActiveEditor {
    pub buffer: EntityId,
    pub version: u64,
    /// The main one first.
    pub selections: Vec<Selection>,
    /// The first and the last line on the screen.
    pub lines: (usize, usize),
    pub tab_size: usize,
    pub spaces: bool,
}

#[derive(Default)]
pub(super) struct Hosts {
    /// The open folder, while it is trusted.
    folder: Option<PathBuf>,
    /// What is to run there, once it is needed.
    plan: Vec<HostProgram>,
    /// What happened in the folder that extensions wait for.
    happened: Vec<String>,
    looking: Option<Task<()>>,
    /// Stopped by the user: they come back when something needs them, not before.
    pub dismissed: HashSet<u64>,
    /// As last told.
    editor: Option<EditorState>,
    /// By host: who waits until it runs.
    waiting: HashMap<u64, Vec<oneshot::Sender<()>>>,
    watching: HashMap<u64, Task<()>>,
    /// The ones that search symbols in the whole project.
    symbols: HashSet<u64>,
    items: Vec<HostItem>,
    /// What extensions told for conditions, and of their views; with the host it came from.
    contexts: HashMap<String, (u64, Fact)>,
    views: Vec<(u64, ViewState)>,
    /// By extension: what of it did not work, in words for the user.
    notes: HashMap<String, Vec<SharedString>>,
    /// The kinds of web pages extensions can bring back after a restart, by extension.
    /// Kept when a host stops: asked to, one without it says no.
    pub(super) serializers: HashSet<(String, String)>,
    /// Debug adapters that run in hosts.
    relays: debug::Relays,
}

/// Something an extension asks of the editor. If nobody answers, the answer is "nothing".
#[derive(Clone)]
pub struct HostRequest {
    /// The host that asks.
    pub host: u64,
    pub access: Access,
    /// It works on something the user started.
    pub acting: bool,
    pub ask: Ask,
    pub reply: Rc<HostReply>,
}

impl gpui::EventEmitter<HostRequest> for LanguageServers {}

/// An extension wants its output seen.
pub struct ShowChannel(pub String);

impl gpui::EventEmitter<ShowChannel> for LanguageServers {}

pub struct HostReply {
    client: Client,
    id: Value,
    done: Cell<bool>,
}

impl HostReply {
    fn send(&self, reply: Result<Value, ResponseError>) {
        if !self.done.replace(true) {
            let _ = self.client.respond(self.id.clone(), reply);
        }
    }

    pub fn answer(&self, value: Value) {
        self.send(Ok(value));
    }

    pub fn refuse(&self, reason: &str) {
        self.send(Err(ResponseError::new(-32000, reason)));
    }
}

impl Drop for HostReply {
    fn drop(&mut self) {
        self.answer(Value::Null);
    }
}

/// A terminal shown as soon as it is open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Show {
    /// The keyboard goes to it.
    #[serde(default)]
    pub focus: bool,
}

/// The requests, with texts as the extension wrote them: not trusted.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "camelCase")]
pub enum Ask {
    Message {
        extension: String,
        severity: String,
        text: String,
        #[serde(default)]
        detail: Option<String>,
        #[serde(default)]
        modal: bool,
        buttons: Vec<String>,
    },
    Pick {
        extension: String,
        #[serde(default)]
        title: Option<String>,
        /// Several can be chosen.
        #[serde(default)]
        many: bool,
        items: Vec<PickItem>,
    },
    ChooseFiles {
        extension: String,
        #[serde(default)]
        title: Option<String>,
        files: bool,
        folders: bool,
        many: bool,
    },
    ChooseNewFile {
        extension: String,
        #[serde(default)]
        start: Option<PathBuf>,
    },
    ShowView {
        view: String,
    },
    /// A terminal: one that runs a program, for one with full access; or a pseudoterminal
    /// (`pty`), which runs nothing and shows what the extension writes, for any.
    Terminal {
        /// Who asks, for a pseudoterminal: its tab names it.
        #[serde(default)]
        extension: Option<String>,
        name: String,
        /// Shown at once: asked with it, while the user may still wait on the extension.
        #[serde(default)]
        show: Option<Show>,
        #[serde(default)]
        pty: bool,
        #[serde(default)]
        program: Option<String>,
        #[serde(default)]
        arguments: Vec<String>,
        #[serde(default)]
        folder: Option<PathBuf>,
        #[serde(default)]
        env: Map<String, Value>,
    },
    TerminalText {
        id: u64,
        text: String,
    },
    /// Output for a pseudoterminal; answered once the next may come.
    TerminalWrite {
        id: u64,
        data: String,
    },
    /// A pseudoterminal ends, with its exit code if it has one.
    TerminalEnd {
        id: u64,
        #[serde(default)]
        code: Option<i32>,
    },
    TerminalName {
        id: u64,
        name: String,
    },
    /// A pseudoterminal's size, fixed by its extension; without both, the view's again.
    TerminalSize {
        id: u64,
        #[serde(default)]
        cols: Option<u32>,
        #[serde(default)]
        rows: Option<u32>,
    },
    TerminalShow {
        id: u64,
        focus: bool,
    },
    TerminalClose {
        id: u64,
    },
    /// A task to run, as `tasks::provided` reads it. `execution` is the host's name for
    /// this run.
    ExecuteTask {
        extension: String,
        execution: String,
        task: Value,
    },
    TerminateTask {
        execution: String,
    },
    Input {
        extension: String,
        #[serde(default)]
        prompt: Option<String>,
        #[serde(default)]
        value: Option<String>,
        #[serde(default)]
        password: bool,
    },
    OpenLink {
        extension: String,
        uri: String,
    },
    Select {
        uri: String,
        version: i32,
        /// Anchor and head, as lines and columns.
        selections: Vec<[u32; 4]>,
    },
    Reveal {
        uri: String,
        line: usize,
        #[serde(rename = "type")]
        how: u8,
    },
    Snippet {
        uri: String,
        version: i32,
        ranges: Vec<Range>,
        text: String,
    },
    Open {
        uri: String,
        #[serde(default)]
        selection: Option<[u32; 4]>,
    },
    Command {
        command: String,
    },
    Copy {
        text: String,
    },
    Secret {
        extension: String,
        op: String,
        key: String,
        #[serde(default)]
        value: Option<String>,
    },
    Configure {
        extension: String,
        key: String,
        value: Value,
    },
    Save {
        uri: String,
    },
    /// The content of the file of tab `tab`, which the user is saving in the extension's
    /// editor, as base64: written for an extension that may not write files itself.
    SaveCustom {
        tab: u64,
        data: String,
    },
    SaveAll,
    /// `debug.startDebugging`: a configuration of launch.json by name, or one of its own.
    StartDebugging {
        extension: String,
        #[serde(default)]
        name: Option<String>,
        #[serde(default)]
        configuration: Option<Map<String, Value>>,
        #[serde(default, rename = "noDebug")]
        no_debug: bool,
    },
    /// `debug.stopDebugging`: one session (as hosts name it), or all of them.
    StopDebugging {
        #[serde(default)]
        session: Option<String>,
    },
    /// `DebugSession.customRequest`.
    DebugRequest {
        session: String,
        command: String,
        #[serde(default)]
        arguments: Value,
    },
    /// `debug.addBreakpoints` and `debug.removeBreakpoints`.
    ChangeBreakpoints {
        extension: String,
        add: bool,
        breakpoints: Vec<ToldBreakpoint>,
    },
}

/// A breakpoint an extension adds or removes.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToldBreakpoint {
    pub path: PathBuf,
    pub line: usize,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub condition: Option<String>,
    #[serde(default)]
    pub hit_condition: Option<String>,
    #[serde(default)]
    pub log_message: Option<String>,
}

fn yes() -> bool {
    true
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct PickItem {
    pub label: String,
    #[serde(default)]
    pub detail: Option<String>,
    /// Chosen from the start, where several can be.
    #[serde(default)]
    pub picked: bool,
}

const PREFIX: &str = "knurl/";

fn read_ask(method: &str, params: Value) -> Option<Ask> {
    let method = method.strip_prefix(PREFIX)?;
    let ask = match params {
        Value::Null => json!({ "method": method }),
        params => json!({ "method": method, "params": params }),
    };
    serde_json::from_value(ask).ok()
}

pub(super) fn place([line, column]: [u32; 2]) -> Position {
    Position::new(line, column)
}

/// The settings as extensions see them: all but what belongs to the agents, which may hold
/// keys for their servers.
pub(crate) fn told_settings(settings: &Map<String, Value>) -> Value {
    let own = |key: &str| key == "agent" || key.starts_with("agent.");
    let told = settings.iter().filter(|(key, _)| !own(key));
    Value::Object(told.map(|(k, v)| (k.clone(), v.clone())).collect())
}

/// Whether an extension with limits may make this change, by what it is: unless the user
/// started it, it edits only files open in the editor, and creates, renames and deletes
/// nothing. Where the files are (inside the open folder, links followed, never in `.git`
/// or `.knurl`) is checked on disk off the UI thread when the edit is prepared, as for
/// every edit (`ServerEdit::confined`). Touches no disk.
fn may_change(steps: &[Step], root: &Path, acting: bool, is_open: impl Fn(&Path) -> bool) -> bool {
    // A file on another computer is not looked at, not even to refuse it later.
    let here = |path: &Path| !fileops::is_other_computer(path, Some(root));
    steps.iter().all(|step| match step {
        Step::Edit(file) => (acting || is_open(&file.path)) && here(&file.path),
        Step::Op(op) => {
            acting
                && match op {
                    FileOp::Create { path, .. } | FileOp::Delete { path, .. } => here(path),
                    FileOp::Rename { from, to, .. } => here(from) && here(to),
                }
        }
    })
}

/// The status items of one host's message.
fn read_items(server: u64, params: &Value) -> Vec<HostItem> {
    let items = params["items"].as_array().into_iter().flatten();
    items
        .filter_map(|item| {
            let text = one_line(item["text"].as_str()?, MAX_ITEM_TEXT);
            (!text.is_empty()).then(|| HostItem {
                server,
                id: item["id"].as_u64().unwrap_or(0),
                text: text.into(),
                tooltip: one_line(item["tooltip"].as_str().unwrap_or_default(), 300).into(),
                click: item["click"].as_bool().unwrap_or(false),
                left: item["left"].as_bool().unwrap_or(true),
                priority: item["priority"].as_f64().unwrap_or(0.),
            })
        })
        .take(MAX_ITEMS)
        .collect()
}

fn text_of(value: &Value, max: usize) -> Option<SharedString> {
    let text = one_line(value.as_str()?, max);
    (!text.is_empty()).then(|| text.into())
}

/// What an extension told for conditions.
fn read_fact(value: &Value) -> Option<Fact> {
    let text = |text: &str| -> String { text.chars().take(MAX_ITEM_CONTEXT).collect() };
    Some(match value {
        Value::Bool(is) => Fact::Is(*is),
        Value::String(one) => Fact::Text(text(one)),
        Value::Number(number) => Fact::Text(number.to_string()),
        Value::Array(list) => {
            let names = list.iter().filter_map(Value::as_str);
            Fact::List(names.take(MAX_NAMES).map(text).collect())
        }
        _ => return None,
    })
}

const MAX_ITEM_CONTEXT: usize = 300;

fn read_view(view: &Value) -> Option<ViewState> {
    Some(ViewState {
        view: view["view"].as_str()?.to_owned(),
        title: text_of(&view["title"], 100),
        description: text_of(&view["description"], 200),
        message: text_of(&view["message"], 1000),
        badge: view["badge"].as_u64().filter(|count| *count > 0),
    })
}

fn read_view_items(answer: &Value) -> ViewItems {
    let items = answer["items"].as_array().into_iter().flatten();
    let items = items.filter_map(|item| {
        let key = item["key"].as_str().filter(|key| key.len() <= 100)?;
        Some(ViewItem {
            key: key.to_owned().into(),
            label: text_of(&item["label"], 300).unwrap_or_default(),
            description: text_of(&item["description"], 300).unwrap_or_default(),
            tooltip: text_of(&item["tooltip"], 1000).unwrap_or_default(),
            open: match item["open"].as_u64() {
                Some(1) => Some(false),
                Some(2) => Some(true),
                _ => None,
            },
            context: (item["context"].as_str().unwrap_or_default().chars())
                .take(MAX_ITEM_CONTEXT)
                .collect(),
            file: text_of(&item["file"], 300),
            folder: item["folder"].as_bool().unwrap_or(false),
        })
    });
    ViewItems {
        items: items.take(MAX_VIEW_ITEMS).collect(),
        more: answer["more"].as_u64().unwrap_or(0),
        waiting: answer["waiting"].as_bool().unwrap_or(false),
        page: None,
    }
}

impl LanguageServers {
    // ------------------------------------------------------------------- the plan

    /// Works out again what should run: the folder, its trust, the extensions or what they
    /// may do are new. Hosts for something else are stopped, and new ones started in their
    /// place if they are needed.
    pub fn plan_hosts(&mut self, cx: &mut Context<Self>) {
        let store = Extensions::global(cx);
        let programs = store.map(|store| store.read(cx).programs().clone());
        let folder = self.trusted_open_folder().filter(|_| self.enabled());
        let mut plan = Vec::new();
        if let (Some(programs), Some(_)) = (programs.filter(|p| p.on()), &folder)
            && let Some((node, limits)) = programs.node.clone()
        {
            for access in [Access::Limited, Access::Full] {
                let extensions: Vec<_> = (programs.list.iter())
                    .filter(|p| p.access == access)
                    .map(|p| (p.id.clone(), p.version.clone()))
                    .collect();
                if !extensions.is_empty() {
                    plan.push(HostProgram {
                        access,
                        extensions,
                        node: node.clone(),
                        limits,
                        no_pages: programs.no_pages(),
                    });
                }
            }
        }
        if self.hosts.plan == plan && self.hosts.folder == folder {
            return;
        }
        if self.hosts.folder != folder {
            self.hosts.happened.clear();
        }
        self.hosts.plan = plan;
        self.hosts.folder = folder;
        self.hosts.looking = None;
        let outdated: Vec<u64> = (self.servers.iter())
            .filter(|server| match &server.program {
                Program::Host(program) => !self.is_planned(program, &server.root),
                _ => false,
            })
            .map(|server| server.id)
            .collect();
        for id in outdated {
            self.stop(id, cx);
        }
        if !self.hosts.plan.is_empty() {
            self.watch_folder(cx);
            self.wake_hosts(cx);
        }
        cx.notify();
    }

    /// Finds out in the background what of the project extensions wait for.
    fn watch_folder(&mut self, cx: &mut Context<Self>) {
        let Some(root) = self.hosts.folder.clone() else {
            return;
        };
        let mut patterns: Vec<String> = (self.planned(cx))
            .flat_map(|p| {
                p.program
                    .wanted_files()
                    .map(str::to_owned)
                    .collect::<Vec<_>>()
            })
            .collect();
        patterns.sort();
        patterns.dedup();
        self.hosts.looking = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { programs::found_in(&root, &patterns) })
                .await;
            let events = found
                .iter()
                .map(|file| format!("{CONTAINS}{file}"))
                .collect();
            this.update(cx, |this, cx| this.happened(events, cx)).ok();
            cx.background_executor().timer(QUIET).await;
            this.update(cx, |this, cx| this.happened(vec![STARTED.into()], cx))
                .ok();
        }));
    }

    /// The extensions of the plan.
    fn planned<'a>(&'a self, cx: &'a gpui::App) -> impl Iterator<Item = &'a InstalledProgram> {
        let programs = Extensions::global(cx).map(|store| store.read(cx).programs());
        (programs.into_iter().flat_map(|p| p.list.iter()))
            .filter(|p| self.hosts.plan.iter().any(|host| host.has(&p.id)))
    }

    fn happened(&mut self, mut events: Vec<String>, cx: &mut Context<Self>) {
        events.retain(|event| !self.hosts.happened.contains(event));
        if events.is_empty() {
            return;
        }
        for server in &self.servers {
            if let (Program::Host(_), ServerState::Running { client, .. }) =
                (&server.program, &server.state)
            {
                activate(client, &events, cx);
            }
        }
        self.hosts.happened.extend(events);
        self.wake_hosts(cx);
    }

    /// Starts the hosts of the plan that something waits for and that are not there.
    pub(super) fn wake_hosts(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.hosts.folder.clone() else {
            return;
        };
        let missing: Vec<HostProgram> = (self.hosts.plan.iter())
            .filter(|program| self.host_with(program.access).is_none())
            .cloned()
            .collect();
        if missing.is_empty() {
            return;
        }
        let languages: HashSet<&str> = (self.docs.values())
            .filter(|doc| doc.path.starts_with(&folder))
            .map(|doc| registry::language_id(doc.language).unwrap_or("plaintext"))
            .collect();
        let mut events: Vec<String> = (languages.into_iter())
            .map(|language| format!("onLanguage:{language}"))
            .collect();
        events.extend(self.hosts.happened.iter().cloned());
        for program in missing {
            let waited = (self.planned(cx))
                .filter(|p| program.has(&p.id))
                .any(|p| events.iter().any(|event| p.program.waits_for(event)));
            if waited {
                self.start_host(program, cx);
            }
        }
    }

    pub(super) fn is_planned(&self, program: &HostProgram, root: &Path) -> bool {
        self.hosts.folder.as_deref() == Some(root) && self.hosts.plan.contains(program)
    }

    /// The host with `access` that there is, whatever it does.
    fn host_with(&self, access: Access) -> Option<u64> {
        let is = |program: &Program| matches!(program, Program::Host(h) if h.access == access);
        (self.servers.iter())
            .find(|server| is(&server.program))
            .map(|server| server.id)
    }

    fn start_host(&mut self, program: HostProgram, cx: &mut Context<Self>) -> Option<u64> {
        let folder = self.hosts.folder.clone()?;
        if self.servers.len() >= MAX_SERVERS {
            let words = "Extensions were not started: too many language servers are running.";
            Output::write(EXTENSIONS, words, Kind::Warning, cx);
            return None;
        }
        let id = self.start(program.spec(), Program::Host(program), folder, cx);
        let docs: Vec<EntityId> = self.docs.keys().copied().collect();
        for doc in docs {
            self.join_hosts(doc, cx);
        }
        Some(id)
    }

    /// Opens document `id` in the hosts there are.
    pub(super) fn join_hosts(&mut self, id: EntityId, cx: &mut Context<Self>) {
        let Some(folder) = self.hosts.folder.as_deref() else {
            return;
        };
        let fits =
            |doc: &Doc| doc.path.starts_with(folder) && doc.rope.len_bytes() <= MAX_SYNC_BYTES;
        if !self.docs.get(&id).is_some_and(fits) {
            return;
        }
        // Taken out, so that it can be changed together with the servers.
        let Some(mut doc) = self.docs.remove(&id) else {
            return;
        };
        for index in 0..self.servers.len() {
            let server = &self.servers[index];
            let joins = matches!(server.program, Program::Host(_))
                && !matches!(server.state, ServerState::Stopping)
                && !doc.beside.contains(&server.id);
            if joins {
                doc.beside.push(server.id);
                self.join(index, id, &mut doc, cx);
            }
        }
        self.docs.insert(id, doc);
    }

    /// Stops the host with `access` until the plan is made again. Done when it is gone.
    pub fn stop_host(&mut self, access: Access, cx: &mut Context<Self>) -> Option<Task<()>> {
        let id = self.host_with(access)?;
        self.hosts.plan.retain(|program| program.access != access);
        self.stop(id, cx);
        Some(cx.spawn(async move |this, cx| {
            // A host that does not end is killed after 3 seconds.
            for _ in 0..100 {
                let gone = this.read_with(cx, |this, _| this.server(id).is_none());
                if gone.unwrap_or(true) {
                    return;
                }
                cx.background_executor()
                    .timer(Duration::from_millis(50))
                    .await;
            }
        }))
    }

    pub(super) fn is_host(&self, id: u64) -> bool {
        self.host_access(id).is_some()
    }

    /// Whether server `id` is a host of extensions with limits.
    pub(crate) fn is_limited_host(&self, id: u64) -> bool {
        self.host_access(id) == Some(Access::Limited)
    }

    pub(crate) fn host_access(&self, id: u64) -> Option<Access> {
        match &self.server(id)?.program {
            Program::Host(program) => Some(program.access),
            _ => None,
        }
    }

    // ------------------------------------------------------------------ their life

    /// What a host is told besides which extensions it runs.
    pub(super) fn host_options(&self) -> Value {
        json!({
            "settings": told_settings(&self.settings),
            "dark": theme::appearance() == theme::Appearance::Dark,
        })
    }

    pub(super) fn host_running(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(server) = self.server(id) else {
            return;
        };
        let (Program::Host(program), ServerState::Running { client, .. }) =
            (&server.program, &server.state)
        else {
            return;
        };
        let (program, client) = (program.clone(), client.clone());
        self.hosts.notes.retain(|id, _| !program.has(id));
        if let Some(state) = &self.hosts.editor {
            let _ = client.notify_raw("knurl/editor", self.editor_params(state));
        }
        activate(&client, &self.hosts.happened, cx);
        self.tell_debug_state(id, cx);
        for waiting in self.hosts.waiting.remove(&id).into_iter().flatten() {
            let _ = waiting.send(());
        }
        let watching = cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(PING_EVERY).await;
                let answer = client.request_raw::<Value>("knurl/ping", Value::Null);
                let late = cx.background_executor().timer(PING_PATIENCE);
                futures::pin_mut!(answer);
                match select(answer, late).await {
                    Either::Left((Ok(_), _)) => {}
                    // Closed: its message loop tells why.
                    Either::Left((Err(_), _)) => return,
                    Either::Right(_) => break,
                }
            }
            this.update(cx, |this, cx| {
                if let Some(server) = this.server_mut(id) {
                    server._task = None;
                }
                let why = format!("no answer for {} seconds", PING_PATIENCE.as_secs());
                this.exited(id, Some(why), cx);
            })
            .ok();
        });
        self.hosts.watching.insert(id, watching);
    }

    /// Forgets what came from host `id`: it stopped.
    pub(super) fn host_gone(&mut self, id: u64, cx: &mut Context<Self>) {
        self.hosts.waiting.remove(&id);
        // Not dropped here: it may be what found out.
        if let Some(watching) = self.hosts.watching.remove(&id) {
            watching.detach();
        }
        self.hosts.symbols.remove(&id);
        self.hosts.items.retain(|item| item.server != id);
        self.hosts.contexts.retain(|_, (host, _)| *host != id);
        self.hosts.views.retain(|(host, _)| *host != id);
        self.debug_host_gone(id);
        cx.emit(ViewChange::Gone);
        cx.emit(PageEvent::Gone { server: id });
        self.forget_published(id, cx);
        for doc in self.docs.values_mut() {
            if doc.offers.remove(&id).is_none() {
                continue;
            }
            if let Some(buffer) = doc.buffer.upgrade() {
                buffer.update(cx, |b, cx| {
                    b.clear_decorations(id, cx);
                    b.hints_outdated(cx);
                });
            }
        }
    }

    /// A host will not start again by itself: the user has to know.
    pub(super) fn host_gave_up(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(server) = self.server(id)
            && let ServerState::Stopped(reason) = &server.state
        {
            let words = format!(
                "{} {reason}. Restart it in the Processes view.",
                server.spec.id
            );
            cx.emit(ServerMessage(words.into()));
        }
    }

    // --------------------------------------------------------------- telling them

    pub fn has_hosts(&self) -> bool {
        !self.hosts.plan.is_empty() || !self.hosts.items.is_empty()
    }

    /// Tells the hosts what the user has in front, if that is new.
    pub fn tell_editor(&mut self, state: EditorState, cx: &mut Context<Self>) {
        if self.hosts.editor.as_ref() == Some(&state) {
            return;
        }
        let hosts: Vec<Client> = (self.servers.iter())
            .filter_map(|server| match (&server.program, &server.state) {
                (Program::Host(_), ServerState::Running { client, .. }) => Some(client.clone()),
                _ => None,
            })
            .collect();
        if !hosts.is_empty() {
            // The places are in the text on the screen.
            let buffer = (state.active.as_ref())
                .and_then(|active| self.docs.get(&active.buffer)?.buffer.upgrade());
            if let Some(buffer) = buffer {
                self.flush(&buffer, cx);
            }
            let params = self.editor_params(&state);
            let before = self.hosts.editor.as_ref();
            let turned = before.is_some_and(|before| before.dark != state.dark);
            for client in hosts {
                if turned {
                    let _ = client.notify_raw("knurl/theme", json!({ "dark": state.dark }));
                }
                let _ = client.notify_raw("knurl/editor", params.clone());
            }
        }
        self.hosts.editor = Some(state);
    }

    fn editor_params(&self, state: &EditorState) -> Value {
        let active = state.active.as_ref().and_then(|active| {
            let doc = self.docs.get(&active.buffer)?;
            if doc.buffer_version != active.version {
                return None;
            }
            let at = |offset: usize| {
                let place = to_lsp(&doc.rope, offset.min(doc.rope.len_chars()), Encoding::Utf16);
                [place.line, place.character]
            };
            let selections: Vec<_> = (active.selections.iter().take(MAX_CURSORS))
                .map(|s| {
                    let (anchor, head) = (at(s.anchor), at(s.head));
                    [anchor[0], anchor[1], head[0], head[1]]
                })
                .collect();
            Some(json!({
                "uri": doc.uri,
                "selections": selections,
                "visible": active.lines,
                "tabSize": active.tab_size,
                "insertSpaces": active.spaces,
            }))
        });
        let visible: Vec<_> = (state.visible.iter())
            .filter_map(|id| Some(&self.docs.get(id)?.uri))
            .collect();
        json!({ "active": active, "visible": visible })
    }

    /// Files in the open folder changed on disk.
    pub(super) fn tell_changes(&self, paths: &[PathBuf]) {
        for server in &self.servers {
            let (Program::Host(_), ServerState::Running { client, .. }) =
                (&server.program, &server.state)
            else {
                continue;
            };
            let changes: Vec<Value> = (paths.iter())
                .filter(|path| path.starts_with(&server.root))
                .filter_map(|path| Some(json!({ "uri": uri::from_path(path)?, "type": 2 })))
                .take(MAX_CHANGES)
                .collect();
            if !changes.is_empty() {
                let params = json!({ "changes": changes });
                let _ = client.notify_raw("workspace/didChangeWatchedFiles", params);
            }
        }
    }

    /// Runs a command of an extension for the user, starting its host if needed.
    pub fn run_extension(
        &mut self,
        extension: &str,
        command: &str,
        on: &RunOn,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        let mut params = json!({ "command": command });
        match on {
            RunOn::Nothing => {}
            RunOn::File(path) => params["uri"] = json!(uri::from_path(path)),
            RunOn::Item { view, item } => {
                params["view"] = json!(view);
                params["item"] = json!(item);
            }
            RunOn::Arguments(arguments) => params["args"] = json!(arguments),
        }
        match self.host_of(extension, cx) {
            Ok(id) => self.ask_host(id, "knurl/run", params, true, cx),
            Err(why) => Task::ready(Err(why.into())),
        }
    }

    // ---------------------------------------------------------------------- views

    /// The items of an extension's view below `item`, which starts its host if needed.
    pub fn view_items(
        &mut self,
        extension: &str,
        view: &str,
        item: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<ViewItems, String>> {
        let server = match self.host_of(extension, cx) {
            Ok(id) => id,
            Err(why) => return Task::ready(Err(why.into())),
        };
        let params = json!({ "view": view, "item": item });
        let asked = self.ask_host(server, "knurl/viewItems", params, false, cx);
        cx.background_spawn(async move {
            let answer = asked.await?;
            let page = answer["page"].as_u64();
            Ok(ViewItems {
                page: page.map(|page| PageKey { server, page }),
                ..read_view_items(&answer)
            })
        })
    }

    /// Tells an extension what the user did with a view, unless it does not run: then it
    /// has nothing to know.
    pub fn view_did(
        &mut self,
        extension: &str,
        view: &str,
        what: &str,
        item: &str,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        let host = (self.hosts.plan.iter())
            .find(|host| host.has(extension))
            .and_then(|host| self.host_with(host.access));
        let running = |id: &u64| {
            let state = self.server(*id).map(|server| &server.state);
            matches!(state, Some(ServerState::Running { .. }))
        };
        let Some(id) = host.filter(running) else {
            return Task::ready(Ok(Value::Null));
        };
        let params = json!({ "view": view, "what": what, "item": item });
        self.ask_host(id, "knurl/viewDid", params, what == "select", cx)
    }

    pub fn view_state(&self, view: &str) -> Option<&ViewState> {
        let mut views = self.hosts.views.iter().map(|(_, state)| state);
        views.find(|state| state.view == view)
    }

    /// What an extension told for conditions.
    pub fn told_fact(&self, key: &str) -> Option<&Fact> {
        self.hosts.contexts.get(key).map(|(_, fact)| fact)
    }

    /// A setting as conditions ask for it.
    pub fn setting_fact(&self, key: &str) -> Option<Fact> {
        read_fact(self.settings.get(key)?)
    }

    // ---------------------------------------------------------------------- tasks

    /// Asks the hosts for the tasks of their extensions, and for what makes the entries of
    /// tasks.json in `wanted` runnable (each the entry as written). A host is started if
    /// one of its extensions makes tasks: the user asked for them. Gives each host's
    /// answer, as `tasks.cjs` makes it; hosts that fail or take too long give none.
    pub fn extension_tasks(
        &mut self,
        wanted: &[Value],
        cx: &mut Context<Self>,
    ) -> Task<Vec<(u64, Value)>> {
        let makes_tasks = |program: &HostProgram, cx: &gpui::App| {
            let Some(store) = Extensions::global(cx) else {
                return false;
            };
            let programs = store.read(cx).programs();
            (program.extensions.iter()).any(|(id, _)| {
                programs.get(id).is_some_and(|p| {
                    !p.program.task_types.is_empty() || p.program.waits_for(RUN_TASK)
                })
            })
        };
        let params = json!({ "wanted": wanted });
        let mut asked = Vec::new();
        for program in self.hosts.plan.clone() {
            let running = (self.host_with(program.access))
                .and_then(|id| self.server(id))
                .is_some_and(|server| matches!(server.state, ServerState::Running { .. }));
            if !running && !makes_tasks(&program, cx) {
                continue;
            }
            if let Ok(id) = self.host_for(program, cx) {
                let answer = self.ask_host(id, "knurl/tasks", params.clone(), true, cx);
                asked.push((id, answer));
            }
        }
        let timer = cx.background_executor().timer(TASKS_PATIENCE);
        cx.spawn(async move |_, _| {
            let all = futures::future::join_all(asked.into_iter().map(
                async |(id, answer)| -> Option<(u64, Value)> { Some((id, answer.await.ok()?)) },
            ));
            match select(Box::pin(all), timer).await {
                Either::Left((answers, _)) => answers.into_iter().flatten().collect(),
                Either::Right(_) => Vec::new(),
            }
        })
    }

    /// Where to tell host `id` about the tasks of its extensions, while it runs.
    pub fn host_client(&self, id: u64) -> Option<Client> {
        match &self.server(id)?.state {
            ServerState::Running { client, .. } if self.is_host(id) => Some(client.clone()),
            _ => None,
        }
    }

    pub fn click_item(
        &mut self,
        item: &HostItem,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        let params = json!({ "id": item.id });
        self.ask_host(item.server, "knurl/clickStatus", params, true, cx)
    }

    /// Whether `extension` runs here now, or would when asked: what its editors need.
    pub fn runs(&self, extension: &str) -> bool {
        self.hosts.plan.iter().any(|host| host.has(extension))
    }

    /// The host that runs `extension`, started if it is not there.
    pub(super) fn host_of(
        &mut self,
        extension: &str,
        cx: &mut Context<Self>,
    ) -> Result<u64, &'static str> {
        let program = self.hosts.plan.iter().find(|host| host.has(extension));
        let Some(program) = program.cloned() else {
            return Err(if self.open_folder.is_none() {
                "open a folder first: extensions run in folders you trust"
            } else if self.trusted_open_folder().is_none() {
                "trust this folder first (Manage Workspace Trust)"
            } else {
                "it can't run now; the Extensions view says why"
            });
        };
        self.host_for(program, cx)
    }

    /// The host for `program`, started if it is not there.
    fn host_for(
        &mut self,
        program: HostProgram,
        cx: &mut Context<Self>,
    ) -> Result<u64, &'static str> {
        let Some(id) = self.host_with(program.access) else {
            return self
                .start_host(program, cx)
                .ok_or("too many programs are running");
        };
        match self.server(id).map(|server| &server.state) {
            Some(ServerState::Stopping) => Err("extensions are being restarted; try again soon"),
            Some(ServerState::Stopped(_)) => {
                self.restart_server(id, cx);
                Ok(id)
            }
            _ => Ok(id),
        }
    }

    /// Asks host `id` once it runs. `acting`: the user started it, so that it may do and
    /// ask what it may not out of the blue.
    pub(super) fn ask_host(
        &mut self,
        id: u64,
        method: &'static str,
        params: Value,
        acting: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        let running = move |this: &Self| match this.server(id).map(|server| &server.state) {
            Some(ServerState::Running { client, .. }) => Some(client.clone()),
            _ => None,
        };
        let ready = running(self).is_none().then(|| {
            let (ready, wait) = oneshot::channel();
            self.hosts.waiting.entry(id).or_default().push(ready);
            wait
        });
        cx.spawn(async move |this, cx| {
            if let Some(ready) = ready {
                ready
                    .await
                    .map_err(|_| "extensions could not be started; the Output view says why")?;
            }
            let request = this
                .update(cx, |this, _| {
                    let client = running(this)?;
                    let server = this.server_mut(id)?;
                    let acting = acting.then(|| server.acting.begin());
                    Some((client.request_raw::<Value>(method, params), acting))
                })
                .ok()
                .flatten()
                .ok_or("extensions stopped")?;
            // Held until the answer, or until whoever asked gives up and drops this.
            let (request, _acting) = request;
            let result = request.await;
            result.map_err(|err| one_line(&err.to_string(), 300))
        })
    }

    // -------------------------------------------------------------- what they say

    /// What extensions show in the status bar, in order.
    pub fn host_items(&self) -> &[HostItem] {
        &self.hosts.items
    }

    /// What of extension `id` did not work here so far.
    pub fn host_notes(&self, id: &str) -> &[SharedString] {
        self.hosts.notes.get(id).map_or(&[], Vec::as_slice)
    }

    pub(super) fn searches_symbols(&self, host: u64) -> bool {
        self.hosts.symbols.contains(&host)
    }

    pub(super) fn host_says(
        &mut self,
        id: u64,
        method: &str,
        params: Value,
        cx: &mut Context<Self>,
    ) {
        match method.strip_prefix(PREFIX).unwrap_or_default() {
            "offers" => self.take_offers(id, params, cx),
            "status" => {
                let items = read_items(id, &params);
                let all = &mut self.hosts.items;
                if all.iter().filter(|item| item.server == id).eq(&items) {
                    return;
                }
                all.retain(|item| item.server != id);
                all.extend(items);
                all.sort_by(|a, b| {
                    (b.left.cmp(&a.left)).then_with(|| b.priority.total_cmp(&a.priority))
                });
                cx.notify();
            }
            "context" => {
                let Some(key) = params["key"].as_str().filter(|key| key.len() <= 300) else {
                    return;
                };
                let fact = read_fact(&params["value"]);
                let contexts = &mut self.hosts.contexts;
                if contexts.get(key).map(|(_, known)| known) == fact.as_ref() {
                    return;
                }
                match fact {
                    Some(fact) if contexts.len() < MAX_CONTEXTS || contexts.contains_key(key) => {
                        contexts.insert(key.to_owned(), (id, fact));
                    }
                    _ => {
                        contexts.remove(key);
                    }
                }
                cx.notify();
            }
            "views" => {
                let views = params["views"].as_array().into_iter().flatten();
                let views: Vec<_> = (views.filter_map(read_view).take(MAX_VIEWS))
                    .map(|state| (id, state))
                    .collect();
                self.hosts.views.retain(|(host, _)| *host != id);
                self.hosts.views.extend(views);
                cx.notify();
            }
            "viewChanged" => {
                if let Some(view) = params["view"].as_str() {
                    let item = params["item"].as_str().unwrap_or_default().to_owned();
                    let view = view.to_owned();
                    cx.emit(ViewChange::Items { view, item });
                }
            }
            "output" => {
                let mut channel =
                    Output::channel_of(params["channel"].as_str().unwrap_or_default());
                // What a host says itself belongs to its own starts and stops.
                if channel == EXTENSIONS
                    && let Some(server) = self.server(id)
                {
                    channel = server.spec.id.into();
                }
                for line in params["lines"].as_array().into_iter().flatten() {
                    if let Some(line) = line.as_str() {
                        Output::write(&channel, line, Kind::Output, cx);
                    }
                }
            }
            "showOutput" => {
                // Out of the blue it would take the user's place away.
                if self.server(id).is_some_and(|server| server.acting.now()) {
                    let name = params["channel"].as_str().unwrap_or_default();
                    cx.emit(ShowChannel(Output::channel_of(name)));
                }
            }
            "missing" => self.note(id, &params, "Extensions can't add this here:", "what", cx),
            "denied" => self.note(id, &params, "It needs full access to", "what", cx),
            "failed" => self.note(id, &params, "It could not start:", "reason", cx),
            "decorations" => self.take_decorations(id, params, cx),
            "page" => self.page_asked(id, params, cx),
            "pageSerializer" => self.page_serializer(id, &params),
            "customDirty" => self.custom_dirty(id, &params, cx),
            what @ ("debugMessage" | "debugConsole") => self.debug_said(id, what, &params, cx),
            _ => {}
        }
    }

    fn note(&mut self, id: u64, params: &Value, words: &str, rest: &str, cx: &mut Context<Self>) {
        let Some(extension) = params["extension"].as_str() else {
            return;
        };
        let Some(Program::Host(program)) = self.server(id).map(|server| &server.program) else {
            return;
        };
        if !program.has(extension) {
            return;
        }
        let rest = one_line(params[rest].as_str().unwrap_or_default(), 300);
        let note = SharedString::from(format!("{words} {rest}"));
        let notes = self.hosts.notes.entry(extension.to_owned()).or_default();
        if notes.len() < MAX_NOTES && !notes.contains(&note) {
            notes.push(note);
            cx.notify();
        }
    }

    fn take_offers(&mut self, id: u64, mut params: Value, cx: &mut Context<Self>) {
        if let Some(all) = params["workspaceSymbols"].as_bool() {
            match all {
                true => self.hosts.symbols.insert(id),
                false => self.hosts.symbols.remove(&id),
            };
        }
        let documents = match params["documents"].take() {
            Value::Array(documents) => documents,
            _ => return,
        };
        let mut changed = false;
        for mut document in documents {
            let doc = (document["uri"].as_str())
                .and_then(uri::to_path)
                .and_then(|path| self.by_path.get(&path))
                .and_then(|doc| self.docs.get_mut(doc));
            let Some(doc) = doc.filter(|doc| doc.is_open_on(id)) else {
                continue;
            };
            let said = document["capabilities"].take();
            if doc.offers.get(&id).is_some_and(|known| known.said == said) {
                continue;
            }
            let Ok(capabilities) = serde_json::from_value::<ServerCapabilities>(said.clone())
            else {
                continue;
            };
            let features = Features {
                encoding: Encoding::Utf16,
                ..Features::from_capabilities(&capabilities)
            };
            let hinted = doc.offers.get(&id).is_some_and(|o| o.features.inlay_hints);
            let hints = features.inlay_hints != hinted;
            let (triggers, signature_triggers) = triggers_of(&features);
            doc.offers.insert(
                id,
                Offers {
                    said,
                    features: Arc::new(features),
                    triggers,
                    signature_triggers,
                },
            );
            changed = true;
            if let Some(buffer) = doc.buffer.upgrade().filter(|_| hints) {
                buffer.update(cx, |b, cx| b.hints_outdated(cx));
            }
        }
        if changed {
            cx.notify();
        }
    }

    fn take_decorations(&mut self, id: u64, params: Value, cx: &mut Context<Self>) {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Style {
            background: Option<String>,
            color: Option<String>,
            border: Option<String>,
            #[serde(default)]
            whole_line: bool,
            after: Option<String>,
            after_color: Option<String>,
        }
        type Mark = (u32, u32, u32, u32, Option<String>, Option<String>);
        #[derive(Deserialize)]
        struct Given {
            #[serde(rename = "type")]
            kind: String,
            uri: String,
            version: Option<i32>,
            style: Style,
            ranges: Vec<Mark>,
        }
        const MAX_AFTER: usize = 200;
        let Ok(given) = serde_json::from_value::<Given>(params) else {
            return;
        };
        let doc = uri::to_path(&given.uri)
            .and_then(|path| self.docs.get(self.by_path.get(&path)?))
            .filter(|doc| doc.is_open_on(id));
        let Some((doc, buffer)) = doc.and_then(|doc| Some((doc, doc.buffer.upgrade()?))) else {
            return;
        };
        // Drawn in the text they were made for, then moved with the edits since.
        let past = match given.version {
            Some(version) if version != doc.version => {
                let at = (doc.history.iter()).position(|(known, ..)| *known == version);
                match at {
                    Some(at) => at,
                    None => return,
                }
            }
            _ => doc.history.len(),
        };
        let rope = doc.history.get(past).map_or(&doc.rope, |(_, rope, _)| rope);
        let theme = theme::active();
        let color = |name: &Option<String>| -> Option<Hsla> {
            theme.find_color(name.as_deref()?).map(Into::into)
        };
        let style = &given.style;
        let after_color = color(&style.after_color);
        let mut list: Vec<Decoration> = (given.ranges.iter())
            .map(|(line, column, end_line, end_column, after, own_color)| {
                let range = Range::new(place([*line, *column]), place([*end_line, *end_column]));
                let words = after.as_ref().or(style.after.as_ref());
                let words = words.map(|words| one_line(words, MAX_AFTER));
                let color = color(own_color)
                    .or(after_color)
                    .unwrap_or_else(|| theme::muted_foreground().into());
                Decoration {
                    range: range_from_lsp(rope, range, Encoding::Utf16),
                    after: words
                        .filter(|words| !words.is_empty())
                        .map(|words| (words.into(), color)),
                }
            })
            .collect();
        for (_, _, edits) in doc.history.iter().skip(past) {
            editor::map_decorations(&mut list, edits);
        }
        let look = Look {
            background: color(&style.background),
            color: color(&style.color),
            border: color(&style.border),
            whole_line: style.whole_line,
        };
        let newer = doc.buffer_version;
        buffer.update(cx, |b, cx| {
            // Typed since the last flush: the next set will fit again.
            if b.version() == newer || list.is_empty() {
                b.set_decorations(id, given.kind.into(), look, list, cx);
            }
        });
    }

    /// A request of host `id`, passed to the workspace.
    pub(super) fn host_asks(
        &mut self,
        id: u64,
        request: Value,
        method: &str,
        params: Value,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server(id) else {
            return;
        };
        let (Program::Host(program), ServerState::Running { client, .. }) =
            (&server.program, &server.state)
        else {
            return;
        };
        let reply = HostReply {
            client: client.clone(),
            id: request,
            done: Cell::new(false),
        };
        let Some(ask) = read_ask(method, params) else {
            return reply.refuse("Knurl does not know this request");
        };
        let known = match &ask {
            Ask::Secret { extension, .. }
            | Ask::Configure { extension, .. }
            | Ask::ExecuteTask { extension, .. }
            | Ask::StartDebugging { extension, .. }
            | Ask::ChangeBreakpoints { extension, .. }
            | Ask::Terminal {
                extension: Some(extension),
                ..
            } => program.has(extension),
            _ => true,
        };
        if !known {
            return reply.refuse("there is no such extension");
        }
        cx.emit(HostRequest {
            host: id,
            access: program.access,
            acting: server.acting.now(),
            ask,
            reply: Rc::new(reply),
        });
    }

    /// Why the change host `id` wants to make is not made, if it is not.
    pub(super) fn host_edit_refused(&self, id: u64, steps: &[Step]) -> Option<&'static str> {
        let server = self.server(id)?;
        if self.host_access(id)? == Access::Full {
            return None;
        }
        let open = |path: &Path| self.by_path.contains_key(path);
        (!may_change(steps, &server.root, server.acting.now(), open)).then_some(
            "extensions with limits change files of the open folder, and by themselves only \
             ones open in the editor",
        )
    }
}

impl HostProgram {
    pub fn has(&self, extension: &str) -> bool {
        self.extensions.iter().any(|(id, _)| id == extension)
    }
}

/// Tells a host what happened. What goes wrong it says by itself.
fn activate(client: &Client, events: &[String], cx: &mut Context<LanguageServers>) {
    if events.is_empty() {
        return;
    }
    let done = client.request_raw::<Value>("knurl/activate", json!({ "events": events }));
    // Dropped, it would be cancelled.
    cx.background_spawn(async move {
        let _ = done.await;
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp::edits::FileEdit;

    #[test]
    fn requests_are_read_and_wrong_ones_refused() {
        let ask = |method: &str, params: Value| read_ask(method, params);
        assert_eq!(ask("knurl/saveAll", Value::Null), Some(Ask::SaveAll));
        assert_eq!(
            ask(
                "knurl/openLink",
                json!({ "extension": "A", "uri": "https://a.b" })
            ),
            Some(Ask::OpenLink {
                extension: "A".into(),
                uri: "https://a.b".into()
            })
        );
        assert_eq!(
            ask("knurl/reveal", json!({ "uri": "u", "line": 3, "type": 1 })),
            Some(Ask::Reveal {
                uri: "u".into(),
                line: 3,
                how: 1
            })
        );
        let message = json!({ "extension": "A", "severity": "info", "text": "hi", "buttons": [] });
        assert!(ask("knurl/message", message).is_some());
        assert_eq!(ask("knurl/reveal", json!({ "uri": "u", "line": -1 })), None);
        assert_eq!(ask("knurl/format", json!({})), None);
        let run = json!({ "extension": "a.b", "execution": "x1", "task": { "name": "t" } });
        assert!(matches!(
            ask("knurl/executeTask", run),
            Some(Ask::ExecuteTask { execution, .. }) if execution == "x1"
        ));
        assert_eq!(ask("knurl/executeTask", json!({ "task": {} })), None);
        assert_eq!(
            ask("knurl/terminateTask", json!({ "execution": "r2" })),
            Some(Ask::TerminateTask {
                execution: "r2".into()
            })
        );
        assert_eq!(ask("other/saveAll", Value::Null), None);
        // Pseudoterminals: what is not said is nothing, and wrong values are refused.
        let pty = json!({ "extension": "a.b", "name": "Log", "pty": true });
        assert!(matches!(
            ask("knurl/terminal", pty),
            Some(Ask::Terminal { pty: true, extension: Some(e), program: None, arguments, env, .. })
                if e == "a.b" && arguments.is_empty() && env.is_empty()
        ));
        let program = json!({ "name": "Sh", "program": "sh", "arguments": [], "env": {} });
        assert!(matches!(
            ask("knurl/terminal", program),
            Some(Ask::Terminal {
                pty: false,
                extension: None,
                ..
            })
        ));
        assert_eq!(
            ask(
                "knurl/terminalWrite",
                json!({ "id": 3, "data": "\u{1b}[31mx" })
            ),
            Some(Ask::TerminalWrite {
                id: 3,
                data: "\u{1b}[31mx".into()
            })
        );
        assert_eq!(
            ask("knurl/terminalWrite", json!({ "id": -1, "data": "x" })),
            None
        );
        assert_eq!(
            ask("knurl/terminalEnd", json!({ "id": 3, "code": null })),
            Some(Ask::TerminalEnd { id: 3, code: None })
        );
        assert_eq!(
            ask("knurl/terminalEnd", json!({ "id": 3, "code": 1e12 })),
            None
        );
        assert_eq!(
            ask("knurl/terminalSize", json!({ "id": 3, "cols": 80 })),
            Some(Ask::TerminalSize {
                id: 3,
                cols: Some(80),
                rows: None
            })
        );
        assert_eq!(
            ask("knurl/terminalSize", json!({ "id": 3, "cols": -5 })),
            None
        );
    }

    #[test]
    fn requests_about_debugging_are_read() {
        let ask = |method: &str, params: Value| read_ask(method, params);
        let start = json!({ "extension": "a.b", "noDebug": true, "parent": "4",
            "configuration": { "type": "mock", "name": "m", "request": "launch" } });
        assert!(matches!(
            ask("knurl/startDebugging", start),
            Some(Ask::StartDebugging {
                no_debug: true,
                name: None,
                configuration: Some(_),
                ..
            })
        ));
        let by_name = json!({ "extension": "a.b", "name": "Run" });
        assert!(matches!(
            ask("knurl/startDebugging", by_name),
            Some(Ask::StartDebugging {
                no_debug: false,
                name: Some(_),
                ..
            })
        ));
        let not_one = json!({ "extension": "a.b", "configuration": ["x"] });
        assert_eq!(ask("knurl/startDebugging", not_one), None);
        assert_eq!(
            ask("knurl/stopDebugging", json!({ "session": null })),
            Some(Ask::StopDebugging { session: None })
        );
        let request = json!({ "session": "3", "command": "evaluate", "arguments": null });
        assert!(matches!(
            ask("knurl/debugRequest", request),
            Some(Ask::DebugRequest { session, .. }) if session == "3"
        ));
        let change = json!({ "extension": "a.b", "add": true, "breakpoints": [
            { "path": "/a.py", "line": 2, "enabled": true, "condition": null,
              "hitCondition": "3", "logMessage": null }] });
        let Some(Ask::ChangeBreakpoints { breakpoints, .. }) =
            ask("knurl/changeBreakpoints", change)
        else {
            panic!("not read")
        };
        assert_eq!(breakpoints[0].hit_condition.as_deref(), Some("3"));
        let bad_line = json!({ "extension": "a.b", "add": true,
            "breakpoints": [{ "path": "/a.py", "line": -1 }] });
        assert_eq!(ask("knurl/changeBreakpoints", bad_line), None);
    }

    #[test]
    fn keys_of_agents_are_not_told() {
        let settings = json!({
            "agent.servers": { "x": { "env": { "KEY": "secret" } } },
            "agent": { "servers": {} },
            "agents.x": 1,
            "editor.tabSize": 2,
        });
        let told = told_settings(settings.as_object().unwrap());
        assert_eq!(told, json!({ "agents.x": 1, "editor.tabSize": 2 }));
    }

    #[test]
    fn limited_extensions_change_little() {
        let root = std::env::temp_dir().join(format!("may-change-{}", std::process::id()));
        let root = root.as_path();
        let edit = |path: &str| {
            Step::Edit(FileEdit {
                path: root.join(path),
                version: None,
                edits: Vec::new(),
            })
        };
        let open = |path: &Path| path.ends_with("open.txt");
        let may = |step: Step, acting| may_change(&[step], root, acting, open);
        assert!(may(edit("open.txt"), false));
        assert!(!may(edit("closed.txt"), false));
        assert!(may(edit("closed.txt"), true));
        let delete = |path: &str| {
            Step::Op(FileOp::Delete {
                path: root.join(path),
                recursive: false,
                ignore_if_not_exists: false,
            })
        };
        assert!(!may(delete("open.txt"), false));
        assert!(may(delete("open.txt"), true));
        // Where the files are is checked when the edit is prepared (apply_edit's tests);
        // a file on another computer is refused here already, without looking.
        #[cfg(windows)]
        {
            let far = |path: &str| {
                Step::Edit(FileEdit {
                    path: PathBuf::from(path),
                    version: None,
                    edits: Vec::new(),
                })
            };
            assert!(!may(far(r"\\host\share\open.txt"), true));
        }
    }

    #[test]
    fn status_items_are_bounded_and_plain() {
        let items: Vec<_> = (0..30)
            .map(|i| json!({ "id": i, "text": "a\nb\u{202e}".repeat(50), "click": true }))
            .collect();
        let items = read_items(1, &json!({ "items": items }));
        assert_eq!(items.len(), MAX_ITEMS);
        assert!(items[0].text.chars().count() <= MAX_ITEM_TEXT);
        assert!(!items[0].text.contains(['\n', '\u{202e}']));
        assert!(read_items(1, &json!({ "items": [{ "text": " " }, 7] })).is_empty());
    }
}
