//! The code editor view.

mod breakpoints;
mod buffer;
mod decorations;
mod diff;
mod display_map;
mod editor;
mod element;
mod guides;
mod inlay;
mod intel;
mod intel_view;
mod lens;
mod minimap;
mod on_screen;
mod peek;
mod semantic;
mod signature_view;
mod snippet_session;
mod sticky;
mod symbol_highlight;
mod view_options;

pub use crate::breakpoints::{
    Breakpoint, ExecutionLine, MAX_BREAKPOINT_TEXT, MAX_BREAKPOINTS_PER_FILE,
    normalize as normalize_breakpoints,
};
pub use crate::buffer::{Buffer, BufferEvent};
pub use crate::decorations::{Decoration, Look, map_decorations};
pub use crate::diff::{
    ChangeActions, DiffDecor, LineNotes, Older, RemovedLines, RemovedRow, StageRequest,
    removed_rows,
};
pub use crate::display_map::{MAX_WRAP_COLUMN, WordWrap, set_word_wrap, word_wrap, wrapped_rows};
pub use crate::editor::*;
pub use crate::intel::{
    CompletionItem, CompletionKind, Completions, Diagnostic, Formatted, Hover, HoverBlock,
    InlayHint, LanguageProvider, MAX_COMPLETIONS, MAX_DIAGNOSTICS, MAX_HOVER_CHARS, SaveStep,
    Severity, Signature, SignatureHelp, SignatureTriggers, SymbolHighlights, Typed,
    map_diagnostics, markdown_blocks, problems_after_lines, set_language_provider,
    set_problems_after_lines,
};
pub use crate::lens::{CodeLens, LensAction};
pub use crate::on_screen::Found;
pub use crate::peek::PEEK_ROWS;
pub use crate::semantic::{SemanticKind, SemanticToken};
pub use crate::view_options::{
    MAX_RULERS, ViewOptions, Whitespace, set_view_options, view_options,
};
/// The languages Change Language Mode offers.
pub use syntax::all_languages;
