//! Colors by meaning: a language server tells a parameter from a local variable, or a
//! constant from a type, where the syntax alone can't.
//!
//! They are drawn over the colors of the syntax tree, which are there at once and also
//! without a server. What the tree knows as well (comments, strings, keywords) is left to
//! it: then nothing changes color a moment after a file opens without a reason.

use std::ops::Range;

use gpui::{App, Entity, Hsla};
use ui::theme;

use crate::buffer::Buffer;
use crate::editor::Editor;
use crate::intel::language_provider;
use crate::on_screen::{Asked, Item, OnScreen};

/// The names themes have colors for, by [`SemanticKind`].
const CAPTURES: [&str; 13] = [
    "module",
    "type",
    "type.builtin",
    "type.parameter",
    "variable",
    "variable.parameter",
    "variable.builtin",
    "constant",
    "property",
    "function",
    "function.builtin",
    "function.macro",
    "attribute",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SemanticKind(u8);

impl SemanticKind {
    /// The kind for a token type of the Language Server Protocol. `None` for those that
    /// are not colored.
    pub fn new(token_type: &str, readonly: bool, library: bool) -> Option<Self> {
        let capture = match token_type {
            "namespace" => "module",
            "type" | "class" | "enum" | "interface" | "struct" | "builtinType" | "typeAlias"
            | "union" | "trait"
                if library =>
            {
                "type.builtin"
            }
            "type" | "class" | "enum" | "interface" | "struct" | "builtinType" | "typeAlias"
            | "union" | "trait" => "type",
            "typeParameter" => "type.parameter",
            "parameter" | "selfParameter" if token_type == "selfParameter" => "variable.builtin",
            "parameter" => "variable.parameter",
            "enumMember" | "const" => "constant",
            "variable" | "static" if readonly => "constant",
            "variable" | "static" => "variable",
            "property" => "property",
            "function" | "method" if library => "function.builtin",
            "function" | "method" | "event" => "function",
            "macro" | "derive" => "function.macro",
            "decorator" | "attribute" => "attribute",
            _ => return None,
        };
        let index = CAPTURES.iter().position(|c| *c == capture)?;
        Some(Self(index as u8))
    }
}

/// A name in the text and what it is, in chars.
#[derive(Clone, Debug, PartialEq)]
pub struct SemanticToken {
    pub range: Range<usize>,
    pub kind: SemanticKind,
}

impl Item for SemanticToken {
    fn state(editor: &mut Editor) -> &mut OnScreen<Self> {
        &mut editor.intel.tokens
    }

    fn ask(buffer: &Entity<Buffer>, lines: Range<usize>, cx: &mut App) -> Asked<Self> {
        language_provider(cx)?.semantic_tokens(buffer, lines, cx)
    }

    /// A name that is typed in stays one name; one that is partly deleted is gone.
    fn moved(&mut self, range: &Range<usize>, new: usize) -> bool {
        let (start, end) = (self.range.start, self.range.end);
        if range.start >= end {
            return true;
        }
        let shift = |at: usize| at - range.len() + new;
        if range.end <= start {
            self.range = shift(start)..shift(end);
            return true;
        }
        if range.start >= start && range.end <= end {
            self.range = start..shift(end);
            return self.range.start < self.range.end;
        }
        false
    }
}

/// The theme's color for each kind, looked up once per frame.
pub(crate) struct Colors([Option<Hsla>; CAPTURES.len()]);

impl Colors {
    pub(crate) fn of_theme() -> Self {
        Self(CAPTURES.map(theme::color_for_capture))
    }
}

/// Colors the names in `colors`, which is for the chars from `from` on.
pub(crate) fn recolor(colors: &mut [Hsla], from: usize, tokens: &[SemanticToken], theme: &Colors) {
    let to = from + colors.len();
    let first = tokens.partition_point(|t| t.range.end <= from);
    for token in tokens[first..].iter().take_while(|t| t.range.start < to) {
        if let Some(color) = theme.0[usize::from(token.kind.0)] {
            let start = token.range.start.max(from) - from;
            let end = token.range.end.min(to) - from;
            colors[start..end].fill(color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::on_screen::moved_through;

    fn token(range: Range<usize>) -> SemanticToken {
        SemanticToken {
            range,
            kind: SemanticKind::new("parameter", false, false).unwrap(),
        }
    }

    #[test]
    fn every_kind_has_a_name() {
        let name = |t, readonly, library| {
            SemanticKind::new(t, readonly, library).map(|k| CAPTURES[usize::from(k.0)])
        };
        assert_eq!(name("variable", true, false), Some("constant"));
        assert_eq!(name("variable", false, true), Some("variable"));
        assert_eq!(name("method", false, true), Some("function.builtin"));
        assert_eq!(name("struct", false, true), Some("type.builtin"));
        assert_eq!(
            name("selfParameter", false, false),
            Some("variable.builtin")
        );
        assert_eq!(name("parameter", true, false), Some("variable.parameter"));
        for left_to_the_tree in ["keyword", "comment", "string", "operator", "made up", ""] {
            assert_eq!(name(left_to_the_tree, false, false), None);
        }
    }

    #[test]
    fn names_move_grow_and_go_with_edits() {
        let after = |edit: (Range<usize>, &str)| {
            let moved = moved_through(vec![token(5..10)], &[edit]);
            moved.first().map(|t| t.range.clone())
        };
        assert_eq!(after((0..1, "abc")), Some(7..12));
        assert_eq!(after((10..12, "x")), Some(5..10));
        assert_eq!(after((7..8, "xyz")), Some(5..12));
        assert_eq!(after((3..6, "")), None);
        assert_eq!(after((8..12, "")), None);
        assert_eq!(after((5..10, "")), None);
        assert_eq!(after((5..5, "ab")), Some(7..12));
    }

    #[test]
    fn colors_are_cut_to_the_piece_drawn() {
        let (plain, red) = (gpui::black(), gpui::red());
        let mut colors = vec![plain; 4];
        let theme = Colors([Some(red); CAPTURES.len()]);
        let tokens = [token(0..3), token(8..12), token(13..14), token(20..30)];
        recolor(&mut colors, 10, &tokens, &theme);
        assert_eq!(colors, [red, red, plain, red]);
    }
}
