//! Language servers for open documents: which server serves which file, starting and
//! stopping them, keeping them in sync with edits, and turning what they report into
//! the editor's problems, hovers, completions and definitions.
//!
//! - **Lazy.** A server starts when the first file it serves is opened, never at
//!   startup, and stops after it has served no open file for [`IDLE_SHUTDOWN`].
//! - **Trusted folders only.** Servers run code from the folder they serve (build
//!   scripts, macros, project tools), so they start only for files in a folder the
//!   user trusts ([`settings::TrustedFolders`]); the workspace asks once.
//! - **One server per (server, project root)**, shared by every open file in it.
//! - **Helpers.** Beside the server of its language a file can have others that add to it,
//!   such as ESLint's (see [`beside`]). Every one is told of every change; problems,
//!   completions, hovers and code actions of all are put together.
//! - **Off the UI thread.** Starting a process, decoding large replies and converting
//!   completion lists happen on background threads; requests are cancelled when a newer
//!   one replaces them.
//! - **Crashes** restart the server a few times with growing delays, then it stays
//!   stopped with the reason shown in the status bar until restarted by hand.

mod beside;
mod hints;
mod host;
mod lenses;
mod navigation;
mod on_save;
mod problems;
mod pull;
mod requests;
mod tokens;
mod vue;
mod web_pages;

pub use beside::TrustNeeded;
pub(crate) use host::told_settings;
pub use host::{
    ActiveEditor, AdapterAsk, Answered, Ask, Completed, EditorState, ExtensionAdapter,
    ExtensionDebugger, HostItem, HostReply, HostRequest, RunOn, ShowChannel, Stage, ToldBreakpoint,
    ViewChange, ViewItem, ViewItems, ViewState,
};
pub(crate) use host::{denied_adapter, told_breakpoints};
pub use lenses::{LensCommand, Runnable};
pub use navigation::{LocationKind, kind_name};
pub use problems::{Problem, ProblemAt};
pub use requests::{ApplyEditRequest, CodeAction, ServerEdit};
pub use web_pages::{CustomDo, CustomKind, PageAsk, PageEvent, PageKey};

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::debugger::ConsoleKind as Kind;
use crate::extensions::{ExtensionServer, Extensions};
use crate::output::Output;
use editor::{
    Buffer, BufferEvent, CodeLens, CompletionItem, CompletionKind, Completions, Diagnostic,
    Formatted, Found, Hover, HoverBlock, InlayHint, LanguageProvider, MAX_DIAGNOSTICS, SaveStep,
    SemanticToken, Severity, Signature, SignatureHelp, SignatureTriggers, SymbolHighlights,
};
use futures::StreamExt;
use gpui::{
    App, AppContext, Context, Entity, EntityId, Global, SharedString, Subscription, Task,
    WeakEntity,
};
use lsp::lsp_types::{self, NumberOrString};
use lsp::position::{Encoding, range_from_lsp, to_lsp};
use lsp::server::{Features, SyncKind};
use lsp::{Client, Incoming, ResponseError, ServerSpec, registry, uri};
use serde_json::{Map, Value, json};
use settings::TrustedFolders;
use text::Rope;
use text::ops::Edit;

/// A server that has served no open file for this long is stopped.
const IDLE_SHUTDOWN: Duration = Duration::from_secs(10 * 60);
/// How long a server may take to answer `initialize`.
const START_TIMEOUT: Duration = Duration::from_secs(60);
/// Most servers running at once.
const MAX_SERVERS: usize = 16;
/// Files larger than this are not sent to servers (no language features for them).
const MAX_SYNC_BYTES: usize = 16 * 1024 * 1024;
/// Crashes within [`CRASH_WINDOW`] after which a server is not restarted automatically.
const MAX_CRASHES: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(5 * 60);
/// Past versions of each document kept to place problems a server computed on them.
const HISTORY: usize = 64;
/// Files (open or not) whose problems are remembered.
const MAX_FILES_WITH_PROBLEMS: usize = 5000;
/// A server's own problem list for a file is cut to this many before converting.
const MAX_PUBLISHED: usize = MAX_DIAGNOSTICS;

/// What a document's server is doing, for the status bar.
#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    /// No server is known for the language.
    None,
    /// The folder is not trusted, so the server is not started.
    Restricted,
    /// The server program is not installed.
    NotInstalled(&'static str),
    /// The file is too large to send to a server.
    TooLarge,
    Disabled,
    Starting(&'static str),
    /// Running; with a progress message while it works (indexing, checking).
    Running(&'static str, Option<SharedString>),
    Stopped(&'static str, SharedString),
}

/// A language server as the Processes view lists it.
pub struct ServerInfo {
    pub id: u64,
    pub name: &'static str,
    pub root: PathBuf,
    /// "Running", "Starting", or why it stopped.
    pub state: SharedString,
    /// Open files it serves.
    pub files: usize,
    /// Its process tree, while it runs.
    pub meter: Option<procs::Meter>,
    /// On its way out (removed once it has exited).
    pub stopping: bool,
}

/// What registering a document found.
pub enum Registration {
    Done,
    /// The folder must be trusted first; ask about this folder.
    NeedsTrust(PathBuf),
}

struct Doc {
    buffer: WeakEntity<Buffer>,
    path: PathBuf,
    uri: String,
    language: &'static str,
    /// The server of its language, which answers what only one can, such as formatting (see
    /// also [`LanguageServers::symbol_server`]).
    server: Option<u64>,
    /// The servers beside it.
    beside: Vec<u64>,
    /// The text the servers have, and its version.
    rope: Rope,
    version: i32,
    /// The buffer version `rope` is (a request flushes newer text before it is sent, so
    /// the change events it already covered are skipped).
    buffer_version: u64,
    /// Earlier versions (oldest first) with the edits that led from each to the next.
    history: VecDeque<(i32, Rope, Rc<[Edit]>)>,
    /// What extensions offer for it, by the server they run in.
    offers: HashMap<u64, host::Offers>,
    /// The servers it is open on (didOpen sent).
    opened: Vec<u64>,
    /// Waiting for, or asking, a server for its problems.
    pulls: HashMap<u64, Task<()>>,
    /// Looking for the servers beside its own.
    looking: Option<Task<()>>,
    /// Whether that was done once.
    looked: bool,
    dirty: bool,
    /// Whether it waits for the folder to be trusted.
    waiting_trust: Option<PathBuf>,
    /// The open folder when it was registered (bounds its project root).
    folder: Option<PathBuf>,
    status: Status,
    _subscriptions: [Subscription; 2],
}

impl Doc {
    /// Every server it has, its language's first.
    fn servers(&self) -> impl Iterator<Item = u64> + '_ {
        self.server.into_iter().chain(self.beside.iter().copied())
    }

    fn is_open_on(&self, server: u64) -> bool {
        self.opened.contains(&server)
    }

    /// `server` no longer has it.
    fn closed_on(&mut self, server: u64) {
        self.opened.retain(|id| *id != server);
        self.pulls.remove(&server);
        self.offers.remove(&server);
    }
}

/// What to start for a server.
#[derive(Clone)]
enum Program {
    /// One the user installed.
    Installed {
        program: PathBuf,
        args: Vec<String>,
        /// What it is started with unless the settings say otherwise.
        options: Option<Value>,
    },
    /// One out of an extension.
    Extension(ExtensionServer),
    /// Our own, which runs the programs of extensions.
    Host(host::HostProgram),
}

struct Server {
    id: u64,
    spec: &'static ServerSpec,
    root: PathBuf,
    program: Program,
    state: ServerState,
    docs: HashSet<EntityId>,
    /// Work in progress, by token: title and the latest message.
    progress: Vec<(String, SharedString)>,
    crashes: VecDeque<Instant>,
    triggers: Rc<[SharedString]>,
    /// Characters that open and that update signature help, when the server has it.
    signature_triggers: Option<SignatureTriggers>,
    /// It tells problems by itself, so it is not asked for them.
    pushes: bool,
    /// The last thing that went wrong with it, so that it is written down once.
    complaint: Option<String>,
    /// Commands the user chose that are running on it; while any is, the edits it
    /// asks to apply are accepted.
    acting: Acting,
    idle_task: Option<Task<()>>,
    _task: Option<Task<()>>,
}

/// How long one thing the user started counts as the user acting. A command may wait for
/// the user (a quick pick) before it edits; one whose program never answers must not
/// leave the server free to act for good.
const ACTING_AT_MOST: Duration = Duration::from_secs(120);

/// What the user started that runs on a server now, each with when it began. One ends
/// when its [`ActingNow`] is dropped: answered, failed, or given up on by its caller.
#[derive(Default)]
struct Acting(Rc<std::cell::RefCell<ActingList>>);

#[derive(Default)]
struct ActingList {
    next: u64,
    running: Vec<(u64, Instant)>,
}

/// One thing the user started, for as long as it is held.
struct ActingNow {
    list: std::rc::Weak<std::cell::RefCell<ActingList>>,
    number: u64,
}

impl Acting {
    fn begin(&self) -> ActingNow {
        let mut list = self.0.borrow_mut();
        let number = list.next;
        list.next += 1;
        list.running.push((number, Instant::now()));
        ActingNow {
            list: Rc::downgrade(&self.0),
            number,
        }
    }

    /// Whether the user is acting: something they started runs, and began lately.
    fn now(&self) -> bool {
        (self.0.borrow().running.iter()).any(|(_, began)| began.elapsed() < ACTING_AT_MOST)
    }
}

impl Drop for ActingNow {
    fn drop(&mut self) {
        if let Some(list) = self.list.upgrade() {
            list.borrow_mut().running.retain(|(n, _)| *n != self.number);
        }
    }
}

enum ServerState {
    Starting,
    Running {
        client: Client,
        features: Arc<Features>,
        /// Kept so the server dies with this entry.
        _process: jsonrpc::process::ServerProcess,
    },
    Stopping,
    Stopped(SharedString),
}

/// A server's problem list for one file, as it sent it.
struct Published {
    server: u64,
    errors: usize,
    warnings: usize,
    diagnostics: Vec<lsp_types::Diagnostic>,
}

pub struct LanguageServers {
    servers: Vec<Server>,
    docs: HashMap<EntityId, Doc>,
    by_path: HashMap<PathBuf, EntityId>,
    /// By file, one list for each server that has something to say about it.
    published: HashMap<PathBuf, Vec<Published>>,
    /// Bumped whenever the problems listed change (see [`Self::problems`]).
    problems_generation: u64,
    totals: (usize, usize),
    /// What tasks found in their output, by the task's label; and how many errors and
    /// warnings of it the servers did not report as well.
    task_problems: std::collections::BTreeMap<String, Vec<problems::TaskProblem>>,
    task_totals: (usize, usize),
    trust: TrustedFolders,
    /// The folder open in the window.
    open_folder: Option<PathBuf>,
    settings: Map<String, Value>,
    next_server: u64,
    /// Questions of Vue's servers (by id) that wait for TypeScript's to start.
    questions: Vec<(u64, lsp::vue::Question)>,
    hosts: host::Hosts,
    _quit: Subscription,
}

struct GlobalServers(Entity<LanguageServers>);

impl Global for GlobalServers {}

/// Creates the manager, installs it as the editor's language provider, and applies the
/// user's settings. Call once at startup.
pub fn init(settings: &settings::Settings, cx: &mut App) {
    let trust = TrustedFolders::load();
    let other = settings.other.clone();
    let entity = cx.new(|cx| LanguageServers {
        servers: Vec::new(),
        docs: HashMap::new(),
        by_path: HashMap::new(),
        published: HashMap::new(),
        problems_generation: 0,
        totals: (0, 0),
        task_problems: Default::default(),
        task_totals: (0, 0),
        trust,
        open_folder: None,
        settings: other,
        next_server: 1,
        questions: Vec::new(),
        hosts: Default::default(),
        _quit: cx.on_app_quit(LanguageServers::shut_down_all),
    });
    cx.set_global(GlobalServers(entity.clone()));
    editor::set_language_provider(Rc::new(Provider(entity)), cx);
}

impl LanguageServers {
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalServers>().map(|g| g.0.clone())
    }

    /// New settings: servers are told their section changed.
    pub fn set_settings(&mut self, settings: &settings::Settings, cx: &mut Context<Self>) {
        if self.settings == settings.other {
            return;
        }
        self.settings = settings.other.clone();
        // Hints may have been turned on or off.
        self.hints_outdated(None, cx);
        for server in &self.servers {
            if let ServerState::Running { client, .. } = &server.state {
                let settings = match server.program {
                    Program::Host(_) => host::told_settings(&self.settings),
                    _ => lsp::config::section(&self.settings, server.spec.id),
                };
                let _ = client.notify_raw(
                    "workspace/didChangeConfiguration",
                    json!({ "settings": settings }),
                );
            }
        }
        // Servers may have been turned off.
        self.plan_hosts(cx);
    }

    fn server_settings(&self, id: &str) -> Value {
        lsp::config::section(&self.settings, &format!("languageServers.{id}"))
    }

    /// The version of `buffer`'s document the server has, while it is open there.
    pub fn server_version(&self, buffer: EntityId) -> Option<i32> {
        self.docs
            .get(&buffer)
            .filter(|d| !d.opened.is_empty())
            .map(|d| d.version)
    }

    /// An editor setting for `buffer`'s language: a `"[langId]"` block in
    /// settings.json wins over the top-level value.
    fn editor_setting(&self, buffer: EntityId, key: &str) -> Option<&Value> {
        self.setting_for(buffer, None, key)
    }

    /// [`Self::editor_setting`], with `fallback` as the language id for a document no
    /// server knows.
    fn setting_for(&self, buffer: EntityId, fallback: Option<&str>, key: &str) -> Option<&Value> {
        self.language_setting(buffer, fallback, key)
            .or_else(|| self.settings.get(key))
    }

    /// What the block of `buffer`'s language says of `key`.
    fn language_setting(
        &self,
        buffer: EntityId,
        fallback: Option<&str>,
        key: &str,
    ) -> Option<&Value> {
        let language = self
            .docs
            .get(&buffer)
            .and_then(|d| registry::language_id(d.language))
            .or(fallback)?;
        self.settings.get(&format!("[{language}]"))?.get(key)
    }

    /// Whether `editor.formatOnSave` is on for the document.
    fn format_on_save(&self, buffer: EntityId) -> bool {
        self.editor_setting(buffer, "editor.formatOnSave") == Some(&Value::Bool(true))
    }

    /// `editor.inlayHints.enabled`: on unless `"off"` or `"offUnlessPressed"` (holding
    /// keys to show them is not supported yet, so the "pressed" forms act as their
    /// plain state).
    fn inlay_hints_enabled(&self, buffer: EntityId) -> bool {
        !matches!(
            self.editor_setting(buffer, "editor.inlayHints.enabled"),
            Some(Value::String(s)) if s == "off" || s == "offUnlessPressed"
        ) && self.editor_setting(buffer, "editor.inlayHints.enabled") != Some(&Value::Bool(false))
    }

    /// Whether the setting `key`, on by default, is `false` for the document.
    fn turned_off(&self, buffer: &Entity<Buffer>, key: &str) -> bool {
        self.editor_setting(buffer.entity_id(), key) == Some(&Value::Bool(false))
    }

    /// `editor.occurrencesHighlight`: on unless `false` or `"off"`.
    fn occurrences_highlight(&self, buffer: EntityId) -> bool {
        !matches!(
            self.editor_setting(buffer, "editor.occurrencesHighlight"),
            Some(Value::Bool(false))
        ) && !matches!(
            self.editor_setting(buffer, "editor.occurrencesHighlight"),
            Some(Value::String(s)) if s == "off"
        )
    }

    fn enabled(&self) -> bool {
        self.settings.get("languageServers.enabled") != Some(&Value::Bool(false))
    }

    /// Errors and warnings in all files, from servers and tasks.
    pub fn totals(&self) -> (usize, usize) {
        (
            self.totals.0 + self.task_totals.0,
            self.totals.1 + self.task_totals.1,
        )
    }

    pub fn status_for(&self, buffer: EntityId) -> Status {
        let Some(doc) = self.docs.get(&buffer) else {
            return Status::None;
        };
        if let Some(server) = doc.server.and_then(|id| self.server(id)) {
            let name = server.spec.id;
            return match &server.state {
                ServerState::Starting => Status::Starting(name),
                ServerState::Running { .. } => {
                    Status::Running(name, server.progress.last().map(|(_, m)| m.clone()))
                }
                ServerState::Stopping => Status::Starting(name),
                ServerState::Stopped(reason) => Status::Stopped(name, reason.clone()),
            };
        }
        doc.status.clone()
    }

    /// The servers, for the Processes view.
    pub fn servers(&self) -> Vec<ServerInfo> {
        self.servers
            .iter()
            .map(|s| {
                let (state, meter): (SharedString, _) = match &s.state {
                    ServerState::Starting => ("Starting".into(), None),
                    ServerState::Running { _process, .. } => ("Running".into(), _process.meter()),
                    ServerState::Stopping => ("Stopping".into(), None),
                    ServerState::Stopped(reason) => (reason.clone(), None),
                };
                ServerInfo {
                    id: s.id,
                    name: s.spec.id,
                    root: s.root.clone(),
                    state,
                    files: s.docs.len(),
                    meter,
                    stopping: matches!(s.state, ServerState::Stopping),
                }
            })
            .collect()
    }

    /// Stops server `id` (from the Processes view); its files go without one until
    /// Restart Language Server or until they are opened again.
    pub fn stop_server(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.is_host(id) {
            self.hosts.dismissed.insert(id);
        }
        self.stop(id, cx);
    }

    /// The trusted folder that `folder` gets its trust from (itself or one above it).
    pub fn trusted_by(&self, folder: &Path) -> Option<PathBuf> {
        self.trust.trusted_by(folder).map(Path::to_path_buf)
    }

    /// Tells which folder is open in the window.
    pub fn set_open_folder(&mut self, folder: Option<&Path>, cx: &mut Context<Self>) {
        if self.open_folder.as_deref() != folder {
            self.open_folder = folder.map(Path::to_path_buf);
            self.plan_hosts(cx);
        }
    }

    /// The open folder, if it is trusted. Never a folder above it, also if that is where the
    /// trust comes from.
    pub fn trusted_open_folder(&self) -> Option<PathBuf> {
        let folder = self.open_folder.as_deref()?;
        self.trusted_by(folder)?;
        Some(folder.to_path_buf())
    }

    // ---------------------------------------------------------------- documents

    /// Starts serving `buffer` if a server exists for its language. `folder` is the
    /// open folder (it bounds the project root and is what gets trusted).
    pub fn register(
        &mut self,
        buffer: &Entity<Buffer>,
        folder: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Registration {
        let id = buffer.entity_id();
        let (path, language, len, rope, dirty, buffer_version) = {
            let b = buffer.read(cx);
            let Some(path) = b.doc().path.clone() else {
                return Registration::Done;
            };
            (
                path,
                b.language_name(),
                b.doc().rope.len_bytes(),
                b.doc().rope.clone(),
                b.doc().dirty,
                b.version(),
            )
        };
        if let Some(doc) = self.docs.get(&id) {
            if doc.path == path && doc.language == language {
                return match &doc.waiting_trust {
                    Some(folder) if !self.trust.is_trusted(folder) => {
                        Registration::NeedsTrust(folder.clone())
                    }
                    _ => Registration::Done,
                };
            }
            self.unregister(id, cx);
        }
        let Some(uri) = uri::from_path(&path) else {
            return Registration::Done;
        };
        let subscriptions = [
            cx.subscribe(buffer, Self::on_buffer_event),
            cx.observe_release(buffer, move |this, _, cx| this.unregister(id, cx)),
        ];
        let mut doc = Doc {
            buffer: buffer.downgrade(),
            path: path.clone(),
            uri,
            language,
            server: None,
            beside: Vec::new(),
            rope,
            version: 0,
            buffer_version,
            history: VecDeque::new(),
            offers: HashMap::new(),
            opened: Vec::new(),
            pulls: HashMap::new(),
            looking: None,
            looked: false,
            dirty,
            waiting_trust: None,
            folder: folder.map(Path::to_path_buf),
            status: Status::None,
            _subscriptions: subscriptions,
        };
        self.by_path.insert(path.clone(), id);
        // Problems already reported for this file (a check run before it was opened).
        if let Some(published) = self.published.get(&path) {
            let list = (published.iter())
                .flat_map(|p| {
                    convert_all(
                        &p.diagnostics,
                        &doc.rope,
                        self.encoding_of(p.server),
                        p.server,
                    )
                })
                .collect();
            buffer.update(cx, |b, cx| b.set_diagnostics(list, cx));
            self.problems_generation += 1;
        }

        let outcome = self.attach(&mut doc, id, folder, len, cx);
        self.docs.insert(id, doc);
        self.look_beside(id, cx);
        self.join_hosts(id, cx);
        self.wake_hosts(cx);
        cx.notify();
        outcome
    }

    /// Picks (and starts if needed) the server for `doc`.
    fn attach(
        &mut self,
        doc: &mut Doc,
        id: EntityId,
        folder: Option<&Path>,
        len: usize,
        cx: &mut Context<Self>,
    ) -> Registration {
        let candidates: Vec<&'static ServerSpec> = registry::servers_for(doc.language).collect();
        if candidates.is_empty() {
            doc.status = Status::None;
            return Registration::Done;
        }
        if !self.enabled() {
            doc.status = Status::Disabled;
            return Registration::Done;
        }
        if len > MAX_SYNC_BYTES {
            doc.status = Status::TooLarge;
            return Registration::Done;
        }
        // The first installed server, unless settings turn it off or point elsewhere;
        // otherwise one that an extension brought.
        let wanted = || candidates.iter().filter(|spec| !self.is_off(spec));
        let installed = wanted().find_map(|spec| Some((*spec, self.sought(spec).find()?)));
        let chosen = installed.or_else(|| {
            let store = Extensions::global(cx)?;
            let store = store.read(cx);
            wanted()
                .find_map(|spec| Some((*spec, Program::Extension(store.server(spec.id)?.clone()))))
        });
        let Some((spec, program)) = chosen else {
            doc.status = Status::NotInstalled(candidates[0].program);
            return Registration::Done;
        };
        if matches!(&program, Program::Extension(server) if !server.has_node()) {
            doc.status = Status::NotInstalled(ExtensionServer::NEEDS);
            return Registration::Done;
        }
        let root = registry::find_root(&doc.path, spec.root_markers, folder)
            .unwrap_or_else(|| doc.path.parent().map(Path::to_path_buf).unwrap_or_default());
        // A file outside the open folder (a library source reached through Go to
        // Definition) joins a server already running for the language.
        let outside = folder.is_none_or(|f| !doc.path.starts_with(f));
        let existing = self
            .servers
            .iter()
            .position(|s| s.spec.id == spec.id && s.root == root)
            .or_else(|| {
                outside
                    .then(|| {
                        self.servers.iter().position(|s| {
                            s.spec.id == spec.id && !matches!(s.state, ServerState::Stopped(_))
                        })
                    })
                    .flatten()
            });
        if let Some(index) = existing {
            doc.server = Some(self.servers[index].id);
            self.join(index, id, doc, cx);
            return Registration::Done;
        }
        let trust_folder = match folder {
            Some(f) if doc.path.starts_with(f) => f.to_path_buf(),
            _ => root.clone(),
        };
        if !self.trust.is_trusted(&trust_folder) {
            doc.status = Status::Restricted;
            doc.waiting_trust = Some(trust_folder.clone());
            return Registration::NeedsTrust(trust_folder);
        }
        if self.servers.len() >= MAX_SERVERS {
            doc.status = Status::Stopped(spec.id, "too many language servers are running".into());
            return Registration::Done;
        }
        let server_id = self.start(spec, program, root, cx);
        if let Some(server) = self.server_mut(server_id) {
            server.docs.insert(id);
        }
        doc.server = Some(server_id);
        Registration::Done
    }

    /// Whether the settings turn a server off.
    fn is_off(&self, spec: &ServerSpec) -> bool {
        self.server_settings(spec.id).get("enabled") == Some(&Value::Bool(false))
    }

    /// The program to look for: the server's own, unless settings point elsewhere.
    fn sought(&self, spec: &ServerSpec) -> Sought {
        let config = self.server_settings(spec.id);
        let command = config.get("command").and_then(Value::as_str);
        let args = match config.get("args").and_then(Value::as_array) {
            Some(list) => (list.iter())
                .filter_map(Value::as_str)
                .take(64)
                .map(str::to_string)
                .collect(),
            None => spec.args.iter().map(|a| a.to_string()).collect(),
        };
        Sought {
            program: command.unwrap_or(spec.program).to_owned(),
            args,
        }
    }

    /// Adds document `id` to the ones that the server at `index` serves.
    fn join(&mut self, index: usize, id: EntityId, doc: &mut Doc, cx: &mut Context<Self>) {
        let server = &mut self.servers[index];
        server.docs.insert(id);
        server.idle_task = None;
        let server_id = server.id;
        if let ServerState::Running {
            client, features, ..
        } = &server.state
        {
            open_doc(server_id, client, features, doc);
            self.ask_soon(id, doc, server_id, Duration::ZERO, cx);
        }
    }

    fn unregister(&mut self, id: EntityId, cx: &mut Context<Self>) {
        let Some(doc) = self.docs.remove(&id) else {
            return;
        };
        if self.by_path.get(&doc.path) == Some(&id) {
            self.by_path.remove(&doc.path);
        }
        if self.published.contains_key(&doc.path) {
            // Its problems are listed from the server's copy again.
            self.problems_generation += 1;
        }
        for server_id in doc.servers() {
            let is_host = self.is_host(server_id);
            let Some(server) = self.server_mut(server_id) else {
                continue;
            };
            server.docs.remove(&id);
            if let ServerState::Running { client, .. } = &server.state
                && doc.is_open_on(server_id)
            {
                let _ = client.notify_raw(
                    "textDocument/didClose",
                    json!({ "textDocument": { "uri": doc.uri } }),
                );
            }
            // Extensions work without open files too.
            if server.docs.is_empty() && !is_host {
                server.idle_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(IDLE_SHUTDOWN).await;
                    this.update(cx, |this, cx| this.stop(server_id, cx)).ok();
                }));
            }
        }
        cx.notify();
    }

    fn on_buffer_event(
        &mut self,
        buffer: Entity<Buffer>,
        event: &BufferEvent,
        cx: &mut Context<Self>,
    ) {
        let id = buffer.entity_id();
        match event {
            BufferEvent::Changed {
                edits,
                text,
                version,
                ..
            } => {
                self.apply_text(id, edits.clone(), text, *version);
                self.ask_again(Some(id), None, cx);
            }
            BufferEvent::FileChanged => {
                let (path, language, dirty) = {
                    let b = buffer.read(cx);
                    (b.doc().path.clone(), b.language_name(), b.doc().dirty)
                };
                let Some(doc) = self.docs.get_mut(&id) else {
                    return;
                };
                if path.as_ref() != Some(&doc.path) || language != doc.language {
                    // Renamed or saved under another name, or its language changed:
                    // close it and serve it again as what it is now.
                    let folder = doc.folder.clone();
                    self.unregister(id, cx);
                    self.register(&buffer, folder.as_deref(), cx);
                    return;
                }
                let saved = doc.dirty && !dirty;
                doc.dirty = dirty;
                if !saved {
                    return;
                }
                for &open in &doc.opened {
                    if let Some(server) = self.servers.iter().find(|s| s.id == open)
                        && let ServerState::Running {
                            client, features, ..
                        } = &server.state
                        && let Some(include_text) = features.save
                    {
                        let mut params = json!({ "textDocument": { "uri": doc.uri } });
                        if include_text {
                            params["text"] = Value::String(doc.rope.to_string());
                        }
                        let _ = client.notify_raw("textDocument/didSave", params);
                    }
                }
                self.ask_again(Some(id), None, cx);
            }
            BufferEvent::SyntaxUpdated
            | BufferEvent::DiagnosticsUpdated
            | BufferEvent::HintsOutdated
            | BufferEvent::StyleChanged
            | BufferEvent::BreakpointsChanged => {}
        }
    }

    /// Brings the server's copy of `buffer` up to date now, so a request sent next
    /// is about the text the user sees: change events are delivered only after the
    /// keystroke that made them is handled, which is after it asked for completions.
    pub fn flush(&mut self, buffer: &Entity<Buffer>, cx: &App) {
        let id = buffer.entity_id();
        let Some(doc) = self.docs.get(&id) else {
            return;
        };
        let b = buffer.read(cx);
        if b.version() > doc.buffer_version {
            let text = b.doc().rope.clone();
            let version = b.version();
            self.apply_text(id, None, &text, version);
        }
    }

    /// Sends the change from the server's copy of a document to `text` (buffer
    /// version `version`), unless it has it already. `edits` lead from that copy to
    /// `text`; `None` means work them out.
    fn apply_text(&mut self, id: EntityId, edits: Option<Rc<[Edit]>>, text: &Rope, version: u64) {
        let Some(doc) = self.docs.get_mut(&id) else {
            return;
        };
        let Some(edits) = pending_edits(&doc.rope, doc.buffer_version, edits, text, version) else {
            return;
        };
        doc.buffer_version = version;
        if edits.is_empty() {
            return;
        }
        for &open in &doc.opened {
            let Some(server) = self.servers.iter().find(|s| s.id == open) else {
                continue;
            };
            let ServerState::Running {
                client, features, ..
            } = &server.state
            else {
                continue;
            };
            let changes = match features.change {
                SyncKind::Incremental => {
                    lsp::sync::content_changes(&doc.rope, &edits, text, features.encoding)
                }
                SyncKind::Full => vec![lsp::sync::full(text)],
                SyncKind::None => Vec::new(),
            };
            if !changes.is_empty() {
                let _ = client.notify_raw(
                    "textDocument/didChange",
                    json!({
                        "textDocument": { "uri": doc.uri, "version": doc.version + 1 },
                        "contentChanges": changes,
                    }),
                );
            }
        }
        let old = std::mem::replace(&mut doc.rope, text.clone());
        if doc.history.len() == HISTORY {
            doc.history.pop_front();
        }
        doc.history.push_back((doc.version, old, edits));
        doc.version = doc.version.saturating_add(1);
        doc.dirty = true;
    }

    // ---------------------------------------------------------------- servers

    fn server(&self, id: u64) -> Option<&Server> {
        self.servers.iter().find(|s| s.id == id)
    }

    fn server_mut(&mut self, id: u64) -> Option<&mut Server> {
        self.servers.iter_mut().find(|s| s.id == id)
    }

    fn encoding_of(&self, server: u64) -> Encoding {
        match self.server(server).map(|s| &s.state) {
            Some(ServerState::Running { features, .. }) => features.encoding,
            _ => Encoding::Utf16,
        }
    }

    fn start(
        &mut self,
        spec: &'static ServerSpec,
        program: Program,
        root: PathBuf,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = self.next_server;
        self.next_server += 1;
        self.servers.push(Server {
            id,
            spec,
            root,
            program,
            state: ServerState::Starting,
            docs: HashSet::new(),
            progress: Vec::new(),
            crashes: VecDeque::new(),
            triggers: Rc::from([]),
            signature_triggers: None,
            pushes: false,
            complaint: None,
            acting: Acting::default(),
            idle_task: None,
            _task: None,
        });
        self.launch(id, cx);
        id
    }

    /// Starts (or restarts) server `id`'s process and runs its message loop.
    fn launch(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(server) = self.server_mut(id) else {
            return;
        };
        server.state = ServerState::Starting;
        server.progress.clear();
        server.complaint = None;
        server.acting = Acting::default();
        let name = server.spec.id;
        let (program, root) = (server.program.clone(), server.root.clone());
        let what = match &program {
            Program::Installed { program, .. } => program.display().to_string(),
            Program::Extension(_) => format!("{name} (from its extension)"),
            Program::Host(_) => "the programs of extensions".to_owned(),
        };
        let started = format!("Starting {what} in {}", root.display());
        Output::write(name, &started, Kind::Info, cx);
        let options = match &program {
            Program::Host(_) => Some(self.host_options()),
            _ => self.initialization_options(id),
        };
        let interpreter = ["python.defaultInterpreterPath", "python.pythonPath"]
            .iter()
            .find_map(|key| self.settings.get(*key)?.as_str().map(str::to_owned));
        let task = cx.spawn(async move |this, cx| {
            let spawn_root = root.clone();
            let started = cx
                .background_spawn(async move {
                    let mut options = options;
                    let (program, args) = match program {
                        Program::Installed { program, args, .. } => (program, args),
                        Program::Extension(server) => server
                            .command(&spawn_root, interpreter.as_deref())
                            .ok_or_else(|| std::io::Error::other("Node.js was not found"))?,
                        Program::Host(host) => {
                            let (program, args, more) = host.command(&spawn_root)?;
                            if let (Some(Value::Object(options)), Value::Object(more)) =
                                (&mut options, more)
                            {
                                options.extend(more);
                            }
                            (program, args)
                        }
                    };
                    let connection = lsp::server::start(&program, &args, &spawn_root)?;
                    std::io::Result::Ok((connection, options))
                })
                .await;
            let (conn, options) = match started {
                Ok(conn) => conn,
                Err(err) => {
                    this.update(cx, |this, cx| {
                        this.failed(id, format!("could not start: {err}"), cx)
                    })
                    .ok();
                    return;
                }
            };
            let lsp::Connection {
                client,
                process,
                mut incoming,
            } = conn;
            let stderr = process.stderr.clone();
            let init = lsp::server::initialize(&client, &root, options);
            let timeout = cx.background_executor().timer(START_TIMEOUT);
            futures::pin_mut!(init);
            futures::pin_mut!(timeout);
            let outcome = match futures::future::select(init, timeout).await {
                futures::future::Either::Left((result, _)) => result.map_err(|e| e.to_string()),
                futures::future::Either::Right(_) => Err("did not answer in time".to_string()),
            };
            let ok = this
                .update(cx, |this, cx| match outcome {
                    Ok((_, features)) => {
                        this.running(id, client.clone(), features, process, cx);
                        true
                    }
                    Err(err) => {
                        let detail = stderr
                            .last_line()
                            .map(|l| format!(" ({l})"))
                            .unwrap_or_default();
                        this.failed(id, format!("{err}{detail}"), cx);
                        false
                    }
                })
                .unwrap_or(false);
            if !ok {
                return;
            }
            while let Some(message) = incoming.next().await {
                // Problem lists can be large: decode them off the UI thread.
                let message = match message {
                    Incoming::Notification { method, params }
                        if method == "textDocument/publishDiagnostics" =>
                    {
                        let decoded = cx
                            .background_spawn(async move {
                                serde_json::from_value::<lsp_types::PublishDiagnosticsParams>(
                                    params,
                                )
                                .ok()
                            })
                            .await;
                        if let Some(params) = decoded
                            && this
                                .update(cx, |this, cx| {
                                    this.tells_problems(id);
                                    this.publish(id, params, cx)
                                })
                                .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    Incoming::Closed { error } => {
                        let detail = stderr.last_line().or(error);
                        this.update(cx, |this, cx| this.exited(id, detail, cx)).ok();
                        return;
                    }
                    other => other,
                };
                if this
                    .update(cx, |this, cx| this.handle(id, message, cx))
                    .is_err()
                {
                    return;
                }
            }
        });
        if let Some(server) = self.server_mut(id) {
            server._task = Some(task);
        }
        cx.notify();
    }

    fn initialization_options(&self, id: u64) -> Option<Value> {
        let spec = self.server(id)?.spec;
        let own = self.server_settings(spec.id);
        if let Some(options) = own.get("initializationOptions") {
            return Some(options.clone());
        }
        // VS Code's settings for the server ("rust-analyzer.cargo.features", ...)
        // are its initial configuration too.
        let section = lsp::config::section(&self.settings, spec.id);
        let given = match &self.server(id)?.program {
            Program::Installed { options, .. } => options.clone(),
            Program::Extension(server) => Some(server.options()),
            Program::Host(_) => None,
        };
        match given {
            // The settings win over what its extension or we would say.
            Some(Value::Object(mut options)) => {
                if let Value::Object(section) = section {
                    options.extend(section);
                }
                Some(Value::Object(options))
            }
            _ => (!section.is_null()).then_some(section),
        }
    }

    fn running(
        &mut self,
        id: u64,
        client: Client,
        features: Features,
        process: jsonrpc::process::ServerProcess,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.servers.iter().position(|s| s.id == id) else {
            return;
        };
        let (triggers, signature_triggers) = triggers_of(&features);
        let doc_ids: Vec<EntityId> = self.servers[index].docs.iter().copied().collect();
        for doc_id in doc_ids {
            if let Some(doc) = self.docs.get_mut(&doc_id) {
                open_doc(id, &client, &features, doc);
            }
        }
        let server = &mut self.servers[index];
        server.triggers = triggers;
        server.signature_triggers = signature_triggers;
        server.state = ServerState::Running {
            client,
            features: Arc::new(features),
            _process: process,
        };
        self.ask_again(None, Some(id), cx);
        // Views asked for hints while it was starting and got none.
        self.hints_outdated(Some(id), cx);
        self.pass_questions(cx);
        self.host_running(id, cx);
        cx.notify();
    }

    fn failed(&mut self, id: u64, reason: String, cx: &mut Context<Self>) {
        if let Some(server) = self.server_mut(id) {
            Output::write(server.spec.id, &reason, Kind::Error, cx);
            server.state = ServerState::Stopped(reason.into());
        }
        if self.is_host(id) {
            self.host_gone(id, cx);
            self.host_gave_up(id, cx);
        }
        self.pass_questions(cx);
        cx.notify();
    }

    /// The connection closed: a crash unless it was asked to stop.
    fn exited(&mut self, id: u64, detail: Option<String>, cx: &mut Context<Self>) {
        let Some(server) = self.server_mut(id) else {
            return;
        };
        if matches!(server.state, ServerState::Stopping) {
            self.remove_server(id, cx);
            return;
        }
        let now = Instant::now();
        server
            .crashes
            .retain(|t| now.duration_since(*t) < CRASH_WINDOW);
        server.crashes.push_back(now);
        let reason: SharedString = match &detail {
            Some(d) => format!("stopped: {d}").into(),
            None => "stopped unexpectedly".into(),
        };
        Output::write(server.spec.id, &reason, Kind::Error, cx);
        server.state = ServerState::Stopped(reason);
        server.progress.clear();
        let crashes = server.crashes.len();
        let docs: Vec<EntityId> = server.docs.iter().copied().collect();
        for doc in docs {
            if let Some(doc) = self.docs.get_mut(&doc) {
                doc.closed_on(id);
            }
        }
        let is_host = self.is_host(id);
        if is_host {
            self.host_gone(id, cx);
        }
        let needed = |s: &Server| is_host || !s.docs.is_empty();
        if crashes < MAX_CRASHES && self.server(id).is_some_and(needed) {
            let delay = Duration::from_secs(1 << crashes);
            if let Some(server) = self.server_mut(id) {
                server._task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(delay).await;
                    this.update(cx, |this, cx| this.launch(id, cx)).ok();
                }));
            }
        } else if is_host {
            self.host_gave_up(id, cx);
        }
        self.pass_questions(cx);
        cx.notify();
    }

    /// Asks server `id` to shut down; it is removed once it has exited (or killed
    /// after a grace period).
    fn stop(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(server) = self.server_mut(id) else {
            return;
        };
        // The message loop ends here; the connection closing is not a crash.
        server._task = None;
        match std::mem::replace(&mut server.state, ServerState::Stopping) {
            ServerState::Running {
                client,
                _process: process,
                ..
            } => {
                cx.spawn(async move |this, cx| {
                    let shutdown = lsp::server::shutdown(&client);
                    let grace = cx.background_executor().timer(Duration::from_secs(3));
                    futures::pin_mut!(shutdown);
                    futures::pin_mut!(grace);
                    futures::future::select(shutdown, grace).await;
                    // Killed (with everything it started) if it has not exited.
                    drop(process);
                    this.update(cx, |this, cx| this.remove_server(id, cx)).ok();
                })
                .detach();
            }
            _ => self.remove_server(id, cx),
        }
    }

    fn remove_server(&mut self, id: u64, cx: &mut Context<Self>) {
        let was_host = self.is_host(id);
        if was_host {
            self.host_gone(id, cx);
        }
        let Some(index) = self.servers.iter().position(|s| s.id == id) else {
            return;
        };
        let server = self.servers.remove(index);
        for doc in &server.docs {
            if let Some(doc) = self.docs.get_mut(doc) {
                doc.server = doc.server.filter(|s| *s != id);
                doc.beside.retain(|s| *s != id);
                doc.closed_on(id);
            }
        }
        self.forget_published(id, cx);
        self.pass_questions(cx);
        // One for a new plan may have been waiting for this one to end.
        if was_host && !self.hosts.dismissed.remove(&id) {
            self.wake_hosts(cx);
        }
        cx.notify();
    }

    /// Restarts the servers of `buffer`'s document (Restart Language Server), and
    /// attaches it again when it had none (a server was installed meanwhile).
    pub fn restart(
        &mut self,
        buffer: &Entity<Buffer>,
        folder: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Registration {
        let id = buffer.entity_id();
        let doc = self.docs.get(&id);
        let has_own = doc.is_some_and(|d| d.server.is_some());
        let servers: Vec<u64> = doc.map(|d| d.servers().collect()).unwrap_or_default();
        for server in servers {
            self.restart_server(server, cx);
        }
        if has_own {
            // One of the others may have been stopped, or be new.
            self.look_beside(id, cx);
            return Registration::Done;
        }
        self.unregister(id, cx);
        self.register(buffer, folder, cx)
    }

    /// Looks again for the servers of files that had none: an extension brought one.
    pub fn retry_missing(&mut self, cx: &mut Context<Self>) {
        let missing: Vec<EntityId> = (self.docs.iter())
            .filter(|(_, d)| matches!(d.status, Status::NotInstalled(_)))
            .map(|(id, _)| *id)
            .collect();
        for id in missing {
            let Some((buffer, folder)) = self
                .docs
                .get(&id)
                .and_then(|d| Some((d.buffer.upgrade()?, d.folder.clone())))
            else {
                continue;
            };
            self.unregister(id, cx);
            self.register(&buffer, folder.as_deref(), cx);
        }
        self.look_beside_all(cx);
    }

    /// Stops the servers called `name` that came with an extension.
    pub fn stop_extension(&mut self, name: &str, cx: &mut Context<Self>) {
        let ids: Vec<u64> = (self.servers.iter())
            .filter(|s| matches!(s.program, Program::Extension(_)) && s.spec.id == name)
            .map(|s| s.id)
            .collect();
        for id in ids {
            self.stop(id, cx);
        }
    }

    /// Restarts server `id`: the old process and everything it started are killed.
    pub fn restart_server(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(server) = self.server_mut(id) else {
            return;
        };
        if matches!(server.state, ServerState::Stopping) {
            // Already on its way out (and removed once it has exited).
            return;
        }
        server.crashes.clear();
        // Dropping the running state kills the old process (and its children).
        server.state = ServerState::Starting;
        server._task = None;
        for doc in self.docs.values_mut() {
            doc.closed_on(id);
        }
        self.forget_published(id, cx);
        if self.is_host(id) {
            self.host_gone(id, cx);
        }
        self.launch(id, cx);
    }

    /// Trusts `folder` (saved for next time) and starts the servers its open files
    /// were waiting for.
    pub fn trust_folder(
        &mut self,
        folder: &Path,
        workspace_folder: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        self.trust.trust(folder);
        let changed = folder.to_path_buf();
        cx.background_spawn(async move {
            if let Err(err) = TrustedFolders::update(|t| t.trust(&changed)) {
                eprintln!("could not save trusted folders: {err:#}");
            }
        })
        .detach();
        let waiting: Vec<EntityId> = self
            .docs
            .iter()
            .filter(|(_, d)| {
                d.waiting_trust
                    .as_deref()
                    .is_some_and(|f| self.trust.is_trusted(f))
            })
            .map(|(id, _)| *id)
            .collect();
        for id in waiting {
            let Some(buffer) = self.docs.get(&id).and_then(|d| d.buffer.upgrade()) else {
                continue;
            };
            self.unregister(id, cx);
            self.register(&buffer, workspace_folder, cx);
        }
        // Files without a server of their own were not waiting, but may get others.
        self.look_beside_all(cx);
        self.plan_hosts(cx);
        cx.notify();
    }

    /// Stops trusting `folder` (saved for next time). Its servers are stopped at
    /// once, killing anything they started, and their files wait for trust again.
    pub fn untrust_folder(
        &mut self,
        folder: &Path,
        workspace_folder: Option<&Path>,
        cx: &mut Context<Self>,
    ) {
        self.trust.untrust(folder);
        let changed = folder.to_path_buf();
        cx.background_spawn(async move {
            if let Err(err) = TrustedFolders::update(|t| t.untrust(&changed)) {
                eprintln!("could not save trusted folders: {err:#}");
            }
        })
        .detach();
        let doomed: Vec<u64> = self
            .servers
            .iter()
            .filter(|s| s.root.starts_with(folder))
            .map(|s| s.id)
            .collect();
        let mut served = HashSet::new();
        for id in doomed {
            if let Some(server) = self.server(id) {
                served.extend(server.docs.iter().copied());
            }
            // Dropping the server kills its process tree; no shutdown handshake
            // with a server that is no longer trusted.
            self.remove_server(id, cx);
        }
        for id in served {
            let Some(buffer) = self.docs.get(&id).and_then(|d| d.buffer.upgrade()) else {
                continue;
            };
            self.unregister(id, cx);
            self.register(&buffer, workspace_folder, cx);
        }
        self.plan_hosts(cx);
        cx.notify();
    }

    fn shut_down_all(
        &mut self,
        cx: &mut Context<Self>,
    ) -> impl std::future::Future<Output = ()> + use<> {
        let executor = cx.background_executor().clone();
        let clients: Vec<Client> = self
            .servers
            .iter()
            .filter_map(|s| match &s.state {
                ServerState::Running { client, .. } => Some(client.clone()),
                _ => None,
            })
            .collect();
        async move {
            // Ask politely, briefly; the processes are killed when this app exits anyway.
            let all = futures::future::join_all(clients.iter().map(lsp::server::shutdown));
            let deadline = executor.timer(Duration::from_millis(800));
            futures::pin_mut!(all);
            futures::pin_mut!(deadline);
            futures::future::select(all, deadline).await;
        }
    }

    // ---------------------------------------------------------------- messages

    fn handle(&mut self, id: u64, message: Incoming, cx: &mut Context<Self>) {
        match message {
            Incoming::Notification { method, params } => match method.as_str() {
                "$/progress" => self.progress(id, params, cx),
                "window/logMessage" | "window/showMessage" => {
                    if let Some(text) = params["message"].as_str()
                        && let Some(server) = self.server(id)
                    {
                        let kind = match params["type"].as_u64() {
                            Some(1) => Kind::Error,
                            Some(2) => Kind::Warning,
                            _ => Kind::Output,
                        };
                        Output::write(server.spec.id, text, kind, cx);
                    }
                    if method == "window/logMessage" {
                        return;
                    }
                    // Errors from the server are worth seeing; the rest is chatter.
                    if params["type"].as_u64() == Some(1)
                        && let Some(text) = params["message"].as_str()
                        && let Some(server) = self.server(id)
                    {
                        let text: String = text.chars().take(300).collect();
                        let name = server.spec.id;
                        cx.emit(ServerMessage(format!("{name}: {text}").into()));
                    }
                }
                lsp::vue::QUESTION => self.vue_question(id, params, cx),
                _ if self.is_host(id) => self.host_says(id, &method, params, cx),
                _ => {}
            },
            Incoming::Request {
                id: request,
                method,
                params,
            } => {
                if method == "workspace/applyEdit" {
                    self.apply_edit_request(id, request, params, cx);
                    return;
                }
                if matches!(
                    method.as_str(),
                    "workspace/inlayHint/refresh"
                        | "workspace/semanticTokens/refresh"
                        | "workspace/codeLens/refresh"
                        | "workspace/diagnostic/refresh"
                ) {
                    if let Some(ServerState::Running { client, .. }) =
                        self.server(id).map(|s| &s.state)
                    {
                        let _ = client.respond(request, Ok(Value::Null));
                    }
                    match method.as_str() {
                        "workspace/diagnostic/refresh" => self.ask_again(None, Some(id), cx),
                        _ => self.hints_outdated(Some(id), cx),
                    }
                    return;
                }
                if method.starts_with("knurl/") && self.is_host(id) {
                    self.host_asks(id, request, &method, params, cx);
                    return;
                }
                if method.starts_with("eslint/") {
                    self.eslint_request(id, request, &method, &params, cx);
                    return;
                }
                let Some(server) = self.server(id) else {
                    return;
                };
                let ServerState::Running { client, .. } = &server.state else {
                    return;
                };
                let reply = match method.as_str() {
                    "workspace/configuration" => {
                        let items = params["items"].as_array().cloned().unwrap_or_default();
                        Ok(Value::Array(
                            items
                                .iter()
                                .take(256)
                                .map(|item| match item["section"].as_str() {
                                    Some(section) => lsp::config::answer(
                                        &self.settings,
                                        server.spec.id,
                                        section,
                                        &server.root,
                                    ),
                                    None => Value::Null,
                                })
                                .collect(),
                        ))
                    }
                    "workspace/workspaceFolders" => Ok(json!([{
                        "uri": uri::from_path(&server.root),
                        "name": server.root.file_name().map(|n| n.to_string_lossy().into_owned()),
                    }])),
                    "window/showMessageRequest" => Ok(Value::Null),
                    "window/showDocument" => Ok(json!({ "success": false })),
                    _ => Err(ResponseError::new(
                        ResponseError::METHOD_NOT_FOUND,
                        format!("{method} is not supported"),
                    )),
                };
                let _ = client.respond(request, reply);
            }
            Incoming::Closed { .. } => {}
        }
    }

    fn progress(&mut self, id: u64, params: Value, cx: &mut Context<Self>) {
        let Some(server) = self.server_mut(id) else {
            return;
        };
        let token = match &params["token"] {
            Value::String(s) => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => return,
        };
        let value = &params["value"];
        let before = server.progress.last().map(|(_, m)| m.clone());
        match value["kind"].as_str() {
            Some("begin") | Some("report") => {
                let title = value["title"].as_str().map(str::to_string).or_else(|| {
                    server
                        .progress
                        .iter()
                        .find(|(t, _)| *t == token)
                        .and_then(|(_, m)| m.split(':').next().map(str::to_string))
                });
                let mut text = title.unwrap_or_default();
                if let Some(message) = value["message"].as_str() {
                    if !text.is_empty() {
                        text.push_str(": ");
                    }
                    text.push_str(message);
                }
                if let Some(p) = value["percentage"].as_u64() {
                    text.push_str(&format!(" ({}%)", p.min(100)));
                }
                let text: SharedString = text.chars().take(80).collect::<String>().into();
                if let Some(entry) = server.progress.iter_mut().find(|(t, _)| *t == token) {
                    entry.1 = text;
                } else if server.progress.len() < 32 {
                    server.progress.push((token, text));
                }
            }
            Some("end") => {
                let busy = !server.progress.is_empty();
                server.progress.retain(|(t, _)| *t != token);
                if busy && server.progress.is_empty() {
                    // The server finished its work (loading the project, indexing):
                    // hints asked for meanwhile may have come back empty.
                    self.hints_outdated(Some(id), cx);
                    return cx.notify();
                }
            }
            _ => {}
        }
        // Progress arrives often; redraw only when the shown text changes.
        if server.progress.last().map(|(_, m)| m.clone()) != before {
            cx.notify();
        }
    }

    /// A server's problems for one file.
    fn publish(
        &mut self,
        server_id: u64,
        params: lsp_types::PublishDiagnosticsParams,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = uri::to_path(params.uri.as_str()) else {
            return;
        };
        let mut list = params.diagnostics;
        list.truncate(MAX_PUBLISHED);
        let (errors, warnings) = count(&list);
        if !self.published.contains_key(&path)
            && self.published.len() >= MAX_FILES_WITH_PROBLEMS
            && !list.is_empty()
        {
            return;
        }
        let encoding = self.encoding_of(server_id);
        // An open document: place the problems in the text they were computed for,
        // then move them through the edits made since.
        if let Some(doc_id) = self.by_path.get(&path).copied()
            && let Some(doc) = self.docs.get(&doc_id)
            && let Some(buffer) = doc.buffer.upgrade()
        {
            let converted = match params.version {
                Some(v) if v != doc.version => {
                    match doc.history.iter().position(|(version, ..)| *version == v) {
                        Some(at) => {
                            let old = &doc.history[at].1;
                            let mut out = convert_all(&list, old, encoding, server_id);
                            for (_, _, edits) in doc.history.iter().skip(at) {
                                editor::map_diagnostics(&mut out, edits);
                            }
                            Some(out)
                        }
                        // Older than anything kept: a newer list will come.
                        None => None,
                    }
                }
                _ => Some(convert_all(&list, &doc.rope, encoding, server_id)),
            };
            if let Some(converted) = converted {
                buffer.update(cx, |b, cx| b.replace_diagnostics(server_id, converted, cx));
            }
        }
        self.unpublish(&path, server_id);
        if !list.is_empty() {
            self.published.entry(path).or_default().push(Published {
                server: server_id,
                errors,
                warnings,
                diagnostics: list,
            });
        }
        self.totals.0 += errors;
        self.totals.1 += warnings;
        self.count_task_problems();
        self.problems_generation += 1;
        cx.notify();
    }

    /// Takes back what `server` said about the file at `path`.
    fn unpublish(&mut self, path: &Path, server: u64) {
        let Some(lists) = self.published.get_mut(path) else {
            return;
        };
        if let Some(at) = lists.iter().position(|p| p.server == server) {
            let old = lists.remove(at);
            self.totals.0 -= old.errors.min(self.totals.0);
            self.totals.1 -= old.warnings.min(self.totals.1);
        }
        if lists.is_empty() {
            self.published.remove(path);
        }
    }

    /// Drops the problems server `id` reported (it stopped or restarted).
    fn forget_published(&mut self, id: u64, cx: &mut Context<Self>) {
        let paths: Vec<PathBuf> = (self.published.iter())
            .filter(|(_, lists)| lists.iter().any(|p| p.server == id))
            .map(|(path, _)| path.clone())
            .collect();
        if !paths.is_empty() {
            self.problems_generation += 1;
            cx.notify();
        }
        for path in paths {
            self.unpublish(&path, id);
            if let Some(buffer) = self
                .by_path
                .get(&path)
                .and_then(|d| self.docs.get(d))
                .and_then(|d| d.buffer.upgrade())
            {
                buffer.update(cx, |b, cx| b.replace_diagnostics(id, Vec::new(), cx));
            }
        }
        self.count_task_problems();
    }

    // ---------------------------------------------------------------- requests

    /// What the running servers of document `id` can do, for its menu.
    pub(crate) fn can(&self, id: EntityId) -> Can {
        let servers = self.docs.get(&id).into_iter().flat_map(Doc::servers);
        let mut can = Can::default();
        for context in servers.filter_map(|server| self.context_of(id, server)) {
            let features = &context.features;
            can.definition |= features.definition;
            can.type_definition |= features.type_definition;
            can.implementation |= features.implementation;
            can.references |= features.references;
            can.rename |= features.rename.is_some();
            can.actions |= features.code_actions.is_some();
        }
        can
    }

    /// What a request about `buffer` needs, once the server has all of its text: of the
    /// server of its language if that can do what `has` looks for, or else of extensions.
    /// `None` when no running server can.
    fn request_context(
        &mut self,
        buffer: &Entity<Buffer>,
        cx: &App,
        has: impl Fn(&Features) -> bool,
    ) -> Option<RequestContext> {
        self.flush(buffer, cx);
        let id = buffer.entity_id();
        self.first_context(id, self.docs.get(&id)?.server, has)
    }

    /// [`Self::request_context`] for something about the document's symbols that `has` finds
    /// in what a server can do: the server that knows them, or else extensions.
    fn symbol_context(
        &mut self,
        buffer: &Entity<Buffer>,
        cx: &App,
        has: impl Fn(&Features) -> bool,
    ) -> Option<RequestContext> {
        self.flush(buffer, cx);
        let id = buffer.entity_id();
        let doc = self.docs.get(&id)?;
        self.first_context(id, self.symbol_server(doc), has)
    }

    /// The context of `first`, if it can do what `has` looks for, or of the first host that
    /// can.
    fn first_context(
        &self,
        buffer: EntityId,
        first: Option<u64>,
        has: impl Fn(&Features) -> bool,
    ) -> Option<RequestContext> {
        let doc = self.docs.get(&buffer)?;
        let hosts = doc.beside.iter().copied().filter(|id| self.is_host(*id));
        (first.into_iter().chain(hosts))
            .filter_map(|server| self.context_of(buffer, server))
            .find(|context| has(&context.features))
    }

    /// The server that is asked about symbols: the document's own unless one beside it does
    /// that, and runs.
    fn symbol_server(&self, doc: &Doc) -> Option<u64> {
        let beside = (doc.beside.iter().copied()).find(|id| {
            let role = self.server(*id).map(|s| s.spec.role);
            role == Some(lsp::registry::Role::Symbols) && doc.is_open_on(*id)
        });
        beside.or(doc.server)
    }

    /// [`Self::request_context`] for every server of the document, its language's first.
    fn request_contexts(&mut self, buffer: &Entity<Buffer>, cx: &App) -> Vec<RequestContext> {
        self.flush(buffer, cx);
        let id = buffer.entity_id();
        let servers = self.docs.get(&id).into_iter().flat_map(Doc::servers);
        servers.filter_map(|s| self.context_of(id, s)).collect()
    }

    fn context_of(&self, buffer: EntityId, server: u64) -> Option<RequestContext> {
        let doc = self.docs.get(&buffer)?;
        if !doc.is_open_on(server) {
            return None;
        }
        let server = self.server(server)?;
        match &server.state {
            ServerState::Running {
                client, features, ..
            } => Some(RequestContext {
                server: server.id,
                client: client.clone(),
                features: match doc.offers.get(&server.id) {
                    Some(offers) => offers.features.clone(),
                    None => features.clone(),
                },
                rope: doc.rope.clone(),
                uri: doc.uri.clone(),
                buffer_version: doc.buffer_version,
                path: doc.path.clone(),
            }),
            _ => None,
        }
    }
}

/// What the language servers of a file can do.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Can {
    pub definition: bool,
    pub type_definition: bool,
    pub implementation: bool,
    pub references: bool,
    pub rename: bool,
    pub actions: bool,
}

/// The chars of `lines`, as far as there are such lines.
fn line_chars(rope: &Rope, lines: std::ops::Range<usize>) -> std::ops::Range<usize> {
    let total = rope.len_lines();
    let start = rope.line_to_char(lines.start.min(total.saturating_sub(1)));
    let end = match lines.end >= total {
        true => rope.len_chars(),
        false => rope.line_to_char(lines.end),
    };
    start..end.max(start)
}

/// What a request about one document needs: its server and the text the server has.
struct RequestContext {
    server: u64,
    client: Client,
    features: Arc<Features>,
    /// The text the server has (the buffer's text: requests flush first).
    rope: Rope,
    uri: String,
    /// The buffer version `rope` is.
    buffer_version: u64,
    path: PathBuf,
}

/// A place in a file, as a server gave it (converted once the file is open).
#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub path: PathBuf,
    pub range: lsp_types::Range,
    pub encoding: Encoding,
}

impl Target {
    /// The char range in `rope` (the target file's text).
    pub fn char_range(&self, rope: &Rope) -> std::ops::Range<usize> {
        range_from_lsp(rope, self.range, self.encoding)
    }
}

/// An error message a server wants the user to see.
pub struct ServerMessage(pub SharedString);

impl gpui::EventEmitter<ServerMessage> for LanguageServers {}

/// A program to look for on PATH, or where the settings say.
struct Sought {
    program: String,
    args: Vec<String>,
}

impl Sought {
    /// Looks on the disk.
    fn find(self) -> Option<Program> {
        let program = jsonrpc::process::find_program(&self.program)?;
        Some(Program::Installed {
            program,
            args: self.args,
            options: None,
        })
    }
}

/// The characters that open completion and signature help.
fn triggers_of(features: &Features) -> (Rc<[SharedString]>, Option<SignatureTriggers>) {
    let shared = |list: &[String]| -> Rc<[SharedString]> {
        list.iter().map(|t| SharedString::from(t.clone())).collect()
    };
    let signature = features.signature_help.as_ref();
    (
        shared(features.completion.as_deref().unwrap_or_default()),
        signature.map(|(open, update)| SignatureTriggers {
            open: shared(open),
            update: shared(update),
        }),
    )
}

/// Sends `didOpen` for `doc` if the server wants open/close notifications.
fn open_doc(server: u64, client: &Client, features: &Features, doc: &mut Doc) {
    if doc.is_open_on(server) {
        return;
    }
    doc.opened.push(server);
    if !features.open_close {
        return;
    }
    let language_id = registry::language_id(doc.language).unwrap_or("plaintext");
    let _ = client.notify_raw(
        "textDocument/didOpen",
        json!({
            "textDocument": {
                "uri": doc.uri,
                "languageId": language_id,
                "version": doc.version,
                "text": doc.rope.to_string(),
            }
        }),
    );
}

/// The edits that lead from `ours` (buffer version `ours_version`) to `text` (version
/// `version`), or `None` when we have that version already (a flush sent it before its
/// change event arrived). `edits` are the event's own, which lead from the version just
/// before it only: after a flush covered several versions at once they no longer start
/// from our copy, so the change is worked out instead.
fn pending_edits(
    ours: &Rope,
    ours_version: u64,
    edits: Option<Rc<[Edit]>>,
    text: &Rope,
    version: u64,
) -> Option<Rc<[Edit]>> {
    if version <= ours_version {
        return None;
    }
    Some(match edits {
        Some(edits) if version == ours_version + 1 => edits,
        _ => text::ops::diff(ours, text).into_iter().collect(),
    })
}

fn count(list: &[lsp_types::Diagnostic]) -> (usize, usize) {
    let mut out = (0, 0);
    for d in list {
        match d.severity {
            Some(lsp_types::DiagnosticSeverity::ERROR) | None => out.0 += 1,
            Some(lsp_types::DiagnosticSeverity::WARNING) => out.1 += 1,
            _ => {}
        }
    }
    out
}

fn convert_all(
    list: &[lsp_types::Diagnostic],
    rope: &Rope,
    encoding: Encoding,
    server: u64,
) -> Vec<Diagnostic> {
    (list.iter())
        .map(|d| convert(d, rope, encoding, server))
        .collect()
}

/// A server's severity; none given counts as an error.
fn severity_of(d: &lsp_types::Diagnostic) -> Severity {
    match d.severity {
        Some(lsp_types::DiagnosticSeverity::WARNING) => Severity::Warning,
        Some(lsp_types::DiagnosticSeverity::INFORMATION) => Severity::Information,
        Some(lsp_types::DiagnosticSeverity::HINT) => Severity::Hint,
        _ => Severity::Error,
    }
}

fn convert(d: &lsp_types::Diagnostic, rope: &Rope, encoding: Encoding, server: u64) -> Diagnostic {
    let severity = severity_of(d);
    let message: String = d.message.chars().take(4000).collect();
    Diagnostic {
        origin: server,
        range: range_from_lsp(rope, d.range, encoding),
        severity,
        message: message.into(),
        source: d
            .source
            .as_ref()
            .map(|s| s.chars().take(64).collect::<String>().into()),
        code: d.code.as_ref().map(|c| match c {
            NumberOrString::Number(n) => n.to_string().into(),
            NumberOrString::String(s) => s.chars().take(64).collect::<String>().into(),
        }),
    }
}

// -------------------------------------------------------------------- provider

/// The editor's [`LanguageProvider`], answered by the servers.
struct Provider(Entity<LanguageServers>);

impl LanguageProvider for Provider {
    fn hover(
        &self,
        buffer: &Entity<Buffer>,
        offset: usize,
        cx: &mut App,
    ) -> Option<Task<Option<Hover>>> {
        let mut contexts = (self.0).update(cx, |ls, cx| ls.request_contexts(buffer, cx));
        contexts.retain(|context| context.features.hover);
        if contexts.is_empty() {
            return None;
        }
        let executor = cx.background_executor().clone();
        let asked = (contexts.into_iter()).map(move |context| context.hover(offset));
        let asked = beside::all(asked, executor);
        Some(cx.background_spawn(async move {
            let mut hovers = asked.await.into_iter().flatten();
            let mut first = hovers.next()?;
            for more in hovers {
                first.blocks.extend(more.blocks);
                first.range = first.range.or(more.range);
            }
            Some(first)
        }))
    }

    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        offset: usize,
        trigger: Option<SharedString>,
        cx: &mut App,
    ) -> Option<Task<Option<Completions>>> {
        // A trigger character is a server's business.
        let snippets = match trigger {
            Some(_) => Vec::new(),
            None => snippets_for(buffer, cx),
        };
        let contexts = (self.0).update(cx, |ls, cx| {
            let mut contexts = ls.request_contexts(buffer, cx);
            contexts.retain(|context| {
                context
                    .features
                    .completion
                    .as_ref()
                    .is_some_and(|triggers| {
                        (trigger.as_ref()).is_none_or(|t| triggers.iter().any(|x| x == t.as_ref()))
                    })
            });
            contexts
        });
        if contexts.is_empty() && snippets.is_empty() {
            return None;
        }
        let executor = cx.background_executor().clone();
        let rope = match contexts.first() {
            Some(context) => context.rope.clone(),
            None => buffer.read(cx).doc().rope.clone(),
        };
        let asked =
            (contexts.into_iter()).map(move |context| context.completions(offset, trigger.clone()));
        let asked = beside::all(asked, executor);
        Some(cx.background_spawn(async move {
            let word = word_start(&rope, offset);
            let mut own = crate::extensions::completions(&snippets, &rope, word, offset);
            let mut items = Vec::new();
            let (mut incomplete, mut narrowed) = (false, false);
            for more in asked.await {
                let room = editor::MAX_COMPLETIONS - own.len() - items.len();
                incomplete |= more.incomplete || more.items.len() > room;
                narrowed |= more.narrowed;
                items.extend(more.items.into_iter().take(room));
            }
            items.append(&mut own);
            (!items.is_empty()).then_some(Completions {
                items,
                incomplete,
                narrowed,
            })
        }))
    }

    fn completion_triggers(&self, buffer: &Entity<Buffer>, cx: &App) -> Option<Rc<[SharedString]>> {
        let ls = self.0.read(cx);
        let doc = ls.docs.get(&buffer.entity_id())?;
        let mut lists = (doc.servers())
            .filter_map(|id| ls.server(id))
            .filter(|s| matches!(s.state, ServerState::Running { .. }))
            .map(|s| match doc.offers.get(&s.id) {
                Some(offers) => &offers.triggers,
                None => &s.triggers,
            });
        let first = lists.next()?;
        let mut all: Vec<SharedString> = Vec::new();
        for trigger in lists.flat_map(|list| list.iter()) {
            if !first.contains(trigger) && !all.contains(trigger) {
                all.push(trigger.clone());
            }
        }
        if all.is_empty() {
            return Some(first.clone());
        }
        Some(first.iter().cloned().chain(all).collect())
    }

    fn signature_help(
        &self,
        buffer: &Entity<Buffer>,
        offset: usize,
        trigger: Option<SharedString>,
        retrigger: bool,
        cx: &mut App,
    ) -> Option<Task<Option<SignatureHelp>>> {
        let RequestContext {
            client,
            features,
            rope,
            uri,
            ..
        } = self.0.update(cx, |ls, cx| {
            ls.symbol_context(buffer, cx, |features| features.signature_help.is_some())
        })?;
        let kind = match (&trigger, retrigger) {
            (Some(_), _) => 2,
            (None, true) => 3,
            (None, false) => 1,
        };
        let request = client.request_raw::<Option<lsp_types::SignatureHelp>>(
            "textDocument/signatureHelp",
            json!({
                "textDocument": { "uri": uri },
                "position": to_lsp(&rope, offset, features.encoding),
                "context": {
                    "triggerKind": kind,
                    "triggerCharacter": trigger.as_ref().map(|t| t.to_string()),
                    "isRetrigger": retrigger,
                },
            }),
        );
        Some(cx.background_spawn(async move { signature_help(request.await.ok()??) }))
    }

    fn signature_triggers(&self, buffer: &Entity<Buffer>, cx: &App) -> Option<SignatureTriggers> {
        let ls = self.0.read(cx);
        let doc = ls.docs.get(&buffer.entity_id())?;
        let own = (ls.symbol_server(doc).and_then(|id| ls.server(id)))
            .filter(|server| matches!(server.state, ServerState::Running { .. }))
            .and_then(|server| server.signature_triggers.clone());
        own.or_else(|| {
            let mut hosts = doc.beside.iter().filter_map(|id| doc.offers.get(id));
            hosts.find_map(|offers| offers.signature_triggers.clone())
        })
    }

    fn inlay_hints(
        &self,
        buffer: &Entity<Buffer>,
        lines: std::ops::Range<usize>,
        cx: &mut App,
    ) -> Option<Task<Option<Found<InlayHint>>>> {
        if !self.0.read(cx).inlay_hints_enabled(buffer.entity_id()) {
            return None;
        }
        self.0
            .update(cx, |ls, cx| ls.inlay_hints(buffer, lines, cx))
    }

    fn semantic_tokens(
        &self,
        buffer: &Entity<Buffer>,
        lines: std::ops::Range<usize>,
        cx: &mut App,
    ) -> Option<Task<Option<Found<SemanticToken>>>> {
        let off = |s: &LanguageServers| s.turned_off(buffer, "editor.semanticHighlighting.enabled");
        if off(self.0.read(cx)) {
            return None;
        }
        self.0
            .update(cx, |ls, cx| ls.semantic_tokens(buffer, lines, cx))
    }

    fn code_lenses(
        &self,
        buffer: &Entity<Buffer>,
        lines: std::ops::Range<usize>,
        cx: &mut App,
    ) -> Option<Task<Option<Found<CodeLens>>>> {
        if self.0.read(cx).turned_off(buffer, "editor.codeLens") {
            return None;
        }
        self.0
            .update(cx, |ls, cx| ls.code_lenses(buffer, lines, cx))
    }

    fn document_highlights(
        &self,
        buffer: &Entity<Buffer>,
        offset: usize,
        cx: &mut App,
    ) -> Option<Task<Option<SymbolHighlights>>> {
        if !self.0.read(cx).occurrences_highlight(buffer.entity_id()) {
            return None;
        }
        self.0
            .update(cx, |ls, cx| ls.document_highlights(buffer, offset, cx))
    }

    fn save_steps(&self, buffer: &Entity<Buffer>, cx: &App) -> Vec<SaveStep> {
        let (servers, buffer) = (self.0.read(cx), buffer.entity_id());
        let fixes = servers.fixes_on_save(buffer).into_iter();
        fixes
            .map(|kind| SaveStep::Fix(kind.into()))
            .chain(servers.format_on_save(buffer).then_some(SaveStep::Format))
            .collect()
    }

    fn save_step(
        &self,
        buffer: &Entity<Buffer>,
        step: &SaveStep,
        cx: &mut App,
    ) -> Option<Task<Option<Formatted>>> {
        if let SaveStep::Fix(kind) = step {
            return self.0.update(cx, |ls, cx| ls.fix(buffer, kind, cx));
        }
        let task = self.0.update(cx, |ls, cx| ls.format(buffer, None, cx))?;
        Some(cx.background_spawn(async move {
            match task.await {
                Ok(formatted) => Some(formatted),
                Err(err) => {
                    eprintln!("format on save: {err}");
                    None
                }
            }
        }))
    }
}

/// Reads a server's signature help: the active parameter becomes a byte range in
/// the signature's label. Bounded.
fn signature_help(help: lsp_types::SignatureHelp) -> Option<SignatureHelp> {
    let signatures: Vec<Signature> = help
        .signatures
        .into_iter()
        .take(32)
        .map(|s| {
            let parameter = s.active_parameter.or(help.active_parameter);
            let active = parameter
                .and_then(|i| s.parameters.as_ref()?.get(i as usize))
                .and_then(|p| parameter_range(&s.label, &p.label));
            let label: String = s.label.chars().take(2000).collect();
            let documentation = match s.documentation {
                None => Vec::new(),
                Some(lsp_types::Documentation::String(text)) => editor::markdown_blocks(&text),
                Some(lsp_types::Documentation::MarkupContent(m)) => match m.kind {
                    lsp_types::MarkupKind::Markdown => editor::markdown_blocks(&m.value),
                    lsp_types::MarkupKind::PlainText => {
                        let text: String = m.value.chars().take(editor::MAX_HOVER_CHARS).collect();
                        vec![HoverBlock::Text(text.into())]
                    }
                },
            };
            Signature {
                active: active.filter(|r| r.end <= label.len()),
                label: label.into(),
                documentation,
            }
        })
        .collect();
    if signatures.is_empty() {
        return None;
    }
    let active = (help.active_signature.unwrap_or(0) as usize).min(signatures.len() - 1);
    Some(SignatureHelp { signatures, active })
}

/// Where a parameter is in its signature's label, in bytes. Servers give either the
/// parameter's text (found after the opening parenthesis) or UTF-16 offsets.
fn parameter_range(
    label: &str,
    parameter: &lsp_types::ParameterLabel,
) -> Option<std::ops::Range<usize>> {
    match parameter {
        lsp_types::ParameterLabel::Simple(name) if !name.is_empty() => {
            let from = label.find('(').map_or(0, |i| i + 1);
            let at = from + label[from..].find(name.as_str())?;
            Some(at..at + name.len())
        }
        lsp_types::ParameterLabel::Simple(_) => None,
        lsp_types::ParameterLabel::LabelOffsets([start, end]) => {
            let byte = |units: u32| -> Option<usize> {
                let mut seen = 0u32;
                for (b, c) in label.char_indices() {
                    if seen == units {
                        return Some(b);
                    }
                    seen += c.len_utf16() as u32;
                }
                (seen == units).then_some(label.len())
            };
            let (start, end) = (byte(*start)?, byte(*end)?);
            (start <= end).then_some(start..end)
        }
    }
}

/// The snippets for the language of `buffer`.
fn snippets_for(buffer: &Entity<Buffer>, cx: &App) -> Vec<Arc<Vec<extensions::Snippet>>> {
    let Some(store) = crate::extensions::Extensions::global(cx) else {
        return Vec::new();
    };
    let language = registry::language_id(buffer.read(cx).language_name());
    store.read(cx).snippets(language)
}

fn word_start(rope: &Rope, offset: usize) -> usize {
    let mut start = offset.min(rope.len_chars());
    while start > 0 && offset - start < 256 {
        let c = rope.char(start - 1);
        if !(c.is_alphanumeric() || c == '_' || c == '$') {
            break;
        }
        start -= 1;
    }
    start
}

fn hover_blocks(contents: lsp_types::HoverContents) -> Vec<HoverBlock> {
    let marked = |m: lsp_types::MarkedString| match m {
        lsp_types::MarkedString::String(s) => editor::markdown_blocks(&s),
        lsp_types::MarkedString::LanguageString(l) => {
            vec![HoverBlock::Code(
                l.value
                    .chars()
                    .take(editor::MAX_HOVER_CHARS)
                    .collect::<String>()
                    .into(),
            )]
        }
    };
    match contents {
        lsp_types::HoverContents::Scalar(m) => marked(m),
        lsp_types::HoverContents::Array(list) => {
            list.into_iter().take(32).flat_map(marked).collect()
        }
        lsp_types::HoverContents::Markup(m) => match m.kind {
            lsp_types::MarkupKind::Markdown => editor::markdown_blocks(&m.value),
            lsp_types::MarkupKind::PlainText => {
                let text: String = m.value.chars().take(editor::MAX_HOVER_CHARS).collect();
                if text.trim().is_empty() {
                    Vec::new()
                } else {
                    vec![HoverBlock::Text(text.into())]
                }
            }
        },
    }
}

fn completion_item(
    item: lsp_types::CompletionItem,
    rope: &Rope,
    offset: usize,
    word: usize,
    encoding: Encoding,
) -> Option<CompletionItem> {
    let snippet = item.insert_text_format == Some(lsp_types::InsertTextFormat::SNIPPET);
    let (replace, text) = match item.text_edit {
        Some(lsp_types::CompletionTextEdit::Edit(edit)) => {
            (range_from_lsp(rope, edit.range, encoding), edit.new_text)
        }
        Some(lsp_types::CompletionTextEdit::InsertAndReplace(edit)) => {
            (range_from_lsp(rope, edit.insert, encoding), edit.new_text)
        }
        None => (
            word..offset,
            item.insert_text
                .clone()
                .unwrap_or_else(|| item.label.clone()),
        ),
    };
    // The replaced text must end at the cursor and lie on its line.
    if replace.end != offset || rope.slice(replace.clone()).chars().any(|c| c == '\n') {
        return None;
    }
    if text.len() > 100_000 {
        return None;
    }
    let additional = item
        .additional_text_edits
        .unwrap_or_default()
        .into_iter()
        .take(64)
        .map(|e| Edit::new(range_from_lsp(rope, e.range, encoding), e.new_text))
        .collect();
    let detail = item
        .label_details
        .as_ref()
        .and_then(|d| d.description.clone().or_else(|| d.detail.clone()))
        .or(item.detail)
        .map(|d| SharedString::from(d.chars().take(120).collect::<String>()));
    let label: SharedString = item.label.chars().take(200).collect::<String>().into();
    let kind = match item.kind {
        Some(k)
            if k == lsp_types::CompletionItemKind::FUNCTION
                || k == lsp_types::CompletionItemKind::METHOD
                || k == lsp_types::CompletionItemKind::CONSTRUCTOR =>
        {
            CompletionKind::Function
        }
        Some(k) if k == lsp_types::CompletionItemKind::VARIABLE => CompletionKind::Variable,
        Some(k)
            if k == lsp_types::CompletionItemKind::FIELD
                || k == lsp_types::CompletionItemKind::PROPERTY =>
        {
            CompletionKind::Field
        }
        Some(k)
            if k == lsp_types::CompletionItemKind::CLASS
                || k == lsp_types::CompletionItemKind::STRUCT
                || k == lsp_types::CompletionItemKind::ENUM
                || k == lsp_types::CompletionItemKind::INTERFACE
                || k == lsp_types::CompletionItemKind::TYPE_PARAMETER =>
        {
            CompletionKind::Type
        }
        Some(k) if k == lsp_types::CompletionItemKind::MODULE => CompletionKind::Module,
        Some(k) if k == lsp_types::CompletionItemKind::KEYWORD => CompletionKind::Keyword,
        Some(k)
            if k == lsp_types::CompletionItemKind::CONSTANT
                || k == lsp_types::CompletionItemKind::ENUM_MEMBER =>
        {
            CompletionKind::Constant
        }
        Some(k) if k == lsp_types::CompletionItemKind::SNIPPET => CompletionKind::Snippet,
        _ => CompletionKind::Other,
    };
    Some(CompletionItem {
        filter: item
            .filter_text
            .map(|f| SharedString::from(f.chars().take(200).collect::<String>()))
            .unwrap_or_else(|| label.clone()),
        sort: item
            .sort_text
            .map(SharedString::from)
            .unwrap_or_else(|| label.clone()),
        label,
        detail,
        kind,
        replace,
        text,
        snippet,
        additional,
        deprecated: item.deprecated.unwrap_or(false)
            || item
                .tags
                .is_some_and(|t| t.contains(&lsp_types::CompletionItemTag::DEPRECATED)),
        preselect: item.preselect.unwrap_or(false),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp::position::from_lsp;

    /// The user acts while what they started runs, and stops when it ends in any way:
    /// answered, or dropped by a caller that gave up waiting (review finding: a dropped
    /// request left the server free to act for good).
    #[test]
    fn acting_ends_with_what_the_user_started_however_it_ends() {
        let acting = Acting::default();
        assert!(!acting.now());
        let first = acting.begin();
        let second = acting.begin();
        assert!(acting.now());
        drop(first);
        assert!(acting.now());
        let waiting = async move {
            let _held = second;
            std::future::pending::<()>().await;
        };
        drop(waiting);
        assert!(!acting.now());
        // One that began too long ago no longer counts, even if never answered.
        let _stuck = acting.begin();
        if let Some(long_ago) = Instant::now().checked_sub(ACTING_AT_MOST) {
            acting.0.borrow_mut().running[0].1 = long_ago;
            assert!(!acting.now());
        }
    }

    #[test]
    fn signature_help_marks_the_active_parameter() {
        let help: lsp_types::SignatureHelp = serde_json::from_value(json!({
            "signatures": [
                { "label": "fn push(&mut self, value: T)", "parameters": [{ "label": "&mut self" }, { "label": "value: T" }] },
                { "label": "f(a: 😀, b)", "parameters": [{ "label": [2, 7] }, { "label": [9, 10] }], "activeParameter": 1 }
            ],
            "activeSignature": 7,
            "activeParameter": 1
        }))
        .unwrap();
        let help = signature_help(help).unwrap();
        assert_eq!(help.active, 1, "clamped to the last signature");
        let push = &help.signatures[0];
        assert_eq!(&push.label[push.active.clone().unwrap()], "value: T");
        let f = &help.signatures[1];
        // UTF-16 offsets: the emoji counts two units.
        assert_eq!(&f.label[f.active.clone().unwrap()], "b");
        assert!(
            signature_help(lsp_types::SignatureHelp {
                signatures: Vec::new(),
                active_signature: None,
                active_parameter: None,
            })
            .is_none()
        );
        let offsets = lsp_types::ParameterLabel::LabelOffsets([3, 99]);
        assert_eq!(parameter_range("f(a)", &offsets), None);
    }

    #[test]
    fn changes_already_flushed_are_not_sent_again() {
        let v1 = Rope::from("v.");
        let v2 = Rope::from("v.p");
        let v3 = Rope::from("v.pu");
        let typed_p: Rc<[Edit]> = Rc::from(vec![Edit::new(2..2, "p")]);
        let typed_u: Rc<[Edit]> = Rc::from(vec![Edit::new(3..3, "u")]);
        // The next version: its own edits are used.
        let next = pending_edits(&v1, 1, Some(typed_p.clone()), &v2, 2).unwrap();
        assert!(Rc::ptr_eq(&next, &typed_p));
        // A flush already sent version 2: its late event is skipped.
        assert!(pending_edits(&v2, 2, Some(typed_p), &v2, 2).is_none());
        // Two versions at once (a flush after two keystrokes): the event's edits start
        // from version 2, not from our version 1, so the change is worked out.
        let both = pending_edits(&v1, 1, Some(typed_u), &v3, 3).unwrap();
        assert_eq!(text::ops::apply(&v1, &both), v3);
        // A whole-text replacement (undo) is worked out too.
        assert_eq!(pending_edits(&v3, 3, None, &v1, 4).unwrap().len(), 1);
    }

    #[test]
    fn completion_items_replace_up_to_the_cursor_only() {
        let rope = Rope::from_str("let x = foo.ba\nnext");
        let offset = 14; // after "ba"
        let item: lsp_types::CompletionItem = serde_json::from_value(json!({
            "label": "bar",
            "kind": 2,
            "textEdit": { "range": { "start": { "line": 0, "character": 12 }, "end": { "line": 0, "character": 14 } }, "newText": "bar()" },
            "additionalTextEdits": [{ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": "use x;\n" }]
        }))
        .unwrap();
        let c = completion_item(
            item,
            &rope,
            offset,
            word_start(&rope, offset),
            Encoding::Utf16,
        )
        .unwrap();
        assert_eq!(c.replace, 12..14);
        assert_eq!(c.text, "bar()");
        assert_eq!(c.kind, CompletionKind::Function);
        assert_eq!(c.additional[0].range, 0..0);
        // No edit: replaces the word before the cursor with the label.
        let plain: lsp_types::CompletionItem =
            serde_json::from_value(json!({ "label": "baz" })).unwrap();
        let c = completion_item(
            plain,
            &rope,
            offset,
            word_start(&rope, offset),
            Encoding::Utf16,
        )
        .unwrap();
        assert_eq!((c.replace, c.text.as_str()), (12..14, "baz"));
        // An edit that does not end at the cursor is refused.
        let odd: lsp_types::CompletionItem = serde_json::from_value(json!({
            "label": "x",
            "textEdit": { "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 1, "character": 2 } }, "newText": "x" }
        }))
        .unwrap();
        assert!(
            completion_item(
                odd,
                &rope,
                offset,
                word_start(&rope, offset),
                Encoding::Utf16
            )
            .is_none()
        );
    }

    #[test]
    fn problems_are_converted_and_counted() {
        let rope = Rope::from_str("fn main() {\n    let x: u32 = \"no\";\n}\n");
        let list: Vec<lsp_types::Diagnostic> = serde_json::from_value(json!([
            { "range": { "start": { "line": 1, "character": 17 }, "end": { "line": 1, "character": 21 } }, "severity": 1, "message": "mismatched types", "source": "rustc", "code": "E0308" },
            { "range": { "start": { "line": 1, "character": 8 }, "end": { "line": 1, "character": 9 } }, "severity": 2, "message": "unused variable" },
            { "range": { "start": { "line": 9, "character": 0 }, "end": { "line": 9, "character": 0 } }, "message": "no severity counts as an error" }
        ]))
        .unwrap();
        assert_eq!(count(&list), (2, 1));
        let converted = convert_all(&list, &rope, Encoding::Utf16, 1);
        let line1 = rope.line_to_char(1);
        assert_eq!(converted[0].range, line1 + 17..line1 + 21);
        assert_eq!(converted[0].code.as_deref(), Some("E0308"));
        assert_eq!(converted[1].severity, Severity::Warning);
        assert_eq!(converted[2].range, rope.len_chars()..rope.len_chars());
    }

    #[test]
    fn hover_contents_of_every_shape_become_blocks() {
        let md = lsp_types::HoverContents::Markup(lsp_types::MarkupContent {
            kind: lsp_types::MarkupKind::Markdown,
            value: "```rust\nfn f()\n```\nDoes things.".into(),
        });
        assert_eq!(
            hover_blocks(md),
            vec![
                HoverBlock::Code("fn f()".into()),
                HoverBlock::Text("Does things.".into())
            ]
        );
        let old = lsp_types::HoverContents::Array(vec![
            lsp_types::MarkedString::LanguageString(lsp_types::LanguageString {
                language: "rust".into(),
                value: "u32".into(),
            }),
            lsp_types::MarkedString::String("text".into()),
        ]);
        assert_eq!(
            hover_blocks(old),
            vec![
                HoverBlock::Code("u32".into()),
                HoverBlock::Text("text".into())
            ]
        );
    }

    #[test]
    fn from_lsp_is_used_for_targets() {
        let rope = Rope::from_str("abc\ndef");
        let t = Target {
            path: PathBuf::from("x"),
            range: lsp_types::Range::new(
                lsp_types::Position::new(1, 1),
                lsp_types::Position::new(1, 2),
            ),
            encoding: Encoding::Utf8,
        };
        assert_eq!(t.char_range(&rope), 5..6);
        assert_eq!(
            from_lsp(&rope, lsp_types::Position::new(0, 9), Encoding::Utf8),
            3
        );
    }
}
