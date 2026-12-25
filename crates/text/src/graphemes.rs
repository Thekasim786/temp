//! Grapheme-cluster boundaries, so the cursor moves over what the user sees as one
//! character ("é" written as e + accent, a flag, a family emoji) instead of stepping
//! inside it.
//!
//! Positions are char indices into the rope, like everywhere else in this crate. The
//! search walks the rope's chunks, so nothing is copied out of the document.

use ropey::Rope;
use unicode_segmentation::{GraphemeCursor, GraphemeIncomplete};

/// How far a boundary search may go before giving up and stepping one char. Real
/// clusters are a few dozen bytes at most; text built to be pathological (thousands of
/// combining marks) must not make a single key press scan the whole document.
const MAX_CLUSTER_BYTES: usize = 4096;

/// The grapheme boundary after `char_idx` (or the document's end).
pub fn next_grapheme(rope: &Rope, char_idx: usize) -> usize {
    let len = rope.len_chars();
    if char_idx >= len {
        return len;
    }
    let from = rope.char_to_byte(char_idx);
    let mut cursor = GraphemeCursor::new(from, rope.len_bytes(), true);
    let (mut chunk, mut start, _, _) = rope.chunk_at_byte(from);
    loop {
        match cursor.next_boundary(chunk, start) {
            Ok(Some(b)) => return rope.byte_to_char(b),
            Ok(None) => return len,
            Err(GraphemeIncomplete::NextChunk) => {
                start += chunk.len();
                if start >= rope.len_bytes() || start - from > MAX_CLUSTER_BYTES {
                    break;
                }
                chunk = rope.chunk_at_byte(start).0;
            }
            Err(GraphemeIncomplete::PreContext(n)) => {
                if !provide_context(rope, &mut cursor, n, from) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    char_idx + 1
}

/// The grapheme boundary before `char_idx` (or 0).
pub fn prev_grapheme(rope: &Rope, char_idx: usize) -> usize {
    let char_idx = char_idx.min(rope.len_chars());
    if char_idx == 0 {
        return 0;
    }
    let from = rope.char_to_byte(char_idx);
    let mut cursor = GraphemeCursor::new(from, rope.len_bytes(), true);
    // The chunk holding the char just before the cursor.
    let (mut chunk, mut start, _, _) = rope.chunk_at_byte(from - 1);
    loop {
        match cursor.prev_boundary(chunk, start) {
            Ok(Some(b)) => return rope.byte_to_char(b),
            Ok(None) => return 0,
            Err(GraphemeIncomplete::PrevChunk) => {
                if start == 0 || from - start > MAX_CLUSTER_BYTES {
                    break;
                }
                let (c, s, _, _) = rope.chunk_at_byte(start - 1);
                chunk = c;
                start = s;
            }
            Err(GraphemeIncomplete::PreContext(n)) => {
                if !provide_context(rope, &mut cursor, n, from) {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    char_idx - 1
}

/// Whether `char_idx` sits between two grapheme clusters (the ends always do).
pub fn is_grapheme_boundary(rope: &Rope, char_idx: usize) -> bool {
    let len = rope.len_chars();
    if char_idx == 0 || char_idx >= len {
        return true;
    }
    let at = rope.char_to_byte(char_idx);
    let mut cursor = GraphemeCursor::new(at, rope.len_bytes(), true);
    let (chunk, start, _, _) = rope.chunk_at_byte(at);
    loop {
        match cursor.is_boundary(chunk, start) {
            Ok(b) => return b,
            Err(GraphemeIncomplete::PreContext(n)) => {
                if !provide_context(rope, &mut cursor, n, at) {
                    return true;
                }
            }
            // Unknown: treat it as a boundary rather than move the cursor somewhere odd.
            Err(_) => return true,
        }
    }
}

/// `char_idx` moved back to the start of the cluster it falls inside, if any.
pub fn snap_to_grapheme(rope: &Rope, char_idx: usize) -> usize {
    let char_idx = char_idx.min(rope.len_chars());
    if is_grapheme_boundary(rope, char_idx) {
        char_idx
    } else {
        prev_grapheme(rope, char_idx)
    }
}

/// Feeds the cursor the chunk that ends at byte `end`; false once the context it asks
/// for is further back than any real cluster reaches.
fn provide_context(rope: &Rope, cursor: &mut GraphemeCursor, end: usize, from: usize) -> bool {
    if end == 0 || from.saturating_sub(end) > MAX_CLUSTER_BYTES {
        return false;
    }
    let (chunk, start, _, _) = rope.chunk_at_byte(end - 1);
    // The cursor wants exactly the text before `end`, so trim the chunk there.
    cursor.provide_context(&chunk[..end - start], start);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every boundary walking forward, then walking back.
    fn walk(text: &str) -> (Vec<usize>, Vec<usize>) {
        let rope = Rope::from_str(text);
        let (mut fwd, mut at) = (vec![], 0);
        while at < rope.len_chars() {
            at = next_grapheme(&rope, at);
            fwd.push(at);
        }
        let (mut back, mut at) = (vec![], rope.len_chars());
        while at > 0 {
            at = prev_grapheme(&rope, at);
            back.push(at);
        }
        (fwd, back)
    }

    #[test]
    fn clusters_are_stepped_over_whole() {
        // "e" + combining acute, a flag (two regional indicators), a family emoji
        // (people joined by zero-width joiners), then a plain letter.
        let text = "e\u{301}🇮🇳👨\u{200d}👩\u{200d}👧x";
        let (fwd, back) = walk(text);
        assert_eq!(fwd, vec![2, 4, 9, 10]);
        assert_eq!(back, vec![9, 4, 2, 0]);
    }

    #[test]
    fn plain_text_moves_one_char_at_a_time() {
        let (fwd, back) = walk("ab\ncd");
        assert_eq!(fwd, vec![1, 2, 3, 4, 5]);
        assert_eq!(back, vec![4, 3, 2, 1, 0]);
    }

    #[test]
    fn ends_are_clamped() {
        let rope = Rope::from_str("ab");
        assert_eq!(next_grapheme(&rope, 2), 2);
        assert_eq!(next_grapheme(&rope, 99), 2);
        assert_eq!(prev_grapheme(&rope, 0), 0);
        assert_eq!(prev_grapheme(&rope, 99), 1);
        let empty = Rope::new();
        assert_eq!(next_grapheme(&empty, 0), 0);
        assert_eq!(prev_grapheme(&empty, 0), 0);
    }

    #[test]
    fn positions_inside_a_cluster_snap_to_its_start() {
        let rope = Rope::from_str("a🇮🇳b");
        assert!(is_grapheme_boundary(&rope, 1));
        assert!(!is_grapheme_boundary(&rope, 2));
        assert_eq!(snap_to_grapheme(&rope, 2), 1);
        assert_eq!(snap_to_grapheme(&rope, 3), 3);
        assert_eq!(snap_to_grapheme(&rope, 99), 4);
    }

    #[test]
    fn clusters_across_rope_chunks_are_found() {
        // Enough text that the rope splits into several chunks, with clusters at and
        // around the seams.
        let unit = "ab e\u{301} 👨\u{200d}👩\u{200d}👧 ";
        let text = unit.repeat(500);
        let rope = Rope::from_str(&text);
        assert!(rope.chunks().count() > 1);
        let (fwd, back) = walk(&text);
        let mut expected = back.clone();
        expected.reverse();
        // Walking back ends at 0 and walking forward at the end; the rest agree.
        assert_eq!(fwd[..fwd.len() - 1], expected[1..]);
        // 7 clusters per unit: a, b, space, é, space, family, space.
        assert_eq!(fwd.len(), 7 * 500);
    }

    #[test]
    fn an_endless_cluster_falls_back_to_single_chars() {
        // A base letter with far more combining marks than any real text has.
        let text = format!("a{}", "\u{301}".repeat(10_000));
        let rope = Rope::from_str(&text);
        assert_eq!(next_grapheme(&rope, 0), 1);
        let end = rope.len_chars();
        assert_eq!(prev_grapheme(&rope, end), end - 1);
    }
}
