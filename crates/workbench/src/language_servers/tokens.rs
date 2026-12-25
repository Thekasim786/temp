//! Colors by meaning (semantic tokens): the answer of a server as names and kinds.
//!
//! A server is asked for the lines on screen if it can do that. One that only knows whole
//! files is asked for the file, unless that is large.

use std::ops::Range;

use editor::{Buffer, Found, SemanticKind, SemanticToken};
use gpui::{App, AppContext, Entity, Task};
use lsp::position::{Encoding, range_to_lsp};
use lsp::server::SemanticLegend;
use serde::Deserialize;
use serde_json::json;
use text::Rope;

use super::{LanguageServers, line_chars};

/// Names kept from one answer.
const MAX_TOKENS: usize = 200_000;
/// Files over this many bytes are not asked for as a whole.
const MAX_WHOLE_FILE: usize = 1024 * 1024;

#[derive(Deserialize)]
struct Answer {
    #[serde(default)]
    data: Vec<u32>,
}

impl LanguageServers {
    /// The names in `lines` of `buffer` and what they are; `None` when no running server
    /// tells.
    pub fn semantic_tokens(
        &mut self,
        buffer: &Entity<Buffer>,
        lines: Range<usize>,
        cx: &App,
    ) -> Option<Task<Option<Found<SemanticToken>>>> {
        let small = buffer.read(cx).doc().rope.len_bytes() <= MAX_WHOLE_FILE;
        let ctx = self.symbol_context(buffer, cx, |features| {
            (features.semantic_tokens.as_ref()).is_some_and(|t| t.range || (t.full && small))
        })?;
        let (rope, version) = (ctx.rope, ctx.buffer_version);
        let features = ctx.features;
        let part = features.semantic_tokens.as_ref()?.range;
        let mut params = json!({ "textDocument": { "uri": ctx.uri } });
        let method = if part {
            let range = range_to_lsp(&rope, line_chars(&rope, lines), features.encoding);
            params["range"] = json!(range);
            "textDocument/semanticTokens/range"
        } else {
            "textDocument/semanticTokens/full"
        };
        let request = (ctx.client).request_raw::<Option<Answer>>(method, params);
        Some(cx.background_spawn(async move {
            let data = request.await.ok()?.map(|a| a.data).unwrap_or_default();
            let legend = features.semantic_tokens.as_ref()?;
            Some(Found {
                version,
                items: read(&data, legend, &rope, features.encoding),
                whole_file: !part,
            })
        }))
    }
}

/// Five numbers for each name: lines and columns after the one before, length, type and
/// modifiers. What does not fit the text is left out.
fn read(
    data: &[u32],
    legend: &SemanticLegend,
    rope: &Rope,
    encoding: Encoding,
) -> Vec<SemanticToken> {
    let bit = |name: &str| (legend.modifiers.iter().position(|m| m == name)).map_or(0, |i| 1 << i);
    let (readonly, library) = (bit("readonly"), bit("defaultLibrary"));
    let kinds = |readonly, library| -> Vec<Option<SemanticKind>> {
        (legend.types.iter())
            .map(|t| SemanticKind::new(t, readonly, library))
            .collect()
    };
    let kinds = [
        kinds(false, false),
        kinds(true, false),
        kinds(false, true),
        kinds(true, true),
    ];
    let mut tokens: Vec<SemanticToken> = Vec::new();
    let (mut line, mut column) = (0usize, 0usize);
    // The line being read, and how far into it: names come in order.
    let mut at = Walk::default();
    for token in data.as_chunks::<5>().0.iter().take(MAX_TOKENS) {
        let [lines, columns, length, kind, modifiers] = *token;
        if lines > 0 {
            line = line.saturating_add(lines as usize);
            column = 0;
        }
        column = column.saturating_add(columns as usize);
        if line >= rope.len_lines() {
            break;
        }
        let which =
            usize::from(modifiers & readonly != 0) + 2 * usize::from(modifiers & library != 0);
        let Some(kind) = kinds[which].get(kind as usize).copied().flatten() else {
            continue;
        };
        let start = at.char_at(rope, encoding, line, column);
        let end = at.char_at(rope, encoding, line, column.saturating_add(length as usize));
        let after = tokens.last().is_none_or(|last| last.range.end <= start);
        if start < end && after {
            tokens.push(SemanticToken {
                range: start..end,
                kind,
            });
        }
    }
    tokens
}

/// Turns columns of a server into chars, going on from the column before: a long line full
/// of names is read once, not once for each.
#[derive(Default)]
struct Walk {
    line: Option<usize>,
    /// The column and the char reached.
    column: usize,
    char: usize,
}

impl Walk {
    fn char_at(&mut self, rope: &Rope, encoding: Encoding, line: usize, column: usize) -> usize {
        if self.line != Some(line) || column < self.column {
            *self = Self {
                line: Some(line),
                column: 0,
                char: rope.line_to_char(line),
            };
        }
        for ch in rope.chars_at(self.char) {
            if self.column >= column || matches!(ch, '\n' | '\r') {
                break;
            }
            self.column += match encoding {
                Encoding::Utf8 => ch.len_utf8(),
                Encoding::Utf16 => ch.len_utf16(),
                Encoding::Utf32 => 1,
            };
            self.char += 1;
        }
        self.char
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legend() -> SemanticLegend {
        let names = |list: &[&str]| list.iter().map(|s| s.to_string()).collect();
        SemanticLegend {
            types: names(&["keyword", "parameter", "variable"]),
            modifiers: names(&["declaration", "readonly"]),
            range: true,
            full: true,
        }
    }

    fn texts(text: &str, data: &[u32], encoding: Encoding) -> Vec<String> {
        let rope = Rope::from_str(text);
        (read(data, &legend(), &rope, encoding).into_iter())
            .map(|t| rope.slice(t.range).to_string())
            .collect()
    }

    #[test]
    fn names_are_read_relative_to_the_one_before() {
        let data = [
            0, 0, 2, 0, 0, // "fn", a keyword: left to the syntax tree
            0, 3, 1, 1, 0, // "a"
            1, 2, 3, 2, 2, // "xyz", readonly
        ];
        assert_eq!(texts("fn a\n  xyz\n", &data, Encoding::Utf16), ["a", "xyz"]);
        let rope = Rope::from_str("fn a\n  xyz\n");
        let read = read(&data, &legend(), &rope, Encoding::Utf16);
        assert_eq!(
            Some(read[1].kind),
            SemanticKind::new("variable", true, false)
        );
    }

    #[test]
    fn columns_are_counted_as_the_server_does() {
        // The face is two units in UTF-16 and four bytes in UTF-8.
        let text = "\u{1f600} ab \u{e9}c";
        assert_eq!(
            texts(text, &[0, 3, 2, 1, 0, 0, 3, 2, 1, 0], Encoding::Utf16),
            ["ab", "\u{e9}c"]
        );
        assert_eq!(
            texts(text, &[0, 5, 2, 1, 0, 0, 3, 3, 1, 0], Encoding::Utf8),
            ["ab", "\u{e9}c"]
        );
    }

    #[test]
    fn nonsense_is_left_out() {
        let max = u32::MAX;
        for data in [
            &[max, max, max, max, max][..],
            &[0, 0, max, 9, 0],
            &[0, max, 1, 1, 0, 0, max, 1, 1, 0],
            &[5, 0, 1, 1, 0],
            &[0, 0, 0, 1, 0],
            &[1, 2, 3],
        ] {
            assert!(
                texts("ab\ncd", data, Encoding::Utf16).is_empty(),
                "{data:?}"
            );
        }
        // Longer than its line: cut at the end. Overlapping the one before: left out.
        let data = [0, 0, 99, 1, 0, 0, 1, 1, 1, 0];
        assert_eq!(texts("ab\ncd", &data, Encoding::Utf16), ["ab"]);
    }
}
