//! Line and selection operations (move line, comment, join, sort, ...) as pure functions.
//!
//! Each returns a [`Change`]: the edits to make and the selection afterwards. The editor
//! applies a change as one undo step. Keeping them free of UI makes them easy to test
//! and reusable by AI agents, which edit through the same operations.

use std::ops::Range;

use ropey::Rope;

use crate::{line_len, word_range};

/// Replace `range` (char indices into the text before the change) with `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub range: Range<usize>,
    pub text: String,
}

impl Edit {
    pub fn new(range: Range<usize>, text: impl Into<String>) -> Self {
        Self {
            range,
            text: text.into(),
        }
    }
}

/// Edits, sorted and non-overlapping, plus the selection (anchor, head) after them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub edits: Vec<Edit>,
    pub anchor: usize,
    pub head: usize,
}

/// How [`toggle_line_comment`] behaves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentMode {
    Toggle,
    Add,
    Remove,
}

/// The text with `edits` applied (to work out positions after a change).
pub fn apply(rope: &Rope, edits: &[Edit]) -> Rope {
    let mut out = rope.clone();
    for e in edits.iter().rev() {
        out.remove(e.range.clone());
        out.insert(e.range.start, &e.text);
    }
    out
}

/// Where `pos` ends up after `edits`. A position at an insertion point moves past it.
pub fn map_position(pos: usize, edits: &[Edit]) -> usize {
    let mut delta: isize = 0;
    for e in edits {
        let inserted = e.text.chars().count() as isize;
        if pos >= e.range.end {
            delta += inserted - e.range.len() as isize;
        } else if pos > e.range.start {
            // Inside a replaced range: snap to its start.
            return (e.range.start as isize + delta) as usize;
        } else if pos == e.range.start && e.range.is_empty() {
            delta += inserted;
        } else {
            break;
        }
    }
    (pos as isize + delta).max(0) as usize
}

fn line_start(rope: &Rope, line: usize) -> usize {
    rope.line_to_char(line)
}

fn line_end(rope: &Rope, line: usize) -> usize {
    rope.line_to_char(line) + line_len(rope, line)
}

fn line_string(rope: &Rope, line: usize) -> String {
    rope.slice(line_start(rope, line)..line_end(rope, line))
        .to_string()
}

fn indent_len(rope: &Rope, line: usize) -> usize {
    rope.line(line)
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .count()
}

fn is_blank(rope: &Rope, line: usize) -> bool {
    indent_len(rope, line) == line_len(rope, line)
}

/// Lines touched by the selection. A selection ending at column 0 of a line does not
/// include that line.
pub fn selected_lines(rope: &Rope, anchor: usize, head: usize) -> Range<usize> {
    let (start, end) = (anchor.min(head), anchor.max(head));
    let first = rope.char_to_line(start);
    let mut last = rope.char_to_line(end);
    if last > first && rope.line_to_char(last) == end {
        last -= 1;
    }
    first..last + 1
}

/// Number of lines a user would count: a final newline does not start another line.
fn content_lines(rope: &Rope) -> usize {
    let n = rope.len_lines();
    if n > 1 && line_len(rope, n - 1) == 0 {
        n - 1
    } else {
        n
    }
}

/// Moves the selection by `delta` chars.
fn shifted(anchor: usize, head: usize, delta: isize) -> (usize, usize) {
    let f = |p: usize| (p as isize + delta).max(0) as usize;
    (f(anchor), f(head))
}

/// Deletes the selected lines (Ctrl+Shift+K), keeping the cursor's column.
pub fn delete_lines(rope: &Rope, anchor: usize, head: usize) -> Change {
    let lines = selected_lines(rope, anchor, head);
    let col = head - line_start(rope, rope.char_to_line(head));
    let mut start = line_start(rope, lines.start);
    let end = if lines.end < rope.len_lines() {
        line_start(rope, lines.end)
    } else {
        rope.len_chars()
    };
    let mut target_line = lines.start;
    // The last line has no newline after it: take the one before instead.
    if lines.end >= rope.len_lines() && lines.start > 0 {
        start = line_end(rope, lines.start - 1);
        target_line = lines.start - 1;
    }
    let edits = vec![Edit::new(start..end, "")];
    let after = apply(rope, &edits);
    let target_line = target_line.min(after.len_lines() - 1);
    let caret = line_start(&after, target_line) + col.min(line_len(&after, target_line));
    Change {
        edits,
        anchor: caret,
        head: caret,
    }
}

/// Swaps the selected lines with the line above or below (Alt+Up/Down).
pub fn move_lines(rope: &Rope, anchor: usize, head: usize, up: bool) -> Option<Change> {
    let lines = selected_lines(rope, anchor, head);
    let last = lines.end - 1;
    let block = line_start(rope, lines.start)..line_end(rope, last);
    let block_text = rope.slice(block.clone()).to_string();
    if up {
        let above = lines.start.checked_sub(1)?;
        let above_text = line_string(rope, above);
        let range = line_start(rope, above)..block.end;
        let (anchor, head) = shifted(anchor, head, -(above_text.chars().count() as isize + 1));
        Some(Change {
            edits: vec![Edit::new(range, format!("{block_text}\n{above_text}"))],
            anchor,
            head,
        })
    } else {
        let below = last + 1;
        if below >= rope.len_lines() {
            return None;
        }
        let below_text = line_string(rope, below);
        let range = block.start..line_end(rope, below);
        let (anchor, head) = shifted(anchor, head, below_text.chars().count() as isize + 1);
        Some(Change {
            edits: vec![Edit::new(range, format!("{below_text}\n{block_text}"))],
            anchor,
            head,
        })
    }
}

/// Duplicates the selected lines above or below (Shift+Alt+Up/Down). The cursor stays
/// on the copy in the direction of travel.
pub fn copy_lines(rope: &Rope, anchor: usize, head: usize, up: bool) -> Change {
    let lines = selected_lines(rope, anchor, head);
    let end = line_end(rope, lines.end - 1);
    let block = rope.slice(line_start(rope, lines.start)..end).to_string();
    let len = block.chars().count() as isize;
    let (anchor, head) = if up {
        (anchor, head)
    } else {
        shifted(anchor, head, len + 1)
    };
    Change {
        edits: vec![Edit::new(end..end, format!("\n{block}"))],
        anchor,
        head,
    }
}

/// Duplicates the selection after itself and selects the copy; with no selection,
/// duplicates the line.
pub fn duplicate_selection(rope: &Rope, anchor: usize, head: usize) -> Change {
    if anchor == head {
        return copy_lines(rope, anchor, head, false);
    }
    let r = anchor.min(head)..anchor.max(head);
    let text = rope.slice(r.clone()).to_string();
    let len = r.len();
    Change {
        edits: vec![Edit::new(r.end..r.end, text)],
        anchor: r.end,
        head: r.end + len,
    }
}

/// Opens a new line below (Ctrl+Enter) or above (Ctrl+Shift+Enter) the cursor's line,
/// with the same indentation.
pub fn insert_line(rope: &Rope, head: usize, below: bool) -> Change {
    let line = rope.char_to_line(head);
    let indent: String = rope
        .line(line)
        .chars()
        .take(indent_len(rope, line))
        .collect();
    let n = indent.chars().count();
    if below {
        let at = line_end(rope, line);
        Change {
            edits: vec![Edit::new(at..at, format!("\n{indent}"))],
            anchor: at + 1 + n,
            head: at + 1 + n,
        }
    } else {
        let at = line_start(rope, line);
        Change {
            edits: vec![Edit::new(at..at, format!("{indent}\n"))],
            anchor: at + n,
            head: at + n,
        }
    }
}

/// Adds, removes or toggles `token` (such as `//`) at the start of the selected lines.
/// Blank lines are left alone unless every line is blank.
pub fn toggle_line_comment(
    rope: &Rope,
    anchor: usize,
    head: usize,
    token: &str,
    mode: CommentMode,
) -> Option<Change> {
    let lines = selected_lines(rope, anchor, head);
    let mut candidates: Vec<usize> = lines.clone().filter(|&l| !is_blank(rope, l)).collect();
    if candidates.is_empty() {
        candidates = lines.collect();
    }
    let token_len = token.chars().count();
    let commented_at = |line: usize| -> Option<usize> {
        let at = line_start(rope, line) + indent_len(rope, line);
        let end = (at + token_len).min(line_end(rope, line));
        (rope.slice(at..end) == token).then_some(at)
    };
    let all_commented = candidates.iter().all(|&l| commented_at(l).is_some());
    let remove = match mode {
        CommentMode::Toggle => all_commented,
        CommentMode::Add => false,
        CommentMode::Remove => true,
    };
    let mut edits = Vec::new();
    if remove {
        for &line in &candidates {
            if let Some(at) = commented_at(line) {
                let mut end = at + token_len;
                if end < line_end(rope, line) && rope.char(end) == ' ' {
                    end += 1;
                }
                edits.push(Edit::new(at..end, ""));
            }
        }
    } else {
        let column = candidates
            .iter()
            .map(|&l| indent_len(rope, l))
            .min()
            .unwrap_or(0);
        for &line in &candidates {
            let at = line_start(rope, line) + column.min(line_len(rope, line));
            edits.push(Edit::new(at..at, format!("{token} ")));
        }
    }
    if edits.is_empty() {
        return None;
    }
    Some(Change {
        anchor: map_position(anchor, &edits),
        head: map_position(head, &edits),
        edits,
    })
}

/// Wraps the selection in `open`/`close` (such as `/*` `*/`), or unwraps it if it is
/// already wrapped. With no selection, inserts an empty comment with the cursor inside.
pub fn toggle_block_comment(
    rope: &Rope,
    anchor: usize,
    head: usize,
    open: &str,
    close: &str,
) -> Change {
    let r = anchor.min(head)..anchor.max(head);
    let (open_len, close_len) = (open.chars().count(), close.chars().count());
    if r.is_empty() {
        let at = r.start;
        return Change {
            edits: vec![Edit::new(at..at, format!("{open}  {close}"))],
            anchor: at + open_len + 1,
            head: at + open_len + 1,
        };
    }
    let text = rope.slice(r.clone()).to_string();
    let lead = text.len() - text.trim_start().len();
    let trail = text.len() - text.trim_end().len();
    let inner = text.trim();
    if inner.len() >= open.len() + close.len() && inner.starts_with(open) && inner.ends_with(close)
    {
        // Remove the markers and one space inside each, if present.
        let lead_chars = text[..lead].chars().count();
        let trail_chars = text[text.len() - trail..].chars().count();
        let open_at = r.start + lead_chars;
        let close_end = r.end - trail_chars;
        let body = &inner[open.len()..inner.len() - close.len()];
        let open_extra = usize::from(body.starts_with(' '));
        let close_extra = usize::from(body.len() > 1 && body.ends_with(' '));
        let edits = vec![
            Edit::new(open_at..open_at + open_len + open_extra, ""),
            Edit::new(close_end - close_len - close_extra..close_end, ""),
        ];
        let removed = (open_len + open_extra + close_len + close_extra) as isize;
        let (a, h) = if anchor <= head {
            (r.start, (r.end as isize - removed) as usize)
        } else {
            ((r.end as isize - removed) as usize, r.start)
        };
        return Change {
            edits,
            anchor: a,
            head: h,
        };
    }
    let edits = vec![
        Edit::new(r.start..r.start, format!("{open} ")),
        Edit::new(r.end..r.end, format!(" {close}")),
    ];
    let shift = open_len + 1;
    let (a, h) = if anchor <= head {
        (r.start + shift, r.end + shift)
    } else {
        (r.end + shift, r.start + shift)
    };
    Change {
        edits,
        anchor: a,
        head: h,
    }
}

/// Removes spaces and tabs at the end of every line. One pass over the text.
pub fn trim_trailing_whitespace(rope: &Rope, anchor: usize, head: usize) -> Option<Change> {
    let mut edits = Vec::new();
    let mut start = 0;
    for line in rope.lines() {
        let len = line.len_chars();
        let content = if len > 0 && line.char(len - 1) == '\n' {
            len - 1
        } else {
            len
        };
        let mut keep = content;
        while keep > 0 && matches!(line.char(keep - 1), ' ' | '\t') {
            keep -= 1;
        }
        if keep < content {
            edits.push(Edit::new(start + keep..start + content, ""));
        }
        start += len;
    }
    if edits.is_empty() {
        return None;
    }
    Some(Change {
        anchor: map_position(anchor, &edits),
        head: map_position(head, &edits),
        edits,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Case {
    Upper,
    Lower,
    Title,
}

/// Changes the case of the selection, or of the word at the cursor if nothing is selected.
pub fn transform_case(rope: &Rope, anchor: usize, head: usize, case: Case) -> Option<Change> {
    let r = if anchor == head {
        word_range(rope, head)
    } else {
        anchor.min(head)..anchor.max(head)
    };
    if r.is_empty() {
        return None;
    }
    let text = rope.slice(r.clone()).to_string();
    let changed = match case {
        Case::Upper => text.to_uppercase(),
        Case::Lower => text.to_lowercase(),
        Case::Title => {
            let mut out = String::with_capacity(text.len());
            let mut at_word_start = true;
            for c in text.chars() {
                if c.is_alphanumeric() {
                    if at_word_start {
                        out.extend(c.to_uppercase());
                    } else {
                        out.extend(c.to_lowercase());
                    }
                    at_word_start = false;
                } else {
                    out.push(c);
                    at_word_start = true;
                }
            }
            out
        }
    };
    if changed == text {
        return None;
    }
    let new_end = r.start + changed.chars().count();
    let (a, h) = if anchor == head {
        (head.min(new_end), head.min(new_end))
    } else if anchor <= head {
        (r.start, new_end)
    } else {
        (new_end, r.start)
    };
    Some(Change {
        edits: vec![Edit::new(r, changed)],
        anchor: a,
        head: h,
    })
}

/// Joins the selected lines (or the cursor's line and the next) with single spaces.
pub fn join_lines(rope: &Rope, anchor: usize, head: usize) -> Option<Change> {
    let lines = selected_lines(rope, anchor, head);
    let last = if lines.len() > 1 {
        lines.end - 1
    } else {
        lines.start + 1
    };
    if last >= rope.len_lines() {
        return None;
    }
    let mut edits = Vec::new();
    for line in lines.start..last {
        let end = line_end(rope, line);
        let next = line + 1;
        let next_content = line_start(rope, next) + indent_len(rope, next);
        let ends_blank = end == line_start(rope, line) || matches!(rope.char(end - 1), ' ' | '\t');
        let sep = if ends_blank || is_blank(rope, next) {
            ""
        } else {
            " "
        };
        edits.push(Edit::new(end..next_content, sep));
    }
    let join_point = map_position(line_end(rope, lines.start), &edits[..1]);
    let (a, h) = if anchor == head {
        (join_point, join_point)
    } else {
        (map_position(anchor, &edits), map_position(head, &edits))
    };
    Some(Change {
        edits,
        anchor: a,
        head: h,
    })
}

/// Swaps the characters around the cursor (at the end of a line, the two before it).
pub fn transpose_letters(rope: &Rope, head: usize) -> Option<Change> {
    let line = rope.char_to_line(head);
    let start = line_start(rope, line);
    let end = line_end(rope, line);
    if end - start < 2 || head == start {
        return None;
    }
    let pos = if head == end { head - 1 } else { head };
    let (a, b) = (rope.char(pos - 1), rope.char(pos));
    let caret = (pos + 1).min(end);
    Some(Change {
        edits: vec![Edit::new(pos - 1..pos + 1, format!("{b}{a}"))],
        anchor: caret,
        head: caret,
    })
}

/// Sorts the selected lines, or all lines if the selection is on one line.
pub fn sort_lines(rope: &Rope, anchor: usize, head: usize, descending: bool) -> Option<Change> {
    let mut lines = selected_lines(rope, anchor, head);
    if lines.len() < 2 {
        lines = 0..content_lines(rope);
    }
    if lines.len() < 2 {
        return None;
    }
    let range = line_start(rope, lines.start)..line_end(rope, lines.end - 1);
    let mut texts: Vec<String> = lines.map(|l| line_string(rope, l)).collect();
    let before = texts.clone();
    texts.sort();
    if descending {
        texts.reverse();
    }
    if texts == before {
        return None;
    }
    let joined = texts.join("\n");
    let end = range.start + joined.chars().count();
    Some(Change {
        anchor: range.start,
        head: end,
        edits: vec![Edit::new(range, joined)],
    })
}

/// Deletes from the cursor to the start (or end) of its line; with a selection, deletes it.
pub fn delete_to_line_edge(
    rope: &Rope,
    anchor: usize,
    head: usize,
    to_start: bool,
) -> Option<Change> {
    let r = if anchor != head {
        anchor.min(head)..anchor.max(head)
    } else {
        let line = rope.char_to_line(head);
        if to_start {
            line_start(rope, line)..head
        } else {
            head..line_end(rope, line)
        }
    };
    if r.is_empty() {
        return None;
    }
    Some(Change {
        anchor: r.start,
        head: r.start,
        edits: vec![Edit::new(r, "")],
    })
}

/// Ctrl+L: selects the whole line, then each press adds the next one.
pub fn expand_line_selection(rope: &Rope, anchor: usize, head: usize) -> (usize, usize) {
    let r = anchor.min(head)..anchor.max(head);
    let start = line_start(rope, rope.char_to_line(r.start));
    let end_line = rope.char_to_line(r.end);
    let ends_at_line_start = !r.is_empty() && line_start(rope, end_line) == r.end;
    // The first line not to include after this press.
    let next = match (ends_at_line_start, r.start == start) {
        // Already whole lines: add one more.
        (true, true) => end_line + 1,
        // Ends at a line start but starts mid-line: complete the lines it covers.
        (true, false) => end_line,
        _ => end_line + 1,
    };
    let end = if next < rope.len_lines() {
        line_start(rope, next)
    } else {
        rope.len_chars()
    };
    (start, end)
}

/// The bracket matching the one at or just before `pos`, scanning plain text (used when
/// there is no syntax tree). Scans at most `limit` characters.
pub fn matching_bracket(rope: &Rope, pos: usize, limit: usize) -> Option<(usize, usize)> {
    const PAIRS: [(char, char); 3] = [('(', ')'), ('[', ']'), ('{', '}')];
    let len = rope.len_chars();
    let at = |i: usize| (i < len).then(|| rope.char(i));
    for candidate in [Some(pos), pos.checked_sub(1)].into_iter().flatten() {
        let Some(c) = at(candidate) else { continue };
        for (open, close) in PAIRS {
            if c == open {
                let mut depth = 0usize;
                for (n, ch) in rope.chars_at(candidate).take(limit).enumerate() {
                    if ch == open {
                        depth += 1;
                    } else if ch == close {
                        depth -= 1;
                        if depth == 0 {
                            return Some((candidate, candidate + n));
                        }
                    }
                }
                return None;
            }
            if c == close {
                let mut depth = 0usize;
                let mut chars = rope.chars_at(candidate + 1);
                let mut i = candidate + 1;
                while let Some(ch) = chars.prev() {
                    i -= 1;
                    if candidate - i >= limit {
                        return None;
                    }
                    if ch == close {
                        depth += 1;
                    } else if ch == open {
                        depth -= 1;
                        if depth == 0 {
                            return Some((i, candidate));
                        }
                    }
                }
                return None;
            }
        }
    }
    None
}

/// The smallest single edit that turns `old` into `new`: everything between their
/// common beginning and common end. `None` when the texts are equal.
///
/// Used to move other views' cursors when a document's text is replaced as a whole
/// (undo, reload). The comparison works on whole chunks of bytes, so it runs at memory
/// speed and stops at the first difference from each end.
pub fn diff(old: &Rope, new: &Rope) -> Option<Edit> {
    let prefix = common_prefix(
        old.chunks().map(str::as_bytes),
        new.chunks().map(str::as_bytes),
    );
    let (old_len, new_len) = (old.len_bytes(), new.len_bytes());
    if prefix == old_len && prefix == new_len {
        return None;
    }
    let room = old_len.min(new_len) - prefix;
    let suffix = common_suffix(
        old.chunks_at_byte(old_len).0.reversed().map(str::as_bytes),
        new.chunks_at_byte(new_len).0.reversed().map(str::as_bytes),
    )
    .min(room);
    // The first differing byte may be inside a character: start at that character.
    let start = old.byte_to_char(prefix);
    let end_of = |rope: &Rope, byte: usize| {
        let c = rope.byte_to_char(byte);
        if rope.char_to_byte(c) == byte {
            c
        } else {
            c + 1
        }
    };
    let old_end = end_of(old, old_len - suffix);
    let new_end = end_of(new, new_len - suffix);
    Some(Edit::new(
        start..old_end,
        new.slice(start..new_end).to_string(),
    ))
}

/// How many bytes two chunked byte streams have in common at their start.
fn common_prefix<'a>(
    mut a: impl Iterator<Item = &'a [u8]>,
    mut b: impl Iterator<Item = &'a [u8]>,
) -> usize {
    let (mut x, mut y): (&[u8], &[u8]) = (&[], &[]);
    let mut total = 0;
    loop {
        if x.is_empty() {
            match a.next() {
                Some(chunk) => x = chunk,
                None => return total,
            }
            continue;
        }
        if y.is_empty() {
            match b.next() {
                Some(chunk) => y = chunk,
                None => return total,
            }
            continue;
        }
        let n = x.len().min(y.len());
        if x[..n] == y[..n] {
            total += n;
            x = &x[n..];
            y = &y[n..];
        } else {
            return total + x.iter().zip(y).take_while(|(p, q)| p == q).count();
        }
    }
}

/// How many bytes two chunked byte streams, given last chunk first, have in common
/// at their end.
fn common_suffix<'a>(
    mut a: impl Iterator<Item = &'a [u8]>,
    mut b: impl Iterator<Item = &'a [u8]>,
) -> usize {
    let (mut x, mut y): (&[u8], &[u8]) = (&[], &[]);
    let mut total = 0;
    loop {
        if x.is_empty() {
            match a.next() {
                Some(chunk) => x = chunk,
                None => return total,
            }
            continue;
        }
        if y.is_empty() {
            match b.next() {
                Some(chunk) => y = chunk,
                None => return total,
            }
            continue;
        }
        let n = x.len().min(y.len());
        let (xs, ys) = (&x[x.len() - n..], &y[y.len() - n..]);
        if xs == ys {
            total += n;
            x = &x[..x.len() - n];
            y = &y[..y.len() - n];
        } else {
            return total
                + xs.iter()
                    .rev()
                    .zip(ys.iter().rev())
                    .take_while(|(p, q)| p == q)
                    .count();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diffed(old: &str, new: &str) -> Option<(std::ops::Range<usize>, String)> {
        let (a, b) = (Rope::from_str(old), Rope::from_str(new));
        let edit = diff(&a, &b)?;
        // Applying the edit to the old text must give the new text.
        let mut applied = a.clone();
        applied.remove(edit.range.clone());
        applied.insert(edit.range.start, &edit.text);
        assert_eq!(applied.to_string(), new);
        Some((edit.range, edit.text))
    }

    #[test]
    fn diff_finds_the_smallest_change() {
        assert_eq!(diffed("same", "same"), None);
        assert_eq!(diffed("", ""), None);
        assert_eq!(
            diffed("hello world", "hello brave world"),
            Some((6..6, "brave ".into()))
        );
        assert_eq!(diffed("abcdef", "abef"), Some((2..4, String::new())));
        assert_eq!(diffed("abc", "xbc"), Some((0..1, "x".into())));
        assert_eq!(diffed("abc", "abx"), Some((2..3, "x".into())));
        assert_eq!(diffed("", "new"), Some((0..0, "new".into())));
        assert_eq!(diffed("old", ""), Some((0..3, String::new())));
        // Repeated text: the prefix wins, the suffix never overlaps it.
        assert_eq!(diffed("aaa", "aaaa"), Some((3..3, "a".into())));
        assert_eq!(diffed("aaaa", "aa"), Some((2..4, String::new())));
    }

    #[test]
    fn diff_never_splits_a_character() {
        // é and è share their first UTF-8 byte; ü and ö share none but the line does.
        assert_eq!(
            diffed("caf\u{e9}!", "caf\u{e8}!"),
            Some((3..4, "\u{e8}".into()))
        );
        assert_eq!(
            diffed("\u{6f22}\u{5b57}", "\u{6f22}a\u{5b57}"),
            Some((1..1, "a".into()))
        );
        assert_eq!(
            diffed("x\u{1f600}y", "x\u{1f601}y"),
            Some((1..2, "\u{1f601}".into()))
        );
    }

    #[test]
    fn diff_works_across_chunks() {
        // Big enough for the ropes to have many chunks, built differently.
        let base: String = (0..20_000)
            .map(|i| char::from(b'a' + (i % 26) as u8))
            .collect();
        let mut changed = base.clone();
        changed.replace_range(12_345..12_350, "XYZ");
        let mut built = Rope::new();
        for piece in changed.as_bytes().chunks(700) {
            built.insert(built.len_chars(), std::str::from_utf8(piece).unwrap());
        }
        let edit = diff(&Rope::from_str(&base), &built).unwrap();
        assert_eq!(edit.range, 12_345..12_350);
        assert_eq!(edit.text, "XYZ");
    }

    fn run(text: &str, change: Change) -> (String, usize, usize) {
        let out = apply(&Rope::from_str(text), &change.edits).to_string();
        (out, change.anchor, change.head)
    }

    #[test]
    fn delete_lines_keeps_column() {
        let r = Rope::from_str("one\ntwo\nthree");
        assert_eq!(
            run("one\ntwo\nthree", delete_lines(&r, 5, 5)),
            ("one\nthree".into(), 5, 5)
        );
        // Last line: the newline before it goes.
        assert_eq!(
            run("one\ntwo\nthree", delete_lines(&r, 10, 10)),
            ("one\ntwo".into(), 6, 6)
        );
        let one = Rope::from_str("only");
        assert_eq!(run("only", delete_lines(&one, 2, 2)), ("".into(), 0, 0));
    }

    #[test]
    fn move_and_copy_lines() {
        let t = "a\nbb\nccc";
        let r = Rope::from_str(t);
        // Cursor in "bb" (char 3), move up.
        assert_eq!(
            run(t, move_lines(&r, 3, 3, true).unwrap()),
            ("bb\na\nccc".into(), 1, 1)
        );
        assert_eq!(
            run(t, move_lines(&r, 3, 3, false).unwrap()),
            ("a\nccc\nbb".into(), 7, 7)
        );
        assert!(move_lines(&r, 0, 0, true).is_none());
        assert!(move_lines(&r, 6, 6, false).is_none());
        assert_eq!(
            run(t, copy_lines(&r, 3, 3, false)),
            ("a\nbb\nbb\nccc".into(), 6, 6)
        );
        assert_eq!(
            run(t, copy_lines(&r, 3, 3, true)),
            ("a\nbb\nbb\nccc".into(), 3, 3)
        );
    }

    #[test]
    fn line_comments_toggle_at_common_indent() {
        let t = "    a\n  b\n\n  c";
        let r = Rope::from_str(t);
        let added = toggle_line_comment(&r, 0, t.len(), "//", CommentMode::Toggle).unwrap();
        let (out, _, _) = run(t, added);
        assert_eq!(out, "  //   a\n  // b\n\n  // c");
        let r2 = Rope::from_str(&out);
        let removed = toggle_line_comment(&r2, 0, out.len(), "//", CommentMode::Toggle).unwrap();
        assert_eq!(run(&out, removed).0, t);
        // Add on an already-commented line adds another level.
        let c = "// x";
        let rc = Rope::from_str(c);
        let more = toggle_line_comment(&rc, 0, 0, "//", CommentMode::Add).unwrap();
        assert_eq!(run(c, more).0, "// // x");
    }

    #[test]
    fn block_comments_wrap_and_unwrap() {
        let t = "let x = 1;";
        let r = Rope::from_str(t);
        let wrapped = run(t, toggle_block_comment(&r, 4, 9, "/*", "*/"));
        assert_eq!(wrapped.0, "let /* x = 1 */;");
        let r2 = Rope::from_str(&wrapped.0);
        let (a, h) = (wrapped.1, wrapped.2);
        assert_eq!(&wrapped.0[a..h], "x = 1");
        let unwrapped = run(&wrapped.0, toggle_block_comment(&r2, 4, 15, "/*", "*/"));
        assert_eq!(unwrapped.0, t);
        assert_eq!(
            run("", toggle_block_comment(&Rope::new(), 0, 0, "/*", "*/")),
            ("/*  */".into(), 3, 3)
        );
    }

    #[test]
    fn trims_case_join_transpose_sort() {
        let t = "a  \nb\t\nc";
        let r = Rope::from_str(t);
        assert_eq!(
            run(t, trim_trailing_whitespace(&r, 8, 8).unwrap()).0,
            "a\nb\nc"
        );

        let w = "hello wORLD";
        let rw = Rope::from_str(w);
        assert_eq!(
            run(w, transform_case(&rw, 0, 11, Case::Title).unwrap()).0,
            "Hello World"
        );
        assert_eq!(
            run(w, transform_case(&rw, 1, 1, Case::Upper).unwrap()).0,
            "HELLO wORLD"
        );

        let j = "a\n    b\nc";
        let rj = Rope::from_str(j);
        assert_eq!(
            run(j, join_lines(&rj, 0, 0).unwrap()),
            ("a b\nc".into(), 1, 1)
        );

        let tr = "ab";
        assert_eq!(
            run(tr, transpose_letters(&Rope::from_str(tr), 1).unwrap()).0,
            "ba"
        );
        assert_eq!(
            run(tr, transpose_letters(&Rope::from_str(tr), 2).unwrap()).0,
            "ba"
        );

        let s = "c\na\nb\n";
        let rs = Rope::from_str(s);
        assert_eq!(run(s, sort_lines(&rs, 0, 0, false).unwrap()).0, "a\nb\nc\n");
        assert_eq!(run(s, sort_lines(&rs, 0, 0, true).unwrap()).0, "c\nb\na\n");
    }

    #[test]
    fn insert_lines_and_line_selection() {
        let t = "  x\ny";
        let r = Rope::from_str(t);
        assert_eq!(
            run(t, insert_line(&r, 1, true)),
            ("  x\n  \ny".into(), 6, 6)
        );
        assert_eq!(
            run(t, insert_line(&r, 3, false)),
            ("  \n  x\ny".into(), 2, 2)
        );
        assert_eq!(expand_line_selection(&r, 1, 1), (0, 4));
        assert_eq!(expand_line_selection(&r, 0, 4), (0, 5));
    }

    #[test]
    fn plain_bracket_matching() {
        let r = Rope::from_str("f(a[1], {b})");
        assert_eq!(matching_bracket(&r, 1, 1000), Some((1, 11)));
        assert_eq!(matching_bracket(&r, 12, 1000), Some((1, 11)));
        assert_eq!(matching_bracket(&r, 8, 1000), Some((8, 10)));
        assert_eq!(matching_bracket(&r, 0, 1000), None);
    }
}
