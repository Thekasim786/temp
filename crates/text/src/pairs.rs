//! Brackets and quotes that close themselves, as VS Code does by default: typing `(`
//! writes `()` with the cursor between, typing `)` before such a `)` steps over it,
//! Backspace between an empty pair takes both, and typing `(` with text selected puts
//! the text between the two.
//!
//! Pure functions over one cursor; the editor applies them to each cursor and keeps the
//! list of closing characters it wrote itself ([`map_through`]), which decides what
//! "auto" means for stepping over and deleting.

use std::ops::Range;

use ropey::Rope;

use crate::ops::Edit;
use crate::selection::Selection;

/// The pairs when a language names none: brackets and both common quotes.
pub const DEFAULT_PAIRS: &[(char, char)] =
    &[('(', ')'), ('[', ']'), ('{', '}'), ('"', '"'), ('\'', '\'')];

/// Most closing characters the editor remembers having written.
pub const MAX_AUTO_CLOSED: usize = 64;

/// When a bracket or a quote closes itself (VS Code's `editor.autoClosingBrackets` and
/// `editor.autoClosingQuotes`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoClose {
    Always,
    /// When the language has the pair, and before white space or a closing character.
    #[default]
    LanguageDefined,
    /// Before white space only.
    BeforeWhitespace,
    Never,
}

/// Which pairs wrap a selection (`editor.autoSurround`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Surround {
    #[default]
    LanguageDefined,
    Brackets,
    Quotes,
    Never,
}

/// Stepping over a closing character, and deleting an empty pair
/// (`editor.autoClosingOvertype`, `editor.autoClosingDelete`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Overtype {
    Always,
    /// Only one the editor wrote itself.
    #[default]
    Auto,
    Never,
}

impl AutoClose {
    /// VS Code's setting values; anything else is the default.
    pub fn parse(value: &str) -> Self {
        match value {
            "always" => Self::Always,
            "beforeWhitespace" => Self::BeforeWhitespace,
            "never" => Self::Never,
            _ => Self::LanguageDefined,
        }
    }
}

impl Surround {
    pub fn parse(value: &str) -> Self {
        match value {
            "brackets" => Self::Brackets,
            "quotes" => Self::Quotes,
            "never" => Self::Never,
            _ => Self::LanguageDefined,
        }
    }
}

impl Overtype {
    pub fn parse(value: &str) -> Self {
        match value {
            "always" => Self::Always,
            "never" => Self::Never,
            _ => Self::Auto,
        }
    }

    fn allows(self, written_by_us: bool) -> bool {
        match self {
            Self::Always => true,
            Self::Auto => written_by_us,
            Self::Never => false,
        }
    }
}

/// The user's choices, from the settings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PairSettings {
    pub brackets: AutoClose,
    pub quotes: AutoClose,
    pub surround: Surround,
    pub overtype: Overtype,
    pub delete: Overtype,
}

/// What typing one character at one cursor does instead of inserting it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Typed {
    pub range: Range<usize>,
    pub text: String,
    /// The selection after it, from the start of `range` in the new text: (anchor, head).
    pub selection: (usize, usize),
    /// Where a closing character the editor wrote now is, in the new text, if it wrote one.
    pub closed_at: Option<usize>,
}

/// What typing `typed` at `selection` does, if it is a bracket or a quote that pairs:
/// `None` means insert it as usual. `written_by_us` says whether the closing character at
/// a position is one the editor wrote itself.
pub fn on_type(
    rope: &Rope,
    selection: Selection,
    typed: char,
    pairs: &[(char, char)],
    settings: PairSettings,
    written_by_us: impl Fn(usize) -> bool,
) -> Option<Typed> {
    let len = rope.len_chars();
    let at = |i: usize| (i < len).then(|| rope.char(i));
    let quote = |c: char| pairs.iter().any(|&(open, close)| open == c && close == c);
    let auto_close = |c: char| {
        if quote(c) {
            settings.quotes
        } else {
            settings.brackets
        }
    };

    if !selection.is_empty() {
        let &(open, close) = pairs.iter().find(|&&(open, _)| open == typed)?;
        let wraps = match settings.surround {
            Surround::LanguageDefined => true,
            Surround::Brackets => !quote(open),
            Surround::Quotes => quote(open),
            Surround::Never => false,
        };
        if !wraps {
            return None;
        }
        let range = selection.range();
        let inner = rope.slice(range.clone()).to_string();
        let count = range.len();
        let forward = selection.head >= selection.anchor;
        return Some(Typed {
            range,
            text: format!("{open}{inner}{close}"),
            selection: if forward {
                (1, 1 + count)
            } else {
                (1 + count, 1)
            },
            closed_at: None,
        });
    }

    let pos = selection.head;
    // Stepping over a closing character that is already there.
    let closes = pairs.iter().any(|&(_, close)| close == typed);
    if closes && at(pos) == Some(typed) && settings.overtype.allows(written_by_us(pos)) {
        return Some(Typed {
            range: pos..pos + 1,
            text: typed.to_string(),
            selection: (1, 1),
            closed_at: None,
        });
    }

    let &(open, close) = pairs.iter().find(|&&(open, _)| open == typed)?;
    let next = at(pos);
    let before_space = next.is_none_or(char::is_whitespace);
    let allowed = match auto_close(open) {
        AutoClose::Always => true,
        AutoClose::LanguageDefined => before_space || next.is_some_and(closes_before),
        AutoClose::BeforeWhitespace => before_space,
        AutoClose::Never => false,
    };
    if !allowed {
        return None;
    }
    if quote(open) {
        let prev = pos.checked_sub(1).and_then(at);
        // `don't`, `a\"`, or right after the same quote: an ordinary character.
        if prev.is_some_and(|p| p.is_alphanumeric() || p == '_' || p == '\\' || p == open) {
            return None;
        }
    }
    Some(Typed {
        range: pos..pos,
        text: format!("{open}{close}"),
        selection: (1, 1),
        closed_at: Some(1),
    })
}

/// Characters a bracket may close itself before, besides white space.
fn closes_before(c: char) -> bool {
    matches!(c, ';' | ':' | '.' | ',' | '=' | '}' | ']' | ')' | '>' | '`')
}

/// What Backspace at `selection` deletes instead of one character: both halves of an empty
/// pair, `(|)`.
pub fn on_backspace(
    rope: &Rope,
    selection: Selection,
    pairs: &[(char, char)],
    settings: PairSettings,
    written_by_us: impl Fn(usize) -> bool,
) -> Option<Range<usize>> {
    let pos = selection.head;
    if !selection.is_empty() || pos == 0 || pos >= rope.len_chars() {
        return None;
    }
    let (prev, next) = (rope.char(pos - 1), rope.char(pos));
    let pair = pairs
        .iter()
        .any(|&(open, close)| open == prev && close == next);
    (pair && settings.delete.allows(written_by_us(pos))).then(|| pos - 1..pos + 1)
}

/// Moves remembered positions through `edits` (sorted, in old-text positions); a position
/// an edit replaced is forgotten.
pub fn map_through(positions: &mut Vec<usize>, edits: &[Edit]) {
    positions.retain_mut(|pos| {
        let mut delta: isize = 0;
        for edit in edits {
            let range = &edit.range;
            if range.end <= *pos && !(range.is_empty() && range.start == *pos) {
                delta += edit.text.chars().count() as isize - range.len() as isize;
            } else if range.start <= *pos && *pos < range.end {
                return false;
            } else if range.start == *pos && range.is_empty() {
                // Text typed right before it pushes it along.
                delta += edit.text.chars().count() as isize;
            } else {
                break;
            }
        }
        *pos = (*pos as isize + delta).max(0) as usize;
        true
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(text: &str, at: usize, c: char) -> Option<(String, (usize, usize))> {
        typed_with(
            text,
            Selection::caret(at),
            c,
            PairSettings::default(),
            |_| true,
        )
    }

    fn typed_with(
        text: &str,
        selection: Selection,
        c: char,
        settings: PairSettings,
        ours: impl Fn(usize) -> bool,
    ) -> Option<(String, (usize, usize))> {
        let rope = Rope::from(text);
        let done = on_type(&rope, selection, c, DEFAULT_PAIRS, settings, ours)?;
        let mut after = rope.clone();
        after.remove(done.range.clone());
        after.insert(done.range.start, &done.text);
        let start = done.range.start;
        Some((
            after.to_string(),
            (start + done.selection.0, start + done.selection.1),
        ))
    }

    #[test]
    fn a_bracket_closes_itself_where_code_may_follow() {
        assert_eq!(typed("f", 1, '('), Some(("f()".into(), (2, 2))));
        assert_eq!(typed("f;", 1, '('), Some(("f();".into(), (2, 2))));
        assert_eq!(typed(" x", 0, '['), Some(("[] x".into(), (1, 1))));
        // Before a word: just the bracket.
        assert_eq!(typed("x", 0, '['), None);
    }

    #[test]
    fn a_quote_does_not_close_inside_a_word() {
        assert_eq!(typed("don", 3, '\''), None);
        assert_eq!(typed("a = ", 4, '"'), Some(("a = \"\"".into(), (5, 5))));
        assert_eq!(typed("\\", 1, '"'), None);
    }

    #[test]
    fn a_closing_character_is_stepped_over_when_the_editor_wrote_it() {
        let ours = |_: usize| true;
        let theirs = |_: usize| false;
        let set = PairSettings::default();
        let step = typed_with("f()", Selection::caret(2), ')', set, ours);
        assert_eq!(step, Some(("f()".into(), (3, 3))));
        // One the user wrote is typed as usual (auto), unless the setting says always.
        assert_eq!(
            typed_with("f()", Selection::caret(2), ')', set, theirs),
            None
        );
        let always = PairSettings {
            overtype: Overtype::Always,
            ..set
        };
        assert!(typed_with("f()", Selection::caret(2), ')', always, theirs).is_some());
        // Quotes too: the second one steps over.
        assert_eq!(
            typed_with("\"\"", Selection::caret(1), '"', set, ours),
            Some(("\"\"".into(), (2, 2)))
        );
    }

    #[test]
    fn a_selection_is_wrapped_and_stays_selected() {
        let set = PairSettings::default();
        let forward = typed_with("abc", Selection::new(0, 3), '(', set, |_| false);
        assert_eq!(forward, Some(("(abc)".into(), (1, 4))));
        let backward = typed_with("abc", Selection::new(3, 0), '"', set, |_| false);
        assert_eq!(backward, Some(("\"abc\"".into(), (4, 1))));
        let brackets = PairSettings {
            surround: Surround::Brackets,
            ..set
        };
        assert_eq!(
            typed_with("abc", Selection::new(0, 3), '"', brackets, |_| false),
            None
        );
        // A character that pairs with nothing replaces the selection as usual.
        assert_eq!(
            typed_with("abc", Selection::new(0, 3), 'x', set, |_| false),
            None
        );
    }

    #[test]
    fn settings_can_turn_each_part_off() {
        let never = PairSettings {
            brackets: AutoClose::Never,
            quotes: AutoClose::Never,
            ..PairSettings::default()
        };
        assert_eq!(
            typed_with("", Selection::caret(0), '(', never, |_| true),
            None
        );
        assert_eq!(
            typed_with("", Selection::caret(0), '"', never, |_| true),
            None
        );
        let always = PairSettings {
            brackets: AutoClose::Always,
            ..PairSettings::default()
        };
        assert!(typed_with("x", Selection::caret(0), '(', always, |_| true).is_some());
        let space = PairSettings {
            brackets: AutoClose::BeforeWhitespace,
            ..PairSettings::default()
        };
        assert_eq!(
            typed_with("f;", Selection::caret(1), '(', space, |_| true),
            None
        );
        assert_eq!(
            AutoClose::parse("beforeWhitespace"),
            AutoClose::BeforeWhitespace
        );
        assert_eq!(AutoClose::parse("odd"), AutoClose::LanguageDefined);
    }

    #[test]
    fn backspace_takes_an_empty_pair() {
        let rope = Rope::from("f()");
        let set = PairSettings::default();
        assert_eq!(
            on_backspace(&rope, Selection::caret(2), DEFAULT_PAIRS, set, |_| true),
            Some(1..3)
        );
        assert_eq!(
            on_backspace(&rope, Selection::caret(2), DEFAULT_PAIRS, set, |_| false),
            None
        );
        assert_eq!(
            on_backspace(&rope, Selection::caret(3), DEFAULT_PAIRS, set, |_| true),
            None
        );
        assert_eq!(
            on_backspace(
                &Rope::from("(x)"),
                Selection::caret(1),
                DEFAULT_PAIRS,
                set,
                |_| true
            ),
            None
        );
    }

    #[test]
    fn remembered_positions_follow_the_text() {
        let mut at = vec![5, 10];
        // Two characters typed before both, then the one at 10 replaced.
        map_through(&mut at, &[Edit::new(1..1, "ab")]);
        assert_eq!(at, [7, 12]);
        map_through(&mut at, &[Edit::new(11..13, "")]);
        assert_eq!(at, [7]);
        // Typed right at it: pushed along (the cursor sits before a closing character).
        map_through(&mut at, &[Edit::new(7..7, "x")]);
        assert_eq!(at, [8]);
    }
}
