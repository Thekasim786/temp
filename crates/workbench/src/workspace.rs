//! The window's contents: title bar, activity bar, sidebar, tabs, find bar, the active
//! tab, the quick input and the status bar.

mod agent_attach;
mod agent_files;
mod apply_edit;
mod auto_save;
mod blame;
mod breadcrumbs;
mod clone;
mod command_sandbox;
pub(crate) mod custom_editors;
mod debug;
mod extension_debug;
pub(crate) mod extension_host;
mod extension_tasks;
mod extension_terminals;
mod file_format;
mod find_bar;
pub(crate) use blame::apply_settings as apply_blame_settings;
pub(crate) use breadcrumbs::apply_settings as apply_breadcrumb_settings;
mod facts;
pub(crate) mod file_style;
mod groups;
mod images;
mod inline_edit;
mod language;
mod lenses;
mod navigation;
pub(crate) mod outline;
mod panel;
mod peek;
mod plugin_status;
mod plugin_views;
mod plugins;
mod popup;
mod preview;
mod refactor;
mod run_code;
pub(crate) mod session;
mod settings_page;
mod sizes;
mod source_control;
mod tasks;
mod title_bar;
pub(crate) mod view_options;
mod web_pages;
mod windows;

pub use windows::NEW_WINDOW;

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use gpui::{
    App, ClickEvent, ClipboardItem, Context, Entity, FocusHandle, Focusable, ModifiersChangedEvent,
    MouseButton, PathPromptOptions, SharedString, Subscription, Task, Window, div, prelude::*, px,
};

use crate::actions::*;
use crate::activity_bar::{self, SidebarView};
use crate::agent_panel::chats::AgentChats;
use crate::diff_view::DiffView;
use crate::extension_page::ExtensionPage;
use crate::extension_views::ExtensionViews;
use crate::extensions::Extensions;
use crate::extensions_view::{ExtensionsView, ExtensionsViewEvent, Subject};
use crate::file_index::{FileIndex, MAX_FILES};
use crate::file_tree::{FileTree, FileTreeEvent};
use crate::image_view::ImageView;
use crate::keybindings_editor::KeybindingsEditor;
use crate::language_servers::RunOn;
use crate::layout::{Direction, GroupId, Layout};
use crate::menus;
use crate::questions::Questions;
use crate::quick_input::{Mode, Pick, QuickInput, QuickInputEvent, Sources, TabItem};
use crate::search_view::{SearchEvent, SearchView};
use crate::settings_view::SettingsView;
use crate::source_control::SourceControl;
use crate::welcome::{Welcome, WelcomeEvent};
use editor::{Editor, EditorEvent, ViewState};
use gpui::EntityId;
use keymap::COMMANDS;
use settings::editorconfig;
use settings::{Recent, RecentChange, Settings};
use std::collections::{BTreeSet, HashMap, HashSet};
use text::{Document, FindOptions, MAX_MATCHES, Rope, Selection, find_all, find_all_in};
use ui::FileIcon;
use ui::theme::scaled;
use ui::theme::{self, Theme};

/// How long a status bar message stays.
const MESSAGE_TIME: Duration = Duration::from_secs(8);
/// Closed tabs remembered for Reopen Closed Editor.
const MAX_CLOSED: usize = 20;
/// Places remembered for Go Back / Go Forward.
const MAX_NAV: usize = 64;
/// A Go to File index younger than this is reused instead of rebuilt.
const INDEX_FRESH_FOR: Duration = Duration::from_secs(5);
/// Zoom is saved this long after the last change, so holding Ctrl+= writes once.
const ZOOM_SAVE_DELAY: Duration = Duration::from_millis(400);
/// The recent list is written this long after the last change (opening many files
/// in a row writes once).
const RECENT_SAVE_DELAY: Duration = Duration::from_secs(1);

enum TabKind {
    Editor(Entity<Editor>),
    Shortcuts(Entity<KeybindingsEditor>),
    Settings(Entity<SettingsView>),
    Welcome(Entity<Welcome>),
    /// The diff editor. When it shows changes not yet staged, its newer side is the
    /// file's own document, so the tab counts as a view of that document.
    Diff(Entity<DiffView>, Option<Entity<Editor>>),
    /// The commit graph.
    Graph(Entity<crate::graph_view::GraphView>),
    /// A Markdown file as it reads. The editor is never shown: it keeps the document
    /// open, so the tab counts as a view of it (unsaved text, changes on disk).
    Preview(Entity<crate::markdown_preview::Preview>, Entity<Editor>),
    /// A picture.
    Image(Entity<ImageView>),
    /// What there is to know about an extension or plugin.
    Extension(Entity<ExtensionPage>),
    /// A web page of an extension.
    Page(Entity<crate::web_page::PageView>),
    /// A file of the last session, not read yet: it is when the tab is shown.
    Unloaded(session::Unloaded),
    /// A web page of the last session, until its extension brings it back.
    Asleep(web_pages::AsleepPage),
    /// A file in an editor of an extension.
    Custom(custom_editors::CustomTab),
}

struct Tab {
    /// Stable identity, for recently-used order and navigation history.
    id: u64,
    kind: TabKind,
    _subscription: Option<Subscription>,
}

impl Tab {
    /// The editor of a plain file tab (not the diff editor's).
    fn editor(&self) -> Option<&Entity<Editor>> {
        match &self.kind {
            TabKind::Editor(e) => Some(e),
            _ => None,
        }
    }

    /// An editor on the document this tab shows: a file tab's, or a diff editor's
    /// newer side when that is the file's own document.
    fn doc_editor(&self) -> Option<&Entity<Editor>> {
        match &self.kind {
            TabKind::Editor(e) => Some(e),
            TabKind::Diff(_, live) => live.as_ref(),
            TabKind::Preview(_, editor) => Some(editor),
            TabKind::Custom(custom) => custom.text.as_ref(),
            _ => None,
        }
    }

    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match &self.kind {
            TabKind::Editor(e) => e.read(cx).focus_handle.clone(),
            TabKind::Shortcuts(k) => k.focus_handle(cx),
            TabKind::Settings(s) => s.focus_handle(cx),
            TabKind::Welcome(w) => w.focus_handle(cx),
            TabKind::Diff(d, _) => d.focus_handle(cx),
            TabKind::Graph(g) => g.focus_handle(cx),
            TabKind::Preview(p, _) => p.focus_handle(cx),
            TabKind::Image(i) => i.focus_handle(cx),
            TabKind::Extension(p) => p.focus_handle(cx),
            TabKind::Page(p) => p.focus_handle(cx),
            TabKind::Unloaded(u) => u.focus_handle.clone(),
            TabKind::Asleep(a) => a.focus_handle.clone(),
            TabKind::Custom(c) => c.focus(cx),
        }
    }

    fn title(&self, cx: &App) -> String {
        match &self.kind {
            TabKind::Editor(e) => e.read(cx).doc(cx).file_name(),
            TabKind::Shortcuts(_) => "Keyboard Shortcuts".into(),
            TabKind::Settings(_) => "Settings".into(),
            TabKind::Welcome(_) => "Welcome".into(),
            TabKind::Diff(d, _) => d.read(cx).title(),
            TabKind::Graph(_) => "Git Graph".into(),
            TabKind::Preview(_, e) => format!("Preview {}", e.read(cx).doc(cx).file_name()),
            TabKind::Image(i) => file_name(i.read(cx).path()),
            TabKind::Extension(p) => p.read(cx).title(),
            TabKind::Page(p) => p.read(cx).about.title.to_string(),
            TabKind::Unloaded(u) => file_name(&u.path),
            TabKind::Asleep(a) => a.page.title.clone(),
            TabKind::Custom(c) => file_name(&c.path),
        }
    }

    fn dirty(&self, cx: &App) -> bool {
        match &self.kind {
            TabKind::Custom(custom) => custom.is_dirty(cx),
            _ => self.doc_editor().is_some_and(|e| e.read(cx).doc(cx).dirty),
        }
    }

    /// The file of the document this tab shows (a diff editor's too).
    fn path(&self, cx: &App) -> Option<PathBuf> {
        match &self.kind {
            TabKind::Diff(d, _) => Some(d.read(cx).path().clone()),
            TabKind::Image(i) => Some(i.read(cx).path().to_path_buf()),
            TabKind::Unloaded(u) => Some(u.path.clone()),
            TabKind::Custom(c) => Some(c.path.clone()),
            _ => self
                .doc_editor()
                .and_then(|e| e.read(cx).doc(cx).path.clone()),
        }
    }

    /// The icon in the tab strip.
    fn icon(&self, title: &str) -> gpui::AnyElement {
        let icon = match &self.kind {
            TabKind::Editor(_) | TabKind::Image(_) | TabKind::Unloaded(_) | TabKind::Custom(_) => {
                return FileIcon::for_name(title).themed(title);
            }
            TabKind::Shortcuts(_) | TabKind::Settings(_) => ui::Icon::Settings,
            TabKind::Welcome(_) => ui::Icon::Info,
            TabKind::Diff(..) => ui::Icon::SourceControl,
            TabKind::Graph(_) => ui::Icon::GitGraph,
            TabKind::Preview(..) => ui::Icon::Preview,
            TabKind::Extension(_) | TabKind::Page(_) | TabKind::Asleep(_) => ui::Icon::Extensions,
        };
        gpui::svg()
            .path(icon.path())
            .size(scaled(16.))
            .flex_none()
            .text_color(theme::muted_foreground())
            .into_any_element()
    }

    /// The file a plain file tab shows (`None` for diff editors and other tabs).
    fn file_path(&self, cx: &App) -> Option<PathBuf> {
        match &self.kind {
            TabKind::Unloaded(_) | TabKind::Image(_) | TabKind::Custom(_) => self.path(cx),
            _ => self.editor().and_then(|e| e.read(cx).doc(cx).path.clone()),
        }
    }

    fn unloaded(&self) -> Option<&session::Unloaded> {
        match &self.kind {
            TabKind::Unloaded(unloaded) => Some(unloaded),
            _ => None,
        }
    }

    /// The document this tab shows (other tabs may show it too).
    fn buffer_id(&self, cx: &App) -> Option<EntityId> {
        self.doc_editor().map(|e| e.read(cx).buffer().entity_id())
    }
}

/// An editor group: a strip of tabs and the content of the one shown.
struct Group {
    id: GroupId,
    tabs: Vec<Tab>,
    /// Index of the shown tab. A group is never left without tabs: closing its last
    /// one removes the group (or, for the last group, opens an untitled file).
    active: usize,
    /// Tab ids, most recently used first.
    mru: Vec<u64>,
    strip: crate::tab_strip::TabStrip,
    /// Where the shown file is (none for other tabs).
    crumbs: Option<breadcrumbs::Crumbs>,
}

impl Group {
    fn new(id: GroupId) -> Self {
        Self {
            id,
            tabs: Vec::new(),
            active: 0,
            mru: Vec::new(),
            strip: Default::default(),
            crumbs: None,
        }
    }
}

/// A place to come back to with Go Back.
struct NavPoint {
    tab: u64,
    path: Option<PathBuf>,
    head: usize,
}

/// What to put back when a previewing quick input is cancelled.
enum Restore {
    Nothing,
    View { tab: u64, state: ViewState },
    Theme(Arc<Theme>),
}

/// What a quick input says above its rows, and for text also what Enter will do.
#[derive(Default)]
struct Asking {
    prompt: Option<SharedString>,
    /// The text to start from.
    initial: Option<String>,
    /// The verb before what was typed: "Rename to".
    confirm: &'static str,
    /// What Enter does with nothing typed. Without it, something has to be typed.
    confirm_empty: Option<&'static str>,
    /// What is typed is a secret: it is shown as dots.
    masked: bool,
    /// Several entries of the list can be chosen; these are from the start.
    ticked: Option<BTreeSet<usize>>,
}

struct QuickState {
    view: Entity<QuickInput>,
    restore: Restore,
    /// A preview moved the editor or changed the theme, so cancelling must undo it.
    previewed: bool,
    _subscription: Subscription,
}

/// Layout to restore when leaving Zen Mode.
struct Zen {
    was_fullscreen: bool,
    sidebar_visible: bool,
    ai_panel_visible: bool,
}

struct FindBar {
    query: Entity<Editor>,
    replacement: Entity<Editor>,
    visible: bool,
    /// The replacement's row is shown.
    replacing: bool,
    options: FindOptions,
    /// The query is a regular expression (`$1` in the replacement refers to its groups).
    regex: bool,
    /// Why the query cannot be used (an invalid regular expression).
    error: Option<SharedString>,
    matches: Vec<Range<usize>>,
    _subscription: Subscription,
}

/// Files up to this size open at once; larger ones are read on a background thread
/// while the window stays responsive.
const SYNC_OPEN_BYTES: u64 = 4 * 1024 * 1024;

pub struct Workspace {
    /// The clone that is running.
    cloning: Option<clone::Cloning>,
    focus_handle: FocusHandle,
    questions: Entity<Questions>,
    /// The agent panel on the right (shown when `ai_panel_visible`).
    agent_panel: Entity<AgentChats>,
    /// The editor groups, in no particular order; `layout` says where each one is.
    groups: Vec<Group>,
    /// Index into `groups` of the group with the active tab.
    active_group: usize,
    layout: Layout,
    next_group_id: GroupId,
    /// Group ids, most recently active first.
    group_mru: Vec<GroupId>,
    /// Where a tab or file dragged over the editor area would land: a group, and the
    /// edge it would split off (`None`: into the group).
    group_drop: Option<(GroupId, Option<Direction>)>,
    next_tab_id: u64,
    /// Position in the active group's `mru` while cycling with Ctrl+Tab; committed
    /// when Ctrl is released.
    mru_cycle: Option<usize>,
    /// The tabs the last Show All Editors listed, by id, to find the one picked.
    listed_tabs: Vec<u64>,
    /// Paths of closed tabs, most recent last.
    closed: Vec<PathBuf>,
    nav_back: Vec<NavPoint>,
    nav_forward: Vec<NavPoint>,
    /// Set while Go Back/Forward moves, so the move is not recorded again.
    navigating: bool,
    /// Files being read on a background thread (large ones), so a second request for
    /// the same file does not start another read.
    loading: HashSet<PathBuf>,
    file_tree: Option<Entity<FileTree>>,
    files: Arc<FileIndex>,
    files_built: Option<Instant>,
    index_task: Option<Task<()>>,
    /// Counts changes seen in the open folder, so an index built while files changed
    /// is not taken as fresh.
    fs_generation: u64,
    /// Watches the open folder for changes made by other programs.
    watcher: Option<(fileops::Watcher, Task<()>)>,
    /// How the open documents are written.
    styled: file_style::StyledFiles,
    /// The bottom panel with the terminals, made the first time it is shown.
    terminal_panel: Option<(
        Entity<crate::terminal_panel::TerminalPanel>,
        [Subscription; 2],
    )>,
    /// The Problems view, made the first time it is shown.
    problems_view: Option<(
        Entity<crate::problems_view::ProblemsView>,
        [Subscription; 2],
    )>,
    /// The Processes view, made the first time it is shown.
    processes_view: Option<(
        Entity<crate::processes_view::ProcessesView>,
        [Subscription; 2],
    )>,
    /// Which view the panel shows.
    panel_view: crate::panel_tabs::PanelView,
    /// Panel height in pixels at 100% zoom.
    panel_height: f32,
    side_bar_width: f32,
    agent_width: f32,
    panel_visible: bool,
    sidebar_visible: bool,
    sidebar_view: SidebarView,
    ai_panel_visible: bool,
    zen: Option<Zen>,
    find: FindBar,
    quick_input: Option<QuickState>,
    /// The Search view, made the first time it is shown.
    search: Option<(Entity<SearchView>, Subscription)>,
    /// The title-bar menu that is open, by index into `menus::MENUS`.
    open_menu: Option<usize>,
    /// Keeps the tabs and unsaved text for the next start, and saves files by itself.
    session: session::SessionState,
    zoom_level: f32,
    zoom_save: Option<Task<()>>,
    /// Recently opened folders and files.
    recent: Recent,
    /// Not saved yet.
    recent_changes: Vec<RecentChange>,
    recent_save: Option<Task<()>>,
    show_welcome_on_startup: bool,
    /// Modification time of keybindings.json when last read, to notice outside edits.
    keybindings_modified: Option<SystemTime>,
    message: Option<SharedString>,
    message_task: Option<Task<()>>,
    close_armed: bool,
    /// Which bulk close ("Close All", ...) was asked once with unsaved files.
    bulk_close_armed: Option<&'static str>,
    last_title: String,
    /// Folders the trust question was asked about this session.
    trust_asked: HashSet<PathBuf>,
    /// What the open quick input list or prompt is for (rename, code actions).
    quick_purpose: Option<refactor::QuickPurpose>,
    /// The label of the task run last, for Rerun Last Task.
    last_task: Option<String>,
    /// The debug sessions this window started, until they end.
    debugging: HashMap<u64, crate::debugger::StartRequest>,
    /// Held while debug sessions are started: their questions, tasks and adapters.
    launch_queue: Rc<futures::lock::Mutex<()>>,
    blame: blame::BlameState,
    plugin_status: plugin_status::PluginStatus,
    extension_questions: extension_host::ExtensionQuestions,
    web_pages: web_pages::WebPages,
    _extensions_subscription: Option<Subscription>,
    _tree_subscription: Option<Subscription>,
    _activation_subscription: Subscription,
    _session_subscription: Subscription,
    outline: outline::Outline,
    /// The menu opened by a right click, if there is one.
    popup: Option<popup::Popup>,
    extension_views: (Entity<ExtensionViews>, Subscription),
    plugin_views: plugin_views::PluginViews,
    extension_terminals: extension_terminals::ExtensionTerminals,
    extension_runs: extension_tasks::ExtensionRuns,
    /// Counts the times settings.json was read again, to use only the last.
    settings_read: u64,
    _language_subscriptions: Vec<Subscription>,
    /// Git for the open folder, and the Source Control view.
    source_control: Entity<SourceControl>,
    _scm_subscriptions: Vec<Subscription>,
    /// The Run and Debug view, made the first time it is shown.
    debug_view: Option<(Entity<crate::debug_view::DebugView>, Subscription)>,
    extensions_view: Option<(Entity<ExtensionsView>, Subscription)>,
    /// The Debug Console panel view, made the first time it is shown.
    output_view: Option<(Entity<crate::output::OutputView>, [Subscription; 2])>,
    debug_console: Option<(
        Entity<crate::debug_console::DebugConsole>,
        [Subscription; 2],
    )>,
    _debug_subscription: Option<Subscription>,
    /// Events of the peek last opened (its Open and Close).
    _peek_subscription: Option<Subscription>,
}

impl Workspace {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(Editor::single_line);
        let replacement = cx.new(Editor::single_line);
        let find_subscription = cx.subscribe_in(&query, window, |this, _, event, window, cx| {
            if *event == EditorEvent::Edited {
                this.update_matches(true, window, cx);
            }
        });
        // Coming back to the window is when outside changes get noticed.
        let activation_subscription = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.check_active_on_disk(window, cx);
                this.check_keybindings_file(cx);
            } else {
                this.open_menu = None;
                this.window_left(cx);
            }
        });
        let root = std::env::current_dir().unwrap_or_default();
        let (source_control, scm_subscriptions) = Self::new_source_control(window, cx);
        let agent_panel = {
            let (workspace, scm) = (cx.entity().downgrade(), source_control.clone());
            let window = window.window_handle();
            cx.new(|cx| AgentChats::new(workspace, window, scm, cx))
        };
        let mut workspace = Self {
            focus_handle: cx.focus_handle(),
            questions: Questions::init(cx),
            agent_panel,
            groups: vec![Group::new(0)],
            active_group: 0,
            layout: Layout::new(0),
            next_group_id: 1,
            group_mru: vec![0],
            group_drop: None,
            next_tab_id: 0,
            mru_cycle: None,
            listed_tabs: Vec::new(),
            closed: Vec::new(),
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
            navigating: false,
            loading: HashSet::new(),
            file_tree: None,
            files: Arc::new(FileIndex::empty(root)),
            files_built: None,
            index_task: None,
            fs_generation: 0,
            watcher: None,
            styled: Default::default(),
            terminal_panel: None,
            problems_view: None,
            processes_view: None,
            panel_view: crate::panel_tabs::PanelView::Terminal,
            panel_height: panel::DEFAULT_PANEL_HEIGHT,
            side_bar_width: sizes::SIDE_BAR,
            agent_width: sizes::AGENT,
            panel_visible: false,
            sidebar_visible: true,
            sidebar_view: SidebarView::Explorer,
            ai_panel_visible: false,
            zen: None,
            find: FindBar {
                query,
                replacement,
                visible: false,
                replacing: false,
                options: FindOptions::default(),
                regex: false,
                error: None,
                matches: Vec::new(),
                _subscription: find_subscription,
            },
            quick_input: None,
            search: None,
            open_menu: None,
            session: Default::default(),
            zoom_level: 0.0,
            zoom_save: None,
            recent: Recent::default(),
            recent_changes: Vec::new(),
            recent_save: None,
            show_welcome_on_startup: true,
            keybindings_modified: keymap::user::path().and_then(|p| modified_time(&p)),
            message: None,
            message_task: None,
            close_armed: false,
            bulk_close_armed: None,
            last_title: String::new(),
            trust_asked: HashSet::new(),
            quick_purpose: None,
            last_task: None,
            debugging: HashMap::new(),
            launch_queue: Rc::default(),
            blame: blame::BlameState::default(),
            plugin_status: Default::default(),
            extension_questions: Default::default(),
            web_pages: Default::default(),
            _extensions_subscription: Extensions::global(cx)
                .map(|store| cx.observe(&store, |this, _, cx| this.plugins_changed(cx))),
            _tree_subscription: None,
            _activation_subscription: activation_subscription,
            // Every change that shows redraws the window, so none is missed.
            _session_subscription: cx.observe_self(|this, cx| {
                this.session_changed(cx);
                this.outline_follows(cx);
            }),
            outline: outline::Outline::new(window, cx),
            popup: None,
            extension_views: Self::watch_extension_views(window, cx),
            plugin_views: Default::default(),
            extension_terminals: Default::default(),
            extension_runs: Default::default(),
            settings_read: 0,
            _language_subscriptions: Self::watch_language_servers(window, cx),
            source_control,
            _scm_subscriptions: scm_subscriptions,
            debug_view: None,
            extensions_view: None,
            output_view: None,
            debug_console: None,
            _debug_subscription: Self::watch_debugger(window, cx),
            _peek_subscription: None,
            cloning: None,
        };
        workspace.add_editor_tab(Document::empty(), window, cx);
        workspace
    }

    /// Shows a message in the status bar.
    pub fn notify_message(&mut self, message: String, cx: &mut Context<Self>) {
        self.show_message(message, cx);
    }

    /// Shows `message` until a newer one replaces it or [`MESSAGE_TIME`] passes, so an
    /// old message never comes back once it no longer holds.
    fn show_message(&mut self, message: String, cx: &mut Context<Self>) {
        let message: SharedString = message.into();
        // The newest message wins over an older one from the editor ("Saved ...").
        if let Some(editor) = self.active_editor(cx) {
            editor.update(cx, |e, _| e.message = None);
        }
        self.message = Some(message.clone());
        self.message_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(MESSAGE_TIME).await;
            this.update(cx, |this, cx| {
                if this.message.as_ref() == Some(&message) {
                    this.message = None;
                    cx.notify();
                }
            })
            .ok();
        }));
        cx.notify();
    }

    /// The active editor group.
    fn group(&self) -> &Group {
        &self.groups[self.active_group]
    }

    fn group_mut(&mut self) -> &mut Group {
        &mut self.groups[self.active_group]
    }

    fn active_tab(&self) -> &Tab {
        let group = self.group();
        &group.tabs[group.active]
    }

    /// The active tab's text editor, if it is one.
    /// The editor commands act on: a plain editor tab's, or a diff's side last clicked.
    fn active_editor(&self, cx: &App) -> Option<Entity<Editor>> {
        let group = self.group();
        match &group.tabs.get(group.active)?.kind {
            TabKind::Editor(e) => Some(e.clone()),
            TabKind::Diff(d, _) => Some(d.read(cx).active_editor().clone()),
            _ => None,
        }
    }

    /// Every tab, in every group.
    fn all_tabs(&self) -> impl Iterator<Item = &Tab> {
        self.groups.iter().flat_map(|g| &g.tabs)
    }

    /// Where the tab with `id` is: (group index, tab index).
    fn find_tab(&self, id: u64) -> Option<(usize, usize)> {
        self.groups.iter().enumerate().find_map(|(g, group)| {
            let t = group.tabs.iter().position(|t| t.id == id)?;
            Some((g, t))
        })
    }

    fn group_index(&self, id: GroupId) -> Option<usize> {
        self.groups.iter().position(|g| g.id == id)
    }

    fn focus_active(&self, window: &mut Window, cx: &mut Context<Self>) {
        let handle = self.active_tab().focus_handle(cx);
        window.focus(&handle, cx);
    }

    // ---------------------------------------------------------------- zoom

    /// Applies a zoom level to the window (every size is in rems).
    pub fn apply_zoom(level: f32, window: &mut Window) {
        let level = clamp_zoom(level);
        window.set_rem_size(px(theme::BASE_REM * settings::ZOOM_STEP.powf(level)));
    }

    /// Sets the starting zoom (from settings) without saving it again.
    pub fn set_initial_zoom(&mut self, level: f32, window: &mut Window) {
        self.zoom_level = clamp_zoom(level);
        Self::apply_zoom(self.zoom_level, window);
    }

    fn set_zoom(&mut self, level: f32, window: &mut Window, cx: &mut Context<Self>) {
        let level = clamp_zoom(level);
        if level == self.zoom_level {
            return;
        }
        self.zoom_level = level;
        Self::apply_zoom(level, window);
        let percent = (settings::ZOOM_STEP.powf(level) * 100.).round();
        self.show_message(format!("Zoom {percent}%"), cx);
        self.zoom_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(ZOOM_SAVE_DELAY).await;
            let result = cx
                .background_spawn(async move { Settings::update(|s| s.zoom_level = level) })
                .await;
            if let Err(err) = result {
                this.update(cx, |this, cx| {
                    this.show_message(format!("Zoom not saved: {err:#}"), cx)
                })
                .ok();
            }
        }));
    }

    fn zoom_in(&mut self, _: &ZoomIn, window: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom_level.round() + 1., window, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, window: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(self.zoom_level.round() - 1., window, cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, window: &mut Window, cx: &mut Context<Self>) {
        self.set_zoom(0., window, cx);
    }

    // ---------------------------------------------------------------- layout

    /// Shows `view` in the sidebar, opening the sidebar if it is hidden.
    pub fn show_view(&mut self, view: SidebarView, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_view = view;
        self.sidebar_visible = true;
        if view == SidebarView::Search {
            self.focus_search(false, window, cx);
        } else if view == SidebarView::Debug {
            self.debug_view(window, cx);
        } else if view == SidebarView::Extensions
            && let Some(view) = self.extensions_view(window, cx)
        {
            view.update(cx, |v, cx| v.focus_query(window, cx));
        }
        cx.notify();
    }

    /// The Extensions view, made when it is first shown.
    fn extensions_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ExtensionsView>> {
        if let Some((view, _)) = &self.extensions_view {
            return Some(view.clone());
        }
        let store = Extensions::global(cx)?;
        // Another window may have changed them since this one started.
        store.update(cx, |store, cx| store.reload(cx));
        let view = cx.new(|cx| ExtensionsView::new(store, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                ExtensionsViewEvent::Open(subject) => {
                    this.open_extension_page(subject.clone(), window, cx)
                }
                ExtensionsViewEvent::UseTheme(name) => {
                    this.run_pick(Pick::Theme(name.clone()), None, window, cx)
                }
                ExtensionsViewEvent::ShowAgents => {
                    if !this.ai_panel_visible {
                        this.toggle_ai_panel_visibility(window, cx);
                    }
                }
                ExtensionsViewEvent::UseIcons(name) => {
                    this.use_icons(name.as_ref().map(ToString::to_string), cx);
                    let name = name.as_ref().map(ToString::to_string);
                    this.save_setting(move |s| s.icon_theme = name, cx);
                }
            });
        self.extensions_view = Some((view.clone(), subscription));
        Some(view)
    }

    /// Shows `subject` on the page for extensions. There is one: a list is looked through
    /// without filling the window with tabs.
    fn open_extension_page(
        &mut self,
        subject: Subject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((view, _)) = &self.extensions_view else {
            return;
        };
        let view = view.clone();
        let open = self.all_tabs().find_map(|t| match &t.kind {
            TabKind::Extension(page) => Some((t.id, page.clone())),
            _ => None,
        });
        match open {
            Some((id, page)) => {
                page.update(cx, |page, cx| page.show(subject, cx));
                self.activate_tab(id, window, cx);
            }
            None => {
                let page = cx.new(|cx| ExtensionPage::new(view.clone(), subject, cx));
                self.push_tab(TabKind::Extension(page), None, window, cx);
            }
        }
        // The list keeps the keyboard, to go on looking through it.
        view.update(cx, |view, cx| view.focus_list(window, cx));
    }

    /// Switches to an extension's icon theme, or back to our own icons.
    fn use_icons(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        let Some(store) = Extensions::global(cx) else {
            return;
        };
        let used = store.update(cx, |store, cx| store.use_icons(name, cx));
        cx.spawn(async move |this, cx| {
            if let Err(err) = used.await {
                this.update(cx, |this, cx| this.show_message(format!("{err:#}."), cx))
                    .ok();
            }
        })
        .detach();
    }

    // ---------------------------------------------------------------- search view

    fn root(&self, cx: &App) -> Option<PathBuf> {
        self.file_tree.as_ref().map(|t| t.read(cx).root.clone())
    }

    fn search_view(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Entity<SearchView> {
        if let Some((view, _)) = &self.search {
            return view.clone();
        }
        let root = self.root(cx);
        let workspace = cx.entity().downgrade();
        let buffers = std::rc::Rc::new(move |cx: &App| {
            workspace
                .upgrade()
                .map(|w| w.read(cx).unsaved_buffers(cx))
                .unwrap_or_default()
        });
        let view = cx.new(|cx| SearchView::new(root, buffers, window, cx));
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.on_search_event(event, window, cx)
        });
        self.search = Some((view.clone(), subscription));
        view
    }

    /// The text of open files with unsaved changes, for search to use instead of disk.
    fn unsaved_buffers(&self, cx: &App) -> search::Buffers {
        self.all_tabs()
            .filter_map(|t| t.doc_editor())
            .filter_map(|e| {
                let editor = e.read(cx);
                let path = editor.doc(cx).path.clone()?;
                editor.doc(cx).dirty.then(|| (path, editor.text()))
            })
            .collect()
    }

    /// Ctrl+Shift+F / Ctrl+Shift+H: shows the Search view with the editor's selection
    /// (if it fits on one line) in the search box.
    fn focus_search(&mut self, replace: bool, window: &mut Window, cx: &mut Context<Self>) {
        let selected = self.active_editor(cx).and_then(|editor| {
            let editor = editor.read(cx);
            let text = editor.rope().slice(editor.primary().range()).to_string();
            (!text.is_empty() && !text.contains('\n') && text.len() <= 1000).then_some(text)
        });
        self.sidebar_view = SidebarView::Search;
        self.sidebar_visible = true;
        let view = self.search_view(window, cx);
        view.update(cx, |v, cx| v.focus_query(selected, replace, window, cx));
        cx.notify();
    }

    /// Runs `f` on the Search view if it exists (commands do nothing before it is shown).
    fn with_search(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut SearchView, &mut Context<SearchView>),
    ) {
        if let Some((view, _)) = &self.search {
            view.update(cx, f);
        }
    }

    fn on_search_event(
        &mut self,
        event: &SearchEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SearchEvent::Open {
                path,
                line,
                start_col,
                end_line,
                end_col,
            } => {
                if let Some(point) = self.current_nav_point(cx) {
                    self.push_nav(point);
                }
                let target = text::normalize_path(path);
                let (start, end) = (
                    (*line as usize, *start_col as usize),
                    (*end_line as usize, *end_col as usize),
                );
                self.navigating = true;
                self.open_path_then(path, window, cx, move |this, window, cx| {
                    let opened = this.active_tab().path(cx);
                    if opened.as_deref() != Some(target.as_path()) {
                        return;
                    }
                    if let Some(editor) = this.active_editor(cx) {
                        editor.update(cx, |e, cx| e.select_span(start, end, window, cx));
                    }
                });
                self.navigating = false;
            }
            SearchEvent::ReplaceAll {
                files,
                matcher,
                replacement,
            } => self.replace_in_files(files, matcher, replacement, window, cx),
        }
    }

    /// Replaces in files open in tabs through their editors (one undo step each, left
    /// unsaved for the user), and in the rest on disk in the background.
    fn replace_in_files(
        &mut self,
        files: &[PathBuf],
        matcher: &search::Matcher,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut in_editors = 0usize;
        let mut on_disk = Vec::new();
        for path in files {
            let path = text::normalize_path(path);
            // Every view of a file shares one document, so any of them will do.
            let editor = self
                .all_tabs()
                .filter_map(|t| t.doc_editor())
                .find(|e| e.read(cx).doc(cx).path.as_deref() == Some(path.as_path()))
                .cloned();
            match editor {
                Some(editor) => {
                    let current = editor.read(cx).text();
                    let edits = search::replacement_edits(matcher, &current, replacement);
                    if !edits.is_empty() {
                        in_editors += edits.len();
                        editor.update(cx, |e, cx| e.apply_byte_edits(&edits, window, cx));
                    }
                }
                None => on_disk.push(path),
            }
        }
        let matcher = matcher.clone();
        let replacement = replacement.to_string();
        cx.spawn_in(window, async move |this, cx| {
            let (replaced, errors) = cx
                .background_spawn(async move {
                    let mut replaced = 0usize;
                    let mut errors = Vec::new();
                    for path in on_disk {
                        match search::replace_in_file(&path, &matcher, &replacement) {
                            Ok(n) => replaced += n,
                            Err(err) => errors.push(format!("{err:#}")),
                        }
                    }
                    (replaced, errors)
                })
                .await;
            this.update(cx, |this, cx| {
                let total = replaced + in_editors;
                let mut message = format!(
                    "Replaced {total} occurrence{}.",
                    if total == 1 { "" } else { "s" }
                );
                if in_editors > 0 {
                    message.push_str(" Files open in tabs are changed but not saved yet.");
                }
                if let Some(first) = errors.first() {
                    message.push_str(&format!(
                        " {} file(s) could not be changed: {first}",
                        errors.len()
                    ));
                }
                this.show_message(message, cx);
                this.with_search(cx, |v, cx| v.refresh(cx));
            })
            .ok();
        })
        .detach();
    }

    /// Activity bar click: clicking the view already shown hides the sidebar, as in VS Code.
    pub(crate) fn click_activity(
        &mut self,
        view: SidebarView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.sidebar_visible && self.sidebar_view == view {
            self.sidebar_visible = false;
            cx.notify();
        } else {
            self.show_view(view, window, cx);
        }
    }

    pub(crate) fn toggle_ai_panel_visibility(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ai_panel_visible = !self.ai_panel_visible;
        if self.ai_panel_visible {
            self.agent_panel.update(cx, |p, cx| p.shown(window, cx));
        }
        cx.notify();
    }

    /// Shows the agent panel without moving the focus (the agent asks something).
    pub(crate) fn show_agent_panel(&mut self, cx: &mut Context<Self>) {
        if !self.ai_panel_visible {
            self.ai_panel_visible = true;
            cx.notify();
        }
    }

    fn toggle_sidebar(&mut self, _: &ToggleSidebar, _: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_visible = !self.sidebar_visible;
        cx.notify();
    }

    fn toggle_full_screen(
        &mut self,
        _: &ToggleFullScreen,
        window: &mut Window,
        _: &mut Context<Self>,
    ) {
        window.toggle_fullscreen();
    }

    fn toggle_zen_mode(&mut self, _: &ToggleZenMode, window: &mut Window, cx: &mut Context<Self>) {
        match self.zen.take() {
            Some(zen) => self.leave_zen(zen, window),
            None => {
                self.zen = Some(Zen {
                    was_fullscreen: window.is_fullscreen(),
                    sidebar_visible: self.sidebar_visible,
                    ai_panel_visible: self.ai_panel_visible,
                });
                self.sidebar_visible = false;
                self.ai_panel_visible = false;
                if !window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
            }
        }
        cx.notify();
    }

    fn leave_zen(&mut self, zen: Zen, window: &mut Window) {
        self.sidebar_visible = zen.sidebar_visible;
        self.ai_panel_visible = zen.ai_panel_visible;
        if !zen.was_fullscreen && window.is_fullscreen() {
            window.toggle_fullscreen();
        }
    }

    // ---------------------------------------------------------------- tabs

    /// Adds a tab to the active group and shows it.
    fn push_tab(
        &mut self,
        kind: TabKind,
        subscription: Option<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let group = self.active_group;
        self.push_tab_in(group, kind, subscription, window, cx);
    }

    /// Adds a tab to group `group` (an index) and shows it there.
    fn push_tab_in(
        &mut self,
        group: usize,
        kind: TabKind,
        subscription: Option<Subscription>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.place_tab(group, (kind, subscription));
        let index = self.groups[group].tabs.len() - 1;
        self.activate_in(group, index, window, cx);
    }

    /// Adds a tab to group `group` (an index) without showing it. Returns its id.
    fn place_tab(&mut self, group: usize, tab: (TabKind, Option<Subscription>)) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        let (kind, subscription) = tab;
        let group = &mut self.groups[group];
        group.tabs.push(Tab {
            id,
            kind,
            _subscription: subscription,
        });
        group.mru.push(id);
        id
    }

    fn add_editor_tab(&mut self, doc: Document, window: &mut Window, cx: &mut Context<Self>) {
        let editor = cx.new(|cx| Editor::new(doc, cx));
        let group = self.active_group;
        self.add_editor_view(group, editor, window, cx);
    }

    /// Adds a tab showing `editor` (a new view, possibly of a document other tabs
    /// show too) to group `group` (an index).
    fn add_editor_view(
        &mut self,
        group: usize,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (kind, subscription) = self.editor_tab(editor, window, cx);
        self.push_tab_in(group, kind, subscription, window, cx);
    }

    /// What a tab showing `editor` consists of, connected to everything that follows
    /// a file: language servers, git, the debugger.
    fn editor_tab(
        &mut self,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (TabKind, Option<Subscription>) {
        let handle = editor.read(cx).focus_handle.clone();
        let left = {
            let editor = editor.downgrade();
            cx.on_blur(&handle, window, move |this, _, cx| {
                if let Some(editor) = editor.upgrade() {
                    this.editor_left(&editor, cx);
                }
            })
        };
        let subscription = cx.subscribe_in(&editor, window, |this, editor, event, window, cx| {
            let is_active = this.active_editor(cx).as_ref() == Some(editor);
            match event {
                EditorEvent::Edited => {
                    this.close_armed = false;
                    this.bulk_close_armed = None;
                    this.text_edited(cx);
                    if is_active && this.find.visible {
                        this.update_matches(false, window, cx)
                    }
                }
                EditorEvent::Saved => this.editor_saved(editor, window, cx),
                EditorEvent::Stage(request) => {
                    let buffer = editor.read(cx).buffer().clone();
                    let request = request.clone();
                    this.source_control
                        .update(cx, |scm, cx| scm.stage_request(buffer, request, cx));
                }
                // Plain editors show the file's own document: nothing to unstage there
                // (the editor says so itself).
                EditorEvent::Lens(action) => {
                    let (editor, action) = (editor.clone(), action.clone());
                    // A peek changes the editor, which is still handling its click.
                    cx.defer_in(window, move |this, window, cx| {
                        this.run_lens(&editor, &action, window, cx)
                    });
                }
                EditorEvent::BreakpointMenu { line } => {
                    let line = *line;
                    let editor = editor.clone();
                    // Opening a list focuses it: not while the editor is still handling
                    // its click.
                    cx.defer_in(window, move |this, window, cx| {
                        this.breakpoint_menu(&editor, line, window, cx)
                    });
                }
                EditorEvent::ContextMenu { .. } => {
                    return this.on_editor_menu(editor, event, window, cx);
                }
                // Nothing in the window itself shows the scroll position.
                EditorEvent::Scrolled => return this.preview_follow(editor, cx),
                EditorEvent::SelectionChanged | EditorEvent::Unstage(_) => {}
            }
            cx.notify();
        });
        self.attach_language_server(&editor, window, cx);
        self.attach_source_control(&editor, cx);
        self.attach_debugger(&editor, cx);
        let subscription = Subscription::join(subscription, left);
        (TabKind::Editor(editor), Some(subscription))
    }

    /// After an editor saved its file.
    fn editor_saved(
        &mut self,
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // An untitled file saved under a name may now have a server.
        self.attach_language_server(editor, window, cx);
        self.attach_source_control(editor, cx);
        self.attach_debugger(editor, cx);
        let path = editor.read(cx).doc(cx).path.clone();
        // Show a file saved under a new name without waiting for the watcher.
        if let (Some(tree), Some(path)) = (&self.file_tree, &path) {
            let changed = [path.clone()];
            tree.update(cx, |tree, cx| tree.invalidate(&changed, cx));
        }
        self.config_file_saved(path.as_deref(), window, cx);
    }

    /// Shows tab `index` of the active group.
    fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.active_group;
        self.activate_in(group, index, window, cx);
    }

    /// Makes group `group` (an index) the active one and shows its tab `index`.
    fn activate_in(
        &mut self,
        group: usize,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.groups.get(group).is_none_or(|g| index >= g.tabs.len()) {
            return;
        }
        let (previous_group, previous) = (self.active_group, self.group().active);
        if (previous_group, previous) != (group, index)
            && !self.navigating
            && let Some(point) = self.nav_point(previous_group, previous, cx)
        {
            self.push_nav(point);
        }
        // Find highlights follow the active tab.
        if let Some(editor) = self
            .groups
            .get(previous_group)
            .and_then(|g| g.tabs.get(previous))
            .and_then(|t| t.editor())
        {
            editor.update(cx, |e, cx| {
                e.search_matches.clear();
                cx.notify();
            });
        }
        self.active_group = group;
        let group_id = self.groups[group].id;
        self.group_mru.retain(|&g| g != group_id);
        self.group_mru.insert(0, group_id);
        self.group_mut().active = index;
        let id = self.group().tabs[index].id;
        if self.mru_cycle.is_none() {
            self.touch_mru(id);
        }
        self.focus_active(window, cx);
        if self.active_tab().unloaded().is_some() {
            self.load_tab(id, window, cx, |_, _, _| {});
        }
        if matches!(self.active_tab().kind, TabKind::Asleep(_)) {
            self.wake_page(id, cx);
        }
        if let (Some(tree), Some(path)) = (&self.file_tree, self.active_tab().path(cx)) {
            tree.update(cx, |tree, cx| tree.follow(&path, cx));
        }
        self.check_active_on_disk(window, cx);
        if self.find.visible {
            self.update_matches(false, window, cx);
        }
        cx.notify();
    }

    fn touch_mru(&mut self, id: u64) {
        let mru = &mut self.group_mut().mru;
        mru.retain(|&t| t != id);
        mru.insert(0, id);
    }

    /// Index of the tab with `id` in the active group.
    fn tab_index(&self, id: u64) -> Option<usize> {
        self.group().tabs.iter().position(|t| t.id == id)
    }

    /// Reloads the active tab if another program changed its file (or warns, if it has unsaved edits).
    fn check_active_on_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(editor) = self.active_editor(cx) {
            editor.update(cx, |editor, cx| editor.check_disk(window, cx));
        }
        if let TabKind::Image(image) = &self.active_tab().kind {
            image.clone().update(cx, |image, cx| image.check_disk(cx));
        }
    }

    /// Opens `path` in a tab of the active group, or switches to it if it is open
    /// there. A file open in another group gets another view of the same document, so
    /// both show the same text and unsaved state.
    pub fn open_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        self.open_path_then(path, window, cx, |_, _, _| {});
    }

    /// [`Self::open_path`], then `then` once the file is showing (at once, or after a
    /// large file has been read in the background). Not called if it cannot be opened.
    fn open_path_then(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let path = text::normalize_path(path);
        if let Some(index) = self
            .group()
            .tabs
            .iter()
            .position(|t| t.file_path(cx).as_deref() == Some(path.as_path()))
        {
            let id = self.group().tabs[index].id;
            // `then` needs the text: it may have to be read first.
            return self.load_tab(id, window, cx, move |this, window, cx| {
                if let Some((group, index)) = this.find_tab(id) {
                    this.activate_in(group, index, window, cx);
                    then(this, window, cx);
                }
            });
        }
        if let Some(chosen) = self.custom_editor_for(&path, cx) {
            self.drop_blank_untitled(cx);
            self.open_custom(path, chosen, window, cx);
            return then(self, window, cx);
        }
        if crate::image_view::is_image(&path) {
            self.drop_blank_untitled(cx);
            self.add_image_tab(self.active_group, path, window, cx);
            return then(self, window, cx);
        }
        let group = self.group().id;
        // A large file finishes loading later: keep whether this open is a history
        // navigation (which must not record a new history entry) for that moment.
        let navigating = self.navigating;
        self.load_editor(path, window, cx, move |this, editor, window, cx| {
            // The group may have been closed while a large file was loading.
            let index = this.group_index(group).unwrap_or(this.active_group);
            if index == this.active_group {
                this.drop_blank_untitled(cx);
            }
            let was_navigating = std::mem::replace(&mut this.navigating, navigating);
            this.add_editor_view(index, editor, window, cx);
            then(this, window, cx);
            this.navigating = was_navigating;
        });
    }

    /// A new editor for `path`, handed to `then`: another view of its document if a tab
    /// shows it already (so every view shares the text and unsaved state), otherwise
    /// read from disk, on a background thread for files over [`SYNC_OPEN_BYTES`].
    /// Reports a file that cannot be read.
    pub(crate) fn load_editor(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Entity<Editor>, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let path = text::normalize_path(&path);
        let open_elsewhere = self
            .all_tabs()
            .filter_map(|t| t.doc_editor())
            .find(|e| e.read(cx).doc(cx).path.as_deref() == Some(path.as_path()))
            .map(|e| e.read(cx).buffer().clone());
        if let Some(buffer) = open_elsewhere {
            let editor = cx.new(|cx| Editor::for_buffer(buffer, cx));
            return then(self, editor, window, cx);
        }
        let large = std::fs::metadata(&path).is_ok_and(|m| m.len() > SYNC_OPEN_BYTES);
        if !large {
            match Document::open(&path) {
                Ok(doc) => {
                    self.remember(&path, false, cx);
                    let editor = cx.new(|cx| Editor::new(doc, cx));
                    then(self, editor, window, cx);
                }
                Err(err) => {
                    self.show_message(format!("Could not open {}: {err}", path.display()), cx)
                }
            }
            return;
        }
        if !self.loading.insert(path.clone()) {
            return;
        }
        let name = path.file_name().map_or_else(
            || path.display().to_string(),
            |n| n.to_string_lossy().into(),
        );
        let opening: SharedString = format!("Opening {name}\u{2026}").into();
        self.message = Some(opening.clone());
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let read_path = path.clone();
            let result = cx
                .background_spawn(async move { Document::open(&read_path) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.loading.remove(&path);
                match result {
                    Ok(doc) => {
                        this.remember(&path, false, cx);
                        if this.message.as_ref() == Some(&opening) {
                            this.message = None;
                        }
                        let editor = cx.new(|cx| Editor::new(doc, cx));
                        then(this, editor, window, cx);
                    }
                    Err(err) => {
                        this.show_message(format!("Could not open {}: {err}", path.display()), cx)
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Removes the only tab if it is an untouched "Untitled" one, so opening something
    /// replaces it instead of piling tabs up. The caller adds a tab right after.
    fn drop_blank_untitled(&mut self, cx: &App) {
        let group = self.group();
        let blank = group.tabs.len() == 1
            && group.tabs[0]
                .editor()
                .is_some_and(|e| e.read(cx).is_blank(cx));
        if blank {
            let group = self.group_mut();
            group.tabs.clear();
            group.mru.clear();
        }
    }

    // ---------------------------------------------------------------- recent and welcome

    /// Startup state from the app: the recent lists and whether Welcome shows at startup.
    pub fn set_startup_state(&mut self, recent: Recent, show_welcome_on_startup: bool) {
        self.recent = recent;
        self.show_welcome_on_startup = show_welcome_on_startup;
    }

    /// The most recently opened folder, if it still exists.
    pub fn last_folder(&self) -> Option<PathBuf> {
        self.recent.folders.first().filter(|p| p.is_dir()).cloned()
    }

    /// Adds `path` to the recent list and saves it a moment later, off the UI thread.
    fn remember(&mut self, path: &Path, folder: bool, cx: &mut Context<Self>) {
        let path = path.to_path_buf();
        let change = if folder {
            RecentChange::Folder(path)
        } else {
            RecentChange::File(path)
        };
        self.change_recent(change, cx);
    }

    fn forget(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.change_recent(RecentChange::Remove(path.to_path_buf()), cx);
    }

    fn change_recent(&mut self, change: RecentChange, cx: &mut Context<Self>) {
        self.recent.apply(&change);
        self.recent_changes.push(change);
        self.sync_welcome(cx);
        self.schedule_recent_save(cx);
    }

    fn schedule_recent_save(&mut self, cx: &mut Context<Self>) {
        if self.recent_save.is_some() {
            // It takes this change along, or starts over once it is done.
            return;
        }
        self.recent_save = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RECENT_SAVE_DELAY).await;
            let changes = this.update(cx, |this, _| std::mem::take(&mut this.recent_changes));
            let Ok(changes) = changes else {
                return;
            };
            let saved = cx
                .background_spawn(async move { Recent::save(&changes) })
                .await;
            this.update(cx, |this, cx| {
                this.recent_save = None;
                match saved {
                    Ok(mut recent) => {
                        // With what other windows opened, and what was opened here since.
                        for change in &this.recent_changes {
                            recent.apply(change);
                        }
                        this.recent = recent;
                        this.sync_welcome(cx);
                    }
                    Err(err) => this.show_message(format!("Recent list not saved: {err:#}"), cx),
                }
                if !this.recent_changes.is_empty() {
                    this.schedule_recent_save(cx);
                }
            })
            .ok();
        }));
    }

    /// Keeps an open Welcome page's recent folders current.
    fn sync_welcome(&mut self, cx: &mut Context<Self>) {
        let folders = self.recent.folders.clone();
        for tab in self.all_tabs() {
            if let TabKind::Welcome(w) = &tab.kind {
                w.update(cx, |w, cx| w.set_recent_folders(folders.clone(), cx));
            }
        }
    }

    /// Opens the Welcome page, or switches to it.
    pub fn show_welcome(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A view shows in one place only, so an open Welcome page is switched to.
        let open = self
            .all_tabs()
            .find(|t| matches!(t.kind, TabKind::Welcome(_)))
            .map(|t| t.id);
        if let Some(id) = open {
            return self.activate_tab(id, window, cx);
        }
        let folders = self.recent.folders.clone();
        let show = self.show_welcome_on_startup;
        let view = cx.new(|cx| Welcome::new(folders, show, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                WelcomeEvent::OpenFolder(path) => {
                    this.run_pick(Pick::Folder(path.clone()), None, window, cx)
                }
                WelcomeEvent::PickTheme(name) => {
                    this.run_pick(Pick::Theme(name.clone()), None, window, cx)
                }
                WelcomeEvent::SetShowOnStartup(show) => {
                    this.show_welcome_on_startup = *show;
                    let value = (!*show).then(|| "none".to_string());
                    this.save_setting(move |s| s.startup_editor = value, cx);
                }
            });
        self.drop_blank_untitled(cx);
        self.push_tab(TabKind::Welcome(view), Some(subscription), window, cx);
    }

    /// Alt+Z: wraps long lines at the window's edge in every editor, or stops wrapping,
    /// and remembers the choice in settings.json.
    fn toggle_word_wrap(&mut self, cx: &mut Context<Self>) {
        let on = editor::word_wrap() == editor::WordWrap::Off;
        editor::set_word_wrap(if on {
            editor::WordWrap::On
        } else {
            editor::WordWrap::Off
        });
        self.save_setting(move |s| s.set_word_wrap(if on { "on" } else { "off" }), cx);
        cx.refresh_windows();
    }

    /// Changes settings.json in the background; failures show in the status bar.
    pub fn save_setting(
        &mut self,
        change: impl FnOnce(&mut Settings) + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { Settings::update(change) })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(()) => this.refresh_settings_page(cx),
                Err(err) => this.show_message(format!("Setting not saved: {err:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Removes the tabs at `indices` (ascending) of group `group` (an index) without
    /// asking, remembering their files. A group left empty goes away, unless it is the
    /// last one, which gets an untitled file.
    fn remove_tabs_in(
        &mut self,
        group: usize,
        indices: &[usize],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(group_id) = self.groups.get(group).map(|g| g.id) else {
            return;
        };
        for &index in indices.iter().rev() {
            if index >= self.groups[group].tabs.len() {
                continue;
            }
            let tab = self.groups[group].tabs.remove(index);
            if let Some(path) = tab.file_path(cx) {
                self.closed.retain(|p| *p != path);
                self.closed.push(path);
                if self.closed.len() > MAX_CLOSED {
                    self.closed.remove(0);
                }
            }
            self.groups[group].mru.retain(|&t| t != tab.id);
        }
        let was_active = group == self.active_group;
        let active_id = self.group().id;
        if self.groups[group].tabs.is_empty() {
            if self.layout.remove(group_id) {
                self.groups.remove(group);
                self.group_mru.retain(|&g| g != group_id);
                if !was_active {
                    self.active_group = self.group_index(active_id).unwrap_or(0);
                    cx.notify();
                    return;
                }
                // Back to the group used most recently, like VS Code.
                let next = self
                    .group_mru
                    .iter()
                    .find_map(|&id| self.group_index(id))
                    .unwrap_or(0);
                let index = self.groups[next].active;
                // The old active tab no longer exists; activate without recording it.
                self.active_group = next;
                self.navigating = true;
                self.activate_in(next, index, window, cx);
                self.navigating = false;
            } else {
                self.active_group = group;
                self.add_editor_tab(Document::empty(), window, cx);
            }
            return;
        }
        // Like VS Code: go to the most recently used tab that is left.
        let g = &self.groups[group];
        let next = g
            .mru
            .iter()
            .find_map(|&id| g.tabs.iter().position(|t| t.id == id))
            .unwrap_or(0);
        if was_active {
            self.groups[group].active = next;
            self.navigating = true;
            self.activate_in(group, next, window, cx);
            self.navigating = false;
        } else {
            self.groups[group].active = next;
            cx.notify();
        }
    }

    /// Whether a tab other than `except` shows the same document as `tab`'s editor.
    fn has_other_view(&self, tab: &Tab, except: &[u64], cx: &App) -> bool {
        let Some(buffer) = tab.buffer_id(cx) else {
            return false;
        };
        self.all_tabs()
            .any(|t| t.id != tab.id && !except.contains(&t.id) && t.buffer_id(cx) == Some(buffer))
    }

    fn close_tab_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.group().tabs.len() {
            return;
        }
        if index != self.group().active {
            self.activate(index, window, cx);
        }
        // Closing one of several views of a document loses nothing.
        let last_view = !self.has_other_view(self.active_tab(), &[], cx);
        let editor = self.active_tab().doc_editor().cloned();
        let custom = matches!(self.active_tab().kind, TabKind::Custom(_));
        if last_view && let Some(editor) = editor {
            let (can_close, said) = editor.update(cx, |e, cx| {
                let can = e.confirm_discard("close the tab again", cx);
                // The text of an extension's editor is not shown: nor is what it says.
                (can, custom.then(|| e.message.take()).flatten())
            });
            if let Some(said) = said {
                self.show_message(said.to_string(), cx);
            }
            if !can_close {
                return;
            }
        }
        if custom && !self.custom_may_close(self.active_tab().id, cx) {
            return;
        }
        let group = self.active_group;
        self.remove_tabs_in(group, &[index], window, cx);
    }

    /// Unsaved documents that would be closed with the tabs `closing` (ids): each counted
    /// once, and only if no other tab keeps showing it.
    fn unsaved_among(&self, closing: &[u64], cx: &App) -> usize {
        let mut seen = HashSet::new();
        self.all_tabs()
            .filter(|t| closing.contains(&t.id) && t.dirty(cx))
            .filter(|t| !self.has_other_view(t, closing, cx))
            // An extension's document has no buffer, and no other view.
            .filter(|t| t.buffer_id(cx).is_none_or(|b| seen.insert(b)))
            .count()
    }

    /// Closes every tab of the active group matching `close`, asking once if that would
    /// lose unsaved changes.
    fn close_tabs_where(
        &mut self,
        what: &'static str,
        close: impl Fn(usize, &Tab, &App) -> bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (indices, ids): (Vec<usize>, Vec<u64>) = self
            .group()
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| close(*i, t, cx))
            .map(|(i, t)| (i, t.id))
            .unzip();
        if indices.is_empty() || !self.confirm_bulk_close(what, &ids, cx) {
            return;
        }
        let group = self.active_group;
        self.remove_tabs_in(group, &indices, window, cx);
    }

    /// Asks once (by a message; running the command again goes ahead) before closing
    /// tabs that hold the only views of unsaved documents.
    fn confirm_bulk_close(
        &mut self,
        what: &'static str,
        ids: &[u64],
        cx: &mut Context<Self>,
    ) -> bool {
        let unsaved = self.unsaved_among(ids, cx);
        if unsaved > 0 && self.bulk_close_armed != Some(what) {
            self.bulk_close_armed = Some(what);
            self.show_message(
                format!(
                    "{unsaved} file(s) have unsaved changes. Run {what} again to discard them."
                ),
                cx,
            );
            return false;
        }
        self.bulk_close_armed = None;
        true
    }

    fn new_file(&mut self, _: &NewFile, window: &mut Window, cx: &mut Context<Self>) {
        self.add_editor_tab(Document::empty(), window, cx);
    }

    fn close_tab(&mut self, _: &CloseTab, window: &mut Window, cx: &mut Context<Self>) {
        self.close_tab_at(self.group().active, window, cx);
    }

    /// Closes every tab in every group, leaving one group with an untitled file.
    fn close_all_tabs(&mut self, _: &CloseAllTabs, window: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<u64> = self.all_tabs().map(|t| t.id).collect();
        if !self.confirm_bulk_close("Close All", &ids, cx) {
            return;
        }
        for group_id in self.layout.groups() {
            if let Some(group) = self.group_index(group_id) {
                let all: Vec<usize> = (0..self.groups[group].tabs.len()).collect();
                self.remove_tabs_in(group, &all, window, cx);
            }
        }
    }

    fn close_editors_in_group(
        &mut self,
        _: &CloseEditorsInGroup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tabs_where("Close All Editors in Group", |_, _, _| true, window, cx);
    }

    fn close_other_tabs(
        &mut self,
        _: &CloseOtherTabs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.group().active;
        self.close_tabs_where("Close Others", move |i, _, _| i != active, window, cx);
    }

    fn close_saved_tabs(
        &mut self,
        _: &CloseSavedTabs,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_tabs_where("Close Saved", |_, t, cx| !t.dirty(cx), window, cx);
    }

    fn reopen_closed_tab(
        &mut self,
        _: &ReopenClosedTab,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        while let Some(path) = self.closed.pop() {
            if path.exists() {
                return self.open_path(&path, window, cx);
            }
        }
        self.show_message("No closed editors to reopen.".into(), cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.group();
        self.activate((group.active + 1) % group.tabs.len(), window, cx);
    }

    fn previous_tab(&mut self, _: &PreviousTab, window: &mut Window, cx: &mut Context<Self>) {
        let group = self.group();
        let n = group.tabs.len();
        self.activate((group.active + n - 1) % n, window, cx);
    }

    /// Ctrl+Tab: step through tabs in recently-used order while Ctrl is held.
    fn cycle_recent(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.group().mru.len();
        if n < 2 {
            return;
        }
        let at = self.mru_cycle.unwrap_or(0);
        let next = if forward {
            (at + 1) % n
        } else {
            (at + n - 1) % n
        };
        self.mru_cycle = Some(next);
        if let Some(index) = self.tab_index(self.group().mru[next]) {
            self.activate(index, window, cx);
        }
    }

    fn recent_tab_next(&mut self, _: &RecentTabNext, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle_recent(true, window, cx);
    }

    fn recent_tab_previous(
        &mut self,
        _: &RecentTabPrevious,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cycle_recent(false, window, cx);
    }

    fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        let m = &event.modifiers;
        if self.mru_cycle.is_some() && !m.control && !m.platform {
            self.mru_cycle = None;
            let id = self.active_tab().id;
            self.touch_mru(id);
        }
    }

    fn move_tab(&mut self, right: bool, cx: &mut Context<Self>) {
        let group = self.group_mut();
        let from = group.active;
        let to = if right {
            from + 1
        } else {
            from.wrapping_sub(1)
        };
        if to < group.tabs.len() {
            group.tabs.swap(from, to);
            group.active = to;
            cx.notify();
        }
    }

    fn open_tab_at(&mut self, action: &OpenTabAt, window: &mut Window, cx: &mut Context<Self>) {
        if action.index < self.group().tabs.len() {
            self.activate(action.index, window, cx);
        }
    }

    fn open_last_tab(&mut self, _: &OpenLastTab, window: &mut Window, cx: &mut Context<Self>) {
        let last = self.group().tabs.len() - 1;
        self.activate(last, window, cx);
    }

    fn focus_editor(&mut self, _: &FocusEditor, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_active(window, cx);
    }

    // ---------------------------------------------------------------- navigation history

    /// Where the active tab is, for Go Back.
    fn current_nav_point(&self, cx: &App) -> Option<NavPoint> {
        self.nav_point(self.active_group, self.group().active, cx)
    }

    fn nav_point(&self, group: usize, index: usize, cx: &App) -> Option<NavPoint> {
        let tab = self.groups.get(group)?.tabs.get(index)?;
        let head = tab.editor().map_or(0, |e| e.read(cx).primary().head);
        Some(NavPoint {
            tab: tab.id,
            path: tab.file_path(cx),
            head,
        })
    }

    fn push_nav(&mut self, point: NavPoint) {
        self.nav_back.push(point);
        if self.nav_back.len() > MAX_NAV {
            self.nav_back.remove(0);
        }
        self.nav_forward.clear();
    }

    fn navigate(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        let point = if back {
            self.nav_back.pop()
        } else {
            self.nav_forward.pop()
        };
        let Some(point) = point else {
            return;
        };
        if let Some(current) = self.current_nav_point(cx) {
            let other = if back {
                &mut self.nav_forward
            } else {
                &mut self.nav_back
            };
            other.push(current);
            if other.len() > MAX_NAV {
                other.remove(0);
            }
        }
        let head = point.head;
        let place_cursor = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
            if let Some(editor) = this.active_editor(cx) {
                editor.update(cx, |e, cx| {
                    let head = head.min(e.rope().len_chars());
                    e.center_cursor = true;
                    e.select_range(head..head, window, cx);
                });
            }
        };
        self.navigating = true;
        match (self.find_tab(point.tab), &point.path) {
            (Some((group, index)), _) => {
                self.activate_in(group, index, window, cx);
                place_cursor(self, window, cx);
            }
            (None, Some(path)) if path.exists() => {
                let path = path.clone();
                self.open_path_then(&path, window, cx, place_cursor)
            }
            _ => {}
        }
        self.navigating = false;
    }

    fn navigate_back(&mut self, _: &NavigateBack, window: &mut Window, cx: &mut Context<Self>) {
        self.navigate(true, window, cx);
    }

    fn navigate_forward(
        &mut self,
        _: &NavigateForward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.navigate(false, window, cx);
    }

    // ---------------------------------------------------------------- files and folders

    fn open_file(&mut self, _: &OpenFile, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Open".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                for path in paths {
                    this.open_path(&path, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_folder(&mut self, _: &OpenFolder, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Open Folder".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            if let Some(path) = paths.into_iter().next() {
                this.update_in(cx, |this, window, cx| this.set_root(path, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// Shows `path` in the sidebar.
    pub fn set_root(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let path = text::normalize_path(&path);
        self.open_session(Some(path.clone()), ::session::Opening::Restore, window, cx);
        let tree = cx.new(|cx| FileTree::new(path.clone(), cx));
        self._tree_subscription = Some(cx.subscribe_in(&tree, window, Self::on_tree_event));
        self.file_tree = Some(tree);
        self.watcher = None;
        self.watcher = self.watch_folder(&path, window, cx);
        self.panel_folder_changed(cx);
        self.fs_generation += 1;
        let root = Some(path.clone());
        if let Some(servers) = crate::language_servers::LanguageServers::global(cx) {
            servers.update(cx, |s, cx| {
                s.clear_task_problems(cx);
                s.set_open_folder(Some(&path), cx);
            });
        }
        self.with_search(cx, |v, cx| v.set_root(root, cx));
        self.remember(&path, true, cx);
        let folder = Some(path.clone());
        self.source_control
            .update(cx, |scm, cx| scm.set_folder(folder, cx));
        self.files = Arc::new(FileIndex::empty(path.clone()));
        self.debug_folder_changed(cx);
        self.agent_panel
            .update(cx, |p, cx| p.set_root(Some(path), cx));
        self.files_built = None;
        self.index_task = None;
        self.sidebar_visible = true;
        cx.notify();
    }

    /// Starts watching the open folder; changes arrive in batches on the UI thread.
    fn watch_folder(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(fileops::Watcher, Task<()>)> {
        let (tx, mut rx) = futures::channel::mpsc::unbounded();
        // The watcher sends at most one batch every ~120 ms, so the channel stays small.
        let watcher = match fileops::Watcher::new(root, move |change| {
            let _ = tx.unbounded_send(change);
        }) {
            Ok(watcher) => watcher,
            Err(err) => {
                self.show_message(
                    format!(
                        "Changes made by other programs will not show up until you press Refresh in the Explorer: {err}"
                    ),
                    cx,
                );
                return None;
            }
        };
        let task = cx.spawn_in(window, async move |this, cx| {
            use futures::StreamExt;
            while let Some(change) = rx.next().await {
                let alive = this
                    .update_in(cx, |this, window, cx| this.on_fs_change(change, window, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        Some((watcher, task))
    }

    /// Something in the open folder changed on disk.
    fn on_fs_change(
        &mut self,
        change: fileops::Change,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Anything that changed may change git's status.
        self.source_control
            .update(cx, |scm, cx| scm.refresh_later(cx));
        let paths = match change {
            fileops::Change::Paths(paths) => Some(paths),
            fileops::Change::Rescan => None,
            fileops::Change::Repository => return,
        };
        self.fs_generation += 1;
        self.files_built = None;
        if let Some(tree) = &self.file_tree {
            tree.update(cx, |tree, cx| match &paths {
                Some(paths) => tree.invalidate(paths, cx),
                None => tree.refresh_all(cx),
            });
        }
        let named = |p: &PathBuf| p.file_name().is_some_and(|n| n == editorconfig::FILE_NAME);
        if paths.as_ref().is_none_or(|p| p.iter().any(named)) {
            self.restyle_all(cx);
        }
        if let Some(servers) = crate::language_servers::LanguageServers::global(cx) {
            servers.update(cx, |s, cx| s.files_changed(paths.as_deref(), cx));
        }
        // Open files that changed: reload them if clean, or say so if edited. One view
        // per document is enough (the others follow it).
        let mut seen = HashSet::new();
        let affected: Vec<Entity<Editor>> = self
            .all_tabs()
            .filter(|t| t.buffer_id(cx).is_some_and(|b| seen.insert(b)))
            .filter_map(|t| t.doc_editor())
            .filter(|e| match (&paths, e.read(cx).doc(cx).path.as_ref()) {
                (_, None) => false,
                (None, Some(_)) => true,
                (Some(paths), Some(file)) => paths.iter().any(|p| file.starts_with(p)),
            })
            .cloned()
            .collect();
        for editor in affected {
            editor.update(cx, |e, cx| e.check_disk(window, cx));
        }
        self.images_changed(paths.as_deref(), cx);
        cx.notify();
    }

    fn on_tree_event(
        &mut self,
        _: &Entity<FileTree>,
        event: &FileTreeEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            FileTreeEvent::OpenFile { path, focus } => {
                self.open_path(path, window, cx);
                if !focus && let Some(tree) = &self.file_tree {
                    window.focus(&tree.focus_handle(cx), cx);
                }
            }
            FileTreeEvent::Renamed { from, to } => self.follow_rename(from, to, cx),
            FileTreeEvent::Deleted(path) => self.close_removed(path, window, cx),
            FileTreeEvent::Extension(entry, path) => {
                let command = extension_host::ExtensionCommand {
                    extension: entry.extension.clone(),
                    command: entry.command.clone(),
                };
                self.run_extension_on(&command, &RunOn::File(path.clone()), cx);
            }
            FileTreeEvent::Message(message) => self.show_message(message.clone(), cx),
        }
    }

    /// A file or folder was renamed from `from` to `to`: open files keep their edits and
    /// follow the new name.
    pub(crate) fn follow_rename(&mut self, from: &Path, to: &Path, cx: &mut Context<Self>) {
        let moved = |p: &Path| {
            let rest = p.strip_prefix(from).ok()?;
            Some(if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            })
        };
        let editors: Vec<Entity<Editor>> = self
            .all_tabs()
            .filter_map(|t| t.doc_editor())
            .cloned()
            .collect();
        self.rename_unloaded(moved);
        self.rename_images(moved, cx);
        for editor in editors {
            let path = editor.read(cx).doc(cx).path.as_deref().and_then(moved);
            if let Some(path) = path {
                editor.update(cx, |e, cx| e.set_path(path, cx));
            }
        }
        let diffs: Vec<Entity<DiffView>> = self
            .all_tabs()
            .filter_map(|t| match &t.kind {
                TabKind::Diff(d, _) => Some(d.clone()),
                _ => None,
            })
            .collect();
        for diff in diffs {
            if let Some(path) = moved(diff.read(cx).path()) {
                diff.update(cx, |d, cx| d.set_path(path, cx));
            }
        }
        self.fs_generation += 1;
        self.files_built = None;
        cx.notify();
    }

    /// A file or folder at `path` was deleted: its files' tabs close, but ones with
    /// unsaved edits stay open and say the file is gone, so nothing typed is lost.
    pub(crate) fn close_removed(
        &mut self,
        path: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let under = |t: &Tab, cx: &App| t.path(cx).is_some_and(|p| p.starts_with(path));
        let dirty: Vec<Entity<Editor>> = self
            .all_tabs()
            .filter(|t| under(t, cx) && t.dirty(cx))
            .filter_map(|t| t.doc_editor().cloned())
            .collect();
        for editor in dirty {
            editor.update(cx, |e, cx| e.check_disk(window, cx));
        }
        for group_id in self.layout.groups() {
            let Some(group) = self.group_index(group_id) else {
                continue;
            };
            let clean: Vec<usize> = self.groups[group]
                .tabs
                .iter()
                .enumerate()
                .filter(|(_, t)| under(t, cx) && !t.dirty(cx))
                .map(|(i, _)| i)
                .collect();
            if !clean.is_empty() {
                self.remove_tabs_in(group, &clean, window, cx);
            }
        }
        self.fs_generation += 1;
        self.files_built = None;
        cx.notify();
    }

    /// Whether a tab with unsaved edits shows `path` or a file inside it.
    pub(crate) fn unsaved_under(&self, path: &Path, cx: &App) -> Option<PathBuf> {
        self.all_tabs()
            .find(|t| t.dirty(cx) && t.path(cx).is_some_and(|p| p.starts_with(path)))
            .and_then(|t| t.path(cx))
    }

    /// Runs `f` on the Explorer, showing it first.
    fn with_explorer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut FileTree, &mut Window, &mut Context<FileTree>),
    ) {
        let Some(tree) = self.file_tree.clone() else {
            return self.show_message("Open a folder first.".into(), cx);
        };
        self.show_view(SidebarView::Explorer, window, cx);
        tree.update(cx, |tree, cx| f(tree, window, cx));
    }

    fn close_folder(&mut self, _: &CloseFolder, window: &mut Window, cx: &mut Context<Self>) {
        self.open_session(None, ::session::Opening::Fresh, window, cx);
        self.file_tree = None;
        self.watcher = None;
        self.panel_folder_changed(cx);
        if let Some(servers) = crate::language_servers::LanguageServers::global(cx) {
            servers.update(cx, |s, cx| {
                s.clear_task_problems(cx);
                s.set_open_folder(None, cx);
            });
        }
        self.with_search(cx, |v, cx| v.set_root(None, cx));
        self.source_control
            .update(cx, |scm, cx| scm.set_folder(None, cx));
        self._tree_subscription = None;
        self.debug_folder_changed(cx);
        self.agent_panel.update(cx, |p, cx| p.set_root(None, cx));
        self.index_task = None;
        self.files = Arc::new(FileIndex::empty(PathBuf::new()));
        self.files_built = None;
        cx.notify();
    }

    fn save_all(&mut self, _: &SaveAll, _: &mut Window, cx: &mut Context<Self>) {
        // One view per document.
        let mut seen = HashSet::new();
        let editors: Vec<Entity<Editor>> = self
            .all_tabs()
            .filter(|t| t.buffer_id(cx).is_some_and(|b| seen.insert(b)))
            .filter_map(|t| t.doc_editor().cloned())
            .collect();
        let mut untitled = 0;
        for editor in editors {
            let still_unsaved = editor.update(cx, |e, cx| e.save_if_dirty(cx));
            if still_unsaved && editor.read(cx).doc(cx).path.is_none() {
                untitled += 1;
            }
        }
        self.save_custom_documents(cx);
        if untitled > 0 {
            self.show_message(
                format!(
                    "{untitled} untitled file(s) were not saved: give them a name with Save As."
                ),
                cx,
            );
        }
        cx.notify();
    }

    fn copy_path(&mut self, relative: bool, cx: &mut Context<Self>) {
        let Some(path) = self.active_tab().path(cx) else {
            return self.show_message("The active editor has no file yet.".into(), cx);
        };
        let shown = match (&self.file_tree, relative) {
            (Some(tree), true) => {
                let root = tree.read(cx).root.clone();
                path.strip_prefix(&root).unwrap_or(&path).to_path_buf()
            }
            _ => path,
        };
        cx.write_to_clipboard(ClipboardItem::new_string(shown.display().to_string()));
    }

    fn reveal_in_os(&mut self, _: &RevealInOs, _: &mut Window, cx: &mut Context<Self>) {
        let Some(path) = self.active_tab().path(cx).filter(|p| p.exists()) else {
            return self.show_message("The active editor's file is not on disk yet.".into(), cx);
        };
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { fileops::reveal(&path) })
                .await;
            if let Err(err) = result {
                this.update(cx, |this, cx| {
                    this.show_message(format!("Could not open the file manager: {err}"), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    /// Opens the user's snippets for the active file's language (or for every language).
    fn open_snippets(&mut self, _: &OpenSnippets, window: &mut Window, cx: &mut Context<Self>) {
        let language = self
            .active_editor(cx)
            .and_then(|e| lsp::registry::language_id(e.read(cx).language_name(cx)));
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let folder = extensions::user_snippets_folder().ok_or_else(|| {
                        anyhow::anyhow!("This system has no configuration folder")
                    })?;
                    extensions::ensure_user_snippets(&folder, language)
                })
                .await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(path) => this.open_path(&path, window, cx),
                Err(err) => this.show_message(format!("{err:#}."), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Reads the snippets again after one of the user's files was saved.
    fn reload_snippets(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Extensions::global(cx) else {
            return;
        };
        let task = store.update(cx, |store, cx| store.reload_and_tell(cx));
        cx.spawn(async move |this, cx| {
            if let Some(problem) = task.await {
                this.update(cx, |this, cx| this.show_message(problem, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn open_keybindings_file(
        &mut self,
        _: &OpenKeybindingsFile,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move { keymap::user::ensure_exists() })
                .await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(path) => this.open_path(&path, window, cx),
                Err(err) => this.show_message(format!("{err:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn open_default_keybindings(
        &mut self,
        _: &OpenDefaultKeybindings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = keymap::default_keybindings_json(keymap::Os::current());
        self.add_editor_tab(
            Document::scratch("Default Keyboard Shortcuts", text),
            window,
            cx,
        );
    }

    fn open_keyboard_shortcuts(
        &mut self,
        _: &OpenKeyboardShortcuts,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A view shows in one place only, so an open one is switched to.
        let open = self
            .all_tabs()
            .find(|t| matches!(t.kind, TabKind::Shortcuts(_)))
            .map(|t| t.id);
        if let Some(id) = open {
            return self.activate_tab(id, window, cx);
        }
        let view = cx.new(|cx| KeybindingsEditor::new(window, cx));
        self.push_tab(TabKind::Shortcuts(view), None, window, cx);
    }

    // ---------------------------------------------------------------- configuration files

    /// Reacts to settings.json or keybindings.json being saved in the editor.
    fn config_file_saved(
        &mut self,
        path: Option<&Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = path else {
            return;
        };
        if keymap::user::path().as_deref() == Some(path) {
            self.reload_keymap(cx);
        } else if Settings::path().as_deref() == Some(path) {
            self.reload_settings(window, cx);
        } else if path
            .parent()
            .is_some_and(|dir| extensions::user_snippets_folder().as_deref() == Some(dir))
        {
            self.reload_snippets(cx);
        } else if path
            .file_name()
            .is_some_and(|n| n == editorconfig::FILE_NAME)
        {
            self.restyle_all(cx);
        } else {
            self.launch_json_saved(path, cx);
        }
    }

    /// Re-reads keybindings.json on a background thread and applies it.
    fn reload_keymap(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (user, modified) = cx
                .background_spawn(async move {
                    let modified = keymap::user::path().and_then(|p| modified_time(&p));
                    (keymap::read_user(), modified)
                })
                .await;
            this.update(cx, |this, cx| {
                this.keybindings_modified = modified;
                let problems = keymap::apply(user, cx);
                let message = match problems.first() {
                    Some(p) => format!("keybindings.json: {p}"),
                    None => "Keyboard shortcuts updated.".into(),
                };
                this.show_message(message, cx);
                cx.refresh_windows();
            })
            .ok();
        })
        .detach();
    }

    /// Reloads the keymap if keybindings.json changed while the window was in the background.
    fn check_keybindings_file(&mut self, cx: &mut Context<Self>) {
        let known = self.keybindings_modified;
        cx.spawn(async move |this, cx| {
            let modified = cx
                .background_spawn(
                    async move { keymap::user::path().and_then(|p| modified_time(&p)) },
                )
                .await;
            if modified != known {
                this.update(cx, |this, cx| this.reload_keymap(cx)).ok();
            }
        })
        .detach();
    }

    /// Applies settings.json after it was saved.
    fn reload_settings(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.settings_read += 1;
        let this_read = self.settings_read;
        cx.spawn_in(window, async move |this, cx| {
            let (settings, problem) = cx.background_spawn(async move { Settings::load() }).await;
            this.update_in(cx, |this, window, cx| {
                // A later read knows more, and may be done already.
                if this.settings_read != this_read {
                    return;
                }
                if let Some(problem) = problem {
                    return this.show_message(problem, cx);
                }
                let name = (settings.color_theme.as_deref()).unwrap_or(theme::DEFAULT_THEME);
                match theme::theme_by_name(name) {
                    Some(t) => theme::set_active(t),
                    None => this.show_message(format!("Theme \"{name}\" not found."), cx),
                }
                if ui::icon_pack().map(|p| p.name.to_string()) != settings.icon_theme {
                    this.use_icons(settings.icon_theme.clone(), cx);
                }
                this.zoom_level = settings.zoom();
                Self::apply_zoom(this.zoom_level, window);
                if let Some(problem) = crate::apply_editor_settings(&settings) {
                    this.show_message(problem, cx);
                }
                if let Some(problem) = ui::code_font::problem(cx) {
                    this.show_message(problem, cx);
                }
                this.show_on_settings_page(&settings, cx);
                this.restyle_all(cx);
                if let Some(servers) = crate::language_servers::LanguageServers::global(cx) {
                    servers.update(cx, |s, cx| s.set_settings(&settings, cx));
                }
                if let Some(store) = Extensions::global(cx) {
                    store.update(cx, |store, cx| store.follow_settings(&settings, cx));
                }
                cx.refresh_windows();
            })
            .ok();
        })
        .detach();
    }

    // ---------------------------------------------------------------- quick input

    pub(crate) fn open_theme_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick_input(Mode::Themes, window, cx);
    }

    fn open_quick_input(&mut self, mode: Mode, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick_input_with(mode, Vec::new(), Asking::default(), window, cx);
    }

    /// Opens a list for another feature. Set `quick_purpose` after this.
    fn open_quick_list(
        &mut self,
        items: Vec<crate::quick_input::ListItem>,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let asking = Asking {
            prompt: Some(prompt.into()),
            ..Asking::default()
        };
        self.open_quick_input_with(Mode::Items, items, asking, window, cx);
    }

    /// Asks for a line of text for another feature. Set `quick_purpose` after this.
    fn ask_text(&mut self, asking: Asking, window: &mut Window, cx: &mut Context<Self>) {
        self.open_quick_input_with(Mode::Text, Vec::new(), asking, window, cx);
    }

    fn open_quick_input_with(
        &mut self,
        mode: Mode,
        items: Vec<crate::quick_input::ListItem>,
        asking: Asking,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.open_menu = None;
        if self.quick_input.is_some() {
            self.close_quick_input(true, window, cx);
        }
        self.quick_purpose = None;
        let editor = self.active_editor(cx);
        if matches!(mode, Mode::Line | Mode::Symbols) && editor.is_none() {
            return;
        }
        let (line_count, current_line) = editor.as_ref().map_or((0, 0), |e| {
            let e = e.read(cx);
            let rope = &e.rope();
            (rope.len_lines(), rope.char_to_line(e.primary().head) + 1)
        });
        let group = self.group();
        let recent = group
            .mru
            .iter()
            .filter_map(|&id| group.tabs.iter().find(|t| t.id == id))
            .filter_map(|t| t.path(cx))
            .collect();
        // Every group's tabs, in layout order; with several groups each says which.
        let several = self.groups.len() > 1;
        let mut listed = Vec::new();
        let mut tabs = Vec::new();
        for (n, group_id) in self.layout.groups().into_iter().enumerate() {
            let Some(group) = self.group_index(group_id) else {
                continue;
            };
            for t in &self.groups[group].tabs {
                let folder = t
                    .path(cx)
                    .and_then(|p| p.parent().map(|d| d.display().to_string()))
                    .unwrap_or_default();
                let detail = if several {
                    format!("Group {}  {folder}", n + 1)
                } else {
                    folder
                };
                listed.push(t.id);
                tabs.push(TabItem {
                    label: t.title(cx).into(),
                    detail: detail.into(),
                });
            }
        }
        self.listed_tabs = listed;
        let sources = Sources {
            files: self.files.clone(),
            recent,
            tabs,
            line_count,
            current_line,
            recent_folders: self.recent.folders.clone(),
            recent_files: self.recent.files.clone(),
            language: editor
                .as_ref()
                .map_or("Plain Text", |e| e.read(cx).language_name(cx)),
            items,
            ticked: asking.ticked,
            plugin_commands: {
                let mut commands = self.plugin_commands(cx);
                commands.extend(self.extension_commands(cx));
                commands
            },
            prompt: asking.prompt,
            initial: asking.initial.unwrap_or_default(),
            confirm: asking.confirm.into(),
            confirm_empty: asking.confirm_empty.map(Into::into),
            masked: asking.masked,
            document_symbols: self.document_symbol_source(cx),
            workspace_symbols: self.workspace_symbol_source(cx),
        };
        // Typing ":" switches any non-fixed mode to Go to Line, so the editor's view is
        // remembered whenever there is one; it is put back only if a preview moved it.
        let restore = match (mode, &editor) {
            (Mode::Themes, _) => Restore::Theme(theme::active()),
            (Mode::Editors | Mode::Recent, _) | (_, None) => Restore::Nothing,
            (_, Some(e)) => Restore::View {
                tab: self.active_tab().id,
                state: e.read(cx).view_state(),
            },
        };
        let view = cx.new(|cx| QuickInput::new(mode, sources, window, cx));
        let subscription = cx.subscribe_in(&view, window, |this, _, event, window, cx| {
            this.on_quick_input_event(event, window, cx)
        });
        window.focus(&view.focus_handle(cx), cx);
        self.quick_input = Some(QuickState {
            view,
            restore,
            previewed: false,
            _subscription: subscription,
        });
        if mode == Mode::Files {
            self.ensure_file_index(window, cx);
        }
        cx.notify();
    }

    fn close_quick_input(
        &mut self,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Restore> {
        let state = self.quick_input.take()?;
        if restore && state.previewed {
            match &state.restore {
                Restore::Nothing => {}
                Restore::View { tab, state } => {
                    if let Some(editor) = self
                        .find_tab(*tab)
                        .and_then(|(g, i)| self.groups[g].tabs[i].editor().cloned())
                    {
                        editor.update(cx, |e, cx| e.restore_view_state(state.clone(), window, cx));
                    }
                }
                Restore::Theme(original) => {
                    theme::set_active(original.clone());
                    cx.refresh_windows();
                }
            }
        }
        self.focus_active(window, cx);
        cx.notify();
        Some(state.restore)
    }

    fn on_quick_input_event(
        &mut self,
        event: &QuickInputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            QuickInputEvent::Preview(Pick::Line(line, column)) => {
                self.mark_previewed();
                if let Some(editor) = self.active_editor(cx) {
                    editor.update(cx, |e, cx| e.go_to_line(*line, *column, window, cx));
                }
            }
            QuickInputEvent::Preview(Pick::Theme(name)) => {
                self.mark_previewed();
                if let Some(t) = theme::theme_by_name(name) {
                    theme::set_active(t);
                    cx.refresh_windows();
                }
            }
            QuickInputEvent::Preview(_) => {}
            QuickInputEvent::WantsFiles => self.ensure_file_index(window, cx),
            QuickInputEvent::Cancelled => {
                // Whoever waits for an answer learns there is none.
                self.quick_purpose = None;
                self.close_quick_input(true, window, cx);
            }
            QuickInputEvent::Confirmed(pick) => {
                let restore = self.close_quick_input(false, window, cx);
                self.run_pick(pick.clone(), restore, window, cx);
            }
        }
    }

    fn mark_previewed(&mut self) {
        if let Some(q) = &mut self.quick_input {
            q.previewed = true;
        }
    }

    fn run_pick(
        &mut self,
        pick: Pick,
        restore: Option<Restore>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match pick {
            Pick::Folder(path) => {
                if path.is_dir() {
                    self.set_root(path, window, cx);
                } else {
                    self.show_message(format!("{} no longer exists.", path.display()), cx);
                    self.forget(&path, cx);
                }
            }
            Pick::File { path, .. }
                if matches!(self.quick_purpose, Some(refactor::QuickPurpose::AttachFile)) =>
            {
                self.quick_purpose = None;
                self.attach_picked_file(path, window, cx);
            }
            Pick::File { path, line } => {
                if !path.exists() && self.recent.files.contains(&path) {
                    self.show_message(format!("{} no longer exists.", path.display()), cx);
                    self.forget(&path, cx);
                    return;
                }
                if let Some(point) = self.current_nav_point(cx) {
                    self.push_nav(point);
                }
                self.navigating = true;
                self.open_path_then(&path, window, cx, move |this, window, cx| {
                    if let (Some((line, column)), Some(editor)) = (line, this.active_editor(cx)) {
                        editor.update(cx, |e, cx| e.go_to_line(line, column, window, cx));
                    }
                });
                self.navigating = false;
            }
            Pick::Command(index) => {
                let Some(command) = COMMANDS.get(index) else {
                    return;
                };
                match menus::build_action(command.id, cx) {
                    Some(action) => window.dispatch_action(action, cx),
                    None => {
                        self.show_message(format!("{} is not available yet.", command.title), cx)
                    }
                }
            }
            Pick::Plugin(command) => self.run_plugin(&command, window, cx),
            Pick::Extension(command) => self.run_extension(&command, cx),
            Pick::Line(line, column) => {
                if let Some(Restore::View { tab, state }) = restore {
                    self.push_nav(NavPoint {
                        tab,
                        path: self.active_tab().path(cx),
                        head: state.head(),
                    });
                }
                if let Some(editor) = self.active_editor(cx) {
                    editor.update(cx, |e, cx| e.go_to_line(line, column, window, cx));
                }
            }
            Pick::Tab(index) => {
                if let Some(&id) = self.listed_tabs.get(index) {
                    self.activate_tab(id, window, cx);
                }
            }
            Pick::Language(name) => {
                if let Some(editor) = self.active_editor(cx) {
                    let buffer = editor.read(cx).buffer().clone();
                    buffer.update(cx, |b, cx| b.set_language(name, cx));
                    self.style_file(&buffer, cx);
                }
            }
            Pick::Item(_) | Pick::Items(_) | Pick::Text(_) => {
                self.run_quick_purpose(pick, window, cx)
            }
            Pick::Target(target) => self.open_target(target, window, cx),
            Pick::Theme(name) => {
                let Some(chosen) = theme::theme_by_name(&name) else {
                    return;
                };
                theme::set_active(chosen.clone());
                cx.refresh_windows();
                let name = chosen.name.to_string();
                self.save_setting(move |s| s.color_theme = Some(name), cx);
            }
        }
    }

    /// Rebuilds the Go to File index in the background unless it is fresh.
    fn ensure_file_index(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.file_tree.as_ref().map(|t| t.read(cx).root.clone()) else {
            self.set_files_note(Some("Open a folder to search its files.".into()), cx);
            return;
        };
        if self.index_task.is_some()
            || self
                .files_built
                .is_some_and(|t| t.elapsed() < INDEX_FRESH_FOR)
        {
            return;
        }
        if self.files.entries.is_empty() {
            self.set_files_note(Some("Indexing files…".into()), cx);
        }
        let generation = self.fs_generation;
        self.index_task = Some(cx.spawn_in(window, async move |this, cx| {
            let index = cx
                .background_spawn(async move { FileIndex::build(root) })
                .await;
            this.update_in(cx, |this, window, cx| {
                let note = index.truncated.then(|| {
                    SharedString::from(format!(
                        "Only the first {MAX_FILES} files are searched in this folder."
                    ))
                });
                this.files = Arc::new(index);
                // Files changed while it was built: use it, but build again next time.
                this.files_built = (this.fs_generation == generation).then(Instant::now);
                this.index_task = None;
                if let Some(q) = &this.quick_input {
                    let files = this.files.clone();
                    q.view.update(cx, |q, cx| {
                        q.set_files_note(note, cx);
                        q.set_files(files, window, cx);
                    });
                }
            })
            .ok();
        }));
    }

    fn set_files_note(&mut self, note: Option<SharedString>, cx: &mut Context<Self>) {
        if let Some(q) = &self.quick_input {
            q.view.update(cx, |q, cx| q.set_files_note(note, cx));
        }
    }

    // ---------------------------------------------------------------- find and replace

    fn find(&mut self, _: &Find, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        // Start with the selected text, if it fits on one line.
        let selected = {
            let editor = editor.read(cx);
            let r = editor.primary().range();
            let text = editor.rope().slice(r).to_string();
            (!text.is_empty() && !text.contains('\n')).then_some(text)
        };
        self.find.visible = true;
        let query = self.find.query.clone();
        query.update(cx, |q, cx| match &selected {
            Some(text) => q.set_text(text, window, cx),
            None => {
                let len = q.rope().len_chars();
                q.select_range(0..len, window, cx);
            }
        });
        window.focus(&query.read(cx).focus_handle.clone(), cx);
        self.update_matches(false, window, cx);
        cx.notify();
    }

    fn find_replace(&mut self, _: &FindReplace, window: &mut Window, cx: &mut Context<Self>) {
        self.find(&Find, window, cx);
        if self.find.visible {
            self.find.replacing = true;
            let replacement = self.find.replacement.clone();
            window.focus(&replacement.read(cx).focus_handle.clone(), cx);
        }
    }

    /// Escape: closes the innermost open thing (menu, find bar, Zen Mode).
    fn close_find(&mut self, _: &CloseFind, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_popup(cx) {
            return;
        }
        if self.open_menu.take().is_some() {
            cx.notify();
            return;
        }
        if self.find.visible {
            self.find.visible = false;
            self.find.matches.clear();
            if let Some(editor) = self.active_editor(cx) {
                editor.update(cx, |e, cx| {
                    e.search_matches.clear();
                    e.find_scope = None;
                    cx.notify();
                });
            }
            self.focus_active(window, cx);
            cx.notify();
            return;
        }
        if let Some(zen) = self.zen.take() {
            self.leave_zen(zen, window);
            cx.notify();
            return;
        }
        cx.propagate();
    }

    /// Recomputes matches. With `jump`, selects the first match after the cursor
    /// (used while typing in the find box).
    fn update_matches(&mut self, jump: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            self.find.matches.clear();
            return;
        };
        let query = self.find.query.read(cx).text();
        let (matches, error) = {
            let editor = editor.read(cx);
            let scope: Option<Vec<Range<usize>>> = editor.find_scope.as_ref().map(|scope| {
                scope
                    .all()
                    .iter()
                    .map(Selection::range)
                    .filter(|r| !r.is_empty())
                    .collect()
            });
            find_matches(
                editor.rope(),
                &query,
                self.find.options,
                self.find.regex,
                scope.as_deref(),
            )
        };
        self.find.error = error.map(Into::into);
        let from = editor.read(cx).primary().range().start;
        editor.update(cx, |e, cx| {
            e.search_matches = matches.clone();
            cx.notify();
        });
        self.find.matches = matches;
        if jump {
            self.select_match_from(from, true, window, cx);
        }
        cx.notify();
    }

    /// Selects the first match starting at or after `from` (or the last one
    /// before it, going backwards), wrapping around.
    fn select_match_from(
        &mut self,
        from: usize,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let matches = &self.find.matches;
        if matches.is_empty() {
            return;
        }
        let i = matches.partition_point(|m| m.start < from);
        let index = if forward {
            if i == matches.len() { 0 } else { i }
        } else if i == 0 {
            matches.len() - 1
        } else {
            i - 1
        };
        let range = matches[index].clone();
        if let Some(editor) = self.active_editor(cx) {
            editor.update(cx, |e, cx| e.select_range(range, window, cx));
        }
        cx.notify();
    }

    /// Index of the match that is currently selected, if any.
    fn current_match(&self, cx: &App) -> Option<usize> {
        let sel = self.active_editor(cx)?.read(cx).primary().range();
        self.find
            .matches
            .binary_search_by_key(&sel.start, |m| m.start)
            .ok()
            .filter(|&i| self.find.matches[i] == sel)
    }

    /// Alt+Enter in the find bar: a cursor on every match, then back to the editor.
    fn select_all_matches(
        &mut self,
        _: &SelectAllMatches,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        if self.find.matches.is_empty() {
            return;
        }
        let primary = self.current_match(cx).unwrap_or(0);
        let matches = self.find.matches.clone();
        editor.update(cx, |e, cx| e.select_ranges(&matches, primary, window, cx));
        window.focus(&editor.read(cx).focus_handle.clone(), cx);
        cx.notify();
    }

    fn find_next(&mut self, _: &FindNext, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.visible {
            return self.find(&Find, window, cx);
        }
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let sel = editor.read(cx).primary().range();
        // Step past the current match so repeated presses advance.
        let from = if self.current_match(cx).is_some() {
            sel.start + 1
        } else {
            sel.start
        };
        self.select_match_from(from, true, window, cx);
    }

    fn find_previous(&mut self, _: &FindPrevious, window: &mut Window, cx: &mut Context<Self>) {
        if !self.find.visible {
            return self.find(&Find, window, cx);
        }
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let from = editor.read(cx).primary().range().start;
        self.select_match_from(from, false, window, cx);
    }

    /// Unfolds the replacement if it is hidden, and says whether it was: nothing is
    /// replaced with a text that cannot be seen.
    fn show_replacement(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let hidden = !(self.find.visible && self.find.replacing);
        if hidden {
            self.find_replace(&FindReplace, window, cx);
        }
        hidden
    }

    fn replace_next(&mut self, _: &ReplaceNext, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_replacement(window, cx) {
            return;
        }
        let (Some(index), Some(editor)) = (self.current_match(cx), self.active_editor(cx)) else {
            return self.find_next(&FindNext, window, cx);
        };
        let range = self.find.matches[index].clone();
        let replacement = self.find.replacement.read(cx).text();
        let after = if self.find.regex {
            let edits = self.regex_replacements(std::slice::from_ref(&range), &replacement, cx);
            let after = edits
                .first()
                .map_or(range.end, |(r, with)| r.start + with.chars().count());
            apply_char_edits(&editor, &edits, window, cx);
            after
        } else {
            editor.update(cx, |e, cx| {
                e.replace_ranges(std::slice::from_ref(&range), &replacement, window, cx)
            });
            range.start + replacement.chars().count()
        };
        // Editor events arrive later, so refresh the matches now, then go to the next one.
        self.update_matches(false, window, cx);
        self.select_match_from(after, true, window, cx);
    }

    fn replace_all(&mut self, _: &ReplaceAll, window: &mut Window, cx: &mut Context<Self>) {
        if self.show_replacement(window, cx) {
            return;
        }
        let matches = self.find.matches.clone();
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        if matches.is_empty() {
            return;
        }
        let replacement = self.find.replacement.read(cx).text();
        let count = if self.find.regex {
            let edits = self.regex_replacements(&matches, &replacement, cx);
            apply_char_edits(&editor, &edits, window, cx);
            edits.len()
        } else {
            editor.update(cx, |e, cx| {
                e.replace_ranges(&matches, &replacement, window, cx)
            });
            matches.len()
        };
        self.update_matches(false, window, cx);
        self.show_message(format!("Replaced {count} occurrences"), cx);
    }

    /// What each regex match becomes, with `$1`-style groups expanded.
    fn regex_replacements(
        &self,
        ranges: &[Range<usize>],
        replacement: &str,
        cx: &App,
    ) -> Vec<(Range<usize>, String)> {
        let Some(editor) = self.active_editor(cx) else {
            return Vec::new();
        };
        let query = self.find.query.read(cx).text();
        match search::Matcher::new(&query, regex_options(self.find.options)) {
            Ok(matcher) => {
                search::replacements_in_rope(editor.read(cx).rope(), &matcher, ranges, replacement)
            }
            Err(_) => Vec::new(),
        }
    }

    fn toggle_regex(&mut self, _: &ToggleRegex, window: &mut Window, cx: &mut Context<Self>) {
        self.find.regex = !self.find.regex;
        self.update_matches(false, window, cx);
    }

    /// Searches only the selected text (or the cursors' lines), or everything again.
    fn toggle_find_in_selection(
        &mut self,
        _: &ToggleFindInSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        editor.update(cx, |e, cx| {
            e.find_scope = match e.find_scope {
                Some(_) => None,
                None => Some(e.selection_scope()),
            };
            cx.notify();
        });
        self.update_matches(false, window, cx);
    }

    fn toggle_case_sensitive(
        &mut self,
        _: &ToggleCaseSensitive,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.find.options.case_sensitive = !self.find.options.case_sensitive;
        self.update_matches(false, window, cx);
    }

    fn toggle_whole_word(
        &mut self,
        _: &ToggleWholeWord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.find.options.whole_word = !self.find.options.whole_word;
        self.update_matches(false, window, cx);
    }

    // ---------------------------------------------------------------- window

    fn close_window(&mut self, _: &CloseWindow, window: &mut Window, cx: &mut Context<Self>) {
        if self.should_close(cx) {
            window.remove_window();
        }
    }

    // ---------------------------------------------------------------- rendering

    fn render_sidebar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let header = ui::view_title(self.sidebar_view.title()).children(self.sidebar_actions());

        let coming = |text: &'static str| {
            div()
                .p_4()
                .text_color(theme::muted_foreground())
                .child(text)
                .into_any_element()
        };
        let body = match self.sidebar_view {
            SidebarView::Explorer => self.render_explorer(cx).into_any_element(),
            SidebarView::Search => match &self.search {
                Some((view, _)) => view.clone().into_any_element(),
                None => coming("Press Ctrl+Shift+F to search the folder."),
            },
            SidebarView::SourceControl => self.source_control.clone().into_any_element(),
            SidebarView::Debug => match &self.debug_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => coming("Press F5 to start debugging."),
            },
            SidebarView::Extensions => match &self.extensions_view {
                Some((view, _)) => view.clone().into_any_element(),
                None => coming("Extensions can't be shown."),
            },
            SidebarView::ExtensionViews => match self.extension_views.0.read(cx).is_empty() {
                false => self.extension_views.0.clone().into_any_element(),
                true => coming("No extension that may run has views."),
            },
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .border_r_1()
            .border_color(theme::border())
            .bg(theme::panel_background())
            .child(header)
            .child(div().flex_1().min_h_0().child(body))
    }

    /// What stands at the right of the sidebar's title.
    fn sidebar_actions(&self) -> Option<impl IntoElement + use<>> {
        let (view, _) = self.extensions_view.as_ref()?;
        if self.sidebar_view != SidebarView::Extensions {
            return None;
        }
        let view = view.clone();
        let button = ui::icon_button("extensions-more", ui::Icon::Ellipsis, "More Actions…")
            .on_click(move |event: &ClickEvent, _, cx| {
                view.update(cx, |view, cx| view.open_main_menu(event.position(), cx))
            });
        Some(button)
    }

    fn render_explorer(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().map(|d| match &self.file_tree {
            Some(tree) => d
                .flex()
                .flex_col()
                .child(div().flex_1().min_h_0().child(tree.clone()))
                .child(
                    div()
                        .flex_none()
                        .map(|d| match outline::is_open() {
                            true => d.h(gpui::relative(0.4)),
                            false => d.h(scaled(24.)),
                        })
                        .child(self.outline.view.clone()),
                ),
            None => {
                d.child(
                    div()
                        .p_4()
                        .flex()
                        .flex_col()
                        .gap_3()
                        .text_color(theme::muted_foreground())
                        .child("No folder open.")
                        .child(ui::button("open-folder", "Open Folder", true).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.open_folder(&OpenFolder, window, cx)
                            }),
                        )),
                )
            }
        })
    }

    fn render_status_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (problems, server) = self.language_status(cx);
        let tab = self.active_tab();
        let editor = match &tab.kind {
            TabKind::Diff(d, _) => Some(d.read(cx).active_editor().clone()),
            _ => tab.editor().cloned(),
        };
        let (left, right) = match &editor {
            Some(editor_entity) => {
                let editor = editor_entity.read(cx);
                let left = editor
                    .message
                    .clone()
                    .or_else(|| self.message.clone())
                    .unwrap_or_else(|| {
                        // The breadcrumbs show where the file is.
                        let path = editor.doc(cx).path.as_ref();
                        path.filter(|_| !breadcrumbs::enabled())
                            .map(|p| p.display().to_string())
                            .unwrap_or_default()
                            .into()
                    });
                let right = Some((
                    self.blame_status(editor_entity, cx),
                    editor.position_text(),
                    file_style::label(editor.indent(cx)),
                    editor.language_name(cx),
                    if editor.doc(cx).crlf { "CRLF" } else { "LF" },
                    editor.doc(cx).encoding_label(),
                ));
                (left, right)
            }
            None => (self.message.clone().unwrap_or_default(), None),
        };
        div()
            .flex()
            .flex_none()
            .flex_row()
            .justify_between()
            .items_center()
            .gap_4()
            .px_3()
            .h(scaled(22.))
            .border_t_1()
            .border_color(theme::border())
            .text_size(scaled(12.))
            .map(|d| {
                // As in VS Code: the status bar turns orange while a program is debugged.
                if self.debugging_state(cx).is_some() {
                    d.bg(theme::status_bar_debugging_background())
                        .text_color(theme::status_bar_debugging_foreground())
                } else {
                    d.bg(theme::status_bar_background())
                        .text_color(theme::status_bar_foreground())
                }
            })
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_3()
                    .children(self.scm_status(cx))
                    .children(self.clone_status(cx))
                    .children(problems)
                    .children(self.extension_status_items(cx))
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(left),
                    ),
            )
            .when_some(
                right,
                |d, (blame, position, indent, language, eol, encoding)| {
                    d.child(
                        div()
                            .flex_none()
                            .flex()
                            .gap_4()
                            .children(blame.map(|text| {
                                div()
                                    .id("status-blame")
                                    .px_1()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|d| d.bg(theme::status_bar_hover()))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.open_blame_commit(window, cx)
                                    }))
                                    .child(text)
                            }))
                            .children(self.plugin_status_items(cx))
                            .children(server)
                            .child(position)
                            .child(
                                div()
                                    .id("status-indentation")
                                    .px_1()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|d| d.bg(theme::status_bar_hover()))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.indentation_menu(window, cx)
                                    }))
                                    .child(indent),
                            )
                            .child(
                                div()
                                    .id("status-language")
                                    .px_1()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|d| d.bg(theme::status_bar_hover()))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.open_quick_input(Mode::Languages, window, cx)
                                    }))
                                    .child(language),
                            )
                            .child(
                                div()
                                    .id("status-line-endings")
                                    .px_1()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|d| d.bg(theme::status_bar_hover()))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.line_endings_menu(window, cx)
                                    }))
                                    .child(eol),
                            )
                            .child(
                                div()
                                    .id("status-encoding")
                                    .px_1()
                                    .rounded_sm()
                                    .cursor_pointer()
                                    .hover(|d| d.bg(theme::status_bar_hover()))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.encoding_menu(window, cx)
                                    }))
                                    .child(encoding),
                            ),
                    )
                },
            )
    }
}

impl Render for Workspace {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_blame(cx);
        self.sync_plugin_status(cx);
        self.sync_extension_hosts(cx);
        self.sync_extension_views(cx);
        self.sync_plugin_views(cx);
        self.sync_breadcrumbs(cx);
        self.settle_web_pages(window, cx);
        let tree_menu = (self.file_tree.as_ref()).is_some_and(|tree| tree.read(cx).menu_is_open());
        let extensions_menu =
            (self.extensions_view.as_ref()).is_some_and(|(view, _)| view.read(cx).menu_is_open());
        ui::set_menu_open(
            self.popup.is_some()
                || self.open_menu.is_some()
                || tree_menu
                || extensions_menu
                || self.questions.read(cx).is_open(),
        );
        let folder = self
            .file_tree
            .as_ref()
            .map(|t| format!(" - {}", t.read(cx).root_name()))
            .unwrap_or_default();
        let tab = self.active_tab();
        let title = format!(
            "{}{}{folder} - Knurl",
            if tab.dirty(cx) { "● " } else { "" },
            tab.title(cx)
        );
        if title != self.last_title {
            window.set_window_title(&title);
            self.last_title = title;
        }
        let zen = self.zen.is_some();

        let debugging = self.debugging_state(cx);
        let content = div()
            .key_context(self.key_context(debugging, cx))
            .track_focus(&self.focus_handle)
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
            .on_action(cx.listener(Self::run_plugin_action))
            .on_action(cx.listener(Self::run_extension_action))
            .on_action(cx.listener(Self::new_file))
            .on_action(cx.listener(Self::open_file))
            .on_action(cx.listener(Self::open_folder))
            .on_action(cx.listener(Self::close_folder))
            .on_action(cx.listener(Self::save_all))
            .on_action(cx.listener(Self::toggle_auto_save))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path(false, cx)))
            .on_action(cx.listener(|this, _: &CopyRelativePath, _, cx| this.copy_path(true, cx)))
            .on_action(cx.listener(Self::reveal_in_os))
            .on_action(cx.listener(Self::close_tab))
            .on_action(cx.listener(Self::close_all_tabs))
            .on_action(cx.listener(Self::close_editors_in_group))
            .on_action(cx.listener(Self::close_saved_tabs))
            .on_action(cx.listener(Self::close_other_tabs))
            .on_action(cx.listener(Self::reopen_closed_tab))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::previous_tab))
            .on_action(cx.listener(Self::recent_tab_next))
            .on_action(cx.listener(Self::recent_tab_previous))
            .on_action(cx.listener(|this, _: &MoveTabLeft, _, cx| this.move_tab(false, cx)))
            .on_action(cx.listener(|this, _: &MoveTabRight, _, cx| this.move_tab(true, cx)))
            .on_action(cx.listener(Self::open_tab_at))
            .on_action(cx.listener(Self::open_last_tab))
            .on_action(cx.listener(Self::focus_editor))
            .on_action(cx.listener(Self::go_to_definition))
            .on_action(cx.listener(Self::go_to_implementation))
            .on_action(cx.listener(Self::go_to_type_definition))
            .on_action(cx.listener(|this, _: &GoToSymbolInEditor, w, cx| {
                this.open_quick_input(Mode::Symbols, w, cx)
            }))
            .on_action(cx.listener(|this, _: &GoToSymbolInWorkspace, w, cx| {
                this.open_quick_input(Mode::WorkspaceSymbols, w, cx)
            }))
            .on_action(cx.listener(Self::go_to_references))
            .on_action(cx.listener(Self::edit_with_ai))
            .on_action(cx.listener(Self::peek_definition))
            .on_action(cx.listener(Self::peek_implementation))
            .on_action(cx.listener(Self::peek_type_definition))
            .on_action(cx.listener(Self::peek_references))
            .on_action(cx.listener(Self::rename_symbol))
            .on_action(cx.listener(Self::format_document))
            .on_action(cx.listener(Self::run_code))
            .on_action(
                cx.listener(|this, action: &StopCodeRun, _, cx| this.stop_code_run(action, cx)),
            )
            .on_action(cx.listener(Self::format_selection))
            .on_action(cx.listener(Self::quick_fix))
            .on_action(cx.listener(Self::restart_language_server))
            .on_action(cx.listener(Self::manage_trust))
            .on_action(cx.listener(Self::reopen_with))
            .on_action(cx.listener(|this, _: &CommandPalette, w, cx| {
                this.open_quick_input(Mode::Commands, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &QuickOpen, w, cx| this.open_quick_input(Mode::Files, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &GoToLine, w, cx| this.open_quick_input(Mode::Line, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &OpenRecent, w, cx| {
                    this.open_quick_input(Mode::Recent, w, cx)
                }),
            )
            .on_action(cx.listener(|this, _: &ShowWelcome, w, cx| this.show_welcome(w, cx)))
            .on_action(cx.listener(|this, _: &ShowAllEditors, w, cx| {
                this.open_quick_input(Mode::Editors, w, cx)
            }))
            .on_action(cx.listener(|this, _: &SelectTheme, w, cx| {
                this.open_quick_input(Mode::Themes, w, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleWordWrap, _, cx| this.toggle_word_wrap(cx)))
            .on_action(
                cx.listener(|this, _: &ToggleStickyScroll, _, cx| this.toggle_sticky_scroll(cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleMinimap, _, cx| this.toggle_minimap(cx)))
            .on_action(
                cx.listener(|this, _: &ToggleRenderWhitespace, _, cx| this.toggle_whitespace(cx)),
            )
            .on_action(cx.listener(|this, _: &ToggleProblemsAfterLines, _, cx| {
                this.toggle_problems_after_lines(cx)
            }))
            .on_action(
                cx.listener(|this, _: &ToggleTagRenaming, _, cx| this.toggle_tag_renaming(cx)),
            )
            .on_action(
                cx.listener(|this, _: &ChangeIndentation, w, cx| this.indentation_menu(w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &OpenSettingsFile, w, cx| this.open_settings_file(w, cx)),
            )
            .on_action(cx.listener(|this, _: &ShowOutline, w, cx| this.show_outline(w, cx)))
            .on_action(cx.listener(|this, _: &ChangeEncoding, w, cx| this.encoding_menu(w, cx)))
            .on_action(
                cx.listener(|this, _: &ChangeLineEndings, w, cx| this.line_endings_menu(w, cx)),
            )
            .on_action(cx.listener(|this, _: &ChangeLanguageMode, w, cx| {
                if this.active_editor(cx).is_some() {
                    this.open_quick_input(Mode::Languages, w, cx)
                }
            }))
            .on_action(cx.listener(Self::navigate_back))
            .on_action(cx.listener(Self::navigate_forward))
            .on_action(cx.listener(Self::toggle_sidebar))
            .on_action(cx.listener(|this, _: &ToggleAiPanel, window, cx| {
                this.toggle_ai_panel_visibility(window, cx)
            }))
            .on_action(cx.listener(Self::new_agent_chat))
            .on_action(cx.listener(Self::new_agent_chat_in_copy))
            .on_action(cx.listener(Self::share_agent_task))
            .on_action(cx.listener(Self::set_up_command_sandbox))
            .on_action(cx.listener(Self::remove_command_sandbox))
            .on_action(cx.listener(Self::let_commands_read_folders))
            .on_action(cx.listener(Self::close_folders_to_commands))
            .on_action(cx.listener(Self::command_sandbox_status))
            .on_action(cx.listener(Self::attach_file_to_agent))
            .on_action(cx.listener(Self::attach_selection_to_agent))
            .on_action(cx.listener(|this, _: &ShowExplorer, w, cx| {
                this.show_view(SidebarView::Explorer, w, cx)
            }))
            .on_action(cx.listener(|this, _: &explorer::NewFile, w, cx| {
                this.with_explorer(w, cx, |t, w, cx| t.start_new(None, false, w, cx))
            }))
            .on_action(cx.listener(|this, _: &explorer::NewFolder, w, cx| {
                this.with_explorer(w, cx, |t, w, cx| t.start_new(None, true, w, cx))
            }))
            .on_action(cx.listener(|this, _: &explorer::Refresh, w, cx| {
                this.with_explorer(w, cx, |t, _, cx| t.refresh_all(cx))
            }))
            .on_action(cx.listener(|this, _: &explorer::CollapseAll, w, cx| {
                this.with_explorer(w, cx, |t, _, cx| t.collapse_all(cx))
            }))
            .on_action(
                cx.listener(|this, _: &ShowSearch, w, cx| {
                    this.show_view(SidebarView::Search, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &ReplaceInFiles, w, cx| this.focus_search(true, w, cx)),
            )
            .on_action(cx.listener(|this, _: &NextSearchResult, _, cx| {
                this.with_search(cx, |v, cx| v.step(true, cx))
            }))
            .on_action(cx.listener(|this, _: &PreviousSearchResult, _, cx| {
                this.with_search(cx, |v, cx| v.step(false, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleSearchCaseSensitive, _, cx| {
                this.with_search(cx, |v, cx| v.toggle_option(|o| &mut o.case_sensitive, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleSearchWholeWord, _, cx| {
                this.with_search(cx, |v, cx| v.toggle_option(|o| &mut o.whole_word, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleSearchRegex, _, cx| {
                this.with_search(cx, |v, cx| v.toggle_option(|o| &mut o.regex, cx))
            }))
            .on_action(cx.listener(|this, _: &ToggleSearchDetails, _, cx| {
                this.with_search(cx, |v, cx| v.toggle_details(cx))
            }))
            .on_action(cx.listener(Self::select_all_matches))
            .on_action(cx.listener(|this, _: &ClearSearchResults, w, cx| {
                if let Some((view, _)) = &this.search {
                    view.update(cx, |v, cx| v.clear(w, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ReplaceAllInFiles, w, cx| {
                if let Some((view, _)) = &this.search {
                    view.update(cx, |v, cx| v.replace_all(None, w, cx));
                }
            }))
            .on_action(
                cx.listener(|this, _: &ShowSourceControl, w, cx| this.focus_source_control(w, cx)),
            )
            .on_action(cx.listener(|this, a: &git_cmd::Commit, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::StageFile, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::StageAll, w, cx| this.git_action(a, w, cx)))
            .on_action(
                cx.listener(|this, a: &git_cmd::UnstageFile, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::UnstageAll, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::DiscardFile, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(cx.listener(|this, a: &git_cmd::Refresh, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::Checkout, w, cx| this.git_action(a, w, cx)))
            .on_action(
                cx.listener(|this, a: &git_cmd::CreateBranch, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(cx.listener(|this, a: &git_cmd::Pull, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::Push, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::Fetch, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::Sync, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, _: &git_cmd::Clone, w, cx| this.ask_clone(w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::Init, w, cx| this.git_action(a, w, cx)))
            .on_action(
                cx.listener(|this, a: &git_cmd::OpenChange, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(cx.listener(|this, a: &git_cmd::OpenFile, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::Stash, w, cx| this.git_action(a, w, cx)))
            .on_action(
                cx.listener(|this, a: &git_cmd::StashIncludeUntracked, w, cx| {
                    this.git_action(a, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::StashApplyLatest, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::StashPopLatest, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::StashApply, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(cx.listener(|this, a: &git_cmd::StashPop, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::StashDrop, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::Merge, w, cx| this.git_action(a, w, cx)))
            .on_action(
                cx.listener(|this, a: &git_cmd::AbortMerge, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::DeleteBranch, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::UndoCommit, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::ToggleBlameEditorDecoration, w, cx| {
                    this.git_action(a, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::ToggleBlameStatusBarItem, w, cx| {
                    this.git_action(a, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::ViewFileHistory, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(cx.listener(|this, _: &git_cmd::ShowGraph, w, cx| this.show_graph(w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::Rebase, w, cx| this.git_action(a, w, cx)))
            .on_action(
                cx.listener(|this, a: &git_cmd::ContinueRebase, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &git_cmd::AbortRebase, w, cx| this.git_action(a, w, cx)),
            )
            .on_action(cx.listener(|this, a: &git_cmd::AbortPick, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::CreateTag, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::DeleteTag, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, a: &git_cmd::PushTag, w, cx| this.git_action(a, w, cx)))
            .on_action(cx.listener(|this, _: &git_cmd::OpenBlameCommit, w, cx| {
                this.open_blame_commit(w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &ShowDebug, w, cx| this.show_view(SidebarView::Debug, w, cx)),
            )
            .on_action(cx.listener(Self::open_snippets))
            .on_action(cx.listener(|this, _: &ShowExtensions, w, cx| {
                this.show_view(SidebarView::Extensions, w, cx)
            }))
            .on_action(cx.listener(|this, _: &crate::MarkdownPreview, w, cx| {
                this.markdown_preview(false, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &crate::MarkdownPreviewToSide, w, cx| {
                    this.markdown_preview(true, w, cx)
                }),
            )
            .on_action(cx.listener(Self::toggle_full_screen))
            .on_action(cx.listener(Self::toggle_zen_mode))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            .on_action(cx.listener(Self::open_settings))
            .on_action(cx.listener(Self::open_keyboard_shortcuts))
            .on_action(cx.listener(Self::open_keybindings_file))
            .on_action(cx.listener(Self::open_default_keybindings))
            .on_action(cx.listener(Self::find))
            .on_action(cx.listener(Self::find_replace))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_previous))
            .on_action(cx.listener(Self::replace_next))
            .on_action(cx.listener(Self::replace_all))
            .on_action(cx.listener(Self::close_find))
            .on_action(cx.listener(Self::toggle_case_sensitive))
            .on_action(cx.listener(Self::toggle_whole_word))
            .on_action(cx.listener(Self::toggle_regex))
            .on_action(cx.listener(Self::toggle_find_in_selection))
            .map(|d| self.register_panel_actions(d, cx))
            .map(|d| self.register_group_actions(d, cx))
            .map(|d| Self::register_debug_actions(d, cx))
            .map(|d| Self::register_task_actions(d, cx))
            .map(|d| Self::register_window_actions(d, cx))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::background())
            .text_color(theme::foreground())
            .font_family(theme::UI_FONT_FAMILY)
            .text_size(scaled(theme::UI_FONT_SIZE))
            .when(!zen, |d| d.child(self.render_title_bar(window, cx)))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .when(!zen, |d| {
                        d.child(activity_bar::render(
                            self.sidebar_view,
                            self.sidebar_visible,
                            self.source_control.read(cx).change_count(),
                            !self.extension_views.0.read(cx).is_empty(),
                            cx,
                        ))
                    })
                    .on_drag_move(cx.listener(Self::drag_edge))
                    .when(self.sidebar_visible, |d| {
                        let side_bar = self.render_sidebar(cx).into_any_element();
                        d.child(self.sized(sizes::Edge::SideBar, side_bar, cx))
                    })
                    .child(
                        div().flex_1().min_w_0().h_full().flex().flex_col().child(
                            self.render_editor_and_panel(
                                div()
                                    .flex_1()
                                    .min_h_0()
                                    .flex()
                                    .relative()
                                    .child(self.render_editor_groups(zen, cx))
                                    // The Run and Debug view has these buttons too: float
                                    // them over the editor only while it is not shown.
                                    .when_some(
                                        debugging.filter(|_| {
                                            !(self.sidebar_visible
                                                && self.sidebar_view == SidebarView::Debug)
                                        }),
                                        |d, state| {
                                            d.child(
                                                div()
                                                    .absolute()
                                                    .top(scaled(4.))
                                                    .left_0()
                                                    .right_0()
                                                    .flex()
                                                    .justify_center()
                                                    .child(ui::over_pages(
                                                        div()
                                                            .p(scaled(2.))
                                                            .rounded_md()
                                                            .border_1()
                                                            .border_color(theme::border())
                                                            .bg(theme::menu_background())
                                                            .shadow_md()
                                                            .child(
                                                                crate::debug_view::debug_toolbar(
                                                                    state, cx,
                                                                ),
                                                            ),
                                                    )),
                                            )
                                        },
                                    )
                                    .into_any_element(),
                                cx,
                            ),
                        ),
                    )
                    .when(self.ai_panel_visible, |d| {
                        d.child(self.sized(
                            sizes::Edge::Agent,
                            self.agent_panel.clone().into_any_element(),
                            cx,
                        ))
                    }),
            )
            .when(!zen, |d| d.child(self.render_status_bar(cx)))
            // The quick input floats over everything else, centered near the top.
            .when_some(self.quick_input.as_ref(), |d, q| {
                d.child(
                    div()
                        .absolute()
                        .top(scaled(if zen { 8. } else { 38. }))
                        .left_0()
                        .right_0()
                        .flex()
                        .justify_center()
                        .child(ui::over_pages(q.view.clone())),
                )
            })
            .children(self.render_popup(cx));
        // Beside the content, not in it: while a question is open, shortcuts find none of
        // the actions above.
        div()
            .relative()
            .size_full()
            .on_action(cx.listener(Self::close_window))
            .child(content)
            .child(self.questions.clone())
            .when(self.questions.read(cx).is_open() && !zen, |d| {
                d.child(self.render_question_bar(window))
            })
    }
}

fn clamp_zoom(level: f32) -> f32 {
    if level.is_finite() {
        level.clamp(settings::MIN_ZOOM_LEVEL, settings::MAX_ZOOM_LEVEL)
    } else {
        0.
    }
}

fn file_name(path: &Path) -> String {
    (path.file_name().unwrap_or(path.as_os_str()))
        .to_string_lossy()
        .into_owned()
}

fn modified_time(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

/// Search options for a regular-expression find with the find bar's toggles.
fn regex_options(options: FindOptions) -> search::Options {
    search::Options {
        case_sensitive: options.case_sensitive,
        whole_word: options.whole_word,
        regex: true,
    }
}

/// The find bar's matches in `rope` (only inside `scope`, if given), and why there are
/// none when the query cannot be used.
fn find_matches(
    rope: &Rope,
    query: &str,
    options: FindOptions,
    regex: bool,
    scope: Option<&[Range<usize>]>,
) -> (Vec<Range<usize>>, Option<String>) {
    if query.is_empty() {
        return (Vec::new(), None);
    }
    if regex {
        return match search::Matcher::new(query, regex_options(options)) {
            Ok(matcher) => (
                search::find_in_rope(rope, &matcher, scope, MAX_MATCHES),
                None,
            ),
            Err(err) => (Vec::new(), Some(err)),
        };
    }
    let matches = match scope {
        Some(scope) => find_all_in(rope, query, options, scope),
        None => find_all(rope, query, options),
    };
    (matches, None)
}

/// Applies replacements given as char ranges of the editor's text, as one undo step.
fn apply_char_edits(
    editor: &Entity<Editor>,
    edits: &[(Range<usize>, String)],
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if edits.is_empty() {
        return;
    }
    editor.update(cx, |e, cx| {
        let rope = e.rope();
        let bytes: Vec<(Range<usize>, String)> = edits
            .iter()
            .map(|(r, with)| {
                (
                    rope.char_to_byte(r.start)..rope.char_to_byte(r.end),
                    with.clone(),
                )
            })
            .collect();
        e.apply_byte_edits(&bytes, window, cx);
    });
}
