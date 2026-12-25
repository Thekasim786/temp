//! Highlights the other places the symbol at the cursor appears in the file, once the
//! cursor rests, as VS Code does (`editor.occurrencesHighlight`).
//!
//! One request at a time: a newer cursor position replaces the pending one. An answer
//! is shown only if the text has not changed since it was asked for and the cursor is
//! still on the symbol, so highlights never land on the wrong text.

use std::ops::Range;
use std::time::Duration;

use gpui::{Context, Task};

use crate::editor::Editor;
use crate::intel::{SymbolHighlights, language_provider};

/// How long the cursor rests before the symbol under it is looked up.
const DELAY: Duration = Duration::from_millis(250);

#[derive(Default)]
pub(crate) struct SymbolHighlightState {
    /// Shown highlights (for the editor's current text).
    pub(crate) shown: SymbolHighlights,
    task: Option<Task<()>>,
}

impl Editor {
    /// The highlights to draw: sorted char ranges, `true` for a write.
    pub(crate) fn symbol_highlights(&self) -> &[(Range<usize>, bool)] {
        &self.intel.symbols.shown.ranges
    }

    /// The cursor moved: keep the highlights while it stays on one of them, else look
    /// up the symbol where it rests.
    pub(crate) fn symbol_highlights_after_move(&mut self, cx: &mut Context<Self>) {
        if self.single_line {
            return;
        }
        let single = self.sels.all().len() == 1;
        let head = self.sels.primary().head;
        let on_one = single
            && self
                .intel
                .symbols
                .shown
                .ranges
                .iter()
                .any(|(r, _)| r.start <= head && head <= r.end);
        if on_one {
            return;
        }
        self.clear_symbol_highlights(cx);
        if single {
            self.request_symbol_highlights(cx);
        }
    }

    /// The text changed: the highlights are for older text, so they go; the symbol
    /// is looked up again once typing pauses.
    pub(crate) fn symbol_highlights_after_edit(&mut self, cx: &mut Context<Self>) {
        if self.single_line {
            return;
        }
        self.clear_symbol_highlights(cx);
        if self.sels.all().len() == 1 {
            self.request_symbol_highlights(cx);
        }
    }

    fn clear_symbol_highlights(&mut self, cx: &mut Context<Self>) {
        let state = &mut self.intel.symbols;
        state.task = None;
        if !state.shown.ranges.is_empty() {
            state.shown = SymbolHighlights::default();
            cx.notify();
        }
    }

    fn request_symbol_highlights(&mut self, cx: &mut Context<Self>) {
        if language_provider(cx).is_none() {
            return;
        }
        let buffer = self.buffer().clone();
        self.intel.symbols.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DELAY).await;
            let Ok(Some(task)) = this.update(cx, |editor, cx| {
                let head = editor.sels.primary().head;
                language_provider(cx)?.document_highlights(&buffer, head, cx)
            }) else {
                return;
            };
            let Some(found) = task.await else {
                return;
            };
            this.update(cx, |editor, cx| {
                let head = editor.sels.primary().head;
                let fits = found.version == editor.version()
                    && editor.sels.all().len() == 1
                    && found
                        .ranges
                        .iter()
                        .any(|(r, _)| r.start <= head && head <= r.end);
                // Highlighting only the symbol under the cursor adds nothing.
                if fits && found.ranges.len() > 1 {
                    editor.intel.symbols.shown = found;
                    cx.notify();
                }
            })
            .ok();
        }));
    }
}
