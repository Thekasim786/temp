//! The text buffer, independent of any UI: the editor, language servers and AI agents
//! all edit through this crate.

mod document;
mod graphemes;
pub mod indent;
pub mod line_diff;
pub mod ops;
pub mod pairs;
mod paths;
mod search;
pub mod selection;
pub mod snippet;
pub mod tags;

pub use document::*;
pub use encoding_rs::Encoding;
pub use graphemes::{is_grapheme_boundary, next_grapheme, prev_grapheme, snap_to_grapheme};
pub use indent::{FileStyle, Indent};
pub use paths::normalize_path;
pub use ropey::{Rope, RopeSlice};
pub use search::{FindOptions, MAX_MATCHES, find_all, find_all_in, find_next};
pub use selection::{MAX_SELECTIONS, Selection, Selections};
