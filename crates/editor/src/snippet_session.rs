//! Filling in a snippet: Tab goes to its next place, Shift+Tab back, Escape ends it.
//!
//! Places that repeat each other are selected together, so the multiple cursors the
//! editor has anyway keep them the same. The places move along with every edit.

use std::ops::Range;

use gpui::{Context, Window};
use text::Indent;
use text::ops::Edit;
use text::snippet::{Snippet, Stop};
use text::{Selection, Selections};

use crate::editor::Editor;

/// The places of an inserted snippet, in the document's current text.
#[derive(Debug, PartialEq)]
pub(crate) struct Session {
    stops: Vec<Stop>,
    current: usize,
}

impl Session {
    /// A session over `snippet`, inserted at each of `starts`. `None` when there is
    /// nothing to fill in.
    pub fn new(snippet: &Snippet, starts: &[usize]) -> Option<Self> {
        if snippet.stops.len() < 2 {
            return None;
        }
        Some(Self {
            stops: snippet.stops.iter().map(|s| placed(s, starts)).collect(),
            current: 0,
        })
    }

    /// Moves the places through `edits` (each in the text left by the ones before).
    pub fn edited(&mut self, edits: &[Edit]) {
        // Typing at the edge of the current place, or of one around it, goes into it.
        let growing: Vec<bool> = (0..self.stops.len())
            .map(|i| i == self.current || self.stops[self.current].within.contains(&i))
            .collect();
        for edit in edits {
            let (from, to) = (edit.range.start, edit.range.end);
            let added = edit.text.chars().count();
            for (stop, grows) in self.stops.iter_mut().zip(&growing) {
                for range in &mut stop.ranges {
                    *range = if *grows && range.start <= from && to <= range.end {
                        range.start..range.end - (to - from) + added
                    } else if to <= range.start {
                        range.start - (to - from) + added..range.end - (to - from) + added
                    } else if from >= range.end {
                        range.clone()
                    } else {
                        // The edit cuts into it: what is left lies outside the edit.
                        let start = if range.start < from {
                            range.start
                        } else {
                            from + added
                        };
                        let end = if range.end > to {
                            range.end - (to - from) + added
                        } else {
                            from
                        };
                        start..end.max(start)
                    };
                }
            }
        }
    }

    /// Goes to the next or previous place and gives its ranges.
    fn go(&mut self, forward: bool) -> Option<&[Range<usize>]> {
        self.current = if forward {
            self.current + 1
        } else {
            self.current.checked_sub(1)?
        };
        self.stops.get(self.current).map(|s| s.ranges.as_slice())
    }

    fn at_last(&self) -> bool {
        self.current + 1 >= self.stops.len()
    }

    /// Whether every cursor is still in the current place.
    fn holds(&self, sels: &Selections) -> bool {
        let Some(stop) = self.stops.get(self.current) else {
            return false;
        };
        (sels.all().iter()).all(|s| {
            (stop.ranges.iter()).any(|r| r.start <= s.range().start && s.range().end <= r.end)
        })
    }
}

fn placed(stop: &Stop, starts: &[usize]) -> Stop {
    Stop {
        ranges: starts
            .iter()
            .flat_map(|at| stop.ranges.iter().map(move |r| r.start + at..r.end + at))
            .collect(),
        within: stop.within.clone(),
    }
}

fn selecting(ranges: &[Range<usize>]) -> Selections {
    Selections::from_vec(
        (ranges.iter())
            .map(|r| Selection::new(r.start, r.end))
            .collect(),
        0,
    )
}

/// The selections right after inserting `snippet` at each of `starts`.
pub(crate) fn first_selections(snippet: &Snippet, starts: &[usize]) -> Selections {
    match snippet.stops.first() {
        Some(stop) => selecting(&placed(stop, starts).ranges),
        None => Selections::default(),
    }
}

/// `source` with the indentation of the line it goes to (`indent`) on every further
/// line, and each tab as one level of `style`.
pub(crate) fn indented(source: &str, indent: &str, style: Indent) -> String {
    source
        .replace("\r\n", "\n")
        .replace('\t', &style.unit())
        .replace('\n', &format!("\n{indent}"))
}

impl Editor {
    /// Tab or Shift+Tab: selects the next or previous place of the snippet being filled
    /// in. `false` when there is none (the key then does its usual job).
    pub(crate) fn snippet_go(
        &mut self,
        forward: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut session) = self.snippet.take() else {
            return false;
        };
        let Some(ranges) = session.go(forward) else {
            // Before the first place: stay there.
            self.snippet = Some(session);
            return true;
        };
        let len = self.rope.len_chars();
        let mut sels = selecting(ranges);
        sels.map(|s| s.clamped(len));
        self.set_selections(sels, window, cx);
        // The last place is where the snippet ends.
        self.snippet = (!session.at_last()).then_some(session);
        true
    }

    /// After the cursors moved: leaving the place ends the snippet.
    pub(crate) fn snippet_after_move(&mut self) {
        if (self.snippet.as_ref()).is_some_and(|session| !session.holds(&self.sels)) {
            self.snippet = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(source: &str, starts: &[usize]) -> (Snippet, Session) {
        let snippet = Snippet::parse(source, &|_| None);
        let session = Session::new(&snippet, starts).unwrap();
        (snippet, session)
    }

    fn ranges(session: &Session) -> Vec<Vec<Range<usize>>> {
        session.stops.iter().map(|s| s.ranges.clone()).collect()
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn places_follow_what_is_typed() {
        // "f(a, b)" at 10.
        let (_, mut s) = session("f(${1:a}, ${2:b})$0", &[10]);
        assert_eq!(ranges(&s), [vec![12..13], vec![15..16], vec![17..17]]);
        // The first is typed over, letter by letter.
        s.edited(&[Edit::new(12..13, "x")]);
        s.edited(&[Edit::new(13..13, "yz")]);
        assert_eq!(ranges(&s), [vec![12..15], vec![17..18], vec![19..19]]);
        // All of it deleted, and typed again.
        s.edited(&[Edit::new(12..15, "")]);
        s.edited(&[Edit::new(12..12, "q")]);
        assert_eq!(ranges(&s), [vec![12..13], vec![15..16], vec![17..17]]);
        // An import added at the top.
        s.edited(&[Edit::new(0..0, "use x;\n")]);
        assert_eq!(s.go(true).unwrap(), [22..23]);
        assert!(!s.at_last());
        assert_eq!(s.go(true).unwrap(), [24..24]);
        assert!(s.at_last());
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn a_place_around_the_current_one_grows_with_it() {
        let (_, mut s) = session("${1:a ${2:b}}", &[0]);
        s.go(true);
        s.edited(&[Edit::new(2..3, "long")]);
        assert_eq!(ranges(&s), [vec![0..6], vec![2..6], vec![6..6]]);
        // The other way round, typing over the outer one empties the inner one.
        s.go(false);
        s.edited(&[Edit::new(0..6, "z")]);
        assert_eq!(ranges(&s)[0], [0..1]);
        assert!(ranges(&s)[1][0].is_empty());
    }

    #[test]
    fn repeats_and_several_cursors_are_filled_in_together() {
        let (snippet, mut s) = session("$1=$1;", &[0, 10]);
        assert_eq!(ranges(&s)[0], [0..0, 1..1, 10..10, 11..11]);
        assert_eq!(first_selections(&snippet, &[0, 10]).all().len(), 4);
        // Typed at all four, last first.
        let typed = [11, 10, 1, 0].map(|at| Edit::new(at..at, "ab"));
        s.edited(&typed);
        assert_eq!(ranges(&s)[0], [0..2, 3..5, 14..16, 17..19]);
    }

    #[test]
    fn leaving_the_place_is_noticed() {
        let (_, s) = session("f($1, $2)", &[0]);
        let at = |n| Selections::single(Selection::caret(n));
        assert!(s.holds(&at(2)));
        assert!(!s.holds(&at(4)));
        // Nothing to fill in: no session.
        assert_eq!(
            Session::new(&Snippet::parse("f()$0", &|_| None), &[0]),
            None
        );
        assert_eq!(
            indented("a {\n\tb\r\n}", "  ", Indent::default()),
            "a {\n      b\n  }"
        );
    }
}
