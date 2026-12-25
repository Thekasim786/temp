//! The Problems view in the bottom panel (Ctrl+Shift+M): every error, warning and
//! note the language servers reported, grouped by file. Clicking one opens it.
//!
//! The list is rebuilt only when the problems change (the manager's generation
//! counter), never per frame, and only the visible rows are drawn. Rows in open files
//! read their current position from the buffer, so line numbers follow edits.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use editor::Severity;
use gpui::{
    App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, KeyDownEvent, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*, svg,
    uniform_list,
};
use ui::Icon;
use ui::Row as _;
use ui::theme::{self, scaled};

use crate::language_servers::{LanguageServers, Problem, ProblemAt};
use crate::panel_tabs::{PanelView, SwitchView, view_tabs};

const ROW_HEIGHT: f32 = 22.;

pub enum ProblemsEvent {
    /// Show this problem in an editor.
    Open { path: PathBuf, at: ProblemAt },
    /// Hide the panel (its close button, or Escape).
    Hide,
}

struct FileEntry {
    path: PathBuf,
    name: SharedString,
    dir: SharedString,
    problems: Vec<Problem>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    File(usize),
    Problem(usize, usize),
}

pub struct ProblemsView {
    files: Vec<FileEntry>,
    /// Files whose problems are hidden; kept by path across rebuilds.
    collapsed: HashSet<PathBuf>,
    rows: Vec<Row>,
    selected: Option<usize>,
    counts: [usize; 3],
    left_out: usize,
    /// The manager's problems generation the list was built from.
    built: Option<u64>,
    /// Folder file paths are shown relative to.
    root: Option<PathBuf>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    _observe: Option<Subscription>,
}

impl EventEmitter<ProblemsEvent> for ProblemsView {}
impl EventEmitter<SwitchView> for ProblemsView {}

impl Focusable for ProblemsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ProblemsView {
    pub fn new(root: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        // Redraw when problems change; the list itself is rebuilt while drawing, so a
        // hidden panel does no work.
        let observe = LanguageServers::global(cx).map(|servers| {
            cx.observe(&servers, |this: &mut Self, servers, cx| {
                if this.built != Some(servers.read(cx).problems_generation()) {
                    cx.notify();
                }
            })
        });
        Self {
            files: Vec::new(),
            collapsed: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            counts: [0; 3],
            left_out: 0,
            built: None,
            root,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            _observe: observe,
        }
    }

    /// The open folder changed: names are shown relative to the new one.
    pub fn set_root(&mut self, root: Option<PathBuf>) {
        if self.root != root {
            self.root = root;
            self.built = None;
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// Lists the problems again if they changed since the last build.
    fn refresh(&mut self, cx: &App) {
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let servers = servers.read(cx);
        let generation = servers.problems_generation();
        if self.built == Some(generation) {
            return;
        }
        self.built = Some(generation);
        let selected_path = self
            .selected
            .and_then(|s| self.rows.get(s))
            .map(|row| match *row {
                Row::File(f) | Row::Problem(f, _) => self.files[f].path.clone(),
            });
        let snapshot = servers.problems(cx);
        self.counts = [0; 3];
        self.left_out = snapshot.left_out;
        self.files = snapshot
            .files
            .into_iter()
            .map(|f| {
                for p in &f.problems {
                    self.counts[severity_slot(p.severity)] += 1;
                }
                let (name, dir) = name_and_dir(&f.path, self.root.as_deref());
                FileEntry {
                    path: f.path,
                    name,
                    dir,
                    problems: f.problems,
                }
            })
            .collect();
        // Forget collapsed files that have no problems now.
        let files = &self.files;
        self.collapsed
            .retain(|p| files.iter().any(|f| &f.path == p));
        self.rebuild_rows();
        // Keep the selection on the same file when it is still listed.
        self.selected = selected_path.and_then(|path| {
            self.rows
                .iter()
                .position(|r| matches!(r, Row::File(f) if self.files[*f].path == path))
        });
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        for (f, file) in self.files.iter().enumerate() {
            self.rows.push(Row::File(f));
            if !self.collapsed.contains(&file.path) {
                self.rows
                    .extend((0..file.problems.len()).map(|p| Row::Problem(f, p)));
            }
        }
        if self.selected.is_some_and(|s| s >= self.rows.len()) {
            self.selected = None;
        }
    }

    fn toggle_file(&mut self, f: usize, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(f) else {
            return;
        };
        if !self.collapsed.remove(&file.path) {
            self.collapsed.insert(file.path.clone());
        }
        self.rebuild_rows();
        if let Some(row) = self.rows.iter().position(|r| *r == Row::File(f)) {
            self.selected = Some(row);
        }
        cx.notify();
    }

    /// Clicking or pressing Enter on a row: a file folds, a problem opens.
    fn activate_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.select(row, cx);
        match self.rows.get(row).copied() {
            Some(Row::File(f)) => self.toggle_file(f, cx),
            Some(Row::Problem(f, p)) => {
                let file = &self.files[f];
                cx.emit(ProblemsEvent::Open {
                    path: file.path.clone(),
                    at: file.problems[p].at.clone(),
                });
            }
            None => {}
        }
    }

    fn select(&mut self, row: usize, cx: &mut Context<Self>) {
        if row < self.rows.len() {
            self.selected = Some(row);
            self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
            cx.notify();
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform || k.modifiers.shift {
            return;
        }
        let last = self.rows.len().saturating_sub(1);
        let page = 10;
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
            ("left" | "right", Some(s)) => {
                // Fold or unfold the file the selected row belongs to.
                if let Some(&(Row::File(f) | Row::Problem(f, _))) = self.rows.get(s) {
                    let folded = self.collapsed.contains(&self.files[f].path);
                    if folded == (k.key == "right") {
                        self.toggle_file(f, cx);
                    } else if let Some(row) = self.rows.iter().position(|r| *r == Row::File(f)) {
                        self.select(row, cx);
                    }
                }
                cx.stop_propagation();
                return;
            }
            ("escape", _) => {
                cx.emit(ProblemsEvent::Hide);
                cx.stop_propagation();
                return;
            }
            _ => None,
        };
        if let Some(row) = target
            && !self.rows.is_empty()
        {
            self.select(row, cx);
            cx.stop_propagation();
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        range
            .filter_map(|ix| {
                let row = *self.rows.get(ix)?;
                let selected = self.selected == Some(ix);
                let base = div()
                    .id(("problem-row", ix))
                    .w_full()
                    .h(scaled(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .list_row(selected)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        this.activate_row(ix, cx);
                    }));
                Some(match row {
                    Row::File(f) => {
                        let file = &self.files[f];
                        let folded = self.collapsed.contains(&file.path);
                        base.pl_2()
                            .child(ui::chevron(!folded))
                            .child(div().flex_none().child(file.name.clone()))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .text_size(scaled(12.))
                                    .text_color(theme::muted_foreground())
                                    .child(file.dir.clone()),
                            )
                            .child(ui::count_badge(file.problems.len().to_string()))
                            .into_any_element()
                    }
                    Row::Problem(f, p) => {
                        let problem = &self.files[f].problems[p];
                        let (line, col) = position(&problem.at, cx);
                        let origin = match (&problem.source, &problem.code) {
                            (Some(s), Some(c)) => Some(format!("{s}({c})")),
                            (Some(s), None) => Some(s.to_string()),
                            (None, Some(c)) => Some(c.to_string()),
                            (None, None) => None,
                        };
                        let (icon, color) = severity_icon(problem.severity);
                        base.pl(scaled(28.))
                            .child(
                                svg()
                                    .flex_none()
                                    .size(scaled(14.))
                                    .path(icon.path())
                                    .text_color(color),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .text_color(theme::foreground())
                                    .child(problem.message.clone()),
                            )
                            .when_some(origin, |d, origin| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .text_color(theme::muted_foreground())
                                        .child(origin),
                                )
                            })
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(theme::muted_foreground())
                                    .child(format!("[Ln {}, Col {}]", line + 1, col + 1)),
                            )
                            .into_any_element()
                    }
                })
            })
            .collect()
    }

    fn summary(&self) -> String {
        let [errors, warnings, infos] = self.counts;
        let mut parts = Vec::new();
        for (n, one, many) in [
            (errors, "error", "errors"),
            (warnings, "warning", "warnings"),
            (infos, "note", "notes"),
        ] {
            if n > 0 {
                parts.push(format!("{n} {}", if n == 1 { one } else { many }));
            }
        }
        let mut text = parts.join(", ");
        if self.left_out > 0 {
            text.push_str(&format!(" (and {} more not listed)", self.left_out));
        }
        text
    }

    fn icon_button(
        id: &'static str,
        icon: Icon,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .p(scaled(3.))
            .rounded_sm()
            .cursor_pointer()
            .hover(|d| d.bg(theme::list_hover()))
            .on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| on_click(this, window, cx)),
            )
            .child(
                svg()
                    .path(icon.path())
                    .size(scaled(16.))
                    .text_color(theme::foreground()),
            )
    }
}

/// Where a problem is now (0-based line and char column).
fn position(at: &ProblemAt, cx: &App) -> (usize, usize) {
    match at {
        ProblemAt::Open {
            buffer,
            index,
            line,
            col,
        } => buffer
            .upgrade()
            .and_then(|b| {
                let b = b.read(cx);
                let rope = &b.doc().rope;
                let start = b
                    .diagnostics()
                    .get(*index)?
                    .range
                    .start
                    .min(rope.len_chars());
                let l = rope.char_to_line(start);
                Some((l, start - rope.line_to_char(l)))
            })
            .unwrap_or((*line, *col)),
        ProblemAt::Closed { range, .. } => {
            (range.start.line as usize, range.start.character as usize)
        }
    }
}

fn severity_slot(severity: Severity) -> usize {
    match severity {
        Severity::Error => 0,
        Severity::Warning => 1,
        Severity::Information | Severity::Hint => 2,
    }
}

fn severity_icon(severity: Severity) -> (Icon, gpui::Rgba) {
    match severity {
        Severity::Error => (Icon::Error, theme::error_foreground()),
        Severity::Warning => (Icon::Warning, theme::warning_foreground()),
        Severity::Information | Severity::Hint => (Icon::Info, theme::info_foreground()),
    }
}

/// A file's name, and its folder relative to `root` (the full folder when outside it).
fn name_and_dir(path: &Path, root: Option<&Path>) -> (SharedString, SharedString) {
    let relative = root.and_then(|r| path.strip_prefix(r).ok()).unwrap_or(path);
    let name = relative
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = relative
        .parent()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    (name.into(), dir.into())
}

impl Render for ProblemsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.refresh(cx);
        let count = self.rows.len();
        let empty = self.files.is_empty();
        let summary = self.summary();
        let any = !self.files.is_empty();
        div()
            .track_focus(&self.focus_handle)
            .key_context("ProblemsPanel")
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel_background())
            .child(
                div()
                    .flex_none()
                    .h(scaled(35.))
                    .pl_4()
                    .pr_2()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(view_tabs(PanelView::Problems, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child(summary),
                    )
                    .when(any, |d| {
                        d.child(Self::icon_button(
                            "problems-collapse",
                            Icon::CollapseAll,
                            cx,
                            |this, _, cx| {
                                this.collapsed =
                                    this.files.iter().map(|f| f.path.clone()).collect();
                                this.rebuild_rows();
                                this.selected = None;
                                cx.notify();
                            },
                        ))
                    })
                    .child(Self::icon_button(
                        "problems-hide",
                        Icon::Close,
                        cx,
                        |_, _, cx| cx.emit(ProblemsEvent::Hide),
                    )),
            )
            .child(if empty {
                div()
                    .flex_1()
                    .px_4()
                    .py_2()
                    .text_size(scaled(12.))
                    .text_color(theme::muted_foreground())
                    .child(if LanguageServers::global(cx).is_some() {
                        "No problems have been detected in the workspace."
                    } else {
                        "Language servers are not available."
                    })
                    .into_any_element()
            } else {
                ui::inset(uniform_list(
                    "problems-list",
                    count,
                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                ))
                .track_scroll(&self.scroll)
                .flex_1()
                .into_any_element()
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_are_shown_relative_to_the_folder() {
        let root = Path::new("/work/app");
        let (name, dir) = name_and_dir(Path::new("/work/app/src/main.rs"), Some(root));
        assert_eq!((name.as_ref(), dir.as_ref()), ("main.rs", "src"));
        let (name, dir) = name_and_dir(Path::new("/work/app/lib.rs"), Some(root));
        assert_eq!((name.as_ref(), dir.as_ref()), ("lib.rs", ""));
        // Outside the folder: the full folder is shown.
        let (name, dir) = name_and_dir(Path::new("/other/x.rs"), Some(root));
        assert_eq!(name.as_ref(), "x.rs");
        assert_eq!(Path::new(dir.as_ref()), Path::new("/other"));
    }
}
