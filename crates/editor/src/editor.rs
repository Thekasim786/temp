//! Editor state and behavior: cursor, selection, editing commands, undo, saving.
//!
//! The same view is used for documents and for single-line inputs (the find
//! and replace boxes), so every input gets full editing for free.

use std::collections::VecDeque;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Entity, EntityInputHandler, EventEmitter,
    FocusHandle, Focusable, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, ScrollEvent, SharedString, Subscription, Task, UTF16Selection, Window, actions, div,
    point, prelude::*, px,
};

use crate::buffer::{Buffer, BufferEvent, Commit, QuietSave, Snapshot, UndoStep};
use crate::display_map::{
    DisplayMap, Fold as FoldRegion, MAX_FOLDS, col_for_visual_in, enclosing_region, indent_regions,
    region_at, visual_col_in,
};
use crate::element::{EditorElement, LayoutCache};
use crate::intel::{Formatted, SaveStep, language_provider};
use crate::intel_view::MenuKey;
use syntax::{InputEdit, point_at};
use text::ops::{self, Case, Change, CommentMode, Edit};
use text::selection::{apply_each, edit_each, edit_each_placed, line_groups, map_through};
use text::{
    DiskStatus, Document, Encoding, FindOptions, Format, Indent, MAX_SELECTIONS, Rope, char_at,
    find_all, find_next, line_col, line_len, line_text, next_grapheme, prev_grapheme,
    snap_to_grapheme, word_left, word_range, word_right,
};

pub use text::{Selection, Selections};
use ui::code_font::CodeFont;
use ui::theme;

actions!(
    editor,
    [
        MoveLeft,
        MoveRight,
        MoveUp,
        MoveDown,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        MoveWordLeft,
        MoveWordRight,
        SelectWordLeft,
        SelectWordRight,
        MoveLineStart,
        MoveLineEnd,
        SelectLineStart,
        SelectLineEnd,
        MoveDocStart,
        MoveDocEnd,
        SelectDocStart,
        SelectDocEnd,
        PageUp,
        PageDown,
        SelectPageUp,
        SelectPageDown,
        SelectAll,
        Backspace,
        Delete,
        DeleteWordLeft,
        DeleteWordRight,
        Newline,
        Tab,
        Outdent,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        Save,
        SaveAs,
        DeleteLine,
        MoveLineUp,
        MoveLineDown,
        CopyLineUp,
        CopyLineDown,
        DuplicateSelection,
        InsertLineBelow,
        InsertLineAbove,
        IndentLines,
        OutdentLines,
        ToggleLineComment,
        AddLineComment,
        RemoveLineComment,
        ToggleBlockComment,
        JumpToBracket,
        SelectToBracket,
        TrimTrailingWhitespace,
        TransformToUppercase,
        TransformToLowercase,
        TransformToTitlecase,
        JoinLines,
        TransposeLetters,
        SortLinesAscending,
        SortLinesDescending,
        DeleteToLineStart,
        DeleteToLineEnd,
        ExpandLineSelection,
        ExpandSelection,
        ShrinkSelection,
        CursorUndo,
        CursorRedo,
        ScrollLineUp,
        ScrollLineDown,
        ScrollPageUp,
        ScrollPageDown,
        MoveSelectionToNextFindMatch,
        AddSelectionToNextFindMatch,
        SelectHighlights,
        InsertCursorAbove,
        InsertCursorBelow,
        InsertCursorAtEndOfEachLineSelected,
        ColumnSelectUp,
        ColumnSelectDown,
        RemoveSecondaryCursors,
        Fold,
        Unfold,
        ToggleFold,
        ToggleBreakpoint,
        FoldAll,
        FoldAllBlockComments,
        UnfoldAll,
        FoldRecursively,
        UnfoldRecursively,
        TriggerSuggest,
        ShowHover,
        NextProblem,
        PreviousProblem,
        GoToDefinition,
        GoToImplementation,
        GoToTypeDefinition,
        GoToReferences,
        PeekDefinition,
        PeekImplementation,
        PeekTypeDefinition,
        PeekReferences,
        ClosePeek,
        RenameSymbol,
        FormatDocument,
        FormatSelection,
        QuickFix,
        TriggerParameterHints,
        NextChange,
        PreviousChange,
        ShowNextChange,
        ShowPreviousChange,
        RevertSelectedRanges,
        StageSelectedRanges,
        UnstageSelectedRanges,
    ]
);

/// Cursor positions remembered for Cursor Undo (Ctrl+U).
const CURSOR_HISTORY_LIMIT: usize = 64;
/// Plain-text bracket matching gives up after this many characters.
const BRACKET_SCAN_LIMIT: usize = 1_000_000;
const BLINK_INTERVAL: Duration = Duration::from_millis(530);
/// How long after the last activity the cursor stops blinking and stays on.
const BLINK_TIME: Duration = Duration::from_secs(10);
/// How long saving waits for Format on Save before the file is saved without.
const FORMAT_ON_SAVE_TIMEOUT: Duration = Duration::from_millis(1500);
/// The same for fixes and formatting together, when fixes are made on save.
const FIX_ON_SAVE_TIMEOUT: Duration = Duration::from_millis(3000);

/// What an editor tells the workspace about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorEvent {
    /// The text changed.
    Edited,
    /// The cursor or selection moved.
    SelectionChanged,
    /// The file was saved (possibly under a new path).
    Saved,
    /// The view scrolled (see [`Editor::scroll`]): a diff editor's other side and a
    /// Markdown preview follow.
    Scrolled,
    /// Changes to put into git's copy of the file.
    Stage(crate::diff::StageRequest),
    /// Changes to take out of git's copy (this view shows that copy): `base` is the
    /// text shown, each change gives its lines there and the committed text for them.
    Unstage(crate::diff::StageRequest),
    /// The breakpoint spot of `line` was right-clicked: offer what can be done there.
    BreakpointMenu { line: usize },
    /// The text was right-clicked; the cursor is there now.
    ContextMenu { position: Point<Pixels> },
    /// A code lens was clicked.
    Lens(std::sync::Arc<crate::LensAction>),
}

/// Where the user was: selections and scroll, to put back after a preview.
#[derive(Clone, Debug)]
pub struct ViewState {
    sels: Selections,
    scroll: Point<f32>,
}

impl ViewState {
    /// Where the primary cursor was.
    pub fn head(&self) -> usize {
        self.sels.primary().head
    }

    /// Where the primary selection starts (its other end is [`Self::head`]).
    pub fn anchor(&self) -> usize {
        self.sels.primary().anchor
    }
}

/// Which command line-wise multi-cursor operations run as.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Scope {
    /// Once per block of touching lines (move, delete, comment lines...).
    Lines,
    /// Once per selection (change case, duplicate...).
    Selections,
    /// Once for the whole text (trim trailing whitespace).
    Document,
}

/// State of a scrollbar drag: where in the thumb the mouse grabbed it.
#[derive(Clone, Copy)]
struct ScrollbarDrag {
    /// Of the minimap's slider rather than of the scrollbar.
    minimap: bool,
    grab_offset: f32,
}

/// Edits made on the editor's copy of the text that are not yet committed to the
/// buffer (an editing command commits them when it finishes).
#[derive(Default)]
struct Pending {
    undo: Option<UndoStep>,
    edits: Vec<Edit>,
    syntax_edits: Vec<InputEdit>,
}

pub struct Editor {
    pub focus_handle: FocusHandle,
    /// The document this editor shows; other editors may show it too.
    buffer: Entity<Buffer>,
    /// This view's copy of the buffer's text (O(1) to clone), always the text of
    /// `version`; the selections are positions in it.
    pub(crate) rope: Rope,
    pub(crate) version: u64,
    pending: Pending,
    /// One selection per cursor, sorted; one of them is the primary (the newest).
    pub(crate) sels: Selections,
    /// One-line input (find box) instead of a document.
    pub single_line: bool,
    /// A secret (an API key): every character is drawn as a dot, and copy and cut do
    /// nothing, so the text never reaches the screen or the clipboard.
    pub masked: bool,
    /// A multi-line text box (a commit message) rather than a code editor: no line
    /// numbers or change bars, and lines always wrap.
    pub text_box: bool,
    /// Find results to highlight, sorted, as char ranges.
    pub search_matches: Vec<Range<usize>>,
    /// Find in Selection: the text the find bar searches, which moves with edits like
    /// the cursors do. `None` searches everything.
    pub find_scope: Option<Selections>,
    /// Scroll offset in pixels (x right, y down).
    pub scroll: Point<f32>,
    /// Set when the cursor moved and should be scrolled into view on next paint.
    pub autoscroll: bool,
    /// Geometry from the last paint.
    pub layout: Option<LayoutCache>,
    pub cursor_visible: bool,
    /// A transient message for the status bar.
    pub message: Option<SharedString>,
    /// Screen column of each cursor, kept while moving up/down through shorter lines
    /// (empty when not moving vertically).
    goal_cols: Vec<usize>,
    /// Text being composed by an input method (IME), as char indices.
    marked_range: Option<Range<usize>>,
    /// Closing brackets and quotes this view wrote itself, sorted (at most
    /// [`text::pairs::MAX_AUTO_CLOSED`]): typing one steps over it, and Backspace takes it
    /// with its opening half.
    auto_closed: Vec<usize>,
    /// Consecutive typed characters are merged into one undo step.
    coalescing: bool,
    is_selecting: bool,
    scrollbar_drag: Option<ScrollbarDrag>,
    /// The line whose breakpoint spot the mouse is over (a faint dot shows there).
    pub(crate) hovered_breakpoint: Option<usize>,
    /// Set by the first attempt to discard unsaved changes; the second attempt goes through.
    discard_armed: bool,
    last_activity: Instant,
    blink_task: Option<Task<()>>,
    /// Earlier selections for Cursor Undo, oldest first, and undone ones for Cursor Redo.
    cursor_history: VecDeque<Selections>,
    cursor_future: Vec<Selections>,
    /// The selections as of the last move, to notice changes.
    last_sels: Selections,
    /// Selections before each Expand Selection step, valid while the selections are
    /// still the ones the last step produced (`expanded_to`).
    expand_stack: Vec<Selections>,
    expanded_to: Option<Selections>,
    /// Add Selection to Next Find Match (Ctrl+D) state: the selections it produced and
    /// whether it matches whole words (it does when it started from a bare cursor).
    next_match: Option<(Selections, bool)>,
    /// Center the cursor (instead of just bringing it into view) on the next paint.
    pub center_cursor: bool,
    /// A save waiting for Format on Save; a newer save replaces it.
    save_task: Option<Task<()>>,
    /// The row to scroll to when the text is drawn the first time.
    pub(crate) restored_top: Option<f32>,
    pub(crate) sticky: std::cell::RefCell<crate::sticky::Cache>,
    pub(crate) minimap: std::cell::RefCell<crate::minimap::Cache>,
    /// Draws the minimap again once it may catch up with what was typed.
    pub(crate) minimap_task: Option<Task<()>>,
    /// Folded regions and wrapped lines: how lines map to rows on screen.
    pub(crate) display: DisplayMap,
    /// Hover popup and completion list state.
    pub(crate) intel: crate::intel_view::IntelState,
    /// The snippet being filled in.
    pub(crate) snippet: Option<crate::snippet_session::Session>,
    /// One side of the diff editor: how it marks what changed.
    pub(crate) diff: Option<crate::diff::DiffDecor>,
    /// Columns that fit when this view, a side of a diff, was last drawn.
    pub(crate) diff_columns: Option<usize>,
    /// The scroll offset as last drawn (a diff editor side reports changes to it).
    pub(crate) painted_scroll: Point<f32>,
    /// The change shown under its lines (a click on a change bar, or Alt+F3).
    pub(crate) change_peek: Option<crate::diff::ChangePeek>,
    /// A view shown in a gap under a line (Peek Definition, Peek References).
    pub(crate) peek: Option<crate::peek::Peek>,
    /// What the change peek and the range commands can do with this view's changes.
    pub(crate) change_actions: crate::diff::ChangeActions,
    /// Who last changed each line (Git blame); the cursor's line shows its note.
    pub(crate) line_notes: Option<crate::diff::LineNotes>,
    _buffer_subscription: Subscription,
}

impl EventEmitter<EditorEvent> for Editor {}

impl Editor {
    /// An editor for a document of its own.
    pub fn new(doc: Document, cx: &mut Context<Self>) -> Self {
        let buffer = cx.new(|_| Buffer::new(doc, false));
        Self::for_buffer(buffer, cx)
    }

    /// Another view of a document an editor already shows (a split).
    pub fn for_buffer(buffer: Entity<Buffer>, cx: &mut Context<Self>) -> Self {
        let (rope, version, message) = {
            let b = buffer.read(cx);
            (b.doc.rope.clone(), b.version(), load_warning(&b.doc))
        };
        let subscription = cx.subscribe(&buffer, Self::on_buffer_event);
        // The first parse (a new document) may run in the background.
        buffer.update(cx, |buffer, cx| buffer.parse(cx));
        Self {
            focus_handle: cx.focus_handle(),
            buffer,
            rope,
            version,
            pending: Pending::default(),
            sels: Selections::default(),
            single_line: false,
            masked: false,
            text_box: false,
            search_matches: Vec::new(),
            find_scope: None,
            scroll: point(0., 0.),
            autoscroll: false,
            layout: None,
            cursor_visible: true,
            message,
            goal_cols: Vec::new(),
            marked_range: None,
            auto_closed: Vec::new(),
            coalescing: false,
            is_selecting: false,
            scrollbar_drag: None,
            hovered_breakpoint: None,
            discard_armed: false,
            last_activity: Instant::now(),
            blink_task: None,
            cursor_history: VecDeque::new(),
            cursor_future: Vec::new(),
            last_sels: Selections::default(),
            expand_stack: Vec::new(),
            expanded_to: None,
            next_match: None,
            center_cursor: false,
            save_task: None,
            restored_top: None,
            sticky: Default::default(),
            minimap: Default::default(),
            minimap_task: None,
            display: DisplayMap::default(),
            intel: Default::default(),
            snippet: None,
            diff: None,
            diff_columns: None,
            painted_scroll: point(0., 0.),
            change_peek: None,
            peek: None,
            change_actions: crate::diff::ChangeActions::default(),
            line_notes: None,
            _buffer_subscription: subscription,
        }
    }

    /// The document this editor shows, to open another view of it.
    pub fn buffer(&self) -> &Entity<Buffer> {
        &self.buffer
    }

    /// How the document is indented.
    pub fn indent(&self, cx: &App) -> Indent {
        self.buffer.read(cx).style().indent
    }

    /// The document's text and file state.
    pub fn doc<'a>(&self, cx: &'a App) -> &'a Document {
        &self.buffer.read(cx).doc
    }

    /// Follows a change another view made to the shared text: this view's cursors
    /// move with the text around them.
    fn on_buffer_event(&mut self, _: Entity<Buffer>, event: &BufferEvent, cx: &mut Context<Self>) {
        let BufferEvent::Changed {
            editor,
            edits,
            text,
            version,
        } = event
        else {
            if matches!(event, BufferEvent::HintsOutdated) {
                self.intel.inlays.outdated();
                self.intel.tokens.outdated();
                self.intel.lenses.outdated();
            }
            cx.notify();
            return;
        };
        if *editor == cx.entity_id() {
            return;
        }
        let diff;
        let edits: &[Edit] = match edits {
            Some(edits) => edits,
            None => {
                diff = text::ops::diff(&self.rope, text);
                diff.as_slice()
            }
        };
        // A view that had no text (filled in now) keeps its cursor at the start.
        let mut sels = if self.rope.len_chars() == 0 {
            self.sels.clone()
        } else {
            map_through_sequence(&self.sels, edits)
        };
        self.map_scope(edits);
        self.map_diff(edits);
        self.map_auto_closed(edits);
        self.intel_after_edit(edits);
        self.rope = text.clone();
        self.display.apply(edits, &self.rope);
        self.version = *version;
        let mut len = self.rope.len_chars();
        // Saving added the last line break: a cursor at the end stays on its line.
        let tidied = *editor == self.buffer.entity_id();
        if tidied && edits.first().is_some_and(|e| e.text == "\n") {
            len -= 1;
        }
        sels.map(|s| s.clamped(len));
        self.sels = sels;
        self.last_sels = self.sels.clone();
        self.marked_range = None;
        self.goal_cols.clear();
        self.expanded_to = None;
        self.next_match = None;
        self.coalescing = false;
        self.discard_armed = false;
        self.symbol_highlights_after_edit(cx);
        cx.emit(EditorEvent::Edited);
        cx.notify();
    }

    /// Reacts to another program changing the file: reloads it if there are no unsaved
    /// edits, otherwise keeps the edits and says so. Called when the tab or window is activated.
    pub fn check_disk(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.buffer.update(cx, |buffer, _| buffer.settle_writes());
        let doc = self.doc(cx);
        let name = doc.file_name();
        let dirty = doc.dirty;
        match doc.disk_status() {
            DiskStatus::Unchanged => {}
            DiskStatus::Deleted => {
                self.message =
                    Some(format!("{name} was deleted on disk. Save to recreate it.").into());
                cx.notify();
            }
            DiskStatus::Modified if dirty => {
                self.message = Some(format!(
                    "{name} changed on disk. Your unsaved edits are kept; saving will ask before overwriting."
                ).into());
                cx.notify();
            }
            DiskStatus::Modified => match self.reload(window, cx) {
                Ok(()) => {
                    self.message =
                        Some(load_warning(self.doc(cx)).unwrap_or_else(|| {
                            format!("Reloaded {name}: it changed on disk.").into()
                        }));
                }
                Err(err) => {
                    self.message = Some(format!("Could not reload {name}: {err}").into());
                    cx.notify();
                }
            },
        }
    }

    /// Replaces the text with the file's current contents, as one undoable step.
    /// Only the part that differs is replaced, so cursors elsewhere stay put.
    fn reload(&mut self, window: &mut Window, cx: &mut Context<Self>) -> anyhow::Result<()> {
        let Some(path) = self.doc(cx).path.clone() else {
            return Ok(());
        };
        let encoding = self.buffer.read(cx).encoding_choice();
        let fresh = Document::open_as(&path, encoding)?;
        if let Some(edit) = text::ops::diff(&self.rope, &fresh.rope) {
            let sels = map_through(&self.sels, std::slice::from_ref(&edit));
            self.commit_edits(&[edit], sels, false, window, cx);
        }
        // Take the file's encoding, line endings and disk state; nothing is unsaved now.
        self.buffer
            .update(cx, |buffer, cx| buffer.adopt_file_state(fresh, cx));
        Ok(())
    }

    /// Reads the file again as `encoding`. Not with unsaved changes, which that would lose.
    pub fn reopen_as(
        &mut self,
        encoding: &'static Encoding,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.buffer.update(cx, |buffer, _| buffer.settle_writes());
        let doc = self.doc(cx);
        let name = doc.file_name();
        self.message = Some(if doc.path.is_none() {
            "Save the file first: there is nothing to read again.".into()
        } else if doc.dirty {
            format!("{name} has unsaved changes: save or undo them first.").into()
        } else {
            let before = self.buffer.read(cx).encoding_choice();
            self.buffer
                .update(cx, |buffer, _| buffer.choose_encoding(Some(encoding)));
            match self.reload(window, cx) {
                Ok(()) => {
                    let doc = self.doc(cx);
                    let read_as = doc.encoding_label();
                    load_warning(doc).unwrap_or_else(|| match doc.encoding == encoding {
                        true => format!("{name} is read as {read_as}.").into(),
                        false => {
                            format!("{name} begins with a mark that says it is {read_as}.").into()
                        }
                    })
                }
                Err(err) => {
                    self.buffer
                        .update(cx, |buffer, _| buffer.choose_encoding(before));
                    format!("Could not reopen {name}: {err}").into()
                }
            }
        });
        cx.notify();
    }

    /// Changes how the text is written and saves it.
    pub fn save_as_format(&mut self, format: Format, window: &mut Window, cx: &mut Context<Self>) {
        match self.buffer.update(cx, |b, cx| b.set_format(format, cx)) {
            Ok(()) => self.save(&Save, window, cx),
            Err(why) => {
                self.message = Some(why.into());
                cx.notify();
            }
        }
    }

    /// Changes the line endings, from the next save on.
    pub fn set_crlf(&mut self, crlf: bool, cx: &mut Context<Self>) {
        let format = Format {
            crlf,
            ..self.doc(cx).format()
        };
        if let Err(why) = self.buffer.update(cx, |b, cx| b.set_format(format, cx)) {
            self.message = Some(why.into());
            cx.notify();
        }
    }

    /// A multi-line text box, such as the commit message: wraps, no gutter.
    pub fn text_box(cx: &mut Context<Self>) -> Self {
        let buffer = cx.new(|_| Buffer::new(Document::empty(), true));
        let mut editor = Self::for_buffer(buffer, cx);
        editor.text_box = true;
        editor
    }

    /// A multi-line text box that starts with `text`.
    pub fn text_box_with(text: &str, cx: &mut Context<Self>) -> Self {
        let mut doc = Document::empty();
        doc.rope = text.into();
        doc.crlf = false;
        let buffer = cx.new(|_| Buffer::new(doc, true));
        let mut editor = Self::for_buffer(buffer, cx);
        editor.text_box = true;
        editor
    }

    /// A one-line text input.
    pub fn single_line(cx: &mut Context<Self>) -> Self {
        let mut editor = Self::new(Document::empty(), cx);
        editor.single_line = true;
        editor
    }

    /// A one-line input for a secret: see [`Editor::masked`].
    pub fn masked_line(cx: &mut Context<Self>) -> Self {
        let mut editor = Self::single_line(cx);
        editor.masked = true;
        editor
    }

    pub fn text(&self) -> String {
        self.rope.to_string()
    }

    pub fn language_name(&self, cx: &App) -> &'static str {
        self.buffer.read(cx).language_name()
    }

    /// Whether this is an untouched, empty, untitled document that can be replaced.
    pub fn is_blank(&self, cx: &App) -> bool {
        let doc = self.doc(cx);
        doc.path.is_none() && !doc.dirty && self.rope.len_chars() == 0
    }

    /// Follows the file to a new path after it was renamed or moved (in the Explorer).
    /// The text, edits and undo history stay; the language is picked again. Every view
    /// of the document follows.
    pub fn set_path(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.buffer
            .update(cx, |buffer, cx| buffer.set_path(path, cx));
    }

    /// The text this editor shows.
    pub fn rope(&self) -> &Rope {
        &self.rope
    }

    // ---------------------------------------------------------------- cursor movement

    /// The primary (newest) selection: the one the view follows.
    pub fn primary(&self) -> Selection {
        self.sels.primary()
    }

    /// All selections, sorted.
    pub fn selections(&self) -> &Selections {
        &self.sels
    }

    /// Collapses to one cursor at `head`, or (with `extend`) moves the primary
    /// selection's head there and drops the other cursors.
    fn set_head(&mut self, head: usize, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        let head = head.min(self.rope().len_chars());
        let sel = if extend {
            Selection::new(self.sels.primary().anchor, head)
        } else {
            Selection::caret(head)
        };
        self.set_selection(sel, window, cx);
    }

    /// Replaces all selections with one.
    fn set_selection(&mut self, sel: Selection, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.rope().len_chars();
        self.set_selections(Selections::single(sel.clamped(len)), window, cx);
    }

    pub(crate) fn set_selections(
        &mut self,
        sels: Selections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.sels = sels;
        self.after_move(window, cx);
    }

    /// Selects `range` (char indices) and scrolls it into view.
    pub fn select_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.set_selection(Selection::new(range.start, range.end), window, cx);
    }

    /// Selects every range (char indices, any order) as its own cursor; the one at
    /// `primary` is followed by the view. Used for Select All Matches in the find bar.
    pub fn select_ranges(
        &mut self,
        ranges: &[Range<usize>],
        primary: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ranges.is_empty() || self.single_line {
            return;
        }
        let len = self.rope().len_chars();
        let list = ranges
            .iter()
            .map(|r| Selection::new(r.start, r.end).clamped(len))
            .collect();
        let capped = ranges.len() > MAX_SELECTIONS;
        self.set_selections(Selections::from_vec(list, primary), window, cx);
        if capped {
            self.too_many_cursors(cx);
        }
    }

    fn too_many_cursors(&mut self, cx: &mut Context<Self>) {
        self.message = Some(format!("Stopped at {MAX_SELECTIONS} cursors.").into());
        cx.notify();
    }

    fn after_move(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sels != self.last_sels {
            if self.cursor_history.len() == CURSOR_HISTORY_LIMIT {
                self.cursor_history.pop_front();
            }
            let previous = std::mem::replace(&mut self.last_sels, self.sels.clone());
            self.cursor_history.push_back(previous);
            self.cursor_future.clear();
        }
        self.goal_cols.clear();
        self.coalescing = false;
        self.autoscroll = true;
        self.message = None;
        self.intel_after_move();
        self.snippet_after_move();
        self.signature_follow(cx);
        self.symbol_highlights_after_move(cx);
        self.reveal_cursors();
        self.bump_activity();
        window.notify_text_selection_changed(&self.focus_handle);
        cx.emit(EditorEvent::SelectionChanged);
        cx.notify();
    }

    /// Keeps the cursor solid while the user is typing or moving.
    fn bump_activity(&mut self) {
        self.last_activity = Instant::now();
        self.cursor_visible = true;
    }

    /// Moves every cursor's head with `target`, extending (Shift) or collapsing.
    fn move_heads(
        &mut self,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        target: impl Fn(&Rope, usize) -> usize,
    ) {
        let rope = self.rope.clone();
        let len = rope.len_chars();
        let mut sels = self.sels.clone();
        let display = &self.display;
        sels.map(|s| {
            let head = target(&rope, s.head).min(len);
            let head = display.skip_hidden(&rope, head, head >= s.head);
            if extend {
                Selection::new(s.anchor, head)
            } else {
                Selection::caret(head)
            }
        });
        self.set_selections(sels, window, cx);
    }

    fn horizontal(
        &mut self,
        forward: bool,
        by_word: bool,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Without Shift, a selection collapses to its edge instead of moving.
        if !extend && !by_word {
            let mut sels = self.sels.clone();
            let rope = self.rope.clone();
            let display = &self.display;
            sels.map(|s| {
                let r = s.range();
                let head = match (s.is_empty(), forward) {
                    (false, true) => r.end,
                    (false, false) => r.start,
                    (true, true) => next_grapheme(&rope, s.head),
                    (true, false) => prev_grapheme(&rope, s.head),
                };
                Selection::caret(display.skip_hidden(&rope, head, forward))
            });
            return self.set_selections(sels, window, cx);
        }
        self.move_heads(extend, window, cx, |rope, head| match (forward, by_word) {
            (true, true) => word_right(rope, head),
            (false, true) => word_left(rope, head),
            (true, false) => next_grapheme(rope, head),
            (false, false) => prev_grapheme(rope, head),
        });
    }

    /// Where a cursor at `head` lands `lines` display rows away (folded lines are
    /// skipped, wrapped lines count each row), keeping screen column `goal` within the row.
    fn vertical_target(
        display: &DisplayMap,
        rope: &Rope,
        head: usize,
        lines: isize,
        goal: usize,
    ) -> usize {
        let row = display.row_of(rope, head);
        let last = display.row_count(rope) - 1;
        if lines < 0 && row == 0 {
            return 0;
        }
        if lines > 0 && row == last {
            return rope.len_chars();
        }
        let target = (row as isize + lines).clamp(0, last as isize) as usize;
        // Filler rows (between the lines of a diff side) hold no text: skip them.
        let target = display.text_row(rope, target, lines > 0);
        let (line, sub) = display.line_at_row(rope, target);
        let line_start = rope.line_to_char(line);
        let col = if display.wrap_cols().is_some() {
            let rows = display.line_rows(rope, line);
            let cols = rows.row(sub);
            let part = rope.slice(line_start + cols.start..line_start + cols.end);
            // Continuation rows start after their indent; the goal counts from the edge.
            let indent = if sub > 0 { rows.indent } else { 0 };
            let col = cols.start
                + col_for_visual_in(part, goal.saturating_sub(indent), display.tab_width());
            // A row that does not end the line hands its last column to the next row.
            if sub + 1 < rows.count() && col >= cols.end && cols.end > cols.start {
                cols.end - 1
            } else {
                col
            }
        } else {
            col_for_visual_in(rope.line(line), goal, display.tab_width())
        };
        snap_to_grapheme(rope, line_start + col)
    }

    /// Screen column of the cursor at `pos` within its row.
    fn visual_column(display: &DisplayMap, rope: &Rope, pos: usize) -> usize {
        let (line, col) = line_col(rope, pos);
        if display.wrap_cols().is_some() {
            let rows = display.line_rows(rope, line);
            let sub = rows.row_of(col);
            let start = rows.row(sub).start;
            let indent = if sub > 0 { rows.indent } else { 0 };
            let line_start = rope.line_to_char(line);
            indent
                + visual_col_in(
                    rope.slice(line_start + start..pos),
                    col - start,
                    display.tab_width(),
                )
        } else {
            visual_col_in(rope.line(line), col, display.tab_width())
        }
    }

    fn vertical(
        &mut self,
        lines: isize,
        extend: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rope = self.rope.clone();
        let goals: Vec<usize> = if self.goal_cols.len() == self.sels.len() {
            std::mem::take(&mut self.goal_cols)
        } else {
            self.sels
                .all()
                .iter()
                .map(|s| Self::visual_column(&self.display, &rope, s.head))
                .collect()
        };
        let list = self
            .sels
            .all()
            .iter()
            .zip(&goals)
            .map(|(s, &goal)| {
                let head = Self::vertical_target(&self.display, &rope, s.head, lines, goal);
                if extend {
                    Selection::new(s.anchor, head)
                } else {
                    Selection::caret(head)
                }
            })
            .collect();
        let sels = Selections::from_vec(list, self.sels.primary_index());
        let kept = sels.len() == goals.len();
        self.set_selections(sels, window, cx);
        // Cursors that merged lose their goals; the rest keep them.
        if kept {
            self.goal_cols = goals;
        }
    }

    fn page_lines(&self) -> isize {
        self.layout
            .as_ref()
            .map(|l| (f32::from(l.text_bounds.size.height) / l.line_height) as isize - 1)
            .unwrap_or(30)
            .max(1)
    }

    /// Home: jump to the first non-blank char, or to column 0 if already there.
    fn line_start(&mut self, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.move_heads(extend, window, cx, |rope, head| {
            let (line, col) = line_col(rope, head);
            let indent = line_text(rope, line)
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .count();
            char_at(rope, line, if col == indent { 0 } else { indent })
        });
    }

    fn line_end(&mut self, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.move_heads(extend, window, cx, |rope, head| {
            char_at(rope, rope.char_to_line(head), usize::MAX)
        });
    }

    fn move_left(&mut self, _: &MoveLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(false, false, false, w, cx)
    }
    fn move_right(&mut self, _: &MoveRight, w: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(true, false, false, w, cx)
    }
    fn select_left(&mut self, _: &SelectLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(false, false, true, w, cx)
    }
    fn select_right(&mut self, _: &SelectRight, w: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(true, false, true, w, cx)
    }
    fn move_word_left(&mut self, _: &MoveWordLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(false, true, false, w, cx)
    }
    fn move_word_right(&mut self, _: &MoveWordRight, w: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(true, true, false, w, cx)
    }
    fn select_word_left(&mut self, _: &SelectWordLeft, w: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(false, true, true, w, cx)
    }
    fn select_word_right(&mut self, _: &SelectWordRight, w: &mut Window, cx: &mut Context<Self>) {
        self.horizontal(true, true, true, w, cx)
    }
    fn move_up(&mut self, _: &MoveUp, w: &mut Window, cx: &mut Context<Self>) {
        if self.completion_key(MenuKey::Up, w, cx) {
            return;
        }
        self.vertical(-1, false, w, cx)
    }
    fn move_down(&mut self, _: &MoveDown, w: &mut Window, cx: &mut Context<Self>) {
        if self.completion_key(MenuKey::Down, w, cx) {
            return;
        }
        self.vertical(1, false, w, cx)
    }
    fn select_up(&mut self, _: &SelectUp, w: &mut Window, cx: &mut Context<Self>) {
        self.vertical(-1, true, w, cx)
    }
    fn select_down(&mut self, _: &SelectDown, w: &mut Window, cx: &mut Context<Self>) {
        self.vertical(1, true, w, cx)
    }
    fn page_up(&mut self, _: &PageUp, w: &mut Window, cx: &mut Context<Self>) {
        if self.completion_key(MenuKey::PageUp, w, cx) {
            return;
        }
        self.vertical(-self.page_lines(), false, w, cx)
    }
    fn page_down(&mut self, _: &PageDown, w: &mut Window, cx: &mut Context<Self>) {
        if self.completion_key(MenuKey::PageDown, w, cx) {
            return;
        }
        self.vertical(self.page_lines(), false, w, cx)
    }
    fn select_page_up(&mut self, _: &SelectPageUp, w: &mut Window, cx: &mut Context<Self>) {
        self.vertical(-self.page_lines(), true, w, cx)
    }
    fn select_page_down(&mut self, _: &SelectPageDown, w: &mut Window, cx: &mut Context<Self>) {
        self.vertical(self.page_lines(), true, w, cx)
    }
    fn move_line_start(&mut self, _: &MoveLineStart, w: &mut Window, cx: &mut Context<Self>) {
        self.line_start(false, w, cx)
    }
    fn move_line_end(&mut self, _: &MoveLineEnd, w: &mut Window, cx: &mut Context<Self>) {
        self.line_end(false, w, cx)
    }
    fn select_line_start(&mut self, _: &SelectLineStart, w: &mut Window, cx: &mut Context<Self>) {
        self.line_start(true, w, cx)
    }
    fn select_line_end(&mut self, _: &SelectLineEnd, w: &mut Window, cx: &mut Context<Self>) {
        self.line_end(true, w, cx)
    }
    fn move_doc_start(&mut self, _: &MoveDocStart, w: &mut Window, cx: &mut Context<Self>) {
        self.set_head(0, false, w, cx)
    }
    fn move_doc_end(&mut self, _: &MoveDocEnd, w: &mut Window, cx: &mut Context<Self>) {
        let end = self.rope().len_chars();
        self.set_head(end, false, w, cx)
    }
    fn select_doc_start(&mut self, _: &SelectDocStart, w: &mut Window, cx: &mut Context<Self>) {
        self.set_head(0, true, w, cx)
    }
    fn select_doc_end(&mut self, _: &SelectDocEnd, w: &mut Window, cx: &mut Context<Self>) {
        let end = self.rope().len_chars();
        self.set_head(end, true, w, cx)
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        let end = self.rope().len_chars();
        self.set_selection(Selection::new(0, end), window, cx);
    }

    // ---------------------------------------------------------------- multiple cursors

    /// Escape: closes what is open over the text, ends the snippet being filled in, and
    /// goes back to one cursor (the primary).
    fn remove_secondary_cursors(
        &mut self,
        _: &RemoveSecondaryCursors,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.completion_key(MenuKey::Close, w, cx)
            || self.close_signature(cx)
            || self.close_hover(cx)
            || self.close_change_peek(cx)
        {
            return;
        }
        let in_snippet = self.snippet.take().is_some();
        // From inside the peek too (Escape comes here when the peek does not use it).
        if self.close_peek(cx) {
            w.focus(&self.focus_handle, cx);
            return;
        }
        if self.sels.is_multiple() {
            let primary = self.sels.primary();
            self.set_selection(primary, w, cx);
        } else if !in_snippet {
            // Not ours to handle: let Escape close the find bar and the like.
            cx.propagate();
        }
    }

    /// Adds a cursor (or with `extend`, a selection) at `at`, or removes the cursor
    /// already there: Alt+Click.
    fn toggle_cursor_at(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) {
        let existing = self
            .sels
            .all()
            .iter()
            .position(|s| s.is_empty() && s.head == at);
        let mut sels = self.sels.clone();
        match existing {
            Some(index) if sels.is_multiple() => {
                // Removing a cursor starts no drag.
                self.is_selecting = false;
                sels.remove(index);
            }
            Some(_) => return,
            None => {
                if !sels.push(Selection::caret(at)) {
                    return self.too_many_cursors(cx);
                }
            }
        }
        self.set_selections(sels, window, cx);
    }

    /// Ctrl+Alt+Up / Down: a new cursor on the line above the topmost cursor (below the
    /// bottommost), at the same screen column. With `column`, a selection spanning the
    /// same columns as the edge selection (Column Select).
    fn add_cursor_vertically(
        &mut self,
        up: bool,
        column: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_line {
            return;
        }
        let rope = self.rope.clone();
        let edge = if up {
            self.sels.first()
        } else {
            self.sels.last()
        };
        let line = rope.char_to_line(edge.head);
        // The nearest line on screen above or below (folded lines are skipped).
        let target_line = if up {
            match line.checked_sub(1) {
                Some(l) => self.display.prev_visible(l),
                None => return,
            }
        } else if line + 1 < rope.len_lines() {
            self.display.next_visible(line + 1)
        } else {
            return;
        };
        if target_line >= rope.len_lines() || self.display.is_hidden(target_line) {
            return;
        }
        let tab = self.display.tab_width();
        let at = |pos: usize| {
            let col = col_for_visual_in(
                rope.line(target_line),
                line_visual_col(&rope, pos, tab),
                tab,
            );
            snap_to_grapheme(&rope, char_at(&rope, target_line, col))
        };
        let new = if column {
            Selection::new(at(edge.anchor), at(edge.head))
        } else {
            Selection::caret(at(edge.head))
        };
        let mut sels = self.sels.clone();
        if !sels.push(new) {
            return self.too_many_cursors(cx);
        }
        self.set_selections(sels, window, cx);
    }

    fn insert_cursor_above(
        &mut self,
        _: &InsertCursorAbove,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_cursor_vertically(true, false, w, cx);
    }

    fn insert_cursor_below(
        &mut self,
        _: &InsertCursorBelow,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.add_cursor_vertically(false, false, w, cx);
    }

    fn column_select_up(&mut self, _: &ColumnSelectUp, w: &mut Window, cx: &mut Context<Self>) {
        self.add_cursor_vertically(true, true, w, cx);
    }

    fn column_select_down(&mut self, _: &ColumnSelectDown, w: &mut Window, cx: &mut Context<Self>) {
        self.add_cursor_vertically(false, true, w, cx);
    }

    /// Shift+Alt+I: a cursor at the end of every selected line.
    fn insert_cursor_at_line_ends(
        &mut self,
        _: &InsertCursorAtEndOfEachLineSelected,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_line {
            return;
        }
        let rope = self.rope();
        let mut list = Vec::new();
        for s in self.sels.all() {
            if s.is_empty() {
                list.push(*s);
                continue;
            }
            let lines = ops::selected_lines(rope, s.anchor, s.head);
            let end = s.range().end;
            for line in lines {
                list.push(Selection::caret(char_at(rope, line, usize::MAX).min(end)));
                if list.len() >= MAX_SELECTIONS {
                    break;
                }
            }
        }
        let capped = list.len() >= MAX_SELECTIONS;
        let primary = list.len() - 1;
        self.set_selections(Selections::from_vec(list, primary), w, cx);
        if capped {
            self.too_many_cursors(cx);
        }
    }

    /// The text to look for in Ctrl+D / Ctrl+Shift+L: the primary selection, or the
    /// word at the cursor (then matched as a whole word). `None` when there is nothing.
    fn occurrence_query(&self) -> Option<(Range<usize>, String, bool)> {
        let primary = self.sels.primary();
        if primary.is_empty() {
            let word = word_range(self.rope(), primary.head);
            if word.is_empty()
                || !self
                    .rope()
                    .slice(word.clone())
                    .chars()
                    .any(|c| c.is_alphanumeric() || c == '_')
            {
                return None;
            }
            let text = self.rope().slice(word.clone()).to_string();
            return Some((word, text, true));
        }
        let r = primary.range();
        Some((r.clone(), self.rope().slice(r).to_string(), false))
    }

    /// Ctrl+D: select the word at the cursor, then add the next occurrence of the
    /// selection as another cursor (wrapping around), skipping ones already selected.
    fn add_selection_to_next_match(
        &mut self,
        _: &AddSelectionToNextFindMatch,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_line {
            return;
        }
        // A bare cursor first becomes a selection of its word.
        if self.sels.len() == 1 && self.sels.primary().is_empty() {
            let Some((word, _, _)) = self.occurrence_query() else {
                return;
            };
            self.select_range(word, w, cx);
            self.next_match = Some((self.sels.clone(), true));
            return;
        }
        let whole_word = match &self.next_match {
            Some((sels, whole_word)) if *sels == self.sels => *whole_word,
            _ => false,
        };
        let Some((range, needle, _)) = self.occurrence_query() else {
            return;
        };
        let options = FindOptions {
            case_sensitive: true,
            whole_word,
        };
        // Search on from the last cursor added, wrapping around once. Each match already
        // selected is skipped, so the loop runs at most once per cursor.
        let from = range.end;
        let rope = self.rope.clone();
        let selected = |m: &Range<usize>| {
            let all = self.sels.all();
            all.binary_search_by_key(&m.start, |s| s.range().start)
                .is_ok_and(|i| all[i].range() == *m)
        };
        let mut at = from;
        let mut wrapped = false;
        let mut found = None;
        for _ in 0..=self.sels.len() {
            let Some(m) = find_next(&rope, &needle, at, options) else {
                break;
            };
            if m.start < at {
                if wrapped {
                    break;
                }
                wrapped = true;
            }
            if wrapped && m.start >= from {
                break;
            }
            if !selected(&m) {
                found = Some(m);
                break;
            }
            at = m.end;
        }
        let Some(found) = found else {
            self.message = Some("No more occurrences.".into());
            return cx.notify();
        };
        let mut sels = self.sels.clone();
        if !sels.push(Selection::new(found.start, found.end)) {
            return self.too_many_cursors(cx);
        }
        self.set_selections(sels, w, cx);
        self.next_match = Some((self.sels.clone(), whole_word));
    }

    /// Ctrl+Shift+L / Ctrl+F2: a cursor on every occurrence of the selection (or of the
    /// word at the cursor).
    fn select_highlights(&mut self, _: &SelectHighlights, w: &mut Window, cx: &mut Context<Self>) {
        if self.single_line {
            return;
        }
        let Some((range, needle, whole_word)) = self.occurrence_query() else {
            return;
        };
        let options = FindOptions {
            case_sensitive: true,
            whole_word,
        };
        let matches = find_all(self.rope(), &needle, options);
        let primary = matches.iter().position(|m| *m == range).unwrap_or(0);
        self.select_ranges(&matches, primary, w, cx);
    }

    // ---------------------------------------------------------------- editing

    fn snapshot(&self, cx: &Context<Self>) -> Snapshot {
        Snapshot {
            rope: self.rope.clone(),
            sels: self.sels.clone(),
            editor: cx.entity_id(),
        }
    }

    /// Saves the current state for undo, unless this edit continues a run of typing.
    fn record_undo(&mut self, coalesce: bool, cx: &Context<Self>) {
        let snapshot = self.snapshot(cx);
        self.push_undo(snapshot, coalesce);
    }

    /// Saves `snapshot` (taken before an edit) for undo, with the edit's commit.
    fn push_undo(&mut self, snapshot: Snapshot, coalesce: bool) {
        // Should an edit ever record twice before committing, the older state is the
        // one to go back to.
        if self.pending.undo.is_none() {
            self.pending.undo = Some(UndoStep {
                snapshot,
                coalesce,
                continues: self.coalescing,
            });
        }
        self.coalescing = coalesce;
    }

    /// Changes `range` to `text` in this view's text, without touching selection or
    /// undo. The change goes to the buffer when the command finishes ([`Self::after_edit`]).
    fn splice(&mut self, range: Range<usize>, text: &str) {
        let syntax_edit = splice_rope(&mut self.rope, range.clone(), text);
        self.pending.edits.push(Edit::new(range, text));
        self.pending.syntax_edits.push(syntax_edit);
    }

    /// Commits the command's edits to the buffer, then does the bookkeeping.
    fn after_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let pending = std::mem::take(&mut self.pending);
        if self.buffer.read(cx).is_read_only() {
            // Put the text and cursors back as they were before the command.
            let sels = pending.undo.map(|step| step.snapshot.sels);
            self.resync(cx);
            if let Some(sels) = sels {
                self.sels = sels;
            }
            self.read_only_message(cx);
            return;
        }
        self.map_scope(&pending.edits);
        self.map_diff(&pending.edits);
        self.map_auto_closed(&pending.edits);
        self.intel_after_edit(&pending.edits);
        self.display.apply(&pending.edits, &self.rope);
        let commit = Commit {
            editor: cx.entity_id(),
            base: self.version,
            text: self.rope.clone(),
            edits: pending.edits,
            syntax_edits: pending.syntax_edits,
            undo: pending.undo,
        };
        match self
            .buffer
            .update(cx, |buffer, cx| buffer.commit(commit, cx))
        {
            Some(version) => self.version = version,
            None => {
                // This view's text was behind the document's (it never should be):
                // the edit was made on old text, so it is dropped, not applied.
                self.resync(cx);
                self.message =
                    Some("The file changed in another editor; that edit was not applied.".into());
                cx.notify();
                return;
            }
        }
        self.edited(window, cx);
    }

    /// Takes the buffer's current text, keeping the cursors in range.
    fn resync(&mut self, cx: &mut Context<Self>) {
        let buffer = self.buffer.read(cx);
        self.rope = buffer.doc.rope.clone();
        self.version = buffer.version();
        let len = self.rope.len_chars();
        self.sels.map(|s| s.clamped(len));
        if let Some(scope) = &mut self.find_scope {
            scope.map(|s| s.clamped(len));
        }
        self.display.apply(&[], &self.rope);
        self.pending = Pending::default();
        self.coalescing = false;
        self.auto_closed.clear();
    }

    /// What Find in Selection searches: the selected text, or the cursors' whole lines
    /// when nothing is selected.
    pub fn selection_scope(&self) -> Selections {
        let all = self.sels.all();
        let list: Vec<Selection> = if all.iter().any(|s| !s.is_empty()) {
            all.iter().filter(|s| !s.is_empty()).copied().collect()
        } else {
            all.iter()
                .map(|s| {
                    let line = self.rope.char_to_line(s.head);
                    let start = self.rope.line_to_char(line);
                    Selection::new(start, start + self.rope.line(line).len_chars())
                })
                .collect()
        };
        Selections::from_vec(list, 0)
    }

    /// Moves the find scope through `edits` (made one after another), as the cursors move.
    fn map_scope(&mut self, edits: &[Edit]) {
        if let Some(scope) = &self.find_scope
            && !edits.is_empty()
        {
            self.find_scope = Some(map_through_sequence(scope, edits));
        }
    }

    /// Moves the remembered closing characters through `edits` (made one after another);
    /// one an edit replaced is forgotten.
    fn map_auto_closed(&mut self, edits: &[Edit]) {
        if self.auto_closed.is_empty() || edits.is_empty() {
            return;
        }
        let descending = edits.windows(2).all(|w| w[1].range.end <= w[0].range.start);
        if descending {
            // Bottom-up edits are one set in the original text.
            let ascending: Vec<Edit> = edits.iter().rev().cloned().collect();
            text::pairs::map_through(&mut self.auto_closed, &ascending);
        } else {
            for edit in edits {
                text::pairs::map_through(&mut self.auto_closed, std::slice::from_ref(edit));
            }
        }
    }

    /// Forgets the closing characters no cursor is still working towards: one on a line
    /// without a cursor before it.
    fn prune_auto_closed(&mut self) {
        let (rope, all) = (&self.rope, self.sels.all());
        let len = rope.len_chars();
        self.auto_closed.retain(|&pos| {
            if pos >= len {
                return false;
            }
            // Heads rise with the selections, which are sorted and do not overlap.
            let before = all.partition_point(|s| s.head <= pos);
            before > 0 && rope.char_to_line(all[before - 1].head) == rope.char_to_line(pos)
        });
    }

    /// Bookkeeping after this view changed the text.
    fn edited(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        self.goal_cols.clear();
        // Edits move the cursors but are not cursor history.
        self.last_sels = self.sels.clone();
        self.discard_armed = false;
        self.autoscroll = true;
        self.message = None;
        self.bump_activity();
        self.symbol_highlights_after_edit(cx);
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(EditorEvent::Edited);
        cx.notify();
    }

    /// One-line inputs turn line breaks and tabs into spaces.
    fn clean_input<'a>(&self, text: &'a str) -> std::borrow::Cow<'a, str> {
        if self.single_line && text.contains(['\n', '\r', '\t']) {
            text.replace(['\n', '\r', '\t'], " ").into()
        } else {
            text.into()
        }
    }

    /// Replaces `range` with `text`, leaving one cursor after it.
    fn replace(
        &mut self,
        range: Range<usize>,
        text: &str,
        coalesce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = self.clean_input(text).into_owned();
        self.record_undo(coalesce, cx);
        self.splice(range.clone(), &text);
        self.sels = Selections::single(Selection::caret(range.start + text.chars().count()));
        self.after_edit(window, cx);
    }

    /// [`Self::commit_edits`] for the other modules of this crate (not coalesced).
    pub(crate) fn commit_edits_pub(
        &mut self,
        edits: &[Edit],
        sels: Selections,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.commit_edits(edits, sels, false, window, cx);
    }

    /// Applies `edits` (sorted, non-overlapping, in the current text) and then `sels`, as
    /// one undo step.
    fn commit_edits(
        &mut self,
        edits: &[Edit],
        sels: Selections,
        coalesce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if edits.is_empty() {
            if sels != self.sels {
                self.set_selections(sels, window, cx);
            }
            return;
        }
        self.record_undo(coalesce, cx);
        for edit in edits.iter().rev() {
            self.splice(edit.range.clone(), &edit.text);
        }
        let len = self.rope().len_chars();
        self.sels = sels;
        self.sels.map(|s| s.clamped(len));
        self.after_edit(window, cx);
    }

    /// Makes one edit at each cursor (see [`edit_each`]), as one undo step.
    fn edit_at_cursors(
        &mut self,
        coalesce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        mut f: impl FnMut(&Rope, usize, Selection) -> Option<(Range<usize>, String)>,
    ) {
        let rope = self.rope.clone();
        let (mut edits, mut sels) = edit_each(&self.sels, |i, s| f(&rope, i, s));
        self.mirror_tags(&rope, &mut edits, &mut sels, cx);
        self.commit_edits(&edits, sels, coalesce, window, cx);
    }

    /// Adds the edits that keep the other tag of each edited tag pair the same, where the
    /// user asked for that.
    fn mirror_tags(&self, rope: &Rope, edits: &mut Vec<Edit>, sels: &mut Selections, cx: &App) {
        if !self.single_line && self.buffer.read(cx).renames_tags() {
            let mirrored = text::tags::mirrored(rope, edits);
            if !mirrored.is_empty() {
                *sels = map_through(sels, &text::tags::after(&mirrored, edits));
                edits.extend(mirrored);
                edits.sort_by_key(|e| e.range.start);
            }
        }
    }

    /// Replaces several non-overlapping ranges (sorted) as one undo step.
    pub fn replace_ranges(
        &mut self,
        ranges: &[Range<usize>],
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if ranges.is_empty() {
            return;
        }
        self.record_undo(false, cx);
        for range in ranges.iter().rev() {
            self.splice(range.clone(), text);
        }
        let first = ranges[0].start;
        self.sels = Selections::single(Selection::caret(first + text.chars().count()));
        self.after_edit(window, cx);
    }

    /// Applies edits given as byte ranges into the current text (as from a search
    /// engine working on `rope.to_string()`), as one undo step. Ranges must be sorted
    /// and not overlap; ones that do not fit the current text are ignored. Cursors stay
    /// where they were, moved along with the text.
    pub fn apply_byte_edits(
        &mut self,
        edits: &[(Range<usize>, String)],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rope = self.rope();
        let len = rope.len_bytes();
        let mut last_end = 0;
        let mut converted = Vec::with_capacity(edits.len());
        for (range, text) in edits {
            if range.start < last_end || range.end > len || range.start > range.end {
                continue;
            }
            let (Ok(start), Ok(end)) = (
                rope.try_byte_to_char(range.start),
                rope.try_byte_to_char(range.end),
            ) else {
                continue;
            };
            converted.push(Edit::new(start..end, text.clone()));
            last_end = range.end;
        }
        let sels = map_through(&self.sels, &converted);
        self.commit_edits(&converted, sels, false, window, cx);
    }

    /// Applies edits made by a tool (a formatter, a rename, a code action), as one undo
    /// step: char ranges into the text at buffer version `version`, sorted and not
    /// overlapping. Cursors stay where they were, moved along with the text. Returns
    /// `false`, changing nothing, when the text is no longer that version or the edits
    /// do not fit it.
    pub fn apply_edits(
        &mut self,
        edits: &[Edit],
        version: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if version != self.version || self.version != self.buffer.read(cx).version() {
            return false;
        }
        let len = self.rope.len_chars();
        let fits = edits
            .iter()
            .all(|e| e.range.start <= e.range.end && e.range.end <= len)
            && edits.windows(2).all(|w| w[0].range.end <= w[1].range.start);
        if !fits {
            return false;
        }
        let sels = map_through(&self.sels, edits);
        self.commit_edits(edits, sels, false, window, cx);
        true
    }

    /// The buffer version this view's text is at.
    pub fn version(&self) -> u64 {
        self.version
    }

    /// Replaces all text (used to fill the find box) and selects it.
    pub fn set_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.rope().len_chars();
        self.replace(0..len, text, false, window, cx);
        let end = self.rope().len_chars();
        self.sels = Selections::single(Selection::new(0, end));
    }

    /// Types `text` at every cursor. While an input method is composing, it replaces
    /// the composition instead (input methods work at the primary cursor only).
    fn insert(&mut self, text: &str, coalesce: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(range) = self.marked_range.clone() {
            return self.replace(range, text, coalesce, window, cx);
        }
        let text = self.clean_input(text).into_owned();
        if self.type_pair(&text, coalesce, window, cx) {
            return;
        }
        self.edit_at_cursors(coalesce, window, cx, |_, _, s| {
            Some((s.range(), text.clone()))
        });
    }

    /// Types one bracket or quote with the language's pairs (see [`text::pairs`]): it
    /// closes itself, steps over its closing half, or wraps the selection. Returns
    /// `false`, changing nothing, when no cursor would do any of that.
    fn type_pair(
        &mut self,
        text: &str,
        coalesce: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let mut chars = text.chars();
        let (Some(typed), None) = (chars.next(), chars.next()) else {
            return false;
        };
        if self.single_line || typed.is_alphanumeric() || typed.is_whitespace() {
            return false;
        }
        self.prune_auto_closed();
        let rope = self.rope.clone();
        let buffer = self.buffer.read(cx);
        let settings = buffer.style().pairs;
        let ours = |pos: usize| self.auto_closed.binary_search(&pos).is_ok();
        let mut paired = false;
        // Where each pair's closing half went: (start of its edit, offset in the new text).
        let mut closers: Vec<(usize, usize)> = Vec::new();
        let (mut edits, mut sels) = edit_each_placed(&self.sels, |_, s| {
            let pairs = buffer.pairs_at(rope.char_to_byte(s.range().start));
            match text::pairs::on_type(&rope, s, typed, pairs, settings, ours) {
                Some(done) => {
                    paired = true;
                    if let Some(at) = done.closed_at {
                        closers.push((done.range.start, at));
                    }
                    Some((done.range, done.text, Some(done.selection)))
                }
                None => Some((s.range(), text.to_owned(), None)),
            }
        });
        if !paired {
            return false;
        }
        self.mirror_tags(&rope, &mut edits, &mut sels, cx);
        // The closing halves' places in the new text.
        let mut written = Vec::with_capacity(closers.len());
        let mut delta: isize = 0;
        for edit in &edits {
            if let Ok(i) = closers.binary_search_by_key(&edit.range.start, |c| c.0) {
                let start = (edit.range.start as isize + delta).max(0) as usize;
                written.push(start + closers[i].1);
            }
            delta += edit.text.chars().count() as isize - edit.range.len() as isize;
        }
        let version = self.version;
        self.commit_edits(&edits, sels, coalesce, window, cx);
        if self.version != version {
            for pos in written {
                if self.auto_closed.len() >= text::pairs::MAX_AUTO_CLOSED {
                    break;
                }
                if let Err(i) = self.auto_closed.binary_search(&pos) {
                    self.auto_closed.insert(i, pos);
                }
            }
        }
        true
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        self.delete_backward(window, cx);
        self.after_deleting(cx);
        self.signature_follow(cx);
    }

    fn delete_backward(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let single_line = self.single_line;
        let size = self.indent(cx).size();
        let settings = self.buffer.read(cx).style().pairs;
        // Each cursor's pairs, for deleting an empty pair whole.
        let pairs: Vec<&'static [(char, char)]> =
            if single_line || settings.delete == text::pairs::Overtype::Never {
                Vec::new()
            } else {
                self.prune_auto_closed();
                let buffer = self.buffer.read(cx);
                let all = self.sels.all();
                (all.iter())
                    .map(|s| buffer.pairs_at(self.rope.char_to_byte(s.head)))
                    .collect()
            };
        let auto_closed = self.auto_closed.clone();
        let ours = |pos: usize| auto_closed.binary_search(&pos).is_ok();
        self.edit_at_cursors(false, window, cx, |rope, i, s| {
            if !s.is_empty() {
                return Some((s.range(), String::new()));
            }
            let head = s.head;
            if head == 0 {
                return None;
            }
            if let Some(pair) = (pairs.get(i))
                .and_then(|pairs| text::pairs::on_backspace(rope, s, pairs, settings, ours))
            {
                return Some((pair, String::new()));
            }
            // Inside leading spaces, delete back to the previous level.
            let (_, col) = line_col(rope, head);
            let in_indent = col > 0 && rope.slice(head - col..head).chars().all(|c| c == ' ');
            let start = if !single_line && in_indent {
                let remove = match col % size {
                    0 => size,
                    n => n,
                };
                head - remove.min(col)
            } else {
                prev_grapheme(rope, head)
            };
            Some((start..head, String::new()))
        });
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        self.edit_at_cursors(false, window, cx, |rope, _, s| {
            if !s.is_empty() {
                Some((s.range(), String::new()))
            } else {
                (s.head < rope.len_chars())
                    .then(|| (s.head..next_grapheme(rope, s.head), String::new()))
            }
        });
        self.after_deleting(cx);
        self.signature_follow(cx);
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_at_cursors(false, window, cx, |rope, _, s| {
            let range = if s.is_empty() {
                word_left(rope, s.head)..s.head
            } else {
                s.range()
            };
            Some((range, String::new()))
        });
    }

    fn delete_word_right(
        &mut self,
        _: &DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.edit_at_cursors(false, window, cx, |rope, _, s| {
            let range = if s.is_empty() {
                s.head..word_right(rope, s.head)
            } else {
                s.range()
            };
            Some((range, String::new()))
        });
    }

    /// Enter: new line with the same indentation as the current one, at every cursor.
    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        if self.marked_range.is_none() && self.completion_key(MenuKey::Accept, window, cx) {
            return;
        }
        if self.marked_range.is_some() {
            return self.insert("\n", false, window, cx);
        }
        self.edit_at_cursors(false, window, cx, |rope, _, s| {
            let start = s.range().start;
            let (_, col) = line_col(rope, start);
            let indent: String = rope
                .slice(start - col..start)
                .chars()
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            Some((s.range(), format!("\n{indent}")))
        });
    }

    /// Whether any selection spans more than one line.
    fn spans_lines(&self) -> bool {
        let rope = self.rope();
        self.sels
            .all()
            .iter()
            .any(|s| ops::selected_lines(rope, s.anchor, s.head).len() > 1)
    }

    fn tab(&mut self, _: &Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.completion_key(MenuKey::Accept, window, cx) {
            return;
        }
        if self.snippet_go(true, window, cx) {
            return;
        }
        if !self.single_line && self.spans_lines() {
            return self.indent_selected_lines(true, window, cx);
        }
        let indent = self.indent(cx);
        self.edit_at_cursors(false, window, cx, |rope, _, s| {
            let start = s.range().start;
            let column = line_visual_col(rope, start, indent.tab_width());
            Some((s.range(), indent.at_column(column)))
        });
    }

    fn outdent(&mut self, _: &Outdent, window: &mut Window, cx: &mut Context<Self>) {
        if self.snippet_go(false, window, cx) {
            return;
        }
        if !self.single_line {
            self.indent_selected_lines(false, window, cx);
        }
    }

    /// Adds or removes one level of indentation on every line any selection touches,
    /// keeping the selections on their text.
    fn indent_selected_lines(&mut self, indent: bool, window: &mut Window, cx: &mut Context<Self>) {
        let rope = self.rope.clone();
        let groups = line_groups(&self.sels, |s| ops::selected_lines(&rope, s.anchor, s.head));
        let style = self.indent(cx);
        let unit = style.unit();
        let mut edits = Vec::new();
        for line in groups.into_iter().flat_map(|(lines, _)| lines) {
            let start = rope.line_to_char(line);
            if indent {
                edits.push(Edit::new(start..start, unit.clone()));
            } else {
                let mut chars = rope.line(line).chars();
                let n = match chars.next() {
                    Some('\t') => 1,
                    Some(' ') => {
                        1 + chars
                            .take(style.size() - 1)
                            .take_while(|c| *c == ' ')
                            .count()
                    }
                    _ => 0,
                };
                if n > 0 {
                    edits.push(Edit::new(start..start + n, ""));
                }
            }
        }
        let sels = map_through(&self.sels, &edits);
        self.commit_edits(&edits, sels, false, window, cx);
    }

    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        self.restore(true, window, cx);
    }

    fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        self.restore(false, window, cx);
    }

    /// Undo (or redo, when `redo`) for a view that is not shown: the text behind an
    /// extension's editor of the file, where the user pressed it.
    pub fn undo_step(&mut self, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.restore(!redo, window, cx);
    }

    /// Undoes or redoes one step of the document's history. A step made in this view
    /// brings back its cursors; one made in another view puts the cursor at the change.
    /// Says this view's text cannot be changed.
    fn read_only_message(&mut self, cx: &mut Context<Self>) {
        self.message = self.buffer.read(cx).why_read_only().map(Into::into);
        cx.notify();
    }

    /// Whether the document can only be read (a version from Git, for example).
    pub fn is_read_only(&self, cx: &App) -> bool {
        self.buffer.read(cx).is_read_only()
    }

    fn restore(&mut self, undo: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return self.read_only_message(cx);
        }
        let (me, base, sels) = (cx.entity_id(), self.version, self.sels.clone());
        let Some(restored) = self
            .buffer
            .update(cx, |buffer, cx| buffer.restore(undo, me, base, sels, cx))
        else {
            return;
        };
        let old = std::mem::replace(&mut self.rope, restored.text);
        self.version = restored.version;
        self.snippet = None;
        self.auto_closed.clear();
        let change = text::ops::diff(&old, &self.rope);
        self.map_scope(change.as_slice());
        self.map_diff(change.as_slice());
        self.display.apply(change.as_slice(), &self.rope);
        self.sels = match restored.sels {
            Some(sels) => sels,
            None => match change {
                Some(edit) => Selections::single(Selection::caret(
                    edit.range.start + edit.text.chars().count(),
                )),
                None => self.sels.clone(),
            },
        };
        let len = self.rope.len_chars();
        self.sels.map(|s| s.clamped(len));
        self.coalescing = false;
        self.edited(window, cx);
    }

    // ---------------------------------------------------------------- clipboard

    /// Whether copy and cut act on whole lines: in a full editor when no cursor has a
    /// selection, like VS Code.
    fn copies_lines(&self) -> bool {
        !self.single_line && self.sels.all().iter().all(|s| s.is_empty())
    }

    /// The whole line (with its line break) at `pos`.
    fn line_range_at(rope: &Rope, pos: usize) -> Range<usize> {
        let line = rope.char_to_line(pos);
        let end = if line + 1 < rope.len_lines() {
            rope.line_to_char(line + 1)
        } else {
            rope.len_chars()
        };
        rope.line_to_char(line)..end
    }

    /// What copy puts on the clipboard: each cursor's line or selection. Several
    /// selections are joined by line breaks, so pasting at as many cursors gives each
    /// one its own part back.
    fn copy_text(&self) -> String {
        let rope = self.rope();
        let mut text = String::new();
        if self.copies_lines() {
            let mut last_line = None;
            for s in self.sels.all() {
                let line = rope.char_to_line(s.head);
                if last_line != Some(line) {
                    text.extend(rope.slice(Self::line_range_at(rope, s.head)).chunks());
                    last_line = Some(line);
                }
            }
        } else {
            for (i, s) in self.sels.all().iter().enumerate() {
                if i > 0 {
                    text.push('\n');
                }
                text.extend(rope.slice(s.range()).chunks());
            }
        }
        text
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if self.masked {
            return;
        }
        let text = self.copy_text();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.masked {
            return;
        }
        let text = self.copy_text();
        if text.is_empty() {
            return;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(text));
        let lines = self.copies_lines();
        self.edit_at_cursors(false, window, cx, |rope, _, s| {
            let range = if lines {
                Self::line_range_at(rope, s.head)
            } else {
                s.range()
            };
            Some((range, String::new()))
        });
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return;
        };
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        // As many lines as cursors: each cursor gets one.
        if self.sels.is_multiple() && self.marked_range.is_none() {
            let body = text.strip_suffix('\n').unwrap_or(&text);
            let parts: Vec<&str> = body.split('\n').collect();
            if parts.len() == self.sels.len() {
                return self.edit_at_cursors(false, window, cx, |_, i, s| {
                    Some((s.range(), parts[i].to_string()))
                });
            }
        }
        self.insert(&text, false, window, cx);
    }

    // ---------------------------------------------------------------- line and selection commands

    /// Applies a computed change as one undo step, leaving its one selection.
    fn apply_change(&mut self, change: Change, window: &mut Window, cx: &mut Context<Self>) {
        let sels = Selections::single(Selection::new(change.anchor, change.head));
        self.commit_edits(&change.edits, sels, false, window, cx);
    }

    /// Runs an operation (from `text::ops`) at every cursor, in full editors only, as
    /// one undo step. `scope` says whether it runs per selection, once per block of
    /// touching lines, or once for the whole document.
    fn run_op(
        &mut self,
        scope: Scope,
        window: &mut Window,
        cx: &mut Context<Self>,
        op: impl Fn(&Rope, usize, usize) -> Option<Change>,
    ) {
        if self.single_line {
            return;
        }
        if !self.sels.is_multiple() {
            let s = self.sels.primary();
            if let Some(change) = op(&self.rope, s.anchor, s.head) {
                self.apply_change(change, window, cx);
            }
            return;
        }
        let primary = self.sels.primary();
        if scope == Scope::Document {
            if let Some(change) = op(&self.rope, primary.anchor, primary.head) {
                let sels = map_through(&self.sels, &change.edits);
                self.commit_edits(&change.edits, sels, false, window, cx);
            }
            return;
        }
        let (targets, primary_target): (Vec<Selection>, usize) = match scope {
            Scope::Lines => {
                let rope = &self.rope;
                let groups =
                    line_groups(&self.sels, |s| ops::selected_lines(rope, s.anchor, s.head));
                let p = primary.range();
                let at = groups
                    .iter()
                    .position(|(_, span)| span.start <= p.start && p.end <= span.end)
                    .unwrap_or(0);
                let targets = groups
                    .into_iter()
                    .map(|(_, span)| Selection::new(span.start, span.end))
                    .collect();
                (targets, at)
            }
            _ => (self.sels.all().to_vec(), self.sels.primary_index()),
        };
        // Taking a snapshot is O(1) (ropes share structure); it is kept only if
        // something changed.
        let snapshot = self.snapshot(cx);
        let pending = &mut self.pending;
        let Some(sels) = apply_each(&mut self.rope, &targets, primary_target, op, |rope, e| {
            pending
                .syntax_edits
                .push(splice_rope(rope, e.range.clone(), &e.text));
            pending.edits.push(e.clone());
        }) else {
            return;
        };
        self.push_undo(snapshot, false);
        self.sels = sels;
        self.after_edit(window, cx);
    }

    fn delete_line(&mut self, _: &DeleteLine, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Lines, w, cx, |r, a, h| {
            Some(ops::delete_lines(r, a, h))
        });
    }

    fn move_line_up(&mut self, _: &MoveLineUp, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Lines, w, cx, |r, a, h| {
            ops::move_lines(r, a, h, true)
        });
    }

    fn move_line_down(&mut self, _: &MoveLineDown, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Lines, w, cx, |r, a, h| {
            ops::move_lines(r, a, h, false)
        });
    }

    fn copy_line_up(&mut self, _: &CopyLineUp, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Lines, w, cx, |r, a, h| {
            Some(ops::copy_lines(r, a, h, true))
        });
    }

    fn copy_line_down(&mut self, _: &CopyLineDown, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Lines, w, cx, |r, a, h| {
            Some(ops::copy_lines(r, a, h, false))
        });
    }

    fn duplicate_selection(
        &mut self,
        _: &DuplicateSelection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_op(Scope::Selections, w, cx, |r, a, h| {
            Some(ops::duplicate_selection(r, a, h))
        });
    }

    fn insert_line_below(&mut self, _: &InsertLineBelow, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Selections, w, cx, |r, _, h| {
            Some(ops::insert_line(r, h, true))
        });
    }

    fn insert_line_above(&mut self, _: &InsertLineAbove, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Selections, w, cx, |r, _, h| {
            Some(ops::insert_line(r, h, false))
        });
    }

    fn indent_lines_action(&mut self, _: &IndentLines, w: &mut Window, cx: &mut Context<Self>) {
        if !self.single_line {
            self.indent_selected_lines(true, w, cx);
        }
    }

    fn outdent_lines_action(&mut self, _: &OutdentLines, w: &mut Window, cx: &mut Context<Self>) {
        if !self.single_line {
            self.indent_selected_lines(false, w, cx);
        }
    }

    /// How comments are written at the cursor: after the indentation of the first line that
    /// is selected.
    fn comment_tokens(&self, cx: &App) -> Option<syntax::CommentTokens> {
        let rope = self.rope();
        let line = rope.char_to_line(self.sels.primary().range().start);
        let text = rope
            .line(line)
            .chars()
            .take_while(|c| matches!(c, ' ' | '\t'));
        let at = rope.line_to_char(line) + text.count();
        self.buffer
            .read(cx)
            .comment_tokens_at(rope.char_to_byte(at))
    }

    fn line_comment(&mut self, mode: CommentMode, w: &mut Window, cx: &mut Context<Self>) {
        let tokens = self.comment_tokens(cx);
        match tokens.and_then(|t| t.line) {
            Some(token) => self.run_op(Scope::Lines, w, cx, |r, a, h| {
                ops::toggle_line_comment(r, a, h, token, mode)
            }),
            // Languages with only block comments (HTML, CSS) comment each line that way.
            None => match tokens.and_then(|t| t.block) {
                Some((open, close)) => self.block_comment_lines(open, close, w, cx),
                None => self.no_comment_syntax(cx),
            },
        }
    }

    /// Wraps the selected lines (whole lines) in a block comment, or unwraps them.
    fn block_comment_lines(
        &mut self,
        open: &str,
        close: &str,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_op(Scope::Lines, w, cx, |r, a, h| {
            let lines = ops::selected_lines(r, a, h);
            let start = r.line_to_char(lines.start)
                + r.line(lines.start)
                    .chars()
                    .take_while(|c| c.is_whitespace() && *c != '\n')
                    .count();
            let last = lines.end - 1;
            let end = r.line_to_char(last) + text::line_len(r, last);
            (start < end).then(|| ops::toggle_block_comment(r, start, end, open, close))
        });
    }

    fn no_comment_syntax(&mut self, cx: &mut Context<Self>) {
        self.message =
            Some(format!("No comment syntax known for {}", self.language_name(cx)).into());
        cx.notify();
    }

    fn toggle_line_comment(
        &mut self,
        _: &ToggleLineComment,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.line_comment(CommentMode::Toggle, w, cx);
    }

    fn add_line_comment(&mut self, _: &AddLineComment, w: &mut Window, cx: &mut Context<Self>) {
        self.line_comment(CommentMode::Add, w, cx);
    }

    fn remove_line_comment(
        &mut self,
        _: &RemoveLineComment,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.line_comment(CommentMode::Remove, w, cx);
    }

    fn toggle_block_comment(
        &mut self,
        _: &ToggleBlockComment,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match self.comment_tokens(cx).and_then(|t| t.block) {
            Some((open, close)) => self.run_op(Scope::Selections, w, cx, |r, a, h| {
                Some(ops::toggle_block_comment(r, a, h, open, close))
            }),
            None => self.no_comment_syntax(cx),
        }
    }

    /// The bracket pair at or around `head`, as char indices.
    fn bracket_pair(&self, head: usize, cx: &App) -> Option<(usize, usize)> {
        let rope = self.rope();
        // A tree still catching up with an edit could point at the wrong text.
        if let Some(syntax) = &self.buffer.read(cx).syntax
            && syntax.is_current()
        {
            let (open, close) = syntax.bracket_pair(rope.char_to_byte(head))?;
            return Some((rope.byte_to_char(open), rope.byte_to_char(close)));
        }
        ops::matching_bracket(rope, head, BRACKET_SCAN_LIMIT)
    }

    fn jump_to_bracket(&mut self, _: &JumpToBracket, w: &mut Window, cx: &mut Context<Self>) {
        let mut sels = self.sels.clone();
        sels.map(|s| match self.bracket_pair(s.head, cx) {
            // On (or just after) one bracket: go to its partner. Inside: the closing one.
            Some((open, close)) if s.head == close || s.head == close + 1 => Selection::caret(open),
            Some((_, close)) => Selection::caret(close),
            None => s,
        });
        self.set_selections(sels, w, cx);
    }

    fn select_to_bracket(&mut self, _: &SelectToBracket, w: &mut Window, cx: &mut Context<Self>) {
        let mut sels = self.sels.clone();
        sels.map(|s| match self.bracket_pair(s.head, cx) {
            Some((open, close)) => Selection::new(open, close + 1),
            None => s,
        });
        self.set_selections(sels, w, cx);
    }

    fn trim_trailing_whitespace(
        &mut self,
        _: &TrimTrailingWhitespace,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_op(Scope::Document, w, cx, ops::trim_trailing_whitespace);
    }

    fn transform_to_uppercase(
        &mut self,
        _: &TransformToUppercase,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_op(Scope::Selections, w, cx, |r, a, h| {
            ops::transform_case(r, a, h, Case::Upper)
        });
    }

    fn transform_to_lowercase(
        &mut self,
        _: &TransformToLowercase,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_op(Scope::Selections, w, cx, |r, a, h| {
            ops::transform_case(r, a, h, Case::Lower)
        });
    }

    fn transform_to_titlecase(
        &mut self,
        _: &TransformToTitlecase,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_op(Scope::Selections, w, cx, |r, a, h| {
            ops::transform_case(r, a, h, Case::Title)
        });
    }

    fn join_lines(&mut self, _: &JoinLines, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Lines, w, cx, ops::join_lines);
    }

    fn transpose_letters(&mut self, _: &TransposeLetters, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Selections, w, cx, |r, _, h| {
            ops::transpose_letters(r, h)
        });
    }

    fn sort_ascending(&mut self, _: &SortLinesAscending, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Lines, w, cx, |r, a, h| {
            ops::sort_lines(r, a, h, false)
        });
    }

    fn sort_descending(&mut self, _: &SortLinesDescending, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Lines, w, cx, |r, a, h| {
            ops::sort_lines(r, a, h, true)
        });
    }

    fn delete_to_line_start(
        &mut self,
        _: &DeleteToLineStart,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_op(Scope::Selections, w, cx, |r, a, h| {
            ops::delete_to_line_edge(r, a, h, true)
        });
    }

    fn delete_to_line_end(&mut self, _: &DeleteToLineEnd, w: &mut Window, cx: &mut Context<Self>) {
        self.run_op(Scope::Selections, w, cx, |r, a, h| {
            ops::delete_to_line_edge(r, a, h, false)
        });
    }

    fn expand_line_selection(
        &mut self,
        _: &ExpandLineSelection,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_line {
            return;
        }
        let mut sels = self.sels.clone();
        sels.map(|s| {
            let (anchor, head) = ops::expand_line_selection(self.rope(), s.anchor, s.head);
            Selection::new(anchor, head)
        });
        self.set_selections(sels, w, cx);
    }

    /// The next larger syntactic range around `range`: from the syntax tree when there is
    /// one, otherwise word, then line, then the whole file.
    fn larger_range(&self, range: Range<usize>, cx: &App) -> Option<Range<usize>> {
        let rope = self.rope();
        // A tree still catching up with an edit could point at the wrong text.
        if let Some(syntax) = &self.buffer.read(cx).syntax
            && syntax.is_current()
        {
            let bytes = rope.char_to_byte(range.start)..rope.char_to_byte(range.end);
            let r = syntax.expand_selection(bytes)?;
            return Some(rope.byte_to_char(r.start)..rope.byte_to_char(r.end));
        }
        let word = text::word_range(rope, range.start);
        if range.is_empty() && !word.is_empty() {
            return Some(word);
        }
        let line = rope.char_to_line(range.start);
        let line_range =
            rope.line_to_char(line)..rope.line_to_char(line) + text::line_len(rope, line);
        if line_range.start <= range.start && range.end <= line_range.end && line_range != range {
            return Some(line_range);
        }
        let all = 0..rope.len_chars();
        (all != range).then_some(all)
    }

    /// Shift+Alt+Right: grows every selection to the next larger syntax node.
    fn expand_selection(&mut self, _: &ExpandSelection, w: &mut Window, cx: &mut Context<Self>) {
        if self.expanded_to.as_ref() != Some(&self.sels) {
            self.expand_stack.clear();
        }
        let mut sels = self.sels.clone();
        let mut grew = false;
        sels.map(|s| match self.larger_range(s.range(), cx) {
            Some(r) => {
                grew = true;
                Selection::new(r.start, r.end)
            }
            None => s,
        });
        if !grew {
            return;
        }
        self.expand_stack.push(self.sels.clone());
        self.set_selections(sels, w, cx);
        self.expanded_to = Some(self.sels.clone());
    }

    fn shrink_selection(&mut self, _: &ShrinkSelection, w: &mut Window, cx: &mut Context<Self>) {
        if self.expanded_to.as_ref() != Some(&self.sels) {
            return;
        }
        if let Some(previous) = self.expand_stack.pop() {
            self.set_selections(previous, w, cx);
            self.expanded_to = Some(self.sels.clone());
        }
    }

    fn cursor_undo(&mut self, _: &CursorUndo, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(previous) = self.cursor_history.pop_back() {
            self.cursor_future.push(self.sels.clone());
            self.restore_selections(previous, w, cx);
        }
    }

    fn cursor_redo(&mut self, _: &CursorRedo, w: &mut Window, cx: &mut Context<Self>) {
        if let Some(next) = self.cursor_future.pop() {
            self.cursor_history.push_back(self.sels.clone());
            self.restore_selections(next, w, cx);
        }
    }

    /// Sets the selections without recording them as cursor history.
    fn restore_selections(&mut self, mut sels: Selections, w: &mut Window, cx: &mut Context<Self>) {
        let len = self.rope().len_chars();
        sels.map(|s| s.clamped(len));
        self.sels = sels;
        self.last_sels = self.sels.clone();
        let future = std::mem::take(&mut self.cursor_future);
        self.after_move(w, cx);
        self.cursor_future = future;
    }

    // ---------------------------------------------------------------- folding

    /// Unfolds whatever hides a cursor (Go to Line, find, undo and the like may put one
    /// there; moving the cursor never does).
    fn reveal_cursors(&mut self) {
        if !self.display.has_folds() {
            return;
        }
        let rope = self.rope.clone();
        let hidden: Vec<usize> = self
            .sels
            .all()
            .iter()
            .map(|s| rope.char_to_line(s.head))
            .filter(|&l| self.display.is_hidden(l))
            .collect();
        if hidden.is_empty() {
            return;
        }
        self.display.unfold_where(&rope, |f| {
            let i = hidden.partition_point(|&l| l <= f.start);
            hidden.get(i).is_some_and(|&l| l <= f.end)
        });
    }

    /// Lines with a cursor, once each, in order.
    fn cursor_lines(&self) -> Vec<usize> {
        let mut lines: Vec<usize> = self
            .sels
            .all()
            .iter()
            .map(|s| self.rope.char_to_line(s.head))
            .collect();
        lines.dedup();
        lines
    }

    /// The region to fold for `line`: its own or the innermost around it, going
    /// outward past regions already folded.
    fn region_to_fold(&self, line: usize) -> Option<FoldRegion> {
        let mut region = region_at(&self.rope, line, FOLD_SCAN_LINES, self.display.tab_width())?;
        while self.display.fold_at(region.start) == Some(region) {
            region = enclosing_region(
                &self.rope,
                region.start,
                FOLD_SCAN_LINES,
                self.display.tab_width(),
            )?;
        }
        Some(region)
    }

    /// After folding: cursors that ended up inside hidden lines move to the end of the
    /// fold's first line, and the view repaints.
    fn folds_changed(&mut self, folded: bool, window: &mut Window, cx: &mut Context<Self>) {
        if folded && self.display.has_folds() {
            let rope = self.rope.clone();
            let display = &self.display;
            let mut sels = self.sels.clone();
            sels.map(|s| {
                if display.is_hidden(rope.char_to_line(s.head)) {
                    Selection::caret(display.skip_hidden(&rope, s.head, false))
                } else {
                    s
                }
            });
            if sels != self.sels {
                return self.set_selections(sels, window, cx);
            }
        }
        self.goal_cols.clear();
        self.autoscroll = true;
        cx.notify();
    }

    /// Folds the region at each line, or unfolds it if it is folded (gutter clicks and
    /// Toggle Fold).
    fn toggle_fold_at(&mut self, lines: &[usize], window: &mut Window, cx: &mut Context<Self>) {
        if self.single_line {
            return;
        }
        let rope = self.rope.clone();
        let (unfold, fold): (Vec<usize>, Vec<usize>) = lines
            .iter()
            .partition(|&&l| self.display.fold_at(l).is_some());
        let mut folded = false;
        if !unfold.is_empty() {
            self.display
                .unfold_where(&rope, |f| unfold.binary_search(&f.start).is_ok());
        }
        for line in fold {
            if let Some(region) = self.region_to_fold(line) {
                folded |= self.display.fold(&rope, region);
            }
        }
        self.folds_changed(folded, window, cx);
    }

    fn fold_action(&mut self, _: &Fold, window: &mut Window, cx: &mut Context<Self>) {
        if self.single_line {
            return;
        }
        let rope = self.rope.clone();
        let mut folded = false;
        for line in self.cursor_lines() {
            if let Some(region) = self.region_to_fold(line) {
                folded |= self.display.fold(&rope, region);
            }
        }
        self.folds_changed(folded, window, cx);
    }

    fn unfold_action(&mut self, _: &Unfold, window: &mut Window, cx: &mut Context<Self>) {
        let rope = self.rope.clone();
        let lines = self.cursor_lines();
        self.display
            .unfold_where(&rope, |f| lines.binary_search(&f.start).is_ok());
        self.folds_changed(false, window, cx);
    }

    fn toggle_fold_action(&mut self, _: &ToggleFold, window: &mut Window, cx: &mut Context<Self>) {
        let lines = self.cursor_lines();
        self.toggle_fold_at(&lines, window, cx);
    }

    /// F9: a breakpoint on each cursor's line, or none where there was one.
    fn toggle_breakpoint(&mut self, _: &ToggleBreakpoint, _: &mut Window, cx: &mut Context<Self>) {
        if self.single_line || self.text_box || self.diff.is_some() {
            return;
        }
        let lines = self.cursor_lines();
        self.toggle_breakpoints_at(&lines, cx);
    }

    fn toggle_breakpoints_at(&mut self, lines: &[usize], cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            self.message = Some("Breakpoints can only be set in files.".into());
            return cx.notify();
        }
        self.buffer
            .update(cx, |b, cx| b.toggle_breakpoints(lines, cx));
    }

    /// Whether the completion list is open.
    pub fn shows_suggestions(&self) -> bool {
        self.intel.has_menu()
    }

    /// Whether the popup with a call's parameters is open.
    pub fn shows_parameter_hints(&self) -> bool {
        self.intel.signature.is_open()
    }

    /// The line where the primary cursor is (0-based).
    pub fn cursor_line(&self) -> usize {
        self.rope.char_to_line(self.sels.primary().head)
    }

    fn fold_all(&mut self, _: &FoldAll, window: &mut Window, cx: &mut Context<Self>) {
        if self.single_line {
            return;
        }
        let rope = self.rope.clone();
        let regions = indent_regions(
            &rope,
            0..rope.len_lines(),
            MAX_FOLDS + 1,
            self.display.tab_width(),
        );
        let capped = regions.len() > MAX_FOLDS;
        let folded = self.display.fold_many(&rope, regions) > 0;
        self.folds_changed(folded, window, cx);
        if capped {
            self.message = Some(format!("Stopped at {MAX_FOLDS} folded regions.").into());
        }
    }

    fn fold_all_comments(
        &mut self,
        _: &FoldAllBlockComments,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_line {
            return;
        }
        let version = self.version();
        let scan = (self.buffer.read(cx).syntax.as_ref()).map(|s| s.comment_scan(&self.rope));
        let Some(scan) = scan else {
            self.message = Some("Comments are not known for this language.".into());
            return cx.notify();
        };
        cx.spawn_in(window, async move |this, cx| {
            let comments = cx.background_spawn(async move { scan.run() }).await;
            this.update_in(cx, |this, window, cx| {
                // Typed meanwhile: the lines are no longer the ones that were found.
                if this.version() != version {
                    return;
                }
                let rope = this.rope.clone();
                let regions = comments
                    .into_iter()
                    .map(|(start, end)| FoldRegion { start, end });
                let folded = this.display.fold_many(&rope, regions) > 0;
                this.folds_changed(folded, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn unfold_all(&mut self, _: &UnfoldAll, window: &mut Window, cx: &mut Context<Self>) {
        let rope = self.rope.clone();
        self.display.unfold_where(&rope, |_| true);
        self.folds_changed(false, window, cx);
    }

    /// The region at each cursor and every region inside it.
    fn regions_under_cursors(&self) -> Vec<FoldRegion> {
        let mut out = Vec::new();
        for line in self.cursor_lines() {
            let outer = self
                .display
                .fold_at(line)
                .or_else(|| region_at(&self.rope, line, FOLD_SCAN_LINES, self.display.tab_width()));
            if let Some(outer) = outer {
                out.extend(indent_regions(
                    &self.rope,
                    outer.start..outer.end + 1,
                    MAX_FOLDS,
                    self.display.tab_width(),
                ));
            }
        }
        out
    }

    fn fold_recursively(
        &mut self,
        _: &FoldRecursively,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.single_line {
            return;
        }
        let rope = self.rope.clone();
        let regions = self.regions_under_cursors();
        let folded = self.display.fold_many(&rope, regions) > 0;
        self.folds_changed(folded, window, cx);
    }

    fn unfold_recursively(
        &mut self,
        _: &UnfoldRecursively,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rope = self.rope.clone();
        let spans: Vec<(usize, usize)> = self
            .cursor_lines()
            .into_iter()
            .filter_map(|line| {
                self.display
                    .fold_at(line)
                    .or_else(|| region_at(&rope, line, FOLD_SCAN_LINES, self.display.tab_width()))
            })
            .map(|r| (r.start, r.end))
            .collect();
        self.display.unfold_where(&rope, |f| {
            spans.iter().any(|&(s, e)| f.start >= s && f.start <= e)
        });
        self.folds_changed(false, window, cx);
    }

    /// Height of one line in pixels, as last painted (it changes with zoom).
    pub fn line_height(&self) -> f32 {
        self.layout
            .as_ref()
            .map(|l| l.line_height)
            .unwrap_or(theme::LINE_HEIGHT)
    }

    fn scroll_by_lines(&mut self, lines: f32, cx: &mut Context<Self>) {
        if self.single_line {
            return;
        }
        self.scroll.y = (self.scroll.y + lines * self.line_height()).max(0.);
        self.scrolled(cx);
        cx.notify();
    }

    fn scroll_line_up(&mut self, _: &ScrollLineUp, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_by_lines(-1., cx);
    }

    fn scroll_line_down(&mut self, _: &ScrollLineDown, _: &mut Window, cx: &mut Context<Self>) {
        self.scroll_by_lines(1., cx);
    }

    fn scroll_page_up(&mut self, _: &ScrollPageUp, _: &mut Window, cx: &mut Context<Self>) {
        let page = self.page_lines() as f32;
        self.scroll_by_lines(-page, cx);
    }

    fn scroll_page_down(&mut self, _: &ScrollPageDown, _: &mut Window, cx: &mut Context<Self>) {
        let page = self.page_lines() as f32;
        self.scroll_by_lines(page, cx);
    }

    /// Ctrl+K Ctrl+D: select the word at the cursor, then move the newest selection to
    /// the next occurrence of its text (other cursors stay).
    fn move_selection_to_next_match(
        &mut self,
        _: &MoveSelectionToNextFindMatch,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let primary = self.sels.primary();
        if primary.is_empty() {
            let word = text::word_range(self.rope(), primary.head);
            if !word.is_empty() {
                let mut sels = self.sels.clone();
                sels.set_primary(Selection::new(word.start, word.end));
                self.set_selections(sels, w, cx);
            }
            return;
        }
        let r = primary.range();
        let needle = self.rope().slice(r.clone()).to_string();
        let options = FindOptions {
            case_sensitive: true,
            whole_word: false,
        };
        if let Some(found) = find_next(self.rope(), &needle, r.end, options)
            && found != r
        {
            let mut sels = self.sels.clone();
            sels.set_primary(Selection::new(found.start, found.end));
            self.set_selections(sels, w, cx);
        }
    }

    // ---------------------------------------------------------------- used by the workspace

    /// Moves the cursor to a 1-based line and column and centers it.
    pub fn go_to_line(
        &mut self,
        line: usize,
        column: Option<usize>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rope = self.rope();
        let line = line.saturating_sub(1).min(rope.len_lines() - 1);
        let col = column.map_or(0, |c| c.saturating_sub(1));
        let target = char_at(rope, line, col);
        self.center_cursor = true;
        self.set_head(target, false, w, cx);
    }

    /// Selects from `start` to `end`, each a 0-based (line, char column) pair clamped to
    /// the document, and centers it: how a search result is shown.
    pub fn select_span(
        &mut self,
        start: (usize, usize),
        end: (usize, usize),
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rope = self.rope();
        let last = rope.len_lines() - 1;
        let anchor = char_at(rope, start.0.min(last), start.1);
        let head = char_at(rope, end.0.min(last), end.1);
        self.center_cursor = true;
        self.set_selection(Selection::new(anchor, head), w, cx);
    }

    /// The first and the last line on the screen, once it was drawn.
    pub fn visible_lines(&self) -> Option<(usize, usize)> {
        let rows = &self.layout.as_ref()?.rows;
        Some((rows.first()?.line, rows.last()?.line))
    }

    /// Scrolls line `line` (0-based) to the middle, or the top; the cursor stays.
    pub fn reveal_line(&mut self, line: usize, at_top: bool, cx: &mut Context<Self>) {
        let Some(height) = self
            .layout
            .as_ref()
            .map(|l| f32::from(l.bounds.size.height))
        else {
            return;
        };
        let rope = self.rope();
        let start = rope.line_to_char(line.min(rope.len_lines() - 1));
        let top = self.display.row_of(rope, start) as f32 * self.line_height();
        let above = if at_top { 0. } else { height / 2. };
        self.scroll.y = (top - above).max(0.);
        self.autoscroll = false;
        cx.notify();
    }

    /// The current selections and scroll position, to restore after a preview.
    pub fn view_state(&self) -> ViewState {
        ViewState {
            sels: self.sels.clone(),
            scroll: self.scroll,
        }
    }

    /// Puts back a state from [`Self::view_state`].
    pub fn restore_view_state(&mut self, state: ViewState, w: &mut Window, cx: &mut Context<Self>) {
        self.restore_selections(state.sels, w, cx);
        self.scroll = state.scroll;
        self.autoscroll = false;
        cx.notify();
    }

    /// How many rows are scrolled out at the top.
    pub fn top_row(&self) -> f32 {
        self.restored_top
            .unwrap_or(self.scroll.y / self.line_height())
    }

    /// Puts the cursor and the scroll position where they were in another run of the
    /// program. The text may have changed since: what is past its end moves there.
    pub fn restore_place(
        &mut self,
        (anchor, head): (usize, usize),
        top_row: f32,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let rope = self.rope();
        let inside = |at: usize| snap_to_grapheme(rope, at.min(rope.len_chars()));
        let selection = Selection::new(inside(anchor), inside(head));
        self.restore_selections(Selections::single(selection), w, cx);
        // Drawing knows how high a row is, and brings back a position past the end.
        self.restored_top = Some(top_row.max(0.));
        self.autoscroll = false;
        cx.notify();
    }

    /// Saves unsaved changes in the background, without a word when it works: Auto Save.
    /// Does nothing for a document without a name, and leaves a file that another
    /// program changed to the user. The text is saved as it is, not formatted; `tidy`
    /// applies what the file's style asks for (trailing spaces, the last line's end),
    /// which must not happen under the hands of someone typing.
    pub fn auto_save(&mut self, tidy: bool, cx: &mut Context<Self>) {
        // A save by hand is on its way, once the text is formatted.
        if self.save_task.is_some() {
            return;
        }
        if tidy && self.doc(cx).dirty && self.doc(cx).path.is_some() {
            let (me, sels) = (cx.entity_id(), self.sels.clone());
            self.buffer
                .update(cx, |buffer, cx| buffer.tidy(me, sels, cx));
        }
        let saving = self.buffer.update(cx, Buffer::save_in_background);
        let Some(saving) = saving else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let result = saving.await;
            this.update(cx, |editor, cx| {
                match result {
                    Ok(QuietSave::Saved) => cx.emit(EditorEvent::Saved),
                    Ok(QuietSave::SavedButChanged) => {
                        cx.emit(EditorEvent::Saved);
                        editor.auto_save(false, cx);
                    }
                    Ok(QuietSave::Overtaken) => {}
                    Ok(QuietSave::ChangedOnDisk) => {
                        let name = editor.doc(cx).file_name();
                        editor.message = Some(
                            format!("{name} changed on disk, so it is not saved by itself. Save it to decide.")
                                .into(),
                        );
                    }
                    Err(err) => {
                        let name = editor.doc(cx).file_name();
                        editor.message = Some(format!("Could not save {name}: {err}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Saves to the current path if there are unsaved changes. Untitled documents are
    /// left alone (they need a name); returns whether this one is still unsaved.
    pub fn save_if_dirty(&mut self, cx: &mut Context<Self>) -> bool {
        let doc = self.doc(cx);
        if !doc.dirty {
            return false;
        }
        match doc.path.clone() {
            Some(path) => {
                self.write_to(path, cx);
                self.doc(cx).dirty
            }
            None => true,
        }
    }

    // ---------------------------------------------------------------- files

    /// Returns false (and warns) the first time unsaved changes would be lost.
    pub fn confirm_discard(&mut self, again: &str, cx: &mut Context<Self>) -> bool {
        let doc = self.doc(cx);
        if !doc.dirty || self.discard_armed {
            return true;
        }
        let name = doc.file_name();
        self.discard_armed = true;
        self.message = Some(
            format!("{name} has unsaved changes. Save with Ctrl+S, or {again} to discard them.")
                .into(),
        );
        cx.notify();
        false
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return self.read_only_message(cx);
        }
        let Some(path) = self.doc(cx).path.clone() else {
            return self.save_as(&SaveAs, window, cx);
        };
        let buffer = self.buffer.clone();
        let steps = language_provider(cx).map(|p| p.save_steps(&buffer, cx));
        let steps = steps.unwrap_or_default();
        if steps.is_empty() {
            self.save_task = None;
            return self.write_to(path, cx);
        }
        // Fixes, then formatting, each on the text the one before left. They get a moment;
        // the file is saved either way.
        self.save_task = Some(cx.spawn_in(window, async move |this, cx| {
            let fixes = steps.iter().any(|step| matches!(step, SaveStep::Fix(_)));
            let limit = match fixes {
                true => FIX_ON_SAVE_TIMEOUT,
                false => FORMAT_ON_SAVE_TIMEOUT,
            };
            let late = cx.background_executor().timer(limit);
            futures::pin_mut!(late);
            let mut in_time = true;
            for step in steps {
                let asked = this.update(cx, |_, cx| {
                    language_provider(cx).and_then(|p| p.save_step(&buffer, &step, cx))
                });
                let Ok(Some(asked)) = asked else {
                    continue;
                };
                let edits = match futures::future::select(asked, &mut late).await {
                    futures::future::Either::Left((edits, _)) => edits,
                    futures::future::Either::Right(_) => {
                        in_time = false;
                        break;
                    }
                };
                if let Some(Formatted { version, edits }) = edits
                    && !edits.is_empty()
                {
                    this.update_in(cx, |editor, window, cx| {
                        editor.apply_edits(&edits, version, window, cx)
                    })
                    .ok();
                }
            }
            this.update(cx, |editor, cx| {
                editor.save_task = None;
                editor.write_to(path, cx);
                if !in_time && !editor.doc(cx).dirty {
                    let what = if fixes { "fixes on save" } else { "formatting" };
                    editor.message = Some(format!("Saved; {what} took too long").into());
                }
            })
            .ok();
        }));
    }

    fn save_as(&mut self, _: &SaveAs, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_read_only(cx) {
            return self.read_only_message(cx);
        }
        let doc = self.doc(cx);
        let dir = doc
            .path
            .as_ref()
            .and_then(|p| p.parent().map(|d| d.to_path_buf()))
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_default();
        let name = doc.file_name();
        let path = cx.prompt_for_new_path(&dir, Some(&name));
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(path))) = path.await else {
                return;
            };
            this.update(cx, |editor, cx| editor.write_to(path, cx)).ok();
        })
        .detach();
    }

    fn write_to(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.buffer.update(cx, |buffer, _| buffer.settle_writes());
        let buffer = self.buffer.read(cx);
        let renamed = buffer.doc.path.as_ref() != Some(&path);
        if !renamed && buffer.doc.disk_status() == DiskStatus::Modified && !buffer.overwrite_armed {
            let name = buffer.doc.file_name();
            self.buffer
                .update(cx, |buffer, _| buffer.overwrite_armed = true);
            self.message = Some(format!(
                "{name} changed on disk since you opened it. Save again to overwrite those changes."
            ).into());
            cx.notify();
            return;
        }
        // Other views and this one follow through the buffer's event.
        let (me, sels) = (cx.entity_id(), self.sels.clone());
        match self.buffer.update(cx, |buffer, cx| {
            buffer.tidy(me, sels, cx);
            buffer.save_to(&path, cx)
        }) {
            Ok(()) => {
                self.discard_armed = false;
                self.message = Some(format!("Saved {}", path.display()).into());
                cx.emit(EditorEvent::Saved);
            }
            Err(err) => {
                self.message = Some(format!("Could not save {}: {err}", path.display()).into())
            }
        }
        cx.notify();
    }

    // ---------------------------------------------------------------- mouse

    /// Char index under a window position, using the last paint's layout.
    fn char_at_position(&self, position: Point<Pixels>) -> usize {
        let Some(layout) = &self.layout else {
            return self.sels.primary().head;
        };
        let rope = self.rope();
        let (x, y) = (f32::from(position.x), f32::from(position.y));
        if let Some(row) = layout.row_at_y(y) {
            let line_start = rope.line_to_char(row.line);
            return snap_to_grapheme(rope, line_start + row.col_for_x(x));
        }
        // Off the painted rows (a drag past the top or bottom): the start or end of the
        // row there.
        let offset = ((y - layout.row0_y) / layout.line_height).floor();
        let row = layout.first_row as f32 + offset;
        if row < 0. {
            return 0;
        }
        let row = row as usize;
        if row >= self.display.row_count(rope) {
            return rope.len_chars();
        }
        let (line, sub) = self.display.line_at_row(rope, row);
        let cols = if self.display.wrap_cols().is_some() {
            self.display.line_rows(rope, line).row(sub)
        } else {
            0..line_len(rope, line)
        };
        let col = if offset < 0. { cols.start } else { cols.end };
        snap_to_grapheme(rope, char_at(rope, line, col))
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.hide_popups(cx);
        let minimap = self.layout.as_ref().and_then(|l| l.minimap.clone());
        if let Some(map) = minimap.filter(|m| m.bounds.contains(&event.position)) {
            let y = f32::from(event.position.y);
            let slider = map.slider.thumb;
            if (f32::from(slider.top())..f32::from(slider.bottom())).contains(&y) {
                self.scrollbar_drag = Some(ScrollbarDrag {
                    minimap: true,
                    grab_offset: y - f32::from(slider.top()),
                });
                return;
            }
            // What is clicked goes to the middle of the view.
            let row = map.geometry.row_at(y - f32::from(map.bounds.top()));
            let (lh, height) = (self.line_height(), f32::from(map.bounds.size.height));
            let wanted = row * lh - height / 2.;
            self.scroll.y = wanted.clamp(0., map.slider.scroll_range);
            self.scrolled(cx);
            cx.notify();
            return;
        }
        // Clicks on the scrollbar scroll instead of moving the cursor.
        if let Some(scrollbar) = self.layout.as_ref().and_then(|l| l.scrollbar.clone())
            && scrollbar.track.contains(&event.position)
        {
            let y = f32::from(event.position.y);
            let thumb_top = f32::from(scrollbar.thumb.top());
            let thumb_height = f32::from(scrollbar.thumb.size.height);
            let grab_offset = if y >= thumb_top && y <= thumb_top + thumb_height {
                y - thumb_top
            } else {
                thumb_height / 2.
            };
            self.scrollbar_drag = Some(ScrollbarDrag {
                minimap: false,
                grab_offset,
            });
            self.drag_scrollbar(y, cx);
            return;
        }
        // A header stuck at the top: go to it.
        let stuck = self.layout.as_ref();
        if let Some(line) = stuck.and_then(|l| l.sticky_line_at(event.position)) {
            let rope = self.rope();
            let blank = rope.line(line).chars().take_while(|c| c.is_whitespace());
            let column = blank.count().min(line_len(rope, line));
            let target = rope.line_to_char(line) + column;
            return self.set_head(target, event.modifiers.shift, window, cx);
        }
        // The breakpoint spot at the gutter's left.
        if let Some(line) = self
            .layout
            .as_ref()
            .and_then(|l| l.breakpoint_line_at(event.position))
        {
            self.toggle_breakpoints_at(&[line], cx);
            return;
        }
        // Fold chevrons in the gutter and the marker after a folded line.
        let fold_hit = self.layout.as_ref().and_then(|l| {
            l.fold_hits
                .iter()
                .find(|h| h.bounds.contains(&event.position))
                .map(|h| h.line)
        });
        if let Some(line) = fold_hit {
            return self.toggle_fold_at(&[line], window, cx);
        }
        let lens = (self.layout.as_ref()).and_then(|l| l.lens_at(event.position).cloned());
        if let Some(lens) = lens {
            cx.emit(EditorEvent::Lens(lens));
            return;
        }
        // Change bars: show what changed there.
        let change_hit = self.layout.as_ref().and_then(|l| {
            l.change_hits
                .iter()
                .find(|h| h.0.contains(&event.position))
                .map(|h| h.1)
        });
        if let Some(at) = change_hit {
            return self.toggle_change_peek(at, cx);
        }
        self.close_change_peek(cx);
        let at = self.char_at_position(event.position);
        // Alt+Click adds a cursor (or removes the one clicked), as in VS Code.
        let add = event.modifiers.alt && !self.single_line;
        let target = match event.click_count {
            2 => {
                let r = word_range(self.rope(), at);
                Selection::new(r.start, r.end)
            }
            3 => {
                let r = Self::line_range_at(self.rope(), at);
                Selection::new(r.start, r.end)
            }
            _ => {
                // Ctrl+Click (Cmd+Click on macOS): go to the definition of what was clicked.
                if event.modifiers.secondary(cx) && !event.modifiers.shift && !self.single_line {
                    self.set_head(at, false, window, cx);
                    window.dispatch_action(Box::new(GoToDefinition), cx);
                    return;
                }
                self.is_selecting = true;
                if add {
                    return self.toggle_cursor_at(at, window, cx);
                }
                return self.set_head(at, event.modifiers.shift, window, cx);
            }
        };
        if add {
            // The double or triple click's first click added a cursor here; widen it.
            let mut sels = self.sels.clone();
            sels.set_primary(target);
            self.set_selections(sels, window, cx);
        } else {
            self.set_selection(target, window, cx);
        }
    }

    /// Puts the cursor where the menu opens, unless that is in what is selected: the menu
    /// is then about that.
    fn right_click(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.focus(&self.focus_handle, cx);
        self.hide_popups(cx);
        let at = self.char_at_position(position);
        let mut selections = self.sels.all().iter();
        if !selections.any(|s| !s.is_empty() && s.range().contains(&at)) {
            self.set_head(at, false, window, cx);
        }
        cx.emit(EditorEvent::ContextMenu { position });
    }

    fn drag_scrollbar(&mut self, mouse_y: f32, cx: &mut Context<Self>) {
        let (Some(drag), Some(layout)) = (self.scrollbar_drag, &self.layout) else {
            return;
        };
        let scrollbar = match drag.minimap {
            true => layout.minimap.as_ref().map(|m| m.slider.clone()),
            false => layout.scrollbar.clone(),
        };
        let Some(scrollbar) = scrollbar else {
            return;
        };
        let track_top = f32::from(scrollbar.track.top());
        let free = f32::from(scrollbar.track.size.height) - f32::from(scrollbar.thumb.size.height);
        if free <= 0. {
            return;
        }
        let fraction = ((mouse_y - drag.grab_offset - track_top) / free).clamp(0., 1.);
        self.scroll.y = fraction * scrollbar.scroll_range;
        self.scrolled(cx);
        cx.notify();
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.scrollbar_drag.is_some() {
            return self.drag_scrollbar(f32::from(event.position.y), cx);
        }
        let over_breakpoint = self
            .layout
            .as_ref()
            .and_then(|l| l.breakpoint_line_at(event.position))
            .filter(|_| event.pressed_button.is_none());
        if over_breakpoint != self.hovered_breakpoint {
            self.hovered_breakpoint = over_breakpoint;
            cx.notify();
        }
        let over_stuck =
            (self.layout.as_ref()).is_some_and(|l| l.sticky_line_at(event.position).is_some());
        if over_stuck && !self.is_selecting {
            return self.hover_left(cx);
        }
        if !self.is_selecting && event.pressed_button.is_none() && !self.single_line {
            self.hover_mouse_move(event.position, cx);
        }
        if self.is_selecting {
            let at = self.char_at_position(event.position);
            let primary = self.sels.primary();
            if at != primary.head {
                // Dragging extends the newest selection; other cursors stay.
                let mut sels = self.sels.clone();
                sels.set_primary(Selection::new(primary.anchor, at));
                self.set_selections(sels, window, cx);
            }
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.is_selecting = false;
        self.scrollbar_drag = None;
    }

    fn on_scroll(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        self.hide_popups(cx);
        let delta = event.delta.pixel_delta(px(self.line_height()));
        let (mut dx, mut dy) = (f32::from(delta.x), f32::from(delta.y));
        // Shift + wheel scrolls sideways.
        if event.modifiers.shift && dx == 0. {
            (dx, dy) = (dy, 0.);
        }
        self.scroll.x = (self.scroll.x - dx).max(0.);
        if !self.single_line {
            self.scroll.y = (self.scroll.y - dy).max(0.);
        }
        self.close_change_peek(cx);
        self.scrolled(cx);
        cx.notify();
    }

    /// Whether the cursor blinks: in the focused editor, until it was left alone for
    /// [`BLINK_TIME`]. Then it stays on, so an editor nobody touches draws nothing.
    fn blinks(&self, window: &Window) -> bool {
        self.focus_handle.is_focused(window) && self.last_activity.elapsed() < BLINK_TIME
    }

    /// The next step of the blinking; false when it is over.
    fn blink(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let goes_on = self.blinks(window);
        let typing = self.last_activity.elapsed() < BLINK_INTERVAL;
        let visible = !goes_on || typing || !self.cursor_visible;
        if visible != self.cursor_visible {
            self.cursor_visible = visible;
            cx.notify();
        }
        goes_on
    }

    /// Called on every draw: activity and focus always cause one.
    fn start_blinking(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blink_task.is_some() || !self.blinks(window) {
            return;
        }
        self.blink_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK_INTERVAL).await;
                let goes_on = this.update_in(cx, |editor, window, cx| {
                    let goes_on = editor.blink(window, cx);
                    if !goes_on {
                        editor.blink_task = None;
                    }
                    goes_on
                });
                if !goes_on.unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    // ---------------------------------------------------------------- UTF-16 helpers for the platform input API

    fn to_utf16(&self, char_idx: usize) -> usize {
        self.rope()
            .char_to_utf16_cu(char_idx.min(self.rope().len_chars()))
    }

    fn char_from_utf16(&self, utf16: usize) -> usize {
        let rope = self.rope();
        rope.utf16_cu_to_char(utf16.min(rope.len_utf16_cu()))
    }

    fn range_from_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.char_from_utf16(r.start)..self.char_from_utf16(r.end)
    }

    fn range_to_utf16(&self, r: &Range<usize>) -> Range<usize> {
        self.to_utf16(r.start)..self.to_utf16(r.end)
    }

    /// "Ln 3, Col 7 (5 selected)", or with several cursors "3 selections (12
    /// characters selected)", for the status bar.
    pub fn position_text(&self) -> String {
        if self.sels.is_multiple() {
            let selected: usize = self.sels.all().iter().map(|s| s.range().len()).sum();
            let mut s = format!("{} selections", self.sels.len());
            if selected > 0 {
                s.push_str(&format!(" ({selected} characters selected)"));
            }
            return s;
        }
        let primary = self.sels.primary();
        let (line, col) = line_col(self.rope(), primary.head);
        let mut s = format!("Ln {}, Col {}", line + 1, col + 1);
        if !primary.is_empty() {
            s.push_str(&format!(" ({} selected)", primary.range().len()));
        }
        s
    }
}

/// Changes `range` to `text` in `rope`, returning the change for the syntax tree.
fn splice_rope(rope: &mut Rope, range: Range<usize>, text: &str) -> InputEdit {
    let start_byte = rope.char_to_byte(range.start);
    let old_end_byte = rope.char_to_byte(range.end);
    let start_position = point_at(rope, start_byte);
    let old_end_position = point_at(rope, old_end_byte);
    rope.remove(range.clone());
    rope.insert(range.start, text);
    let new_end_byte = start_byte + text.len();
    InputEdit {
        start_byte,
        old_end_byte,
        new_end_byte,
        start_position,
        old_end_position,
        new_end_position: point_at(rope, new_end_byte),
    }
}

/// Most lines looked at when searching for the folding region around a line.
const FOLD_SCAN_LINES: usize = 100_000;

/// Screen column of `pos` from the start of its line, tabs expanded.
fn line_visual_col(rope: &Rope, pos: usize, tab: usize) -> usize {
    let (line, col) = line_col(rope, pos);
    visual_col_in(rope.line(line), col, tab)
}

/// Moves selections through edits made one after another (each in the text the ones
/// before it left). Edits that run bottom up, as editing commands make them, are one
/// set in the original text, so they take a single pass.
fn map_through_sequence(sels: &Selections, edits: &[Edit]) -> Selections {
    let descending = edits.windows(2).all(|w| w[1].range.end <= w[0].range.start);
    if descending {
        let ascending: Vec<Edit> = edits.iter().rev().cloned().collect();
        return map_through(sels, &ascending);
    }
    edits.iter().fold(sels.clone(), |sels, edit| {
        map_through(&sels, std::slice::from_ref(edit))
    })
}

/// What the user should know about how the file was loaded, if anything.
fn load_warning(doc: &Document) -> Option<SharedString> {
    let name = doc.file_name();
    if doc.lossy {
        Some(
            format!(
                "{name} has bytes that are not valid {}. To protect it, it can only be saved as a copy.",
                doc.encoding.name()
            )
            .into(),
        )
    } else if doc.mixed_line_endings {
        Some(
            format!(
                "{name} mixes CRLF and LF line endings. Saving will use {} throughout.",
                if doc.crlf { "CRLF" } else { "LF" }
            )
            .into(),
        )
    } else {
        None
    }
}

impl EntityInputHandler for Editor {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        actual_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        // A secret is not handed to input methods or other programs that ask.
        if self.masked {
            return None;
        }
        let range = self.range_from_utf16(&range_utf16);
        actual_range.replace(self.range_to_utf16(&range));
        Some(self.rope().slice(range).to_string())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let primary = self.sels.primary();
        Some(UTF16Selection {
            range: self.range_to_utf16(&primary.range()),
            reversed: primary.reversed(),
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let r = self.range_from_utf16(&range_utf16);
        self.set_selection(Selection::new(r.start, r.end), window, cx);
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.rope().len_utf16_cu())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range.as_ref().map(|r| self.range_to_utf16(r))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.marked_range = None;
        window.notify_text_input_changed(&self.focus_handle);
        cx.notify();
    }

    /// Typed text arrives here (keys without a key binding).
    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text: String = new_text
            .chars()
            .filter(|c| !c.is_control() || *c == '\n' || *c == '\t')
            .collect();
        // Ignore input that was only control characters (e.g. Ctrl+letter).
        if text.is_empty() && !new_text.is_empty() {
            return;
        }
        let coalesce = text.chars().count() == 1 && !text.starts_with(char::is_whitespace);
        let range = range_utf16
            .map(|r| self.range_from_utf16(&r))
            .or(self.marked_range.clone());
        match range {
            // A specific range other than the selection (input methods, dictation): one
            // replacement there.
            Some(range) if range != self.sels.primary().range() || self.marked_range.is_some() => {
                self.replace(range, &text, coalesce, window, cx)
            }
            // Ordinary typing goes to every cursor.
            _ => {
                self.insert(&text, coalesce, window, cx);
                self.after_typing(&text, cx);
                self.signature_after_typing(&text, cx);
            }
        }
    }

    /// IME composition: insert provisional text and remember it as "marked".
    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Composition happens at the primary cursor only.
        let range = range_utf16
            .map(|r| self.range_from_utf16(&r))
            .or(self.marked_range.clone())
            .unwrap_or(self.sels.primary().range());
        self.replace(range.clone(), new_text, true, window, cx);
        let inserted = new_text.chars().count();
        self.marked_range = (inserted > 0).then(|| range.start..range.start + inserted);
        if let Some(sel) = new_selected_range_utf16 {
            let base = self.to_utf16(range.start);
            let len16 = new_text.encode_utf16().count();
            let a = self.char_from_utf16(base + sel.start.min(len16));
            let b = self.char_from_utf16(base + sel.end.min(len16));
            self.sels = Selections::single(Selection::new(a, b));
        }
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let layout = self.layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let rope = self.rope();
        let (line, start_col) = line_col(rope, range.start);
        let row = layout.row_for(line, start_col)?;
        let (end_line, end_col) = line_col(rope, range.end);
        let end_col = if end_line == line && row.contains(end_col) {
            end_col
        } else {
            start_col
        };
        Some(Bounds::from_corners(
            point(px(row.x_for(start_col)), px(row.y)),
            point(px(row.x_for(end_col)), px(row.y + layout.line_height)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        Some(self.to_utf16(self.char_at_position(point)))
    }
}

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.buffer
            .update(cx, |buffer, _| buffer.sync_capture_colors());
        if let Some(older) = self.diff.as_ref().and_then(|d| d.older.as_ref()) {
            (older.buffer).update(cx, |buffer, _| buffer.sync_capture_colors());
        }
        self.start_blinking(window, cx);
        let focused = self.focus_handle.is_focused(window);
        // Fields and message boxes are part of the window, not code. Lines so long that they
        // are drawn on a grid need a font with one width.
        let font = match self.single_line || self.text_box {
            true if self.single_line
                && self.rope.len_chars() <= crate::display_map::LONG_LINE_CHARS =>
            {
                CodeFont {
                    family: theme::UI_FONT_FAMILY.into(),
                    size: theme::UI_FONT_SIZE,
                    line_height: theme::LINE_HEIGHT,
                }
            }
            true => CodeFont {
                family: theme::FONT_FAMILY.into(),
                size: theme::FONT_SIZE,
                line_height: theme::LINE_HEIGHT,
            },
            false => ui::code_font::code(cx),
        };
        if !focused && self.intel.has_menu() {
            self.close_completions();
        }
        let mut popups = self.render_popups(window, cx);
        popups.extend(self.render_change_peek(cx));
        popups.extend(self.render_peek(cx));

        div()
            .key_context(
                match (
                    self.single_line,
                    self.sels.is_multiple(),
                    self.peek.is_some(),
                ) {
                    (true, ..) => "Editor mode = single_line",
                    (false, false, false) => "Editor mode = full",
                    (false, true, false) => "Editor mode = full multi_cursor",
                    (false, false, true) => "Editor mode = full peek",
                    (false, true, true) => "Editor mode = full multi_cursor peek",
                },
            )
            .on_action(cx.listener(Self::close_peek_action))
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::move_left))
            .on_action(cx.listener(Self::move_right))
            .on_action(cx.listener(Self::move_up))
            .on_action(cx.listener(Self::move_down))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::move_word_left))
            .on_action(cx.listener(Self::move_word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::move_line_start))
            .on_action(cx.listener(Self::move_line_end))
            .on_action(cx.listener(Self::select_line_start))
            .on_action(cx.listener(Self::select_line_end))
            .on_action(cx.listener(Self::move_doc_start))
            .on_action(cx.listener(Self::move_doc_end))
            .on_action(cx.listener(Self::select_doc_start))
            .on_action(cx.listener(Self::select_doc_end))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::select_page_up))
            .on_action(cx.listener(Self::select_page_down))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::tab))
            .on_action(cx.listener(Self::outdent))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::save_as))
            .on_action(cx.listener(Self::delete_line))
            .on_action(cx.listener(Self::move_line_up))
            .on_action(cx.listener(Self::move_line_down))
            .on_action(cx.listener(Self::copy_line_up))
            .on_action(cx.listener(Self::copy_line_down))
            .on_action(cx.listener(Self::duplicate_selection))
            .on_action(cx.listener(Self::insert_line_below))
            .on_action(cx.listener(Self::insert_line_above))
            .on_action(cx.listener(Self::indent_lines_action))
            .on_action(cx.listener(Self::fold_action))
            .on_action(cx.listener(Self::unfold_action))
            .on_action(cx.listener(Self::toggle_fold_action))
            .on_action(cx.listener(Self::fold_all))
            .on_action(cx.listener(Self::fold_all_comments))
            .on_action(cx.listener(Self::unfold_all))
            .on_action(cx.listener(Self::fold_recursively))
            .on_action(cx.listener(Self::unfold_recursively))
            .on_action(cx.listener(Self::outdent_lines_action))
            .on_action(cx.listener(Self::toggle_line_comment))
            .on_action(cx.listener(Self::add_line_comment))
            .on_action(cx.listener(Self::remove_line_comment))
            .on_action(cx.listener(Self::toggle_block_comment))
            .on_action(cx.listener(Self::jump_to_bracket))
            .on_action(cx.listener(Self::select_to_bracket))
            .on_action(cx.listener(Self::trim_trailing_whitespace))
            .on_action(cx.listener(Self::transform_to_uppercase))
            .on_action(cx.listener(Self::transform_to_lowercase))
            .on_action(cx.listener(Self::transform_to_titlecase))
            .on_action(cx.listener(Self::join_lines))
            .on_action(cx.listener(Self::transpose_letters))
            .on_action(cx.listener(Self::sort_ascending))
            .on_action(cx.listener(Self::sort_descending))
            .on_action(cx.listener(Self::delete_to_line_start))
            .on_action(cx.listener(Self::delete_to_line_end))
            .on_action(cx.listener(Self::expand_line_selection))
            .on_action(cx.listener(Self::expand_selection))
            .on_action(cx.listener(Self::shrink_selection))
            .on_action(cx.listener(Self::cursor_undo))
            .on_action(cx.listener(Self::cursor_redo))
            .on_action(cx.listener(Self::scroll_line_up))
            .on_action(cx.listener(Self::scroll_line_down))
            .on_action(cx.listener(Self::scroll_page_up))
            .on_action(cx.listener(Self::scroll_page_down))
            .on_action(cx.listener(Self::move_selection_to_next_match))
            .on_action(cx.listener(Self::add_selection_to_next_match))
            .on_action(cx.listener(Self::select_highlights))
            .on_action(cx.listener(Self::insert_cursor_above))
            .on_action(cx.listener(Self::insert_cursor_below))
            .on_action(cx.listener(Self::column_select_up))
            .on_action(cx.listener(Self::column_select_down))
            .on_action(cx.listener(Self::insert_cursor_at_line_ends))
            .on_action(cx.listener(Self::remove_secondary_cursors))
            .map(|d| Self::register_intel_actions(d, cx))
            .map(|d| Self::register_diff_actions(d, cx))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if let Some(line) = this
                        .layout
                        .as_ref()
                        .and_then(|l| l.breakpoint_line_at(event.position))
                    {
                        cx.stop_propagation();
                        if this.is_read_only(cx) {
                            return this.toggle_breakpoints_at(&[line], cx);
                        }
                        cx.emit(EditorEvent::BreakpointMenu { line });
                    } else if !this.single_line {
                        cx.stop_propagation();
                        this.right_click(event.position, window, cx);
                    }
                }),
            )
            .on_action(cx.listener(Self::toggle_breakpoint))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_scroll(cx.listener(Self::on_scroll))
            // Fills its (relatively positioned) parent exactly.
            .absolute()
            .top_0()
            .left_0()
            .size_full()
            .overflow_hidden()
            .cursor(CursorStyle::IBeam)
            .font_family(font.family)
            .text_size(theme::scaled(font.size))
            .line_height(theme::scaled(font.line_height))
            .text_color(theme::foreground())
            .map(|this| {
                if self.single_line {
                    this.bg(theme::input_background())
                        .rounded_sm()
                        .border_1()
                        .border_color(if focused {
                            theme::focus_border()
                        } else {
                            theme::input_border()
                        })
                } else if self.text_box {
                    // Its holder draws the frame.
                    this.bg(theme::input_background())
                } else {
                    this.bg(theme::background())
                }
            })
            .child(EditorElement {
                editor: cx.entity(),
            })
            .children(popups)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn carets(at: &[usize]) -> Selections {
        Selections::from_vec(at.iter().map(|&p| Selection::caret(p)).collect(), 0)
    }

    fn heads(sels: &Selections) -> Vec<usize> {
        sels.all().iter().map(|s| s.head).collect()
    }

    fn step_by_step(sels: &Selections, edits: &[Edit]) -> Selections {
        edits.iter().fold(sels.clone(), |sels, edit| {
            map_through(&sels, std::slice::from_ref(edit))
        })
    }

    #[test]
    fn moving_up_or_down_never_lands_inside_a_cluster() {
        // A flag is two chars (1 and 2); column 2 of the line below points between them.
        let rope = Rope::from_str("a🇮🇳b\nxyz");
        let map = DisplayMap::default();
        assert_eq!(Editor::vertical_target(&map, &rope, 7, -1, 2), 1);
        assert_eq!(Editor::vertical_target(&map, &rope, 7, -1, 3), 3);
        assert_eq!(Editor::vertical_target(&map, &rope, 2, 1, 2), 7);
    }

    #[test]
    fn moving_through_wrapped_rows_keeps_the_screen_column() {
        // Wraps at 12 columns as "    aaaa bbb" / "    cccc dddd" (indented like the line).
        let rope = Rope::from_str("    aaaa bbbb cccc dddd\nxy");
        let mut map = DisplayMap::default();
        map.set_wrap(&rope, Some(14));
        let rows = map.line_rows(&rope, 0);
        assert_eq!(rows.count(), 2);
        let second = rows.starts[1];
        // From column 6 of the first row ("aa|aa") down: column 6 on screen, which is
        // 2 into the indented second row.
        let goal = Editor::visual_column(&map, &rope, 6);
        assert_eq!(goal, 6);
        assert_eq!(Editor::vertical_target(&map, &rope, 6, 1, goal), second + 2);
        // And back up.
        let goal = Editor::visual_column(&map, &rope, second + 2);
        assert_eq!(goal, 6);
        assert_eq!(
            Editor::vertical_target(&map, &rope, second + 2, -1, goal),
            6
        );
        // Folded lines are skipped.
        let rope = Rope::from_str("a\n b\n c\nd");
        let mut map = DisplayMap::default();
        map.fold(&rope, FoldRegion { start: 0, end: 2 });
        assert_eq!(
            Editor::vertical_target(&map, &rope, 0, 1, 0),
            rope.line_to_char(3)
        );
        assert_eq!(
            Editor::vertical_target(&map, &rope, rope.line_to_char(3), -1, 0),
            0
        );
    }

    #[test]
    fn bottom_up_edits_map_like_one_at_a_time() {
        // "aaaa\nbbbb\ncccc": a comment inserted at each line start, bottom up, as a
        // multi-cursor command makes them.
        let edits = [
            Edit::new(10..10, "// "),
            Edit::new(5..5, "// "),
            Edit::new(0..0, "// "),
        ];
        let sels = carets(&[2, 7, 12, 14]);
        let fast = map_through_sequence(&sels, &edits);
        assert_eq!(heads(&fast), heads(&step_by_step(&sels, &edits)));
        assert_eq!(heads(&fast), vec![5, 13, 21, 23]);
    }

    #[test]
    fn replacements_move_carets_inside_them_to_their_start() {
        let edits = [Edit::new(8..12, "x"), Edit::new(2..4, "yyy")];
        let sels = carets(&[1, 3, 10, 13]);
        let fast = map_through_sequence(&sels, &edits);
        assert_eq!(heads(&fast), heads(&step_by_step(&sels, &edits)));
        assert_eq!(heads(&fast), vec![1, 2, 9, 11]);
    }

    #[test]
    fn edits_in_any_order_are_applied_in_sequence() {
        // The second edit is in the text the first one left.
        let edits = [Edit::new(0..0, "abc"), Edit::new(5..6, "")];
        let sels = carets(&[2, 4, 8]);
        assert_eq!(heads(&map_through_sequence(&sels, &edits)), vec![5, 6, 10]);
    }
}
