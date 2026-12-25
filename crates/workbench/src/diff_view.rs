//! The diff editor: an older version of a file beside a newer one, lined up row for
//! row (filler rows where one side has lines the other has not), with added and
//! removed lines and the words that changed in them marked. Scrolling either side
//! scrolls both.
//!
//! For changes not yet staged, the newer side is the file's own document: edits made
//! there are the file's edits (saved like in any editor), and the comparison follows
//! them as you type. Otherwise both sides are read-only versions from git.
//!
//! The inline view (`diffEditor.renderSideBySide`: false) shows only the newer side,
//! with each change's removed lines drawn in filler rows above it.
//!
//! Lines wrap as `editor.wordWrap` says, on both sides at the narrower one's width, so
//! unchanged lines keep their heights equal; filler is counted in rows. The unchanged
//! lines far from any change can be hidden (`diffEditor.hideUnchangedRegions.enabled`):
//! as folds, the same ones on both sides.

use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use editor::{
    Buffer, ChangeActions, DiffDecor, Editor, EditorEvent, Older, RemovedLines, StageRequest,
    removed_rows, word_wrap, wrapped_rows,
};
use gpui::{
    App, AppContext, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    IntoElement, ParentElement, Render, SharedString, Styled, Subscription, Task, Window, div,
    prelude::*, px,
};
use text::Rope;
use text::line_diff::{self, ChangeKind};
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use crate::source_control::{Compare, LoadedVersions, Rev};

/// Changed regions whose words are compared, at most, per comparison.
const MAX_WORD_DIFFS: usize = 2_000;
/// Chars of changed text compared word by word, at most, per comparison.
const MAX_WORD_DIFF_TOTAL: usize = 2_000_000;
/// Removed lines drawn per change in the inline view; one more row counts the rest.
const MAX_REMOVED_ROWS: usize = 5_000;

static SIDE_BY_SIDE: AtomicBool = AtomicBool::new(true);

static HIDE_UNCHANGED: AtomicBool = AtomicBool::new(false);

/// Applies the `diffEditor.*` settings from settings.json.
pub fn apply_settings(settings: &settings::Settings) {
    SIDE_BY_SIDE.store(settings.diff_side_by_side(), Ordering::Relaxed);
    HIDE_UNCHANGED.store(settings.diff_hide_unchanged(), Ordering::Relaxed);
}

/// Hides unchanged lines in every diff editor, or shows them; returns the new mode.
pub fn toggle_hide_unchanged() -> bool {
    !HIDE_UNCHANGED.fetch_xor(true, Ordering::Relaxed)
}

/// Whether diff editors show the two versions side by side (else inline).
pub fn side_by_side() -> bool {
    SIDE_BY_SIDE.load(Ordering::Relaxed)
}

/// Switches every diff editor between side by side and inline; returns the new mode.
pub fn toggle_side_by_side() -> bool {
    !SIDE_BY_SIDE.fetch_xor(true, Ordering::Relaxed)
}

pub enum DiffViewEvent {
    /// Stage Selected Ranges in the newer side (the file's document).
    Stage(Entity<Buffer>, StageRequest),
    OpenFile(PathBuf),
    /// The header's button: switch between side by side and inline.
    ToggleInline,
    /// The header's button: hide the unchanged lines, or show them.
    ToggleHideUnchanged,
    /// The newer side (the file's document) was saved.
    Saved(Entity<Editor>),
    /// Unstage Selected Ranges in a staged comparison: take changes out of the index's
    /// copy of `path`, which must still be object `index_oid`.
    Unstage {
        path: PathBuf,
        index_oid: String,
        request: StageRequest,
    },
}

impl EventEmitter<DiffViewEvent> for DiffView {}

/// Lines of the older version and the lines of the newer one that go with them.
type LinePair = (Range<usize>, Range<usize>);

/// What decides how the rows of the two sides line up, besides their texts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout {
    inline: bool,
    wrap: Option<usize>,
    /// Columns between tab stops.
    tab: usize,
    hide_unchanged: bool,
}

/// What the comparison marks in the two versions.
#[derive(Default)]
struct Marks {
    /// The newer document's version it describes.
    version: u64,
    /// The changes, by line.
    changes: Vec<LinePair>,
    /// Changed lines and words, as char ranges.
    old_lines: Vec<Range<usize>>,
    new_lines: Vec<Range<usize>>,
    old_words: Vec<Range<usize>>,
    new_words: Vec<Range<usize>>,
    /// The inline view's removed lines.
    removed: Vec<RemovedLines>,
}

pub struct DiffView {
    path: PathBuf,
    compare: Compare,
    original: Entity<Editor>,
    modified: Entity<Editor>,
    /// The newer side is the file's own document, not a version from git.
    live: bool,
    /// The comparison last lined up (the newer side's diff generation).
    synced: Option<u64>,
    /// The older text shown, and its rope (to find its lines without waiting for the
    /// older side's editor to catch up).
    shown_base: Option<(Arc<str>, Rope)>,
    /// Object ids of a git-only comparison, to reload only when they change.
    pub(crate) version_ids: Vec<Option<String>>,
    /// Why there is nothing to compare, if so.
    problem: Option<SharedString>,
    /// The older side was clicked last (commands and the status bar act on it).
    original_active: bool,
    /// One column: the newer side, with removed lines above each change.
    inline: bool,
    marks: Marks,
    /// How the sides were last laid out.
    laid_out: Option<Layout>,
    /// The unchanged regions hidden on both sides.
    hidden: Vec<LinePair>,
    /// Regions the user opened, as lines of the older version: they stay open while
    /// the newer side is edited.
    opened: Vec<Range<usize>>,
    _words: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl DiffView {
    /// Changes not yet staged: git's index copy beside the file's own document, shown
    /// by `modified` (an editor on that document).
    pub fn working_tree(path: PathBuf, modified: Entity<Editor>, cx: &mut Context<Self>) -> Self {
        let original = read_only_editor(&path, "", cx);
        Self::new(path, Compare::WorkingTree, original, modified, true, cx)
    }

    /// Two versions from git.
    pub fn versions(
        path: PathBuf,
        compare: Compare,
        loaded: LoadedVersions,
        cx: &mut Context<Self>,
    ) -> Self {
        let original = read_only_editor(&path, &loaded.old, cx);
        let modified = read_only_editor(&path, &loaded.new, cx);
        let base: Arc<str> = Arc::from(loaded.old);
        modified.update(cx, |e, cx| {
            e.buffer()
                .clone()
                .update(cx, |b, cx| b.set_diff_base(Some(base), cx))
        });
        // Staged changes (the last commit beside the index) can be unstaged, a part at a
        // time; a file new in the index only as a whole (from Source Control).
        let unstage = matches!(
            &compare,
            Compare::Versions {
                old: Some((Rev::Head, _)),
                new: Some((Rev::Index, _))
            }
        );
        let actions = if unstage {
            ChangeActions::Unstage
        } else {
            ChangeActions::None
        };
        modified.update(cx, |e, cx| e.set_change_actions(actions, cx));
        let mut view = Self::new(path, compare, original, modified, false, cx);
        view.version_ids = loaded.ids;
        view.problem = loaded.problem.map(Into::into);
        view
    }

    fn new(
        path: PathBuf,
        compare: Compare,
        original: Entity<Editor>,
        modified: Entity<Editor>,
        live: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        for (editor, old) in [(&original, true), (&modified, false)] {
            editor.update(cx, |e, cx| {
                e.set_diff_decor(
                    Some(DiffDecor {
                        original: old,
                        ..Default::default()
                    }),
                    cx,
                )
            });
        }
        let buffer = modified.read(cx).buffer().clone();
        let older = original.read(cx).buffer().clone();
        let subscriptions = vec![
            cx.observe(&buffer, |this, _, cx| this.sync(cx)),
            cx.observe(&original, |this, _, cx| this.sync(cx)),
            // The inline view draws the older document's lines, with its colors.
            cx.observe(&older, |this, _, cx| {
                if this.inline {
                    this.modified.update(cx, |_, cx| cx.notify());
                }
            }),
            cx.observe(&modified, |this, _, cx| this.sync(cx)),
            cx.subscribe(&original, |this, _, event: &EditorEvent, cx| {
                if *event == EditorEvent::Scrolled {
                    this.follow(true, cx);
                }
            }),
            cx.subscribe(
                &modified,
                |this, editor, event: &EditorEvent, cx| match event {
                    EditorEvent::Scrolled => this.follow(false, cx),
                    EditorEvent::Stage(request) => {
                        let buffer = editor.read(cx).buffer().clone();
                        cx.emit(DiffViewEvent::Stage(buffer, request.clone()));
                    }
                    EditorEvent::Saved => cx.emit(DiffViewEvent::Saved(editor)),
                    EditorEvent::Unstage(request) => this.unstage(request.clone(), cx),
                    EditorEvent::Edited
                    | EditorEvent::SelectionChanged
                    | EditorEvent::BreakpointMenu { .. }
                    | EditorEvent::ContextMenu { .. }
                    | EditorEvent::Lens(_) => {}
                },
            ),
        ];
        let mut view = Self {
            path,
            compare,
            original,
            modified,
            live,
            synced: None,
            shown_base: None,
            version_ids: Vec::new(),
            problem: None,
            original_active: false,
            inline: !side_by_side(),
            marks: Marks::default(),
            laid_out: None,
            hidden: Vec::new(),
            opened: Vec::new(),
            _words: None,
            _subscriptions: subscriptions,
        };
        view.sync(cx);
        view
    }

    pub fn path(&self) -> &PathBuf {
        &self.path
    }

    /// Follows the file to a new name (renamed in the Explorer).
    pub fn set_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.path = path;
        cx.notify();
    }

    pub fn compare(&self) -> &Compare {
        &self.compare
    }

    /// The side last clicked: the one commands (Find, Go to Line) work on.
    pub fn active_editor(&self) -> &Entity<Editor> {
        if self.original_active && !self.inline {
            &self.original
        } else {
            &self.modified
        }
    }

    /// Asks to take `request`'s changes out of the index, if this compares the last
    /// commit with the index and both have the file.
    fn unstage(&mut self, request: StageRequest, cx: &mut Context<Self>) {
        let index_oid = match self.version_ids.as_slice() {
            [Some(_), Some(index)] => index.clone(),
            _ => return,
        };
        cx.emit(DiffViewEvent::Unstage {
            path: self.path.clone(),
            index_oid,
            request,
        });
    }

    /// "main.rs (Working Tree)".
    pub fn title(&self) -> String {
        let name = self.path.file_name().map_or_else(
            || self.path.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let note = self.compare.labels().2;
        format!("{name} ({note})")
    }

    /// New versions from git for both sides (a git-only comparison).
    pub fn set_versions(&mut self, loaded: LoadedVersions, cx: &mut Context<Self>) {
        if self.live {
            return;
        }
        self.problem = loaded.problem.map(Into::into);
        self.version_ids = loaded.ids;
        let base: Arc<str> = Arc::from(loaded.old);
        self.modified.read(cx).buffer().clone().update(cx, |b, cx| {
            b.set_read_only_text(&loaded.new, cx);
            b.set_diff_base(Some(base), cx);
        });
        cx.notify();
    }

    /// Scrolls the other side to where this one is.
    fn follow(&mut self, from_original: bool, cx: &mut Context<Self>) {
        let (from, to) = if from_original {
            (&self.original, &self.modified)
        } else {
            (&self.modified, &self.original)
        };
        let scroll = from.read(cx).scroll;
        to.update(cx, |e, cx| e.follow_scroll(scroll, cx));
    }

    /// How the sides should be laid out now.
    fn layout(&self, cx: &App) -> Layout {
        let mut columns = self.modified.read(cx).diff_columns();
        if !self.inline {
            // Not drawn yet: its width is not known.
            let other = self.original.read(cx).diff_columns();
            columns = columns.zip(other).map(|(a, b)| a.min(b));
        }
        Layout {
            inline: self.inline,
            wrap: columns.and_then(|c| word_wrap().cols(c)),
            tab: self.modified.read(cx).indent(cx).tab_width(),
            hide_unchanged: HIDE_UNCHANGED.load(Ordering::Relaxed),
        }
    }

    /// Brings the two sides up to date with the newest comparison, once both editors
    /// show the texts it was made for, and with how they should be laid out.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let buffer = self.modified.read(cx).buffer().clone();
        let b = buffer.read(cx);
        let generation = b.diff_generation();
        if self.synced == Some(generation) {
            // While the newer side is ahead of the comparison, the next one lays it out.
            if self.modified.read(cx).version() == self.marks.version {
                self.follow_opened(cx);
                if self.laid_out != Some(self.layout(cx)) {
                    self.lay_out(cx);
                }
            }
            return;
        }
        let Some(base) = b.diff_base().cloned() else {
            // Not compared (yet, or the file has no copy in git): nothing marked.
            if self.synced.is_some() || self.shown_base.is_some() {
                self.synced = None;
                self.shown_base = None;
                self.laid_out = None;
            }
            if self.laid_out != Some(self.layout(cx)) {
                self.marks = Marks::default();
                self.lay_out(cx);
            }
            return;
        };
        // Show the older text first.
        if !self
            .shown_base
            .as_ref()
            .is_some_and(|(shown, _)| Arc::ptr_eq(shown, &base))
        {
            let rope = Rope::from_str(&base);
            self.original
                .read(cx)
                .buffer()
                .clone()
                .update(cx, |o, cx| o.set_read_only_text(&base, cx));
            self.shown_base = Some((base, rope));
            self.opened.clear();
            return;
        }
        // Wait for the comparison, and for both editors to show the current texts
        // (they follow their documents a moment after a change).
        let b = buffer.read(cx);
        let original = self.original.read(cx);
        let modified = self.modified.read(cx);
        let caught_up = original.version() == original.buffer().read(cx).version()
            && modified.version() == b.version();
        if !b.compared() || !caught_up {
            return;
        }
        let Some((base, base_rope)) = self.shown_base.clone() else {
            return;
        };
        self.synced = Some(generation);
        let rope = modified.rope().clone();
        let version = b.version();
        let changes = b.line_changes().to_vec();

        let base_lines = base_rope.len_lines();
        let base_char = |line: usize| base_rope.line_to_char(line.min(base_lines));
        // Word-level differences inside changed lines come a moment later.
        let mut jobs = Vec::new();
        let mut total = 0;
        for c in changes.iter().filter(|c| c.kind == ChangeKind::Modified) {
            let old = line_diff::lines_text(&base, c.base.clone());
            let size = old.len() + c.range.len();
            if jobs.len() == MAX_WORD_DIFFS || total + size > MAX_WORD_DIFF_TOTAL {
                break;
            }
            total += size;
            jobs.push((
                base_char(c.base.start),
                c.range.start,
                old.to_string(),
                rope.slice(c.range.clone()).to_string(),
            ));
        }
        self.marks = Marks {
            version,
            changes: changes
                .iter()
                .map(|c| (c.base.clone(), c.lines(&rope)))
                .collect(),
            old_lines: changes
                .iter()
                .filter(|c| c.kind != ChangeKind::Added)
                .map(|c| base_char(c.base.start)..base_char(c.base.end))
                .collect(),
            new_lines: changes
                .iter()
                .filter(|c| c.kind != ChangeKind::Deleted)
                .map(|c| c.range.clone())
                .collect(),
            ..Marks::default()
        };
        self.lay_out(cx);
        self._words = (!jobs.is_empty()).then(|| {
            cx.spawn(async move |this, cx| {
                let words = cx
                    .background_spawn(async move {
                        let (mut old_words, mut new_words) = (Vec::new(), Vec::new());
                        for (old_at, new_at, old, new) in jobs {
                            if let Some((removed, added)) = line_diff::word_changes(&old, &new) {
                                old_words.extend(
                                    removed
                                        .into_iter()
                                        .map(|r| r.start + old_at..r.end + old_at),
                                );
                                new_words.extend(
                                    added.into_iter().map(|r| r.start + new_at..r.end + new_at),
                                );
                            }
                        }
                        (old_words, new_words)
                    })
                    .await;
                this.update(cx, |this, cx| {
                    let current = this.synced == Some(generation)
                        && this.modified.read(cx).buffer().read(cx).version() == version;
                    if current {
                        (this.marks.old_words, this.marks.new_words) = words;
                        this.mark(cx);
                    }
                })
                .ok();
            })
        });
        cx.notify();
    }

    /// Lines the rows of the two sides up: wrapping, filler rows and hidden lines.
    fn lay_out(&mut self, cx: &mut Context<Self>) {
        let layout = self.layout(cx);
        self.laid_out = Some(layout);
        let (wrap, tab) = (layout.wrap, layout.tab);
        // The older version is shown as the newer one is.
        let style = self.modified.read(cx).buffer().read(cx).style();
        let older = self.original.read(cx).buffer().clone();
        older.update(cx, |o, cx| o.set_style(style, cx));
        let modified = self.modified.read(cx);
        let rope = modified.rope().clone();
        let base = match &self.shown_base {
            Some((_, rope)) => rope.clone(),
            None => Rope::new(),
        };
        let mut hidden = if layout.hide_unchanged {
            let (old, new) = (base.len_lines(), rope.len_lines());
            line_diff::unchanged_regions(&self.marks.changes, old, new)
        } else {
            self.opened.clear();
            Vec::new()
        };
        // Regions with a cursor, or opened before, stay open.
        let original = self.original.read(cx);
        let opened = &mut self.opened;
        hidden.retain(|(old, new)| {
            if opened
                .iter()
                .any(|o| o.start < old.end && old.start < o.end)
            {
                return false;
            }
            let used =
                modified.has_cursor_in(new) || (!layout.inline && original.has_cursor_in(old));
            if used {
                opened.push(old.clone());
            }
            !used
        });
        let new_spacers = if layout.inline {
            let (spacers, removed) = inline_removed(&self.marks.changes, &rope, &base, wrap, tab);
            self.marks.removed = removed;
            spacers
        } else {
            self.marks.removed = Vec::new();
            let (old_spacers, new_spacers) = line_diff::alignment(
                self.marks.changes.iter().cloned(),
                |lines| wrapped_rows(&base, lines, wrap, tab),
                |lines| wrapped_rows(&rope, lines, wrap, tab),
            );
            let lines = hidden.iter().map(|h| h.0.clone());
            self.original
                .update(cx, |e, cx| e.set_diff_layout(wrap, old_spacers, lines, cx));
            new_spacers
        };
        let lines = hidden.iter().map(|h| h.1.clone());
        self.modified
            .update(cx, |e, cx| e.set_diff_layout(wrap, new_spacers, lines, cx));
        self.hidden = hidden;
        self.mark(cx);
    }

    /// Marks the changed lines and words on both sides.
    fn mark(&mut self, cx: &mut Context<Self>) {
        let marks = &self.marks;
        if !self.inline {
            let decor = DiffDecor {
                original: true,
                lines: marks.old_lines.clone(),
                words: marks.old_words.clone(),
                ..Default::default()
            };
            self.original
                .update(cx, |e, cx| e.set_diff_decor(Some(decor), cx));
        }
        let older = (!marks.removed.is_empty()).then(|| {
            let buffer = self.original.read(cx).buffer().clone();
            Older {
                version: buffer.read(cx).version(),
                buffer,
                words: marks.old_words.clone(),
            }
        });
        let decor = DiffDecor {
            original: false,
            lines: marks.new_lines.clone(),
            words: marks.new_words.clone(),
            removed: marks.removed.clone(),
            older,
        };
        self.modified
            .update(cx, |e, cx| e.set_diff_decor(Some(decor), cx));
    }

    /// Opens the regions the user opened on one side on the other side too.
    fn follow_opened(&mut self, cx: &mut Context<Self>) {
        let (original, modified) = (self.original.read(cx), self.modified.read(cx));
        let all = self.hidden.len();
        if modified.hidden_regions() == all && (self.inline || original.hidden_regions() == all) {
            return;
        }
        let opened: Vec<Range<usize>> = self
            .hidden
            .iter()
            .filter(|(old, new)| !modified.hides(new) || !(self.inline || original.hides(old)))
            .map(|(old, _)| old.clone())
            .collect();
        if !opened.is_empty() {
            self.opened.extend(opened);
            self.lay_out(cx);
        }
    }

    /// What the header says about the comparison.
    fn summary(&self, cx: &App) -> SharedString {
        if let Some(problem) = &self.problem {
            return problem.clone();
        }
        let b = self.modified.read(cx).buffer().read(cx);
        if b.diff_base().is_none() {
            return if self.live {
                "Git has no copy of this file to compare with.".into()
            } else {
                "Comparing\u{2026}".into()
            };
        }
        if !b.compared() {
            return "Comparing\u{2026}".into();
        }
        match b.line_changes().len() {
            0 => "No changes".into(),
            1 => "1 change".into(),
            n => format!("{n} changes").into(),
        }
    }
}

/// The inline view's filler rows on the newer side (above each change's new lines) and
/// what is drawn in them: the change's lines of `base`, wrapped at `wrap` columns.
fn inline_removed(
    changes: &[LinePair],
    rope: &Rope,
    base: &Rope,
    wrap: Option<usize>,
    tab: usize,
) -> (Vec<(usize, u32)>, Vec<RemovedLines>) {
    let (mut spacers, mut removed) = (Vec::new(), Vec::new());
    for (old, new) in changes {
        let rows = removed_rows(base, old.clone(), wrap, tab, MAX_REMOVED_ROWS);
        if rows.is_empty() {
            continue;
        }
        let line = new.start;
        let at = if line >= rope.len_lines() {
            RemovedLines::AFTER_END
        } else {
            rope.line_to_char(line)
        };
        spacers.push((line, rows.len() as u32));
        removed.push(RemovedLines {
            at,
            rows: rows.into(),
        });
    }
    (spacers, removed)
}

/// An editor on a read-only document holding `text`, highlighted like `path`.
fn read_only_editor(
    path: &std::path::Path,
    text: &str,
    cx: &mut Context<DiffView>,
) -> Entity<Editor> {
    let buffer = cx.new(|_| Buffer::read_only(text, path));
    cx.new(|cx| Editor::for_buffer(buffer, cx))
}

impl Focusable for DiffView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.active_editor().read(cx).focus_handle.clone()
    }
}

impl Render for DiffView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The mode changed (the button, the command or settings.json): line up again.
        let inline = !side_by_side();
        if inline != self.inline {
            self.inline = inline;
            self.original_active = false;
        }
        // Also when the word wrap or the hiding of unchanged lines changed.
        if self.laid_out != Some(self.layout(cx)) {
            cx.defer_in(window, |this, _, cx| this.sync(cx));
        }
        let hiding = HIDE_UNCHANGED.load(Ordering::Relaxed);
        let (old_label, new_label, _) = self.compare.labels();
        let (old_label, new_label) = if inline {
            (format!("{old_label} \u{2192} {new_label}").into(), None)
        } else {
            (old_label, Some(new_label))
        };
        let summary = self.summary(cx);
        let label = |text: SharedString| {
            div()
                .flex_1()
                .min_w_0()
                .px_2()
                .text_ellipsis()
                .overflow_hidden()
                .text_color(theme::muted_foreground())
                .child(text)
        };
        let header = div()
            .flex_none()
            .h(scaled(28.))
            .flex()
            .items_center()
            .border_b_1()
            .border_color(theme::border())
            .font_family(theme::UI_FONT_FAMILY)
            .text_size(scaled(12.))
            .child(label(old_label))
            .child(
                // Side by side, the newer side's half; inline, just the buttons.
                div()
                    .when(!inline, |d| d.flex_1())
                    .when(inline, |d| d.flex_none())
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_1()
                    .children(new_label.map(label))
                    .child(
                        div()
                            .flex_none()
                            .text_color(theme::muted_foreground())
                            .child(summary),
                    )
                    .child(
                        icon_button(
                            "diff-previous",
                            Icon::ArrowUp,
                            "Previous Change (Shift+Alt+F5)",
                        )
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                this.modified
                                    .update(cx, |e, cx| e.go_to_neighbor_change(false, window, cx));
                                this.original_active = false;
                                window.focus(&this.modified.read(cx).focus_handle.clone(), cx);
                            },
                        )),
                    )
                    .child(
                        icon_button("diff-next", Icon::ArrowDown, "Next Change (Alt+F5)").on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.modified
                                    .update(cx, |e, cx| e.go_to_neighbor_change(true, window, cx));
                                this.original_active = false;
                                window.focus(&this.modified.read(cx).focus_handle.clone(), cx);
                            }),
                        ),
                    )
                    .child(
                        icon_button(
                            "diff-inline",
                            if inline {
                                Icon::Split
                            } else {
                                Icon::DiffInline
                            },
                            if inline {
                                "Show Side by Side"
                            } else {
                                "Show Inline"
                            },
                        )
                        .on_click(cx.listener(
                            |_, _: &ClickEvent, _, cx| cx.emit(DiffViewEvent::ToggleInline),
                        )),
                    )
                    .child(
                        icon_button(
                            "diff-unchanged",
                            Icon::Unchanged,
                            if hiding {
                                "Show Unchanged Regions"
                            } else {
                                "Collapse Unchanged Regions"
                            },
                        )
                        .when(hiding, |b| b.bg(theme::list_selected()))
                        .on_click(cx.listener(
                            |_, _: &ClickEvent, _, cx| cx.emit(DiffViewEvent::ToggleHideUnchanged),
                        )),
                    )
                    .child(
                        icon_button("diff-open-file", Icon::GoToFile, "Open File").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                cx.emit(DiffViewEvent::OpenFile(this.path.clone()))
                            }),
                        ),
                    ),
            );
        div()
            .key_context("DiffEditor")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::background())
            .child(header)
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .when(!inline, |d| {
                        d.child(
                            div()
                                .relative()
                                .flex_1()
                                .h_full()
                                .overflow_hidden()
                                .capture_any_mouse_down(cx.listener(|this, _, _, _| {
                                    this.original_active = true;
                                }))
                                .child(self.original.clone()),
                        )
                        .child(div().flex_none().w(px(1.)).h_full().bg(theme::border()))
                    })
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .h_full()
                            .overflow_hidden()
                            .capture_any_mouse_down(cx.listener(|this, _, _, _| {
                                this.original_active = false;
                            }))
                            .child(self.modified.clone()),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use editor::RemovedRow;

    fn layout(old: &str, new: &str, wrap: Option<usize>) -> (Vec<(usize, u32)>, Vec<RemovedLines>) {
        let rope = Rope::from_str(new);
        let changes: Vec<LinePair> = line_diff::line_changes(old, &rope)
            .unwrap()
            .iter()
            .map(|c| (c.base.clone(), c.lines(&rope)))
            .collect();
        inline_removed(&changes, &rope, &Rope::from_str(old), wrap, 4)
    }

    fn row(line: usize, cols: Range<usize>) -> RemovedRow {
        RemovedRow::Text {
            line,
            cols,
            indent: 0,
        }
    }

    #[test]
    fn removed_lines_go_above_their_change() {
        // "b" changed to "B": the old line shows above the new one.
        let (spacers, removed) = layout("a\nb\nc\n", "a\nB\nc\n", None);
        assert_eq!(spacers, vec![(1, 1)]);
        assert_eq!(removed[0].at, 2);
        assert_eq!(removed[0].rows.as_ref(), &[row(1, 0..1)]);

        // A deleted line, and added lines (nothing to show for those).
        let (spacers, removed) = layout("a\nb\nc\n", "a\nc\nnew\n", None);
        assert_eq!(spacers, vec![(1, 1)]);
        assert_eq!(removed[0].rows.as_ref(), &[row(1, 0..1)]);
    }

    #[test]
    fn removed_lines_wrap() {
        let (spacers, removed) = layout("a\nsome long words\n", "a\n", Some(10));
        assert_eq!(spacers, vec![(1, 2)]);
        assert_eq!(removed[0].rows.as_ref(), &[row(1, 0..10), row(1, 10..15)]);
    }

    #[test]
    fn huge_removals_are_cut_with_a_count() {
        let old: String = (0..MAX_REMOVED_ROWS + 10)
            .map(|i| format!("{i}\n"))
            .collect();
        let (spacers, removed) = layout(&old, "", None);
        assert_eq!(spacers[0].1 as usize, MAX_REMOVED_ROWS + 1);
        assert_eq!(removed[0].rows.last(), Some(&RemovedRow::More(10)));
    }
}
