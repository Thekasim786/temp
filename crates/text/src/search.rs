//! Text search over a rope, chunk by chunk, without copying the document.
//!
//! Case-insensitive matching folds ASCII letters only, which keeps byte offsets
//! unchanged and is what code search needs most of the time.

use std::ops::Range;

use memchr::memmem::Finder;
use ropey::Rope;

/// Stops after this many matches, so a one-letter query in a huge file stays fast.
pub const MAX_MATCHES: usize = 20_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FindOptions {
    pub case_sensitive: bool,
    pub whole_word: bool,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// A match is a whole word unless a word character continues it on either side.
fn is_whole_word(rope: &Rope, start: usize, end: usize) -> bool {
    if start == end {
        return false;
    }
    let first = rope.char(start);
    let last = rope.char(end - 1);
    let before = start.checked_sub(1).map(|i| rope.char(i));
    let after = (end < rope.len_chars()).then(|| rope.char(end));
    !(is_word(first) && before.is_some_and(is_word))
        && !(is_word(last) && after.is_some_and(is_word))
}

/// Calls `on_match` with each non-overlapping match (char ranges) whose start lies in
/// `bytes`, in order, until it returns false.
fn search(
    rope: &Rope,
    bytes: Range<usize>,
    query: &str,
    options: FindOptions,
    mut on_match: impl FnMut(Range<usize>) -> bool,
) {
    if query.is_empty() || bytes.is_empty() {
        return;
    }
    let needle: Vec<u8> = if options.case_sensitive {
        query.as_bytes().to_vec()
    } else {
        query.as_bytes().to_ascii_lowercase()
    };
    let finder = Finder::new(&needle);
    // Bytes kept from the previous chunk, so matches across chunk boundaries are found.
    let overlap = needle.len() - 1;
    // Matches may start up to the end of `bytes` and run past it.
    let end = (bytes.end + overlap).min(rope.len_bytes());
    let mut buf: Vec<u8> = Vec::with_capacity(8 * 1024);
    let mut buf_start = bytes.start;
    let mut next_allowed = bytes.start;
    for chunk in rope.byte_slice(bytes.start..end).chunks() {
        if buf.len() > overlap {
            let dropped = buf.len() - overlap;
            buf.drain(..dropped);
            buf_start += dropped;
        }
        let fresh = buf.len();
        buf.extend_from_slice(chunk.as_bytes());
        if !options.case_sensitive {
            buf[fresh..].make_ascii_lowercase();
        }
        for pos in finder.find_iter(&buf) {
            let start = buf_start + pos;
            if start < next_allowed {
                continue;
            }
            if start >= bytes.end {
                return;
            }
            let stop = start + needle.len();
            // The needle is valid UTF-8, so a match never starts or ends inside a character.
            let range = rope.byte_to_char(start)..rope.byte_to_char(stop);
            if options.whole_word && !is_whole_word(rope, range.start, range.end) {
                continue;
            }
            next_allowed = stop;
            if !on_match(range) {
                return;
            }
        }
    }
}

/// All matches of `query`, as char ranges, up to [`MAX_MATCHES`].
pub fn find_all(rope: &Rope, query: &str, options: FindOptions) -> Vec<Range<usize>> {
    let mut matches = Vec::new();
    search(rope, 0..rope.len_bytes(), query, options, |m| {
        matches.push(m);
        matches.len() < MAX_MATCHES
    });
    matches
}

/// Like [`find_all`], but only matches lying wholly inside one of `scope` (sorted,
/// non-overlapping char ranges): Find in Selection.
pub fn find_all_in(
    rope: &Rope,
    query: &str,
    options: FindOptions,
    scope: &[Range<usize>],
) -> Vec<Range<usize>> {
    let mut matches = Vec::new();
    let len = rope.len_chars();
    for range in scope {
        let (start, end) = (range.start.min(len), range.end.min(len));
        let bytes = rope.char_to_byte(start)..rope.char_to_byte(end);
        search(rope, bytes, query, options, |m| {
            if m.end <= end {
                matches.push(m);
            }
            matches.len() < MAX_MATCHES
        });
        if matches.len() >= MAX_MATCHES {
            break;
        }
    }
    matches
}

/// The first match starting at or after char `from`, wrapping around to the start.
pub fn find_next(
    rope: &Rope,
    query: &str,
    from: usize,
    options: FindOptions,
) -> Option<Range<usize>> {
    let from_byte = rope.char_to_byte(from.min(rope.len_chars()));
    let mut found = None;
    search(rope, from_byte..rope.len_bytes(), query, options, |m| {
        found = Some(m);
        false
    });
    if found.is_none() {
        search(rope, 0..from_byte, query, options, |m| {
            found = Some(m);
            false
        });
    }
    found
}

#[cfg(test)]
// One-range scopes are slices of ranges here, not ranges written as arrays.
#[allow(clippy::single_range_in_vec_init)]
mod tests {
    use super::*;

    const EXACT: FindOptions = FindOptions {
        case_sensitive: true,
        whole_word: false,
    };

    #[test]
    fn finds_across_chunk_boundaries_without_overlaps() {
        // Long enough for ropey to split it into many chunks.
        let text = "ab".repeat(50_000) + "needle" + &"x".repeat(10_000) + "needle";
        let rope = Rope::from_str(&text);
        assert!(rope.chunks().count() > 10);
        let found = find_all(&rope, "needle", EXACT);
        assert_eq!(found, vec![100_000..100_006, 110_006..110_012]);
        assert_eq!(
            find_all(&Rope::from_str("aaaa"), "aa", EXACT),
            vec![0..2, 2..4]
        );
        // Every chunk boundary: a match must be found wherever it falls.
        let rope = Rope::from_str(&"q".repeat(200_000));
        assert_eq!(find_all(&rope, "qqq", EXACT).len(), 66_666.min(MAX_MATCHES));
    }

    #[test]
    fn case_whole_word_and_unicode() {
        let rope = Rope::from_str("Café cafe CAFE caffeine");
        let any_case = FindOptions::default();
        assert_eq!(find_all(&rope, "cafe", any_case), vec![5..9, 10..14]);
        assert_eq!(find_all(&rope, "caf", any_case).len(), 4);
        let words = FindOptions {
            whole_word: true,
            ..any_case
        };
        assert_eq!(find_all(&rope, "caf", words), vec![]);
        assert_eq!(find_all(&rope, "café", words), vec![0..4]);
    }

    #[test]
    fn ascii_case_folding_keeps_offsets() {
        let rope = Rope::from_str("Foo foo\nfOO é foo");
        assert_eq!(find_all(&rope, "foo", EXACT), vec![4..7, 14..17]);
        let any = FindOptions::default();
        assert_eq!(find_all(&rope, "foo", any), vec![0..3, 4..7, 8..11, 14..17]);
        assert!(find_all(&rope, "", any).is_empty());
    }

    #[test]
    fn scoped_matches_stay_inside_the_scope() {
        let rope = Rope::from_str("ab ab ab ab");
        // The match straddling the end of the first range is left out.
        assert_eq!(
            find_all_in(&rope, "ab", EXACT, &[0..4, 6..11]),
            vec![0..2, 6..8, 9..11]
        );
        assert!(find_all_in(&rope, "ab", EXACT, &[]).is_empty());
        assert_eq!(find_all_in(&rope, "ab", EXACT, &[9..99]), vec![9..11]);
    }

    #[test]
    fn find_next_wraps() {
        let rope = Rope::from_str("one two one");
        assert_eq!(find_next(&rope, "one", 1, EXACT), Some(8..11));
        assert_eq!(find_next(&rope, "one", 9, EXACT), Some(0..3));
        assert_eq!(find_next(&rope, "zzz", 0, EXACT), None);
    }
}
