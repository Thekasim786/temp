//! Regular-expression find and replace inside one open document (a rope), for the
//! editor's find bar. The rope is searched where it lies, line by line, without copying
//! the document; only patterns that can match across lines see the whole text at once.

use std::borrow::Cow;
use std::ops::Range;

use regex::Captures;
use text::Rope;

use crate::Matcher;

/// Whether a regular expression may match across line breaks: it mentions `\n` or
/// `\r` (also as a code, `\x0a` or `\u{a}`), a class that includes them (`\s`, `\W`,
/// `\D`), or lets `.` match them (the `s` flag, as in `(?s)` or `(?is:...)`). A negated
/// set (`[^"]`) is searched line by line, so `"[^"]*"` stays fast; to match across lines
/// with one, add `\n` to it.
pub fn spans_lines(pattern: &str) -> bool {
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\n' | '\r' => return true,
            '\\' => {
                if matches!(chars.next(), Some('n' | 'r' | 's' | 'W' | 'D' | 'x' | 'u')) {
                    return true;
                }
            }
            // Flags: `(?flags)` or `(?flags:...)`; a `-` turns the ones after it off.
            '(' if chars.peek() == Some(&'?') => {
                chars.next();
                let mut on = true;
                while let Some(&flag) = chars.peek() {
                    match flag {
                        's' if on => return true,
                        '-' => on = false,
                        flag if flag.is_ascii_alphabetic() => {}
                        _ => break,
                    }
                    chars.next();
                }
            }
            _ => {}
        }
    }
    false
}

/// The text of a line without its line break.
fn without_break(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix(['\n', '\r', '\u{85}', '\u{2028}', '\u{2029}']))
        .unwrap_or(line)
}

/// Calls `f(start, text)` for each piece of `rope` the matcher runs on, `start` being
/// the char where `text` begins: each line of `lines` without its break, or the whole
/// text for patterns that span lines. Stops when `f` returns false.
fn pieces(
    rope: &Rope,
    matcher: &Matcher,
    lines: Range<usize>,
    mut f: impl FnMut(usize, &str) -> bool,
) {
    if matcher.spans_lines {
        f(0, &rope.to_string());
        return;
    }
    let first = lines.start.min(rope.len_lines());
    let mut start = rope.line_to_char(first);
    for line in rope.lines_at(first).take(lines.len()) {
        let len = line.len_chars();
        let text: Cow<str> = line.into();
        if !f(start, without_break(&text)) {
            return;
        }
        start += len;
    }
}

/// Converts the byte offsets of matches in one piece to chars, counting only the text
/// between consecutive matches (so many matches on one long line stay linear).
struct CharCounter<'a> {
    text: &'a str,
    byte: usize,
    char: usize,
}

impl<'a> CharCounter<'a> {
    fn new(text: &'a str, start: usize) -> Self {
        Self {
            text,
            byte: 0,
            char: start,
        }
    }

    fn range(&mut self, bytes: Range<usize>) -> Range<usize> {
        self.char += self.text[self.byte..bytes.start].chars().count();
        self.byte = bytes.start;
        self.char..self.char + self.text[bytes].chars().count()
    }
}

/// Matches of `matcher` in `rope`, as sorted char ranges, at most `limit`. With a
/// `scope` (sorted, non-overlapping char ranges: Find in Selection) only matches lying
/// wholly inside one of its ranges count. Empty matches (a bare `^`) are skipped.
pub fn find_in_rope(
    rope: &Rope,
    matcher: &Matcher,
    scope: Option<&[Range<usize>]>,
    limit: usize,
) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    if limit == 0 {
        return out;
    }
    let all_lines = 0..rope.len_lines();
    match scope {
        None => pieces(rope, matcher, all_lines, |start, text| {
            collect(matcher, start, text, |_| true, &mut out, limit)
        }),
        // The whole text is matched once, keeping what lies inside the scope.
        Some(scope) if matcher.spans_lines => pieces(rope, matcher, all_lines, |start, text| {
            collect(matcher, start, text, |m| within(scope, m), &mut out, limit)
        }),
        Some(scope) => {
            let len = rope.len_chars();
            for range in scope {
                let lines = rope.char_to_line(range.start.min(len))
                    ..rope.char_to_line(range.end.min(len)) + 1;
                let mut more = true;
                pieces(rope, matcher, lines, |start, text| {
                    more = collect(
                        matcher,
                        start,
                        text,
                        |m| m.start >= range.start && m.end <= range.end,
                        &mut out,
                        limit,
                    );
                    more
                });
                if !more {
                    break;
                }
            }
        }
    }
    out
}

/// Adds the matches in one piece that `keep` accepts. Returns false once `limit` is
/// reached.
fn collect(
    matcher: &Matcher,
    start: usize,
    text: &str,
    keep: impl Fn(&Range<usize>) -> bool,
    out: &mut Vec<Range<usize>>,
    limit: usize,
) -> bool {
    let mut counter = CharCounter::new(text, start);
    for m in matcher.text.find_iter(text) {
        if m.start() == m.end() {
            continue;
        }
        let found = counter.range(m.range());
        if keep(&found) {
            out.push(found);
            if out.len() >= limit {
                return false;
            }
        }
    }
    true
}

/// Whether `m` lies wholly inside one of `scope` (sorted, non-overlapping).
fn within(scope: &[Range<usize>], m: &Range<usize>) -> bool {
    let i = scope.partition_point(|r| r.start <= m.start);
    i > 0 && m.end <= scope[i - 1].end
}

/// What each of `ranges` (sorted matches from [`find_in_rope`]) becomes when replaced
/// with `replacement`: in regex mode `$1` and `${name}` are expanded from the match in
/// its own context. Ranges where the text no longer matches are left out.
pub fn replacements_in_rope(
    rope: &Rope,
    matcher: &Matcher,
    ranges: &[Range<usize>],
    replacement: &str,
) -> Vec<(Range<usize>, String)> {
    let (Some(first), Some(last)) = (ranges.first(), ranges.last()) else {
        return Vec::new();
    };
    if !matcher.options.regex {
        return ranges
            .iter()
            .map(|r| (r.clone(), replacement.to_string()))
            .collect();
    }
    let len = rope.len_chars();
    let lines = rope.char_to_line(first.start.min(len))..rope.char_to_line(last.end.min(len)) + 1;
    let mut out = Vec::with_capacity(ranges.len());
    let mut wanted = ranges.iter().peekable();
    pieces(rope, matcher, lines, |start, text| {
        let mut counter = CharCounter::new(text, start);
        for caps in matcher.text.captures_iter(text) {
            let Some(m) = caps.get(0).filter(|m| m.start() != m.end()) else {
                continue;
            };
            let found = counter.range(m.range());
            while wanted.next_if(|r| r.start < found.start).is_some() {}
            if wanted.next_if(|r| **r == found).is_some() {
                out.push((found, expand(&caps, replacement)));
            }
            if wanted.peek().is_none() {
                return false;
            }
        }
        true
    });
    out
}

fn expand(caps: &Captures, replacement: &str) -> String {
    let mut with = String::new();
    caps.expand(replacement, &mut with);
    with
}

#[cfg(test)]
// One-range scopes are slices of ranges here, not ranges written as arrays.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;
    use crate::Options;

    fn regex(pattern: &str) -> Matcher {
        Matcher::new(
            pattern,
            Options {
                regex: true,
                case_sensitive: true,
                whole_word: false,
            },
        )
        .unwrap()
    }

    #[test]
    fn line_spanning_patterns_are_recognized() {
        assert!(spans_lines(r"a\nb"));
        assert!(spans_lines(r"foo\s+bar"));
        assert!(spans_lines(r"\W"));
        assert!(!spans_lines(r"fo+\d"));
        // An escaped backslash followed by n is not a line break.
        assert!(!spans_lines(r"\\n"));
        // Review finding: these reach line breaks too.
        assert!(spans_lines(r"(?s)a.b"));
        assert!(spans_lines(r"(?is:a.b)"));
        assert!(spans_lines(r"a\x0ab"));
        assert!(spans_lines(r"a\u{a}b"));
        assert!(spans_lines(r"a\Db"));
        assert!(!spans_lines(r"(?i)abc"));
        assert!(!spans_lines(r"(?-s)a.b"));
        assert!(!spans_lines(r"(?:abc)"));
        assert!(!spans_lines(r"\(?s"));
        assert!(!spans_lines(r"\\\\"));
    }

    #[test]
    fn finds_by_line_in_chars() {
        let rope = Rope::from_str("let é = 1;\nlet b = 22;\n\nfoo(é)");
        assert_eq!(
            find_in_rope(&rope, &regex(r"\d+"), None, 100),
            vec![8..9, 19..21]
        );
        // `$` ends each line, not just the text.
        assert_eq!(
            find_in_rope(&rope, &regex(r";$"), None, 100),
            vec![9..10, 21..22]
        );
        // Empty matches are skipped, and the limit holds.
        assert!(find_in_rope(&rope, &regex(r"^"), None, 100).is_empty());
        assert_eq!(find_in_rope(&rope, &regex(r"[a-z]"), None, 2).len(), 2);
        let found = find_in_rope(&rope, &regex(r"é"), None, 100);
        assert_eq!(found, vec![4..5, 28..29]);
    }

    #[test]
    fn line_spanning_patterns_cross_lines() {
        let rope = Rope::from_str("a\nb\na b");
        assert_eq!(find_in_rope(&rope, &regex(r"a\nb"), None, 100), vec![0..3]);
        assert_eq!(
            find_in_rope(&rope, &regex(r"a\sb"), None, 100),
            vec![0..3, 4..7]
        );
    }

    #[test]
    fn matches_across_rope_chunks_are_found() {
        let text = "x".repeat(5000) + "needle42" + &"y".repeat(5000) + "\nneedle7";
        let rope = Rope::from_str(&text);
        assert!(rope.chunks().count() > 2);
        assert_eq!(
            find_in_rope(&rope, &regex(r"needle\d+"), None, 100),
            vec![5000..5008, 10009..10016]
        );
    }

    #[test]
    fn scoped_matches_stay_inside_the_scope() {
        let rope = Rope::from_str("a1 a2\na3 a4\na5");
        let digits = regex(r"a\d");
        // Two pieces of line 0 and all of line 1; a match crossing a scope edge is out.
        let scope = [0..2, 3..5, 6..12];
        assert_eq!(
            find_in_rope(&rope, &digits, Some(&scope), 100),
            vec![0..2, 3..5, 6..8, 9..11]
        );
        assert!(find_in_rope(&rope, &digits, Some(&[1..4]), 100).is_empty());
        assert!(find_in_rope(&rope, &digits, Some(&[]), 100).is_empty());
        // The same for patterns that span lines.
        let across = regex(r"\d\na");
        assert_eq!(find_in_rope(&rope, &across, Some(&[4..8]), 100), vec![4..7]);
        assert!(find_in_rope(&rope, &across, Some(&[5..8]), 100).is_empty());
    }

    #[test]
    fn replacements_expand_groups_in_context() {
        let rope = Rope::from_str("x = foo(1);\ny = foo(22);\n");
        let matcher = regex(r"foo\((\d+)\)");
        let found = find_in_rope(&rope, &matcher, None, 100);
        let all = replacements_in_rope(&rope, &matcher, &found, "bar[$1]");
        assert_eq!(
            all,
            vec![
                (4..10, "bar[1]".to_string()),
                (16..23, "bar[22]".to_string())
            ]
        );
        // Only the requested match, and none where the text no longer matches.
        let one = replacements_in_rope(&rope, &matcher, &found[1..], "$1");
        assert_eq!(one, vec![(16..23, "22".to_string())]);
        assert!(replacements_in_rope(&rope, &matcher, &[0..3], "z").is_empty());
        // Plain searches use the replacement as typed.
        let plain = Matcher::new("foo", Options::default()).unwrap();
        assert_eq!(
            replacements_in_rope(&rope, &plain, &[4..7], "$1"),
            vec![(4..7, "$1".to_string())]
        );
    }
}
