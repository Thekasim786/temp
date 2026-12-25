//! The Explorer: the open folder as a tree, with file operations.
//!
//! Folders are read on a background thread, only when shown, and re-read only when
//! the watcher reports a change in them, so huge folders and slow drives never stall
//! the window. Only visible rows are rendered. New names are typed in place, checked
//! as they are typed, and created without ever replacing an existing file. Deleting
//! moves to the Recycle Bin / Trash after a confirmation. Cut, copy and paste, and
//! dragging, move or copy entries between folders without ever replacing a file;
//! files dropped from other programs are copied in.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    App, Bounds, ClickEvent, ClipboardItem, Context, DragMoveEvent, Entity, EventEmitter,
    ExternalPaths, FocusHandle, Focusable, MouseButton, MouseDownEvent, Pixels, Point, PromptLevel,
    ScrollStrategy, SharedString, Subscription, UniformListScrollHandle, Window, anchored,
    deferred, div, prelude::*, svg, uniform_list,
};

use crate::actions::explorer::*;
use crate::drag::{self, DraggedEntry};
use crate::extension_menus::{self, MenuEntry};
use crate::git_marks::GitMarks;
use editor::{Editor, EditorEvent};
use settings::Settings;
use ui::theme::{self, scaled};
use ui::{FileIcon, Icon, Row as _, chevron};

const ROW_HEIGHT: f32 = 22.0;
const INDENT: f32 = 12.0;
/// Space before the arrow of a top-level row, and the size of the arrow.
const EDGE: f32 = 8.0;
const ARROW: f32 = 16.0;
/// Folders not opened just because a file in them is shown: they are huge, and rarely
/// what someone is browsing.
const NOT_REVEALED: &[&str] = &["node_modules"];
/// Folders that are almost never useful to browse and can be huge.
const HIDDEN_NAMES: &[&str] = &[".git", ".hg", ".svn"];
/// The most files one drop from another program copies in.
const MAX_DROPPED_FILES: usize = 1000;

#[cfg(windows)]
pub(crate) const TRASH_NAME: &str = "Recycle Bin";
#[cfg(not(windows))]
pub(crate) const TRASH_NAME: &str = "Trash";

static AUTO_REVEAL: AtomicBool = AtomicBool::new(true);

/// Applies `explorer.autoReveal` from settings.json.
pub fn apply_settings(settings: &Settings) {
    AUTO_REVEAL.store(settings.explorer_auto_reveal(), Ordering::Relaxed);
}

pub enum FileTreeEvent {
    /// Open a file; with `focus`, move the keyboard to it (otherwise the Explorer
    /// keeps it, so arrow keys keep browsing).
    OpenFile { path: PathBuf, focus: bool },
    /// A file or folder was renamed (everything under a folder moves with it).
    Renamed { from: PathBuf, to: PathBuf },
    /// A file or folder (with everything in it) was deleted.
    Deleted(PathBuf),
    /// An extension's entry in the menu of this file or folder was chosen.
    Extension(MenuEntry, PathBuf),
    /// Something to tell the user in the status bar.
    Message(String),
}

#[derive(Clone)]
struct Entry {
    path: PathBuf,
    name: SharedString,
    is_dir: bool,
    icon: FileIcon,
}

#[derive(Clone)]
enum Row {
    Entry {
        /// Shared with the folder's list: rebuilding the rows copies no paths.
        entry: Rc<Entry>,
        depth: usize,
    },
    /// Where the name of a new file or folder is typed.
    NewInput { depth: usize, is_dir: bool },
}

#[derive(Clone)]
enum EditKind {
    New { dir: PathBuf, is_dir: bool },
    Rename { path: PathBuf },
}

/// A name being typed for a new or renamed entry.
struct EditState {
    kind: EditKind,
    input: Entity<Editor>,
    error: Option<SharedString>,
    /// The file operation is running; input is ignored until it finishes.
    busy: bool,
    _subscriptions: Vec<Subscription>,
}

/// A file or folder cut or copied in the Explorer, waiting to be pasted.
#[derive(Clone)]
struct FileClipboard {
    path: PathBuf,
    cut: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Transfer {
    Copy,
    Move,
}

/// How one file or folder of a copy or move went: where it ended up and how many links
/// were left out, or why it failed.
type TransferResult = (PathBuf, Result<(PathBuf, usize), String>);

struct ContextMenu {
    position: Point<Pixels>,
    /// What extensions add.
    extensions: Vec<MenuEntry>,
    /// The entry right-clicked, or `None` for the folder itself.
    target: Option<Entry>,
}

pub struct FileTree {
    pub root: PathBuf,
    focus_handle: FocusHandle,
    expanded: HashSet<PathBuf>,
    /// Contents of the folders read so far.
    children: HashMap<PathBuf, Vec<Rc<Entry>>>,
    /// Folders being read, and those that changed while being read (read again).
    loading: HashSet<PathBuf>,
    stale: HashSet<PathBuf>,
    rows: Vec<Row>,
    selected: Option<PathBuf>,
    editing: Option<EditState>,
    menu: Option<ContextMenu>,
    scroll: UniformListScrollHandle,
    clipboard: Option<FileClipboard>,
    /// The folder a drag in progress would drop into.
    drop_target: Option<PathBuf>,
    /// An entry to scroll to once the folders above it are read.
    revealing: Option<PathBuf>,
    /// What git says changed.
    marks: Option<Arc<GitMarks>>,
    /// Whether only the header is shown.
    folded: bool,
}

impl EventEmitter<FileTreeEvent> for FileTree {}

impl Focusable for FileTree {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

/// Reads one folder: folders first, then by name (case-insensitive). Blocking.
fn read_dir(path: &Path) -> Vec<Entry> {
    let Ok(read) = std::fs::read_dir(path) else {
        return Vec::new();
    };
    let mut entries: Vec<(String, Entry)> = read
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if HIDDEN_NAMES.contains(&name.as_str()) {
                return None;
            }
            let is_dir = e.file_type().ok()?.is_dir();
            Some((
                name.to_lowercase(),
                Entry {
                    path: e.path(),
                    icon: FileIcon::for_name(&name),
                    name: name.into(),
                    is_dir,
                },
            ))
        })
        .collect();
    entries
        .sort_by(|(a_key, a), (b_key, b)| b.is_dir.cmp(&a.is_dir).then_with(|| a_key.cmp(b_key)));
    entries.into_iter().map(|(_, e)| e).collect()
}

/// Whether two names clash in one folder: ignoring case where the file system does.
fn same_name(a: &str, b: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.to_lowercase() == b.to_lowercase()
    } else {
        a == b
    }
}

impl FileTree {
    pub fn new(root: PathBuf, cx: &mut Context<Self>) -> Self {
        let mut tree = Self {
            expanded: HashSet::from([root.clone()]),
            root,
            focus_handle: cx.focus_handle(),
            children: HashMap::new(),
            loading: HashSet::new(),
            stale: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            editing: None,
            menu: None,
            scroll: UniformListScrollHandle::new(),
            clipboard: None,
            drop_target: None,
            revealing: None,
            marks: None,
            folded: false,
        };
        tree.rebuild_rows(cx);
        tree
    }

    pub fn root_name(&self) -> String {
        self.root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.root.display().to_string())
    }

    // ---------------------------------------------------------------- reading folders

    /// Reads `dir` in the background, then shows it.
    fn load(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        if !self.loading.insert(dir.clone()) {
            self.stale.insert(dir);
            return;
        }
        cx.spawn(async move |this, cx| {
            let read = dir.clone();
            let entries = cx.background_spawn(async move { read_dir(&read) }).await;
            this.update(cx, |this, cx| this.loaded(dir, entries, cx))
                .ok();
        })
        .detach();
    }

    fn loaded(&mut self, dir: PathBuf, entries: Vec<Entry>, cx: &mut Context<Self>) {
        self.loading.remove(&dir);
        let entries: Vec<Rc<Entry>> = entries.into_iter().map(Rc::new).collect();
        self.forget_missing(&dir, &entries);
        self.children.insert(dir.clone(), entries);
        self.rebuild_rows(cx);
        self.scroll_to_revealed();
        if self.stale.remove(&dir) {
            self.load(dir, cx);
        } else if self
            .revealing
            .as_ref()
            .is_some_and(|p| p.parent() == Some(dir.as_path()))
        {
            // Its folder was read and does not have it.
            self.revealing = None;
        }
        cx.notify();
    }

    /// Drops what is remembered about subfolders of `dir` that no longer exist, so the
    /// caches only hold what is on disk.
    fn forget_missing(&mut self, dir: &Path, entries: &[Rc<Entry>]) {
        let Some(old) = self.children.get(dir) else {
            return;
        };
        let present: HashSet<&Path> = entries
            .iter()
            .filter(|e| e.is_dir)
            .map(|e| e.path.as_path())
            .collect();
        let gone: Vec<PathBuf> = old
            .iter()
            .filter(|e| e.is_dir && !present.contains(e.path.as_path()))
            .map(|e| e.path.clone())
            .collect();
        for path in gone {
            self.children.retain(|k, _| !k.starts_with(&path));
            self.expanded.retain(|k| !k.starts_with(&path));
        }
    }

    /// Re-reads the shown folders affected by changes to `paths` (from the watcher or
    /// after an operation).
    pub fn invalidate(&mut self, paths: &[PathBuf], cx: &mut Context<Self>) {
        let mut dirs: HashSet<PathBuf> = HashSet::new();
        for path in paths {
            if self.children.contains_key(path) {
                dirs.insert(path.clone());
            }
            if let Some(parent) = path.parent()
                && self.children.contains_key(parent)
            {
                dirs.insert(parent.to_path_buf());
            }
        }
        for dir in dirs {
            self.load(dir, cx);
        }
    }

    /// Re-reads every shown folder.
    pub fn refresh_all(&mut self, cx: &mut Context<Self>) {
        let dirs: Vec<PathBuf> = self.children.keys().cloned().collect();
        for dir in dirs {
            self.load(dir, cx);
        }
        if self.children.is_empty() {
            self.load(self.root.clone(), cx);
        }
    }

    pub fn collapse_all(&mut self, cx: &mut Context<Self>) {
        self.expanded.clear();
        self.expanded.insert(self.root.clone());
        self.rebuild_rows(cx);
        cx.notify();
    }

    fn rebuild_rows(&mut self, cx: &mut Context<Self>) {
        let mut rows = Vec::with_capacity(self.rows.len());
        let mut missing = Vec::new();
        let root = self.root.clone();
        self.push_children(&root, 0, &mut rows, &mut missing);
        self.rows = rows;
        for dir in missing {
            if !self.loading.contains(&dir) {
                self.load(dir, cx);
            }
        }
    }

    fn push_children(
        &self,
        dir: &Path,
        depth: usize,
        rows: &mut Vec<Row>,
        missing: &mut Vec<PathBuf>,
    ) {
        if let Some(EditState {
            kind: EditKind::New {
                dir: new_in,
                is_dir,
            },
            ..
        }) = &self.editing
            && new_in == dir
        {
            rows.push(Row::NewInput {
                depth,
                is_dir: *is_dir,
            });
        }
        let Some(entries) = self.children.get(dir) else {
            missing.push(dir.to_path_buf());
            return;
        };
        for entry in entries {
            rows.push(Row::Entry {
                entry: entry.clone(),
                depth,
            });
            if entry.is_dir && self.expanded.contains(&entry.path) {
                self.push_children(&entry.path, depth + 1, rows, missing);
            }
        }
    }

    // ---------------------------------------------------------------- selection

    /// The file being edited changed: highlights it and, unless turned off, opens the
    /// folders it is in.
    pub fn follow(&mut self, path: &Path, cx: &mut Context<Self>) {
        let hidden = path
            .components()
            .any(|c| NOT_REVEALED.iter().any(|n| c.as_os_str() == *n));
        if AUTO_REVEAL.load(Ordering::Relaxed) && !hidden {
            return self.reveal_path(path, cx);
        }
        self.revealing = None;
        self.selected = Some(path.to_path_buf());
        cx.notify();
    }

    /// Highlights `path`, opens the folders above it and scrolls to it (once they are
    /// read).
    pub fn reveal_path(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.selected = Some(path.to_path_buf());
        self.revealing = None;
        self.folded = false;
        cx.notify();
        if path == self.root || !path.starts_with(&self.root) {
            return;
        }
        let mut opened = false;
        for dir in path.ancestors().skip(1) {
            if dir == self.root {
                break;
            }
            if self.expanded.insert(dir.to_path_buf()) {
                // Read again, as in `set_expanded`.
                self.load(dir.to_path_buf(), cx);
                opened = true;
            }
        }
        if opened {
            self.rebuild_rows(cx);
        }
        self.revealing = Some(path.to_path_buf());
        self.scroll_to_revealed();
    }

    fn scroll_to_revealed(&mut self) {
        let Some(path) = &self.revealing else {
            return;
        };
        let index = self
            .rows
            .iter()
            .position(|r| matches!(r, Row::Entry { entry, .. } if &entry.path == path));
        if let Some(index) = index {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            self.revealing = None;
        }
    }

    /// Shows what git says changed.
    pub fn set_marks(&mut self, marks: Option<Arc<GitMarks>>, cx: &mut Context<Self>) {
        let same = match (&self.marks, &marks) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.marks = marks;
            cx.notify();
        }
    }

    fn selected_index(&self) -> Option<usize> {
        let selected = self.selected.as_ref()?;
        self.rows
            .iter()
            .position(|r| matches!(r, Row::Entry { entry, .. } if &entry.path == selected))
    }

    fn selected_entry(&self) -> Option<Entry> {
        let index = self.selected_index()?;
        match &self.rows[index] {
            Row::Entry { entry, .. } => Some(Entry::clone(entry)),
            Row::NewInput { .. } => None,
        }
    }

    fn select_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(Row::Entry { entry, .. }) = self.rows.get(index) {
            self.selected = Some(entry.path.clone());
            self.revealing = None;
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn step(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.rows.is_empty() {
            return;
        }
        self.folded = false;
        let last = self.rows.len() as isize - 1;
        let mut index = match self.selected_index() {
            Some(i) => i as isize + delta,
            None if delta > 0 => 0,
            None => last,
        };
        // Skip the input row.
        while (0..=last).contains(&index)
            && matches!(self.rows[index as usize], Row::NewInput { .. })
        {
            index += delta.signum();
        }
        self.select_index(index.clamp(0, last) as usize, cx);
    }

    fn set_expanded(&mut self, dir: &Path, expand: bool, cx: &mut Context<Self>) {
        if expand {
            if self.expanded.insert(dir.to_path_buf()) {
                // Re-read on expand so changes missed while it was closed show up.
                self.load(dir.to_path_buf(), cx);
            }
        } else {
            self.expanded.remove(dir);
        }
        self.rebuild_rows(cx);
        cx.notify();
    }

    /// Opens a row: a folder expands or collapses, a file opens (moving the keyboard to
    /// it only with `focus`: a double click or Enter).
    fn click(&mut self, index: usize, focus: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Row::Entry { entry, .. }) = self.rows.get(index).cloned() else {
            return;
        };
        window.focus(&self.focus_handle, cx);
        self.selected = Some(entry.path.clone());
        self.revealing = None;
        if entry.is_dir {
            let expand = !self.expanded.contains(&entry.path);
            self.set_expanded(&entry.path, expand, cx);
        } else {
            cx.emit(FileTreeEvent::OpenFile {
                path: entry.path.clone(),
                focus,
            });
        }
        cx.notify();
    }

    fn open(&mut self, _: &Open, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.selected_index() {
            self.click(index, true, window, cx);
        }
    }

    fn expand(&mut self, _: &Expand, _: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else {
            return self.step(1, cx);
        };
        if !entry.is_dir {
            return;
        }
        if self.expanded.contains(&entry.path) {
            self.step(1, cx);
        } else {
            self.set_expanded(&entry.path, true, cx);
        }
    }

    fn collapse(&mut self, _: &Collapse, _: &mut Window, cx: &mut Context<Self>) {
        let Some(entry) = self.selected_entry() else {
            return;
        };
        if entry.is_dir && self.expanded.contains(&entry.path) {
            return self.set_expanded(&entry.path, false, cx);
        }
        // Otherwise go up to the folder it is in.
        if let Some(parent) = entry.path.parent()
            && parent != self.root
        {
            self.selected = Some(parent.to_path_buf());
            if let Some(index) = self.selected_index() {
                self.select_index(index, cx);
            }
        }
    }

    // ---------------------------------------------------------------- new, rename

    /// The folder a new entry goes in: the selected folder, the selected file's folder,
    /// or the root.
    fn target_dir(&self, entry: Option<&Entry>) -> PathBuf {
        match entry {
            Some(e) if e.is_dir => e.path.clone(),
            Some(e) => e.path.parent().map_or(self.root.clone(), Path::to_path_buf),
            None => self.root.clone(),
        }
    }

    /// Starts typing the name of a new file (or folder) in `dir`.
    pub fn start_new(
        &mut self,
        dir: Option<PathBuf>,
        is_dir: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dir = dir.unwrap_or_else(|| self.target_dir(self.selected_entry().as_ref()));
        if dir != self.root {
            self.expanded.insert(dir.clone());
        }
        self.folded = false;
        self.begin_edit(EditKind::New { dir, is_dir }, "", window, cx);
    }

    fn start_rename(&mut self, entry: &Entry, window: &mut Window, cx: &mut Context<Self>) {
        let kind = EditKind::Rename {
            path: entry.path.clone(),
        };
        self.begin_edit(kind, &entry.name, window, cx);
        // Select the name without its extension, ready to type over.
        if let Some(edit) = &self.editing {
            let name: &str = &entry.name;
            let stem = match name.rfind('.') {
                Some(dot) if dot > 0 && !entry.is_dir => name[..dot].chars().count(),
                _ => name.chars().count(),
            };
            edit.input
                .update(cx, |input, cx| input.select_range(0..stem, window, cx));
        }
    }

    fn begin_edit(
        &mut self,
        kind: EditKind,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        let input = cx.new(Editor::single_line);
        if !text.is_empty() {
            input.update(cx, |input, cx| input.set_text(text, window, cx));
        }
        let subscriptions = vec![
            cx.subscribe(&input, |this, _, event, cx| {
                if *event == EditorEvent::Edited {
                    this.validate(cx);
                }
            }),
            // Clicking away keeps a good name and drops an empty or bad one.
            cx.on_blur(
                &input.read(cx).focus_handle.clone(),
                window,
                |this, window, cx| {
                    let commit = this.editing.as_ref().is_some_and(|e| {
                        !e.busy && e.error.is_none() && !e.input.read(cx).text().trim().is_empty()
                    });
                    if commit {
                        this.accept_input(&AcceptInput, window, cx);
                    } else if this.editing.as_ref().is_some_and(|e| !e.busy) {
                        this.end_edit(false, window, cx);
                    }
                },
            ),
        ];
        window.focus(&input.read(cx).focus_handle.clone(), cx);
        self.editing = Some(EditState {
            kind,
            input,
            error: None,
            busy: false,
            _subscriptions: subscriptions,
        });
        self.rebuild_rows(cx);
        if let Some(index) = self.edit_row() {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        cx.notify();
    }

    /// The row showing the name being typed.
    fn edit_row(&self) -> Option<usize> {
        match &self.editing.as_ref()?.kind {
            EditKind::New { .. } => self
                .rows
                .iter()
                .position(|r| matches!(r, Row::NewInput { .. })),
            EditKind::Rename { path } => self
                .rows
                .iter()
                .position(|r| matches!(r, Row::Entry { entry, .. } if &entry.path == path)),
        }
    }

    /// Checks the typed name as it changes: valid, and not taken in its folder.
    fn validate(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &self.editing else {
            return;
        };
        let name = edit.input.read(cx).text();
        let (dir, renaming) = match &edit.kind {
            EditKind::New { dir, .. } => (dir.clone(), None),
            EditKind::Rename { path } => (
                path.parent().map_or(self.root.clone(), Path::to_path_buf),
                Some(path.clone()),
            ),
        };
        let error = if name.is_empty() {
            None
        } else if let Err(err) = fileops::validate_name(&name) {
            Some(err)
        } else {
            let taken = self.children.get(&dir).is_some_and(|entries| {
                entries
                    .iter()
                    .any(|e| same_name(&e.name, &name) && renaming.as_ref() != Some(&e.path))
            });
            taken.then(|| {
                format!("A file or folder “{name}” already exists here. Choose a different name.")
            })
        };
        if let Some(edit) = &mut self.editing {
            edit.error = error.map(Into::into);
        }
        cx.notify();
    }

    fn cancel_input(&mut self, _: &CancelInput, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.as_ref().is_some_and(|e| !e.busy) {
            self.end_edit(false, window, cx);
        }
    }

    fn end_edit(&mut self, _done: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.rebuild_rows(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Enter: creates or renames, on a background thread.
    fn accept_input(&mut self, _: &AcceptInput, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.editing else {
            return;
        };
        if edit.busy || edit.error.is_some() {
            return;
        }
        let name = edit.input.read(cx).text();
        let unchanged = matches!(&edit.kind, EditKind::Rename { path }
            if path.file_name().is_some_and(|n| n.to_string_lossy() == name));
        if name.trim().is_empty() || unchanged {
            return self.end_edit(false, window, cx);
        }
        edit.busy = true;
        let kind = edit.kind.clone();
        let root = self.root.clone();
        cx.spawn_in(window, async move |this, cx| {
            let job_kind = kind.clone();
            let job_name = name.clone();
            let result = cx
                .background_spawn(async move {
                    match &job_kind {
                        EditKind::New { dir, is_dir: false } => {
                            fileops::create_file(&root, dir, &job_name)
                        }
                        EditKind::New { dir, is_dir: true } => {
                            fileops::create_dir(&root, dir, &job_name)
                        }
                        EditKind::Rename { path } => fileops::rename(&root, path, &job_name),
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(path) => this.edit_done(kind, path, window, cx),
                Err(err) => {
                    if let Some(edit) = &mut this.editing {
                        edit.busy = false;
                        edit.error = Some(format!("{err:#}").into());
                    }
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn edit_done(
        &mut self,
        kind: EditKind,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.editing = None;
        match kind {
            EditKind::New { dir, is_dir } => {
                self.load(dir, cx);
                if !is_dir {
                    cx.emit(FileTreeEvent::OpenFile {
                        path: path.clone(),
                        focus: true,
                    });
                }
            }
            EditKind::Rename { path: from } => {
                self.follow_move(&from, &path);
                if let Some(parent) = from.parent() {
                    self.load(parent.to_path_buf(), cx);
                }
                cx.emit(FileTreeEvent::Renamed {
                    from,
                    to: path.clone(),
                });
            }
        }
        self.selected = Some(path);
        self.rebuild_rows(cx);
        window.focus(&self.focus_handle, cx);
        cx.notify();
    }

    /// Carries what is remembered about `from` (and, for a folder, everything in it)
    /// over to its new path `to`: expanded folders and the cut or copied entry.
    fn follow_move(&mut self, from: &Path, to: &Path) {
        let moved = |p: &Path| {
            let rest = p.strip_prefix(from).ok()?;
            Some(if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            })
        };
        self.expanded = self
            .expanded
            .drain()
            .map(|p| moved(&p).unwrap_or(p))
            .collect();
        self.children.retain(|k, _| !k.starts_with(from));
        if let Some(clip) = &mut self.clipboard
            && let Some(path) = moved(&clip.path)
        {
            clip.path = path;
        }
    }

    // ---------------------------------------------------------------- delete

    fn delete_entry(&mut self, entry: Entry, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        let what = if entry.is_dir {
            format!("Delete the folder “{}” and everything in it?", entry.name)
        } else {
            format!("Delete “{}”?", entry.name)
        };
        let detail = format!("It is moved to the {TRASH_NAME}, where you can restore it.");
        let confirm = format!("Move to {TRASH_NAME}");
        let answer = crate::questions::ask(
            PromptLevel::Warning,
            &what,
            Some(&detail),
            &[confirm.as_str(), "Cancel"],
            window,
            cx,
        );
        let root = self.root.clone();
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            let path = entry.path.clone();
            let trash_root = root.clone();
            let result = cx
                .background_spawn(async move { fileops::trash(&trash_root, &path) })
                .await;
            let error = match result {
                Ok(()) => {
                    this.update(cx, |this, cx| this.deleted(&entry.path, cx))
                        .ok();
                    return;
                }
                // The user said no to Windows' "delete permanently?" question.
                Err(err) if err.to_string() == "cancelled" => return,
                Err(err) => format!("{err:#}"),
            };
            // The trash could not take it: offer a permanent delete, clearly worded.
            let Ok(answer) = this.update_in(cx, |_, window, cx| {
                let message = format!("“{}” could not be moved to the {TRASH_NAME}.", entry.name);
                let detail = format!("{error}\n\nDelete it permanently? This cannot be undone.");
                crate::questions::ask(
                    PromptLevel::Critical,
                    &message,
                    Some(&detail),
                    &["Delete Permanently", "Cancel"],
                    window,
                    cx,
                )
            }) else {
                return;
            };
            if answer.await != Ok(0) {
                return;
            }
            let path = entry.path.clone();
            let result = cx
                .background_spawn(async move { fileops::delete_permanently(&root, &path) })
                .await;
            this.update(cx, |this, cx| match result {
                Ok(()) => this.deleted(&entry.path, cx),
                Err(err) => cx.emit(FileTreeEvent::Message(format!("{err:#}"))),
            })
            .ok();
        })
        .detach();
    }

    fn deleted(&mut self, path: &Path, cx: &mut Context<Self>) {
        // The row goes at once, and the selection moves to its neighbour (as in VS Code),
        // so Delete can be pressed again for the next file.
        let parent = path.parent().map(Path::to_path_buf);
        let mut neighbour = None;
        if let Some(siblings) = parent.as_ref().and_then(|p| self.children.get_mut(p))
            && let Some(i) = siblings.iter().position(|e| e.path == path)
        {
            siblings.remove(i);
            neighbour = siblings
                .get(i)
                .or_else(|| i.checked_sub(1).and_then(|j| siblings.get(j)))
                .map(|e| e.path.clone());
        }
        if self.selected.as_ref().is_some_and(|s| s.starts_with(path)) {
            self.selected = neighbour.or_else(|| parent.clone().filter(|p| *p != self.root));
        }
        self.children.retain(|k, _| !k.starts_with(path));
        self.expanded.retain(|k| !k.starts_with(path));
        if self
            .clipboard
            .as_ref()
            .is_some_and(|c| c.path.starts_with(path))
        {
            self.clipboard = None;
        }
        if let Some(parent) = parent {
            self.load(parent, cx);
        }
        self.rebuild_rows(cx);
        cx.emit(FileTreeEvent::Deleted(path.to_path_buf()));
        cx.notify();
    }

    // ---------------------------------------------------------------- cut, copy, paste

    fn set_clipboard(&mut self, entry: Option<Entry>, cut: bool, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(entry) = entry {
            self.clipboard = Some(FileClipboard {
                path: entry.path,
                cut,
            });
        }
        cx.notify();
    }

    /// Pastes the cut or copied entry into the folder of `target` (or the root): a cut
    /// one moves there, a copied one is copied, under a free name if its own is taken.
    fn paste(&mut self, target: Option<Entry>, cx: &mut Context<Self>) {
        self.menu = None;
        if let Some(clip) = self.clipboard.clone() {
            let dest = self.target_dir(target.as_ref());
            let op = if clip.cut {
                Transfer::Move
            } else {
                Transfer::Copy
            };
            self.transfer(vec![clip.path], dest, op, cx);
        }
        cx.notify();
    }

    /// Copies or moves `sources` into folder `dest`, on a background thread.
    fn transfer(
        &mut self,
        sources: Vec<PathBuf>,
        dest: PathBuf,
        op: Transfer,
        cx: &mut Context<Self>,
    ) {
        let root = self.root.clone();
        cx.spawn(async move |this, cx| {
            let job_dest = dest.clone();
            let results = cx
                .background_spawn(async move {
                    sources
                        .into_iter()
                        .map(|from| {
                            let result = match op {
                                Transfer::Copy => fileops::copy_into(&root, &from, &job_dest)
                                    .map(|copied| (copied.path, copied.skipped)),
                                Transfer::Move => {
                                    fileops::move_into(&root, &from, &job_dest).map(|to| (to, 0))
                                }
                            };
                            (from, result.map_err(|err| format!("{err:#}")))
                        })
                        .collect::<Vec<TransferResult>>()
                })
                .await;
            this.update(cx, |this, cx| this.transferred(op, dest, results, cx))
                .ok();
        })
        .detach();
    }

    fn transferred(
        &mut self,
        op: Transfer,
        dest: PathBuf,
        results: Vec<TransferResult>,
        cx: &mut Context<Self>,
    ) {
        let mut errors = Vec::new();
        let mut skipped = 0;
        let mut changed = Vec::with_capacity(results.len() * 2);
        let mut last = None;
        for (from, result) in results {
            match result {
                Ok((to, links)) => {
                    skipped += links;
                    if op == Transfer::Move && to != from {
                        if self
                            .clipboard
                            .as_ref()
                            .is_some_and(|c| c.cut && c.path == from)
                        {
                            self.clipboard = None;
                        }
                        self.follow_move(&from, &to);
                        changed.push(from.clone());
                        // Open files follow, keeping unsaved edits.
                        cx.emit(FileTreeEvent::Renamed {
                            from,
                            to: to.clone(),
                        });
                    }
                    changed.push(to.clone());
                    last = Some(to);
                }
                Err(err) => errors.push(err),
            }
        }
        // Show where things went.
        if last.is_some() && dest != self.root {
            self.expanded.insert(dest);
        }
        self.invalidate(&changed, cx);
        if let Some(path) = last {
            self.selected = Some(path);
        }
        self.rebuild_rows(cx);
        if let Some(index) = self.selected_index() {
            self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
        }
        let message = match errors.len() {
            0 if skipped == 1 => Some("1 link was left out of the copy.".to_string()),
            0 if skipped > 1 => Some(format!("{skipped} links were left out of the copy.")),
            0 => None,
            1 => Some(errors.swap_remove(0)),
            n => Some(format!("{} (and {} more failed)", errors[0], n - 1)),
        };
        if let Some(message) = message {
            cx.emit(FileTreeEvent::Message(message));
        }
        cx.notify();
    }

    // ---------------------------------------------------------------- drag and drop

    /// The folder a drop at `position` lands in: the folder under the pointer, the
    /// folder of the file under it, or the root below the last row. `None` outside the
    /// Explorer's rows (`bounds`).
    fn drop_dir_at(
        &self,
        position: Point<Pixels>,
        bounds: Bounds<Pixels>,
        window: &Window,
    ) -> Option<PathBuf> {
        if !bounds.contains(&position) {
            return None;
        }
        let row_height = f32::from(window.rem_size()) / theme::BASE_REM * ROW_HEIGHT;
        let scrolled = f32::from(self.scroll.0.borrow().base_handle.offset().y);
        let y = f32::from(position.y - bounds.top()) - scrolled;
        let index = (y / row_height).floor();
        if index < 0. {
            return None;
        }
        match self.rows.get(index as usize) {
            Some(Row::Entry { entry, .. }) => Some(self.target_dir(Some(entry))),
            Some(Row::NewInput { .. }) => None,
            None => Some(self.root.clone()),
        }
    }

    /// Whether `dragged` can go into `dir`: never into itself, and a move needs a
    /// folder other than its own.
    fn can_drop(dragged: &DraggedEntry, dir: &Path, copy: bool) -> bool {
        let into_itself = dragged.is_dir && dir.starts_with(&dragged.path);
        let stays = dragged.path.parent() == Some(dir);
        !into_itself && (copy || !stays)
    }

    fn set_drop_target(&mut self, target: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.drop_target != target {
            self.drop_target = target;
            cx.notify();
        }
    }

    /// An Explorer entry dropped: moved (after asking, unless that is turned off), or
    /// copied with Ctrl (Option on macOS) held.
    fn drop_entry(&mut self, dragged: &DraggedEntry, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dest) = self.drop_target.take() else {
            return cx.notify();
        };
        let copy = drag::copy_modifier(&window.modifiers());
        if !Self::can_drop(dragged, &dest, copy) {
            return cx.notify();
        }
        if copy {
            self.transfer(vec![dragged.path.clone()], dest, Transfer::Copy, cx);
            return cx.notify();
        }
        let question = format!(
            "Move “{}” into “{}”?",
            dragged.name,
            dest.file_name()
                .map_or_else(|| self.root_name(), |n| n.to_string_lossy().into_owned())
        );
        let source = dragged.path.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (settings, _) = cx.background_spawn(async { Settings::load() }).await;
            if settings.confirm_drag_and_drop() {
                let Ok(answer) = this.update_in(cx, |_, window, cx| {
                    crate::questions::ask(
                        PromptLevel::Info,
                        &question,
                        None,
                        &["Move", "Move and Don't Ask Again", "Cancel"],
                        window,
                        cx,
                    )
                }) else {
                    return;
                };
                match answer.await {
                    Ok(0) => {}
                    Ok(1) => {
                        let saved = cx
                            .background_spawn(async {
                                Settings::update(|s| s.set_confirm_drag_and_drop(false))
                            })
                            .await;
                        if let Err(err) = saved {
                            this.update(cx, |_, cx| {
                                cx.emit(FileTreeEvent::Message(format!(
                                    "The setting was not saved: {err:#}"
                                )))
                            })
                            .ok();
                        }
                    }
                    _ => return,
                }
            }
            this.update(cx, |this, cx| {
                this.transfer(vec![source], dest, Transfer::Move, cx)
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Files and folders dropped from another program: copied in.
    fn drop_external(&mut self, paths: &ExternalPaths, cx: &mut Context<Self>) {
        let Some(dest) = self.drop_target.take() else {
            return cx.notify();
        };
        let paths = paths.paths();
        if paths.len() > MAX_DROPPED_FILES {
            cx.emit(FileTreeEvent::Message(format!(
                "Only {MAX_DROPPED_FILES} of the {} dropped items were copied.",
                paths.len()
            )));
        }
        let sources = paths.iter().take(MAX_DROPPED_FILES).cloned().collect();
        self.transfer(sources, dest, Transfer::Copy, cx);
        cx.notify();
    }

    // ---------------------------------------------------------------- actions

    fn rename(&mut self, _: &Rename, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if let Some(entry) = self.selected_entry() {
            self.start_rename(&entry, window, cx);
        }
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            return;
        }
        if let Some(entry) = self.selected_entry() {
            self.delete_entry(entry, window, cx);
        }
    }

    fn copy_path(&mut self, entry: Option<&Entry>, relative: bool, cx: &mut Context<Self>) {
        let path = entry.map_or(self.root.as_path(), |e| e.path.as_path());
        let shown = if relative {
            path.strip_prefix(&self.root).unwrap_or(path)
        } else {
            path
        };
        cx.write_to_clipboard(ClipboardItem::new_string(shown.display().to_string()));
    }

    fn reveal(&mut self, entry: Option<&Entry>, cx: &mut Context<Self>) {
        let path = entry.map_or(self.root.clone(), |e| e.path.clone());
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { fileops::reveal(&path) })
                .await;
            if let Err(err) = result {
                this.update(cx, |_, cx| {
                    cx.emit(FileTreeEvent::Message(format!(
                        "Could not open the file manager: {err}"
                    )))
                })
                .ok();
            }
        })
        .detach();
    }

    // ---------------------------------------------------------------- context menu

    fn open_menu(
        &mut self,
        target: Option<Entry>,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = &target {
            self.selected = Some(entry.path.clone());
        }
        window.focus(&self.focus_handle, cx);
        let (path, folder) = match &target {
            Some(entry) => (entry.path.as_path(), entry.is_dir),
            None => (self.root.as_path(), true),
        };
        let language = match folder {
            true => None,
            false => {
                syntax::language_for_path(path).and_then(|l| lsp::registry::language_id(l.name))
            }
        };
        let facts = extension_menus::of_file(path, folder, language);
        let extensions = extension_menus::entries(&["explorer/context"], &facts, cx);
        self.menu = Some(ContextMenu {
            position,
            extensions,
            target,
        });
        cx.notify();
    }

    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    pub fn menu_is_open(&self) -> bool {
        self.menu.is_some()
    }

    fn render_menu(&self, menu: &ContextMenu, cx: &mut Context<Self>) -> impl IntoElement {
        let target = menu.target.clone();
        let item = |id: &'static str, label: &'static str| ui::menu_item(id, label, "");
        let separator = ui::menu_separator;
        let on_entry = target.is_some();
        let can_paste = self.clipboard.is_some();
        let t = target.clone();
        let cut = cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.set_clipboard(t.clone(), true, cx);
        });
        let t = target.clone();
        let copy_entry = cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.set_clipboard(t.clone(), false, cx);
        });
        let t = target.clone();
        let paste = cx.listener(move |this, _: &ClickEvent, _, cx| this.paste(t.clone(), cx));
        let t = target.clone();
        let new_file = cx.listener(move |this, _: &ClickEvent, window, cx| {
            let dir = this.target_dir(t.as_ref());
            this.start_new(Some(dir), false, window, cx);
        });
        let t = target.clone();
        let new_folder = cx.listener(move |this, _: &ClickEvent, window, cx| {
            let dir = this.target_dir(t.as_ref());
            this.start_new(Some(dir), true, window, cx);
        });
        let t = target.clone();
        let reveal = cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.menu = None;
            this.reveal(t.as_ref(), cx);
        });
        let t = target.clone();
        let copy = cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.menu = None;
            this.copy_path(t.as_ref(), false, cx);
            cx.notify();
        });
        let t = target.clone();
        let copy_relative = cx.listener(move |this, _: &ClickEvent, _, cx| {
            this.menu = None;
            this.copy_path(t.as_ref(), true, cx);
            cx.notify();
        });
        ui::menu()
            .min_w(scaled(200.))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.menu = None;
                cx.notify();
            }))
            .child(item("menu-new-file", "New File…").on_click(new_file))
            .child(item("menu-new-folder", "New Folder…").on_click(new_folder))
            .child(separator())
            .child(
                item(
                    "menu-reveal",
                    if cfg!(windows) {
                        "Reveal in File Explorer"
                    } else if cfg!(target_os = "macos") {
                        "Reveal in Finder"
                    } else {
                        "Open Containing Folder"
                    },
                )
                .on_click(reveal),
            )
            .child(separator())
            .when(on_entry, |d| {
                d.child(item("menu-cut", "Cut").on_click(cut))
                    .child(item("menu-copy", "Copy").on_click(copy_entry))
            })
            .map(|d| {
                if can_paste {
                    d.child(item("menu-paste", "Paste").on_click(paste))
                } else {
                    // Shown, but plainly not available, until something is cut or copied.
                    d.child(ui::menu_item_off("Paste"))
                }
            })
            .child(separator())
            .child(item("menu-copy-path", "Copy Path").on_click(copy))
            .child(item("menu-copy-relative", "Copy Relative Path").on_click(copy_relative))
            .when(!menu.extensions.is_empty(), |d| {
                let path = match &target {
                    Some(entry) => entry.path.clone(),
                    None => self.root.clone(),
                };
                let entries = (menu.extensions.iter().enumerate()).map(|(i, entry)| {
                    let (path, chosen) = (path.clone(), entry.clone());
                    div()
                        .id(("menu-extension", i))
                        .px_3()
                        .py(scaled(3.))
                        .rounded_sm()
                        .cursor_pointer()
                        .hover(|d| d.bg(theme::menu_selection()))
                        .child(entry.title.clone())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.menu = None;
                            cx.emit(FileTreeEvent::Extension(chosen.clone(), path.clone()));
                            cx.notify();
                        }))
                });
                let entries: Vec<_> = entries.collect();
                d.child(separator()).children(entries)
            })
            .when_some(target.clone().filter(|_| on_entry), |d, entry| {
                let rename_entry = entry.clone();
                d.child(separator())
                    .child(item("menu-rename", "Rename…").on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.start_rename(&rename_entry, window, cx);
                        },
                    )))
                    .child(item("menu-delete", "Delete").on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.delete_entry(entry.clone(), window, cx);
                        },
                    )))
            })
    }

    // ---------------------------------------------------------------- rendering

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let editing_path = match self.editing.as_ref().map(|e| &e.kind) {
            Some(EditKind::Rename { path }) => Some(path.clone()),
            _ => None,
        };
        // The folder a drag would drop into is highlighted with what is shown in it (the
        // whole list for the root, which the list's own background shows).
        let drop_dir = self
            .drop_target
            .clone()
            .filter(|dir| cx.has_active_drag() && *dir != self.root);
        let cut = self
            .clipboard
            .as_ref()
            .filter(|c| c.cut)
            .map(|c| c.path.clone());
        let folder_icons = ui::has_folder_icons();
        range
            .filter_map(|ix| {
                let row = self.rows.get(ix)?;
                let (depth, base) = match row {
                    Row::Entry { depth, .. } | Row::NewInput { depth, .. } => (*depth, div()),
                };
                let base = base
                    .id(ix)
                    .relative()
                    .h(scaled(ROW_HEIGHT))
                    .w_full()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pl(scaled(EDGE + depth as f32 * INDENT))
                    .pr_2()
                    .children((0..depth).map(|level| {
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(scaled(EDGE + level as f32 * INDENT + ARROW / 2.))
                            .w(gpui::px(1.))
                            .bg(theme::indent_guide())
                    }));
                let input_box = |input: &Entity<Editor>, error: bool| {
                    div()
                        .key_context("ExplorerInput")
                        .flex_1()
                        .min_w_0()
                        .h(scaled(ROW_HEIGHT - 2.))
                        .relative()
                        .child(input.clone())
                        // The field has a frame of its own; this one covers it.
                        .when(error, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .rounded_sm()
                                    .border_1()
                                    .border_color(theme::diff_removed()),
                            )
                        })
                };
                Some(match row {
                    Row::NewInput { is_dir, .. } => {
                        let edit = self.editing.as_ref()?;
                        // Its text lines up with the names around it.
                        base.children(arrow_cell(is_dir.then_some(false), true))
                            .child(input_box(&edit.input, edit.error.is_some()))
                            .into_any_element()
                    }
                    Row::Entry { entry, .. } if editing_path.as_ref() == Some(&entry.path) => {
                        let edit = self.editing.as_ref()?;
                        base.children(arrow_cell(
                            entry.is_dir.then(|| self.expanded.contains(&entry.path)),
                            folder_icons,
                        ))
                        .children(entry_icon(entry, self.expanded.contains(&entry.path)))
                        .child(input_box(&edit.input, edit.error.is_some()))
                        .into_any_element()
                    }
                    Row::Entry { entry, .. } => {
                        let selected = self.selected.as_ref() == Some(&entry.path);
                        let arrow = entry.is_dir.then(|| self.expanded.contains(&entry.path));
                        let mark = self.marks.as_ref().and_then(|m| m.get(&entry.path));
                        let menu_entry = entry.clone();
                        let in_drop = drop_dir.as_ref().is_some_and(|d| entry.path.starts_with(d));
                        let dragged = DraggedEntry {
                            path: entry.path.clone(),
                            is_dir: entry.is_dir,
                            name: entry.name.clone(),
                        };
                        base.list_row(selected)
                            .when(in_drop, |d| d.bg(theme::list_drop()))
                            .when(cut.as_ref() == Some(&entry.path), |d| d.opacity(0.5))
                            .on_drag(dragged, |dragged, _, _, cx| {
                                drag::preview(dragged.name.clone(), cx)
                            })
                            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                                this.click(ix, event.click_count() >= 2, window, cx)
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.open_menu(
                                        Some(Entry::clone(&menu_entry)),
                                        event.position,
                                        window,
                                        cx,
                                    );
                                }),
                            )
                            .children(arrow_cell(arrow, folder_icons))
                            .children(entry_icon(entry, self.expanded.contains(&entry.path)))
                            .when_some(mark, |d, mark| d.text_color(mark.color()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .child(entry.name.clone()),
                            )
                            .when_some(mark, |d, mark| {
                                d.child(if entry.is_dir {
                                    svg()
                                        .path(Icon::Dot.path())
                                        .size(scaled(12.))
                                        .flex_none()
                                        .text_color(mark.color())
                                        .into_any_element()
                                } else {
                                    div()
                                        .flex_none()
                                        .text_size(scaled(12.))
                                        .child(mark.letter())
                                        .into_any_element()
                                })
                            })
                            .into_any_element()
                    }
                })
            })
            .collect()
    }

    fn header_button(
        id: &'static str,
        icon: Icon,
        tip: &'static str,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        ui::icon_button(id, icon, tip).on_click(cx.listener(
            move |this, _: &ClickEvent, window, cx| {
                // Not a click on the header the button is in.
                cx.stop_propagation();
                on_click(this, window, cx)
            },
        ))
    }
}

/// The arrow of a folder that is open or not. For a file, the room of one if `spacer`:
/// without folder icons, a file's icon goes where a folder's arrow is.
fn arrow_cell(folder: Option<bool>, spacer: bool) -> Option<gpui::Div> {
    (spacer || folder.is_some()).then(|| {
        div()
            .flex_none()
            .size(scaled(ARROW))
            .when_some(folder, |d, open| d.child(chevron(open)))
    })
}

impl Render for FileTree {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.root_name();
        let folded = self.folded;
        let error = self.editing.as_ref().and_then(|e| e.error.clone());
        div()
            .key_context("Explorer")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &FocusNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &FocusPrevious, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(Self::expand))
            .on_action(cx.listener(Self::collapse))
            .on_action(cx.listener(Self::open))
            .on_action(cx.listener(Self::rename))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::accept_input))
            .on_action(cx.listener(Self::cancel_input))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| {
                let entry = this.selected_entry();
                this.copy_path(entry.as_ref(), false, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyRelativePath, _, cx| {
                let entry = this.selected_entry();
                this.copy_path(entry.as_ref(), true, cx)
            }))
            .on_action(cx.listener(|this, _: &RevealInOs, _, cx| {
                let entry = this.selected_entry();
                this.reveal(entry.as_ref(), cx)
            }))
            .on_action(cx.listener(|this, _: &CutFile, _, cx| {
                let entry = this.selected_entry();
                this.set_clipboard(entry, true, cx)
            }))
            .on_action(cx.listener(|this, _: &CopyFile, _, cx| {
                let entry = this.selected_entry();
                this.set_clipboard(entry, false, cx)
            }))
            .on_action(cx.listener(|this, _: &PasteFile, _, cx| {
                if this.editing.is_none() {
                    let entry = this.selected_entry();
                    this.paste(entry, cx)
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel_background())
            .child(
                div().flex_none().group("explorer-header").child(
                    ui::section_header("explorer-header", header, !folded)
                        .child(
                            div()
                                .flex()
                                .flex_none()
                                .gap(scaled(2.))
                                .invisible()
                                .group_hover("explorer-header", |d| d.visible())
                                .child(Self::header_button(
                                    "explorer-new-file",
                                    Icon::NewFile,
                                    "New File…",
                                    cx,
                                    |this, window, cx| this.start_new(None, false, window, cx),
                                ))
                                .child(Self::header_button(
                                    "explorer-new-folder",
                                    Icon::NewFolder,
                                    "New Folder…",
                                    cx,
                                    |this, window, cx| this.start_new(None, true, window, cx),
                                ))
                                .child(Self::header_button(
                                    "explorer-refresh",
                                    Icon::Refresh,
                                    "Refresh Explorer",
                                    cx,
                                    |this, _, cx| this.refresh_all(cx),
                                ))
                                .child(Self::header_button(
                                    "explorer-collapse",
                                    Icon::CollapseAll,
                                    "Collapse Folders in Explorer",
                                    cx,
                                    |this, _, cx| this.collapse_all(cx),
                                )),
                        )
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.folded = !this.folded;
                            cx.notify();
                        })),
                ),
            )
            .when_some(error, |d, error| {
                d.child(
                    div()
                        .mx_2()
                        .mb_1()
                        .px_2()
                        .py_1()
                        .rounded_sm()
                        .text_size(scaled(12.))
                        .bg(theme::diff_removed())
                        .text_color(theme::foreground())
                        .child(error),
                )
            })
            .when(!folded, |d| {
                d.child(
                    div()
                        .id("explorer-body")
                        .flex_1()
                        .min_h_0()
                        .when(
                            cx.has_active_drag() && self.drop_target.as_ref() == Some(&self.root),
                            |d| d.bg(theme::list_drop()),
                        )
                        .on_drag_move(cx.listener(
                            |this, event: &DragMoveEvent<DraggedEntry>, window, cx| {
                                let copy = drag::copy_modifier(&event.event.modifiers);
                                let target = this
                                    .drop_dir_at(event.event.position, event.bounds, window)
                                    .filter(|dir| Self::can_drop(event.drag(cx), dir, copy));
                                this.set_drop_target(target, cx);
                            },
                        ))
                        .on_drag_move(cx.listener(
                            |this, event: &DragMoveEvent<ExternalPaths>, window, cx| {
                                let target =
                                    this.drop_dir_at(event.event.position, event.bounds, window);
                                this.set_drop_target(target, cx);
                            },
                        ))
                        .on_drop(cx.listener(|this, dragged: &DraggedEntry, window, cx| {
                            this.drop_entry(dragged, window, cx)
                        }))
                        .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                            this.drop_external(paths, cx)
                        }))
                        // Right-click below the rows: New File / New Folder in the root.
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(|this, event: &MouseDownEvent, window, cx| {
                                this.open_menu(None, event.position, window, cx)
                            }),
                        )
                        .child(
                            ui::inset(uniform_list(
                                "file-tree",
                                self.rows.len(),
                                cx.processor(|this, range: Range<usize>, _window, cx| {
                                    this.render_rows(range, cx)
                                }),
                            ))
                            .track_scroll(&self.scroll)
                            .size_full(),
                        ),
                )
            })
            .when_some(self.menu.as_ref(), |d, menu| {
                let position = menu.position;
                d.child(
                    deferred(
                        anchored()
                            .position(position)
                            .snap_to_window()
                            .child(ui::over_pages(self.render_menu(menu, cx))),
                    )
                    .with_priority(1),
                )
            })
    }
}

/// Our own icons have none for folders.
fn entry_icon(entry: &Entry, open: bool) -> Option<gpui::AnyElement> {
    match entry.is_dir {
        true => ui::folder_icon(&entry.name, open),
        false => Some(entry.icon.themed(&entry.name)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_come_first_then_names_ignoring_case() {
        let dir = std::env::temp_dir().join(format!("knurl-tree-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for sub in ["b-dir", "A-dir", ".git"] {
            std::fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for file in ["c.txt", "B.txt", "a.txt"] {
            std::fs::write(dir.join(file), "").unwrap();
        }
        let names: Vec<String> = read_dir(&dir).iter().map(|e| e.name.to_string()).collect();
        std::fs::remove_dir_all(&dir).unwrap();
        // Version-control folders are hidden.
        assert_eq!(names, ["A-dir", "b-dir", "a.txt", "B.txt", "c.txt"]);
    }

    #[test]
    fn drops_never_go_into_themselves() {
        let dragged = |path: &str, is_dir| DraggedEntry {
            path: PathBuf::from(path),
            is_dir,
            name: "x".into(),
        };
        let folder = dragged("/w/src", true);
        assert!(FileTree::can_drop(&folder, Path::new("/w/docs"), false));
        assert!(!FileTree::can_drop(&folder, Path::new("/w/src"), false));
        assert!(!FileTree::can_drop(
            &folder,
            Path::new("/w/src/inner"),
            true
        ));
        // A sibling whose name starts the same is not inside it.
        assert!(FileTree::can_drop(&folder, Path::new("/w/src2"), false));
        // Moving to the folder it is in does nothing; copying there makes a copy.
        let file = dragged("/w/src/main.rs", false);
        assert!(!FileTree::can_drop(&file, Path::new("/w/src"), false));
        assert!(FileTree::can_drop(&file, Path::new("/w/src"), true));
        assert!(FileTree::can_drop(&file, Path::new("/w"), false));
    }

    #[test]
    fn a_missing_folder_reads_as_empty() {
        assert!(read_dir(Path::new("this/folder/does/not/exist")).is_empty());
    }

    #[test]
    fn name_clashes_follow_the_file_system() {
        assert!(same_name("main.rs", "main.rs"));
        assert!(!same_name("main.rs", "lib.rs"));
        assert_eq!(
            same_name("Main.rs", "main.rs"),
            cfg!(any(windows, target_os = "macos"))
        );
    }
}
