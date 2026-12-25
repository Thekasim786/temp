//! The text of one open document, shared by every editor that shows it.
//!
//! A [`Buffer`] owns what belongs to the document: its text and file state, the
//! syntax tree, and the undo history. Each [`crate::Editor`] is a view onto a buffer
//! with its own cursors and scroll position, so one file can be open side by side and
//! an edit in either view shows in both, with one undo history and one unsaved state.
//!
//! Views keep a copy of the rope (clones are O(1): ropes share structure) that follows
//! the buffer through [`BufferEvent::Changed`]. Every change carries the version it
//! produced, and an edit made against an older version is refused, so a view can never
//! write text it has not seen.

use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use gpui::{AppContext, Context, EntityId, EventEmitter, Hsla, Task};
use syntax::{
    CommentTokens, InputEdit, LanguageDef, Syntax, auto_pairs, comment_tokens_for_path,
    language_by_name, language_for_path,
};
use text::line_diff::{self, LineChange};
use text::ops::Edit;
use text::{
    DiskState, DiskStatus, Document, Encoding, FileStyle, Format, Indent, Rope, Selections,
};

use crate::breakpoints::{self, Breakpoint, ExecutionLine};
use crate::decorations::{self, Decoration, Look};
use crate::intel::{Diagnostic, MAX_DIAGNOSTICS, map_diagnostics};
use ui::theme;

/// Undo steps kept per document.
const UNDO_LIMIT: usize = 1000;

/// The text before an edit, for undo: the rope, and the cursors of the editor that
/// made the edit (other editors' cursors are moved along with the text instead).
pub(crate) struct Snapshot {
    pub rope: Rope,
    pub sels: Selections,
    pub editor: EntityId,
}

/// An undo step an editor is about to add with an edit.
pub(crate) struct UndoStep {
    pub snapshot: Snapshot,
    /// The edit is typing that may join the previous step.
    pub coalesce: bool,
    /// The editor's own run of typing is still going (no cursor move since).
    pub continues: bool,
}

/// An edit made by an editor on its copy of the text, to commit to the buffer.
pub(crate) struct Commit {
    pub editor: EntityId,
    /// The buffer version the editor's text was at.
    pub base: u64,
    /// The text after the edit.
    pub text: Rope,
    /// What changed, in order: each edit is in the text left by the ones before it.
    pub edits: Vec<Edit>,
    /// The same edits for the syntax tree.
    pub syntax_edits: Vec<InputEdit>,
    pub undo: Option<UndoStep>,
}

/// The text after an undo or redo.
pub(crate) struct Restored {
    pub text: Rope,
    pub version: u64,
    /// The cursors to restore, when the step was made in the same editor.
    pub sels: Option<Selections>,
}

#[derive(Clone)]
pub enum BufferEvent {
    /// The text changed through `editor`.
    Changed {
        editor: EntityId,
        /// What changed, in order, or `None` when the text was replaced as a whole.
        edits: Option<Rc<[Edit]>>,
        /// The text after the change.
        text: Rope,
        version: u64,
    },
    /// Saved, moved, or its language changed: views redraw.
    FileChanged,
    /// It is indented in another way now: views redraw.
    StyleChanged,
    /// A background parse finished: views redraw with its highlighting.
    SyntaxUpdated,
    /// New problems were reported for the document.
    DiagnosticsUpdated,
    /// What language servers show inside the text (inlay hints) may have changed:
    /// views ask for it again.
    HintsOutdated,
    /// Breakpoints were added, removed or changed, or edits moved them to other lines.
    BreakpointsChanged,
}

/// How long a parse may run on the UI thread right after an edit. Longer ones (big
/// files, the first parse, an undo far back) run on a background thread meanwhile the
/// old tree, moved along with the edits, keeps the colors in place.
const SYNC_PARSE_BUDGET: Duration = Duration::from_millis(3);

/// The change bars are compared again this long after the last edit.
const DIFF_DELAY: Duration = Duration::from_millis(150);

/// The language name of a document without one.
const PLAIN_TEXT: &str = "Plain Text";

pub struct Buffer {
    pub(crate) doc: Document,
    /// The text as last loaded or saved (sharing its pieces with `doc`'s) and how it was
    /// written, to know when undo or redo is back at it. `None` when it never was: a
    /// document made unsaved.
    saved: Option<(Rope, Format)>,
    /// An encoding picked by hand: used when the file is read again.
    encoding_choice: Option<&'static Encoding>,
    /// Shared with the save running in the background, if one is.
    writes: Arc<Mutex<Writes>>,
    auto_save: AutoSave,
    /// The document's language; `None` for plain text and files too large to highlight.
    language: Option<&'static LanguageDef>,
    /// Its parse state, once the language's highlight rules are compiled.
    pub(crate) syntax: Option<Syntax>,
    comment_tokens: Option<CommentTokens>,
    /// The brackets and quotes that close themselves, for the language the file name or
    /// the user's choice implies (even when the file is too large to highlight).
    pairs: &'static [(char, char)],
    /// A language chosen with Change Language Mode instead of the one the file name
    /// implies ("Plain Text" for none).
    language_override: Option<&'static str>,
    /// Theme color for each of the language's highlight captures, by capture index.
    pub(crate) capture_colors: Vec<Option<Hsla>>,
    /// The theme generation `capture_colors` was built for.
    colors_generation: u64,
    undo: VecDeque<Snapshot>,
    redo: Vec<Snapshot>,
    /// The editor whose run of typing the newest undo step can still take more of.
    typing: Option<EntityId>,
    /// Set by the first attempt to save over a file another program changed.
    pub(crate) overwrite_armed: bool,
    version: u64,
    /// A one-line input's text: never unsaved, no language.
    scratch: bool,
    /// Problems reported by a language server, sorted by start, moved along with edits.
    diagnostics: Vec<Diagnostic>,
    /// How extensions mark the text, moved along with edits.
    decorations: Vec<decorations::Set>,
    /// Sorted by line, one per line, moved along with edits.
    breakpoints: Vec<Breakpoint>,
    /// Where a debugged program is stopped in this file, moved along with edits.
    execution: Option<ExecutionLine>,
    /// The older version the change bars compare against (git's copy of the file).
    diff_base: Option<Arc<str>>,
    /// How the text differs from `diff_base`, sorted, moved along with edits until the
    /// next comparison lands.
    line_changes: Vec<LineChange>,
    /// The version `line_changes` were compared at (they have only been moved along
    /// with edits since, when it is older than `version`).
    changes_version: Option<u64>,
    /// Bumped whenever the diff base or the compared changes are replaced.
    diff_generation: u64,
    _diff_task: Option<Task<()>>,
    /// Why this text can't be edited, if it can't: no edit, undo or save ever changes
    /// it then.
    read_only: Option<&'static str>,
    style: FileStyle,
    /// An indentation picked by hand, which wins over the style's.
    indent_choice: Option<Indent>,
}

impl EventEmitter<BufferEvent> for Buffer {}

impl Buffer {
    pub fn new(doc: Document, scratch: bool) -> Self {
        let mut buffer = Self {
            saved: (!doc.dirty).then(|| (doc.rope.clone(), doc.format())),
            encoding_choice: None,
            doc,
            writes: Arc::default(),
            auto_save: AutoSave::Idle,
            language: None,
            syntax: None,
            comment_tokens: None,
            pairs: auto_pairs(None),
            language_override: None,
            capture_colors: Vec::new(),
            colors_generation: 0,
            undo: VecDeque::new(),
            redo: Vec::new(),
            typing: None,
            overwrite_armed: false,
            version: 0,
            scratch,
            diagnostics: Vec::new(),
            decorations: Vec::new(),
            breakpoints: Vec::new(),
            execution: None,
            diff_base: None,
            line_changes: Vec::new(),
            changes_version: None,
            diff_generation: 0,
            _diff_task: None,
            read_only: None,
            style: FileStyle::default(),
            indent_choice: None,
        };
        buffer.refresh_language();
        buffer
    }

    /// A read-only document holding `text`, an older version of the file at
    /// `language_path` (whose name picks the highlighting; nothing is read from it).
    pub fn read_only(text: impl Into<Rope>, language_path: &std::path::Path) -> Self {
        let why = "This is a version from Git: it can't be edited.";
        Self::read_only_because(why, text, language_path)
    }

    /// Like [`Self::read_only`], for other text; `why` is said when someone tries to
    /// change it.
    pub fn read_only_because(
        why: &'static str,
        text: impl Into<Rope>,
        language_path: &std::path::Path,
    ) -> Self {
        let name = language_path
            .file_name()
            .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
        let mut buffer = Self::new(Document::scratch(&name, text), false);
        buffer.read_only = Some(why);
        buffer.language_override =
            Some(language_for_path(language_path).map_or(PLAIN_TEXT, |l| l.name));
        buffer.refresh_language();
        buffer
    }

    pub fn is_read_only(&self) -> bool {
        self.read_only.is_some()
    }

    /// Why it can't be edited, if it can't.
    pub fn why_read_only(&self) -> Option<&'static str> {
        self.read_only
    }

    /// Replaces a read-only document's text (a newer version from git).
    pub fn set_read_only_text(&mut self, text: &str, cx: &mut Context<Self>) {
        if !self.is_read_only() || self.doc.rope == text {
            return;
        }
        self.doc.rope = Rope::from_str(text);
        self.undo.clear();
        self.redo.clear();
        self.refresh_language();
        let id = cx.entity_id();
        self.changed(id, None, cx);
    }

    /// How the document is indented, and what saving tidies up.
    pub fn style(&self) -> FileStyle {
        FileStyle {
            indent: self.indent_choice.unwrap_or(self.style.indent),
            ..self.style
        }
    }

    /// Indents the document in the way the user picked, or as its style says (`None`).
    pub fn choose_indent(&mut self, indent: Option<Indent>, cx: &mut Context<Self>) {
        if indent != self.indent_choice {
            self.indent_choice = indent;
            cx.emit(BufferEvent::StyleChanged);
            cx.notify();
        }
    }

    /// Whether both tags of a pair are renamed together: asked for, and a language that
    /// has tags.
    pub(crate) fn renames_tags(&self) -> bool {
        const TAGGED: [&str; 10] = [
            "Astro",
            "Handlebars",
            "HTML",
            "JavaScript",
            "PHP",
            "Razor",
            "Svelte",
            "TSX",
            "Vue",
            "XML",
        ];
        self.style.rename_tags && TAGGED.contains(&self.language_name())
    }

    pub fn set_style(&mut self, style: FileStyle, cx: &mut Context<Self>) {
        if style != self.style {
            self.style = style;
            cx.emit(BufferEvent::StyleChanged);
            cx.notify();
        }
    }

    pub fn doc(&self) -> &Document {
        &self.doc
    }

    pub fn version(&self) -> u64 {
        self.version
    }

    /// The language this document is treated as ("Plain Text" when none).
    pub fn language_name(&self) -> &'static str {
        self.language.map_or(PLAIN_TEXT, |l| l.name)
    }

    /// Problems in the current text, sorted by where they start.
    pub fn diagnostics(&self) -> &[Diagnostic] {
        &self.diagnostics
    }

    /// Replaces the problems (char ranges in the current text). Bounded: the worst
    /// ones are kept when there are too many.
    pub fn set_diagnostics(&mut self, mut list: Vec<Diagnostic>, cx: &mut Context<Self>) {
        let len = self.doc.rope.len_chars();
        if list.len() > MAX_DIAGNOSTICS {
            list.sort_by_key(|d| d.severity);
            list.truncate(MAX_DIAGNOSTICS);
        }
        for d in &mut list {
            let end = d.range.end.min(len);
            d.range = d.range.start.min(end)..end;
        }
        list.sort_by_key(|d| (d.range.start, d.severity));
        if list == self.diagnostics {
            return;
        }
        self.diagnostics = list;
        cx.emit(BufferEvent::DiagnosticsUpdated);
        cx.notify();
    }

    /// Replaces the problems that `origin` reported; the others stay.
    pub fn replace_diagnostics(
        &mut self,
        origin: u64,
        mut list: Vec<Diagnostic>,
        cx: &mut Context<Self>,
    ) {
        let others = self.diagnostics.iter().filter(|d| d.origin != origin);
        list.extend(others.cloned());
        self.set_diagnostics(list, cx);
    }

    pub(crate) fn decorations(&self) -> &[decorations::Set] {
        &self.decorations
    }

    /// Replaces the marks of the `kind` that `origin` made; an empty list takes them away.
    pub fn set_decorations(
        &mut self,
        origin: u64,
        kind: gpui::SharedString,
        look: Look,
        list: Vec<Decoration>,
        cx: &mut Context<Self>,
    ) {
        let at = (self.decorations.iter()).position(|s| s.origin == origin && s.kind == kind);
        if list.is_empty() {
            let Some(at) = at else { return };
            self.decorations.remove(at);
            return cx.notify();
        }
        let set = decorations::Set::new(origin, kind, look, list, self.doc.rope.len_chars());
        match at {
            // In its place: which one covers another must not change.
            Some(at) => self.decorations[at] = set,
            None if self.decorations.len() < decorations::MAX_SETS => self.decorations.push(set),
            None => return,
        }
        cx.notify();
    }

    /// Takes away everything `origin` marked.
    pub fn clear_decorations(&mut self, origin: u64, cx: &mut Context<Self>) {
        let before = self.decorations.len();
        self.decorations.retain(|set| set.origin != origin);
        if self.decorations.len() != before {
            cx.notify();
        }
    }

    /// Breakpoints, sorted by line, one per line.
    pub fn breakpoints(&self) -> &[Breakpoint] {
        &self.breakpoints
    }

    /// Replaces the breakpoints (cleaned: sorted, one per line, bounded).
    pub fn set_breakpoints(&mut self, mut list: Vec<Breakpoint>, cx: &mut Context<Self>) {
        breakpoints::normalize(&mut list, self.doc.rope.len_lines());
        if list != self.breakpoints {
            self.breakpoints = list;
            cx.emit(BufferEvent::BreakpointsChanged);
            cx.notify();
        }
    }

    /// Adds a breakpoint on each of `lines`, or removes the one there.
    pub fn toggle_breakpoints(&mut self, lines: &[usize], cx: &mut Context<Self>) {
        let mut list = self.breakpoints.clone();
        for &line in lines {
            match list.binary_search_by_key(&line, |b| b.line) {
                Ok(i) => {
                    list.remove(i);
                }
                Err(i) => list.insert(i, Breakpoint::new(line)),
            }
        }
        self.set_breakpoints(list, cx);
    }

    /// Removes the breakpoint on `line`, if any.
    pub fn remove_breakpoint(&mut self, line: usize, cx: &mut Context<Self>) {
        let mut list = self.breakpoints.clone();
        list.retain(|b| b.line != line);
        self.set_breakpoints(list, cx);
    }

    /// Adds `breakpoint`, or replaces the one on its line.
    pub fn put_breakpoint(&mut self, breakpoint: Breakpoint, cx: &mut Context<Self>) {
        let mut list = self.breakpoints.clone();
        list.retain(|b| b.line != breakpoint.line);
        list.push(breakpoint);
        self.set_breakpoints(list, cx);
    }

    /// Where a debugged program is stopped in this file.
    pub fn execution(&self) -> Option<ExecutionLine> {
        self.execution
    }

    pub fn set_execution(&mut self, execution: Option<ExecutionLine>, cx: &mut Context<Self>) {
        let execution = execution.map(|mut e| {
            e.line = e.line.min(self.doc.rope.len_lines().saturating_sub(1));
            e
        });
        if execution != self.execution {
            self.execution = execution;
            cx.notify();
        }
    }

    /// Moves breakpoints and the stopped line through edits that turned `old` into the
    /// current text.
    fn map_lines(&mut self, old: &Rope, edits: &[Edit], cx: &mut Context<Self>) {
        if !self.breakpoints.is_empty()
            && breakpoints::map_breakpoints(&mut self.breakpoints, old, edits, &self.doc.rope)
        {
            cx.emit(BufferEvent::BreakpointsChanged);
        }
        if let Some(e) = &mut self.execution {
            e.line = breakpoints::map_line(e.line, old, edits, &self.doc.rope);
        }
    }

    /// Changed regions compared with the older version set by [`Self::set_diff_base`],
    /// sorted by position.
    pub fn line_changes(&self) -> &[LineChange] {
        &self.line_changes
    }

    /// The older version the changes are compared with.
    pub fn diff_base(&self) -> Option<&Arc<str>> {
        self.diff_base.as_ref()
    }

    /// Whether [`Self::line_changes`] were compared at the current text, rather than
    /// moved along with edits since (their old lines may no longer match then).
    pub fn changes_current(&self) -> bool {
        self.diff_base.is_some() && self.changes_version == Some(self.version)
    }

    /// Whether the changes were compared with the current diff base at least once
    /// (they may have been moved along with edits since).
    pub fn compared(&self) -> bool {
        self.diff_base.is_some() && self.changes_version.is_some()
    }

    /// Changes whenever the diff base or the compared changes are replaced.
    pub fn diff_generation(&self) -> u64 {
        self.diff_generation
    }

    /// Compares again right away (when a change is about to be reverted or staged
    /// and the comparison is behind the text).
    pub fn compare_now(&mut self, cx: &mut Context<Self>) {
        if self.diff_base.is_some() && !self.changes_current() {
            self.schedule_diff(Duration::ZERO, cx);
        }
    }

    /// Sets the older version (already decoded like this document) that the change
    /// bars compare against, or `None` for no bars.
    pub fn set_diff_base(&mut self, base: Option<Arc<str>>, cx: &mut Context<Self>) {
        let same = match (&self.diff_base, &base) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b) || a == b,
            _ => false,
        };
        if same {
            return;
        }
        self.diff_base = base;
        self.changes_version = None;
        self.diff_generation += 1;
        if self.diff_base.is_none() {
            self._diff_task = None;
            self.line_changes.clear();
            cx.notify();
            return;
        }
        self.schedule_diff(Duration::ZERO, cx);
    }

    /// Compares the text with the diff base after `delay`, off the UI thread. A newer
    /// edit replaces the pending comparison; a result for an older version is dropped.
    fn schedule_diff(&mut self, delay: Duration, cx: &mut Context<Self>) {
        let Some(base) = self.diff_base.clone() else {
            return;
        };
        let rope = self.doc.rope.clone();
        let version = self.version;
        self._diff_task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let changes = cx
                .background_spawn(async move { line_diff::line_changes(&base, &rope) })
                .await;
            this.update(cx, |buffer, cx| {
                if buffer.version != version {
                    return;
                }
                let changes = changes.unwrap_or_default();
                buffer.changes_version = Some(version);
                if changes != buffer.line_changes {
                    buffer.line_changes = changes;
                    buffer.diff_generation += 1;
                }
                // Views waiting for a current comparison look again.
                cx.notify();
            })
            .ok();
        }));
    }

    /// Tells the views their inlay hints may be stale (a server asked, a server
    /// started, or the settings changed).
    pub fn hints_outdated(&mut self, cx: &mut Context<Self>) {
        cx.emit(BufferEvent::HintsOutdated);
    }

    pub(crate) fn refresh_language(&mut self) {
        let path = if self.scratch {
            None
        } else {
            self.doc.path.as_deref()
        };
        let (language, comments) = match self.language_override {
            Some(name) => {
                let language = language_by_name(name);
                (language, language.map(|l| l.comments))
            }
            None => (
                path.and_then(language_for_path),
                path.and_then(comment_tokens_for_path),
            ),
        };
        self.pairs = auto_pairs(language);
        self.language = language.filter(|_| Syntax::fits(&self.doc.rope));
        self.comment_tokens = comments;
        self.syntax = None;
        self.attach_syntax();
    }

    /// Sets up the parse state if the language is compiled (see [`Self::parse`] for when
    /// it is not).
    fn attach_syntax(&mut self) {
        self.syntax = self
            .language
            .and_then(LanguageDef::loaded)
            .and_then(|config| Syntax::new(config, &self.doc.rope));
        self.refresh_capture_colors();
    }

    /// Compiles the document's language on a background thread, then parses. Until
    /// then the text is shown without colors.
    fn load_language(&mut self, cx: &mut Context<Self>) {
        let Some(language) = self.language.filter(|l| l.needs_loading()) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            cx.background_spawn(async move { language.load() }).await;
            this.update(cx, |buffer, cx| {
                // The language may have been changed meanwhile, or another load of it
                // may have been first.
                if buffer.syntax.is_none() && buffer.language.is_some_and(|l| !l.needs_loading()) {
                    buffer.attach_syntax();
                    buffer.parse(cx);
                    cx.emit(BufferEvent::SyntaxUpdated);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Brings the syntax tree up to date with the text: right away when that is quick,
    /// otherwise on a background thread (views repaint when it lands).
    pub(crate) fn parse(&mut self, cx: &mut Context<Self>) {
        let Some(syntax) = &mut self.syntax else {
            return self.load_language(cx);
        };
        if syntax.reparse_within(&self.doc.rope, SYNC_PARSE_BUDGET) {
            return;
        }
        let Some(job) = syntax.start_job(&self.doc.rope) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let parsed = cx.background_spawn(async move { job.run() }).await;
            this.update(cx, |buffer, cx| {
                let Some(syntax) = &mut buffer.syntax else {
                    return;
                };
                let again = syntax.finish_job(parsed);
                cx.emit(BufferEvent::SyntaxUpdated);
                cx.notify();
                if again {
                    buffer.parse(cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Looks for its language again: plugins brought languages or took some away.
    pub fn languages_changed(&mut self, cx: &mut Context<Self>) {
        let path = self.doc.path.as_deref().filter(|_| !self.scratch);
        let language = match self.language_override {
            Some(name) => language_by_name(name),
            None => path.and_then(language_for_path),
        };
        let language = language.filter(|_| Syntax::fits(&self.doc.rope));
        let same = match (language, self.language) {
            (Some(a), Some(b)) => std::ptr::eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if self.scratch || same {
            return;
        }
        self.refresh_language();
        self.parse(cx);
        cx.emit(BufferEvent::FileChanged);
        cx.notify();
    }

    /// Reads what the text declares (see [`syntax::outline`]). `None` without a tree.
    pub fn outline(&self) -> Option<syntax::outline::OutlineJob> {
        self.syntax.as_ref()?.outline(&self.doc.rope)
    }

    /// Whether the syntax tree is there and of the text as it is now.
    pub fn syntax_is_current(&self) -> bool {
        self.syntax.as_ref().is_some_and(Syntax::is_current)
    }

    /// The language picked with [`Self::set_language`], if one was.
    pub fn chosen_language(&self) -> Option<&'static str> {
        self.language_override
    }

    /// Uses language `name` ("Plain Text" for none) instead of the one the file name
    /// implies, or goes back to that one with `None`.
    pub fn set_language(&mut self, name: Option<&'static str>, cx: &mut Context<Self>) {
        if self.scratch || self.language_override == name {
            return;
        }
        self.language_override = name;
        self.refresh_language();
        self.parse(cx);
        cx.emit(BufferEvent::FileChanged);
        cx.notify();
    }

    /// How comments are written at `byte`: in a script inside HTML, as in the script's
    /// language.
    pub(crate) fn comment_tokens_at(&self, byte: usize) -> Option<CommentTokens> {
        let embedded = (self.syntax.as_ref()).and_then(|s| s.embedded_language(byte));
        embedded.map(|l| l.comments).or(self.comment_tokens)
    }

    /// The brackets and quotes that close themselves at `byte`: in a script inside HTML,
    /// the script's.
    pub(crate) fn pairs_at(&self, byte: usize) -> &'static [(char, char)] {
        let embedded = (self.syntax.as_ref()).and_then(|s| s.embedded_language(byte));
        embedded.map_or(self.pairs, |language| auto_pairs(Some(language)))
    }

    /// Looks up the active theme's color for each highlight capture, if the theme changed
    /// since the last time.
    pub(crate) fn sync_capture_colors(&mut self) {
        // Another language's colors may be there by now, for the code inside this one's.
        if self.colors_generation != theme::generation()
            || self.capture_colors.len() < syntax::capture_count()
        {
            self.refresh_capture_colors();
        }
    }

    fn refresh_capture_colors(&mut self) {
        self.colors_generation = theme::generation();
        self.capture_colors = self
            .syntax
            .as_ref()
            .map(|_| {
                (syntax::capture_names().into_iter())
                    .map(theme::color_for_capture)
                    .collect()
            })
            .unwrap_or_default();
    }

    /// Follows the file to a new path; the language is picked again.
    pub(crate) fn set_path(&mut self, path: std::path::PathBuf, cx: &mut Context<Self>) {
        if self.doc.path.as_ref() == Some(&path) {
            return;
        }
        self.stop_background_save();
        self.doc.path = Some(path);
        self.refresh_language();
        self.parse(cx);
        cx.emit(BufferEvent::FileChanged);
        cx.notify();
    }

    /// Applies an edit an editor made on its copy of the text. Returns the new version,
    /// or `None` (changing nothing) if the editor's text was not the current one.
    pub(crate) fn commit(&mut self, commit: Commit, cx: &mut Context<Self>) -> Option<u64> {
        if commit.base != self.version || self.is_read_only() {
            return None;
        }
        if let Some(step) = commit.undo {
            let joins = step.coalesce && step.continues && self.typing == Some(commit.editor);
            if !joins {
                if self.undo.len() == UNDO_LIMIT {
                    self.undo.pop_front();
                }
                self.undo.push_back(step.snapshot);
            }
            self.redo.clear();
            self.typing = step.coalesce.then_some(commit.editor);
        }
        if let Some(syntax) = &mut self.syntax {
            for edit in &commit.syntax_edits {
                syntax.edit(edit);
            }
        }
        let old = std::mem::replace(&mut self.doc.rope, commit.text);
        if !self.breakpoints.is_empty() || self.execution.is_some() {
            self.map_lines(&old, &commit.edits, cx);
        }
        if !self.diagnostics.is_empty() {
            map_diagnostics(&mut self.diagnostics, &commit.edits);
        }
        if !self.decorations.is_empty() {
            decorations::map(&mut self.decorations, &commit.edits);
        }
        if !self.line_changes.is_empty() {
            line_diff::map_changes(&mut self.line_changes, &commit.edits);
        }
        Some(self.changed(commit.editor, Some(commit.edits.into()), cx))
    }

    /// Undoes (or redoes) one step for `editor`, whose cursors are `sels`. `None` if
    /// there is nothing to undo or the editor's text was not the current one.
    pub(crate) fn restore(
        &mut self,
        undo: bool,
        editor: EntityId,
        base: u64,
        sels: Selections,
        cx: &mut Context<Self>,
    ) -> Option<Restored> {
        if base != self.version || self.is_read_only() {
            return None;
        }
        let step = if undo {
            self.undo.pop_back()
        } else {
            self.redo.pop()
        }?;
        let current = Snapshot {
            rope: self.doc.rope.clone(),
            sels,
            editor,
        };
        if undo {
            self.redo.push(current);
        } else {
            self.undo.push_back(current);
        }
        self.typing = None;
        let old = std::mem::replace(&mut self.doc.rope, step.rope);
        // Tell the tree what changed, so the reparse is incremental instead of from
        // scratch.
        if let Some(edit) = text::ops::diff(&old, &self.doc.rope) {
            if let Some(syntax) = &mut self.syntax {
                syntax.edit(&input_edit(&old, &self.doc.rope, &edit));
            }
            map_diagnostics(&mut self.diagnostics, std::slice::from_ref(&edit));
            decorations::map(&mut self.decorations, std::slice::from_ref(&edit));
            line_diff::map_changes(&mut self.line_changes, std::slice::from_ref(&edit));
            if !self.breakpoints.is_empty() || self.execution.is_some() {
                self.map_lines(&old, std::slice::from_ref(&edit), cx);
            }
        }
        let version = self.changed(editor, None, cx);
        Some(Restored {
            text: self.doc.rope.clone(),
            version,
            sels: (step.editor == editor).then_some(step.sels),
        })
    }

    /// Bookkeeping after the text changed.
    fn changed(
        &mut self,
        editor: EntityId,
        edits: Option<Rc<[Edit]>>,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.parse(cx);
        if !self.scratch && !self.is_read_only() {
            // Only undo and redo (no edits given) can lead back to the saved text.
            self.doc.dirty = edits.is_some() || !self.is_saved();
        }
        self.version += 1;
        self.schedule_diff(DIFF_DELAY, cx);
        cx.emit(BufferEvent::Changed {
            editor,
            edits,
            text: self.doc.rope.clone(),
            version: self.version,
        });
        cx.notify();
        self.version
    }

    fn is_saved(&self) -> bool {
        self.saved.as_ref().is_some_and(|(saved, format)| {
            let text = &self.doc.rope;
            // Usually the same rope, or another length: only then is the text read.
            *format == self.doc.format()
                && (saved.is_instance(text)
                    || (saved.len_bytes() == text.len_bytes() && saved == text))
        })
    }

    /// The encoding picked by hand, if one was.
    pub(crate) fn encoding_choice(&self) -> Option<&'static Encoding> {
        self.encoding_choice
    }

    pub(crate) fn choose_encoding(&mut self, encoding: Option<&'static Encoding>) {
        self.encoding_choice = encoding;
    }

    /// Changes how the text is written: its encoding or line endings. That is an unsaved
    /// change like any other, but not one to undo. Says why if it can't be done.
    pub fn set_format(&mut self, format: Format, cx: &mut Context<Self>) -> Result<(), String> {
        if let Some(why) = self.why_read_only() {
            return Err(why.into());
        }
        let name = self.doc.file_name();
        if self.doc.lossy {
            return Err(format!(
                "Some of {name} could not be read as {}. Reopen it with the right encoding first.",
                self.doc.encoding.name()
            ));
        }
        if self.style.crlf.is_some_and(|crlf| crlf != format.crlf) && format.crlf != self.doc.crlf {
            return Err(format!(
                "An .editorconfig file sets the line endings of {name}."
            ));
        }
        self.settle_writes();
        let picked = format.encoding != self.doc.encoding;
        (self.doc.set_format(format)).map_err(|err| format!("{name} stays as it is: {err}."))?;
        if picked {
            self.encoding_choice = Some(format.encoding);
        }
        if !self.scratch {
            self.doc.dirty = !self.is_saved();
        }
        cx.emit(BufferEvent::FileChanged);
        cx.notify();
        Ok(())
    }

    /// Takes the file state (encoding, line endings, disk state) of a freshly loaded
    /// copy whose text the buffer now has. Nothing is unsaved afterwards.
    pub(crate) fn adopt_file_state(&mut self, fresh: Document, cx: &mut Context<Self>) {
        self.stop_background_save();
        let rope = std::mem::take(&mut self.doc.rope);
        self.doc = Document { rope, ..fresh };
        self.saved = Some((self.doc.rope.clone(), self.doc.format()));
        self.overwrite_armed = false;
        cx.emit(BufferEvent::FileChanged);
    }

    /// Before a save by `editor`, whose cursors are `sels`: makes the text and its line
    /// endings what the document's style asks for, as one step to undo.
    pub(crate) fn tidy(&mut self, editor: EntityId, sels: Selections, cx: &mut Context<Self>) {
        if self.scratch || self.is_read_only() {
            return;
        }
        if let Some(crlf) = self.style.crlf {
            self.doc.crlf = crlf;
        }
        // From the last to the first, so that each is right in the text before it.
        let mut edits = self.style.tidy(&self.doc.rope);
        if edits.is_empty() {
            return;
        }
        edits.reverse();
        let old = self.doc.rope.clone();
        let mut text = old.clone();
        let mut syntax_edits = Vec::with_capacity(edits.len());
        for edit in &edits {
            let before = text.clone();
            text.remove(edit.range.clone());
            text.insert(edit.range.start, &edit.text);
            syntax_edits.push(input_edit(&before, &text, edit));
        }
        self.commit(
            Commit {
                // No view made it, so all of them follow.
                editor: cx.entity_id(),
                base: self.version,
                text,
                edits,
                syntax_edits,
                undo: Some(UndoStep {
                    snapshot: Snapshot {
                        rope: old,
                        sels,
                        editor,
                    },
                    coalesce: false,
                    continues: false,
                }),
            },
            cx,
        );
    }

    /// Writes the text to `path`, which becomes the document's path.
    pub(crate) fn save_to(
        &mut self,
        path: &std::path::Path,
        cx: &mut Context<Self>,
    ) -> anyhow::Result<()> {
        let renamed = self.doc.path.as_deref() != Some(path);
        self.stop_background_save();
        self.doc.save_to(path)?;
        self.saved = Some((self.doc.rope.clone(), self.doc.format()));
        self.overwrite_armed = false;
        if renamed {
            self.refresh_language();
            self.parse(cx);
        }
        cx.emit(BufferEvent::FileChanged);
        cx.notify();
        Ok(())
    }

    fn writes(&self) -> MutexGuard<'_, Writes> {
        self.writes.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// From here on no background save writes the file: one that is writing right now is
    /// waited for, one that has not begun gives up.
    fn stop_background_save(&mut self) {
        self.writes().number += 1;
        self.settle_writes();
    }

    /// Takes note of what a background save has written by now. Call it before comparing
    /// with the file on disk, or our own writing looks like another program's.
    pub(crate) fn settle_writes(&mut self) {
        let Some((saved, state)) = self.writes().landed.take() else {
            return;
        };
        self.doc.disk_state = state;
        self.doc.mixed_line_endings = false;
        self.saved = Some(saved);
        self.doc.dirty = !self.is_saved();
        self.overwrite_armed = false;
    }

    /// Whether [`Self::save_in_background`] has something to do: there are unsaved
    /// changes, and a file they may go to without asking anyone.
    fn can_save_quietly(&self) -> bool {
        let doc = &self.doc;
        doc.dirty && doc.path.is_some() && !doc.lossy && !self.scratch && !self.is_read_only()
    }

    /// Saves the text as it is now, on another thread, unless another program changed or
    /// deleted the file. `None` when there is nothing to save, or a save is running (it
    /// is then followed by another one). The task has to be kept until it is done.
    pub(crate) fn save_in_background(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Task<anyhow::Result<QuietSave>>> {
        if !self.can_save_quietly() {
            return None;
        }
        if self.auto_save != AutoSave::Idle {
            self.auto_save = AutoSave::RunningAndAgain;
            return None;
        }
        self.auto_save = AutoSave::Running;
        let (writes, number) = (self.writes.clone(), self.writes().number);
        let mut doc = self.doc.clone();
        let written = cx.background_spawn(async move {
            let mut writes = writes.lock().unwrap_or_else(PoisonError::into_inner);
            if writes.number != number {
                return Ok(QuietSave::Overtaken);
            }
            if doc.disk_status() != DiskStatus::Unchanged {
                return Ok(QuietSave::ChangedOnDisk);
            }
            if let Some(path) = doc.path.clone() {
                doc.save_to(&path)?;
                let format = doc.format();
                writes.landed = Some(((doc.rope, format), doc.disk_state));
            }
            anyhow::Ok(QuietSave::Saved)
        });
        Some(cx.spawn(async move |this, cx| {
            let result = written.await;
            this.update(cx, |buffer, cx| {
                let again = buffer.auto_save == AutoSave::RunningAndAgain;
                buffer.auto_save = AutoSave::Idle;
                if !matches!(result, Ok(QuietSave::Saved)) {
                    return result;
                }
                buffer.settle_writes();
                cx.emit(BufferEvent::FileChanged);
                cx.notify();
                Ok(match again && buffer.can_save_quietly() {
                    true => QuietSave::SavedButChanged,
                    false => QuietSave::Saved,
                })
            })?
        }))
    }
}

/// Keeps a save in the background and everything else that writes the file, or reads it
/// again, from crossing each other. Locked while the file is written.
#[derive(Default)]
struct Writes {
    /// Counts what makes a background save that was started before out of date.
    number: u64,
    /// The text a background save wrote and the file after it, not taken note of yet.
    landed: Option<((Rope, Format), Option<DiskState>)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AutoSave {
    Idle,
    Running,
    /// And asked for again meanwhile.
    RunningAndAgain,
}

/// What became of a save in the background.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuietSave {
    Saved,
    /// There are changes since that should be saved as well.
    SavedButChanged,
    /// Another program changed or deleted the file: only the user can decide.
    ChangedOnDisk,
    /// The file was saved or renamed by hand meanwhile.
    Overtaken,
}

/// The tree-sitter edit for `edit` (char range in `old`, replaced to give `new`).
fn input_edit(old: &Rope, new: &Rope, edit: &Edit) -> InputEdit {
    let start_byte = old.char_to_byte(edit.range.start);
    let old_end_byte = old.char_to_byte(edit.range.end);
    let new_end_byte = start_byte + edit.text.len();
    InputEdit {
        start_byte,
        old_end_byte,
        new_end_byte,
        start_position: syntax::point_at(old, start_byte),
        old_end_position: syntax::point_at(old, old_end_byte),
        new_end_position: syntax::point_at(new, new_end_byte),
    }
}
