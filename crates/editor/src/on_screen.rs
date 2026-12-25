//! Things a language server knows about the lines on screen: inlay hints, colors by
//! meaning and code lenses.
//!
//! Each view asks for the lines it shows plus a margin, once scrolling or typing
//! pauses. Edits move what is shown along until a fresh answer arrives, so typing never
//! makes it jump. An answer for older text is dropped.

use std::ops::Range;
use std::time::Duration;

use gpui::{App, Context, Entity, Task};
use text::ops::Edit;

use crate::buffer::Buffer;
use crate::editor::Editor;

/// How long scrolling or typing pauses before the server is asked.
const DELAY: Duration = Duration::from_millis(200);
/// Lines asked for beyond the visible ones, on each side (at least).
const MARGIN_LINES: usize = 50;

/// What a server says of some lines of a buffer at `version`.
#[derive(Clone, Debug, PartialEq)]
pub struct Found<T> {
    pub version: u64,
    /// Sorted by where they are.
    pub items: Vec<T>,
    /// It is all there is in the file, not only in the lines asked for.
    pub whole_file: bool,
}

pub(crate) type Asked<T> = Option<Task<Option<Found<T>>>>;

/// One kind of thing.
pub(crate) trait Item: Sized + 'static {
    fn state(editor: &mut Editor) -> &mut OnScreen<Self>;
    /// Asks for those of `lines`. `None` when nothing has them, or they are turned off.
    fn ask(buffer: &Entity<Buffer>, lines: Range<usize>, cx: &mut App) -> Asked<Self>;
    /// Moves it through an edit of `range` to `new` chars; `false` when it is gone.
    fn moved(&mut self, range: &Range<usize>, new: usize) -> bool;
}

pub(crate) struct OnScreen<T> {
    /// Sorted, in the view's current text.
    pub(crate) items: Vec<T>,
    /// The lines `items` were fetched for; `None` when they need fetching.
    covered: Option<Range<usize>>,
    /// The lines on screen at the last paint.
    visible: Range<usize>,
    task: Option<Task<()>>,
    /// Nothing can provide them for this view until told otherwise.
    unavailable: bool,
}

impl<T> Default for OnScreen<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            covered: None,
            visible: 0..0,
            task: None,
            unavailable: false,
        }
    }
}

impl<T: Item> OnScreen<T> {
    pub(crate) fn after_edit(&mut self, edits: &[Edit]) {
        self.covered = None;
        self.task = None;
        if !self.items.is_empty() {
            move_through(&mut self.items, edits);
        }
    }

    /// The server or the settings changed: ask again.
    pub(crate) fn outdated(&mut self) {
        self.covered = None;
        self.task = None;
        self.unavailable = false;
    }
}

/// Moves `items` through `edits`, applied one after another.
fn move_through<T: Item>(items: &mut Vec<T>, edits: &[Edit]) {
    for edit in edits {
        let new = edit.text.chars().count();
        items.retain_mut(|item| item.moved(&edit.range, new));
    }
}

impl Editor {
    /// The view drew `visible` lines: asks for what is not covered.
    pub(crate) fn lines_shown(&mut self, visible: Range<usize>, cx: &mut Context<Self>) {
        if self.single_line || self.text_box {
            return;
        }
        self.need::<crate::InlayHint>(&visible, cx);
        self.need::<crate::SemanticToken>(&visible, cx);
        self.need::<crate::CodeLens>(&visible, cx);
    }

    fn need<T: Item>(&mut self, visible: &Range<usize>, cx: &mut Context<Self>) {
        let state = T::state(self);
        state.visible = visible.clone();
        let covered = (state.covered.as_ref())
            .is_some_and(|c| c.start <= visible.start && visible.end <= c.end);
        if covered || state.unavailable || state.task.is_some() {
            return;
        }
        let buffer = self.buffer().clone();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DELAY).await;
            let Ok((task, range)) = this.update(cx, |editor, cx| {
                let lines = editor.rope().len_lines();
                let visible = T::state(editor).visible.clone();
                let margin = MARGIN_LINES.max(visible.len());
                let range = visible.start.saturating_sub(margin)..(visible.end + margin).min(lines);
                (T::ask(&buffer, range.clone(), cx), range)
            }) else {
                return;
            };
            let Some(task) = task else {
                // Nothing provides them: show none, and stop asking.
                this.update(cx, |editor, cx| {
                    let state = T::state(editor);
                    state.task = None;
                    state.unavailable = true;
                    if !state.items.is_empty() {
                        state.items.clear();
                        cx.notify();
                    }
                })
                .ok();
                return;
            };
            let found = task.await;
            this.update(cx, |editor, cx| {
                let version = editor.version();
                let state = T::state(editor);
                state.task = None;
                match found {
                    Some(found) if found.version == version => {
                        state.items = found.items;
                        state.covered = Some(match found.whole_file {
                            true => 0..usize::MAX,
                            false => range,
                        });
                    }
                    // For older text: ask again on the next paint.
                    Some(_) => {}
                    // The server failed or has none: keep what is shown; scrolling or
                    // typing asks again.
                    None => state.covered = Some(range),
                }
                cx.notify();
            })
            .ok();
        });
        T::state(self).task = Some(task);
    }
}

#[cfg(test)]
pub(crate) fn moved_through<T: Item>(mut items: Vec<T>, edits: &[(Range<usize>, &str)]) -> Vec<T> {
    let edits: Vec<Edit> = (edits.iter())
        .map(|(range, text)| Edit {
            range: range.clone(),
            text: (*text).into(),
        })
        .collect();
    move_through(&mut items, &edits);
    items
}
