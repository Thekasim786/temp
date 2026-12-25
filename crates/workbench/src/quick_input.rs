//! The quick input: one box at the top of the window for Go to File (Ctrl+P), the command
//! palette (`>`), Go to Line (`:`), Go to Symbol in the file (`@`) and in the workspace
//! (`#`), Show All Editors and the theme picker, and for lists and questions from other
//! features (references, code actions, a new name).
//!
//! Typing a prefix switches between files, commands and lines, as in VS Code. The file
//! search runs on a background thread and keeps only the best rows, so it stays instant
//! on large folders; rows are virtualized.

use std::collections::BTreeSet;
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    HighlightStyle, ScrollStrategy, SharedString, StyledText, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::actions::picker::{Cancel, Confirm, PageDown, PageUp, SelectNext, SelectPrevious, Tick};
use crate::file_index::FileIndex;
use crate::fuzzy::{self, Query, Ranked, TopK};
use crate::language_servers::Target;
use crate::plugins::PluginCommand;
use crate::workspace::extension_host::ExtensionCommand;
use editor::{Editor, EditorEvent};
use keymap::COMMANDS;
use ui::Row as _;
use ui::theme;

/// Rows kept per query. More would not be read; fewer keeps every keystroke cheap.
const MAX_ROWS: usize = 200;
/// Rows visible before the list scrolls.
const VISIBLE_ROWS: f32 = 12.;
const PAGE: usize = 10;
/// Typing pauses this long before the workspace's symbols are searched.
const SYMBOL_DEBOUNCE: Duration = Duration::from_millis(150);

/// Looks symbols up for a query (the file's symbols ignore it): `None` when nothing
/// can, else the rows to rank.
pub type SymbolSource = Rc<dyn Fn(&str, &mut App) -> Option<Task<Result<Vec<ListItem>, String>>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Files,
    Commands,
    Line,
    Editors,
    Themes,
    /// Recently opened folders and files (Open Recent).
    Recent,
    /// The active editor's language (Change Language Mode).
    Languages,
    /// A list given by the caller ([`Sources::items`]), such as references.
    Items,
    /// A line of text to type, such as a new name ([`Sources::prompt`]).
    Text,
    /// The active file's symbols (`@`).
    Symbols,
    /// Symbols anywhere in the workspace (`#`).
    WorkspaceSymbols,
}

impl Mode {
    /// The text that switches to this mode, for modes reached by typing a prefix.
    fn prefix(self) -> &'static str {
        match self {
            Mode::Commands => ">",
            Mode::Line => ":",
            Mode::Symbols => "@",
            Mode::WorkspaceSymbols => "#",
            _ => "",
        }
    }
}

/// What the user picked (or is previewing).
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    File {
        path: PathBuf,
        line: Option<(usize, Option<usize>)>,
    },
    /// Index into `keymap::COMMANDS`.
    Command(usize),
    Plugin(PluginCommand),
    Extension(ExtensionCommand),
    Line(usize, Option<usize>),
    /// A folder to open as the workspace root.
    Folder(PathBuf),
    /// Index into the workspace's tabs.
    Tab(usize),
    /// A theme by name.
    Theme(SharedString),
    /// A language by name ("Plain Text" for none), or `None` to go back to the one the
    /// file name implies.
    Language(Option<&'static str>),
    /// Index into [`Sources::items`] (items whose pick is this).
    Item(usize),
    /// The ones ticked, where there can be several ([`Sources::ticked`]).
    Items(Vec<usize>),
    /// What was typed in [`Mode::Text`].
    Text(String),
    /// A place a language server gave (converted once its file is open).
    Target(Target),
}

pub enum QuickInputEvent {
    /// The highlighted row changed in a mode that previews (lines, themes).
    Preview(Pick),
    Confirmed(Pick),
    Cancelled,
    /// The text switched the box to Go to File (for example, by deleting the ">" of
    /// the command palette), so the file list is needed.
    WantsFiles,
}

/// An open tab, as listed by Show All Editors.
#[derive(Clone)]
pub struct TabItem {
    pub label: SharedString,
    pub detail: SharedString,
}

/// One entry of a caller's list ([`Mode::Items`]).
#[derive(Clone)]
pub struct ListItem {
    pub label: SharedString,
    pub detail: SharedString,
    /// Shown on the right (a kind, a count).
    pub tag: Option<SharedString>,
    pub pick: Pick,
}

/// What the quick input needs from the workspace when it opens.
pub struct Sources {
    pub files: Arc<FileIndex>,
    /// Files of open tabs, most recently used first: shown before typing in Go to File.
    pub recent: Vec<PathBuf>,
    pub tabs: Vec<TabItem>,
    /// Recently opened folders and files, most recent first (Open Recent).
    pub recent_folders: Vec<PathBuf>,
    pub recent_files: Vec<PathBuf>,
    /// Lines in the active editor and the 1-based cursor line, for Go to Line.
    pub line_count: usize,
    pub current_line: usize,
    /// The active editor's language name, for Change Language Mode.
    pub language: &'static str,
    /// The list for [`Mode::Items`].
    pub items: Vec<ListItem>,
    /// Several can be chosen from the list; these are from the start.
    pub ticked: Option<BTreeSet<usize>>,
    /// Commands of plugins and extensions for the command palette: the name, and in
    /// `detail` the name with the plugin's before it.
    pub plugin_commands: Vec<ListItem>,
    /// What [`Mode::Items`] lists or [`Mode::Text`] asks, shown above the rows.
    pub prompt: Option<SharedString>,
    /// [`Mode::Text`]: the text to start from (selected), the verb of its row ("Rename
    /// to"), and what Enter does with nothing typed, if that means something.
    pub initial: String,
    pub confirm: SharedString,
    pub confirm_empty: Option<SharedString>,
    /// [`Mode::Text`]: what is typed is a secret, shown as dots.
    pub masked: bool,
    /// The active file's symbols and the workspace's, when a language server can list
    /// them.
    pub document_symbols: Option<SymbolSource>,
    pub workspace_symbols: Option<SymbolSource>,
}

struct Row {
    label: SharedString,
    label_hits: Vec<usize>,
    detail: SharedString,
    detail_hits: Vec<usize>,
    keys: Option<SharedString>,
    pick: Option<Pick>,
}

/// One entry of the command list, built once per opening.
struct CommandItem {
    pick: Pick,
    /// Its title without the category.
    name: SharedString,
    title: SharedString,
    keys: Option<SharedString>,
}

pub struct QuickInput {
    input: Entity<Editor>,
    mode: Mode,
    /// Editors and Themes do not switch modes on a prefix.
    fixed: bool,
    sources: Sources,
    commands: Vec<CommandItem>,
    /// Shown when the file index is being rebuilt or was cut short.
    files_note: Option<SharedString>,
    rows: Vec<Row>,
    /// Matches in total (rows are capped at [`MAX_ROWS`]).
    total: usize,
    selected: usize,
    scroll: UniformListScrollHandle,
    /// Incremented per query; background results for older queries are dropped.
    generation: u64,
    _search: Option<Task<()>>,
    /// The active file's symbols, fetched once when `@` is first typed.
    document_symbols: Option<Result<Vec<ListItem>, SharedString>>,
    symbols_task: Option<Task<()>>,
    /// The last workspace symbol answer and the query it was for.
    workspace_symbols: Option<(String, Vec<ListItem>)>,
    /// Shown above the rows in the symbol modes (loading, errors, what to type).
    symbols_note: Option<SharedString>,
    _subscription: Subscription,
}

impl EventEmitter<QuickInputEvent> for QuickInput {}

impl Focusable for QuickInput {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle.clone()
    }
}

impl QuickInput {
    pub fn new(mode: Mode, sources: Sources, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let input = if sources.masked {
            cx.new(Editor::masked_line)
        } else {
            cx.new(Editor::single_line)
        };
        let subscription = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if *event == EditorEvent::Edited {
                this.on_input_changed(window, cx);
            }
        });
        let fixed = matches!(
            mode,
            Mode::Editors
                | Mode::Themes
                | Mode::Recent
                | Mode::Languages
                | Mode::Items
                | Mode::Text
        );
        let mut this = Self {
            input,
            mode,
            fixed,
            sources,
            commands: Vec::new(),
            files_note: None,
            rows: Vec::new(),
            total: 0,
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            generation: 0,
            _search: None,
            document_symbols: None,
            symbols_task: None,
            workspace_symbols: None,
            symbols_note: None,
            _subscription: subscription,
        };
        if mode == Mode::Themes {
            let active = theme::active();
            this.selected = theme::all_themes()
                .iter()
                .position(|t| t.name == active.name)
                .unwrap_or(0);
        }
        if mode == Mode::Languages {
            // Auto Detect and Plain Text come first.
            this.selected = editor::all_languages()
                .position(|l| l.name == this.sources.language)
                .map_or(1, |i| i + 2);
        }
        if mode == Mode::Text && !this.sources.initial.is_empty() {
            let initial = this.sources.initial.clone();
            // Selected, so typing replaces it.
            this.input
                .update(cx, |input, cx| input.set_text(&initial, window, cx));
        }
        let prefix = mode.prefix();
        if !prefix.is_empty() {
            // Any initial text (">Git: " for Source Control's More Actions) follows.
            let text = format!("{prefix}{}", this.sources.initial);
            this.input.update(cx, |input, cx| {
                input.set_text(&text, window, cx);
                // Typing goes after it, not over it.
                let end = text.chars().count();
                input.select_range(end..end, window, cx);
            });
        }
        // Build the rows now rather than waiting for the input's edit event.
        this.refresh(window, cx);
        this
    }

    /// The file index finished rebuilding.
    pub fn set_files(
        &mut self,
        files: Arc<FileIndex>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sources.files = files;
        if self.mode == Mode::Files {
            self.refresh(window, cx);
        }
    }

    pub fn set_files_note(&mut self, note: Option<SharedString>, cx: &mut Context<Self>) {
        self.files_note = note;
        cx.notify();
    }

    fn on_input_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.fixed {
            let text = self.input.read(cx).text();
            let mode = if text.starts_with('>') {
                Mode::Commands
            } else if text.starts_with(':') {
                Mode::Line
            } else if text.starts_with('@') {
                Mode::Symbols
            } else if text.starts_with('#') {
                Mode::WorkspaceSymbols
            } else {
                Mode::Files
            };
            if mode != self.mode {
                self.mode = mode;
                self.selected = 0;
                if mode == Mode::Files {
                    cx.emit(QuickInputEvent::WantsFiles);
                }
            }
        }
        self.refresh(window, cx);
    }

    /// The query without the mode prefix.
    fn query(&self, cx: &App) -> String {
        let text = self.input.read(cx).text();
        let prefix = self.mode.prefix();
        text.strip_prefix(prefix)
            .unwrap_or(&text)
            .trim()
            .to_string()
    }

    /// Recomputes the rows for the current text.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.generation += 1;
        self._search = None;
        let query = self.query(cx);
        let typed = !query.is_empty();
        match self.mode {
            Mode::Files => self.search_files(query, cx),
            Mode::Commands => self.filter_commands(&query, cx),
            Mode::Line => self.show_line(&query, cx),
            Mode::Editors => self.filter_tabs(&query),
            Mode::Themes => self.filter_themes(&query),
            Mode::Recent => self.filter_recent(&query),
            Mode::Languages => self.filter_languages(&query),
            Mode::Items => self.filter_items(&query),
            Mode::Text => self.show_text(cx),
            Mode::Symbols => self.show_document_symbols(&query, window, cx),
            Mode::WorkspaceSymbols => self.search_workspace_symbols(query, cx),
        }
        if !matches!(self.mode, Mode::Themes | Mode::Languages) || typed {
            self.selected = 0;
        }
        self.selected = self.selected.min(self.rows.len().saturating_sub(1));
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Top);
        self.preview(window, cx);
        cx.notify();
    }

    fn search_files(&mut self, query: String, cx: &mut Context<Self>) {
        let (query, line) = split_line_suffix(&query);
        if query.is_empty() {
            self.rows = self.recent_rows(line);
            self.total = self.rows.len();
            return;
        }
        let files = self.sources.files.clone();
        let generation = self.generation;
        let query = query.to_string();
        self._search = Some(cx.spawn(async move |this, cx| {
            let q = Query::new(&query);
            let (files, ranked, total) = cx
                .background_spawn(async move {
                    let mut top = TopK::new(MAX_ROWS);
                    for (i, e) in files.entries.iter().enumerate() {
                        if let Some(score) =
                            fuzzy::score_path(&q, &e.display, e.name_start as usize)
                        {
                            top.push(Ranked {
                                score,
                                len: e.display.len() as u32,
                                index: i as u32,
                            });
                        }
                    }
                    let total = top.total;
                    (files, top.into_sorted(), total)
                })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                let q = Query::new(&query);
                this.rows = ranked
                    .iter()
                    .filter_map(|r| file_row(&files, r.index as usize, &q, line))
                    .collect();
                this.total = total;
                this.selected = 0;
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            })
            .ok();
        }));
    }

    /// Before anything is typed: the files of open tabs, most recent first.
    fn recent_rows(&self, line: Option<(usize, Option<usize>)>) -> Vec<Row> {
        let root = &self.sources.files.root;
        self.sources
            .recent
            .iter()
            .map(|path| {
                let shown = path.strip_prefix(root).unwrap_or(path);
                let label = shown
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let detail = shown
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Row {
                    label: label.into(),
                    label_hits: Vec::new(),
                    detail: detail.into(),
                    detail_hits: Vec::new(),
                    keys: None,
                    pick: Some(Pick::File {
                        path: path.clone(),
                        line,
                    }),
                }
            })
            .collect()
    }

    fn filter_commands(&mut self, query: &str, cx: &App) {
        if self.commands.is_empty() {
            let keymap = keymap::current(cx);
            self.commands = COMMANDS
                .iter()
                .enumerate()
                .filter(|(_, c)| c.in_palette)
                .map(|(index, c)| CommandItem {
                    pick: Pick::Command(index),
                    name: c.title.into(),
                    title: c.full_title().into(),
                    keys: keymap.label_for(index).cloned(),
                })
                .collect();
            self.commands
                .extend(self.sources.plugin_commands.drain(..).map(|c| CommandItem {
                    pick: c.pick,
                    name: c.label,
                    title: c.detail,
                    keys: c.tag,
                }));
            self.commands.sort_by(|a, b| a.title.cmp(&b.title));
        }
        let q = Query::new(query);
        let mut top = TopK::new(MAX_ROWS);
        for (i, item) in self.commands.iter().enumerate() {
            if let Some(score) = fuzzy::score(&q, &item.title) {
                // The command called "Find" before those in the category "Find".
                let score = score.saturating_add(q.name_bonus(&item.name));
                top.push(Ranked {
                    score,
                    len: if q.is_empty() {
                        0
                    } else {
                        item.title.len() as u32
                    },
                    index: i as u32,
                });
            }
        }
        self.total = top.total;
        self.rows = top
            .into_sorted()
            .into_iter()
            .map(|r| {
                let item = &self.commands[r.index as usize];
                Row {
                    label: item.title.clone(),
                    label_hits: fuzzy::positions(&q, &item.title),
                    detail: SharedString::default(),
                    detail_hits: Vec::new(),
                    keys: item.keys.clone(),
                    pick: Some(item.pick.clone()),
                }
            })
            .collect();
    }

    fn show_line(&mut self, query: &str, _: &App) {
        let count = self.sources.line_count.max(1);
        let row = match parse_line_column(query) {
            Some((line, column)) => {
                let line = line.clamp(1, count);
                let label = match column {
                    Some(c) => format!("Go to line {line}, character {c}."),
                    None => format!("Go to line {line}."),
                };
                Row {
                    label: label.into(),
                    label_hits: Vec::new(),
                    detail: SharedString::default(),
                    detail_hits: Vec::new(),
                    keys: None,
                    pick: Some(Pick::Line(line, column)),
                }
            }
            None => Row {
                label: format!(
                    "Current line: {}. Type a line number between 1 and {count} to go to.",
                    self.sources.current_line
                )
                .into(),
                label_hits: Vec::new(),
                detail: SharedString::default(),
                detail_hits: Vec::new(),
                keys: None,
                pick: None,
            },
        };
        self.rows = vec![row];
        self.total = 1;
    }

    fn filter_tabs(&mut self, query: &str) {
        let q = Query::new(query);
        let mut top = TopK::new(MAX_ROWS);
        for (i, tab) in self.sources.tabs.iter().enumerate() {
            if let Some(score) = fuzzy::score(&q, &tab.label) {
                top.push(Ranked {
                    score,
                    len: 0,
                    index: i as u32,
                });
            }
        }
        self.total = top.total;
        self.rows = top
            .into_sorted()
            .into_iter()
            .map(|r| {
                let tab = &self.sources.tabs[r.index as usize];
                Row {
                    label: tab.label.clone(),
                    label_hits: fuzzy::positions(&q, &tab.label),
                    detail: tab.detail.clone(),
                    detail_hits: Vec::new(),
                    keys: None,
                    pick: Some(Pick::Tab(r.index as usize)),
                }
            })
            .collect();
    }

    fn filter_recent(&mut self, query: &str) {
        let q = Query::new(query);
        let folders = self.sources.recent_folders.iter().map(|p| (p, true));
        let files = self.sources.recent_files.iter().map(|p| (p, false));
        self.rows = folders
            .chain(files)
            .filter_map(|(path, is_folder)| {
                let shown = path.display().to_string();
                fuzzy::score(&q, &shown)?;
                let name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| shown.clone());
                let detail = path
                    .parent()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default();
                Some(Row {
                    label_hits: fuzzy::positions(&q, &name),
                    label: name.into(),
                    detail: detail.into(),
                    detail_hits: Vec::new(),
                    keys: is_folder.then(|| SharedString::from("folder")),
                    pick: Some(if is_folder {
                        Pick::Folder(path.clone())
                    } else {
                        Pick::File {
                            path: path.clone(),
                            line: None,
                        }
                    }),
                })
            })
            .collect();
        self.total = self.rows.len();
    }

    fn filter_themes(&mut self, query: &str) {
        let q = Query::new(query);
        self.rows = theme::all_themes()
            .iter()
            .filter(|t| fuzzy::score(&q, &t.name).is_some())
            .map(|t| Row {
                label: t.name.clone().into(),
                label_hits: fuzzy::positions(&q, &t.name),
                detail: match t.appearance {
                    theme::Appearance::Dark => "dark".into(),
                    theme::Appearance::Light => "light".into(),
                },
                detail_hits: Vec::new(),
                keys: None,
                pick: Some(Pick::Theme(t.name.clone().into())),
            })
            .collect();
        self.total = self.rows.len();
    }

    fn filter_languages(&mut self, query: &str) {
        let q = Query::new(query);
        let current = self.sources.language;
        let choices = [("Auto Detect", None), ("Plain Text", Some("Plain Text"))]
            .into_iter()
            .chain(editor::all_languages().map(|l| (l.name, Some(l.name))));
        self.rows = choices
            .filter(|(label, _)| fuzzy::score(&q, label).is_some())
            .map(|(label, pick)| Row {
                label: label.into(),
                label_hits: fuzzy::positions(&q, label),
                detail: match pick {
                    None => "use the language the file name implies".into(),
                    Some(l) if l == current => "current".into(),
                    Some(_) => SharedString::default(),
                },
                detail_hits: Vec::new(),
                keys: None,
                pick: Some(Pick::Language(pick)),
            })
            .collect();
        self.total = self.rows.len();
    }

    /// The caller's list: all of it in its own order (virtualized) until something is
    /// typed, then the best matches.
    fn filter_items(&mut self, query: &str) {
        let q = Query::new(query);
        let (order, total) = rank_items(&self.sources.items, &q);
        self.total = total;
        self.rows = order
            .into_iter()
            .map(|i| item_row(&self.sources.items[i], &q))
            .collect();
    }

    /// One row that confirms what was typed.
    fn show_text(&mut self, cx: &App) {
        let text = self.input.read(cx).text().trim().to_string();
        let label = if text.is_empty() {
            self.sources.confirm_empty.clone()
        } else if self.sources.masked {
            Some(self.sources.confirm.clone())
        } else {
            Some(format!("{} “{text}”", self.sources.confirm).into())
        };
        self.rows = label
            .map(|label| Row {
                label,
                label_hits: Vec::new(),
                detail: SharedString::default(),
                detail_hits: Vec::new(),
                keys: Some("Enter".into()),
                pick: Some(Pick::Text(text)),
            })
            .into_iter()
            .collect();
        self.total = self.rows.len();
    }

    /// `@`: the active file's symbols, in file order until something is typed. They
    /// are fetched once, the first time.
    fn show_document_symbols(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.rows.clear();
        self.total = 0;
        match &self.document_symbols {
            Some(Ok(items)) => {
                let q = Query::new(query);
                let (order, total) = rank_items(items, &q);
                self.rows = order.into_iter().map(|i| item_row(&items[i], &q)).collect();
                self.total = total;
                self.symbols_note = items.is_empty().then(|| "This file has no symbols.".into());
            }
            Some(Err(err)) => self.symbols_note = Some(err.clone()),
            None if self.symbols_task.is_some() => {}
            None => {
                let task = self
                    .sources
                    .document_symbols
                    .clone()
                    .and_then(|source| source("", cx));
                let Some(task) = task else {
                    self.document_symbols =
                        Some(Err("The symbols of this kind of file are not known.".into()));
                    self.symbols_note =
                        self.document_symbols.as_ref().and_then(|r| r.clone().err());
                    return;
                };
                self.symbols_note = Some("Looking up symbols\u{2026}".into());
                self.symbols_task = Some(cx.spawn_in(window, async move |this, cx| {
                    let result = task.await;
                    this.update_in(cx, |this, window, cx| {
                        this.symbols_task = None;
                        this.document_symbols = Some(result.map_err(|e| {
                            SharedString::from(format!("Could not list symbols: {e}"))
                        }));
                        if this.mode == Mode::Symbols {
                            this.refresh(window, cx);
                        }
                    })
                    .ok();
                }));
            }
        }
    }

    /// `#`: asks the servers once typing pauses; meanwhile the last answer is ranked
    /// against what is typed now.
    fn search_workspace_symbols(&mut self, query: String, cx: &mut Context<Self>) {
        if query.is_empty() {
            self.rows.clear();
            self.total = 0;
            self.symbols_note =
                Some("Type the name of a symbol to find it in the workspace.".into());
            return;
        }
        self.rank_workspace_symbols(&query);
        if self
            .workspace_symbols
            .as_ref()
            .is_some_and(|(asked, _)| *asked == query)
        {
            return;
        }
        let Some(source) = self.sources.workspace_symbols.clone() else {
            self.symbols_note = Some("No language server can search the workspace.".into());
            return;
        };
        let generation = self.generation;
        self._search = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SYMBOL_DEBOUNCE).await;
            let Ok(Some(task)) = this.update(cx, |_, cx| source(&query, cx)) else {
                this.update(cx, |this, cx| {
                    this.symbols_note =
                        Some("No running language server can search the workspace.".into());
                    cx.notify();
                })
                .ok();
                return;
            };
            let result = task.await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                match result {
                    Ok(items) => {
                        this.workspace_symbols = Some((query.clone(), items));
                        this.rank_workspace_symbols(&query);
                    }
                    Err(err) => {
                        this.symbols_note = Some(format!("Symbol search failed: {err}").into())
                    }
                }
                this.selected = 0;
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            })
            .ok();
        }));
    }

    fn rank_workspace_symbols(&mut self, query: &str) {
        let q = Query::new(query);
        match &self.workspace_symbols {
            Some((asked, items)) => {
                let (order, total) = rank_items(items, &q);
                self.rows = order.into_iter().map(|i| item_row(&items[i], &q)).collect();
                self.total = total;
                self.symbols_note = if asked != query {
                    Some("Searching\u{2026}".into())
                } else if total == 0 {
                    Some("No matching symbols".into())
                } else {
                    None
                };
            }
            None => {
                self.rows.clear();
                self.total = 0;
                self.symbols_note = Some("Searching\u{2026}".into());
            }
        }
    }

    /// Tells the workspace about the highlighted row, in modes that preview.
    fn preview(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.mode, Mode::Line | Mode::Themes | Mode::Symbols) {
            return;
        }
        if let Some(pick) = self.rows.get(self.selected).and_then(|r| r.pick.clone()) {
            cx.emit(QuickInputEvent::Preview(pick));
        }
    }

    fn select(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        self.selected = index.min(self.rows.len() - 1);
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        self.preview(window, cx);
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.rows.len().max(1);
        self.select((self.selected + 1) % n, window, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.rows.len().max(1);
        self.select((self.selected + n - 1) % n, window, cx);
    }

    fn page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected + PAGE, window, cx);
    }

    fn page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.saturating_sub(PAGE), window, cx);
    }

    fn confirm(&mut self, _: &Confirm, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(ticked) = &self.sources.ticked {
            let ticked = ticked.iter().copied().collect();
            return cx.emit(QuickInputEvent::Confirmed(Pick::Items(ticked)));
        }
        if let Some(pick) = self.rows.get(self.selected).and_then(|r| r.pick.clone()) {
            cx.emit(QuickInputEvent::Confirmed(pick));
        }
    }

    fn tick(&mut self, _: &Tick, _: &mut Window, cx: &mut Context<Self>) {
        let pick = self.rows.get(self.selected).and_then(|r| r.pick.as_ref());
        if let (Some(ticked), Some(Pick::Item(index))) = (&mut self.sources.ticked, pick) {
            if !ticked.remove(index) {
                ticked.insert(*index);
            }
            cx.notify();
        }
    }

    fn cancel(&mut self, _: &Cancel, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(QuickInputEvent::Cancelled);
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let accent = theme::tab_active_border();
        let hit_style = HighlightStyle {
            color: Some(accent.into()),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let highlights = |hits: &[usize], text: &str| -> Vec<(Range<usize>, HighlightStyle)> {
            hits.iter()
                .filter_map(|&i| {
                    let len = text.get(i..)?.chars().next()?.len_utf8();
                    Some((i..i + len, hit_style))
                })
                .collect()
        };
        range
            .filter_map(|ix| {
                let row = self.rows.get(ix)?;
                let selected = ix == self.selected;
                let label = StyledText::new(row.label.clone())
                    .with_highlights(highlights(&row.label_hits, &row.label));
                let detail = StyledText::new(row.detail.clone())
                    .with_highlights(highlights(&row.detail_hits, &row.detail));
                Some(
                    div()
                        .id(("quick-input-row", ix))
                        .w_full()
                        .h(theme::scaled(24.))
                        .px(theme::scaled(10.))
                        .flex()
                        .items_center()
                        .gap_2()
                        .overflow_hidden()
                        .list_row(selected)
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.selected = ix;
                            match this.sources.ticked {
                                Some(_) => this.tick(&Tick, window, cx),
                                None => this.confirm(&Confirm, window, cx),
                            }
                        }))
                        .when_some(self.sources.ticked.as_ref(), |d, ticked| {
                            let is = matches!(&row.pick, Some(Pick::Item(i)) if ticked.contains(i));
                            d.child(tick_box(is))
                        })
                        .when(matches!(row.pick, Some(Pick::File { .. })), |d| {
                            d.child(ui::FileIcon::for_name(&row.label).themed(&row.label))
                        })
                        .child(div().flex_none().whitespace_nowrap().child(label))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_size(theme::scaled(12.))
                                .text_color(theme::muted_foreground())
                                .child(detail),
                        )
                        .when_some(row.keys.clone(), |d, keys| {
                            d.child(
                                div()
                                    .flex_none()
                                    .text_size(theme::scaled(12.))
                                    .text_color(theme::muted_foreground())
                                    .child(keys),
                            )
                        })
                        .into_any_element(),
                )
            })
            .collect()
    }
}

/// A row for file `index`, with match highlights split between name and folder.
fn file_row(
    files: &FileIndex,
    index: usize,
    q: &Query,
    line: Option<(usize, Option<usize>)>,
) -> Option<Row> {
    let entry = files.entries.get(index)?;
    let name_start = entry.name_start as usize;
    let hits = fuzzy::positions_path(q, &entry.display, name_start);
    let dir_len = entry.dir().len();
    Some(Row {
        label: SharedString::from(entry.name().to_string()),
        label_hits: hits
            .iter()
            .filter(|&&i| i >= name_start)
            .map(|&i| i - name_start)
            .collect(),
        detail: SharedString::from(entry.dir().to_string()),
        detail_hits: hits.iter().copied().filter(|&i| i < dir_len).collect(),
        keys: None,
        pick: Some(Pick::File {
            path: files.path(index)?,
            line,
        }),
    })
}

/// Splits `main.rs:12` or `main.rs:12:5` into the file query and the position.
/// A drive letter (`C:\...`) is never mistaken for a line number.
pub fn split_line_suffix(query: &str) -> (&str, Option<(usize, Option<usize>)>) {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let Some((rest, last)) = query.rsplit_once(':') else {
        return (query, None);
    };
    if !digits(last) {
        return (query, None);
    }
    let Ok(last_n) = last.parse::<usize>() else {
        return (query, None);
    };
    match rest.rsplit_once(':') {
        Some((file, line)) if digits(line) => match line.parse::<usize>() {
            Ok(line_n) if !file.is_empty() => (file, Some((line_n, Some(last_n)))),
            _ => (rest, Some((last_n, None))),
        },
        _ if rest.is_empty() => (query, None),
        _ => (rest, Some((last_n, None))),
    }
}

/// Parses `12`, `12:5` or `12,5` (1-based line and column).
pub fn parse_line_column(query: &str) -> Option<(usize, Option<usize>)> {
    let query = query.trim();
    let mut parts = query.splitn(2, [':', ',']);
    let line = parts.next()?.trim().parse::<usize>().ok()?;
    let column = match parts.next() {
        Some(c) if !c.trim().is_empty() => Some(c.trim().parse::<usize>().ok()?),
        _ => None,
    };
    Some((line, column))
}

impl Render for QuickInput {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let row_count = self.rows.len();
        let footer = match self.mode {
            Mode::Files if self.total > row_count => Some(format!(
                "Showing the best {row_count} of {} matches",
                self.total
            )),
            Mode::Files => self.files_note.as_ref().map(|n| n.to_string()),
            Mode::Recent if row_count == 0 && self.query(cx).is_empty() => {
                Some("Nothing opened yet. Folders and files you open appear here.".into())
            }
            Mode::Commands
            | Mode::Editors
            | Mode::Themes
            | Mode::Recent
            | Mode::Languages
            | Mode::Items
                if row_count == 0 =>
            {
                Some("No matching results".into())
            }
            Mode::Items if self.sources.ticked.is_some() => Some(format!(
                "{} chosen. Space ticks, Enter accepts.",
                self.sources.ticked.as_ref().map_or(0, BTreeSet::len)
            )),
            Mode::Items | Mode::Symbols | Mode::WorkspaceSymbols if self.total > row_count => {
                Some(format!("Showing {row_count} of {}", self.total))
            }
            Mode::Symbols if row_count == 0 && self.symbols_note.is_none() => {
                Some("No matching symbols".into())
            }
            _ => None,
        };
        let empty_files = self.mode == Mode::Files && row_count == 0;
        let hint: Option<SharedString> = match self.mode {
            Mode::Files if empty_files && !self.query(cx).is_empty() => {
                Some("No matching files".into())
            }
            Mode::Files if empty_files => {
                Some(
                    "Type to search files.  >  runs a command,  :  goes to a line,  @  to a symbol,  #  to a symbol in the workspace."
                        .into(),
                )
            }
            Mode::Items | Mode::Text => self.sources.prompt.clone(),
            Mode::Symbols | Mode::WorkspaceSymbols => self.symbols_note.clone(),
            _ => None,
        };

        div()
            .key_context(match self.sources.ticked {
                Some(_) => "QuickInput many",
                None => "QuickInput",
            })
            .on_action(cx.listener(Self::tick))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .on_mouse_down_out(cx.listener(|this, _, window, cx| this.cancel(&Cancel, window, cx)))
            .occlude()
            .w(theme::scaled(600.))
            .max_w_full()
            .flex()
            .flex_col()
            .p_1()
            .gap_1()
            .bg(theme::quick_input_background())
            .border_1()
            .border_color(theme::border())
            .rounded_md()
            .shadow_lg()
            .child(
                div()
                    .h(theme::scaled(26.))
                    .px_1()
                    .relative()
                    .child(self.input.clone()),
            )
            .when_some(hint, |d, hint| {
                d.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_color(theme::muted_foreground())
                        .child(hint),
                )
            })
            .when(row_count > 0, |d| {
                let visible = (row_count as f32).min(VISIBLE_ROWS);
                d.child(
                    uniform_list(
                        "quick-input-rows",
                        row_count,
                        cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                    )
                    .track_scroll(&self.scroll)
                    .h(theme::scaled(24. * visible)),
                )
            })
            .when_some(footer, |d, footer| {
                d.child(
                    div()
                        .px_3()
                        .py_1()
                        .text_size(theme::scaled(12.))
                        .text_color(theme::muted_foreground())
                        .child(footer),
                )
            })
            .child(div().h(px(2.)))
    }
}

fn tick_box(ticked: bool) -> impl IntoElement {
    div()
        .flex_none()
        .size(theme::scaled(14.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .border_1()
        .border_color(theme::muted_foreground())
        .when(ticked, |d| {
            d.bg(theme::button_background()).child(
                gpui::svg()
                    .path(ui::Icon::Check.path())
                    .size(theme::scaled(12.))
                    .text_color(theme::button_foreground()),
            )
        })
}

fn item_row(item: &ListItem, q: &Query) -> Row {
    Row {
        label: item.label.clone(),
        label_hits: fuzzy::positions(q, &item.label),
        detail: item.detail.clone(),
        detail_hits: Vec::new(),
        keys: item.tag.clone(),
        pick: Some(item.pick.clone()),
    }
}

/// The items to list for `q`, as indexes: all of them in order (up to a bound) when
/// nothing is typed, else the best matches on the label, then on the detail. Also
/// returns how many matched in all.
fn rank_items(items: &[ListItem], q: &Query) -> (Vec<usize>, usize) {
    const MAX_LISTED: usize = 5_000;
    if q.is_empty() {
        return ((0..items.len().min(MAX_LISTED)).collect(), items.len());
    }
    let mut top = TopK::new(MAX_ROWS);
    for (i, item) in items.iter().enumerate() {
        // The label first; the detail (a line of code, a folder) also matches.
        let score = fuzzy::score(q, &item.label)
            .or_else(|| fuzzy::score(q, &item.detail).map(|s| s.saturating_sub(1_000)));
        if let Some(score) = score {
            top.push(Ranked {
                score,
                len: 0,
                index: i as u32,
            });
        }
    }
    let total = top.total;
    (
        top.into_sorted()
            .into_iter()
            .map(|r| r.index as usize)
            .collect(),
        total,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_are_listed_in_order_then_ranked() {
        let item = |label: &str, detail: &str| ListItem {
            label: label.to_string().into(),
            detail: detail.to_string().into(),
            tag: None,
            pick: Pick::Line(1, None),
        };
        let items = vec![
            item("let area = c.area();", "src/main.rs:9"),
            item("pub fn area(&self) -> f64 {", "src/shapes.rs:13"),
            item("println!(\"{}\", m.len());", "src/main.rs:12"),
        ];
        // Nothing typed: every item, in the caller's order.
        assert_eq!(rank_items(&items, &Query::new("")), (vec![0, 1, 2], 3));
        // A label match ranks above a detail-only match.
        let (order, total) = rank_items(&items, &Query::new("shapes"));
        assert_eq!((order, total), (vec![1], 1));
        let (order, _) = rank_items(&items, &Query::new("pub fn"));
        assert_eq!(order.first(), Some(&1));
        assert_eq!(rank_items(&items, &Query::new("zzz")), (Vec::new(), 0));
    }

    #[test]
    fn line_suffixes() {
        assert_eq!(split_line_suffix("main.rs"), ("main.rs", None));
        assert_eq!(
            split_line_suffix("main.rs:12"),
            ("main.rs", Some((12, None)))
        );
        assert_eq!(
            split_line_suffix("main.rs:12:5"),
            ("main.rs", Some((12, Some(5))))
        );
        assert_eq!(split_line_suffix("C:\\src\\a.rs"), ("C:\\src\\a.rs", None));
        assert_eq!(split_line_suffix(":12"), (":12", None));
        assert_eq!(split_line_suffix("a.rs:"), ("a.rs:", None));
        assert_eq!(split_line_suffix("a.rs:x"), ("a.rs:x", None));
    }

    #[test]
    fn line_and_column() {
        assert_eq!(parse_line_column("12"), Some((12, None)));
        assert_eq!(parse_line_column(" 12:5 "), Some((12, Some(5))));
        assert_eq!(parse_line_column("12,5"), Some((12, Some(5))));
        assert_eq!(parse_line_column("12:"), Some((12, None)));
        assert_eq!(parse_line_column("x"), None);
        assert_eq!(parse_line_column("12:x"), None);
        assert_eq!(parse_line_column(""), None);
    }
}
