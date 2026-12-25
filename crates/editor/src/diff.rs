//! Git changes in the editor: the diff editor's decorations, going to the next or
//! previous change, the change peek (click a change bar), and reverting or staging
//! changes.
//!
//! The changes come from the buffer (compared with git's copy of the file in the
//! background). Reverting and staging need the comparison to describe the current
//! text exactly, so they wait for it when an edit is still being compared.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    AnyElement, App, Context, InteractiveElement, IntoElement, ParentElement, ScrollEvent,
    StatefulInteractiveElement, Styled, Window, anchored, deferred, div, point, prelude::*, px,
};
use text::line_diff::{self, ChangeKind, LineChange};
use text::ops::Edit;
use text::{Rope, Selection, Selections};
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use text::selection::map_through;

use crate::buffer::Buffer;
use crate::display_map::{Fold, LONG_LINE_CHARS, line_rows};
use crate::editor::{
    Editor, EditorEvent, NextChange, PreviousChange, RevertSelectedRanges, ShowNextChange,
    ShowPreviousChange, StageSelectedRanges, UnstageSelectedRanges,
};

/// Most old lines a change peek shows.
const PEEK_LINES: usize = 200;

/// How one side of the diff editor marks what changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DiffDecor {
    /// This side shows the older version, so its changes are removals.
    pub original: bool,
    /// Changed lines: char ranges from the start of the first line to the start of the
    /// line after the last, sorted.
    pub lines: Vec<Range<usize>>,
    /// Changed words inside those lines, char ranges, sorted.
    pub words: Vec<Range<usize>>,
    /// Removed lines drawn into the filler rows above a line (the inline diff view),
    /// sorted by place.
    pub removed: Vec<RemovedLines>,
    /// The document those lines are in.
    pub older: Option<Older>,
}

/// The older version, whose lines the inline diff view draws between the newer ones.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Older {
    pub buffer: gpui::Entity<Buffer>,
    /// The document version [`DiffDecor::removed`] and `words` describe: nothing is
    /// drawn from another.
    pub version: u64,
    /// Changed words in its lines, char ranges, sorted.
    pub words: Vec<Range<usize>>,
}

/// Lines another version had, drawn into the filler rows above a line of this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemovedLines {
    /// The char offset where the line they go above starts (moved with edits), or
    /// [`RemovedLines::AFTER_END`] for rows after the last line.
    pub at: usize,
    /// What each filler row shows.
    pub rows: Arc<[RemovedRow]>,
}

/// One filler row of the inline diff view.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemovedRow {
    /// Char columns `cols` of `line` in the older version, drawn `indent` columns in.
    Text {
        line: usize,
        cols: Range<usize>,
        indent: usize,
    },
    /// So many more lines were removed than are shown.
    More(usize),
}

/// The rows that show `lines` of `older` when lines wrap at `wrap` columns: `max` at
/// most, then one that counts the lines left out. Lines longer than
/// [`LONG_LINE_CHARS`] are cut there.
pub fn removed_rows(
    older: &Rope,
    lines: Range<usize>,
    wrap: Option<usize>,
    tab: usize,
    max: usize,
) -> Vec<RemovedRow> {
    let end = lines.end.min(older.len_lines());
    let mut rows = Vec::new();
    for line in lines.start..end {
        let split = line_rows(older, line, wrap, tab);
        for i in 0..split.count() {
            let cols = split.row(i);
            if i > 0 && cols.start >= LONG_LINE_CHARS {
                break;
            }
            // A line cut off here counts as left out.
            if rows.len() >= max {
                rows.push(RemovedRow::More(end - line));
                return rows;
            }
            rows.push(RemovedRow::Text {
                line,
                cols: cols.start..cols.end.min(LONG_LINE_CHARS),
                indent: if i > 0 { split.indent } else { 0 },
            });
        }
    }
    rows
}

impl RemovedLines {
    pub const AFTER_END: usize = usize::MAX;
}

/// Changes to put into git's copy of a file (the index), sent to Source Control.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageRequest {
    /// The copy the changes were compared with.
    pub base: Arc<str>,
    /// For each change, sorted: the lines of `base` it replaces and the new text.
    pub changes: Vec<(Range<usize>, String)>,
}

/// What can be done with a view's changes (from the change peek and the Stage,
/// Unstage and Revert Selected Ranges commands).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ChangeActions {
    /// A file's document: changes can be staged or reverted.
    #[default]
    StageOrRevert,
    /// Git's staged copy, compared with the last commit: changes can be unstaged.
    Unstage,
    /// Only looked at.
    None,
}

/// A note for each line, shown at the end of the cursor's line (who last changed
/// it, from Git blame). Kept small: one index per line into a few texts.
#[derive(Clone, Debug)]
pub struct LineNotes {
    /// The document version the notes describe; they show only while it is current.
    pub version: u64,
    /// For each line, its text in `texts` (`u32::MAX`: none).
    pub lines: Arc<[u32]>,
    /// Shown after the line.
    pub texts: Arc<[gpui::SharedString]>,
    /// A shorter form, for the status bar.
    pub short: Arc<[gpui::SharedString]>,
    /// Whether the note is drawn in the text (else only the status bar shows it).
    pub inline: bool,
}

/// The open change peek: the change whose region starts at `at` (a char offset that
/// moves with edits).
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChangePeek {
    pub at: usize,
}

impl Editor {
    /// Marks changed lines and words (one side of the diff editor), or stops with `None`.
    /// Folding is off while it is set, so the two sides stay lined up.
    pub fn set_diff_decor(&mut self, decor: Option<DiffDecor>, cx: &mut Context<Self>) {
        let rope = self.rope.clone();
        self.display.set_folding(&rope, decor.is_none());
        if self.diff != decor {
            self.diff = decor;
            cx.notify();
        }
    }

    /// How this view marks changes, if it is one side of a diff editor.
    pub fn diff_decor(&self) -> Option<&DiffDecor> {
        self.diff.as_ref()
    }

    /// Sets how this side of a diff is laid out so that it lines up with the other: the
    /// wrap width, the filler rows, and the unchanged lines hidden (sorted ranges, each
    /// with a line above it).
    pub fn set_diff_layout(
        &mut self,
        wrap: Option<usize>,
        spacers: Vec<(usize, u32)>,
        hidden: impl IntoIterator<Item = Range<usize>>,
        cx: &mut Context<Self>,
    ) {
        let rope = self.rope.clone();
        let folds = hidden
            .into_iter()
            .filter_map(|r| {
                Some(Fold {
                    start: r.start.checked_sub(1)?,
                    end: r.end.checked_sub(1)?,
                })
            })
            .collect();
        if self.display.set_layout(&rope, wrap, spacers, folds) {
            cx.notify();
        }
    }

    /// How many regions of unchanged lines are hidden (the user can open each).
    pub fn hidden_regions(&self) -> usize {
        self.display.folds().len()
    }

    /// Whether `lines` are hidden behind the line above them.
    pub fn hides(&self, lines: &Range<usize>) -> bool {
        lines.start.checked_sub(1).is_some_and(|start| {
            self.display
                .fold_at(start)
                .is_some_and(|f| f.end + 1 == lines.end)
        })
    }

    /// Whether a cursor is in one of `lines`.
    pub fn has_cursor_in(&self, lines: &Range<usize>) -> bool {
        self.sels
            .all()
            .iter()
            .any(|s| lines.contains(&self.rope.char_to_line(s.head)))
    }

    /// Columns that fit in this side of a diff, once it was drawn.
    pub fn diff_columns(&self) -> Option<usize> {
        self.diff_columns
    }

    /// Scrolls to `scroll` (the other side of a diff editor scrolled).
    pub fn follow_scroll(&mut self, scroll: gpui::Point<f32>, cx: &mut Context<Self>) {
        if (self.scroll.x - scroll.x).abs() > 0.5 || (self.scroll.y - scroll.y).abs() > 0.5 {
            self.scroll = scroll;
            self.painted_scroll = scroll;
            cx.notify();
        }
    }

    /// Tells what follows this view's scrolling that it moved: the other side of a diff
    /// editor, or a Markdown preview.
    pub(crate) fn scrolled(&mut self, cx: &mut Context<Self>) {
        if !self.single_line {
            cx.emit(EditorEvent::Scrolled);
        }
    }

    /// The first document line in view.
    pub fn top_line(&self) -> usize {
        let row = (self.scroll.y / self.line_height()).max(0.) as usize;
        self.display.line_at_row(&self.rope, row).0
    }

    /// Moves the diff marks and the peek along with edits.
    pub(crate) fn map_diff(&mut self, edits: &[Edit]) {
        if edits.is_empty() {
            return;
        }
        if let Some(diff) = &mut self.diff {
            line_diff::map_ranges(&mut diff.lines, edits);
            line_diff::map_ranges(&mut diff.words, edits);
            if !diff.removed.is_empty() {
                let mut places: Vec<Range<usize>> = diff
                    .removed
                    .iter()
                    .filter(|r| r.at != RemovedLines::AFTER_END)
                    .map(|r| r.at..r.at)
                    .collect();
                line_diff::map_ranges(&mut places, edits);
                for (r, place) in diff
                    .removed
                    .iter_mut()
                    .filter(|r| r.at != RemovedLines::AFTER_END)
                    .zip(places)
                {
                    r.at = place.start;
                }
            }
        }
        if let Some(peek) = &mut self.change_peek {
            let mut at = peek.at..peek.at;
            line_diff::map_ranges(std::slice::from_mut(&mut at), edits);
            peek.at = at.start;
        }
    }

    /// The compared changes, when they describe this view's text.
    fn changes<'a>(&self, cx: &'a App) -> &'a [LineChange] {
        let buffer = self.buffer().read(cx);
        if buffer.version() == self.version {
            buffer.line_changes()
        } else {
            &[]
        }
    }

    /// The change the peek shows, by index.
    fn peek_index(&self, changes: &[LineChange]) -> Option<usize> {
        let at = self.change_peek?.at;
        changes
            .iter()
            .position(|c| c.range.start == at)
            .or_else(|| {
                changes
                    .iter()
                    .position(|c| c.range.start <= at && at < c.range.end)
            })
    }

    /// Index of the change after (or before) the cursor's line, wrapping around, or
    /// after the one the peek shows.
    fn neighbor_change(&self, forward: bool, from_peek: bool, cx: &App) -> Option<usize> {
        let changes = self.changes(cx);
        if changes.is_empty() {
            return None;
        }
        let n = changes.len();
        if from_peek && let Some(i) = self.peek_index(changes) {
            return Some(if forward {
                (i + 1) % n
            } else {
                (i + n - 1) % n
            });
        }
        let rope = &self.rope;
        let line = rope.char_to_line(self.sels.primary().head);
        let start_line = |c: &LineChange| rope.char_to_line(c.range.start.min(rope.len_chars()));
        Some(if forward {
            changes
                .iter()
                .position(|c| start_line(c) > line)
                .unwrap_or(0)
        } else {
            changes
                .iter()
                .rposition(|c| start_line(c) < line)
                .unwrap_or(n - 1)
        })
    }

    fn go_to_change(
        &mut self,
        forward: bool,
        peek: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(index) = self.neighbor_change(forward, peek, cx) else {
            self.message = Some(if self.buffer().read(cx).diff_base().is_some() {
                "No changes.".into()
            } else {
                "This file has no changes to compare: it is not in a Git repository, or it is new."
                    .into()
            });
            self.change_peek = None;
            cx.notify();
            return;
        };
        let at = self.changes(cx)[index].range.start;
        if peek {
            self.change_peek = Some(ChangePeek { at });
        }
        let head = self
            .rope
            .line_to_char(self.rope.char_to_line(at.min(self.rope.len_chars())));
        self.set_selections(Selections::single(Selection::caret(head)), window, cx);
        self.center_cursor = true;
        cx.notify();
    }

    /// Goes to the next (or previous) change, as Alt+F5 does.
    pub fn go_to_neighbor_change(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_change(forward, false, window, cx);
    }

    fn next_change(&mut self, _: &NextChange, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_change(true, false, window, cx);
    }

    fn previous_change(&mut self, _: &PreviousChange, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_change(false, false, window, cx);
    }

    fn show_next_change(
        &mut self,
        _: &ShowNextChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let from_peek = self.change_peek.is_some();
        self.go_to_change(true, true, window, cx);
        if !from_peek {
            // Alt+F3 on a line inside a change shows that change first.
            self.peek_change_at_cursor(cx);
        }
    }

    fn show_previous_change(
        &mut self,
        _: &ShowPreviousChange,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_change(false, true, window, cx);
    }

    /// Opens the peek on the change the cursor's line is in, if any.
    fn peek_change_at_cursor(&mut self, cx: &mut Context<Self>) {
        let line = self.rope.char_to_line(self.sels.primary().head);
        let found = self
            .changes(cx)
            .iter()
            .find(|c| c.lines(&self.rope).contains(&line))
            .map(|c| c.range.start);
        if let Some(at) = found {
            self.change_peek = Some(ChangePeek { at });
            cx.notify();
        }
    }

    /// A click on a change bar: shows that change, or hides it if it is the one shown.
    pub(crate) fn toggle_change_peek(&mut self, at: usize, cx: &mut Context<Self>) {
        self.hide_popups(cx);
        self.change_peek = match self.change_peek {
            Some(peek) if peek.at == at => None,
            _ => Some(ChangePeek { at }),
        };
        cx.notify();
    }

    /// Closes the change peek. `true` if it was open.
    pub(crate) fn close_change_peek(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.change_peek.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    /// The changes the selections touch (whole changes), by index.
    fn changes_at_selections(&self, changes: &[LineChange]) -> Vec<usize> {
        let rope = &self.rope;
        let spans: Vec<(usize, usize)> = self
            .sels
            .all()
            .iter()
            .map(|s| {
                let r = s.range();
                let l0 = rope.char_to_line(r.start);
                let mut l1 = rope.char_to_line(r.end);
                // A selection ending at a line's start does not take that line.
                if r.end > r.start && l1 > l0 && rope.line_to_char(l1) == r.end {
                    l1 -= 1;
                }
                (l0, l1)
            })
            .collect();
        changes
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                let lines = c.lines(rope);
                spans.iter().any(|&(l0, l1)| {
                    if lines.is_empty() {
                        // Removed lines sit between `lines.start - 1` and `lines.start`.
                        l0 <= lines.start && lines.start <= l1 + 1
                    } else {
                        lines.start <= l1 && l0 < lines.end
                    }
                })
            })
            .map(|(i, _)| i)
            .collect()
    }

    /// Whether the changes can be acted on now; if the comparison is behind the text,
    /// starts it and says to try again.
    fn changes_ready(&mut self, cx: &mut Context<Self>) -> bool {
        let ready = {
            let buffer = self.buffer().read(cx);
            buffer.version() == self.version && buffer.changes_current()
        };
        if !ready {
            self.buffer().update(cx, |b, cx| b.compare_now(cx));
            self.message = Some("Still comparing with Git. Try again in a moment.".into());
            cx.notify();
        }
        ready
    }

    /// Puts the old lines back for changes `indices` (sorted), as one undo step.
    fn revert_changes(&mut self, indices: &[usize], window: &mut Window, cx: &mut Context<Self>) {
        if indices.is_empty() || !self.changes_ready(cx) {
            return;
        }
        let edits: Vec<Edit> = {
            let buffer = self.buffer().read(cx);
            let Some(base) = buffer.diff_base() else {
                return;
            };
            let changes = buffer.line_changes();
            indices
                .iter()
                .filter_map(|&i| changes.get(i))
                .map(|c| Edit::new(c.range.clone(), line_diff::lines_text(base, c.base.clone())))
                .collect()
        };
        let sels = map_through(&self.sels, &edits);
        self.change_peek = None;
        self.commit_edits_pub(&edits, sels, window, cx);
    }

    /// Asks Source Control to put changes `indices` (sorted) into git's copy.
    fn stage_changes(&mut self, indices: &[usize], cx: &mut Context<Self>) {
        if indices.is_empty() || !self.changes_ready(cx) {
            return;
        }
        let request = {
            let buffer = self.buffer().read(cx);
            let Some(base) = buffer.diff_base().cloned() else {
                return;
            };
            let changes = buffer.line_changes();
            let rope = &self.rope;
            StageRequest {
                base,
                changes: indices
                    .iter()
                    .filter_map(|&i| changes.get(i))
                    .map(|c| (c.base.clone(), rope.slice(c.range.clone()).to_string()))
                    .collect(),
            }
        };
        cx.emit(EditorEvent::Stage(request));
    }

    fn revert_selected_ranges(
        &mut self,
        _: &RevertSelectedRanges,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let indices = self.changes_at_selections(self.changes(cx));
        if indices.is_empty() {
            self.message = Some("No changes at the selection to revert.".into());
            cx.notify();
            return;
        }
        self.revert_changes(&indices, window, cx);
    }

    fn stage_selected_ranges(
        &mut self,
        _: &StageSelectedRanges,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.change_actions != ChangeActions::StageOrRevert {
            self.message = Some("These changes are already staged.".into());
            cx.notify();
            return;
        }
        let indices = self.changes_at_selections(self.changes(cx));
        if indices.is_empty() {
            self.message = Some("No changes at the selection to stage.".into());
            cx.notify();
            return;
        }
        self.stage_changes(&indices, cx);
    }

    /// Asks Source Control to take changes `indices` (sorted) out of git's staged copy,
    /// which this view shows.
    fn unstage_changes(&mut self, indices: &[usize], cx: &mut Context<Self>) {
        if indices.is_empty() || !self.changes_ready(cx) {
            return;
        }
        let request = {
            let buffer = self.buffer().read(cx);
            let Some(committed) = buffer.diff_base() else {
                return;
            };
            let changes = buffer.line_changes();
            let rope = &self.rope;
            StageRequest {
                base: Arc::from(rope.to_string()),
                changes: indices
                    .iter()
                    .filter_map(|&i| changes.get(i))
                    .map(|c| {
                        (
                            c.lines(rope),
                            line_diff::lines_text(committed, c.base.clone()).to_string(),
                        )
                    })
                    .collect(),
            }
        };
        cx.emit(EditorEvent::Unstage(request));
    }

    fn unstage_selected_ranges(
        &mut self,
        _: &UnstageSelectedRanges,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.change_actions != ChangeActions::Unstage {
            self.message = Some(
                "Unstage Selected Ranges works in a file's staged changes: click the file under Staged Changes in Source Control."
                    .into(),
            );
            cx.notify();
            return;
        }
        let indices = self.changes_at_selections(self.changes(cx));
        if indices.is_empty() {
            self.message = Some("No staged changes at the selection.".into());
            cx.notify();
            return;
        }
        self.unstage_changes(&indices, cx);
    }

    /// Sets what can be done with this view's changes.
    pub fn set_change_actions(&mut self, actions: ChangeActions, cx: &mut Context<Self>) {
        if self.change_actions != actions {
            self.change_actions = actions;
            cx.notify();
        }
    }

    /// Sets (or clears) the line notes.
    pub fn set_line_notes(&mut self, notes: Option<LineNotes>, cx: &mut Context<Self>) {
        let had = self.line_notes.is_some();
        self.line_notes = notes;
        if had || self.line_notes.is_some() {
            cx.notify();
        }
    }

    /// The cursor line's note, if the notes describe the current text: its index in the
    /// notes' texts, the full text and the short one.
    pub fn current_line_note(&self) -> Option<(usize, &gpui::SharedString, &gpui::SharedString)> {
        let notes = self.line_notes.as_ref()?;
        if notes.version != self.version {
            return None;
        }
        let line = self
            .rope
            .char_to_line(self.sels.primary().head.min(self.rope.len_chars()));
        let i = *notes.lines.get(line)? as usize;
        Some((i, notes.texts.get(i)?, notes.short.get(i)?))
    }

    /// The line and text of the note drawn in the text, if any.
    pub(crate) fn inline_line_note(&self) -> Option<(usize, gpui::SharedString)> {
        if !self.line_notes.as_ref()?.inline || self.single_line || self.text_box {
            return None;
        }
        let (_, text, _) = self.current_line_note()?;
        let line = self
            .rope
            .char_to_line(self.sels.primary().head.min(self.rope.len_chars()));
        Some((line, text.clone()))
    }

    pub(crate) fn register_diff_actions(div: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        div.on_action(cx.listener(Self::next_change))
            .on_action(cx.listener(Self::previous_change))
            .on_action(cx.listener(Self::show_next_change))
            .on_action(cx.listener(Self::show_previous_change))
            .on_action(cx.listener(Self::revert_selected_ranges))
            .on_action(cx.listener(Self::stage_selected_ranges))
            .on_action(cx.listener(Self::unstage_selected_ranges))
    }

    // ---------------------------------------------------------------- the peek

    /// The change peek, below the change it shows (positioned from the last paint).
    pub(crate) fn render_change_peek(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let changes = self.changes(cx);
        let index = self.peek_index(changes)?;
        let change = changes.get(index)?;
        let layout = self.layout.as_ref()?;
        let rope = &self.rope;
        let lines = change.lines(rope);
        // Under the change's last line, or on the boundary where lines were removed.
        let y = if lines.is_empty() {
            let row = layout.rows.iter().find(|r| r.line == lines.start)?;
            row.y
        } else {
            let row = layout.rows.iter().rev().find(|r| r.line == lines.end - 1)?;
            row.y + layout.line_height
        };
        let left = f32::from(layout.text_bounds.left());
        let width = (f32::from(layout.text_bounds.size.width) - 24.).max(200.);
        let buffer = self.buffer().read(cx);
        let base = buffer.diff_base()?.clone();
        let old = line_diff::lines_text(&base, change.base.clone());
        let tab = " ".repeat(buffer.style().indent.tab_width());
        let old_lines: Vec<String> = old
            .lines()
            .take(PEEK_LINES)
            .map(|l| l.replace('\t', &tab))
            .collect();
        let more = change.base.len().saturating_sub(PEEK_LINES);
        let total = changes.len();
        let title = format!(
            "{} of {total}: {}",
            index + 1,
            match change.kind {
                ChangeKind::Added => format!("{} added", plural(lines.len(), "line")),
                ChangeKind::Deleted => format!("{} removed", plural(change.base.len(), "line")),
                ChangeKind::Modified => format!(
                    "{} changed (was {})",
                    plural(lines.len(), "line"),
                    change.base.len()
                ),
            }
        );
        let body = if old_lines.is_empty() {
            div()
                .px_2()
                .py_1()
                .text_color(theme::muted_foreground())
                .child("New lines: nothing was here before.")
                .into_any_element()
        } else {
            div()
                .id("change-peek-lines")
                .max_h(scaled(220.))
                .overflow_y_scroll()
                .font_family(theme::FONT_FAMILY)
                .on_scroll(cx.listener(|_, _: &ScrollEvent, _, cx| cx.stop_propagation()))
                .children(old_lines.into_iter().map(|line| {
                    div()
                        .px_2()
                        .bg(theme::diff_removed_line())
                        .whitespace_nowrap()
                        .child(if line.is_empty() {
                            " ".to_string()
                        } else {
                            line
                        })
                }))
                .when(more > 0, |d| {
                    d.child(
                        div()
                            .px_2()
                            .text_color(theme::muted_foreground())
                            .child(format!("\u{2026} {} more", plural(more, "line"))),
                    )
                })
                .into_any_element()
        };
        let toolbar =
            div()
                .flex()
                .items_center()
                .gap_1()
                .px_2()
                .py_1()
                .border_b_1()
                .border_color(theme::hover_border())
                .child(
                    div()
                        .flex_1()
                        .text_color(theme::muted_foreground())
                        .child(title),
                )
                .when(self.change_actions == ChangeActions::StageOrRevert, |d| {
                    d.child(
                        icon_button("peek-stage", Icon::Plus, "Stage Change").on_click(
                            cx.listener(move |editor, _, _, cx| {
                                if let Some(i) = editor.peek_index(editor.changes(cx)) {
                                    editor.stage_changes(&[i], cx);
                                }
                            }),
                        ),
                    )
                    .child(
                        icon_button("peek-revert", Icon::Discard, "Revert Change").on_click(
                            cx.listener(move |editor, _, window, cx| {
                                if let Some(i) = editor.peek_index(editor.changes(cx)) {
                                    editor.revert_changes(&[i], window, cx);
                                }
                            }),
                        ),
                    )
                })
                .when(self.change_actions == ChangeActions::Unstage, |d| {
                    d.child(
                        icon_button("peek-unstage", Icon::Minus, "Unstage Change").on_click(
                            cx.listener(move |editor, _, _, cx| {
                                if let Some(i) = editor.peek_index(editor.changes(cx)) {
                                    editor.unstage_changes(&[i], cx);
                                }
                            }),
                        ),
                    )
                })
                .child(
                    icon_button(
                        "peek-previous",
                        Icon::ArrowUp,
                        "Previous Change (Shift+Alt+F3)",
                    )
                    .on_click(cx.listener(|editor, _, window, cx| {
                        editor.go_to_change(false, true, window, cx)
                    })),
                )
                .child(
                    icon_button("peek-next", Icon::ArrowDown, "Next Change (Alt+F3)").on_click(
                        cx.listener(|editor, _, window, cx| {
                            editor.go_to_change(true, true, window, cx)
                        }),
                    ),
                )
                .child(
                    icon_button("peek-close", Icon::Close, "Close (Escape)").on_click(cx.listener(
                        |editor, _, _, cx| {
                            editor.close_change_peek(cx);
                        },
                    )),
                );
        Some(
            deferred(
                anchored()
                    .position(point(px(left + 4.), px(y)))
                    .snap_to_window_with_margin(px(8.))
                    .child(ui::over_pages(
                        div()
                            .id("change-peek")
                            .occlude()
                            .w(px(width))
                            .flex()
                            .flex_col()
                            .bg(theme::hover_background())
                            .border_1()
                            .border_color(theme::hover_border())
                            .rounded_sm()
                            .shadow_md()
                            .text_color(theme::hover_foreground())
                            .text_size(scaled(13.))
                            .font_family(theme::UI_FONT_FAMILY)
                            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation()
                            })
                            .child(toolbar)
                            .child(body),
                    )),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

fn plural(n: usize, word: &str) -> String {
    if n == 1 {
        format!("1 {word}")
    } else {
        format!("{n} {word}s")
    }
}
