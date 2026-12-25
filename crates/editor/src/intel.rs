//! Language intelligence data for the editor: problems (diagnostics), hover text and
//! completions, and the [`LanguageProvider`] that supplies them.
//!
//! This crate knows nothing about language servers: the workbench implements the
//! provider on top of LSP and converts everything into char offsets in the buffer's
//! text. The view side (squiggles, popups, keys) is in `intel_view.rs`.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{App, Entity, Global, SharedString, Task};
use text::ops::Edit;

use crate::Buffer;
use crate::lens::CodeLens;
use crate::on_screen::Found;
use crate::semantic::SemanticToken;

/// Most problems kept per document. A broken file can produce tens of thousands.
pub const MAX_DIAGNOSTICS: usize = 10_000;

/// Most completions kept from one answer.
pub const MAX_COMPLETIONS: usize = 5_000;

/// Longest hover text shown, in chars (the rest is cut).
pub const MAX_HOVER_CHARS: usize = 20_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Severity {
    Error,
    Warning,
    Information,
    Hint,
}

/// Whether problems are written after their lines, in every editor.
static AFTER_LINES: AtomicBool = AtomicBool::new(false);

pub fn set_problems_after_lines(on: bool) {
    AFTER_LINES.store(on, Ordering::Relaxed);
}

pub fn problems_after_lines() -> bool {
    AFTER_LINES.load(Ordering::Relaxed)
}

/// Chars of a problem written after its line.
const MAX_AFTER_LINE: usize = 200;

/// What is written after a line with these problems, most severe first: the first one's
/// message, and how many more there are.
pub(crate) fn after_line(problems: &[&Diagnostic]) -> Option<(Severity, String)> {
    let first = problems.first()?;
    let line = first.message.lines().find(|l| !l.trim().is_empty())?;
    let mut text: String = (line.trim().chars())
        .filter(|c| !c.is_control())
        .take(MAX_AFTER_LINE)
        .collect();
    if line.trim().chars().count() > MAX_AFTER_LINE {
        text.push('\u{2026}');
    }
    if problems.len() > 1 {
        text = format!("{text} (+{})", problems.len() - 1);
    }
    Some((first.severity, text))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    /// Who reported it, for [`crate::Buffer::replace_diagnostics`].
    pub origin: u64,
    /// Char range in the document's current text.
    pub range: Range<usize>,
    pub severity: Severity,
    pub message: SharedString,
    /// Which tool reported it ("rustc", "clippy", "Pyright", ...).
    pub source: Option<SharedString>,
    pub code: Option<SharedString>,
}

/// Moves problem ranges through `edits` (applied one after another, each in the text
/// left by the ones before), the way text around them moves. Typing at the start of a
/// problem pushes it right; typing at its end does not grow it.
pub fn map_diagnostics(diagnostics: &mut [Diagnostic], edits: &[Edit]) {
    move_ranges(diagnostics.iter_mut().map(|d| &mut d.range), edits);
}

/// Moves `ranges` through `edits` as [`map_diagnostics`] says.
pub(crate) fn move_ranges<'a>(ranges: impl Iterator<Item = &'a mut Range<usize>>, edits: &[Edit]) {
    let mut ranges: Vec<_> = ranges.collect();
    for edit in edits {
        let (s, e) = (edit.range.start, edit.range.end);
        let n = edit.text.chars().count();
        let start_of = |p: usize| {
            if p < s || (p == s && s != e) {
                p
            } else if p >= e {
                p - (e - s) + n
            } else {
                s
            }
        };
        let end_of = |p: usize| {
            if p <= s {
                p
            } else if p >= e {
                p - (e - s) + n
            } else {
                s + n
            }
        };
        for range in &mut ranges {
            let start = start_of(range.start);
            let end = end_of(range.end).max(start);
            **range = start..end;
        }
    }
}

/// One piece of hover text.
#[derive(Clone, Debug, PartialEq)]
pub enum HoverBlock {
    Text(SharedString),
    /// A code block, shown in the editor font.
    Code(SharedString),
    /// A horizontal line between sections.
    Rule,
}

/// What hovering over a position shows (besides problems there).
#[derive(Clone, Debug)]
pub struct Hover {
    pub blocks: Vec<HoverBlock>,
    /// The text the information is about, in the text the request was made on.
    pub range: Option<Range<usize>>,
}

/// One way to call a function, as signature help shows it.
#[derive(Clone, Debug)]
pub struct Signature {
    pub label: SharedString,
    /// The parameter being typed, as a byte range in `label`.
    pub active: Option<Range<usize>>,
    pub documentation: Vec<HoverBlock>,
}

/// The characters that open signature help, and those that update it while it shows
/// (such as "(" and ",").
#[derive(Clone, Debug)]
pub struct SignatureTriggers {
    pub open: Rc<[SharedString]>,
    pub update: Rc<[SharedString]>,
}

/// The places the symbol at the cursor appears in its file: char ranges in the
/// buffer's text at `version`, sorted and not overlapping; `true` marks a write.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SymbolHighlights {
    pub version: u64,
    pub ranges: Vec<(Range<usize>, bool)>,
}

/// A label a language server shows inside the text, such as a type after a variable
/// or a parameter name before an argument.
#[derive(Clone, Debug, PartialEq)]
pub struct InlayHint {
    /// Char offset it is shown before.
    pub offset: usize,
    pub label: SharedString,
    /// A space on either side, so it does not touch the code.
    pub padding_left: bool,
    pub padding_right: bool,
}

/// Formatting edits for a buffer: the version they are for, and the edits (char
/// ranges in that text, sorted, not overlapping).
#[derive(Clone, Debug)]
pub struct Formatted {
    pub version: u64,
    pub edits: Vec<Edit>,
}

/// Something done to a document before it is saved.
#[derive(Clone, Debug, PartialEq)]
pub enum SaveStep {
    /// The code actions of this kind, such as `source.organizeImports`.
    Fix(SharedString),
    Format,
}

/// The signatures of the call the cursor is in, and which one applies.
#[derive(Clone, Debug)]
pub struct SignatureHelp {
    pub signatures: Vec<Signature>,
    pub active: usize,
}

/// Reads the Markdown servers send for hovers into plain blocks: code fences become
/// code blocks, rules become separators, and inline markup (emphasis, inline code,
/// links, escapes, headings, list bullets) is reduced to its text. Bounded in size.
pub fn markdown_blocks(markdown: &str) -> Vec<HoverBlock> {
    let mut blocks = Vec::new();
    let mut paragraph = String::new();
    let mut code: Option<String> = None;
    let mut budget = MAX_HOVER_CHARS;
    let flush = |paragraph: &mut String, blocks: &mut Vec<HoverBlock>| {
        let text = paragraph.trim();
        if !text.is_empty() {
            blocks.push(HoverBlock::Text(text.to_string().into()));
        }
        paragraph.clear();
    };
    for raw in markdown.lines() {
        if budget == 0 {
            break;
        }
        let line: String = raw.chars().take(budget).collect();
        budget = budget.saturating_sub(line.chars().count() + 1);
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            match code.take() {
                Some(body) => blocks.push(HoverBlock::Code(body.trim_end().to_string().into())),
                None => {
                    flush(&mut paragraph, &mut blocks);
                    code = Some(String::new());
                }
            }
            continue;
        }
        if let Some(body) = &mut code {
            body.push_str(&line);
            body.push('\n');
            continue;
        }
        let t = trimmed.trim_end();
        if t.is_empty() {
            flush(&mut paragraph, &mut blocks);
            continue;
        }
        if t.len() >= 3
            && (t.chars().all(|c| c == '-')
                || t.chars().all(|c| c == '*')
                || t.chars().all(|c| c == '_'))
        {
            flush(&mut paragraph, &mut blocks);
            blocks.push(HoverBlock::Rule);
            continue;
        }
        let (prefix, rest) =
            if let Some(rest) = t.strip_prefix("- ").or_else(|| t.strip_prefix("* ")) {
                ("\u{2022} ", rest)
            } else {
                ("", t.trim_start_matches('#').trim_start())
            };
        if !paragraph.is_empty() {
            paragraph.push(if prefix.is_empty() { ' ' } else { '\n' });
        }
        paragraph.push_str(prefix);
        paragraph.push_str(&inline_text(rest));
    }
    if let Some(body) = code {
        blocks.push(HoverBlock::Code(body.trim_end().to_string().into()));
    }
    flush(&mut paragraph, &mut blocks);
    // Separators at either end say nothing.
    while matches!(blocks.last(), Some(HoverBlock::Rule)) {
        blocks.pop();
    }
    while matches!(blocks.first(), Some(HoverBlock::Rule)) {
        blocks.remove(0);
    }
    blocks
}

/// The star that ends the emphasis the one at `open` begins: `*this*`, but not the stars of
/// `a * b` or `*args and *kwargs`.
fn closing_star(chars: &[char], open: usize) -> Option<usize> {
    let at = |i: usize| chars.get(i).copied();
    let single = |i: usize| at(i) == Some('*') && at(i + 1) != Some('*') && at(i - 1) != Some('*');
    let before = open.checked_sub(1).and_then(at);
    let starts = before.is_none_or(|c| !c.is_alphanumeric() && c != '*')
        && at(open + 1).is_some_and(|c| !c.is_whitespace() && c != '*');
    if !starts {
        return None;
    }
    // Emphasis is short: no search of a whole long line for each star.
    (open + 2..chars.len().min(open + 500)).find(|&i| {
        single(i) && !chars[i - 1].is_whitespace() && !at(i + 1).is_some_and(char::is_alphanumeric)
    })
}

/// Markdown inline markup reduced to its text.
fn inline_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut emphasis_end = None;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '\\' if i + 1 < chars.len() && chars[i + 1].is_ascii_punctuation() => {
                out.push(chars[i + 1]);
                i += 2;
                continue;
            }
            '`' => {
                // Code stays as it is; its marks go.
                let marks = |at: usize| chars[at..].iter().take_while(|&&c| c == '`').count();
                let open = marks(i);
                let mut end = i + open;
                while end < chars.len() && marks(end) != open {
                    end += marks(end).max(1);
                }
                if end < chars.len() {
                    out.extend(&chars[i + open..end]);
                    i = end;
                }
                i += open;
                continue;
            }
            '*' if emphasis_end == Some(i) => emphasis_end = None,
            '*' if emphasis_end.is_none() && closing_star(&chars, i).is_some() => {
                emphasis_end = closing_star(&chars, i);
            }
            '*' | '_'
                if (i + 1 < chars.len() && chars[i + 1] == c) || (i > 0 && chars[i - 1] == c) =>
            {
                // "**bold**" / "__bold__": the markers go, single ones (a_b) stay.
            }
            '[' => {
                // [text](url) -> text
                if let Some(close) = chars[i..].iter().position(|&ch| ch == ']')
                    && chars.get(i + close + 1) == Some(&'(')
                    && let Some(end) = chars[i + close..].iter().position(|&ch| ch == ')')
                {
                    out.extend(&chars[i + 1..i + close]);
                    i += close + end + 1;
                    continue;
                }
                out.push(c);
            }
            _ => out.push(c),
        }
        i += 1;
    }
    out
}

/// What kind of thing a completion is, for its icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionKind {
    Function,
    Variable,
    Field,
    Type,
    Module,
    Keyword,
    Constant,
    Snippet,
    Other,
}

#[derive(Clone, Debug)]
pub struct CompletionItem {
    pub label: SharedString,
    /// Shown dimmed after the label (a type or signature).
    pub detail: Option<SharedString>,
    pub kind: CompletionKind,
    /// What the text before the cursor is matched against, from the start of `replace`.
    pub filter: SharedString,
    /// Order among equally good matches.
    pub sort: SharedString,
    /// The text to replace, in the text the request was made on. It ends at the
    /// cursor of the request; accepting extends it to the cursor at that moment.
    pub replace: Range<usize>,
    pub text: String,
    /// Whether `text` is a snippet (`text::snippet`) rather than plain text.
    pub snippet: bool,
    /// Other edits made with it (an import at the top of the file), in the same text.
    pub additional: Vec<Edit>,
    pub deprecated: bool,
    pub preselect: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Completions {
    pub items: Vec<CompletionItem>,
    /// More typing may bring other items: ask again instead of only filtering.
    pub incomplete: bool,
    /// Items that do not match the text before the cursor were left out: ask again when
    /// some of it is deleted.
    pub narrowed: bool,
}

/// Longest text before the cursor that completions are matched against, in chars.
const MAX_TYPED: usize = 256;

/// The text before the cursor that completions are matched against. Each may replace text
/// from its own place on (a class name with dashes, a "." before the word), so each has its
/// own.
pub struct Typed<'a> {
    rope: &'a text::Rope,
    word: usize,
    head: usize,
    /// By where it starts. Nearly always one, at most [`MAX_TYPED`].
    texts: HashMap<usize, String>,
}

impl<'a> Typed<'a> {
    /// For the cursor at `head`, in or after the word that starts at `word`.
    pub fn new(rope: &'a text::Rope, word: usize, head: usize) -> Self {
        let head = head.min(rope.len_chars());
        Self {
            rope,
            word: word.min(head),
            head,
            texts: HashMap::new(),
        }
    }

    /// The text before the cursor for an item that replaces text from `start` on.
    pub fn text(&mut self, start: usize) -> Option<&str> {
        let start = start.min(self.word);
        if self.head - start > MAX_TYPED {
            return None;
        }
        let (rope, head) = (self.rope, self.head);
        let text = (self.texts.entry(start)).or_insert_with(|| rope.slice(start..head).to_string());
        Some(text)
    }

    /// How well an item fits what was typed; `None` if it does not.
    pub fn score(&mut self, start: usize, filter: &str) -> Option<i32> {
        Some(fuzzy_match(self.text(start)?, filter)?.0)
    }
}

/// Language features for documents, supplied by the workbench (from language
/// servers). Every method answers `None` when nothing serves the document.
pub trait LanguageProvider {
    /// Information about the text at `offset` (a char offset in the buffer's current
    /// text).
    fn hover(
        &self,
        buffer: &Entity<Buffer>,
        offset: usize,
        cx: &mut App,
    ) -> Option<Task<Option<Hover>>>;

    /// Completions at `offset`; `trigger` is the character just typed when it is one of
    /// the server's trigger characters.
    fn completions(
        &self,
        buffer: &Entity<Buffer>,
        offset: usize,
        trigger: Option<SharedString>,
        cx: &mut App,
    ) -> Option<Task<Option<Completions>>>;

    /// The characters that open completion for this document (such as "." and "::"),
    /// or `None` when nothing completes it.
    fn completion_triggers(&self, buffer: &Entity<Buffer>, cx: &App) -> Option<Rc<[SharedString]>>;

    /// The signatures of the call around `offset`. `trigger` is the character just
    /// typed when it is a trigger; `retrigger` when signature help is already showing.
    fn signature_help(
        &self,
        _buffer: &Entity<Buffer>,
        _offset: usize,
        _trigger: Option<SharedString>,
        _retrigger: bool,
        _cx: &mut App,
    ) -> Option<Task<Option<SignatureHelp>>> {
        None
    }

    /// The characters that open and update signature help in `buffer`.
    fn signature_triggers(&self, _buffer: &Entity<Buffer>, _cx: &App) -> Option<SignatureTriggers> {
        None
    }

    /// The other places the symbol at `offset` appears in the file.
    fn document_highlights(
        &self,
        _buffer: &Entity<Buffer>,
        _offset: usize,
        _cx: &mut App,
    ) -> Option<Task<Option<SymbolHighlights>>> {
        None
    }

    /// The inlay hints for `lines` of the buffer. `None` when none can be shown (no
    /// server has them, or they are turned off).
    fn inlay_hints(
        &self,
        _buffer: &Entity<Buffer>,
        _lines: Range<usize>,
        _cx: &mut App,
    ) -> Option<Task<Option<Found<InlayHint>>>> {
        None
    }

    /// What the names in `lines` are, to color them. `None` when nothing tells, or it is
    /// turned off.
    fn semantic_tokens(
        &self,
        _buffer: &Entity<Buffer>,
        _lines: Range<usize>,
        _cx: &mut App,
    ) -> Option<Task<Option<Found<SemanticToken>>>> {
        None
    }

    /// The code lenses of `lines`. `None` when nothing has any, or they are turned off.
    fn code_lenses(
        &self,
        _buffer: &Entity<Buffer>,
        _lines: Range<usize>,
        _cx: &mut App,
    ) -> Option<Task<Option<Found<CodeLens>>>> {
        None
    }

    /// What the user asked to have done to the document when it is saved, in order.
    fn save_steps(&self, _buffer: &Entity<Buffer>, _cx: &App) -> Vec<SaveStep> {
        Vec::new()
    }

    /// The edits of one of the [`Self::save_steps`] to the text as it is now. `None` when
    /// nothing can make them.
    fn save_step(
        &self,
        _buffer: &Entity<Buffer>,
        _step: &SaveStep,
        _cx: &mut App,
    ) -> Option<Task<Option<Formatted>>> {
        None
    }
}

struct ProviderGlobal(Rc<dyn LanguageProvider>);

impl Global for ProviderGlobal {}

/// Installs the provider every editor asks.
pub fn set_language_provider(provider: Rc<dyn LanguageProvider>, cx: &mut App) {
    cx.set_global(ProviderGlobal(provider));
}

pub(crate) fn language_provider(cx: &App) -> Option<Rc<dyn LanguageProvider>> {
    cx.try_global::<ProviderGlobal>().map(|g| g.0.clone())
}

/// Whether `c` can be part of an identifier being completed.
pub(crate) fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '$'
}

/// Scores `query` against `candidate`: every query char must appear in order (case
/// ignored), the first one at a word start. Higher is better. Returns the matched
/// char positions in `candidate` for highlighting.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<(i32, Vec<usize>)> {
    if query.is_empty() {
        return Some((0, Vec::new()));
    }
    let cand: Vec<char> = candidate.chars().collect();
    let boundary = |i: usize| {
        i == 0
            || !cand[i - 1].is_alphanumeric()
            || (cand[i - 1].is_lowercase() && cand[i].is_uppercase())
    };
    let mut positions = Vec::with_capacity(query.len());
    let mut score = 0i32;
    let mut ci = 0;
    let mut last: Option<usize> = None;
    for (qi, q) in query.chars().enumerate() {
        let ql = q.to_lowercase().next().unwrap_or(q);
        let mut found = None;
        while ci < cand.len() {
            let c = cand[ci];
            let matches = c.to_lowercase().next().unwrap_or(c) == ql;
            if matches && (qi > 0 || boundary(ci)) {
                found = Some(ci);
                break;
            }
            ci += 1;
        }
        let i = found?;
        score += 1;
        if cand[i] == q {
            score += 1;
        }
        if boundary(i) {
            score += 4;
        }
        if i == 0 {
            score += 6;
        }
        match last {
            Some(l) if l + 1 == i => score += 5,
            Some(l) => score -= ((i - l) as i32).min(8),
            None => {}
        }
        last = Some(i);
        positions.push(i);
        ci = i + 1;
    }
    // Shorter candidates are slightly better.
    score -= (cand.len() as i32 - query.chars().count() as i32).clamp(0, 20) / 4;
    Some((score, positions))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn diag(r: Range<usize>) -> Diagnostic {
        Diagnostic {
            origin: 0,
            range: r,
            severity: Severity::Error,
            message: "m".into(),
            source: None,
            code: None,
        }
    }

    #[test]
    fn a_line_says_its_worst_problem_and_how_many_more() {
        let with = |message: &str| Diagnostic {
            message: message.to_owned().into(),
            ..diag(0..1)
        };
        let long = with(&"é".repeat(500));
        let odd = with("\n  \n bad\u{1b}[1m name\nmore\n");
        assert_eq!(after_line(&[]), None);
        assert_eq!(after_line(&[&with(" \n")]), None);
        assert_eq!(
            after_line(&[&odd, &long, &long]),
            Some((Severity::Error, "bad[1m name (+2)".into()))
        );
        let (_, text) = after_line(&[&long]).unwrap();
        assert_eq!(text.chars().count(), MAX_AFTER_LINE + 1);
    }

    #[test]
    fn problems_move_with_the_text() {
        let mut d = vec![diag(10..13), diag(20..20), diag(30..40)];
        map_diagnostics(
            &mut d,
            &[
                Edit::new(10..10, "x"),  // typed at the first one's start: pushed right
                Edit::new(14..14, "yy"), // typed at its end: not grown
                Edit::new(35..37, ""),   // inside the third: it shrinks
                Edit::new(0..2, "abcd"), // before everything: all move
            ],
        );
        assert_eq!(d[0].range, 13..16);
        assert_eq!(d[1].range, 25..25);
        assert_eq!(d[2].range, 35..43);
        // An edit covering a problem collapses it to where the new text is.
        let mut d = vec![diag(5..8)];
        map_diagnostics(&mut d, &[Edit::new(4..9, "zz")]);
        assert_eq!(d[0].range, 4..6);
    }

    #[test]
    fn markdown_becomes_plain_blocks() {
        let md = "```rust\nfn f(x: u32) -> u32\n```\n\n---\n\n# Title\nSome **bold** and `code` with a [link](http://x) and a\\_b.\n\n- one\n- two\n\n```\nunclosed";
        let blocks = markdown_blocks(md);
        assert_eq!(
            blocks,
            vec![
                HoverBlock::Code("fn f(x: u32) -> u32".into()),
                HoverBlock::Rule,
                HoverBlock::Text("Title Some bold and code with a link and a_b.".into()),
                HoverBlock::Text("\u{2022} one\n\u{2022} two".into()),
                HoverBlock::Code("unclosed".into()),
            ]
        );
        assert!(markdown_blocks("---\n\n").is_empty());
        for (md, text) in [
            ("*@param* `a` *(optional)*.", "@param a (optional)."),
            ("a * b * c, 2*3*4", "a * b * c, 2*3*4"),
            ("*args and *kwargs", "*args and *kwargs"),
            ("`*x*` ``a`**b**`` c` *", "*x* a`**b** c *"),
            ("**bold *in* it** *", "bold in it *"),
        ] {
            assert_eq!(inline_text(md), text);
        }
        let huge = "a".repeat(MAX_HOVER_CHARS * 2);
        let HoverBlock::Text(t) = &markdown_blocks(&huge)[0] else {
            panic!()
        };
        assert_eq!(t.chars().count(), MAX_HOVER_CHARS);
    }

    #[test]
    fn completions_are_matched_from_where_they_replace_text() {
        let rope = text::Rope::from_str("class=\"p-4 bg-re");
        let (word, head) = (rope.len_chars() - 2, rope.len_chars());
        let mut typed = Typed::new(&rope, word, head);
        // A class name replaces all of "bg-re", a plain word only "re".
        assert_eq!(typed.text(head - 5), Some("bg-re"));
        assert!(typed.score(head - 5, "bg-red-500").is_some());
        assert!(typed.score(head - 5, "required:").is_none());
        assert!(typed.score(word, "required").is_some());
        // One that starts inside the word is matched against the word.
        assert_eq!(typed.text(head), Some("re"));
        // Far too much text, and a cursor outside the text.
        let long = text::Rope::from_str(&"a".repeat(1_000));
        assert_eq!(Typed::new(&long, 900, 1_000).text(0), None);
        assert_eq!(Typed::new(&rope, 5_000, 6_000).text(5_000), Some(""));
    }

    #[test]
    fn fuzzy_matching_prefers_prefixes_and_word_starts() {
        assert!(fuzzy_match("", "anything").is_some());
        assert_eq!(fuzzy_match("vn", "vec_new").unwrap().1, vec![0, 4]);
        assert_eq!(fuzzy_match("tS", "to_String").unwrap().1, vec![0, 3]);
        assert!(
            fuzzy_match("x", "max").is_none(),
            "first char must start a word"
        );
        assert!(fuzzy_match("abc", "ab").is_none());
        let score = |q, c| fuzzy_match(q, c).unwrap().0;
        assert!(score("len", "len") > score("len", "length_hint"));
        assert!(score("pu", "push") > score("pu", "pop_up"));
        assert!(score("is", "is_empty") > score("is", "into_iter_sorted"));
    }
}
