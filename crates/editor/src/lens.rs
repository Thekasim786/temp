//! Code lenses: what a language server offers for a piece of code, such as "Run test" or
//! "3 references".
//!
//! They are written after the line, not above it as in VS Code: text above a line pushes
//! the code down when it arrives, a moment after the file opened.

use std::ops::Range;
use std::sync::Arc;

use gpui::{App, Entity, SharedString};

use crate::buffer::Buffer;
use crate::editor::Editor;
use crate::intel::language_provider;
use crate::on_screen::{Asked, Item, OnScreen};

#[derive(Clone, Debug, PartialEq)]
pub struct CodeLens {
    /// Where the code starts, in chars. It is written after that line.
    pub offset: usize,
    pub title: SharedString,
    /// `None` when there is nothing to do.
    pub action: Option<Arc<LensAction>>,
}

/// What a click does, as the provider described it.
#[derive(Debug, PartialEq, Eq)]
pub struct LensAction {
    pub server: u64,
    /// JSON.
    pub command: String,
}

impl Item for CodeLens {
    fn state(editor: &mut Editor) -> &mut OnScreen<Self> {
        &mut editor.intel.lenses
    }

    fn ask(buffer: &Entity<Buffer>, lines: Range<usize>, cx: &mut App) -> Asked<Self> {
        language_provider(cx)?.code_lenses(buffer, lines, cx)
    }

    fn moved(&mut self, range: &Range<usize>, new: usize) -> bool {
        if self.offset >= range.end {
            self.offset = self.offset - range.len() + new;
            return true;
        }
        self.offset < range.start
    }
}

impl Editor {
    /// The lenses of the line of chars `start..=end`.
    pub(crate) fn lenses_in(&self, start: usize, end: usize) -> &[CodeLens] {
        let lenses = &self.intel.lenses.items;
        let from = lenses.partition_point(|l| l.offset < start);
        let to = from + lenses[from..].partition_point(|l| l.offset <= end);
        &lenses[from..to]
    }
}
