//! Previews of the file changes an agent proposes or made (ACP `diff` tool content),
//! built off the UI thread and bounded, so a whole-file rewrite of a large file costs
//! one background diff and a few hundred rendered lines.

use std::path::PathBuf;

use gpui::SharedString;
use text::Rope;
use text::line_diff::{line_changes, lines_text};

use crate::untrusted_text::clean;

/// Lines shown in one preview; the rest are counted.
pub(crate) const MAX_LINES: usize = 400;
/// Characters shown of one line.
const MAX_LINE_CHARS: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LineKind {
    Added,
    Removed,
    /// Unchanged lines between two changes, left out.
    Gap,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DiffLine {
    pub kind: LineKind,
    pub text: SharedString,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DiffPreview {
    pub path: PathBuf,
    pub new_file: bool,
    pub added: usize,
    pub removed: usize,
    pub lines: Vec<DiffLine>,
    /// Changed lines not in `lines`.
    pub more: usize,
    /// Too large to compare; only the path is shown.
    pub too_large: bool,
}

/// One file change to preview.
#[derive(Clone, Debug)]
pub(crate) struct DiffInput {
    pub path: PathBuf,
    pub old_text: Option<String>,
    pub new_text: String,
}

pub(crate) fn preview(input: &DiffInput) -> DiffPreview {
    let mut out = DiffPreview {
        path: input.path.clone(),
        new_file: input.old_text.is_none(),
        added: 0,
        removed: 0,
        lines: Vec::new(),
        more: 0,
        too_large: false,
    };
    let Some(old) = &input.old_text else {
        push_lines(&mut out, LineKind::Added, &input.new_text);
        return out;
    };
    let rope = Rope::from_str(&input.new_text);
    let Some(changes) = line_changes(old, &rope) else {
        out.too_large = true;
        return out;
    };
    for (i, change) in changes.iter().enumerate() {
        if i > 0 && out.lines.len() < MAX_LINES {
            out.lines.push(DiffLine {
                kind: LineKind::Gap,
                text: SharedString::default(),
            });
        }
        push_lines(
            &mut out,
            LineKind::Removed,
            lines_text(old, change.base.clone()),
        );
        push_lines(
            &mut out,
            LineKind::Added,
            lines_text(&input.new_text, change.lines(&rope)),
        );
    }
    out
}

fn push_lines(out: &mut DiffPreview, kind: LineKind, text: &str) {
    for line in text.lines() {
        match kind {
            LineKind::Added => out.added += 1,
            LineKind::Removed => out.removed += 1,
            LineKind::Gap => {}
        }
        if out.lines.len() >= MAX_LINES {
            out.more += 1;
            continue;
        }
        let shown = match line.char_indices().nth(MAX_LINE_CHARS) {
            Some((end, _)) => format!("{}…", &line[..end]),
            None => line.to_owned(),
        };
        out.lines.push(DiffLine {
            kind,
            text: clean(&shown).into_owned().into(),
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn input(old: Option<&str>, new: &str) -> DiffInput {
        DiffInput {
            path: "src/a.rs".into(),
            old_text: old.map(str::to_owned),
            new_text: new.to_owned(),
        }
    }

    fn shown(p: &DiffPreview) -> Vec<(LineKind, &str)> {
        p.lines.iter().map(|l| (l.kind, l.text.as_ref())).collect()
    }

    #[test]
    fn changes_are_listed_with_gaps_between_them() {
        let p = preview(&input(Some("a\nb\nc\nd\ne\nf\n"), "a\nB\nc\nd\ne\nf\ng\n"));
        assert_eq!(
            shown(&p),
            [
                (LineKind::Removed, "b"),
                (LineKind::Added, "B"),
                (LineKind::Gap, ""),
                (LineKind::Added, "g"),
            ]
        );
        assert_eq!((p.added, p.removed, p.new_file), (2, 1, false));
    }

    #[test]
    fn a_new_file_is_all_added_and_long_previews_are_cut() {
        let text: String = (0..MAX_LINES + 5).map(|i| format!("{i}\n")).collect();
        let p = preview(&input(None, &text));
        assert!(p.new_file);
        assert_eq!(p.lines.len(), MAX_LINES);
        assert_eq!((p.added, p.more), (MAX_LINES + 5, 5));
    }

    #[test]
    fn long_lines_and_control_characters_are_tamed() {
        let p = preview(&input(None, &format!("{}\nx\u{202e}y\n", "é".repeat(400))));
        assert_eq!(p.lines[0].text.chars().count(), MAX_LINE_CHARS + 1);
        assert_eq!(p.lines[1].text.as_ref(), "x\u{fffd}y");
    }
}
