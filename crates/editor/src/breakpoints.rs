//! Breakpoints in a document, and the line where a debugged program stopped.
//!
//! They belong to the [`crate::Buffer`], so every view of a file shows the same ones,
//! and they move with edits: each is anchored at the start of its line, moved through
//! the edit like a cursor would be, then put back at the start of whatever line it
//! landed on. Text typed at the start of a line pushes its breakpoint down with it;
//! deleting a line moves its breakpoint to where the deletion was. Nothing is done
//! for documents without breakpoints.

use text::Rope;
use text::ops::Edit;

/// Most breakpoints kept in one file.
pub const MAX_BREAKPOINTS_PER_FILE: usize = 1000;
/// Longest condition, hit count or log message kept.
pub const MAX_BREAKPOINT_TEXT: usize = 1000;

/// A breakpoint on a line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Breakpoint {
    /// 0-based.
    pub line: usize,
    pub enabled: bool,
    /// Stop only when this expression is true.
    pub condition: Option<String>,
    /// Stop only on some hits ("> 3", "% 2"; the debugger reads it).
    pub hit_condition: Option<String>,
    /// A log point: print this (with `{expressions}`) instead of stopping.
    pub log_message: Option<String>,
    /// What the running debugger made of it: `None` with no session (or not sent
    /// yet), `Some(false)` when it could not be placed.
    pub verified: Option<bool>,
}

impl Breakpoint {
    pub fn new(line: usize) -> Self {
        Self {
            line,
            enabled: true,
            condition: None,
            hit_condition: None,
            log_message: None,
            verified: None,
        }
    }

    /// Whether it does more than stop every time.
    pub fn is_conditional(&self) -> bool {
        self.condition.is_some() || self.hit_condition.is_some()
    }

    pub fn is_log_point(&self) -> bool {
        self.log_message.is_some()
    }
}

/// Where a debugged program is stopped: the top frame, or another one the user chose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ExecutionLine {
    pub line: usize,
    pub top: bool,
}

/// Cleans a list from outside: sorted, one per line, inside the text, bounded, with
/// empty texts removed and long ones cut.
pub fn normalize(list: &mut Vec<Breakpoint>, lines: usize) {
    let last = lines.saturating_sub(1);
    for b in list.iter_mut() {
        b.line = b.line.min(last);
        for text in [&mut b.condition, &mut b.hit_condition, &mut b.log_message] {
            if text.as_deref().is_some_and(|t| t.trim().is_empty()) {
                *text = None;
            }
            if let Some(t) = text
                && let Some((cut, _)) = t.char_indices().nth(MAX_BREAKPOINT_TEXT)
            {
                t.truncate(cut);
            }
        }
    }
    list.sort_by_key(|b| b.line);
    list.dedup_by_key(|b| b.line);
    list.truncate(MAX_BREAKPOINTS_PER_FILE);
}

/// Where a line that started at char `anchor` starts after `edits` (in order, each in
/// the text left by the ones before it), as a char offset in the new text.
fn map_anchor(mut anchor: usize, edits: &[Edit]) -> usize {
    for edit in edits {
        let (s, e) = (edit.range.start, edit.range.end);
        let n = edit.text.chars().count();
        anchor = if anchor < s || (anchor == s && s != e) {
            anchor
        } else if anchor >= e {
            anchor - (e - s) + n
        } else {
            s
        };
    }
    anchor
}

/// The line `line` (in `old`) is on after `edits` turned `old` into `new`.
pub fn map_line(line: usize, old: &Rope, edits: &[Edit], new: &Rope) -> usize {
    let anchor = old.line_to_char(line.min(old.len_lines().saturating_sub(1)));
    let moved = map_anchor(anchor, edits).min(new.len_chars());
    new.char_to_line(moved)
}

/// Moves breakpoints through `edits`. Two that land on one line become one (the
/// first). Returns whether any line changed.
pub fn map_breakpoints(list: &mut Vec<Breakpoint>, old: &Rope, edits: &[Edit], new: &Rope) -> bool {
    let mut moved = false;
    for b in list.iter_mut() {
        let line = map_line(b.line, old, edits, new);
        moved |= line != b.line;
        b.line = line;
    }
    if moved {
        list.dedup_by_key(|b| b.line);
    }
    moved
}

#[cfg(test)]
mod tests {
    use super::*;

    fn edit(start: usize, end: usize, text: &str) -> Edit {
        Edit {
            range: start..end,
            text: text.into(),
        }
    }

    fn apply(old: &Rope, edits: &[Edit]) -> Rope {
        let mut new = old.clone();
        for e in edits {
            new.remove(e.range.clone());
            new.insert(e.range.start, &e.text);
        }
        new
    }

    fn lines_after(lines: &[usize], text: &str, edits: &[Edit]) -> Vec<usize> {
        let old = Rope::from_str(text);
        let new = apply(&old, edits);
        let mut list: Vec<Breakpoint> = lines.iter().map(|&l| Breakpoint::new(l)).collect();
        map_breakpoints(&mut list, &old, edits, &new);
        list.iter().map(|b| b.line).collect()
    }

    #[test]
    fn breakpoints_follow_their_lines() {
        let text = "a\nbb\nccc\nd\n";
        // A line inserted above pushes them down; one inserted below does not.
        assert_eq!(lines_after(&[1, 2], text, &[edit(0, 0, "new\n")]), [2, 3]);
        assert_eq!(lines_after(&[1], text, &[edit(5, 5, "x\ny\n")]), [1]);
        // Enter at the very start of a line moves it with its text.
        assert_eq!(lines_after(&[1], text, &[edit(2, 2, "\n")]), [2]);
        // Typing at the start or in the middle keeps the line.
        assert_eq!(lines_after(&[1], text, &[edit(2, 2, "x")]), [1]);
        assert_eq!(lines_after(&[1], text, &[edit(3, 3, "\n")]), [1]);
        // Deleting the line moves the breakpoint to where the deletion was.
        assert_eq!(lines_after(&[2], text, &[edit(5, 9, "")]), [2]);
        assert_eq!(lines_after(&[2, 3], text, &[edit(2, 9, "")]), [1]);
        // Several edits in order.
        assert_eq!(
            lines_after(&[3], text, &[edit(0, 0, "z\n"), edit(0, 2, "")]),
            [3]
        );
        // The last line, and past the end of a shrunk text.
        assert_eq!(lines_after(&[4], text, &[edit(0, 11, "")]), [0]);
    }

    #[test]
    fn lists_from_outside_are_cleaned() {
        let mut list = vec![
            Breakpoint {
                condition: Some("  ".into()),
                log_message: Some("x".repeat(MAX_BREAKPOINT_TEXT + 5)),
                ..Breakpoint::new(9)
            },
            Breakpoint::new(1),
            Breakpoint::new(1),
            Breakpoint::new(50),
        ];
        normalize(&mut list, 10);
        assert_eq!(list.iter().map(|b| b.line).collect::<Vec<_>>(), [1, 9]);
        assert_eq!(list[1].condition, None);
        assert_eq!(
            list[1].log_message.as_ref().unwrap().chars().count(),
            MAX_BREAKPOINT_TEXT
        );
    }
}
