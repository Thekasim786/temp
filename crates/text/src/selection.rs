//! Selections, one or many (multi-cursor editing), as plain data.
//!
//! A [`Selections`] set is always sorted by position with no two selections
//! overlapping, and one of them is the *primary*: the newest, which the view follows and
//! single-selection commands use. Keeping the set normalized makes every operation a
//! single ordered pass, so editing at 10,000 cursors stays linear.

use std::ops::Range;

use ropey::Rope;

use crate::ops::{Change, Edit};

/// The most selections a set holds; commands that would make more stop there.
pub const MAX_SELECTIONS: usize = 10_000;

/// An anchor (where it started) and a head (where the cursor is), as char indices.
/// Empty when they are equal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn new(anchor: usize, head: usize) -> Self {
        Self { anchor, head }
    }

    pub fn caret(at: usize) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.anchor == self.head
    }

    pub fn range(&self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }

    /// Whether the head is before the anchor (selected right to left).
    pub fn reversed(&self) -> bool {
        self.head < self.anchor
    }

    /// The same range selected in `reversed` direction.
    fn with_direction(range: Range<usize>, reversed: bool) -> Self {
        if reversed {
            Self::new(range.end, range.start)
        } else {
            Self::new(range.start, range.end)
        }
    }

    /// Both ends clamped to `len`.
    pub fn clamped(self, len: usize) -> Self {
        Self::new(self.anchor.min(len), self.head.min(len))
    }
}

/// A normalized set of selections: sorted, non-overlapping, never empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selections {
    list: Vec<Selection>,
    primary: usize,
}

impl Default for Selections {
    fn default() -> Self {
        Self::single(Selection::caret(0))
    }
}

impl Selections {
    pub fn single(selection: Selection) -> Self {
        Self {
            list: vec![selection],
            primary: 0,
        }
    }

    /// A set from any selections (in any order, possibly overlapping); `primary` indexes
    /// into `list`. An empty list gives a caret at 0.
    pub fn from_vec(mut list: Vec<Selection>, primary: usize) -> Self {
        if list.is_empty() {
            return Self::default();
        }
        let primary = primary.min(list.len() - 1);
        if list.len() > MAX_SELECTIONS {
            // Keep the primary.
            let keep = list[primary];
            list.truncate(MAX_SELECTIONS - 1);
            list.push(keep);
            let mut set = Self {
                primary: list.len() - 1,
                list,
            };
            set.normalize();
            return set;
        }
        let mut set = Self { list, primary };
        set.normalize();
        set
    }

    pub fn all(&self) -> &[Selection] {
        &self.list
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        false
    }

    pub fn is_multiple(&self) -> bool {
        self.list.len() > 1
    }

    pub fn primary(&self) -> Selection {
        self.list[self.primary]
    }

    pub fn primary_index(&self) -> usize {
        self.primary
    }

    pub fn first(&self) -> Selection {
        self.list[0]
    }

    pub fn last(&self) -> Selection {
        self.list[self.list.len() - 1]
    }

    /// Adds `selection` as the new primary. Returns false (and changes nothing) when
    /// the set is full.
    pub fn push(&mut self, selection: Selection) -> bool {
        if self.list.len() >= MAX_SELECTIONS {
            return false;
        }
        self.list.push(selection);
        self.primary = self.list.len() - 1;
        self.normalize();
        true
    }

    /// Removes the selection at `index`, unless it is the only one.
    pub fn remove(&mut self, index: usize) {
        if self.list.len() <= 1 || index >= self.list.len() {
            return;
        }
        self.list.remove(index);
        if self.primary > index || self.primary == self.list.len() {
            self.primary = self.primary.saturating_sub(1);
        }
    }

    /// Replaces the primary selection (others stay).
    pub fn set_primary(&mut self, selection: Selection) {
        self.list[self.primary] = selection;
        self.normalize();
    }

    /// Keeps only the primary selection.
    pub fn collapse_to_primary(&mut self) {
        let primary = self.primary();
        self.list.clear();
        self.list.push(primary);
        self.primary = 0;
    }

    /// Changes every selection with `f`, then normalizes (selections that now overlap
    /// merge).
    pub fn map(&mut self, mut f: impl FnMut(Selection) -> Selection) {
        for s in &mut self.list {
            *s = f(*s);
        }
        self.normalize();
    }

    /// Index of the first selection whose range ends at or after `pos`.
    pub fn first_ending_at_or_after(&self, pos: usize) -> usize {
        self.list.partition_point(|s| s.range().end < pos)
    }

    /// Sorts and merges overlapping selections. A caret touching another selection
    /// merges into it; two non-empty selections that only touch stay separate (they are
    /// distinct occurrences, as from Select All Occurrences).
    fn normalize(&mut self) {
        if self.list.len() == 1 {
            return;
        }
        let primary = self.list[self.primary];
        let mut indexed: Vec<(Selection, bool)> = self
            .list
            .iter()
            .enumerate()
            .map(|(i, s)| (*s, i == self.primary))
            .collect();
        // Sorting is skipped when already sorted (the common case: edits keep order).
        let key = |s: &Selection| (s.range().start, s.range().end);
        if !indexed.windows(2).all(|w| key(&w[0].0) <= key(&w[1].0)) {
            indexed.sort_by_key(|(s, _)| key(s));
        }
        let mut out: Vec<Selection> = Vec::with_capacity(indexed.len());
        let mut primary_at = 0;
        let mut current_is_primary = false;
        for (s, is_primary) in indexed {
            if let Some(last) = out.last_mut() {
                let (a, b) = (last.range(), s.range());
                let overlaps = b.start < a.end
                    || (b.start == a.end && (a.is_empty() || b.is_empty()))
                    || (a.is_empty() && b.is_empty() && a.start == b.start);
                if overlaps {
                    let merged = a.start.min(b.start)..a.end.max(b.end);
                    // The merged selection keeps the primary's direction if it took part.
                    let reversed = if is_primary {
                        s.reversed()
                    } else if current_is_primary {
                        primary.reversed()
                    } else {
                        last.reversed()
                    };
                    *last = Selection::with_direction(merged, reversed);
                    if is_primary {
                        current_is_primary = true;
                        primary_at = out.len() - 1;
                    }
                    continue;
                }
            }
            out.push(s);
            current_is_primary = is_primary;
            if is_primary {
                primary_at = out.len() - 1;
            }
        }
        self.list = out;
        self.primary = primary_at;
    }
}

/// Builds one edit per selection and the selections after them, in a single pass.
///
/// `f` gets each selection (in order, with its index) and returns the range of the
/// *current* text it replaces and the new text, or `None` to leave it. A range that
/// reaches back into an earlier edit is clipped to start after it. Each selection that
/// edits ends as a caret after its new text; the others keep their place, shifted.
pub fn edit_each(
    selections: &Selections,
    mut f: impl FnMut(usize, Selection) -> Option<(Range<usize>, String)>,
) -> (Vec<Edit>, Selections) {
    edit_each_placed(selections, |i, s| {
        f(i, s).map(|(range, text)| (range, text, None))
    })
}

/// [`edit_each`], where an edit may also say where its selection goes: (anchor, head)
/// counted from the start of the edit in the new text, at most to its end. `None` puts a
/// caret after the inserted text, as [`edit_each`] does.
pub fn edit_each_placed(
    selections: &Selections,
    mut f: impl FnMut(usize, Selection) -> Option<(Range<usize>, String, Option<(usize, usize)>)>,
) -> (Vec<Edit>, Selections) {
    let mut edits: Vec<Edit> = Vec::with_capacity(selections.len());
    let mut after: Vec<Selection> = Vec::with_capacity(selections.len());
    // Chars added minus removed by the edits so far.
    let mut delta: isize = 0;
    // End of the last edit, before and after the change.
    let mut last_old_end = 0usize;
    let mut last_new_end = 0usize;
    let map = |pos: usize, delta: isize, last_old_end: usize, last_new_end: usize| {
        if pos < last_old_end {
            last_new_end
        } else {
            (pos as isize + delta).max(0) as usize
        }
    };
    for (i, s) in selections.all().iter().enumerate() {
        let edit = f(i, *s).and_then(|(range, text, placed)| {
            let start = range.start.max(last_old_end);
            (start <= range.end && !(start == range.end && text.is_empty())).then_some((
                start..range.end,
                text,
                placed,
            ))
        });
        match edit {
            Some((range, text, placed)) => {
                let inserted = text.chars().count();
                let new_start = (range.start as isize + delta).max(0) as usize;
                let caret = new_start + inserted;
                delta += inserted as isize - range.len() as isize;
                last_old_end = range.end;
                last_new_end = caret;
                after.push(match placed {
                    Some((anchor, head)) => Selection::new(
                        new_start + anchor.min(inserted),
                        new_start + head.min(inserted),
                    ),
                    None => Selection::caret(caret),
                });
                edits.push(Edit::new(range, text));
            }
            None => after.push(Selection::new(
                map(s.anchor, delta, last_old_end, last_new_end),
                map(s.head, delta, last_old_end, last_new_end),
            )),
        }
    }
    (
        edits,
        Selections::from_vec(after, selections.primary_index()),
    )
}

/// Moves every selection through `edits` (sorted, non-overlapping, ranges in the text
/// before them), like [`crate::ops::map_position`] for each end but in one linear pass:
/// selection starts and ends both rise through a normalized set.
pub fn map_through(selections: &Selections, edits: &[Edit]) -> Selections {
    struct Cursor<'a> {
        edits: &'a [Edit],
        next: usize,
        delta: isize,
    }
    impl Cursor<'_> {
        fn map(&mut self, pos: usize) -> usize {
            while let Some(e) = self.edits.get(self.next)
                && e.range.end <= pos
            {
                self.delta += e.text.chars().count() as isize - e.range.len() as isize;
                self.next += 1;
            }
            let base = match self.edits.get(self.next) {
                // Inside a replaced range: snap to its start.
                Some(e) if pos > e.range.start => e.range.start,
                _ => pos,
            };
            (base as isize + self.delta).max(0) as usize
        }
    }
    let mut starts = Cursor {
        edits,
        next: 0,
        delta: 0,
    };
    let mut ends = Cursor {
        edits,
        next: 0,
        delta: 0,
    };
    let list = selections
        .all()
        .iter()
        .map(|s| {
            let r = s.range();
            let (start, end) = (starts.map(r.start), ends.map(r.end));
            let mapped = start..end.max(start);
            Selection::with_direction(mapped, s.reversed())
        })
        .collect();
    Selections::from_vec(list, selections.primary_index())
}

/// Runs `op` (an operation from [`crate::ops`]) once for each target, as one change
/// to `rope`, calling `splice` to apply each edit (it must make the edit on the rope it
/// is given, and may do more, such as updating a syntax tree).
///
/// Targets must be sorted and far enough apart that an operation never edits the text
/// of another target: selections, or blocks of lines from [`line_groups`]. They are
/// done bottom up, so each operation sees the targets above it unmoved; their results
/// are then shifted by the size change of everything done above them. Returns the
/// selections afterwards (`primary` indexes `targets`), or `None` if nothing changed.
pub fn apply_each(
    rope: &mut Rope,
    targets: &[Selection],
    primary: usize,
    op: impl Fn(&Rope, usize, usize) -> Option<Change>,
    mut splice: impl FnMut(&mut Rope, &Edit),
) -> Option<Selections> {
    let mut changed = false;
    // Size change of everything done so far, and each result with the value it had.
    let mut total: isize = 0;
    let mut results: Vec<(Selection, isize)> = Vec::with_capacity(targets.len());
    for target in targets.iter().rev() {
        let Some(change) = op(rope, target.anchor, target.head) else {
            results.push((*target, total));
            continue;
        };
        if !change.edits.is_empty() {
            changed = true;
            let before = rope.len_chars() as isize;
            for edit in change.edits.iter().rev() {
                splice(rope, edit);
            }
            total += rope.len_chars() as isize - before;
        }
        results.push((Selection::new(change.anchor, change.head), total));
    }
    if !changed {
        return None;
    }
    let len = rope.len_chars();
    let shift = |pos: usize, at: isize| ((pos as isize + total - at).max(0) as usize).min(len);
    let list = results
        .iter()
        .rev()
        .map(|(s, at)| Selection::new(shift(s.anchor, *at), shift(s.head, *at)))
        .collect();
    Some(Selections::from_vec(list, primary))
}

/// Groups selections whose lines touch or are adjacent, for line commands (move,
/// delete, comment ...) that must act on each block of lines once. Returns each
/// group's (start, end) char span, in order. `lines_of` gives a selection's lines.
pub fn line_groups(
    selections: &Selections,
    lines_of: impl Fn(Selection) -> Range<usize>,
) -> Vec<(Range<usize>, Range<usize>)> {
    let mut groups: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for s in selections.all() {
        let lines = lines_of(*s);
        let span = s.range();
        if let Some((last_lines, last_span)) = groups.last_mut()
            && lines.start <= last_lines.end
        {
            last_lines.end = last_lines.end.max(lines.end);
            last_span.end = last_span.end.max(span.end);
            continue;
        }
        groups.push((lines, span));
    }
    groups
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(list: &[(usize, usize)], primary: usize) -> Selections {
        Selections::from_vec(
            list.iter().map(|&(a, h)| Selection::new(a, h)).collect(),
            primary,
        )
    }

    fn pairs(s: &Selections) -> Vec<(usize, usize)> {
        s.all().iter().map(|s| (s.anchor, s.head)).collect()
    }

    #[test]
    fn an_edit_can_place_its_selection_inside_its_text() {
        // Two carets type "()" with the caret between; a third types "x" as usual.
        let (edits, after) = edit_each_placed(&set(&[(1, 1), (4, 4), (6, 6)], 0), |i, s| {
            Some(match i {
                2 => (s.range(), "x".into(), None),
                _ => (s.range(), "()".into(), Some((1, 1))),
            })
        });
        assert_eq!(edits.len(), 3);
        assert_eq!(pairs(&after), [(2, 2), (7, 7), (11, 11)]);
        // A wrapped selection stays selected, backwards too; places past the text are cut.
        let (_, after) = edit_each_placed(&set(&[(3, 0)], 0), |_, s| {
            Some((s.range(), "(abc)".into(), Some((4, 99))))
        });
        assert_eq!(pairs(&after), [(4, 5)]);
    }

    #[test]
    fn normalizing_sorts_merges_and_tracks_the_primary() {
        let s = set(&[(10, 12), (0, 3), (2, 5), (20, 20), (20, 20)], 0);
        assert_eq!(pairs(&s), vec![(0, 5), (10, 12), (20, 20)]);
        assert_eq!(s.primary(), Selection::new(10, 12));
        // Merging into the primary keeps its direction.
        let s = set(&[(0, 4), (6, 2)], 1);
        assert_eq!(pairs(&s), vec![(6, 0)]);
        assert_eq!(s.primary_index(), 0);
    }

    #[test]
    fn touching_occurrences_stay_apart_but_carets_merge() {
        let s = set(&[(0, 3), (3, 6)], 0);
        assert_eq!(s.len(), 2);
        let s = set(&[(0, 3), (3, 3)], 1);
        assert_eq!(pairs(&s), vec![(0, 3)]);
    }

    #[test]
    fn typing_at_every_caret() {
        // "ab|cd|ef" with carets at 2 and 4, plus a selection 5..6 replaced.
        let s = set(&[(2, 2), (4, 4), (5, 6)], 2);
        let (edits, after) = edit_each(&s, |_, sel| Some((sel.range(), "XY".into())));
        assert_eq!(
            edits,
            vec![
                Edit::new(2..2, "XY"),
                Edit::new(4..4, "XY"),
                Edit::new(5..6, "XY")
            ]
        );
        // "abXYcdXYeXY": carets after each insertion.
        assert_eq!(pairs(&after), vec![(4, 4), (8, 8), (11, 11)]);
        assert_eq!(after.primary_index(), 2);
    }

    #[test]
    fn overlapping_deletes_are_clipped_and_untouched_carets_shift() {
        // Backspace at 5 deletes 4..5; backspace at 6 asks for 2..6 and is clipped to 5..6.
        let s = set(&[(5, 5), (6, 6), (9, 9)], 0);
        let (edits, after) = edit_each(&s, |i, sel| match i {
            0 => Some((4..5, String::new())),
            1 => Some((2..sel.head, String::new())),
            _ => None,
        });
        assert_eq!(edits, vec![Edit::new(4..5, ""), Edit::new(5..6, "")]);
        // Both carets land at 4 and merge; the third shifts back by two.
        assert_eq!(pairs(&after), vec![(4, 4), (7, 7)]);
    }

    #[test]
    fn a_caret_inside_an_earlier_edit_moves_to_its_end() {
        let s = set(&[(0, 0), (3, 3)], 0);
        let (_, after) = edit_each(&s, |i, _| (i == 0).then(|| (0..5, "z".to_string())));
        assert_eq!(pairs(&after), vec![(1, 1)]);
    }

    #[test]
    fn line_groups_join_shared_and_adjacent_lines() {
        // Each selection's "line" is its anchor / 10.
        let s = set(&[(1, 1), (5, 5), (12, 12), (31, 31)], 0);
        let groups = line_groups(&s, |sel| {
            let line = sel.anchor / 10;
            line..line + 1
        });
        assert_eq!(groups, vec![(0..2, 1..12), (3..4, 31..31)]);
    }

    #[test]
    fn the_set_is_bounded_and_keeps_its_primary() {
        let list: Vec<Selection> = (0..MAX_SELECTIONS + 5)
            .map(|i| Selection::caret(i * 2))
            .collect();
        let s = Selections::from_vec(list, MAX_SELECTIONS + 4);
        assert_eq!(s.len(), MAX_SELECTIONS);
        assert_eq!(s.primary(), Selection::caret((MAX_SELECTIONS + 4) * 2));
        let mut full = s.clone();
        assert!(!full.push(Selection::caret(1)));
    }

    #[test]
    fn removing_keeps_the_primary_pointing_at_a_selection() {
        let mut s = set(&[(0, 0), (5, 5), (9, 9)], 2);
        s.remove(0);
        assert_eq!(s.primary(), Selection::caret(9));
        s.remove(1);
        assert_eq!(s.primary(), Selection::caret(5));
        s.remove(0);
        assert_eq!(s.len(), 1);
    }

    #[test]
    fn mapping_through_edits_matches_map_position() {
        use crate::ops::map_position;
        let edits = vec![
            Edit::new(0..0, "    "),
            Edit::new(10..12, ""),
            Edit::new(20..20, "ab"),
        ];
        let s = set(&[(0, 0), (5, 11), (15, 15), (22, 20)], 1);
        let mapped = map_through(&s, &edits);
        let expected: Vec<(usize, usize)> = s
            .all()
            .iter()
            .map(|sel| {
                (
                    map_position(sel.anchor, &edits),
                    map_position(sel.head, &edits),
                )
            })
            .collect();
        assert_eq!(pairs(&mapped), expected);
        assert_eq!(mapped.primary_index(), 1);
    }

    /// Runs `op` at every target of `text` and returns the text and selections after.
    fn run(
        text: &str,
        targets: &[(usize, usize)],
        op: impl Fn(&Rope, usize, usize) -> Option<Change>,
    ) -> (String, Vec<(usize, usize)>) {
        let mut rope = Rope::from_str(text);
        let targets: Vec<Selection> = targets.iter().map(|&(a, h)| Selection::new(a, h)).collect();
        let sels = apply_each(&mut rope, &targets, 0, op, |rope, e| {
            rope.remove(e.range.clone());
            rope.insert(e.range.start, &e.text);
        })
        .expect("something changed");
        (rope.to_string(), pairs(&sels))
    }

    #[test]
    fn line_commands_run_once_per_block_of_lines() {
        use crate::ops;
        let text = "a\nb\nc\nd\ne\n";
        // Blocks: line 1 (b) and line 3 (d). Moving each up swaps it with the line above.
        let (out, sels) = run(text, &[(2, 2), (6, 6)], |r, a, h| {
            ops::move_lines(r, a, h, true)
        });
        assert_eq!(out, "b\na\nd\nc\ne\n");
        assert_eq!(sels, vec![(0, 0), (4, 4)]);
        // Deleting both lines shifts the lower cursor by the upper deletion.
        let (out, sels) = run(text, &[(2, 2), (6, 6)], |r, a, h| {
            Some(ops::delete_lines(r, a, h))
        });
        assert_eq!(out, "a\nc\ne\n");
        assert_eq!(sels, vec![(2, 2), (4, 4)]);
    }

    #[test]
    fn selection_commands_run_at_each_selection() {
        use crate::ops::{self, Case};
        let text = "foo bar baz";
        let (out, sels) = run(text, &[(0, 3), (8, 11)], |r, a, h| {
            ops::transform_case(r, a, h, Case::Upper)
        });
        assert_eq!(out, "FOO bar BAZ");
        assert_eq!(sels, vec![(0, 3), (8, 11)]);
        // Growing edits above shift the selections below.
        let (out, sels) = run(text, &[(0, 3), (8, 11)], |r, a, h| {
            Some(ops::duplicate_selection(r, a, h))
        });
        assert_eq!(out, "foofoo bar bazbaz");
        assert_eq!(sels.len(), 2);
        assert_eq!(
            &out[sels[1].0.min(sels[1].1)..sels[1].0.max(sels[1].1)],
            "baz"
        );
    }

    #[test]
    fn nothing_to_do_changes_nothing() {
        let mut rope = Rope::from_str("abc");
        let targets = [Selection::caret(1)];
        let out = apply_each(
            &mut rope,
            &targets,
            0,
            |_, _, _| None,
            |_, _| unreachable!(),
        );
        assert!(out.is_none());
    }
}
