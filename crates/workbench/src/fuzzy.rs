//! Fuzzy matching for the quick input: the query's characters must appear in order in the
//! candidate. Among matches, the shortest window wins, and matches at word starts, in a
//! run, or in the file name score higher.
//!
//! Matching is allocation-free per candidate, so a query over 200k paths stays fast.
//! Match positions (for highlighting) are computed only for the rows actually shown.

use std::cmp::{Ordering, Reverse};
use std::collections::BinaryHeap;

/// A query, case-folded once.
#[derive(Clone, Debug, Default)]
pub struct Query {
    chars: Vec<char>,
}

impl Query {
    pub fn new(text: &str) -> Self {
        Self {
            chars: text
                .chars()
                .filter(|c| !c.is_whitespace())
                .map(fold)
                .collect(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.chars.is_empty()
    }

    /// What is added to the score of something called `name` when the query is how that
    /// name starts, or all of it. More than any match elsewhere can score.
    pub fn name_bonus(&self, name: &str) -> i32 {
        let mut chars = name.chars().filter(|c| !c.is_whitespace()).map(fold);
        if self.is_empty() || !self.chars.iter().all(|q| chars.next() == Some(*q)) {
            0
        } else if chars.next().is_none() {
            2 * NAME_BONUS
        } else {
            NAME_BONUS
        }
    }
}

/// Case-insensitive comparison key for one character.
fn fold(c: char) -> char {
    if c.is_ascii() {
        c.to_ascii_lowercase()
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

const SCORE_MATCH: i32 = 16;
const BONUS_BOUNDARY: i32 = 10;
const BONUS_CAMEL: i32 = 8;
const BONUS_CONSECUTIVE: i32 = 6;
const BONUS_FIRST_CHAR: i32 = 8;
const PENALTY_GAP_START: i32 = 3;
const NAME_BONUS: i32 = 100_000;
const PENALTY_GAP_EXTENSION: i32 = 1;

/// How good a word start `c` is, given the character before it.
fn boundary_bonus(prev: Option<char>, c: char) -> i32 {
    match prev {
        None => BONUS_BOUNDARY,
        Some('/' | '\\' | '_' | '-' | '.' | ' ' | ':') => BONUS_BOUNDARY,
        Some(p) if p.is_lowercase() && c.is_uppercase() => BONUS_CAMEL,
        Some(p) if !p.is_alphanumeric() && c.is_alphanumeric() => BONUS_BOUNDARY,
        _ => 0,
    }
}

/// The byte range of the shortest match window that ends earliest, or `None`.
fn window(query: &Query, candidate: &str) -> Option<(usize, usize)> {
    let q = &query.chars;
    if q.is_empty() {
        return None;
    }
    // Forward: find where the first full subsequence ends.
    let mut qi = 0;
    let mut start = 0;
    let mut end = None;
    for (i, c) in candidate.char_indices() {
        if fold(c) == q[qi] {
            if qi == 0 {
                start = i;
            }
            qi += 1;
            if qi == q.len() {
                end = Some(i + c.len_utf8());
                break;
            }
        }
    }
    let end = end?;
    // Backward from the end: the latest possible start gives the tightest window.
    let mut qi = q.len();
    for (i, c) in candidate[start..end].char_indices().rev() {
        if fold(c) == q[qi - 1] {
            qi -= 1;
            if qi == 0 {
                start += i;
                break;
            }
        }
    }
    Some((start, end))
}

/// Scores the match inside `candidate[start..end]`, calling `on_match` for each matched
/// character's byte offset.
fn score_window(
    query: &Query,
    candidate: &str,
    (start, end): (usize, usize),
    mut on_match: impl FnMut(usize),
) -> i32 {
    let q = &query.chars;
    let mut prev = candidate[..start].chars().next_back();
    let mut qi = 0;
    let mut score = 0;
    let mut in_run = false;
    let mut in_gap = false;
    // A run of consecutive matches keeps the bonus of the word start it began on, so
    // "main" in "src/main.rs" beats "m_a_i_n" (four word starts with gaps between).
    let mut run_bonus = 0;
    for (i, c) in candidate[start..end].char_indices() {
        if qi < q.len() && fold(c) == q[qi] {
            let mut bonus = boundary_bonus(prev, c);
            if in_run {
                bonus = bonus.max(run_bonus).max(BONUS_CONSECUTIVE);
            } else {
                run_bonus = bonus;
            }
            if qi == 0 && start + i == 0 {
                bonus += BONUS_FIRST_CHAR;
            }
            score += SCORE_MATCH + bonus;
            on_match(start + i);
            qi += 1;
            in_run = true;
            in_gap = false;
        } else {
            score -= if in_gap {
                PENALTY_GAP_EXTENSION
            } else {
                PENALTY_GAP_START
            };
            in_run = false;
            in_gap = true;
        }
        prev = Some(c);
    }
    score
}

/// The score of `candidate` for `query`, or `None` if it does not match.
/// An empty query matches everything with score 0.
pub fn score(query: &Query, candidate: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let w = window(query, candidate)?;
    Some(score_window(query, candidate, w, |_| {}))
}

/// Scores a path, preferring matches inside the file name (from `name_start`).
pub fn score_path(query: &Query, path: &str, name_start: usize) -> Option<i32> {
    let whole = score(query, path)?;
    let name = path
        .get(name_start..)
        .and_then(|name| score(query, name))
        .map(|s| s + 2 * BONUS_BOUNDARY);
    Some(whole.max(name.unwrap_or(i32::MIN)))
}

/// Byte offsets of the matched characters, for highlighting. Matches the window that
/// [`score_path`] preferred.
pub fn positions_path(query: &Query, path: &str, name_start: usize) -> Vec<usize> {
    let mut out = Vec::with_capacity(query.chars.len());
    if query.is_empty() {
        return out;
    }
    let in_name = path.get(name_start..).and_then(|name| {
        let w = window(query, name)?;
        Some((w, score_window(query, name, w, |_| {})))
    });
    let whole = window(query, path).map(|w| (w, score_window(query, path, w, |_| {})));
    match (in_name, whole) {
        (Some((w, s_name)), Some((_, s_whole))) if s_name + 2 * BONUS_BOUNDARY >= s_whole => {
            score_window(query, &path[name_start..], w, |i| out.push(name_start + i));
        }
        (_, Some((w, _))) => {
            score_window(query, path, w, |i| out.push(i));
        }
        _ => {}
    }
    out
}

/// Byte offsets of the matched characters in a plain (non-path) candidate.
pub fn positions(query: &Query, candidate: &str) -> Vec<usize> {
    let mut out = Vec::with_capacity(query.chars.len());
    if let Some(w) = window(query, candidate) {
        score_window(query, candidate, w, |i| out.push(i));
    }
    out
}

/// A match to rank: higher score first, then shorter candidate, then earlier index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ranked {
    pub score: i32,
    pub len: u32,
    pub index: u32,
}

impl Ord for Ranked {
    /// Greater is better.
    fn cmp(&self, other: &Self) -> Ordering {
        self.score
            .cmp(&other.score)
            .then(other.len.cmp(&self.len))
            .then(other.index.cmp(&self.index))
    }
}

impl PartialOrd for Ranked {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Keeps the best `limit` matches seen, in O(limit) memory however many are pushed.
pub struct TopK {
    limit: usize,
    heap: BinaryHeap<Reverse<Ranked>>,
    /// How many matches were pushed in total.
    pub total: usize,
}

impl TopK {
    pub fn new(limit: usize) -> Self {
        Self {
            limit,
            heap: BinaryHeap::with_capacity(limit + 1),
            total: 0,
        }
    }

    pub fn push(&mut self, item: Ranked) {
        self.total += 1;
        if self.heap.len() < self.limit {
            self.heap.push(Reverse(item));
        } else if let Some(mut worst) = self.heap.peek_mut()
            && item > worst.0
        {
            *worst = Reverse(item);
        }
    }

    /// The kept matches, best first.
    pub fn into_sorted(self) -> Vec<Ranked> {
        // `Reverse` sorts ascending by worse-first, which is best-first for `Ranked`.
        self.heap
            .into_sorted_vec()
            .into_iter()
            .map(|r| r.0)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_that_start_with_the_query_get_a_bonus() {
        let q = Query::new("find n");
        assert_eq!(q.name_bonus("Find Next"), NAME_BONUS);
        assert_eq!(q.name_bonus("Find N"), 2 * NAME_BONUS);
        assert_eq!(q.name_bonus("Find"), 0);
        assert_eq!(q.name_bonus("Refind Next"), 0);
        assert_eq!(Query::new(" ").name_bonus("Find"), 0);
    }

    fn s(q: &str, c: &str) -> Option<i32> {
        score(&Query::new(q), c)
    }

    #[test]
    fn matches_in_order_only() {
        assert!(s("abc", "aXbXc").is_some());
        assert!(s("abc", "acb").is_none());
        assert!(s("ABC", "abc").is_some());
        assert_eq!(s("", "anything"), Some(0));
        assert!(s("ü", "Über").is_some());
    }

    #[test]
    fn prefers_tight_and_word_start_matches() {
        assert!(s("ws", "workspace.rs") < s("ws", "web_server.rs"));
        assert!(s("main", "src/main.rs") > s("main", "src/m_a_i_n.rs"));
        assert!(s("ed", "editor.rs") > s("ed", "crates/node.rs"));
    }

    #[test]
    fn prefers_file_name_matches() {
        let q = Query::new("lib");
        let in_name = score_path(&q, "crates/text/src/lib.rs", 16).unwrap();
        let in_dir = score_path(&q, "library/src/main.rs", 12).unwrap();
        assert!(in_name > in_dir);
    }

    #[test]
    fn positions_mark_the_matched_chars() {
        let q = Query::new("mr");
        assert_eq!(positions(&q, "main.rs"), vec![0, 5]);
        let p = positions_path(&q, "src/main.rs", 4);
        assert_eq!(p, vec![4, 9]);
        // Shortest window: the later "a" right before "b".
        assert_eq!(positions(&Query::new("ab"), "a__ab"), vec![3, 4]);
    }

    #[test]
    fn top_k_keeps_the_best_in_order() {
        let mut top = TopK::new(3);
        for (score, len, index) in [(1, 5, 0), (9, 5, 1), (9, 3, 2), (4, 1, 3), (7, 1, 4)] {
            top.push(Ranked { score, len, index });
        }
        assert_eq!(top.total, 5);
        let best: Vec<u32> = top.into_sorted().into_iter().map(|r| r.index).collect();
        assert_eq!(best, vec![2, 1, 4]);
    }
}
