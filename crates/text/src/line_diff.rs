//! Which lines of a document differ from an older version of it (the copy in git's
//! index), for the change bars in the editor gutter.
//!
//! The diff runs on whole lines with the histogram algorithm (`imara-diff`), off the
//! UI thread. Results are char ranges in the current text, so they can move along
//! with edits until the next diff lands, like diagnostics do, plus the lines of the
//! older version each change replaced (to show, revert or stage it).
//!
//! Also here: word-level differences inside a changed region and the filler rows that
//! line two versions up side by side, for the diff editor.

use std::ops::Range;

use encoding_rs::{Encoding, UTF_16BE, UTF_16LE};
use imara_diff::{Algorithm, Diff, InternedInput};
use ropey::Rope;

/// Older versions bigger than this are not compared (no change bars).
pub const MAX_BASE_BYTES: usize = 16 * 1024 * 1024;
/// Documents or older versions with more lines than this are not compared.
pub const MAX_DIFF_LINES: usize = 200_000;
/// At most this many changed regions are kept for one file.
pub const MAX_CHANGES: usize = 10_000;
/// Changed regions longer than this (chars, on either side) get no word-level
/// highlights: the whole lines are marked instead.
pub const MAX_WORD_DIFF_CHARS: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    /// Lines that are new.
    Added,
    /// Lines that replaced others.
    Modified,
    /// Lines were removed just before this point.
    Deleted,
}

/// One changed region of the current text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineChange {
    pub kind: ChangeKind,
    /// Chars from the start of the first changed line to the start of the line after
    /// the last one (or the end of the text). Empty for [`ChangeKind::Deleted`]: the
    /// start of the line after the removed ones.
    pub range: Range<usize>,
    /// The lines of the older version this region replaced (line numbers there).
    /// Empty for [`ChangeKind::Added`]: the line the new ones come before.
    pub base: Range<usize>,
}

impl LineChange {
    /// The current text's lines this change covers (empty for a deletion: the line
    /// after the removed ones).
    pub fn lines(&self, rope: &Rope) -> Range<usize> {
        let start = rope.char_to_line(self.range.start.min(rope.len_chars()));
        if self.range.is_empty() {
            return start..start;
        }
        let end = rope.char_to_line((self.range.end - 1).min(rope.len_chars())) + 1;
        start..end.max(start)
    }
}

/// The text of an older version of a file, read the way the document was: with the
/// document's encoding (a byte-order mark is skipped) and "\n" line endings. `None` for
/// binary content or a version too large to compare.
pub fn decode_base(bytes: &[u8], encoding: &'static Encoding) -> Option<String> {
    if bytes.len() > MAX_BASE_BYTES {
        return None;
    }
    let utf16 = encoding == UTF_16LE || encoding == UTF_16BE;
    if !utf16 && bytes[..bytes.len().min(8192)].contains(&0) {
        return None;
    }
    let (text, _) = match Encoding::for_bom(bytes) {
        Some((found, bom_len)) => found.decode_without_bom_handling(&bytes[bom_len..]),
        None => encoding.decode_without_bom_handling(bytes),
    };
    Some(if text.contains('\r') {
        text.replace("\r\n", "\n")
    } else {
        text.into_owned()
    })
}

/// The regions of `current` that differ from `base`, sorted. `None` when either side
/// has too many lines to compare.
pub fn line_changes(base: &str, current: &Rope) -> Option<Vec<LineChange>> {
    if current.len_lines() > MAX_DIFF_LINES
        || memchr::memchr_iter(b'\n', base.as_bytes()).count() >= MAX_DIFF_LINES
    {
        return None;
    }
    let text = current.to_string();
    let input = InternedInput::new(base, text.as_str());
    let mut diff = Diff::compute(Algorithm::Histogram, &input);
    diff.postprocess_lines(&input);
    let lines = current.len_lines();
    let line_start = |line: u32| current.line_to_char((line as usize).min(lines));
    let mut changes = Vec::new();
    for hunk in diff.hunks() {
        if changes.len() == MAX_CHANGES {
            break;
        }
        let kind = if hunk.before.is_empty() {
            ChangeKind::Added
        } else if hunk.after.is_empty() {
            ChangeKind::Deleted
        } else {
            ChangeKind::Modified
        };
        let start = line_start(hunk.after.start);
        let end = if hunk.after.end as usize >= lines {
            current.len_chars()
        } else {
            line_start(hunk.after.end)
        };
        changes.push(LineChange {
            kind,
            range: start..end,
            base: hunk.before.start as usize..hunk.before.end as usize,
        });
    }
    Some(changes)
}

/// Moves `changes` along with `edits` (applied in order, char ranges in the text as it
/// was before each one), so the bars stay on their lines until the next diff.
pub fn map_changes(changes: &mut [LineChange], edits: &[crate::ops::Edit]) {
    map_with(edits, |map| {
        for change in changes.iter_mut() {
            let start = map(change.range.start);
            let end = map(change.range.end).max(start);
            change.range = start..end;
        }
    });
}

/// Moves char ranges along with `edits` (applied in order), like [`map_changes`].
pub fn map_ranges(ranges: &mut [Range<usize>], edits: &[crate::ops::Edit]) {
    map_with(edits, |map| {
        for range in ranges.iter_mut() {
            let start = map(range.start);
            let end = map(range.end).max(start);
            *range = start..end;
        }
    });
}

/// Calls `f` once per edit with the function that moves a position across it: before
/// the edit it stays, after it shifts, inside it goes to the end of the new text.
fn map_with(edits: &[crate::ops::Edit], mut f: impl FnMut(&dyn Fn(usize) -> usize)) {
    for edit in edits {
        let (s, e) = (edit.range.start, edit.range.end);
        let n = edit.text.chars().count();
        let map = |p: usize| {
            if p <= s {
                p
            } else if p >= e {
                p - (e - s) + n
            } else {
                s + n
            }
        };
        f(&map);
    }
}

/// Byte offset where line `line` of `text` starts (lines end with "\n"); the end of
/// the text for lines past the last.
fn line_offset(text: &str, line: usize) -> usize {
    if line == 0 {
        return 0;
    }
    memchr::memchr_iter(b'\n', text.as_bytes())
        .nth(line - 1)
        .map_or(text.len(), |i| i + 1)
}

/// Lines `lines` of `text`, with their line breaks.
pub fn lines_text(text: &str, lines: Range<usize>) -> &str {
    let start = line_offset(text, lines.start);
    let end = line_offset(text, lines.end).max(start);
    &text[start..end]
}

/// `text` with lines `lines` replaced by `with` (whole lines, with their breaks).
pub fn replace_lines(text: &str, lines: Range<usize>, with: &str) -> String {
    let start = line_offset(text, lines.start);
    let end = line_offset(text, lines.end).max(start);
    let mut out = String::with_capacity(text.len() - (end - start) + with.len());
    out.push_str(&text[..start]);
    out.push_str(with);
    out.push_str(&text[end..]);
    out
}

/// `text` with several line ranges replaced at once, in one pass: `changes` are
/// (lines, new text) pairs, sorted and not overlapping. `None` if they are not.
pub fn replace_many_lines(text: &str, changes: &[(Range<usize>, String)]) -> Option<String> {
    let mut breaks = memchr::memchr_iter(b'\n', text.as_bytes());
    // `offset` is where line `line` starts.
    let (mut line, mut offset) = (0usize, 0usize);
    let mut advance = |to: usize, line: &mut usize, offset: &mut usize| {
        while *line < to {
            *offset = breaks.next().map_or(text.len(), |i| i + 1);
            *line += 1;
        }
    };
    let mut out = String::with_capacity(text.len());
    let (mut copied, mut last_end) = (0usize, 0usize);
    for (lines, with) in changes {
        if lines.start < last_end || lines.end < lines.start {
            return None;
        }
        advance(lines.start, &mut line, &mut offset);
        out.push_str(&text[copied..offset]);
        out.push_str(with);
        advance(lines.end, &mut line, &mut offset);
        copied = offset;
        last_end = lines.end;
    }
    out.push_str(&text[copied..]);
    Some(out)
}

/// Filler rows for one side: (line, rows) pairs, sorted by line.
pub type Spacers = Vec<(usize, u32)>;

/// Char ranges in a text, sorted.
pub type CharRanges = Vec<Range<usize>>;

/// Filler rows that line up two versions of a text shown side by side. `changes` are
/// (old lines, new lines) pairs, sorted. For each side, (line, rows) pairs: that many
/// empty rows go above `line` (the number of lines means after the last one), so the
/// shorter side of each change is padded to the longer one's height. `old_rows` and
/// `new_rows` tell how many rows lines take on each side (more than one when wrapped).
pub fn alignment(
    changes: impl IntoIterator<Item = (Range<usize>, Range<usize>)>,
    old_rows: impl Fn(Range<usize>) -> usize,
    new_rows: impl Fn(Range<usize>) -> usize,
) -> (Spacers, Spacers) {
    let (mut old, mut new) = (Vec::new(), Vec::new());
    for (before, after) in changes {
        let (b, a) = (old_rows(before.clone()), new_rows(after.clone()));
        if b > a {
            new.push((after.end, (b - a).min(u32::MAX as usize) as u32));
        } else if a > b {
            old.push((before.end, (a - b).min(u32::MAX as usize) as u32));
        }
    }
    (old, new)
}

/// Unchanged lines shown above and below each change when the rest is hidden.
const CONTEXT_LINES: usize = 3;
/// Fewer unchanged lines than this are not worth hiding.
const MIN_HIDDEN_LINES: usize = 4;

/// The unchanged lines to hide around `changes` ((old lines, new lines) pairs, sorted),
/// as (old lines, new lines) pairs of equal length. Some lines around each change stay,
/// and one line always stays above each region. Nothing is hidden without changes.
pub fn unchanged_regions(
    changes: &[(Range<usize>, Range<usize>)],
    old_lines: usize,
    new_lines: usize,
) -> Vec<(Range<usize>, Range<usize>)> {
    if changes.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut from = (0, 0);
    let ends = changes
        .iter()
        .map(|(o, n)| (o.start, n.start, (o.end, n.end)))
        .chain([(old_lines, new_lines, (old_lines, new_lines))]);
    for (i, (old_to, new_to, next)) in ends.enumerate() {
        let above = if i == 0 { 1 } else { CONTEXT_LINES };
        let below = if i == changes.len() { 0 } else { CONTEXT_LINES };
        let len = old_to.saturating_sub(from.0);
        // Both sides always have the same unchanged lines; if not, hide nothing here.
        if new_to.checked_sub(from.1) == Some(len) && len >= above + below + MIN_HIDDEN_LINES {
            let hidden = |start: usize| start + above..start + len - below;
            out.push((hidden(from.0), hidden(from.1)));
        }
        from = next;
    }
    out
}

/// Words, runs of spaces, and single other chars: the units word-level differences
/// are found in. Each token with the char column it starts at.
fn tokens(text: &str) -> Vec<(usize, &str)> {
    #[derive(PartialEq)]
    enum Class {
        Word,
        Space,
        Other,
    }
    let class = |c: char| {
        if c.is_alphanumeric() || c == '_' {
            Class::Word
        } else if c.is_whitespace() && c != '\n' {
            Class::Space
        } else {
            Class::Other
        }
    };
    let mut out = Vec::new();
    let mut start: Option<(usize, usize, Class)> = None;
    for (col, (byte, c)) in text.char_indices().enumerate() {
        let k = class(c);
        if let Some((s_byte, s_col, s_class)) = &start {
            if *s_class == k && k != Class::Other {
                continue;
            }
            out.push((*s_col, &text[*s_byte..byte]));
        }
        start = Some((byte, col, k));
    }
    if let Some((s_byte, s_col, _)) = start {
        out.push((s_col, &text[s_byte..]));
    }
    out
}

/// Which parts of a changed region differ, word by word: char ranges in `old` and in
/// `new`, sorted. `None` when either side is longer than [`MAX_WORD_DIFF_CHARS`].
pub fn word_changes(old: &str, new: &str) -> Option<(CharRanges, CharRanges)> {
    if old.len() > MAX_WORD_DIFF_CHARS * 4
        || new.len() > MAX_WORD_DIFF_CHARS * 4
        || old.chars().count() > MAX_WORD_DIFF_CHARS
        || new.chars().count() > MAX_WORD_DIFF_CHARS
    {
        return None;
    }
    let (before, after) = (tokens(old), tokens(new));
    let mut input: InternedInput<&str> = InternedInput::default();
    input.update_before(before.iter().map(|t| t.1));
    input.update_after(after.iter().map(|t| t.1));
    let diff = Diff::compute(Algorithm::Histogram, &input);
    // Char range covered by tokens `range` of `list`, in a text of `total` chars.
    let span = |list: &[(usize, &str)], range: Range<u32>, total: usize| {
        let start = list.get(range.start as usize).map_or(total, |t| t.0);
        let end = list.get(range.end as usize).map_or(total, |t| t.0);
        start..end
    };
    let (old_total, new_total) = (old.chars().count(), new.chars().count());
    let (mut removed, mut added) = (Vec::new(), Vec::new());
    for hunk in diff.hunks() {
        if !hunk.before.is_empty() {
            removed.push(span(&before, hunk.before, old_total));
        }
        if !hunk.after.is_empty() {
            added.push(span(&after, hunk.after, new_total));
        }
    }
    Some((removed, added))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::Edit;

    fn changes(base: &str, current: &str) -> Vec<(ChangeKind, Range<usize>)> {
        let rope = Rope::from_str(current);
        line_changes(base, &rope)
            .unwrap()
            .into_iter()
            .map(|c| {
                // As line ranges, which are easier to read: the line of the last
                // changed char ends the range.
                let first = rope.char_to_line(c.range.start);
                let last = if c.range.is_empty() {
                    first
                } else {
                    rope.char_to_line(c.range.end - 1) + 1
                };
                (c.kind, first..last)
            })
            .collect()
    }

    #[test]
    fn added_modified_and_deleted_lines() {
        let base = "a\nb\nc\nd\ne\n";
        assert_eq!(changes(base, base), vec![]);
        assert_eq!(
            changes(base, "a\nb\nnew\nc\nd\ne\n"),
            vec![(ChangeKind::Added, 2..3)]
        );
        assert_eq!(
            changes(base, "a\nB\nc\nd\ne\n"),
            vec![(ChangeKind::Modified, 1..2)]
        );
        // Removing "c" and "d": a marker at the start of "e".
        let rope = Rope::from_str("a\nb\ne\n");
        let found = line_changes(base, &rope).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].kind, ChangeKind::Deleted);
        assert_eq!(found[0].range, 4..4);
        // Several at once, in order.
        assert_eq!(
            changes(base, "x\na\nb\nc\nD\n"),
            vec![(ChangeKind::Added, 0..1), (ChangeKind::Modified, 4..5)]
        );
    }

    #[test]
    fn the_last_line_and_empty_texts() {
        // A new last line without a newline runs to the end of the text.
        assert_eq!(changes("a\n", "a\nb"), vec![(ChangeKind::Added, 1..2)]);
        assert_eq!(changes("", "a\nb\n"), vec![(ChangeKind::Added, 0..2)]);
        let rope = Rope::from_str("");
        let found = line_changes("a\nb\n", &rope).unwrap();
        assert_eq!(
            found,
            vec![LineChange {
                kind: ChangeKind::Deleted,
                range: 0..0,
                base: 0..2,
            }]
        );
    }

    #[test]
    fn bases_are_read_like_the_document() {
        assert_eq!(
            decode_base(b"a\r\nb\r\n", encoding_rs::UTF_8).unwrap(),
            "a\nb\n"
        );
        assert_eq!(
            decode_base(b"\xEF\xBB\xBFa\n", encoding_rs::UTF_8).unwrap(),
            "a\n"
        );
        assert_eq!(
            decode_base(b"caf\xE9\n", encoding_rs::WINDOWS_1252).unwrap(),
            "café\n"
        );
        assert_eq!(decode_base(b"a\0b", encoding_rs::UTF_8), None);
        assert_eq!(decode_base(b"\xFF\xFEa\0\n\0", UTF_16LE).unwrap(), "a\n");
    }

    #[test]
    fn changes_follow_edits_until_the_next_diff() {
        // "a\nB\nc\n" with line 1 modified: chars 2..4.
        let mut list = vec![LineChange {
            kind: ChangeKind::Modified,
            range: 2..4,
            base: 1..2,
        }];
        // A line typed above moves it down.
        map_changes(&mut list, &[Edit::new(0..0, "x\n")]);
        assert_eq!(list[0].range, 4..6);
        // Typing inside grows it; deleting across it shrinks it to a point.
        map_changes(&mut list, &[Edit::new(5..5, "yy")]);
        assert_eq!(list[0].range, 4..8);
        map_changes(&mut list, &[Edit::new(3..9, "")]);
        assert_eq!(list[0].range, 3..3);
    }

    #[test]
    fn changes_know_the_lines_they_replaced() {
        let base = "a\nb\nc\nd\ne\n";
        let rope = Rope::from_str("a\nB\nb2\nc\ne\n");
        let found = line_changes(base, &rope).unwrap();
        let summary: Vec<_> = found
            .iter()
            .map(|c| (c.kind, c.base.clone(), c.lines(&rope)))
            .collect();
        assert_eq!(
            summary,
            vec![
                (ChangeKind::Modified, 1..2, 1..3),
                (ChangeKind::Deleted, 3..4, 4..4),
            ]
        );
        // Reverting a change puts the old lines back.
        let modified = &found[0];
        let current = rope.to_string();
        let reverted = replace_lines(
            &current,
            modified.lines(&rope),
            lines_text(base, modified.base.clone()),
        );
        assert_eq!(reverted, "a\nb\nc\ne\n");
        // Staging a change puts the new lines into the old version.
        let staged = replace_lines(
            base,
            modified.base.clone(),
            &current[modified.range.clone()],
        );
        assert_eq!(staged, "a\nB\nb2\nc\nd\ne\n");
        // Lines past the end, and a last line without a break.
        assert_eq!(lines_text("a\nb", 1..9), "b");
        assert_eq!(lines_text("a\nb", 5..9), "");
        assert_eq!(replace_lines("a\nb", 1..2, "c\n"), "a\nc\n");
    }

    #[test]
    fn the_shorter_side_of_each_change_is_padded() {
        let changes = [
            (1..2, 1..4),  // 1 line became 3: two filler rows on the old side
            (5..8, 7..7),  // 3 lines removed: three on the new side
            (9..10, 8..9), // same height: none
        ];
        let (old, new) = alignment(changes.clone(), |r| r.len(), |r| r.len());
        assert_eq!(old, vec![(2, 2)]);
        assert_eq!(new, vec![(7, 3)]);
        // Old lines wrap into two rows each: what counts is rows.
        let (old, new) = alignment(changes, |r| r.len() * 2, |r| r.len());
        assert_eq!(old, vec![(2, 1)]);
        assert_eq!(new, vec![(7, 6), (9, 1)]);
    }

    #[test]
    fn unchanged_lines_are_hidden_except_near_changes() {
        // Line 20 changed into two; 100 old lines.
        let regions = unchanged_regions(&[(20..21, 20..22)], 100, 101);
        assert_eq!(regions, vec![(1..17, 1..17), (24..100, 25..101)]);
        // Too little between two changes, or before the first.
        let near = [(5..6, 5..6), (15..16, 15..16)];
        assert_eq!(unchanged_regions(&near, 17, 17), vec![]);
        let apart = [(5..6, 5..6), (16..17, 16..17)];
        assert_eq!(unchanged_regions(&apart, 18, 18), vec![(9..13, 9..13)]);
        // Nothing changed: the text stays as it is.
        assert_eq!(unchanged_regions(&[], 50, 50), vec![]);
        // Never made up when the sides do not match.
        assert_eq!(unchanged_regions(&[(0..1, 0..1)], 50, 60), vec![]);
    }

    #[test]
    fn word_changes_mark_only_what_differs() {
        let (removed, added) = word_changes("let x = 1;\n", "let total = 1;\n").unwrap();
        assert_eq!(removed, vec![4..5]);
        assert_eq!(added, vec![4..9]);
        let (removed, added) = word_changes("f(a, b)\n", "f(a, b, c)\n").unwrap();
        assert!(removed.is_empty());
        assert_eq!(added, vec![6..9]);
        // Non-ASCII text is measured in chars.
        let (removed, added) = word_changes("café ok\n", "café no\n").unwrap();
        assert_eq!(removed, added);
        assert_eq!(added, vec![5..7]);
        let big = "x ".repeat(MAX_WORD_DIFF_CHARS);
        assert!(word_changes(&big, "y").is_none());
    }

    #[test]
    fn many_line_replacements_in_one_pass() {
        let text = "a\nb\nc\nd\ne";
        let changes = vec![
            (0..1, "A\n".to_string()),
            (2..2, "new\n".to_string()),
            (3..5, "D".to_string()),
        ];
        let one_by_one = changes.iter().rev().fold(text.to_string(), |t, (l, w)| {
            replace_lines(&t, l.clone(), w)
        });
        assert_eq!(replace_many_lines(text, &changes).unwrap(), one_by_one);
        assert_eq!(one_by_one, "A\nb\nnew\nc\nD");
        assert!(
            replace_many_lines(text, &[(2..3, String::new()), (1..2, String::new())]).is_none()
        );
        assert_eq!(replace_many_lines(text, &[]).unwrap(), text);
    }
}
