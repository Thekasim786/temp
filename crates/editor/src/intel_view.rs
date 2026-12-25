//! The editor's language features on screen: the hover popup (problems and
//! information about the code under the mouse), the completion list, and moving
//! between problems. Data comes from the [`crate::intel::LanguageProvider`].
//!
//! Everything here is driven by the user: nothing is requested while idle, a newer
//! request replaces (and so cancels) an older one, and answers that no longer fit the
//! text are dropped.

use std::ops::Range;
use std::rc::Rc;
use std::time::Duration;

use gpui::{
    Anchor, AnyElement, App, Context, FontWeight, HighlightStyle, InteractiveElement, IntoElement,
    MouseButton, ParentElement, Pixels, Point, ScrollEvent, SharedString,
    StatefulInteractiveElement, Styled, StyledText, Task, Window, anchored, deferred, div, point,
    prelude::FluentBuilder, px,
};
use text::ops::Edit;
use text::snippet::Snippet;
use text::{Selection, Selections};
use ui::theme::{self, scaled};

use crate::editor::Editor;
use crate::intel::{
    CompletionItem, CompletionKind, Diagnostic, HoverBlock, MAX_COMPLETIONS, Severity, Typed,
    fuzzy_match, is_word_char, language_provider,
};
use crate::on_screen::OnScreen;
use crate::snippet_session::{self, Session};
use crate::{NextProblem, PreviousProblem, ShowHover, TriggerSuggest};
use text::line_col;

/// How long the mouse rests on text before its hover shows.
const HOVER_DELAY: Duration = Duration::from_millis(350);
/// Rows of the completion list shown at once.
const MENU_ROWS: usize = 12;

#[derive(Default)]
pub(crate) struct IntelState {
    hover: Option<HoverPopup>,
    hover_task: Option<Task<()>>,
    /// The offset a pending (delayed) hover is for.
    hover_pending: Option<usize>,
    menu: Option<CompletionMenu>,
    completion_task: Option<Task<()>>,
    /// Where the word starts whose completions are on their way.
    completing: Option<usize>,
    /// The earliest offset any edit touched since the last completion request, to
    /// know whether its answer still fits the text.
    edited_from: Option<usize>,
    pub(crate) signature: crate::signature_view::SignatureState,
    pub(crate) symbols: crate::symbol_highlight::SymbolHighlightState,
    pub(crate) inlays: OnScreen<crate::InlayHint>,
    pub(crate) tokens: OnScreen<crate::SemanticToken>,
    pub(crate) lenses: OnScreen<crate::CodeLens>,
}

impl IntelState {
    pub(crate) fn has_menu(&self) -> bool {
        self.menu.is_some()
    }
}

struct HoverPopup {
    /// The text the popup is about; the mouse leaving it closes the popup.
    range: Range<usize>,
    diagnostics: Vec<Diagnostic>,
    blocks: Vec<HoverBlock>,
    /// Opened from the keyboard (Show Hover, F8): stays until the cursor moves.
    keyboard: bool,
}

struct CompletionMenu {
    /// Where the word being completed starts, in the current text.
    anchor: usize,
    items: Rc<[CompletionItem]>,
    /// Indices into `items` that match what was typed, best first.
    matches: Vec<u32>,
    selected: usize,
    top: usize,
    incomplete: bool,
    /// Where the cursor was if only items matching the text before it were given.
    narrowed_at: Option<usize>,
}

impl CompletionMenu {
    /// Whether the text before the cursor, now at `head`, may have items it lacks.
    fn lacks(&self, head: usize) -> bool {
        self.incomplete || self.narrowed_at.is_some_and(|at| head < at)
    }
}

/// Keys the completion list takes while it is open.
#[derive(Clone, Copy)]
pub(crate) enum MenuKey {
    Up,
    Down,
    PageUp,
    PageDown,
    Accept,
    Close,
}

impl Editor {
    // ---------------------------------------------------------------- bookkeeping

    /// After any edit (this view's or another's): popups that described the old text
    /// close, and the completion list survives only edits at or after its word.
    pub(crate) fn intel_after_edit(&mut self, edits: &[Edit]) {
        self.intel.inlays.after_edit(edits);
        self.intel.tokens.after_edit(edits);
        self.intel.lenses.after_edit(edits);
        if let Some(session) = &mut self.snippet {
            session.edited(edits);
        }
        let Some(first) = edits.iter().map(|e| e.range.start).min() else {
            return;
        };
        self.intel.edited_from = Some(self.intel.edited_from.map_or(first, |f| f.min(first)));
        self.intel.hover = None;
        self.intel.hover_task = None;
        self.intel.hover_pending = None;
        if self.intel.menu.as_ref().is_some_and(|m| first < m.anchor) {
            self.close_completions();
        }
    }

    /// After the cursor moved without an edit: the completion list and a keyboard
    /// hover close.
    pub(crate) fn intel_after_move(&mut self) {
        self.close_completions();
        if self.intel.hover.as_ref().is_some_and(|h| h.keyboard) {
            self.intel.hover = None;
        }
    }

    pub(crate) fn close_completions(&mut self) {
        self.intel.menu = None;
        self.intel.completion_task = None;
        self.intel.completing = None;
    }

    /// Closes popups (the editor lost focus, scrolled, or the mouse left it).
    pub(crate) fn hide_popups(&mut self, cx: &mut Context<Self>) {
        self.close_signature(cx);
        if self.intel.hover.is_some()
            || self.intel.menu.is_some()
            || self.intel.hover_task.is_some()
        {
            self.intel.hover = None;
            self.intel.hover_task = None;
            self.intel.hover_pending = None;
            self.close_completions();
            cx.notify();
        }
    }

    // ---------------------------------------------------------------- completion

    /// After the user typed `typed` at the cursors: opens, narrows or closes the
    /// completion list.
    pub(crate) fn after_typing(&mut self, typed: &str, cx: &mut Context<Self>) {
        if self.single_line || self.sels.all().iter().any(|s| !s.is_empty()) {
            return self.close_completions();
        }
        let Some(last) = typed.chars().last() else {
            return;
        };
        if is_word_char(last) && typed.chars().count() == 1 {
            let head = self.sels.primary().head;
            let complete = (self.intel.menu.as_ref()).is_some_and(|menu| !menu.incomplete);
            self.refilter();
            // An answer on its way for this word is narrowed to it when it comes. Asking
            // anew with each key would show nothing until the typing stops.
            if !complete && self.intel.completing != Some(word_start(self.rope(), head)) {
                self.request_completions(None, cx);
            }
            cx.notify();
            return;
        }
        let Some(provider) = language_provider(cx) else {
            return self.close_completions();
        };
        let triggers = provider.completion_triggers(&self.buffer().clone(), cx);
        let head = self.sels.primary().head;
        let trigger = triggers.and_then(|triggers| {
            triggers
                .iter()
                .find(|t| ends_with_at(self.rope(), head, t))
                .cloned()
        });
        match trigger {
            Some(t) => self.request_completions(Some(t), cx),
            None => self.close_completions(),
        }
        cx.notify();
    }

    /// After Backspace or Delete: narrows the list, or closes it when the cursor left
    /// the word.
    pub(crate) fn after_deleting(&mut self, cx: &mut Context<Self>) {
        let Some(menu) = &self.intel.menu else { return };
        let head = self.sels.primary().head;
        if head < menu.anchor || self.sels.is_multiple() {
            return self.close_completions();
        }
        let lacks = menu.lacks(head);
        self.refilter();
        if lacks {
            self.request_completions(None, cx);
        }
        cx.notify();
    }

    fn trigger_suggest(&mut self, _: &TriggerSuggest, _: &mut Window, cx: &mut Context<Self>) {
        if self.single_line {
            return;
        }
        self.request_completions(None, cx);
    }

    /// Asks for completions at the primary cursor. The list (if any) stays until the
    /// answer replaces it.
    fn request_completions(&mut self, trigger: Option<SharedString>, cx: &mut Context<Self>) {
        let Some(provider) = language_provider(cx) else {
            return;
        };
        let head = self.sels.primary().head;
        let anchor = word_start(self.rope(), head);
        let buffer = self.buffer().clone();
        let Some(task) = provider.completions(&buffer, head, trigger, cx) else {
            return;
        };
        let asked = head;
        self.intel.completing = Some(anchor);
        self.intel.edited_from = None;
        let version = self.version;
        self.intel.completion_task = Some(cx.spawn(async move |this, cx| {
            let completions = task.await;
            this.update(cx, |editor, cx| {
                editor.intel.completing = None;
                // Edits since the request must all be at or after the word, or the
                // answer's ranges no longer fit the text.
                if editor.version != version
                    && editor.intel.edited_from.is_some_and(|from| from < anchor)
                {
                    return;
                }
                let head = editor.sels.primary().head;
                if head < anchor || word_start(editor.rope(), head) != anchor {
                    return;
                }
                // What was typed or deleted meanwhile may have other items.
                let Some(completions) = completions else {
                    if head > asked {
                        editor.request_completions(None, cx);
                    }
                    return;
                };
                let mut items = completions.items;
                items.truncate(MAX_COMPLETIONS);
                let menu = CompletionMenu {
                    anchor,
                    items: items.into(),
                    matches: Vec::new(),
                    selected: 0,
                    top: 0,
                    incomplete: completions.incomplete,
                    narrowed_at: completions.narrowed.then_some(asked),
                };
                let lacks = head != asked && menu.lacks(head);
                editor.intel.menu = Some(menu);
                editor.refilter();
                if lacks {
                    editor.request_completions(None, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    /// Re-ranks the list for what has been typed since its anchor. An empty result
    /// hides the list.
    fn refilter(&mut self) {
        let head = self.sels.primary().head;
        let rope = self.rope().clone();
        let Some(menu) = &mut self.intel.menu else {
            return;
        };
        if head < menu.anchor || head - menu.anchor > 256 {
            self.intel.menu = None;
            return;
        }
        if rope
            .slice(menu.anchor..head)
            .chars()
            .any(|c| !is_word_char(c))
        {
            self.intel.menu = None;
            return;
        }
        let mut typed = Typed::new(&rope, menu.anchor, head);
        let mut scored: Vec<(i32, u32)> = menu
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, item)| {
                let score = typed.score(item.replace.start, &item.filter)?;
                let bonus =
                    if item.preselect { 2 } else { 0 } - if item.deprecated { 3 } else { 0 };
                Some((score + bonus, i as u32))
            })
            .collect();
        let items = &menu.items;
        scored.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| items[a.1 as usize].sort.cmp(&items[b.1 as usize].sort))
                .then_with(|| items[a.1 as usize].label.cmp(&items[b.1 as usize].label))
        });
        if scored.is_empty() {
            self.intel.menu = None;
            return;
        }
        menu.matches = scored.into_iter().map(|(_, i)| i).collect();
        menu.selected = 0;
        menu.top = 0;
    }

    /// Handles a key while the completion list is open. `false` when it is closed (the
    /// key then does its usual job).
    pub(crate) fn completion_key(
        &mut self,
        key: MenuKey,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(menu) = &mut self.intel.menu else {
            return false;
        };
        let n = menu.matches.len();
        if n == 0 {
            self.intel.menu = None;
            return false;
        }
        match key {
            MenuKey::Up => menu.selected = (menu.selected + n - 1) % n,
            MenuKey::Down => menu.selected = (menu.selected + 1) % n,
            MenuKey::PageUp => menu.selected = menu.selected.saturating_sub(MENU_ROWS - 1),
            MenuKey::PageDown => menu.selected = (menu.selected + MENU_ROWS - 1).min(n - 1),
            MenuKey::Close => self.close_completions(),
            MenuKey::Accept => self.accept_completion(window, cx),
        }
        if let Some(menu) = &mut self.intel.menu {
            if menu.selected < menu.top {
                menu.top = menu.selected;
            } else if menu.selected >= menu.top + MENU_ROWS {
                menu.top = menu.selected + 1 - MENU_ROWS;
            }
        }
        cx.notify();
        true
    }

    /// Inserts the selected completion at every cursor that has the same word before
    /// it, plus its other edits (imports), as one undo step.
    fn accept_completion(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.intel.menu.take() else {
            return;
        };
        self.close_completions();
        let Some(item) = menu
            .matches
            .get(menu.selected)
            .and_then(|&i| menu.items.get(i as usize))
        else {
            return;
        };
        let rope = self.rope().clone();
        let head = self.sels.primary().head;
        // The server's range starts at or before the word; nothing before the word
        // has changed since (or the list would have closed), so it still fits.
        let start = if item.replace.start <= menu.anchor {
            item.replace.start
        } else {
            menu.anchor
        };
        if start > head {
            return;
        }
        let snippet = item.snippet.then(|| {
            let (_, col) = line_col(&rope, start);
            let indent: String = (rope.slice(start - col..start).chars())
                .take_while(|c| *c == ' ' || *c == '\t')
                .collect();
            let source = snippet_session::indented(&item.text, &indent, self.indent(cx));
            Snippet::parse(&source, &|name| self.snippet_variable(name, start, cx))
        });
        let text = snippet.as_ref().map_or(&item.text, |s| &s.text);
        let prefix: String = rope.slice(start..head).chars().collect();
        let prefix_len = head - start;
        let mut edits: Vec<Edit> = Vec::new();
        let mut carets = Vec::new();
        for s in self.sels.all() {
            let at = s.head;
            if at < prefix_len || !s.is_empty() {
                continue;
            }
            let from = at - prefix_len;
            if rope.slice(from..at).chars().eq(prefix.chars()) {
                edits.push(Edit::new(from..at, text.clone()));
                carets.push(edits.len() - 1);
            }
        }
        if edits.is_empty() {
            return;
        }
        // Other edits must lie before the word (unchanged since the request) and not
        // overlap ours; any that do not are left out rather than put in the wrong place.
        for extra in &item.additional {
            let fits = extra.range.end <= menu.anchor
                && extra.range.start <= extra.range.end
                && !edits.iter().any(|e| ranges_touch(&e.range, &extra.range));
            if fits {
                edits.push(extra.clone());
            }
        }
        let mut order: Vec<usize> = (0..edits.len()).collect();
        order.sort_by_key(|&i| (edits[i].range.start, edits[i].range.end));
        let sorted: Vec<Edit> = order.iter().map(|&i| edits[i].clone()).collect();
        // Where each text begins and its cursor ends up (after it), shifted by the edits
        // before it.
        let mut shift: isize = 0;
        let mut starts = Vec::new();
        let mut new_heads = Vec::new();
        for &i in &order {
            let e = &edits[i];
            let inserted = e.text.chars().count() as isize;
            if carets.contains(&i) {
                let start = (e.range.start as isize + shift) as usize;
                starts.push(start);
                new_heads.push(start + inserted as usize);
            }
            shift += inserted - (e.range.end - e.range.start) as isize;
        }
        let primary = new_heads.len() - 1;
        let sels = match &snippet {
            Some(snippet) => snippet_session::first_selections(snippet, &starts),
            None => Selections::from_vec(
                new_heads.into_iter().map(Selection::caret).collect(),
                primary,
            ),
        };
        let version = self.version;
        self.snippet = None;
        self.commit_edits_pub(&sorted, sels, window, cx);
        // Not if the text could not be changed.
        if self.version != version {
            self.snippet = snippet.and_then(|s| Session::new(&s, &starts));
        }
    }

    /// Puts a snippet that a tool wrote in place of each of `ranges` (sorted, in the text at
    /// buffer version `version`), as one undo step. Returns `false`, changing nothing, if
    /// the text is another one by now or the ranges do not fit it.
    pub fn insert_snippet(
        &mut self,
        source: &str,
        ranges: &[Range<usize>],
        version: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let rope = self.rope().clone();
        let fits = !ranges.is_empty()
            && version == self.version
            && ranges
                .iter()
                .all(|r| r.start <= r.end && r.end <= rope.len_chars())
            && ranges.windows(2).all(|w| w[0].end < w[1].start);
        if !fits {
            return false;
        }
        let first = ranges[0].start;
        let (_, col) = line_col(&rope, first);
        let indent: String = (rope.slice(first - col..first).chars())
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        let source = snippet_session::indented(source, &indent, self.indent(cx));
        let snippet = Snippet::parse(&source, &|name| match name {
            // It could read the text back, and the clipboard may hold a password.
            "CLIPBOARD" => Some(String::new()),
            "TM_SELECTED_TEXT" => Some(rope.slice(ranges[0].clone()).to_string()),
            name => self.snippet_variable(name, first, cx),
        });
        let inserted = snippet.text.chars().count();
        let (mut starts, mut added, mut removed) = (Vec::new(), 0, 0);
        for range in ranges {
            starts.push(range.start + added - removed);
            added += inserted;
            removed += range.len();
        }
        let edits: Vec<Edit> = (ranges.iter())
            .map(|range| Edit::new(range.clone(), snippet.text.clone()))
            .collect();
        let sels = snippet_session::first_selections(&snippet, &starts);
        self.close_completions();
        self.snippet = None;
        self.commit_edits_pub(&edits, sels, window, cx);
        // Not if the text could not be changed.
        if self.version == version {
            return false;
        }
        self.snippet = Session::new(&snippet, &starts);
        true
    }

    /// The value of a snippet variable, for a snippet inserted at `at`. `None` for one we
    /// do not know; one without a value here is empty.
    fn snippet_variable(&self, name: &str, at: usize, cx: &App) -> Option<String> {
        let buffer = self.buffer().read(cx);
        let path = buffer.doc().path.as_deref();
        let part = |part: Option<&std::ffi::OsStr>| {
            Some(part.unwrap_or_default().to_string_lossy().into_owned())
        };
        let (line, _) = line_col(self.rope(), at);
        let comments = buffer.comment_tokens_at(self.rope().char_to_byte(at));
        let block = comments.and_then(|c| c.block);
        Some(match name {
            "TM_FILENAME" => return part(path.and_then(|p| p.file_name())),
            "TM_FILENAME_BASE" => return part(path.and_then(|p| p.file_stem())),
            "TM_DIRECTORY" => return part(path.and_then(|p| p.parent()).map(|p| p.as_os_str())),
            "TM_FILEPATH" => return part(path.map(|p| p.as_os_str())),
            "TM_LINE_INDEX" => line.to_string(),
            "TM_LINE_NUMBER" => (line + 1).to_string(),
            "LINE_COMMENT" => comments.and_then(|c| c.line).unwrap_or_default().into(),
            "BLOCK_COMMENT_START" => block.map_or("", |b| b.0).into(),
            "BLOCK_COMMENT_END" => block.map_or("", |b| b.1).into(),
            "CLIPBOARD" => cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default(),
            // The word before the cursor is replaced, and nothing is selected.
            "TM_SELECTED_TEXT" | "TM_CURRENT_WORD" => String::new(),
            _ => return snippet_date(name),
        })
    }

    // ---------------------------------------------------------------- hover

    /// The mouse moved over the text: shows (after a pause) what is known about the
    /// code under it, or closes a popup it moved away from.
    pub(crate) fn hover_mouse_move(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let at = self.text_offset_at(position);
        if let Some(h) = &self.intel.hover
            && !h.keyboard
            && !at.is_some_and(|o| h.range.start <= o && o <= h.range.end)
        {
            self.intel.hover = None;
            cx.notify();
        }
        let Some(offset) = at else {
            self.intel.hover_task = None;
            self.intel.hover_pending = None;
            return;
        };
        if self
            .intel
            .hover
            .as_ref()
            .is_some_and(|h| h.range.start <= offset && offset < h.range.end)
        {
            return;
        }
        // Still on the same word as the pending request: keep waiting.
        let word = word_at(self.rope(), offset);
        if self
            .intel
            .hover_pending
            .is_some_and(|p| word.contains(&p) || p == offset)
        {
            return;
        }
        self.intel.hover_pending = Some(offset);
        self.intel.hover_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_DELAY).await;
            this.update(cx, |editor, cx| editor.show_hover_at(offset, false, cx))
                .ok();
        }));
    }

    /// Shows problems at `offset` right away and asks the provider for more.
    fn show_hover_at(&mut self, offset: usize, keyboard: bool, cx: &mut Context<Self>) {
        let diagnostics: Vec<Diagnostic> = self
            .buffer()
            .read(cx)
            .diagnostics()
            .iter()
            .filter(|d| {
                d.range.start <= offset
                    && (offset < d.range.end || d.range.is_empty() && offset == d.range.start)
            })
            .take(8)
            .cloned()
            .collect();
        let word = word_at(self.rope(), offset);
        let mut range = if word.is_empty() {
            offset..offset + 1
        } else {
            word
        };
        for d in &diagnostics {
            range = range.start.min(d.range.start)..range.end.max(d.range.end);
        }
        let version = self.version;
        self.intel.hover = (!diagnostics.is_empty()).then(|| HoverPopup {
            range: range.clone(),
            diagnostics: diagnostics.clone(),
            blocks: Vec::new(),
            keyboard,
        });
        cx.notify();
        let Some(provider) = language_provider(cx) else {
            self.intel.hover_task = None;
            return;
        };
        let buffer = self.buffer().clone();
        let Some(task) = provider.hover(&buffer, offset, cx) else {
            self.intel.hover_task = None;
            return;
        };
        self.intel.hover_task = Some(cx.spawn(async move |this, cx| {
            let hover = task.await;
            this.update(cx, |editor, cx| {
                editor.intel.hover_task = None;
                if editor.version != version {
                    return;
                }
                let Some(hover) = hover.filter(|h| !h.blocks.is_empty()) else {
                    return;
                };
                let mut range = range;
                if let Some(r) = &hover.range {
                    range = range.start.min(r.start)..range.end.max(r.end);
                }
                editor.intel.hover = Some(HoverPopup {
                    range,
                    diagnostics,
                    blocks: hover.blocks,
                    keyboard,
                });
                cx.notify();
            })
            .ok();
        }));
    }

    fn show_hover(&mut self, _: &ShowHover, _: &mut Window, cx: &mut Context<Self>) {
        let head = self.sels.primary().head;
        self.show_hover_at(head, true, cx);
    }

    /// F8 / Shift+F8: moves to the next (previous) problem, wrapping around, and shows
    /// its message.
    fn go_to_problem(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let head = self.sels.primary().head;
        let target = {
            // Hints are not drawn, so they are not stops either. Sorted by start.
            let mut problems = self
                .buffer()
                .read(cx)
                .diagnostics()
                .iter()
                .filter(|d| d.severity != Severity::Hint);
            let found = if forward {
                problems
                    .clone()
                    .find(|d| d.range.start > head)
                    .or_else(|| problems.next())
            } else {
                problems
                    .clone()
                    .rev()
                    .find(|d| d.range.start < head)
                    .or_else(|| problems.next_back())
            };
            found.map(|d| d.range.start)
        };
        let Some(at) = target else {
            self.message = Some("No problems in this file.".into());
            cx.notify();
            return;
        };
        self.select_range(at..at, window, cx);
        self.center_cursor = true;
        self.show_hover_at(at, true, cx);
    }

    fn next_problem(&mut self, _: &NextProblem, window: &mut Window, cx: &mut Context<Self>) {
        self.go_to_problem(true, window, cx);
    }

    fn previous_problem(
        &mut self,
        _: &PreviousProblem,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_problem(false, window, cx);
    }

    pub(crate) fn register_intel_actions(div: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        div.on_action(cx.listener(Self::trigger_suggest))
            .on_action(cx.listener(Self::show_hover))
            .on_action(cx.listener(Self::next_problem))
            .on_action(cx.listener(Self::previous_problem))
            .on_action(cx.listener(Self::trigger_parameter_hints))
    }

    /// The mouse left the editor: a mouse hover closes (a keyboard one stays).
    pub(crate) fn hover_left(&mut self, cx: &mut Context<Self>) {
        if self.hovered_breakpoint.take().is_some() {
            cx.notify();
        }
        self.intel.hover_task = None;
        self.intel.hover_pending = None;
        if self.intel.hover.as_ref().is_some_and(|h| !h.keyboard) {
            self.intel.hover = None;
            cx.notify();
        }
    }

    /// Closes the hover popup on Escape. `true` if there was one.
    pub(crate) fn close_hover(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.intel.hover.take().is_some();
        self.intel.hover_task = None;
        self.intel.hover_pending = None;
        if open {
            cx.notify();
        }
        open
    }

    // ---------------------------------------------------------------- drawing

    /// The popups, drawn above everything (positioned from the last paint).
    pub(crate) fn render_popups(&self, window: &Window, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(menu) = &self.intel.menu
            && let Some(origin) = self.screen_point(menu.anchor, true)
        {
            out.push(
                deferred(
                    anchored()
                        .position(origin)
                        .snap_to_window_with_margin(px(8.))
                        .child(ui::over_pages(self.render_menu(menu, window, cx))),
                )
                .with_priority(2)
                .into_any_element(),
            );
        }
        out.extend(self.render_signature(cx));
        if let Some(hover) = &self.intel.hover
            && let Some(origin) = self.screen_point(hover.range.start, false)
        {
            out.push(
                deferred(
                    anchored()
                        .anchor(Anchor::BottomLeft)
                        .position(origin)
                        .snap_to_window_with_margin(px(8.))
                        .child(ui::over_pages(self.render_hover(hover, cx))),
                )
                .with_priority(1)
                .into_any_element(),
            );
        }
        out
    }

    /// Window position of `offset`'s row: its bottom-left (`below`) or top-left.
    pub(crate) fn screen_point(&self, offset: usize, below: bool) -> Option<Point<Pixels>> {
        let layout = self.layout.as_ref()?;
        let (line, col) = line_col(self.rope(), offset);
        let row = layout.row_for(line, col)?;
        let x = row.x_for(col);
        let y = if below {
            row.y + layout.line_height
        } else {
            row.y
        };
        let bounds = layout.text_bounds;
        let p = point(px(x), px(y));
        (bounds.contains(&point(px(x.max(f32::from(bounds.left()))), px(row.y)))).then_some(p)
    }

    fn render_menu(
        &self,
        menu: &CompletionMenu,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let line_height = window.line_height();
        let highlight = HighlightStyle {
            color: Some(theme::suggest_highlight().into()),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let head = self.sels.primary().head;
        let mut typed = Typed::new(self.rope(), menu.anchor, head);
        let rows = menu
            .matches
            .iter()
            .enumerate()
            .skip(menu.top)
            .take(MENU_ROWS)
            .filter_map(|(row, &i)| Some((row, menu.items.get(i as usize)?)))
            .map(|(row, item)| {
                let selected = row == menu.selected;
                let positions = if item.filter == item.label {
                    (typed.text(item.replace.start))
                        .and_then(|typed| fuzzy_match(typed, &item.label))
                        .map(|(_, p)| p)
                        .unwrap_or_default()
                } else {
                    Vec::new()
                };
                let label = &item.label;
                let highlights: Vec<(Range<usize>, HighlightStyle)> = label
                    .char_indices()
                    .enumerate()
                    .filter(|(ci, _)| positions.contains(ci))
                    .map(|(_, (b, c))| (b..b + c.len_utf8(), highlight))
                    .collect();
                let (badge, color) = kind_badge(item.kind);
                div()
                    .id(("completion", row))
                    .h(line_height)
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(theme::suggest_selected()))
                    .when(!selected, |d| d.hover(|d| d.bg(theme::list_hover())))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |editor, _, window, cx| {
                            cx.stop_propagation();
                            if let Some(menu) = &mut editor.intel.menu {
                                menu.selected = row;
                            }
                            editor.completion_key(MenuKey::Accept, window, cx);
                        }),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w(scaled(16.))
                            .text_color(color)
                            .text_size(scaled(11.))
                            .child(badge),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w(scaled(260.))
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .when(item.deprecated, |d| d.line_through())
                            .child(StyledText::new(label.clone()).with_highlights(highlights)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_right()
                            .text_color(theme::muted_foreground())
                            .children(item.detail.clone()),
                    )
            });
        div()
            .id("completion-menu")
            .occlude()
            .w(scaled(440.))
            .py(scaled(2.))
            .bg(theme::suggest_background())
            .border_1()
            .border_color(theme::suggest_border())
            .rounded_sm()
            .shadow_md()
            .text_color(theme::suggest_foreground())
            .font_family(theme::FONT_FAMILY)
            .on_scroll(cx.listener(|editor, event: &ScrollEvent, window, cx| {
                cx.stop_propagation();
                let dy = f32::from(event.delta.pixel_delta(window.line_height()).y);
                let key = if dy > 0. { MenuKey::Up } else { MenuKey::Down };
                if dy != 0. {
                    editor.completion_key(key, window, cx);
                }
            }))
            .children(rows)
    }

    fn render_hover(&self, hover: &HoverPopup, cx: &mut Context<Self>) -> impl IntoElement {
        let mut sections: Vec<AnyElement> = Vec::new();
        for d in &hover.diagnostics {
            let color = severity_color(d.severity);
            let mut tail = String::new();
            if let Some(source) = &d.source {
                tail.push_str(source);
            }
            if let Some(code) = &d.code {
                tail.push_str(&format!("({code})"));
            }
            sections.push(
                div()
                    .flex()
                    .gap_2()
                    .child(div().flex_none().w(scaled(3.)).bg(color).rounded_sm())
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(div().child(d.message.clone()))
                            .when(!tail.is_empty(), |el| {
                                el.child(div().text_color(theme::muted_foreground()).child(tail))
                            }),
                    )
                    .into_any_element(),
            );
        }
        if !hover.diagnostics.is_empty() && !hover.blocks.is_empty() {
            sections.push(div().h(px(1.)).bg(theme::hover_border()).into_any_element());
        }
        for block in &hover.blocks {
            sections.push(match block {
                HoverBlock::Text(t) => div().child(t.clone()).into_any_element(),
                HoverBlock::Code(code) => div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(theme::code_block_background())
                    .font_family(theme::FONT_FAMILY)
                    .whitespace_normal()
                    .child(code.clone())
                    .into_any_element(),
                HoverBlock::Rule => div().h(px(1.)).bg(theme::hover_border()).into_any_element(),
            });
        }
        div()
            .id("hover-popup")
            .occlude()
            .max_w(scaled(560.))
            .max_h(scaled(320.))
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .bg(theme::hover_background())
            .border_1()
            .border_color(theme::hover_border())
            .rounded_sm()
            .shadow_md()
            .text_color(theme::hover_foreground())
            .text_size(scaled(13.))
            .font_family(theme::UI_FONT_FAMILY)
            .on_scroll(cx.listener(|_, _: &ScrollEvent, _, cx| cx.stop_propagation()))
            .children(sections)
    }

    /// The char under a window position, if it is over text (not past a line's end
    /// or in the gutter).
    fn text_offset_at(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.layout.as_ref()?;
        if !layout.text_bounds.contains(&position) {
            return None;
        }
        let row = layout.row_at_y(f32::from(position.y))?;
        let x = f32::from(position.x);
        let end_col = row.cols.end;
        if x >= row.x_for(end_col) || x < row.x_for(row.cols.start) {
            return None;
        }
        let col = row.col_for_x(x);
        let line_start = self.rope().line_to_char(row.line);
        Some(line_start + col.min(end_col))
    }
}

fn severity_color(severity: Severity) -> gpui::Rgba {
    match severity {
        Severity::Error => theme::error_foreground(),
        Severity::Warning => theme::warning_foreground(),
        Severity::Information => theme::info_foreground(),
        Severity::Hint => theme::hint_foreground(),
    }
}

/// The squiggle color for a problem.
pub(crate) fn squiggle_color(severity: Severity) -> gpui::Hsla {
    severity_color(severity).into()
}

fn kind_badge(kind: CompletionKind) -> (&'static str, gpui::Rgba) {
    match kind {
        CompletionKind::Function => ("fn", theme::suggest_highlight()),
        CompletionKind::Variable => ("x", theme::info_foreground()),
        CompletionKind::Field => ("·", theme::info_foreground()),
        CompletionKind::Type => ("T", theme::warning_foreground()),
        CompletionKind::Module => ("{}", theme::muted_foreground()),
        CompletionKind::Keyword => ("kw", theme::muted_foreground()),
        CompletionKind::Constant => ("c", theme::warning_foreground()),
        CompletionKind::Snippet => ("…", theme::muted_foreground()),
        CompletionKind::Other => ("•", theme::muted_foreground()),
    }
}

/// Whether the text just before `head` is `s`.
pub(crate) fn ends_with_at(rope: &text::Rope, head: usize, s: &str) -> bool {
    let n = s.chars().count();
    head >= n && rope.slice(head - n..head).chars().eq(s.chars())
}

/// Where the identifier ending at `head` starts (`head` itself when there is none).
pub(crate) fn word_start(rope: &text::Rope, head: usize) -> usize {
    let mut start = head;
    // Bounded: identifiers are short; a 10,000-char "word" is not completed.
    while start > 0 && head - start < 256 && is_word_char(rope.char(start - 1)) {
        start -= 1;
    }
    start
}

/// The value of a snippet's date variable, now.
fn snippet_date(name: &str) -> Option<String> {
    let format = match name {
        "CURRENT_YEAR" => "%Y",
        "CURRENT_YEAR_SHORT" => "%y",
        "CURRENT_MONTH" => "%m",
        "CURRENT_MONTH_NAME" => "%B",
        "CURRENT_MONTH_NAME_SHORT" => "%b",
        "CURRENT_DATE" => "%d",
        "CURRENT_DAY_NAME" => "%A",
        "CURRENT_DAY_NAME_SHORT" => "%a",
        "CURRENT_HOUR" => "%H",
        "CURRENT_MINUTE" => "%M",
        "CURRENT_SECOND" => "%S",
        "CURRENT_SECONDS_UNIX" => "%s",
        _ => return None,
    };
    Some(jiff::Zoned::now().strftime(format).to_string())
}

/// The identifier around `offset` (empty when `offset` is not on one).
fn word_at(rope: &text::Rope, offset: usize) -> Range<usize> {
    let len = rope.len_chars();
    if offset >= len || !is_word_char(rope.char(offset)) {
        return offset..offset;
    }
    let start = word_start(rope, offset);
    let mut end = offset;
    while end < len && end - offset < 256 && is_word_char(rope.char(end)) {
        end += 1;
    }
    start..end
}

fn ranges_touch(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start < b.end && b.start < a.end || a.start == b.start
}
