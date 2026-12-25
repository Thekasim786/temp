//! Inlay hints: the labels servers show inside the code (types, parameter names).
//!
//! A view asks for the lines it shows; the answer is converted on a background thread
//! into char offsets in the text the request was made for, bounded and cleaned (a
//! label is one short line of text, never markup). Servers ask for a refresh when
//! their hints change (`workspace/inlayHint/refresh`), and the views ask again.

use std::ops::Range;

use editor::{Buffer, Found, InlayHint};
use gpui::{App, AppContext, Context, Entity, Task};
use lsp::lsp_types;
use lsp::position::{Encoding, from_lsp, range_to_lsp};
use serde_json::json;
use text::Rope;

use super::{LanguageServers, line_chars};

/// Hints kept from one answer.
const MAX_HINTS: usize = 5_000;
/// Longest label shown, in chars.
const MAX_LABEL: usize = 80;

impl LanguageServers {
    /// The hints for `lines` of `buffer`; `None` when no running server has them.
    pub fn inlay_hints(
        &mut self,
        buffer: &Entity<Buffer>,
        lines: Range<usize>,
        cx: &App,
    ) -> Option<Task<Option<Found<InlayHint>>>> {
        let ctx = self.symbol_context(buffer, cx, |features| features.inlay_hints)?;
        let rope = ctx.rope;
        let encoding = ctx.features.encoding;
        let request = ctx.client.request_raw::<Option<Vec<lsp_types::InlayHint>>>(
            "textDocument/inlayHint",
            json!({
                "textDocument": { "uri": ctx.uri },
                "range": range_to_lsp(&rope, line_chars(&rope, lines), encoding),
            }),
        );
        let version = ctx.buffer_version;
        Some(cx.background_spawn(async move {
            let list = request.await.ok()?.unwrap_or_default();
            Some(Found {
                version,
                items: convert(list, &rope, encoding),
                whole_file: false,
            })
        }))
    }

    /// Tells the views of every file server `id` serves (or of every file, for
    /// `None`) to ask for their hints, colors and lenses again.
    pub(super) fn hints_outdated(&self, id: Option<u64>, cx: &mut Context<Self>) {
        let buffers: Vec<_> = self
            .docs
            .values()
            .filter(|d| match id {
                Some(id) => self.symbol_server(d) == Some(id) || d.offers.contains_key(&id),
                None => true,
            })
            .filter_map(|d| d.buffer.upgrade())
            .collect();
        for buffer in buffers {
            buffer.update(cx, |b, cx| b.hints_outdated(cx));
        }
    }
}

/// Server hints as the editor shows them: sorted by offset, labels on one line.
fn convert(list: Vec<lsp_types::InlayHint>, rope: &Rope, encoding: Encoding) -> Vec<InlayHint> {
    let mut hints: Vec<InlayHint> = list
        .into_iter()
        .take(MAX_HINTS)
        .filter_map(|h| {
            let text = match h.label {
                lsp_types::InlayHintLabel::String(s) => s,
                lsp_types::InlayHintLabel::LabelParts(parts) => parts
                    .into_iter()
                    .take(64)
                    .map(|p| p.value)
                    .collect::<String>(),
            };
            let label = clean_label(&text)?;
            Some(InlayHint {
                offset: from_lsp(rope, h.position, encoding),
                label: label.into(),
                padding_left: h.padding_left.unwrap_or(false),
                padding_right: h.padding_right.unwrap_or(false),
            })
        })
        .collect();
    hints.sort_by_key(|h| h.offset);
    hints
}

/// One line of plain text: control characters (line breaks, tabs, escapes) become
/// spaces, runs of spaces shrink to one, and long labels are cut. `None` when nothing
/// is left to show.
pub(super) fn clean_label(text: &str) -> Option<String> {
    let mut out = String::new();
    let mut count = 0;
    let mut last_space = false;
    for ch in text.chars() {
        let ch = if ch.is_control() { ' ' } else { ch };
        if ch == ' ' && last_space {
            continue;
        }
        if count == MAX_LABEL {
            out.push('\u{2026}');
            break;
        }
        last_space = ch == ' ';
        out.push(ch);
        count += 1;
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn labels_are_one_clean_short_line() {
        assert_eq!(clean_label(": i32").as_deref(), Some(": i32"));
        assert_eq!(clean_label("a\n\tb\u{1b}[31m").as_deref(), Some("a b [31m"));
        assert_eq!(clean_label("  \n "), None);
        let long = clean_label(&"x".repeat(200)).unwrap();
        assert_eq!(long.chars().count(), MAX_LABEL + 1);
    }

    #[test]
    fn hints_become_sorted_offsets() {
        let rope = Rope::from_str("let x = f(1);\nlet y = 2;\n");
        let list: Vec<lsp_types::InlayHint> = serde_json::from_value(json!([
            { "position": { "line": 1, "character": 5 }, "label": ": i32", "kind": 1 },
            { "position": { "line": 0, "character": 5 }, "label": [{ "value": ": " }, { "value": "u8" }] },
            { "position": { "line": 0, "character": 10 }, "label": "n:", "paddingRight": true }
        ]))
        .unwrap();
        let hints = convert(list, &rope, Encoding::Utf16);
        let shown: Vec<_> = hints.iter().map(|h| (h.offset, h.label.as_ref())).collect();
        assert_eq!(shown, vec![(5, ": u8"), (10, "n:"), (19, ": i32")]);
        assert!(hints[1].padding_right && !hints[1].padding_left);
    }
}
