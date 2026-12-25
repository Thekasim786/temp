//! Inlay hints: labels a language server shows inside the code (types, parameter
//! names) that are not part of the text.

use std::ops::Range;

use gpui::{App, Entity};

use crate::buffer::Buffer;
use crate::editor::Editor;
use crate::intel::{InlayHint, language_provider};
use crate::on_screen::{Asked, Item, OnScreen};

impl Item for InlayHint {
    fn state(editor: &mut Editor) -> &mut OnScreen<Self> {
        &mut editor.intel.inlays
    }

    fn ask(buffer: &Entity<Buffer>, lines: Range<usize>, cx: &mut App) -> Asked<Self> {
        language_provider(cx)?.inlay_hints(buffer, lines, cx)
    }

    /// Text typed at a hint's spot goes before it, so a type hint stays after the name
    /// being typed.
    fn moved(&mut self, range: &Range<usize>, new: usize) -> bool {
        if self.offset >= range.end {
            self.offset = self.offset - range.len() + new;
            return true;
        }
        self.offset < range.start
    }
}

impl Editor {
    /// The hints shown on the char range `start..=end` (a line, its end included).
    pub(crate) fn inlays_in(&self, start: usize, end: usize) -> &[InlayHint] {
        let hints = &self.intel.inlays.items;
        let from = hints.partition_point(|h| h.offset < start);
        let to = from + hints[from..].partition_point(|h| h.offset <= end);
        &hints[from..to]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::on_screen::moved_through;

    fn hints(offsets: &[usize]) -> Vec<InlayHint> {
        (offsets.iter())
            .map(|&offset| InlayHint {
                offset,
                label: ": i32".into(),
                padding_left: false,
                padding_right: false,
            })
            .collect()
    }

    #[test]
    fn hints_move_with_edits_and_go_with_deleted_text() {
        // Typing at a hint's spot pushes it right; text before shifts it.
        let typed = moved_through(hints(&[5, 10, 20]), &[(5..5, "ab")]);
        assert_eq!(typed, hints(&[7, 12, 22]));
        // Deleting the text around a hint removes it.
        let cut = moved_through(typed, &[(10..14, "")]);
        assert_eq!(cut, hints(&[7, 18]));
        assert_eq!(moved_through(cut, &[(0..7, "x")]), hints(&[1, 12]));
    }
}
