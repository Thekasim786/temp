//! Indentation guides: a thin line at each level of indentation, and the columns with
//! blanks that are marked. Only worked out for the lines on screen.

use std::ops::Range;

use text::Rope;

use crate::display_map::indent_of;
use crate::view_options::Whitespace;

/// How far a blank line looks for text, up and down.
const MAX_BLANK_LINES: usize = 200;
/// Blanks marked in one row at most: a minified line may have thousands.
pub(crate) const MAX_MARKS: usize = 1000;

/// How many guides cross `line`, with levels `size` columns wide. A blank line takes
/// part in what is around it, or the guides of a function would break at each one.
pub(crate) fn level(rope: &Rope, line: usize, size: usize, tab: usize) -> usize {
    let size = size.max(1);
    if let Some(indent) = indent_of(rope.line(line), tab) {
        return indent.div_ceil(size);
    }
    let above = (line.saturating_sub(MAX_BLANK_LINES)..line)
        .rev()
        .find_map(|l| indent_of(rope.line(l), tab));
    let below = (line + 1..rope.len_lines().min(line + 1 + MAX_BLANK_LINES))
        .find_map(|l| indent_of(rope.line(l), tab));
    match (above, below) {
        // What starts above goes on: its first level belongs to this line.
        (Some(above), Some(below)) if above < below => above / size + 1,
        (Some(_), Some(below)) => below.div_ceil(size),
        _ => 0,
    }
}

/// The guide around the cursor: its level, and the lines (positions in `levels`, which
/// are of the lines on screen) it runs along. `at` is the cursor's line.
pub(crate) fn active(levels: &[usize], at: usize) -> Option<(usize, Range<usize>)> {
    let own = *levels.get(at)?;
    // On the first line of a block, the block's own guide.
    let inside = levels.get(at + 1).is_some_and(|&next| next > own);
    let level = if inside { own + 1 } else { own };
    if level == 0 {
        return None;
    }
    let deep = |i: &usize| levels[*i] >= level;
    let from = if inside { at + 1 } else { at };
    let start = (0..from).rev().take_while(deep).last().unwrap_or(from);
    let end = (from..levels.len()).take_while(deep).last()? + 1;
    Some((level - 1, start..end))
}

/// The columns of `text`, whose first char is column `from` of its line, with a blank
/// to mark, and whether it is a tab. `selected` are columns of the line.
pub(crate) fn blanks(
    text: &str,
    from: usize,
    ends_line: bool,
    mode: Whitespace,
    selected: &[Range<usize>],
) -> Vec<(usize, bool)> {
    let chars: Vec<char> = match mode {
        Whitespace::None => return Vec::new(),
        Whitespace::Selection if selected.is_empty() => return Vec::new(),
        _ => text.chars().collect(),
    };
    let is_blank = |c: &char| matches!(c, ' ' | '\t');
    let last_text = chars.iter().rposition(|c| !is_blank(c));
    // A row that goes on below does not end with trailing blanks.
    let trailing = if ends_line {
        last_text.map_or(0, |i| i + 1)
    } else {
        chars.len()
    };
    let first_text = chars.iter().position(|c| !is_blank(c));
    let marked = |i: usize| match mode {
        Whitespace::None => false,
        Whitespace::All => true,
        Whitespace::Trailing => i >= trailing,
        Whitespace::Selection => selected.iter().any(|r| r.contains(&(from + i))),
        Whitespace::Boundary => {
            let single = |c: Option<&char>| c.is_some_and(|c| !is_blank(c));
            let between = i > 0 && single(chars.get(i - 1)) && single(chars.get(i + 1));
            chars[i] == '\t' || i >= trailing || first_text.is_some_and(|f| i < f) || !between
        }
    };
    (chars.iter().enumerate())
        .filter(|(i, c)| is_blank(c) && marked(*i))
        .map(|(i, c)| (from + i, *c == '\t'))
        .take(MAX_MARKS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const CODE: &str = "\
class A:
    def f():

        x = 1

        if x:
            y

    def g():
        z

end";

    fn levels(text: &str) -> Vec<usize> {
        let rope = Rope::from_str(text);
        (0..rope.len_lines())
            .map(|l| level(&rope, l, 4, 4))
            .collect()
    }

    #[test]
    fn blank_lines_belong_to_the_block_around_them() {
        assert_eq!(levels(CODE), [0, 1, 2, 2, 2, 2, 3, 1, 1, 2, 0, 0]);
        assert_eq!(levels("\n\na"), [0, 0, 0]);
        assert_eq!(levels("a\n  b\n\t\tc"), [0, 1, 2]);
    }

    #[test]
    fn the_guide_around_the_cursor() {
        let levels = levels(CODE);
        // In the body of f, and on the line that starts it.
        assert_eq!(active(&levels, 3), Some((1, 2..7)));
        assert_eq!(active(&levels, 1), Some((1, 2..7)));
        assert_eq!(active(&levels, 0), Some((0, 1..10)));
        assert_eq!(active(&levels, 6), Some((2, 6..7)));
        assert_eq!(active(&levels, 11), None);
        assert_eq!(active(&levels, 40), None);
        assert_eq!(active(&[], 0), None);
    }

    #[test]
    fn blanks_by_mode() {
        let columns = |text, ends, mode, selected: &[Range<usize>]| {
            let found = blanks(text, 10, ends, mode, selected);
            found.into_iter().map(|(c, _)| c).collect::<Vec<_>>()
        };
        let text = "  a b  c\td ";
        let all = [10, 11, 13, 15, 16, 18, 20];
        assert_eq!(columns(text, true, Whitespace::All, &[]), all);
        assert!(columns(text, true, Whitespace::None, &[]).is_empty());
        assert_eq!(columns(text, true, Whitespace::Trailing, &[]), [20]);
        assert!(columns(text, false, Whitespace::Trailing, &[]).is_empty());
        assert_eq!(
            columns(text, true, Whitespace::Boundary, &[]),
            [10, 11, 15, 16, 18, 20]
        );
        let selected = [11..14, 16..17];
        assert_eq!(
            columns(text, true, Whitespace::Selection, &selected),
            [11, 13, 16]
        );
        assert_eq!(
            columns("   ", true, Whitespace::Trailing, &[]),
            [10, 11, 12]
        );
        assert_eq!(
            blanks("\t ", 0, true, Whitespace::All, &[]),
            [(0, true), (1, false)]
        );
    }
}
