//! What every editor draws beside the text itself, as settings.json says.

use std::sync::{Arc, PoisonError, RwLock};

/// Vertical lines drawn at most.
pub const MAX_RULERS: usize = 16;

/// Which blanks are marked: VS Code's `editor.renderWhitespace`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Whitespace {
    None,
    /// All but single spaces between words.
    Boundary,
    /// Those in selected text.
    #[default]
    Selection,
    /// Those at the ends of lines.
    Trailing,
    All,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewOptions {
    /// Lines at each level of indentation.
    pub guides: bool,
    /// The one around the cursor stands out.
    pub active_guide: bool,
    pub whitespace: Whitespace,
    /// Columns with a line, such as the longest a line should be.
    pub rulers: Vec<usize>,
    /// How many headers of what is scrolled into stay at the top; 0 for none.
    pub sticky_lines: usize,
    /// The text as small bars at the right edge.
    pub minimap: bool,
}

impl ViewOptions {
    const DEFAULT: Self = Self {
        guides: true,
        active_guide: true,
        whitespace: Whitespace::Selection,
        rulers: Vec::new(),
        sticky_lines: 5,
        minimap: false,
    };
}

impl Default for ViewOptions {
    fn default() -> Self {
        Self::DEFAULT
    }
}

static OPTIONS: RwLock<Option<Arc<ViewOptions>>> = RwLock::new(None);

/// Used by every editor from the next time it is drawn.
pub fn set_view_options(options: ViewOptions) {
    *OPTIONS.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::new(options));
}

pub fn view_options() -> Arc<ViewOptions> {
    let options = OPTIONS.read().unwrap_or_else(PoisonError::into_inner);
    options.clone().unwrap_or_default()
}
