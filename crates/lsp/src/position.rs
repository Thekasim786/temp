//! Rope offsets (chars) to and from LSP positions (line plus a column counted in the
//! encoding agreed with the server).
//!
//! Positions from a server are untrusted: a line past the end, a column past the end
//! of its line, or a column inside a multi-unit character are clamped to the nearest
//! valid offset instead of panicking or landing inside a character.
//!
//! Lines are split at "\n" only, as everywhere in the editor ("\r\n" is normalized on
//! load). A lone "\r" in a file is text to us but a line break to the protocol, so
//! positions after one in the same file are off; such files are rare.

use std::ops::Range;

use lsp_types::Position;
use text::Rope;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// The protocol's default.
    #[default]
    Utf16,
    Utf32,
}

impl Encoding {
    /// The encoding a server chose in `capabilities.positionEncoding`.
    pub fn from_capability(kind: Option<&lsp_types::PositionEncodingKind>) -> Self {
        match kind.map(|k| k.as_str()) {
            Some("utf-8") => Self::Utf8,
            Some("utf-32") => Self::Utf32,
            _ => Self::Utf16,
        }
    }
}

/// The position of char offset `offset` (clamped to the end of the text).
pub fn to_lsp(rope: &Rope, offset: usize, encoding: Encoding) -> Position {
    let offset = offset.min(rope.len_chars());
    let line = rope.char_to_line(offset);
    let start = rope.line_to_char(line);
    let column = match encoding {
        Encoding::Utf32 => offset - start,
        Encoding::Utf16 => rope.char_to_utf16_cu(offset) - rope.char_to_utf16_cu(start),
        Encoding::Utf8 => rope.char_to_byte(offset) - rope.char_to_byte(start),
    };
    Position::new(saturate(line), saturate(column))
}

/// The char offset of `position`, clamped to the text and to the end of its line.
pub fn from_lsp(rope: &Rope, position: Position, encoding: Encoding) -> usize {
    let line = position.line as usize;
    if line >= rope.len_lines() {
        return rope.len_chars();
    }
    let start = rope.line_to_char(line);
    let end = line_content_end(rope, line);
    let column = position.character as usize;
    match encoding {
        Encoding::Utf32 => (start + column).min(end),
        Encoding::Utf16 => {
            let base = rope.char_to_utf16_cu(start);
            let limit = rope.char_to_utf16_cu(end);
            // A column inside a surrogate pair maps to the character holding it.
            rope.utf16_cu_to_char((base + column).min(limit))
        }
        Encoding::Utf8 => {
            let base = rope.char_to_byte(start);
            let limit = rope.char_to_byte(end);
            rope.byte_to_char((base + column).min(limit))
        }
    }
}

pub fn range_to_lsp(rope: &Rope, range: Range<usize>, encoding: Encoding) -> lsp_types::Range {
    lsp_types::Range::new(
        to_lsp(rope, range.start, encoding),
        to_lsp(rope, range.end, encoding),
    )
}

/// The char range of `range`; a reversed range from a server is put in order.
pub fn range_from_lsp(rope: &Rope, range: lsp_types::Range, encoding: Encoding) -> Range<usize> {
    let a = from_lsp(rope, range.start, encoding);
    let b = from_lsp(rope, range.end, encoding);
    a.min(b)..a.max(b)
}

/// The offset just before line `line`'s "\n" (or the end of the text).
fn line_content_end(rope: &Rope, line: usize) -> usize {
    let next = rope.line_to_char(line + 1);
    if next > 0 && line + 1 < rope.len_lines() {
        next - 1
    } else {
        next
    }
}

fn saturate(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &str = "fn a() {}\nlet 😀 = \"é\";\n\nend";

    #[test]
    fn round_trips_in_every_encoding() {
        let rope = Rope::from_str(TEXT);
        for encoding in [Encoding::Utf8, Encoding::Utf16, Encoding::Utf32] {
            for offset in 0..=rope.len_chars() {
                let pos = to_lsp(&rope, offset, encoding);
                assert_eq!(
                    from_lsp(&rope, pos, encoding),
                    offset,
                    "{encoding:?} {offset}"
                );
            }
        }
    }

    #[test]
    fn columns_are_counted_in_the_agreed_units() {
        let rope = Rope::from_str(TEXT);
        // The char after the emoji on line 1 ("let 😀 " -> the space).
        let offset = rope.line_to_char(1) + 5;
        assert_eq!(to_lsp(&rope, offset, Encoding::Utf32), Position::new(1, 5));
        assert_eq!(to_lsp(&rope, offset, Encoding::Utf16), Position::new(1, 6));
        assert_eq!(to_lsp(&rope, offset, Encoding::Utf8), Position::new(1, 8));
    }

    #[test]
    fn bad_positions_are_clamped_not_trusted() {
        let rope = Rope::from_str(TEXT);
        let line1 = rope.line_to_char(1);
        let line1_end = rope.line_to_char(2) - 1;
        // Column past the end of the line stops before its "\n".
        assert_eq!(
            from_lsp(&rope, Position::new(1, 999), Encoding::Utf16),
            line1_end
        );
        // A line past the end is the end of the text.
        assert_eq!(
            from_lsp(&rope, Position::new(99, 0), Encoding::Utf8),
            rope.len_chars()
        );
        // Inside the surrogate pair / the UTF-8 bytes of the emoji: the emoji's start.
        assert_eq!(
            from_lsp(&rope, Position::new(1, 5), Encoding::Utf16),
            line1 + 4
        );
        assert_eq!(
            from_lsp(&rope, Position::new(1, 6), Encoding::Utf8),
            line1 + 4
        );
        // The last line has no "\n".
        assert_eq!(
            from_lsp(&rope, Position::new(3, 99), Encoding::Utf32),
            rope.len_chars()
        );
        // Reversed ranges are put in order.
        let r = lsp_types::Range::new(Position::new(1, 0), Position::new(0, 0));
        assert_eq!(range_from_lsp(&rope, r, Encoding::Utf16), 0..line1);
        // Empty text.
        let empty = Rope::new();
        assert_eq!(from_lsp(&empty, Position::new(0, 5), Encoding::Utf16), 0);
        assert_eq!(to_lsp(&empty, 3, Encoding::Utf16), Position::new(0, 0));
    }
}
