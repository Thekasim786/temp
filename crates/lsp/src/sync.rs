//! Turning the editor's edits into `textDocument/didChange` content changes.
//!
//! The editor's edits are char ranges, each in the text left by the ones before it;
//! LSP content changes are applied in order the same way, so each edit becomes one
//! change whose range is computed in the text as it is at that point. The text is
//! followed with a rope copy (clones share structure, edits are O(log n)).

use lsp_types::TextDocumentContentChangeEvent;
use text::Rope;
use text::ops::Edit;

use crate::position::{Encoding, range_to_lsp};

/// More edits than this in one change (a replace-all, say) are sent as the whole text,
/// which is cheaper for both sides than thousands of small ranges.
pub const MAX_INCREMENTAL_EDITS: usize = 256;

/// The content changes that take `before` to `after` through `edits`. Falls back to
/// the whole text when there are many edits, or when the edits do not produce `after`'s
/// length (which would mean they were not what happened).
pub fn content_changes(
    before: &Rope,
    edits: &[Edit],
    after: &Rope,
    encoding: Encoding,
) -> Vec<TextDocumentContentChangeEvent> {
    if edits.len() > MAX_INCREMENTAL_EDITS {
        return vec![full(after)];
    }
    let mut rope = before.clone();
    let mut changes = Vec::with_capacity(edits.len());
    for edit in edits {
        let len = rope.len_chars();
        if edit.range.start > edit.range.end || edit.range.end > len {
            return vec![full(after)];
        }
        changes.push(TextDocumentContentChangeEvent {
            range: Some(range_to_lsp(&rope, edit.range.clone(), encoding)),
            range_length: None,
            text: edit.text.clone(),
        });
        rope.remove(edit.range.clone());
        rope.insert(edit.range.start, &edit.text);
    }
    if rope.len_chars() != after.len_chars() || rope.len_bytes() != after.len_bytes() {
        return vec![full(after)];
    }
    changes
}

/// A change that replaces the whole text.
pub fn full(text: &Rope) -> TextDocumentContentChangeEvent {
    TextDocumentContentChangeEvent {
        range: None,
        range_length: None,
        text: text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::position::range_from_lsp;

    /// Applies content changes the way a server does.
    fn apply(text: &Rope, changes: &[TextDocumentContentChangeEvent], encoding: Encoding) -> Rope {
        let mut rope = text.clone();
        for change in changes {
            match change.range {
                Some(range) => {
                    let r = range_from_lsp(&rope, range, encoding);
                    rope.remove(r.clone());
                    rope.insert(r.start, &change.text);
                }
                None => rope = Rope::from_str(&change.text),
            }
        }
        rope
    }

    fn edit_all(text: &Rope, edits: &[Edit]) -> Rope {
        let mut rope = text.clone();
        for e in edits {
            rope.remove(e.range.clone());
            rope.insert(e.range.start, &e.text);
        }
        rope
    }

    #[test]
    fn a_server_applying_the_changes_gets_the_same_text() {
        let before = Rope::from_str("fn 😀() {\n    a.b\n}\n");
        // Typical multi-cursor edits: descending, each in the text left by the last.
        let edits = vec![
            Edit::new(15..15, "c"),
            Edit::new(4..4, "x\ny"),
            Edit::new(0..2, "pub fn"),
            Edit::new(3..9, ""),
        ];
        let after = edit_all(&before, &edits);
        for encoding in [Encoding::Utf8, Encoding::Utf16, Encoding::Utf32] {
            let changes = content_changes(&before, &edits, &after, encoding);
            assert_eq!(changes.len(), edits.len());
            assert_eq!(apply(&before, &changes, encoding), after);
        }
    }

    #[test]
    fn many_or_inconsistent_edits_send_the_whole_text() {
        let before = Rope::from_str(&"a".repeat(1000));
        let edits: Vec<_> = (0..=MAX_INCREMENTAL_EDITS)
            .map(|i| Edit::new(i..i + 1, "b"))
            .collect();
        let after = edit_all(&before, &edits);
        let changes = content_changes(&before, &edits, &after, Encoding::Utf16);
        assert!(changes.len() == 1 && changes[0].range.is_none());

        // Edits that do not lead to `after`.
        let wrong = Rope::from_str("something else");
        let changes = content_changes(&before, &[Edit::new(0..1, "c")], &wrong, Encoding::Utf16);
        assert_eq!(changes[0].text, "something else");

        // An edit outside the text.
        let changes = content_changes(
            &before,
            &[Edit::new(990..2000, "")],
            &wrong,
            Encoding::Utf16,
        );
        assert!(changes[0].range.is_none());
    }
}
