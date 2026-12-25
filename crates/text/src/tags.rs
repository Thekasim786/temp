//! Pairs of tags in HTML, XML and JSX, to rename both when one is edited.
//!
//! This looks at the text only, not at a syntax tree: it has to work for every language
//! that has tags, and while the file is half written. Where the text is not clear there
//! is no pair, and then nothing but the user's own edit happens.

use std::ops::Range;

use ropey::Rope;

use crate::ops::{Edit, map_position};

/// Chars looked at on either side of a tag.
const REACH: usize = 100_000;
const MAX_NAME: usize = 200;
const MAX_TAG: usize = 20_000;
/// Chars read in all to find where tags end, so that a file full of "<a {" can't make each
/// key slow.
const BUDGET: usize = 1_000_000;

fn in_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | ':')
}

struct Tag {
    /// Where its name is. Empty for "<>" and "</>".
    name: Range<usize>,
    closing: bool,
    /// "<br/>"
    alone: bool,
    end: usize,
}

/// The next tag in `text` that starts at `from` or later.
fn next_tag(text: &[char], from: usize, budget: &mut usize) -> Option<Tag> {
    let mut i = from;
    loop {
        i += text.get(i..)?.iter().position(|c| *c == '<')?;
        if text[i..].starts_with(&['<', '!', '-', '-']) {
            i += 4;
            i += text[i..].windows(3).position(|w| w == ['-', '-', '>'])? + 3;
            continue;
        }
        if let Some(tag) = tag_at(text, i, budget) {
            return Some(tag);
        }
        i += 1;
    }
}

/// The tag that starts with the "<" at `at`, if it is one.
fn tag_at(text: &[char], at: usize, budget: &mut usize) -> Option<Tag> {
    let closing = text.get(at + 1) == Some(&'/');
    let start = at + 1 + usize::from(closing);
    let name = start..start + text[start..].iter().take_while(|c| in_name(**c)).count();
    if !name.is_empty() && !(text[start].is_alphabetic() || text[start] == '_') {
        return None;
    }
    let (mut depth, mut quote) = (0usize, None);
    for (i, &c) in text.iter().enumerate().skip(name.end).take(MAX_TAG) {
        *budget = budget.checked_sub(1)?;
        match (quote, c) {
            (Some(q), _) => {
                if c == q {
                    quote = None;
                }
            }
            (None, '>') if depth == 0 => {
                return Some(Tag {
                    alone: !closing && text[i - 1] == '/',
                    name,
                    closing,
                    end: i + 1,
                });
            }
            // "a < b", or a tag that is being written.
            (None, '<') if depth == 0 => return None,
            _ if name.is_empty() => return None,
            (None, '"' | '\'' | '`') => quote = Some(c),
            (None, '{') => depth += 1,
            (None, '}') => depth = depth.checked_sub(1)?,
            _ => {}
        }
    }
    None
}

/// The tags from `from` on, without what is in scripts and style sheets.
fn tags(text: &[char], from: usize) -> impl Iterator<Item = Tag> {
    let (mut at, mut budget) = (from, BUDGET);
    std::iter::from_fn(move || {
        let tag = next_tag(text, at, &mut budget)?;
        at = tag.end;
        let name = &text[tag.name.clone()];
        let raw = ["script", "style"]
            .iter()
            .any(|n| name.iter().copied().eq(n.chars()));
        if raw && !tag.closing && !tag.alone {
            let close: Vec<char> = ['<', '/'].iter().chain(name).copied().collect();
            let rest = &text[at..];
            at += (rest.windows(close.len()).position(|w| w == close)).unwrap_or(rest.len());
        }
        Some(tag)
    })
}

/// The name of the tag that `range` is in, and that of the tag it belongs to.
fn pair(rope: &Rope, range: &Range<usize>) -> Option<(Range<usize>, Range<usize>)> {
    if range.len() > MAX_NAME || !rope.slice(range.clone()).chars().all(in_name) {
        return None;
    }
    let left = rope.chars_at(range.start).reversed();
    let right = rope.chars_at(range.end);
    let start = range.start - left.take(MAX_NAME).take_while(|c| in_name(*c)).count();
    let end = range.end + right.take(MAX_NAME).take_while(|c| in_name(*c)).count();
    let before = |n: usize| start.checked_sub(n).map(|i| rope.char(i));
    let closing = match before(1)? {
        '<' => false,
        '/' if before(2) == Some('<') => true,
        _ => return None,
    };
    let from = if closing {
        start.saturating_sub(REACH)
    } else {
        start - 1
    };
    let text: Vec<char> = (rope.chars_at(from))
        .take(if closing {
            end - from + MAX_NAME
        } else {
            REACH
        })
        .collect();
    let here = start - from..end - from;
    let place = |r: &Range<usize>| r.start + from..r.end + from;
    let same = |tag: &Tag| !tag.alone && text[tag.name.clone()] == text[here.clone()];
    if closing {
        let mut open = Vec::new();
        for tag in tags(&text, 0).filter(same) {
            if tag.name == here {
                return Some((start..end, place(&open.pop()?)));
            } else if tag.closing {
                open.pop();
            } else {
                open.push(tag.name);
            }
        }
        return None;
    }
    let mut depth = 0;
    let mut all = tags(&text, 0).peekable();
    // The tag itself, or there is none here yet.
    (all.peek()).filter(|tag| tag.name == here && !tag.alone)?;
    for tag in all.filter(same) {
        if !tag.closing {
            depth += 1;
        } else if depth > 1 {
            depth -= 1;
        } else {
            return Some((start..end, place(&tag.name)));
        }
    }
    None
}

/// The edits that keep the other tags of the pairs named alike when `edits` (sorted, in
/// `rope`) change names of tags. Sorted, in `rope` too, and apart from `edits`.
pub fn mirrored(rope: &Rope, edits: &[Edit]) -> Vec<Edit> {
    let mut found: Vec<(Range<usize>, Edit)> = Vec::new();
    // Few: each one looks through the text.
    if edits.len() > 16 {
        return Vec::new();
    }
    for edit in edits {
        if !edit.text.chars().all(in_name) {
            continue;
        }
        let Some((here, other)) = pair(rope, &edit.range) else {
            continue;
        };
        let start = other.start + (edit.range.start - here.start);
        let mirror = Edit::new(start..start + edit.range.len(), edit.text.clone());
        found.push((other, mirror));
    }
    // Not where the user is typing as well, with a second cursor.
    let touched = |name: &Range<usize>| {
        (edits.iter()).any(|e| e.range.start <= name.end && e.range.end >= name.start)
    };
    let mut out: Vec<Edit> = (found.into_iter())
        .filter(|(name, _)| !touched(name))
        .map(|(_, edit)| edit)
        .collect();
    out.sort_by_key(|e| e.range.start);
    out.dedup_by_key(|e| e.range.start);
    out
}

/// `later` (sorted, apart from `edits`, both in the same text) as edits of the text that
/// `edits` leave.
pub fn after(later: &[Edit], edits: &[Edit]) -> Vec<Edit> {
    later
        .iter()
        .map(|e| {
            let start = map_position(e.range.start, edits);
            Edit::new(start..start + e.range.len(), e.text.clone())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::apply;

    /// Types `text` over the part of `marked` between two "|", or at the only one.
    fn typed(marked: &str, text: &str) -> String {
        let start = marked.chars().position(|c| c == '|').unwrap();
        let plain = marked.replace('|', "");
        let end = start
            + marked
                .split('|')
                .nth(1)
                .filter(|_| marked.matches('|').count() == 2)
                .map_or(0, |s| s.chars().count());
        let rope = Rope::from_str(&plain);
        let edits = [Edit::new(start..end, text)];
        let mirrored = mirrored(&rope, &edits);
        apply(&apply(&rope, &edits), &after(&mirrored, &edits)).to_string()
    }

    #[test]
    fn both_tags_get_the_new_name() {
        for (before, text, result) in [
            ("<di|v>é</div>", "x", "<dixv>é</dixv>"),
            ("<div>é</div|>", "x", "<divx>é</divx>"),
            ("<|div|>a</div>", "p", "<p>a</p>"),
            ("<|div|>a</div>", "", "<>a</>"),
            ("<|>a</>", "p", "<p>a</p>"),
            // The right one of several.
            (
                "<a|><a>1</a><a/></a><a></a>",
                "b",
                "<ab><a>1</a><a/></ab><a></a>",
            ),
            (
                "<a><a>1</a><a/></a|><a></a>",
                "b",
                "<ab><a>1</a><a/></ab><a></a>",
            ),
            // ">" and tags in attributes, comments and scripts do not count.
            (
                "<a| x=\">\" y={() => <a>b</a>}></a>",
                "b",
                "<ab x=\">\" y={() => <a>b</a>}></ab>",
            ),
            (
                "<a|><!-- </a> --><script>'</a>'</script></a>",
                "b",
                "<ab><!-- </a> --><script>'</a>'</script></ab>",
            ),
            (
                "<My.Tag| on={{a: 1}}>\n</My.Tag>",
                "s",
                "<My.Tags on={{a: 1}}>\n</My.Tags>",
            ),
        ] {
            assert_eq!(typed(before, text), result, "{before}");
        }
    }

    #[test]
    fn anything_else_is_left_alone() {
        for (before, text) in [
            ("<div|></div>", " "),
            ("<div |></div>", "x"),
            ("<div>di|v</div>", "x"),
            ("<br|><p></p>", "x"),
            ("<br|/></br>", "x"),
            ("a<b| && c>d", "x"),
            ("let a: Vec<T|> = 1;", "x"),
            ("<di|v\n<p></div>", "x"),
            ("</div|>", "x"),
            ("|", "x"),
            ("<|", "x"),
            ("</|", "x"),
            ("<a}|></a>", "x"),
            ("<div|>", "x"),
        ] {
            assert_eq!(
                typed(before, text),
                before.replacen('|', text, 1),
                "{before}"
            );
        }
    }

    #[test]
    fn two_cursors_in_a_pair_type_once_each() {
        let rope = Rope::from_str("<a></a><b></b>");
        let edits = [Edit::new(2..2, "x"), Edit::new(6..6, "x")];
        assert!(mirrored(&rope, &edits).is_empty());
        let edits = [Edit::new(2..2, "x"), Edit::new(9..9, "x")];
        let all = apply(
            &apply(&rope, &edits),
            &after(&mirrored(&rope, &edits), &edits),
        );
        assert_eq!(all, "<ax></ax><bx></bx>");
    }

    #[test]
    fn a_large_or_odd_file_is_no_problem() {
        let started = std::time::Instant::now();
        for text in [
            "<".repeat(300_000),
            "<a ".repeat(100_000),
            "<a>".repeat(100_000),
            "<a {".repeat(100_000),
        ] {
            let rope = Rope::from_str(&text);
            for at in [1, 2, rope.len_chars() / 2, rope.len_chars()] {
                mirrored(&rope, &[Edit::new(at..at, "x")]);
            }
        }
        assert!(started.elapsed().as_secs() < 5);
    }
}
