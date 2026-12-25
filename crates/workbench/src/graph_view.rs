//! The commit graph (Git: Show Commit Graph): every branch, remote branch and tag,
//! newest first, with the lines between commits drawn beside them.
//!
//! - Commits arrive a page at a time, as the list is scrolled near its end; the layout
//!   is extended per page ([`git::graph::Layout`]), never redone. Before a page is
//!   added, the refs are read again: if the repository moved meanwhile the page could
//!   overlap or skip commits, so the graph starts over instead.
//! - Only the visible rows are drawn. A row's lines come from its stored layout; the
//!   lane column is as wide as the widest row loaded (capped), so text lines up.
//! - Clicking a commit lists the files it changed (read in the background); clicking
//!   a file opens that change in the diff editor.
//! - When Source Control reads the repository again (a commit, a checkout, a fetch),
//!   the refs are checked the next time the graph is drawn, and it reloads if they
//!   changed. Nothing runs while the tab is not shown.

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;

use git::graph::{
    ChangedFile, Edge, GRAPH_PAGE, GraphCommit, GraphRef, GraphRow, Layout, MAX_GRAPH_COMMITS,
    RefKind,
};
use git::{Cancel, GitError, ops};
use gpui::{
    App, Bounds, ClickEvent, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable,
    KeyDownEvent, MouseButton, MouseDownEvent, PathBuilder, Pixels, ScrollStrategy, SharedString,
    Subscription, Task, UniformListScrollHandle, Window, canvas, div, point, prelude::*, px,
    uniform_list,
};
use ui::Row as _;
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use crate::source_control::{Compare, GraphSource, ScmEvent, SourceControl, short_oid};

const ROW_HEIGHT: f32 = 24.;
/// A lane's width, as a share of the row height.
const LANE_PER_ROW: f32 = 0.6;
/// Lanes drawn at most; a history this wide is cut at the right.
const MAX_DRAWN_LANES: u16 = 24;
/// Longest subject drawn (a commit's first line can be anything).
const MAX_SUBJECT_CHARS: usize = 300;

pub enum GraphEvent {
    /// Show what changed in this file.
    OpenChange(PathBuf, Compare),
    Message(String),
    /// Offer what can be done with this commit (copy its id, make a branch there).
    CommitMenu {
        oid: String,
        subject: String,
    },
}

enum Files {
    Loading,
    Loaded(Vec<ChangedFile>, /* cut short */ bool),
    Failed(SharedString),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    Commit(usize),
    /// A file the expanded commit changed.
    File(usize, usize),
    /// Loading, an error, or "more files".
    Note(usize),
    /// The end of the list: more loading, or why there is no more.
    End,
}

#[derive(Clone, PartialEq, Eq)]
enum Load {
    /// More commits can be read.
    More,
    Loading,
    /// Every commit (or the most shown) is loaded.
    Done,
    Failed(SharedString),
}

pub struct GraphView {
    scm: Entity<SourceControl>,
    source: Option<GraphSource>,
    commits: Vec<GraphCommit>,
    graph: Vec<GraphRow>,
    layout: Layout,
    refs: HashMap<String, Vec<GraphRef>>,
    /// Lanes the graph column has room for.
    lanes: u16,
    load: Load,
    load_task: Option<Task<()>>,
    cancel: Cancel,
    expanded: Option<(usize, Files)>,
    files_task: Option<Task<()>>,
    files_cancel: Cancel,
    rows: Vec<Row>,
    selected: Option<usize>,
    /// "Now" for relative dates, set when the graph is read, so they hold still.
    now: i64,
    /// The repository may have moved: check the refs when next drawn.
    stale: bool,
    check_task: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _subscription: Subscription,
}

impl EventEmitter<GraphEvent> for GraphView {}

impl Focusable for GraphView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl GraphView {
    pub fn new(scm: Entity<SourceControl>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&scm, |this, _, event, cx| {
            if matches!(event, ScmEvent::Refreshed) {
                this.stale = true;
                cx.notify();
            }
        });
        let mut view = Self {
            scm,
            source: None,
            commits: Vec::new(),
            graph: Vec::new(),
            layout: Layout::default(),
            refs: HashMap::new(),
            lanes: 1,
            load: Load::Loading,
            load_task: None,
            cancel: Cancel::default(),
            expanded: None,
            files_task: None,
            files_cancel: Cancel::default(),
            rows: Vec::new(),
            selected: None,
            now: now(),
            stale: false,
            check_task: None,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _subscription: subscription,
        };
        view.reload(cx);
        view
    }

    /// Reads the graph again from the newest commit.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.cancel.cancel();
        self.cancel = Cancel::default();
        self.check_task = None;
        self.stale = false;
        let source = match self.scm.read(cx).graph_source() {
            Ok(source) => source,
            Err(reason) => {
                self.clear();
                self.source = None;
                self.load = Load::Failed(reason.into());
                self.rebuild_rows();
                cx.notify();
                return;
            }
        };
        self.load = Load::Loading;
        let cancel = self.cancel.clone();
        let read = source.clone();
        let task = cx.background_spawn(async move {
            let refs = ops::graph_refs(&read.git, &read.root)?;
            let page = ops::graph_page(&read.git, &read.root, 0, GRAPH_PAGE, &cancel)?;
            Ok::<_, GitError>((refs, page))
        });
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((refs, page)) => {
                        // The selection and the open commit stay if still listed.
                        let selected = this.selected_oid();
                        let expanded = this
                            .expanded
                            .as_ref()
                            .and_then(|(i, _)| this.commits.get(*i))
                            .map(|c| c.oid.clone());
                        this.clear();
                        this.now = now();
                        this.source = Some(source);
                        this.refs = refs;
                        this.append(page);
                        this.rebuild_rows();
                        if let Some(oid) = expanded
                            && let Some(i) = this.commits.iter().position(|c| c.oid == oid)
                        {
                            this.expand(i, cx);
                        }
                        this.selected = selected.and_then(|oid| {
                            this.rows.iter().position(
                                |r| matches!(r, Row::Commit(i) if this.commits[*i].oid == oid),
                            )
                        });
                    }
                    Err(GitError::Cancelled) => return,
                    Err(err) => {
                        this.clear();
                        this.load =
                            Load::Failed(format!("The history could not be read: {err}").into());
                        this.rebuild_rows();
                    }
                }
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn clear(&mut self) {
        self.commits.clear();
        self.graph.clear();
        self.layout = Layout::default();
        self.refs.clear();
        self.lanes = 1;
        self.expanded = None;
        self.files_task = None;
        self.files_cancel.cancel();
        self.selected = None;
    }

    /// Adds a page of commits and lays them out.
    fn append(&mut self, page: Vec<GraphCommit>) {
        let full = page.len() == GRAPH_PAGE;
        for commit in page {
            if self.commits.len() == MAX_GRAPH_COMMITS {
                break;
            }
            let row = self.layout.push(&commit);
            self.lanes = self.lanes.max(row.width.min(MAX_DRAWN_LANES));
            self.graph.push(row);
            self.commits.push(commit);
        }
        self.load = if full && self.commits.len() < MAX_GRAPH_COMMITS {
            Load::More
        } else {
            Load::Done
        };
    }

    /// Reads the next page, unless the repository moved since the first one.
    fn load_more(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source.clone() else {
            return;
        };
        if self.load != Load::More {
            return;
        }
        self.load = Load::Loading;
        let skip = self.commits.len();
        let cancel = self.cancel.clone();
        let task = cx.background_spawn(async move {
            let refs = ops::graph_refs(&source.git, &source.root)?;
            let page = ops::graph_page(&source.git, &source.root, skip, GRAPH_PAGE, &cancel)?;
            Ok::<_, GitError>((refs, page))
        });
        self.load_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok((refs, page)) if refs == this.refs => {
                        this.append(page);
                        this.rebuild_rows();
                    }
                    // Commits were added or moved: the pages no longer line up.
                    Ok(_) => return this.reload(cx),
                    Err(GitError::Cancelled) => return,
                    Err(err) => {
                        this.load =
                            Load::Failed(format!("More history could not be read: {err}").into());
                        this.rebuild_rows();
                    }
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// After Source Control read the repository again: reloads if HEAD or a ref moved.
    fn check_refs(&mut self, cx: &mut Context<Self>) {
        self.stale = false;
        let source = self.scm.read(cx).graph_source();
        let (Ok(source), Some(old)) = (source, self.source.clone()) else {
            // It became available, or stopped being: read it again either way.
            return self.reload(cx);
        };
        if source.root != old.root || source.head != old.head || source.detached != old.detached {
            return self.reload(cx);
        }
        let task = cx.background_spawn(async move { ops::graph_refs(&source.git, &source.root) });
        self.check_task = Some(cx.spawn(async move |this, cx| {
            let refs = task.await;
            this.update(cx, |this, cx| {
                // Done: the next refresh checks again (now, if one came meanwhile).
                this.check_task = None;
                if refs.is_ok_and(|r| r != this.refs) {
                    this.reload(cx);
                } else if this.stale {
                    cx.notify();
                }
            })
            .ok();
        }));
    }

    fn selected_oid(&self) -> Option<String> {
        match self.rows.get(self.selected?)? {
            Row::Commit(i) | Row::File(i, _) | Row::Note(i) => {
                self.commits.get(*i).map(|c| c.oid.clone())
            }
            Row::End => None,
        }
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::with_capacity(self.commits.len() + 1);
        for i in 0..self.commits.len() {
            rows.push(Row::Commit(i));
            if let Some((e, files)) = &self.expanded
                && *e == i
            {
                match files {
                    Files::Loaded(list, cut) => {
                        rows.extend((0..list.len()).map(|k| Row::File(i, k)));
                        if *cut || list.is_empty() {
                            rows.push(Row::Note(i));
                        }
                    }
                    Files::Loading | Files::Failed(_) => rows.push(Row::Note(i)),
                }
            }
        }
        rows.push(Row::End);
        self.rows = rows;
    }

    /// Lists (or hides) the files commit `i` changed.
    fn toggle_expand(&mut self, i: usize, cx: &mut Context<Self>) {
        if self.expanded.as_ref().is_some_and(|(e, _)| *e == i) {
            self.expanded = None;
            self.files_cancel.cancel();
            self.files_task = None;
            self.rebuild_rows();
            cx.notify();
            return;
        }
        self.expand(i, cx);
    }

    fn expand(&mut self, i: usize, cx: &mut Context<Self>) {
        let (Some(source), Some(commit)) = (self.source.clone(), self.commits.get(i)) else {
            return;
        };
        self.files_cancel.cancel();
        self.files_cancel = Cancel::default();
        let cancel = self.files_cancel.clone();
        let oid = commit.oid.clone();
        let parent = commit.parents.first().cloned();
        self.expanded = Some((i, Files::Loading));
        self.rebuild_rows();
        let task = cx.background_spawn(async move {
            ops::commit_files(&source.git, &source.root, &oid, parent.as_deref(), &cancel)
        });
        self.files_task = Some(cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                let Some((e, files)) = &mut this.expanded else {
                    return;
                };
                if *e != i {
                    return;
                }
                *files = match result {
                    Ok((list, cut)) => Files::Loaded(list, cut),
                    Err(GitError::Cancelled) => return,
                    Err(err) => {
                        Files::Failed(format!("The changes could not be read: {err}").into())
                    }
                };
                this.rebuild_rows();
                cx.notify();
            })
            .ok();
        }));
        cx.notify();
    }

    fn activate_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        self.selected = Some(ix);
        match self.rows.get(ix).copied() {
            Some(Row::Commit(i)) => self.toggle_expand(i, cx),
            Some(Row::File(i, k)) => self.open_file(i, k, cx),
            _ => {}
        }
        cx.notify();
    }

    /// Opens what commit `i` changed in its file `k`, beside the version before.
    fn open_file(&mut self, i: usize, k: usize, cx: &mut Context<Self>) {
        let (Some(commit), Some((_, Files::Loaded(files, _)))) =
            (self.commits.get(i), &self.expanded)
        else {
            return;
        };
        let Some(file) = files.get(k) else {
            return;
        };
        let parent = commit.parents.first().filter(|_| file.status != 'A');
        let before = parent.map(|p| (p.as_str(), file.old_path.as_ref().unwrap_or(&file.path)));
        match self
            .scm
            .read(cx)
            .commit_change(&commit.oid, before, &file.path)
        {
            Some((path, compare)) => cx.emit(GraphEvent::OpenChange(path, compare)),
            None => cx.emit(GraphEvent::Message(
                "This file's name can't be shown here.".into(),
            )),
        }
    }

    fn commit_menu(&mut self, i: usize, cx: &mut Context<Self>) {
        if let Some(c) = self.commits.get(i) {
            cx.emit(GraphEvent::CommitMenu {
                oid: c.oid.clone(),
                subject: c.subject.clone(),
            });
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if k.modifiers.control && !k.modifiers.alt && k.key == "c" {
            if let Some(oid) = self.selected_oid() {
                cx.write_to_clipboard(ClipboardItem::new_string(oid));
                cx.emit(GraphEvent::Message("Copied the commit id.".into()));
            }
            cx.stop_propagation();
            return;
        }
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform || k.modifiers.shift {
            return;
        }
        let last = self.rows.len().saturating_sub(1);
        let page = 20;
        let target = match (k.key.as_str(), self.selected) {
            ("down", None) | ("home", _) => Some(0),
            ("up", None) | ("end", _) => Some(last),
            ("down", Some(s)) => Some((s + 1).min(last)),
            ("up", Some(s)) => Some(s.saturating_sub(1)),
            ("pagedown", s) => Some((s.unwrap_or(0) + page).min(last)),
            ("pageup", s) => Some(s.unwrap_or(0).saturating_sub(page)),
            ("enter" | "space", Some(s)) => {
                self.activate_row(s, cx);
                cx.stop_propagation();
                return;
            }
            ("right", Some(s)) => {
                if let Some(Row::Commit(i)) = self.rows.get(s).copied()
                    && !self.expanded.as_ref().is_some_and(|(e, _)| *e == i)
                {
                    self.expand(i, cx);
                }
                cx.stop_propagation();
                return;
            }
            ("left", Some(s)) => {
                // Back to the commit whose files are listed, and close them.
                if let Some((e, _)) = &self.expanded {
                    let e = *e;
                    self.expanded = None;
                    self.rebuild_rows();
                    let ix = self.rows.iter().position(|r| *r == Row::Commit(e));
                    self.selected = ix.or(Some(s.min(self.rows.len() - 1)));
                    if let Some(ix) = self.selected {
                        self.scroll.scroll_to_item(ix, ScrollStrategy::Center);
                    }
                    cx.notify();
                }
                cx.stop_propagation();
                return;
            }
            _ => None,
        };
        if let Some(t) = target {
            self.selected = Some(t);
            self.scroll.scroll_to_item(t, ScrollStrategy::Center);
            cx.stop_propagation();
            cx.notify();
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        // Near the end: read the next page.
        if range.end + 50 >= self.rows.len() && self.load == Load::More {
            self.load_more(cx);
        }
        let head = self.source.as_ref().and_then(|s| s.head.clone());
        let detached = self.source.as_ref().is_some_and(|s| s.detached);
        let lanes = self.lanes;
        range
            .filter_map(|ix| {
                let row = *self.rows.get(ix)?;
                let selected = self.selected == Some(ix);
                let base = div()
                    .id(("graph-row", ix))
                    .w_full()
                    .h(scaled(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .gap_2()
                    .pr_3()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .list_row(selected);
                Some(match row {
                    Row::Commit(i) => {
                        let commit = &self.commits[i];
                        let is_head = head.as_deref() == Some(commit.oid.as_str());
                        let mut labels: Vec<(SharedString, RefKind)> = Vec::new();
                        if is_head && detached {
                            labels.push(("HEAD".into(), RefKind::Head));
                        }
                        labels.extend(
                            self.refs
                                .get(&commit.oid)
                                .into_iter()
                                .flatten()
                                .take(6)
                                .map(|r| (r.name.clone().into(), r.kind)),
                        );
                        let subject: String =
                            commit.subject.chars().take(MAX_SUBJECT_CHARS).collect();
                        base.cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                window.focus(&this.focus_handle, cx);
                                this.activate_row(ix, cx);
                            }))
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                    window.focus(&this.focus_handle, cx);
                                    this.selected = Some(ix);
                                    this.commit_menu(i, cx);
                                    cx.notify();
                                }),
                            )
                            .child(graph_cell(
                                Cell::Commit(self.graph[i].clone(), is_head),
                                lanes,
                            ))
                            .children(labels.into_iter().map(|(name, kind)| ref_label(name, kind)))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .when(is_head, |d| d.font_weight(gpui::FontWeight::SEMIBOLD))
                                    .child(subject),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(scaled(140.))
                                    .text_ellipsis()
                                    .text_color(theme::muted_foreground())
                                    .child(commit.author.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(scaled(110.))
                                    .text_ellipsis()
                                    .text_color(theme::muted_foreground())
                                    .child(git::history::relative_time(commit.time, self.now)),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(scaled(64.))
                                    .font_family(theme::FONT_FAMILY)
                                    .text_size(scaled(12.))
                                    .text_color(theme::muted_foreground())
                                    .child(short_oid(&commit.oid).to_string()),
                            )
                            .into_any_element()
                    }
                    Row::File(i, k) => {
                        let Some((_, Files::Loaded(files, _))) = &self.expanded else {
                            return None;
                        };
                        let file = files.get(k)?;
                        let path = file.path.display();
                        let (dir, name) = match path.rsplit_once('/') {
                            Some((d, n)) => (d.to_string(), n.to_string()),
                            None => (String::new(), path.clone()),
                        };
                        let note = file
                            .old_path
                            .as_ref()
                            .map(|o| format!("from {}", o.display()))
                            .unwrap_or(dir);
                        base.cursor_pointer()
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                window.focus(&this.focus_handle, cx);
                                this.activate_row(ix, cx);
                            }))
                            .child(graph_cell(Cell::Lines(self.graph[i].continuing()), lanes))
                            .child(
                                div()
                                    .flex_none()
                                    .w(scaled(14.))
                                    .text_color(status_color(file.status))
                                    .child(file.status.to_string()),
                            )
                            .child(div().flex_none().child(name))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .text_size(scaled(12.))
                                    .text_color(theme::muted_foreground())
                                    .child(note),
                            )
                            .into_any_element()
                    }
                    Row::Note(i) => {
                        let text: SharedString = match &self.expanded {
                            Some((_, Files::Loading)) => "Reading the changes…".into(),
                            Some((_, Files::Failed(err))) => err.clone(),
                            Some((_, Files::Loaded(list, _))) if list.is_empty() => {
                                "No file changed (compared with the first parent).".into()
                            }
                            Some((_, Files::Loaded(..))) => format!(
                                "Only the first {} files are listed.",
                                git::graph::MAX_COMMIT_FILES
                            )
                            .into(),
                            None => return None,
                        };
                        base.child(graph_cell(Cell::Lines(self.graph[i].continuing()), lanes))
                            .child(
                                div()
                                    .text_size(scaled(12.))
                                    .text_color(theme::muted_foreground())
                                    .child(text),
                            )
                            .into_any_element()
                    }
                    Row::End => {
                        let text: SharedString = match &self.load {
                            Load::Loading if self.commits.is_empty() => {
                                "Reading the history…".into()
                            }
                            Load::Loading | Load::More => "Reading more commits…".into(),
                            Load::Failed(err) => err.clone(),
                            Load::Done if self.commits.len() == MAX_GRAPH_COMMITS => {
                                format!("Showing the newest {MAX_GRAPH_COMMITS} commits.").into()
                            }
                            Load::Done => return None,
                        };
                        base.pl_3()
                            .text_size(scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child(text)
                            .into_any_element()
                    }
                })
            })
            .collect()
    }
}

impl Render for GraphView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.stale && self.check_task.is_none() && self.load != Load::Loading {
            self.check_refs(cx);
        }
        let count = self.commits.len();
        let summary: SharedString = match &self.load {
            Load::Failed(_) if count == 0 => "".into(),
            Load::Loading if count == 0 => "".into(),
            Load::More | Load::Loading => format!("{count} commits so far").into(),
            _ => format!("{count} commits").into(),
        };
        let branch: SharedString = self
            .source
            .as_ref()
            .and_then(|s| s.root.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
            .into();
        div()
            .key_context("CommitGraph")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::background())
            .font_family(theme::UI_FONT_FAMILY)
            .text_size(scaled(13.))
            .child(
                div()
                    .flex_none()
                    .h(scaled(32.))
                    .px_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(theme::border())
                    .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(branch))
                    .child(
                        div()
                            .text_size(scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child(summary),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .text_size(scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child("Click a commit for its files · right-click for more"),
                    )
                    .child(
                        icon_button("graph-refresh", Icon::Refresh, "Refresh")
                            .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.reload(cx))),
                    ),
            )
            .child(
                ui::inset(uniform_list(
                    "commit-graph",
                    self.rows.len(),
                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                ))
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

fn status_color(status: char) -> gpui::Rgba {
    match status {
        'A' => theme::git_added(),
        'D' => theme::git_deleted(),
        'R' | 'C' => theme::git_renamed(),
        _ => theme::git_modified(),
    }
}

fn ref_label(name: SharedString, kind: RefKind) -> impl IntoElement {
    let color = match kind {
        RefKind::Head | RefKind::Branch => theme::graph_branch(),
        RefKind::Remote => theme::graph_remote(),
        RefKind::Tag => theme::graph_tag(),
    };
    div()
        .flex_none()
        .max_w(scaled(180.))
        .px(scaled(6.))
        .h(scaled(17.))
        .flex()
        .items_center()
        .rounded(scaled(9.))
        .border_1()
        .border_color(color)
        .text_size(scaled(11.))
        .text_color(color)
        .when(kind == RefKind::Head, |d| {
            d.font_weight(gpui::FontWeight::BOLD)
        })
        .child(div().text_ellipsis().child(name))
}

enum Cell {
    /// A commit's row: its lines and dot; whether it is HEAD.
    Commit(GraphRow, bool),
    /// Other rows: the lanes going past, as (column, color).
    Lines(Vec<(u16, u16)>),
}

/// The graph column of one row.
fn graph_cell(cell: Cell, lanes: u16) -> impl IntoElement {
    let lanes = lanes.max(1);
    canvas(
        |_, _, _| {},
        move |bounds: Bounds<Pixels>, _, window, _| {
            let h = bounds.size.height;
            let lane_w = h * LANE_PER_ROW;
            let x = |lane: u16| bounds.origin.x + lane_w * (f32::from(lane) + 0.5) + px(4.);
            let top = bounds.origin.y;
            let mid = top + h / 2.;
            let bottom = top + h;
            let stroke = (h * 0.07).max(px(1.25));
            let line = |from: gpui::Point<Pixels>,
                        to: gpui::Point<Pixels>,
                        bend: bool,
                        color: u16,
                        window: &mut Window| {
                let mut path = PathBuilder::stroke(stroke);
                path.move_to(from);
                if bend && from.x != to.x {
                    // Down (or across) first, then into place.
                    if to.y > from.y && from.y == mid {
                        let c = point(to.x, mid);
                        path.cubic_bezier_to(to, c, c);
                    } else {
                        let c = point(from.x, to.y);
                        path.cubic_bezier_to(to, c, c);
                    }
                } else {
                    path.line_to(to);
                }
                if let Ok(path) = path.build() {
                    window.paint_path(path, theme::graph_lane(color));
                }
            };
            match cell {
                Cell::Lines(list) => {
                    for (lane, color) in list.into_iter().filter(|l| l.0 < lanes) {
                        line(
                            point(x(lane), top),
                            point(x(lane), bottom),
                            false,
                            color,
                            window,
                        );
                    }
                }
                Cell::Commit(row, is_head) => {
                    for edge in &row.edges {
                        match *edge {
                            Edge::Through { lane, color } if lane < lanes => line(
                                point(x(lane), top),
                                point(x(lane), bottom),
                                false,
                                color,
                                window,
                            ),
                            Edge::Into { from, color } if from < lanes && row.lane < lanes => line(
                                point(x(from), top),
                                point(x(row.lane), mid),
                                true,
                                color,
                                window,
                            ),
                            Edge::Out { to, color } if to < lanes && row.lane < lanes => line(
                                point(x(row.lane), mid),
                                point(x(to), bottom),
                                true,
                                color,
                                window,
                            ),
                            _ => {}
                        }
                    }
                    if row.lane < lanes {
                        let r = h * 0.17;
                        let center = point(x(row.lane), mid);
                        let dot = Bounds::new(
                            point(center.x - r, center.y - r),
                            gpui::size(r * 2., r * 2.),
                        );
                        let color = theme::graph_lane(row.color);
                        if is_head {
                            // HEAD: a ring with the background inside.
                            window.paint_quad(
                                gpui::fill(dot, theme::background())
                                    .corner_radii(r)
                                    .border_widths(stroke)
                                    .border_color(color),
                            );
                        } else {
                            window.paint_quad(gpui::fill(dot, color).corner_radii(r));
                        }
                    }
                }
            }
        },
    )
    .flex_none()
    .h_full()
    .w(scaled(ROW_HEIGHT * LANE_PER_ROW * f32::from(lanes) + 8.))
}
