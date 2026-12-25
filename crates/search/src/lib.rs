//! Searching and replacing across a folder. No UI here: the workbench's Search view
//! and, later, AI agents use the same engine.
//!
//! - The walk respects `.gitignore` and `.ignore`, skips `.git`, never follows
//!   symbolic links, and can be narrowed with include and exclude globs.
//! - Patterns use the `regex` crate, whose matching time is linear in the input, so a
//!   pattern someone pastes cannot hang the editor. Compiled size is capped too.
//! - Binary files (a NUL byte near the start) and very large files are skipped.
//! - Results are capped, streamed per file, and the search can be cancelled.

mod in_document;

pub use in_document::{find_in_rope, replacements_in_rope, spans_lines};

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use anyhow::{Context as _, bail};
use ignore::overrides::{Override, OverrideBuilder};
use ignore::{WalkBuilder, WalkState};

/// Compiled patterns larger than this are refused (protects memory).
const REGEX_SIZE_LIMIT: usize = 8 * 1024 * 1024;
/// How much of a file is checked for NUL bytes to recognize binary files.
const BINARY_SNIFF_LEN: usize = 8192;
/// Context shown before a match in its preview, in bytes.
const PREVIEW_BEFORE: usize = 40;
/// Most text shown after a match starts, in bytes.
const PREVIEW_AFTER: usize = 200;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    pub case_sensitive: bool,
    pub whole_word: bool,
    pub regex: bool,
}

/// A compiled search pattern.
#[derive(Clone, Debug)]
pub struct Matcher {
    bytes: regex::bytes::Regex,
    text: regex::Regex,
    options: Options,
    /// The pattern can match across line breaks.
    spans_lines: bool,
}

impl Matcher {
    /// Compiles `query`. Errors are worded for the user.
    pub fn new(query: &str, options: Options) -> Result<Self, String> {
        if query.is_empty() {
            return Err("Type something to search for.".into());
        }
        let mut pattern = if options.regex {
            query.to_string()
        } else {
            regex::escape(query)
        };
        if options.whole_word {
            pattern = format!(r"\b(?:{pattern})\b");
        }
        let text = regex::RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .multi_line(true)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map_err(|err| describe_regex_error(&err))?;
        let bytes = regex::bytes::RegexBuilder::new(&pattern)
            .case_insensitive(!options.case_sensitive)
            .multi_line(true)
            .size_limit(REGEX_SIZE_LIMIT)
            .dfa_size_limit(REGEX_SIZE_LIMIT)
            .build()
            .map_err(|err| describe_regex_error(&err))?;
        let spans_lines = if options.regex {
            spans_lines(query)
        } else {
            query.contains(['\n', '\r'])
        };
        Ok(Self {
            bytes,
            text,
            options,
            spans_lines,
        })
    }

    pub fn options(&self) -> Options {
        self.options
    }
}

fn describe_regex_error(err: &regex::Error) -> String {
    match err {
        regex::Error::CompiledTooBig(_) => "The pattern is too large.".into(),
        // The syntax error's own text points at the problem; keep its last line,
        // without the "error:" label it starts with.
        other => {
            let text = other.to_string();
            let last = text.lines().last().unwrap_or_default().trim();
            let reason = last.strip_prefix("error:").unwrap_or(last).trim_start();
            format!("Invalid regular expression: {reason}")
        }
    }
}

/// Include and exclude globs, comma-separated, as in VS Code's search view. A plain
/// name such as `src` also covers everything inside a folder of that name.
pub fn path_filter(root: &Path, include: &str, exclude: &str) -> Result<Option<Override>, String> {
    let split = |s: &str| -> Vec<String> {
        s.split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(str::to_string)
            .collect()
    };
    let (include, exclude) = (split(include), split(exclude));
    if include.is_empty() && exclude.is_empty() {
        return Ok(None);
    }
    let mut builder = OverrideBuilder::new(root);
    let mut add = |glob: &str| {
        builder
            .add(glob)
            .map(|_| ())
            .map_err(|err| format!("Invalid pattern “{glob}”: {err}"))
    };
    for pattern in &include {
        add(pattern)?;
        add(&format!("{}/**", pattern.trim_end_matches('/')))?;
    }
    for pattern in &exclude {
        add(&format!("!{pattern}"))?;
        add(&format!("!{}/**", pattern.trim_end_matches('/')))?;
    }
    builder
        .build()
        .map(Some)
        .map_err(|err| format!("Invalid pattern: {err}"))
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Matches across all files; the search stops after this many.
    pub max_matches: usize,
    pub max_matches_per_file: usize,
    /// Larger files are skipped.
    pub max_file_size: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_matches: 20_000,
            max_matches_per_file: 2_000,
            max_file_size: 16 * 1024 * 1024,
        }
    }
}

/// One match. Lines and columns are 0-based; columns count characters.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LineMatch {
    pub line: u32,
    pub start_col: u32,
    /// Where the match ends (a regex can span lines).
    pub end_line: u32,
    pub end_col: u32,
    /// The line around the match, leading whitespace removed.
    pub preview: String,
    /// The match within `preview`, as a byte range.
    pub preview_match: Range<usize>,
}

#[derive(Clone, Debug)]
pub struct FileMatches {
    pub path: PathBuf,
    pub matches: Vec<LineMatch>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Summary {
    pub files_searched: usize,
    pub matches: usize,
    /// Stopped at a limit (total or per file).
    pub truncated: bool,
    /// Files over the size limit, not searched.
    pub skipped_large: usize,
    pub cancelled: bool,
}

/// The text of files open with unsaved changes, by path: searched instead of what is on
/// disk, so results match what the user sees. Paths are as the walk of the (canonical)
/// root produces them.
pub type Buffers = HashMap<PathBuf, String>;

/// Searches every file under `root`, calling `sink` (from several threads) for each
/// file with matches. Blocking: run it on a background thread.
pub fn search_folder(
    root: &Path,
    matcher: &Matcher,
    filter: Option<Override>,
    buffers: &Buffers,
    limits: Limits,
    cancel: &AtomicBool,
    sink: &(dyn Fn(FileMatches) + Sync),
) -> Summary {
    let files_searched = AtomicUsize::new(0);
    let total = AtomicUsize::new(0);
    let skipped_large = AtomicUsize::new(0);
    let truncated = AtomicBool::new(false);

    let mut builder = WalkBuilder::new(root);
    builder
        .hidden(false)
        .follow_links(false)
        .git_ignore(true)
        .git_global(true)
        .git_exclude(true)
        .ignore(true)
        .parents(true)
        .require_git(false)
        .filter_entry(|e| e.file_name() != ".git");
    if let Some(filter) = filter {
        builder.overrides(filter);
    }
    builder.build_parallel().run(|| {
        Box::new(|entry| {
            if cancel.load(Ordering::Relaxed) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                return WalkState::Continue;
            }
            let buffer = buffers.get(entry.path());
            let size = match buffer {
                Some(text) => Some(text.len() as u64),
                None => entry.metadata().ok().map(|m| m.len()),
            };
            if size.is_some_and(|len| len > limits.max_file_size) {
                skipped_large.fetch_add(1, Ordering::Relaxed);
                return WalkState::Continue;
            }
            let disk;
            let bytes: &[u8] = match buffer {
                Some(text) => text.as_bytes(),
                // With the limit again: the file may have grown since its size was read,
                // and a size that could not be read says nothing.
                None => match text::read_at_most(entry.path(), limits.max_file_size) {
                    Ok(Some(read)) => {
                        disk = read;
                        &disk
                    }
                    Ok(None) => {
                        skipped_large.fetch_add(1, Ordering::Relaxed);
                        return WalkState::Continue;
                    }
                    Err(_) => return WalkState::Continue,
                },
            };
            files_searched.fetch_add(1, Ordering::Relaxed);
            let (mut matches, file_truncated) =
                search_bytes(bytes, matcher, limits.max_matches_per_file);
            if file_truncated {
                truncated.store(true, Ordering::Relaxed);
            }
            if matches.is_empty() {
                return WalkState::Continue;
            }
            // Reserve this file's matches against the global budget.
            let before = total.fetch_add(matches.len(), Ordering::Relaxed);
            let mut state = WalkState::Continue;
            if before + matches.len() > limits.max_matches {
                matches.truncate(limits.max_matches.saturating_sub(before));
                truncated.store(true, Ordering::Relaxed);
                state = WalkState::Quit;
            }
            if !matches.is_empty() {
                sink(FileMatches {
                    path: entry.into_path(),
                    matches,
                });
            }
            state
        })
    });
    Summary {
        files_searched: files_searched.into_inner(),
        matches: total.into_inner().min(limits.max_matches),
        truncated: truncated.into_inner(),
        skipped_large: skipped_large.into_inner(),
        cancelled: cancel.load(Ordering::Relaxed),
    }
}

/// Searches one file's bytes. Returns the matches (at most `limit`) and whether more
/// were left out. Binary content gives no matches.
pub fn search_bytes(bytes: &[u8], matcher: &Matcher, limit: usize) -> (Vec<LineMatch>, bool) {
    let mut out = Vec::new();
    if memchr::memchr(0, &bytes[..bytes.len().min(BINARY_SNIFF_LEN)]).is_some() {
        return (out, false);
    }
    // Line and column are tracked incrementally, so many matches on one long line
    // (minified files) stay linear.
    let mut line = 0u32;
    let mut line_start = 0usize;
    let mut scanned = 0usize;
    let mut col_byte = 0usize;
    let mut col = 0u32;
    // The end of the line being matched in, found once for all its matches.
    let mut known_line_end: Option<usize> = None;
    for m in matcher.bytes.find_iter(bytes) {
        if m.start() == m.end() {
            continue;
        }
        if out.len() == limit {
            return (out, true);
        }
        let segment = &bytes[scanned..m.start()];
        let newlines = memchr::memchr_iter(b'\n', segment).count() as u32;
        if newlines > 0 {
            line += newlines;
            line_start = scanned + memchr::memrchr(b'\n', segment).map_or(0, |i| i + 1);
            col_byte = line_start;
            col = 0;
            known_line_end = None;
        }
        scanned = m.start();
        col += char_count(&bytes[col_byte..m.start()]);
        col_byte = m.start();

        let line_end = match known_line_end {
            Some(end) if m.start() <= end => end,
            _ => memchr::memchr(b'\n', &bytes[m.start()..]).map_or(bytes.len(), |i| m.start() + i),
        };
        known_line_end = Some(line_end);
        let (end_line, end_col) = if m.end() <= line_end {
            (line, col + char_count(&bytes[m.start()..m.end()]))
        } else {
            let inside = &bytes[m.start()..m.end()];
            let breaks = memchr::memchr_iter(b'\n', inside).count() as u32;
            let last = memchr::memrchr(b'\n', inside).map_or(0, |i| i + 1);
            (line + breaks, char_count(&inside[last..]))
        };
        let (preview, preview_match) = preview(bytes, line_start, line_end, m.start(), m.end());
        out.push(LineMatch {
            line,
            start_col: col,
            end_line,
            end_col,
            preview,
            preview_match,
        });
    }
    (out, false)
}

/// Characters in UTF-8 bytes (invalid bytes count one each, as lossy decoding shows them).
fn char_count(bytes: &[u8]) -> u32 {
    bytes.iter().filter(|&&b| (b & 0xC0) != 0x80).count() as u32
}

/// The visible part of a line around a match, and the match's range in it.
fn preview(
    bytes: &[u8],
    line_start: usize,
    line_end: usize,
    start: usize,
    end: usize,
) -> (String, Range<usize>) {
    let mut from = start.saturating_sub(PREVIEW_BEFORE).max(line_start);
    while from < start && (bytes[from] & 0xC0) == 0x80 {
        from += 1;
    }
    let mut to = (start + PREVIEW_AFTER).min(line_end).max(end.min(line_end));
    while to < line_end && (bytes[to] & 0xC0) == 0x80 {
        to += 1;
    }
    let match_end = end.min(line_end).min(to);
    // Text cut from the start of the line is marked, unless it was only indentation.
    let cut = bytes[line_start..from]
        .iter()
        .any(|b| !b.is_ascii_whitespace());
    let before = String::from_utf8_lossy(&bytes[from..start]);
    let before = before.trim_start();
    let found = String::from_utf8_lossy(&bytes[start..match_end]);
    let after = String::from_utf8_lossy(&bytes[match_end..to]);
    let after = after.trim_end_matches('\r');
    let mut text = String::with_capacity(before.len() + found.len() + after.len() + 3);
    if cut {
        text.push('…');
    }
    text.push_str(before);
    let offset = text.len();
    text.push_str(&found);
    text.push_str(after);
    let range = offset..offset + found.len();
    (text, range)
}

/// Replaces every match in `text`. In regex mode, `$1` and `${name}` refer to groups;
/// otherwise the replacement is used as typed. Returns the new text and the count.
pub fn replace_text(matcher: &Matcher, text: &str, replacement: &str) -> (String, usize) {
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut count = 0;
    for caps in matcher.text.captures_iter(text) {
        let Some(m) = caps.get(0) else { continue };
        if m.start() == m.end() {
            continue;
        }
        out.push_str(&text[last..m.start()]);
        if matcher.options.regex {
            caps.expand(replacement, &mut out);
        } else {
            out.push_str(replacement);
        }
        last = m.end();
        count += 1;
    }
    out.push_str(&text[last..]);
    (out, count)
}

/// What a replacement in one file produces, for the editor to apply as one edit.
pub fn replacement_edits(
    matcher: &Matcher,
    text: &str,
    replacement: &str,
) -> Vec<(Range<usize>, String)> {
    let mut edits = Vec::new();
    for caps in matcher.text.captures_iter(text) {
        let Some(m) = caps.get(0) else { continue };
        if m.start() == m.end() {
            continue;
        }
        let mut with = String::new();
        if matcher.options.regex {
            caps.expand(replacement, &mut with);
        } else {
            with.push_str(replacement);
        }
        edits.push((m.range(), with));
    }
    edits
}

/// What `matched` (one match's text) becomes, with `$1`-style groups expanded for
/// regex searches: used to preview a replacement.
pub fn preview_replacement(matcher: &Matcher, matched: &str, replacement: &str) -> String {
    if !matcher.options.regex {
        return replacement.to_string();
    }
    match matcher.text.captures(matched) {
        Some(caps) => {
            let mut with = String::new();
            caps.expand(replacement, &mut with);
            with
        }
        None => replacement.to_string(),
    }
}

/// Replaces every match in the file at `path`, keeping its encoding and line endings,
/// with an atomic write. Returns the number of replacements. Blocking.
pub fn replace_in_file(path: &Path, matcher: &Matcher, replacement: &str) -> anyhow::Result<usize> {
    let mut doc = text::Document::open(path).with_context(|| format!("{}", path.display()))?;
    if doc.lossy {
        bail!(
            "{} has bytes that are not valid {}; it was left unchanged",
            path.display(),
            doc.encoding.name()
        );
    }
    let current = doc.rope.to_string();
    let (updated, count) = replace_text(matcher, &current, replacement);
    if count > 0 {
        doc.rope = text::Rope::from_str(&updated);
        doc.dirty = true;
        doc.save_to(path)
            .with_context(|| format!("{}", path.display()))?;
    }
    Ok(count)
}

/// Collects streamed results, for callers that just want them all.
pub fn search_folder_collect(
    root: &Path,
    matcher: &Matcher,
    filter: Option<Override>,
    limits: Limits,
) -> (Vec<FileMatches>, Summary) {
    let found = Mutex::new(Vec::new());
    let cancel = AtomicBool::new(false);
    let summary = search_folder(
        root,
        matcher,
        filter,
        &Buffers::new(),
        limits,
        &cancel,
        &|f| found.lock().unwrap_or_else(|p| p.into_inner()).push(f),
    );
    let mut files = found.into_inner().unwrap_or_else(|p| p.into_inner());
    files.sort_by(|a, b| a.path.cmp(&b.path));
    (files, summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(q: &str, options: Options) -> Matcher {
        Matcher::new(q, options).unwrap()
    }

    fn plain() -> Options {
        Options::default()
    }

    #[test]
    fn finds_lines_and_character_columns() {
        let text = "fn main() {\n    let é = foo();\n    foo(); foo()\n}\n";
        let (found, truncated) = search_bytes(text.as_bytes(), &m("foo", plain()), 100);
        assert!(!truncated);
        let at: Vec<(u32, u32, u32)> = found
            .iter()
            .map(|f| (f.line, f.start_col, f.end_col))
            .collect();
        assert_eq!(at, vec![(1, 12, 15), (2, 4, 7), (2, 11, 14)]);
        assert_eq!(found[0].preview, "let é = foo();");
        assert_eq!(&found[0].preview[found[0].preview_match.clone()], "foo");
    }

    #[test]
    fn long_lines_are_cut_around_the_match() {
        let text = format!("    {}needle tail\n", "x".repeat(100));
        let (found, _) = search_bytes(text.as_bytes(), &m("needle", plain()), 10);
        let p = &found[0];
        assert!(p.preview.starts_with('…'));
        assert_eq!(&p.preview[p.preview_match.clone()], "needle");
        assert_eq!(p.start_col, 104);
    }

    #[test]
    fn options_change_what_matches() {
        let text = b"Foo foo food";
        assert_eq!(search_bytes(text, &m("foo", plain()), 10).0.len(), 3);
        let cs = Options {
            case_sensitive: true,
            ..plain()
        };
        assert_eq!(search_bytes(text, &m("foo", cs), 10).0.len(), 2);
        let ww = Options {
            whole_word: true,
            ..plain()
        };
        assert_eq!(search_bytes(text, &m("foo", ww), 10).0.len(), 2);
        let re = Options {
            regex: true,
            ..plain()
        };
        assert_eq!(search_bytes(text, &m("fo+d?", re), 10).0.len(), 3);
        // Without regex mode, regex syntax is literal text.
        assert!(search_bytes(text, &m("fo+", plain()), 10).0.is_empty());
    }

    #[test]
    fn bad_patterns_and_edge_cases() {
        let re = Options {
            regex: true,
            ..plain()
        };
        let err = Matcher::new("[", re).unwrap_err();
        assert!(err.starts_with("Invalid regular expression: "), "{err}");
        assert!(!err.contains("error:"), "{err}");
        assert!(Matcher::new("", plain()).is_err());
        // Empty matches are skipped instead of producing endless rows.
        assert!(search_bytes(b"abc", &m("x*", re), 10).0.is_empty());
        // Binary files are skipped.
        assert!(
            search_bytes(b"foo\0foo", &m("foo", plain()), 10)
                .0
                .is_empty()
        );
        // Limits are reported.
        let (found, truncated) = search_bytes(b"a a a a", &m("a", plain()), 2);
        assert_eq!((found.len(), truncated), (2, true));
    }

    #[test]
    fn multi_line_matches_and_crlf() {
        let re = Options {
            regex: true,
            ..plain()
        };
        let (found, _) = search_bytes(b"ab\r\ncd\r\n", &m(r"b\r\nc", re), 10);
        assert_eq!(
            (found[0].line, found[0].end_line, found[0].end_col),
            (0, 1, 1)
        );
        let (found, _) = search_bytes(b"x\r\nab\r\n", &m("ab", plain()), 10);
        assert_eq!(found[0].preview, "ab");
    }

    #[test]
    fn replaces_literally_or_with_groups() {
        let (out, n) = replace_text(&m("a.b", plain()), "a.b axb a.b", "$1");
        assert_eq!((out.as_str(), n), ("$1 axb $1", 2));
        let re = Options {
            regex: true,
            ..plain()
        };
        let (out, n) = replace_text(&m(r"(\w+)@(\w+)", re), "me@host you@there", "$2:$1");
        assert_eq!((out.as_str(), n), ("host:me there:you", 2));
        let edits = replacement_edits(&m("o", plain()), "foo", "0");
        assert_eq!(
            edits,
            vec![(1..2, "0".to_string()), (2..3, "0".to_string())]
        );
    }

    fn temp_folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("knurl-search-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(dir.join("src/a.rs"), "needle one\nneedle two\n").unwrap();
        std::fs::write(dir.join("src/b.txt"), "a needle\n").unwrap();
        std::fs::write(dir.join("target/out.rs"), "needle\n").unwrap();
        dir
    }

    #[test]
    fn searches_a_folder_with_filters() {
        let dir = temp_folder("walk");
        let matcher = m("needle", plain());
        let (files, summary) = search_folder_collect(&dir, &matcher, None, Limits::default());
        let names: Vec<_> = files
            .iter()
            .map(|f| f.path.strip_prefix(&dir).unwrap().to_path_buf())
            .collect();
        assert_eq!(
            names,
            vec![
                Path::new("src").join("a.rs"),
                Path::new("src").join("b.txt")
            ]
        );
        assert_eq!(summary.matches, 3);

        let filter = path_filter(&dir, "*.rs", "").unwrap();
        let (files, _) = search_folder_collect(&dir, &matcher, filter, Limits::default());
        assert_eq!(files.len(), 1);
        let filter = path_filter(&dir, "", "src").unwrap();
        let (files, _) = search_folder_collect(&dir, &matcher, filter, Limits::default());
        assert!(files.is_empty());

        let limits = Limits {
            max_matches: 1,
            ..Limits::default()
        };
        let (files, summary) = search_folder_collect(&dir, &matcher, None, limits);
        assert_eq!(files.iter().map(|f| f.matches.len()).sum::<usize>(), 1);
        assert!(summary.truncated);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replaces_in_a_file_keeping_crlf() {
        let dir = temp_folder("replace");
        let file = dir.join("src/crlf.txt");
        std::fs::write(&file, "one\r\ntwo one\r\n").unwrap();
        let n = replace_in_file(&file, &m("one", plain()), "1").unwrap();
        assert_eq!(n, 2);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "1\r\ntwo 1\r\n");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn previews_replacement_groups() {
        let opts = Options {
            regex: true,
            ..Options::default()
        };
        let m = Matcher::new(r"(\w+)@(\w+)", opts).unwrap();
        assert_eq!(preview_replacement(&m, "me@host", "$2:$1"), "host:me");
        let plain = Matcher::new("a.b", Options::default()).unwrap();
        assert_eq!(preview_replacement(&plain, "a.b", "$1"), "$1");
    }

    #[test]
    fn open_buffers_are_searched_instead_of_disk() {
        let dir = std::env::temp_dir().join(format!("search-buffers-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        std::fs::write(dir.join("a.txt"), "old text\n").unwrap();
        std::fs::write(dir.join("b.txt"), "old text\n").unwrap();
        let buffers = Buffers::from([(dir.join("a.txt"), "new text\n".to_string())]);
        let found = Mutex::new(Vec::new());
        let cancel = AtomicBool::new(false);
        let matcher = m("old", plain());
        search_folder(
            &dir,
            &matcher,
            None,
            &buffers,
            Limits::default(),
            &cancel,
            &|f| found.lock().unwrap().push(f.path),
        );
        assert_eq!(found.into_inner().unwrap(), vec![dir.join("b.txt")]);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
