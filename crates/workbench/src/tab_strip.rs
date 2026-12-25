//! Keeps the shown tab of a row of tabs in view when there are more than fit.

use std::cell::Cell;

use gpui::ScrollHandle;

/// How a row of tabs is scrolled. The row's element has to use `scroll` and hold the
/// tabs as its first children.
#[derive(Default)]
pub struct TabStrip {
    pub scroll: ScrollHandle,
    /// The tab last brought into view: its id and position.
    shown: Cell<Option<(u64, usize)>>,
}

impl TabStrip {
    /// Call when drawing. Scrolls to the shown tab only when it is another one or has
    /// moved, so the row can still be scrolled away from it.
    pub fn follow(&self, id: u64, index: usize) {
        if self.shown.replace(Some((id, index))) != Some((id, index)) {
            self.scroll.scroll_to_item(index);
        }
    }
}
