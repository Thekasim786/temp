//! How extensions mark text: a background, a border, another color, or words after a line.
//!
//! A set of marks is replaced as a whole by whoever made it. Between that, marks move with
//! the text like problems do. Drawing looks only at the ones on the screen.

use std::ops::Range;
use std::rc::Rc;

use gpui::{Hsla, SharedString};
use text::ops::Edit;

use crate::intel::move_ranges;

/// Marks kept of one set, and sets of one document.
pub(crate) const MAX_IN_SET: usize = 10_000;
pub(crate) const MAX_SETS: usize = 100;
/// Marks drawn at once.
const MAX_DRAWN: usize = 5_000;

/// What the marks of a set look like.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    pub background: Option<Hsla>,
    pub color: Option<Hsla>,
    pub border: Option<Hsla>,
    /// The background covers the whole line.
    pub whole_line: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Decoration {
    /// Char range in the document's current text.
    pub range: Range<usize>,
    /// Written after the line the range ends on.
    pub after: Option<(SharedString, Hsla)>,
}

/// Marks of one kind.
pub(crate) struct Set {
    pub origin: u64,
    pub kind: SharedString,
    pub look: Rc<Look>,
    /// Sorted by where they start.
    pub list: Vec<Decoration>,
}

impl Set {
    pub fn new(
        origin: u64,
        kind: SharedString,
        look: Look,
        mut list: Vec<Decoration>,
        len: usize,
    ) -> Self {
        list.truncate(MAX_IN_SET);
        for one in &mut list {
            let end = one.range.end.min(len);
            one.range = one.range.start.min(end)..end;
        }
        list.sort_by_key(|one| one.range.start);
        Self {
            origin,
            kind,
            look: Rc::new(look),
            list,
        }
    }
}

/// Moves the marks through `edits`; one whose text is gone goes too.
pub(crate) fn map(sets: &mut [Set], edits: &[Edit]) {
    for set in sets {
        let had_text: Vec<bool> = set.list.iter().map(|d| !d.range.is_empty()).collect();
        move_ranges(set.list.iter_mut().map(|d| &mut d.range), edits);
        let mut had_text = had_text.into_iter();
        set.list
            .retain(|d| !had_text.next().unwrap_or(false) || !d.range.is_empty());
    }
}

/// Moves marks made for an earlier text through the `edits` made since.
pub fn map_decorations(list: &mut [Decoration], edits: &[Edit]) {
    move_ranges(list.iter_mut().map(|d| &mut d.range), edits);
}

/// The marks that touch `span`, with their looks.
pub(crate) fn visible(sets: &[Set], span: Range<usize>) -> Vec<(&Decoration, &Look)> {
    let touching = sets.iter().flat_map(|set| {
        let upto = set.list.partition_point(|d| d.range.start <= span.end);
        set.list[..upto]
            .iter()
            .filter(|d| d.range.end >= span.start)
            .map(|d| (d, &*set.look))
    });
    touching.take(MAX_DRAWN).collect()
}

/// Gives the chars from `from` on the colors of the marks on them.
pub(crate) fn recolor(colors: &mut [Hsla], from: usize, marks: &[(&Decoration, &Look)]) {
    for (mark, look) in marks {
        let Some(color) = look.color else { continue };
        let start = mark.range.start.max(from) - from;
        let end = mark.range.end.max(from) - from;
        if start < colors.len() {
            let end = end.min(colors.len());
            colors[start..end].fill(color);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ranges: &[Range<usize>]) -> Set {
        let mark = |range: &Range<usize>| Decoration {
            range: range.clone(),
            after: None,
        };
        let look = Look {
            color: Some(gpui::red()),
            ..Look::default()
        };
        Set::new(1, "k".into(), look, ranges.iter().map(mark).collect(), 20)
    }

    #[test]
    fn marks_move_with_the_text_and_go_with_it() {
        let mut sets = [set(&[10..12, 2..4, 6..6, 15..99])];
        let ranges =
            |sets: &[Set]| -> Vec<_> { sets[0].list.iter().map(|d| d.range.clone()).collect() };
        assert_eq!(ranges(&sets), [2..4, 6..6, 10..12, 15..20]);
        map(&mut sets, &[Edit::new(0..0, "ab"), Edit::new(4..6, "")]);
        assert_eq!(ranges(&sets), [6..6, 10..12, 15..20]);
    }

    #[test]
    fn only_marks_on_the_screen_are_drawn() {
        let sets = [set(&[0..20, 1..2, 8..9, 18..19])];
        let marks = visible(&sets, 5..10);
        let ranges: Vec<_> = marks.iter().map(|(d, _)| d.range.clone()).collect();
        assert_eq!(ranges, [0..20, 8..9]);
        let mut colors = vec![gpui::black(); 4];
        recolor(&mut colors, 7, &marks[1..]);
        let red = gpui::red();
        assert_eq!(colors, [gpui::black(), red, gpui::black(), gpui::black()]);
    }
}
