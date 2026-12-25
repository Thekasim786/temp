//! Syntax highlighting with tree-sitter.
//!
//! Each document keeps a parse tree that is updated incrementally on every edit, on a
//! background thread when a parse would take more than a moment.
//! Highlight queries only run over the lines on screen, so cost per frame does
//! not grow with file size.
//!
//! This crate has no UI dependency: highlights are reported as capture indices, and
//! the UI maps capture names (such as "keyword" or "function.method") to colors.

mod embedded;
mod languages;
mod lexical;
pub mod outline;

use std::ops::ControlFlow;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use embedded::Embedded;
use languages::Rules;
pub use languages::{
    AddedLanguage, AddedString, LANGUAGES, LanguageConfig, LanguageDef, MAX_PAIRS, all_languages,
    associated_language, auto_pairs, capture_count, capture_names, language_by_name,
    language_for_path, set_added_languages, set_file_associations,
};
use lexical::LineStates;
use ropey::Rope;
pub use tree_sitter::InputEdit;
use tree_sitter::{
    Language, Node, ParseOptions, ParseState, Parser, Point, QueryCursor, StreamingIterator, Tree,
};

/// Files larger than this are shown without highlighting.
const MAX_HIGHLIGHT_BYTES: usize = 8 * 1024 * 1024;

/// The parse state of one document.
///
/// Edits are applied to the tree at once ([`Syntax::edit`]), which keeps highlights
/// lined up with the text; the reparse that brings the tree fully up to date runs
/// either right away, when it fits a small time budget ([`Syntax::reparse_within`]), or
/// on a background thread ([`Syntax::start_job`] / [`Syntax::finish_job`]). Edits made
/// while a background parse runs are replayed onto its result.
pub struct Syntax {
    pub config: Arc<LanguageConfig>,
    /// For a language colored by its words: what each line starts in.
    lines: LineStates,
    parser: Parser,
    pub tree: Option<Tree>,
    /// The pieces of other languages in the document, in order.
    embedded: Vec<Embedded>,
    /// The text changed since `tree` and `embedded` were parsed.
    stale: bool,
    /// The background parse in flight: its id and the edits made since it started.
    in_flight: Option<(u64, Vec<InputEdit>)>,
    next_job: u64,
    /// How long the last full or background parse took, to skip budgeted attempts that
    /// cannot finish in time.
    last_parse: Duration,
}

/// A parse to run off the UI thread. Holds its own copies (O(1) to make).
pub struct ParseJob {
    id: u64,
    name: &'static str,
    language: Language,
    old_tree: Option<Tree>,
    old_embedded: Vec<Embedded>,
    rope: Rope,
}

/// What a background parse produced.
pub struct Parsed {
    id: u64,
    tree: Option<Tree>,
    embedded: Vec<Embedded>,
    took: Duration,
}

impl ParseJob {
    /// Parses. Blocking: run it on a background thread.
    pub fn run(self) -> Parsed {
        let started = Instant::now();
        let mut parser = Parser::new();
        let tree = parser.set_language(&self.language).ok().and_then(|()| {
            parser.parse_with_options(
                &mut |byte: usize, _: Point| chunk_at(&self.rope, byte),
                self.old_tree.as_ref(),
                None,
            )
        });
        let embedded = (tree.as_ref())
            .filter(|_| embedded::has_embedded(self.name))
            .and_then(|tree| embedded::parse(tree, &self.rope, &self.old_embedded, None));
        Parsed {
            id: self.id,
            tree,
            embedded: embedded.unwrap_or_default(),
            took: started.elapsed(),
        }
    }
}

impl Syntax {
    /// Whether a document is small enough to be highlighted.
    pub fn fits(rope: &Rope) -> bool {
        rope.len_bytes() <= MAX_HIGHLIGHT_BYTES
    }

    /// Parse state for `rope`, not parsed yet (see [`Syntax::reparse_within`]). `None`
    /// for files too large to highlight.
    pub fn new(config: Arc<LanguageConfig>, rope: &Rope) -> Option<Self> {
        if !Self::fits(rope) {
            return None;
        }
        let mut parser = Parser::new();
        let has_tree = match &config.rules {
            Rules::Grammar { language, .. } => {
                parser.set_language(language).ok()?;
                true
            }
            Rules::Words(_) => false,
        };
        Some(Self {
            config,
            lines: LineStates::default(),
            parser,
            tree: None,
            embedded: Vec::new(),
            // Without a grammar there is never a tree to bring up to date.
            stale: has_tree,
            in_flight: None,
            next_job: 0,
            last_parse: Duration::ZERO,
        })
    }

    /// Whether the tree matches the text exactly (no reparse pending).
    pub fn is_current(&self) -> bool {
        self.tree.is_some() && !self.stale
    }

    /// Tells the tree about an edit to the text. The tree's positions move at once; the
    /// next parse brings its structure up to date.
    pub fn edit(&mut self, edit: &InputEdit) {
        if let Some(tree) = &mut self.tree {
            tree.edit(edit);
        }
        for piece in &mut self.embedded {
            piece.edit(edit);
        }
        if let Some((_, edits)) = &mut self.in_flight {
            edits.push(*edit);
        }
        let rows = (
            edit.start_position.row,
            edit.old_end_position.row,
            edit.new_end_position.row,
        );
        self.lines.changed(rows.0, rows.1, rows.2);
        self.stale = self.has_grammar();
    }

    fn has_grammar(&self) -> bool {
        matches!(self.config.rules, Rules::Grammar { .. })
    }

    /// Drops the tree: the next parse starts from scratch, and a background parse in
    /// flight is ignored when it finishes.
    pub fn invalidate(&mut self) {
        self.tree = None;
        self.embedded.clear();
        self.in_flight = None;
        self.lines.changed_at(0);
        self.stale = self.has_grammar();
    }

    /// Parses now if that takes no longer than `budget`. Returns whether the tree is up
    /// to date; if not, use a background job. Never waits on a job in flight.
    pub fn reparse_within(&mut self, rope: &Rope, budget: Duration) -> bool {
        if !self.stale {
            return true;
        }
        if self.in_flight.is_some() || rope.len_bytes() > MAX_HIGHLIGHT_BYTES {
            return false;
        }
        // The last parse took too long to try again here.
        if self.last_parse > budget * 2 {
            return false;
        }
        let deadline = Instant::now() + budget;
        let mut past_deadline = |_: &ParseState| {
            if Instant::now() >= deadline {
                ControlFlow::Break(())
            } else {
                ControlFlow::Continue(())
            }
        };
        let options = ParseOptions::new().progress_callback(&mut past_deadline);
        let started = Instant::now();
        let tree = self.parser.parse_with_options(
            &mut |byte: usize, _: Point| chunk_at(rope, byte),
            self.tree.as_ref(),
            Some(options),
        );
        match tree {
            Some(tree) => {
                let embedded = match embedded::has_embedded(self.config.name) {
                    true => embedded::parse(&tree, rope, &self.embedded, Some(deadline)),
                    false => Some(Vec::new()),
                };
                self.tree = Some(tree);
                self.last_parse = started.elapsed();
                let Some(embedded) = embedded else {
                    // The document is up to date, what is inside it is not.
                    self.last_parse = self.last_parse.max(budget * 4);
                    return false;
                };
                self.embedded = embedded;
                self.stale = false;
                true
            }
            None => {
                // Cancelled: the next parse must start over, not resume this one.
                self.parser.reset();
                self.last_parse = self.last_parse.max(budget * 4);
                false
            }
        }
    }

    /// Parses `rope` completely, now. For tests and tools; the editor uses
    /// [`Syntax::reparse_within`] and background jobs.
    pub fn reparse(&mut self, rope: &Rope) {
        if !self.has_grammar() || !Self::fits(rope) {
            self.tree = None;
            self.embedded.clear();
            return;
        }
        let tree = self.parser.parse_with_options(
            &mut |byte: usize, _: Point| chunk_at(rope, byte),
            self.tree.as_ref(),
            None,
        );
        self.embedded = (tree.as_ref())
            .filter(|_| embedded::has_embedded(self.config.name))
            .and_then(|tree| embedded::parse(tree, rope, &self.embedded, None))
            .unwrap_or_default();
        self.stale = tree.is_none();
        self.tree = tree;
    }

    /// A background parse of `rope` (the current text), unless the tree is up to date,
    /// the file is too large, or one is already running.
    pub fn start_job(&mut self, rope: &Rope) -> Option<ParseJob> {
        if !self.stale || self.in_flight.is_some() || rope.len_bytes() > MAX_HIGHLIGHT_BYTES {
            return None;
        }
        let Rules::Grammar { language, .. } = &self.config.rules else {
            return None;
        };
        let id = self.next_job;
        self.next_job += 1;
        self.in_flight = Some((id, Vec::new()));
        Some(ParseJob {
            id,
            name: self.config.name,
            language: language.clone(),
            old_tree: self.tree.clone(),
            old_embedded: self.embedded.clone(),
            rope: rope.clone(),
        })
    }

    /// Takes a background parse's result, replaying the edits made since it started.
    /// Returns whether the tree still needs another parse.
    pub fn finish_job(&mut self, parsed: Parsed) -> bool {
        let edits = match self.in_flight.take() {
            Some((id, edits)) if id == parsed.id => edits,
            // Not the job we are waiting for (the tree was dropped meanwhile).
            other => {
                self.in_flight = other;
                return self.stale && self.in_flight.is_none();
            }
        };
        self.last_parse = parsed.took;
        let Some(mut tree) = parsed.tree else {
            return false;
        };
        self.embedded = parsed.embedded;
        for edit in &edits {
            tree.edit(edit);
            for piece in &mut self.embedded {
                piece.edit(edit);
            }
        }
        self.tree = Some(tree);
        self.stale = !edits.is_empty();
        self.stale
    }

    /// Byte ranges overlapping `range` with their capture, a place in [`capture_names`].
    /// Later entries take precedence.
    pub fn highlights(&self, rope: &Rope, range: Range<usize>) -> Vec<(Range<usize>, u32)> {
        let own = highlights(
            &self.config,
            self.tree.as_ref(),
            &self.lines,
            rope,
            range.clone(),
        );
        let first = (self.embedded).partition_point(|piece| piece.bytes().end <= range.start);
        let pieces: Vec<_> = self.embedded[first..]
            .iter()
            .take_while(|piece| piece.bytes().start < range.end)
            .filter_map(|piece| Some((piece.bytes(), piece.config()?, piece.tree()?)))
            .collect();
        if pieces.is_empty() {
            return own;
        }
        // What the document says of a whole piece (such as "code") is not for the text in it.
        let mut out = Vec::with_capacity(own.len());
        for (mut span, capture) in own {
            for (piece, ..) in &pieces {
                if span.start <= piece.start && piece.end <= span.end {
                    if span.start < piece.start {
                        out.push((span.start..piece.start, capture));
                    }
                    span.start = piece.end;
                }
            }
            if !span.is_empty() {
                out.push((span, capture));
            }
        }
        for (piece, config, tree) in pieces {
            let shown = piece.start.max(range.start)..piece.end.min(range.end);
            let lines = LineStates::default();
            out.extend(highlights(config, Some(tree), &lines, rope, shown));
        }
        out
    }

    /// The embedded piece that has all of `range`.
    fn piece_at(&self, range: &Range<usize>) -> Option<&Embedded> {
        let first = (self.embedded).partition_point(|piece| piece.bytes().end < range.start);
        (self.embedded.get(first)).filter(|piece| {
            let bytes = piece.bytes();
            bytes.start <= range.start && range.end <= bytes.end
        })
    }

    /// The language of the text that starts at `byte`, if it is not the document's own.
    pub fn embedded_language(&self, byte: usize) -> Option<&'static LanguageDef> {
        let next = (self.embedded).partition_point(|piece| piece.bytes().end <= byte);
        (self.embedded.get(next))
            .filter(|piece| piece.bytes().start <= byte)
            .map(|piece| piece.language)
    }

    /// Finds the document's comments of several lines, off the UI thread (cheap to make).
    pub fn comment_scan(&self, rope: &Rope) -> CommentScan {
        CommentScan {
            config: self.config.clone(),
            tree: self.tree.clone(),
            rope: rope.clone(),
        }
    }
}

fn highlights(
    config: &LanguageConfig,
    tree: Option<&Tree>,
    lines: &LineStates,
    rope: &Rope,
    range: Range<usize>,
) -> Vec<(Range<usize>, u32)> {
    let query = match &config.rules {
        Rules::Grammar { query, .. } => query,
        Rules::Words(lexer) => {
            let mut spans = lexer.highlights(rope, range, lines);
            for (_, capture) in &mut spans {
                *capture = config.capture(*capture);
            }
            return spans;
        }
    };
    let Some(tree) = tree else {
        return Vec::new();
    };
    let len = rope.len_bytes();
    let mut cursor = QueryCursor::new();
    cursor.set_byte_range(range);
    let text = |node: Node| {
        let r = node.byte_range();
        rope.byte_slice(r.start.min(len)..r.end.min(len))
            .chunks()
            .map(str::as_bytes)
    };
    let mut captures = cursor.captures(query, tree.root_node(), text);
    let mut out = Vec::new();
    while let Some((m, index)) = captures.next() {
        let capture = m.captures()[*index];
        let r = capture.node.byte_range();
        out.push((
            r.start.min(len)..r.end.min(len),
            config.capture(capture.index),
        ));
    }
    out
}

/// See [`Syntax::comment_scan`].
pub struct CommentScan {
    config: Arc<LanguageConfig>,
    tree: Option<Tree>,
    rope: Rope,
}

impl CommentScan {
    /// The first and last lines of each comment that takes several whole lines, in
    /// order. Comments on lines of their own that follow each other count as one.
    /// Blocking: run it on a background thread.
    pub fn run(self) -> Vec<(usize, usize)> {
        let rope = &self.rope;
        let names = capture_names();
        let mut comments: Vec<Range<usize>> = highlights(
            &self.config,
            self.tree.as_ref(),
            &LineStates::default(),
            rope,
            0..rope.len_bytes(),
        )
        .into_iter()
        .filter(|(_, capture)| {
            let name = names.get(*capture as usize).copied().unwrap_or_default();
            name.split('.').next() == Some("comment")
        })
        .map(|(range, _)| range)
        .collect();
        comments.sort_by_key(|r| (r.start, r.end));

        let blank = |range: Range<usize>| {
            let mut chars = rope.byte_slice(range).chars();
            chars.all(char::is_whitespace)
        };
        let mut found: Vec<(usize, usize)> = Vec::new();
        for range in comments {
            // Some grammars count the line break into the comment.
            let (start, mut end) = (range.start, range.end);
            while end > start && matches!(rope.byte(end - 1), b'\n' | b'\r') {
                end -= 1;
            }
            let (first, last) = (rope.byte_to_line(start), rope.byte_to_line(end));
            let own_lines =
                blank(rope.line_to_byte(first)..start) && blank(end..rope.line_to_byte(last + 1));
            if !own_lines {
                continue;
            }
            match found.last_mut() {
                Some((_, until)) if first <= *until + 1 => *until = last.max(*until),
                _ => found.push((first, last)),
            }
        }
        found.retain(|(first, last)| last > first);
        found
    }
}

impl Syntax {
    /// The smallest syntax node that strictly contains the byte range `range`, for
    /// "Expand Selection". `None` when the range already covers the whole file.
    pub fn expand_selection(&self, range: Range<usize>) -> Option<Range<usize>> {
        let around = |tree: &Tree| {
            let mut node = (tree.root_node()).descendant_for_byte_range(range.start, range.end)?;
            loop {
                let r = node.byte_range();
                if r.start < range.start || r.end > range.end {
                    return Some(r);
                }
                node = node.parent()?;
            }
        };
        (self.piece_at(&range))
            .and_then(Embedded::tree)
            .and_then(around)
            .or_else(|| around(self.tree.as_ref()?))
    }

    /// The first and last line of everything around `byte` that has more than one, from
    /// the outside in.
    pub fn scopes_at(&self, byte: usize) -> Vec<(usize, usize)> {
        let mut found = Vec::new();
        // One walk down, not up from the innermost: finding a parent starts at the root
        // each time.
        let mut walk = |tree: &Tree| {
            let mut cursor = tree.walk();
            loop {
                let node = cursor.node();
                let rows = (node.start_position().row, node.end_position());
                // Ends that are the next line's start belong to the line before.
                let last = rows.1.row - usize::from(rows.1.column == 0 && rows.1.row > rows.0);
                if node.start_byte() > byte || node.end_byte() < byte {
                    break;
                }
                if last > rows.0 && found.last() != Some(&(rows.0, last)) {
                    found.push((rows.0, last));
                }
                if cursor.goto_first_child_for_byte(byte).is_none() {
                    break;
                }
            }
        };
        self.tree.iter().for_each(&mut walk);
        (self.piece_at(&(byte..byte)).and_then(Embedded::tree))
            .into_iter()
            .for_each(&mut walk);
        found
    }

    /// The bracket pair at `byte` (a bracket at or just before it), or else the closest
    /// pair enclosing it, as byte offsets of the opening and closing bracket. Brackets in
    /// strings and comments are not confused for code, since the tree knows the difference.
    pub fn bracket_pair(&self, byte: usize) -> Option<(usize, usize)> {
        (self.piece_at(&(byte..byte)))
            .and_then(Embedded::tree)
            .and_then(|tree| bracket_pair(tree, byte))
            .or_else(|| bracket_pair(self.tree.as_ref()?, byte))
    }
}

fn bracket_pair(tree: &Tree, byte: usize) -> Option<(usize, usize)> {
    let root = tree.root_node();
    // A bracket right at the cursor or right before it.
    for at in [Some(byte), byte.checked_sub(1)].into_iter().flatten() {
        let Some(leaf) = root.descendant_for_byte_range(at, at + 1) else {
            continue;
        };
        if leaf.start_byte() != at || bracket_partner(leaf.kind()).is_none() {
            continue;
        }
        if let Some(pair) = pair_in_parent(leaf) {
            return Some(pair);
        }
    }
    // Otherwise the innermost node wrapped in a bracket pair.
    let mut node = root.descendant_for_byte_range(byte, byte)?;
    loop {
        if let (Some(first), Some(last)) = (
            node.child(0),
            node.child(node.child_count().saturating_sub(1)),
        ) && first.id() != last.id()
            && bracket_partner(first.kind()) == Some((last.kind(), true))
        {
            return Some((first.start_byte(), last.start_byte()));
        }
        node = node.parent()?;
    }
}

/// For a bracket kind: its partner and whether this one opens.
fn bracket_partner(kind: &str) -> Option<(&'static str, bool)> {
    Some(match kind {
        "(" => (")", true),
        "[" => ("]", true),
        "{" => ("}", true),
        ")" => ("(", false),
        "]" => ("[", false),
        "}" => ("{", false),
        _ => return None,
    })
}

/// The partner of bracket `leaf` among its siblings.
fn pair_in_parent(leaf: Node) -> Option<(usize, usize)> {
    let (partner, opens) = bracket_partner(leaf.kind())?;
    let mut depth = 0usize;
    if opens {
        let mut sibling = Some(leaf);
        while let Some(s) = sibling {
            if s.kind() == leaf.kind() {
                depth += 1;
            } else if s.kind() == partner {
                depth -= 1;
                if depth == 0 {
                    return Some((leaf.start_byte(), s.start_byte()));
                }
            }
            sibling = s.next_sibling();
        }
    } else {
        let mut sibling = Some(leaf);
        while let Some(s) = sibling {
            if s.kind() == leaf.kind() {
                depth += 1;
            } else if s.kind() == partner {
                depth -= 1;
                if depth == 0 {
                    return Some((s.start_byte(), leaf.start_byte()));
                }
            }
            sibling = s.prev_sibling();
        }
    }
    None
}

/// How a language writes comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommentTokens {
    pub line: Option<&'static str>,
    pub block: Option<(&'static str, &'static str)>,
}

/// How the file at `path` writes comments, including kinds of files without a grammar
/// here.
pub fn comment_tokens_for_path(path: &Path) -> Option<CommentTokens> {
    if let Some(language) = language_for_path(path) {
        return Some(language.comments);
    }
    let file = path.file_name()?.to_str()?.to_ascii_lowercase();
    let (line, block) = match file.as_str() {
        ".gitignore" | ".dockerignore" | ".npmignore" | ".gitattributes" => ("#", None),
        _ => match Path::new(&file).extension()?.to_str()? {
            "kdl" | "jsonnet" | "libsonnet" | "cue" => ("//", Some(("/*", "*/"))),
            "fish" | "nu" | "ninja" | "just" => ("#", None),
            "purs" | "lean" | "dhall" => ("--", Some(("{-", "-}"))),
            _ => return None,
        },
    };
    Some(CommentTokens {
        line: Some(line),
        block,
    })
}

fn chunk_at(rope: &Rope, byte: usize) -> &[u8] {
    if byte >= rope.len_bytes() {
        return &[];
    }
    let (chunk, chunk_start, _, _) = rope.chunk_at_byte(byte);
    &chunk.as_bytes()[byte - chunk_start..]
}

/// Row and byte column of a byte offset, as tree-sitter expects.
pub fn point_at(rope: &Rope, byte: usize) -> Point {
    let row = rope.byte_to_line(byte);
    Point {
        row,
        column: byte - rope.line_to_byte(row),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Sample = (
        &'static str,
        &'static str,
        &'static [(&'static str, &'static str)],
    );

    /// Every language with a snippet of it, words in the snippet, and the kind of
    /// capture each must end up with (the last capture covering its first byte).
    const SAMPLES: &[Sample] = &[
        (
            "Astro",
            "<!-- c --><p class=\"x\">hi</p>\n",
            &[("<!--", "comment"), ("p class", "tag")],
        ),
        (
            "Batch",
            "@echo off\nREM hi\nif exist a.txt goto end\n",
            &[("REM", "comment"), ("if", "keyword")],
        ),
        (
            "C",
            "int main(void) { return 1; }\n",
            &[("return", "keyword"), ("main", "function")],
        ),
        (
            "C#",
            "class A { string F(int n) { return \"x\"; } }\n",
            &[
                ("class", "keyword"),
                ("A", "type"),
                ("F(", "function"),
                ("\"x", "string"),
            ],
        ),
        (
            "C++",
            "class A { int f() { return 1; } };\n",
            &[("class", "keyword"), ("return", "keyword")],
        ),
        (
            "Clojure",
            "; c\n(def a \"s\")\n",
            &[("; c", "comment"), ("\"s", "string")],
        ),
        (
            "CMake",
            "# c\nproject(app)\n",
            &[("# c", "comment"), ("project", "function")],
        ),
        ("CSS", ".a { color: red; }\n", &[("color", "property")]),
        (
            "Dart",
            "import 'a';\nclass App extends Widget { Widget build(BuildContext c) { return Text('hi'); } }\n",
            &[
                ("class", "keyword"),
                ("App", "type"),
                ("build", "function"),
                ("return", "keyword"),
                ("'hi", "string"),
            ],
        ),
        (
            "Diff",
            "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n",
            &[("-old", "keyword"), ("+new", "string")],
        ),
        (
            "Dockerfile",
            "# c\nFROM alpine:3\nRUN echo hi\n",
            &[("# c", "comment"), ("FROM", "keyword")],
        ),
        (
            "Elixir",
            "defmodule A do\n  def f(x), do: \"s\"\nend\n",
            &[
                ("defmodule", "keyword"),
                ("A do", "module"),
                ("\"s", "string"),
            ],
        ),
        (
            "Erlang",
            "%% c\n-module(a).\nf(X) -> \"s\".\n",
            &[("%% c", "comment"), ("f(", "function"), ("\"s", "string")],
        ),
        (
            "Go",
            "package main\nfunc f() string { return \"s\" }\n",
            &[("func", "keyword"), ("f()", "function"), ("\"s", "string")],
        ),
        (
            "GraphQL",
            "# c\ntype User { id: ID! }\nquery Q($n: Int = 5) { user(id: \"s\") { id } }\n",
            &[
                ("# c", "comment"),
                ("type", "keyword"),
                ("User", "type"),
                ("id:", "property"),
                ("5", "number"),
                ("\"s", "string"),
            ],
        ),
        (
            "Groovy",
            "// c\ndef v = 5\ndependencies {\n  implementation 'a:b:1.0'\n}\n",
            &[
                ("// c", "comment"),
                ("def", "keyword"),
                ("5", "number"),
                ("implementation", "function"),
                ("'a:b", "string"),
            ],
        ),
        (
            "Handlebars",
            "<!-- c --><p class=\"x\">hi</p>\n",
            &[("<!--", "comment"), ("p class", "tag")],
        ),
        (
            "Haskell",
            "-- c\nmodule A where\nf :: Int -> String\nf x = \"s\"\n",
            &[
                ("-- c", "comment"),
                ("module", "keyword"),
                ("Int", "type"),
                ("\"s", "string"),
            ],
        ),
        (
            "HTML",
            "<!-- c --><p class=\"x\">hi</p>\n",
            &[
                ("<!--", "comment"),
                ("p class", "tag"),
                ("class", "attribute"),
            ],
        ),
        (
            "INI",
            "; c\n[core]\nname = x\n",
            &[("; c", "comment"), ("core", "type"), ("name", "property")],
        ),
        (
            "Java",
            "class A { int f() { return 1; } }\n",
            &[("class", "keyword"), ("A", "type"), ("f()", "function")],
        ),
        (
            "JavaScript",
            "const a = f('s');\n",
            &[("const", "keyword"), ("f(", "function"), ("'s", "string")],
        ),
        ("JSON", "{\"a\": 5}\n", &[("5", "number")]),
        (
            "Kotlin",
            "// c\nclass A : Activity() {\n  fun f(x: Int): String { return \"s\" }\n}\n",
            &[
                ("// c", "comment"),
                ("class", "keyword"),
                ("A :", "type"),
                ("fun", "keyword"),
                ("f(x", "function"),
                ("Int", "type"),
                ("\"s", "string"),
            ],
        ),
        (
            "Less",
            "// c\n.a { color: red; }\n",
            &[("// c", "comment"), ("color", "property")],
        ),
        (
            "Lua",
            "-- c\nlocal function f() return 's' end\n",
            &[
                ("-- c", "comment"),
                ("local", "keyword"),
                ("f()", "function"),
                ("'s", "string"),
            ],
        ),
        (
            "Makefile",
            "# c\nall: a.o\n\techo hi\n",
            &[("# c", "comment")],
        ),
        (
            "Markdown",
            "# Title\n\n- item\n\n```\ncode\n```\n",
            &[("Title", "text"), ("- item", "punctuation")],
        ),
        (
            "Nix",
            "# c\nlet a = 5; in a\n",
            &[("# c", "comment"), ("let", "keyword"), ("5", "number")],
        ),
        (
            "PHP",
            "<?php\n// c\nfunction f($x) { return 's'; }\n",
            &[
                ("// c", "comment"),
                ("function", "keyword"),
                ("f(", "function"),
                ("'s", "string"),
            ],
        ),
        (
            "PowerShell",
            "# c\nfunction F { if ($x -eq 1) { return \"s\" } }\n",
            &[
                ("# c", "comment"),
                ("function", "keyword"),
                ("$x", "variable"),
                ("\"s", "string"),
            ],
        ),
        (
            "Properties",
            "# c\na.b=x\n",
            &[("# c", "comment"), ("a.b", "property")],
        ),
        (
            "Protocol Buffers",
            "// c\nsyntax = \"proto3\";\nmessage A { string n = 1; }\n",
            &[
                ("// c", "comment"),
                ("message", "keyword"),
                ("A {", "type"),
                ("1", "number"),
            ],
        ),
        (
            "Python",
            "# c\ndef f(x):\n    return 's'\n",
            &[
                ("# c", "comment"),
                ("def", "keyword"),
                ("f(", "function"),
                ("'s", "string"),
            ],
        ),
        (
            "R",
            "# c\nf <- function(x) { x + 5 }\n",
            &[("# c", "comment"), ("function", "keyword"), ("5", "number")],
        ),
        (
            "Razor",
            "<!-- c --><p class=\"x\">hi</p>\n",
            &[("<!--", "comment"), ("p class", "tag")],
        ),
        (
            "Ruby",
            "# c\nclass A\n  def f\n    's'\n  end\nend\n",
            &[
                ("# c", "comment"),
                ("class", "keyword"),
                ("def", "keyword"),
                ("f\n", "function"),
                ("'s", "string"),
            ],
        ),
        (
            "Rust",
            "// c\nfn f() -> u8 { 5 }\n",
            &[
                ("// c", "comment"),
                ("fn", "keyword"),
                ("f()", "function"),
                ("u8", "type"),
            ],
        ),
        (
            "Scala",
            "// c\nclass A { def f(x: Int): String = \"s\" }\n",
            &[
                ("// c", "comment"),
                ("class", "keyword"),
                ("A {", "type"),
                ("def", "keyword"),
                ("\"s", "string"),
            ],
        ),
        (
            "SCSS",
            "// c\n.a { &:hover { color: red; } }\n",
            &[("// c", "comment"), ("color", "property")],
        ),
        (
            "Shell",
            "# c\nif true; then echo 's'; fi\n",
            &[("# c", "comment"), ("if", "keyword"), ("'s", "string")],
        ),
        (
            "SQL",
            "-- c\nSELECT name FROM users WHERE id = 5 AND n = 's';\n",
            &[
                ("-- c", "comment"),
                ("SELECT", "keyword"),
                ("WHERE", "keyword"),
                ("5", "number"),
                ("'s", "string"),
            ],
        ),
        (
            "Svelte",
            "<!-- c -->\n{#if a}<p class=\"x\">hi</p>{/if}\n",
            &[("<!--", "comment"), ("if a", "keyword"), ("p class", "tag")],
        ),
        (
            "Swift",
            "// c\nclass A: View { func f(x: Int) -> String { return \"s\" } }\n",
            &[
                ("// c", "comment"),
                ("class", "keyword"),
                ("func", "keyword"),
                ("f(x", "function"),
                ("Int", "type"),
                ("\"s", "string"),
            ],
        ),
        (
            "Terraform",
            "# c\nresource \"a\" \"b\" {\n  count = 5\n  n = lower(\"s\")\n}\n",
            &[
                ("# c", "comment"),
                ("resource", "keyword"),
                ("count", "property"),
                ("5", "number"),
                ("lower", "function"),
                ("s\")", "string"),
            ],
        ),
        (
            "TOML",
            "# c\na = 5\n",
            &[("# c", "comment"), ("5", "number")],
        ),
        (
            "TSX",
            "const a: string = <p>hi</p>;\n",
            &[("const", "keyword"), ("string", "type"), ("p>", "tag")],
        ),
        (
            "TypeScript",
            "interface A { n: number }\n",
            &[("interface", "keyword"), ("A", "type")],
        ),
        (
            "Vue",
            "<template><p class=\"x\">hi</p></template>\n",
            &[("template", "tag"), ("class", "attribute")],
        ),
        (
            "XML",
            "<!-- c -->\n<manifest package=\"x\"/>\n",
            &[("<!--", "comment"), ("manifest", "tag")],
        ),
        (
            "YAML",
            "# c\nname: app\nn: 5\n",
            &[("# c", "comment"), ("name", "property"), ("5", "number")],
        ),
        (
            "Zig",
            "// c\npub fn f() u8 { return 5; }\n",
            &[
                ("// c", "comment"),
                ("fn", "keyword"),
                ("f()", "function"),
                ("5", "number"),
            ],
        ),
    ];

    /// Languages colored by their words (tested in `lexical`).
    const WORDS: &[&str] = &[
        "Ada",
        "Assembly",
        "AWK",
        "COBOL",
        "CoffeeScript",
        "Crystal",
        "D",
        "Elm",
        "F#",
        "Fortran",
        "Gleam",
        "Julia",
        "LaTeX",
        "Lisp",
        "MATLAB",
        "Nim",
        "Objective-C",
        "Objective-C++",
        "OCaml",
        "Odin",
        "Pascal",
        "Perl",
        "Prisma",
        "Pug",
        "ReScript",
        "reStructuredText",
        "Shader",
        "Solidity",
        "Stylus",
        "Tcl",
        "Typst",
        "V",
        "Verilog",
        "VHDL",
        "Vim Script",
        "Visual Basic",
    ];

    #[test]
    fn languages_without_a_grammar_are_colored_and_edited() {
        for name in WORDS {
            assert!(language_by_name(name).unwrap().load().is_some(), "{name}");
        }
        let config = language_by_name("Perl").unwrap().load().unwrap();
        let mut rope = Rope::from_str("my $x = 1; # c\n");
        let mut syntax = Syntax::new(config, &rope).unwrap();
        // Nothing to parse, so nothing to wait for.
        assert!(syntax.reparse_within(&rope, Duration::ZERO));
        assert!(syntax.start_job(&rope).is_none());
        insert(&mut rope, &mut syntax, 0, "sub f { }\n");
        assert!(syntax.start_job(&rope).is_none());
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert!(
            (spans.iter()).any(|(r, c)| *r == (0..3) && capture_names()[*c as usize] == "keyword"),
            "{spans:?}"
        );
        assert_eq!(syntax.bracket_pair(6), None);
        syntax.reparse(&rope);
        assert!(syntax.tree.is_none());
    }

    #[test]
    fn comments_of_several_lines_are_found() {
        let scan = |language: &str, text: &str| {
            let config = language_by_name(language)
                .and_then(LanguageDef::load)
                .unwrap();
            let rope = Rope::from_str(text);
            let mut syntax = Syntax::new(config, &rope).unwrap();
            syntax.reparse(&rope);
            syntax.comment_scan(&rope).run()
        };
        let rust = "/* a\n\n b */\nfn f() {\n    // one\n    // two\n    let x = 1; // no\n    // alone\n    let s = \"/*\n*/\";\n    g(); /* not\n    whole lines */\n}\n/// doc\n/// doc";
        assert_eq!(scan("Rust", rust), [(0, 2), (4, 5), (13, 14)]);
        assert_eq!(scan("Python", "# a\n# b\nx = 1\n# c\n"), [(0, 1)]);
        assert_eq!(scan("Haskell", "{- a\nb -}\nx = 1"), [(0, 1)]);
        assert!(scan("Rust", "").is_empty());
    }

    #[test]
    fn every_language_highlights_its_sample() {
        let listed: Vec<&str> = LANGUAGES.iter().map(|l| l.name).collect();
        let sampled: Vec<&str> = SAMPLES.iter().map(|s| s.0).collect();
        let (words, listed): (Vec<&str>, Vec<&str>) =
            listed.into_iter().partition(|l| WORDS.contains(l));
        assert_eq!(words, WORDS);
        assert_eq!(
            listed, sampled,
            "one sample per language, in the same order"
        );
        let mut wrong = Vec::new();
        for (name, text, expected) in SAMPLES {
            let config = language_by_name(name)
                .and_then(LanguageDef::load)
                .unwrap_or_else(|| panic!("{name} did not load"));
            let rope = Rope::from_str(text);
            let mut syntax = Syntax::new(config, &rope).unwrap();
            syntax.reparse(&rope);
            let spans = syntax.highlights(&rope, 0..rope.len_bytes());
            let names = capture_names();
            for (word, kind) in *expected {
                let at = text.find(word).unwrap();
                let got: Vec<&str> = spans
                    .iter()
                    .filter(|(r, _)| r.contains(&at))
                    .map(|(_, c)| names[*c as usize])
                    .filter(|c| !matches!(*c, "spell" | "none" | "embedded") && !c.starts_with('_'))
                    .collect();
                let last = got.last().copied().unwrap_or("nothing");
                if last.split('.').next() != Some(*kind) {
                    wrong.push(format!("{name}: {word:?} is {got:?}, not {kind}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }

    #[test]
    fn files_are_known_by_name_or_extension() {
        let name = |p: &str| language_for_path(Path::new(p)).map(|l| l.name);
        for (path, language) in [
            ("a.rs", "Rust"),
            ("B.PY", "Python"),
            ("android/app/src/main/kotlin/MainActivity.kt", "Kotlin"),
            ("android/build.gradle", "Groovy"),
            ("android/build.gradle.kts", "Kotlin"),
            ("lib/main.dart", "Dart"),
            ("ios/Podfile", "Ruby"),
            ("ios/Runner/Info.plist", "XML"),
            ("CMakeLists.txt", "CMake"),
            ("Dockerfile", "Dockerfile"),
            ("Dockerfile.dev", "Dockerfile"),
            ("Makefile", "Makefile"),
            ("Cargo.lock", "TOML"),
            (".env", "Properties"),
        ] {
            assert_eq!(name(path), Some(language), "{path}");
        }
        for path in ["notes.txt", "LICENSE", "a", "..", "x.unknown"] {
            assert_eq!(name(path), None, "{path}");
        }
        assert!(language_by_name("Plain Text").is_none());
    }

    #[test]
    fn no_two_languages_claim_the_same_file() {
        let mut names: Vec<String> = LANGUAGES.iter().map(|l| l.name.to_lowercase()).collect();
        assert!(names.is_sorted(), "listed by name");
        names.dedup();
        assert_eq!(names.len(), LANGUAGES.len());
        for language in &LANGUAGES {
            for path in language.example_files() {
                let found = language_for_path(Path::new(&path)).unwrap();
                assert_eq!(found.name, language.name, "{path}");
            }
        }
    }

    /// The kind of the last capture at the start of `word`.
    fn kind_at(syntax: &Syntax, rope: &Rope, word: &str) -> String {
        let at = rope.to_string().find(word).unwrap();
        let spans = syntax.highlights(rope, 0..rope.len_bytes());
        let last = spans.iter().rfind(|(range, _)| range.contains(&at));
        let name = last.map_or("nothing", |(_, c)| capture_names()[*c as usize]);
        name.split('.').next().unwrap().to_owned()
    }

    fn parsed(language: &str, text: &str) -> (Rope, Syntax) {
        let rope = Rope::from_str(text);
        let config = language_by_name(language).unwrap().load().unwrap();
        let mut syntax = Syntax::new(config, &rope).unwrap();
        syntax.reparse(&rope);
        (rope, syntax)
    }

    #[test]
    fn code_inside_other_files_is_colored_in_its_language() {
        let vue = "<script setup lang=\"ts\">\nconst a: Foo = \"s\";\n</script>\n\
                   <template><p>const</p></template>\n<style lang=\"scss\">\n.b { width: 1px; }\n</style>\n";
        let (rope, syntax) = parsed("Vue", vue);
        assert_eq!(kind_at(&syntax, &rope, "const a"), "keyword");
        assert_eq!(kind_at(&syntax, &rope, "Foo"), "type");
        assert_eq!(kind_at(&syntax, &rope, "const</p>"), "nothing");
        assert_eq!(kind_at(&syntax, &rope, "width"), "property");
        let language = |word: &str| {
            let at = vue.find(word).unwrap();
            syntax.embedded_language(at).map(|l| l.name)
        };
        assert_eq!(language("Foo"), Some("TypeScript"));
        assert_eq!(language("width"), Some("SCSS"));
        assert_eq!(language("template"), None);
        // The end tag is the document's, right after the script or not.
        assert_eq!(language("</script>"), None);

        let markdown = "# T\n\n```rust\nfn f() { g([1]); }\n```\n\n> ```js\n> let x = `a\n> b`; if (x) {}\n> ```\n\n\
                        ```nonsense\nfn no\n```\n";
        let (rope, syntax) = parsed("Markdown", markdown);
        assert_eq!(kind_at(&syntax, &rope, "fn f"), "keyword");
        // Not the color of the block as a whole.
        assert_eq!(kind_at(&syntax, &rope, " f() {"), "nothing");
        // The quote's marks are not part of the string that goes over them.
        assert_eq!(kind_at(&syntax, &rope, "b`; if"), "string");
        assert_eq!(kind_at(&syntax, &rope, "if (x)"), "keyword");
        assert_ne!(kind_at(&syntax, &rope, "fn no"), "keyword");
        // Brackets and selections go by the language inside, then the document.
        let at = |word: &str| markdown.find(word).unwrap();
        let brackets = syntax.bracket_pair(at("[1]"));
        assert_eq!(brackets, Some((at("[1]"), at("[1]") + 2)));
        let mut range = at("1]")..at("1]") + 1;
        range = syntax.expand_selection(range).unwrap();
        assert_eq!(&markdown[range.clone()], "[1]");
        while let Some(next) = syntax.expand_selection(range.clone()) {
            range = next;
        }
        assert_eq!(range, 0..markdown.len());

        let html = "<script type=\"text/template\">if</script><script type=\"application/json\">{\"a\": 1}</script>";
        let (rope, syntax) = parsed("HTML", html);
        assert_eq!(kind_at(&syntax, &rope, "if"), "nothing");
        assert_eq!(kind_at(&syntax, &rope, "1}"), "number");
    }

    #[test]
    fn embedded_code_follows_edits() {
        let text = "<p>x</p>\n<script>let a = 1;</script>\n<style>.a { top: 0; }</style>\n";
        let (mut rope, mut syntax) = parsed("HTML", text);
        let check = |rope: &Rope, syntax: &Syntax| {
            let (_, fresh) = parsed("HTML", &rope.to_string());
            let all = 0..rope.len_bytes();
            assert_eq!(
                syntax.highlights(rope, all.clone()),
                fresh.highlights(rope, all),
                "{rope}"
            );
        };
        let places = [0, text.find("x</p>").unwrap(), text.find("a = 1").unwrap()];
        for at in places.into_iter().chain([text.find("top").unwrap() + 2]) {
            for added in ["b", " \"q\" ", "<i>"] {
                insert(&mut rope, &mut syntax, at, added);
                // Moved with the text before it is parsed again.
                assert_eq!(syntax.embedded.len(), 2);
                assert!(syntax.reparse_within(&rope, Duration::from_secs(5)));
                check(&rope, &syntax);
            }
        }
        // A piece that comes, and edits while a job runs.
        let end = rope.len_bytes();
        insert(&mut rope, &mut syntax, end, "<script>if (a) {}</script>");
        let job = syntax.start_job(&rope).unwrap();
        insert(&mut rope, &mut syntax, 0, "<b>y</b>");
        assert!(syntax.finish_job(job.run()));
        assert_eq!(kind_at(&syntax, &rope, "if (a)"), "keyword");
        syntax.reparse(&rope);
        check(&rope, &syntax);
        // Only what changed is parsed again: the others keep their trees.
        // (Copies of a tree share all nodes but the root.)
        let first_nodes = |syntax: &Syntax| -> Vec<usize> {
            (syntax.embedded.iter())
                .map(|piece| piece.tree().unwrap().root_node().child(0).unwrap().id())
                .collect()
        };
        let kept = first_nodes(&syntax);
        let at = rope.to_string().find("if (a)").unwrap();
        insert(&mut rope, &mut syntax, at, "b();");
        syntax.reparse(&rope);
        let now = first_nodes(&syntax).into_iter();
        let same: Vec<bool> = now.zip(kept).map(|(now, before)| now == before).collect();
        assert_eq!(same, [true, true, false]);
    }

    fn rust_config() -> Arc<LanguageConfig> {
        language_by_name("Rust").unwrap().load().unwrap()
    }

    fn rust(text: &str) -> (Rope, Syntax) {
        let rope = Rope::from_str(text);
        let mut syntax = Syntax::new(rust_config(), &rope).unwrap();
        syntax.reparse(&rope);
        (rope, syntax)
    }

    #[test]
    fn brackets_match_by_syntax_not_text() {
        //          0         1         2
        //          0123456789012345678901234
        let text = "fn f() { g(\")\", [1]); }";
        let (_, syntax) = rust(text);
        // On "(" of g( ... ): its partner is the ")" before ";", not the one in the string.
        assert_eq!(syntax.bracket_pair(10), Some((10, 19)));
        // On the closing ")" itself.
        assert_eq!(syntax.bracket_pair(19), Some((10, 19)));
        // On "]", and just after "[".
        assert_eq!(syntax.bracket_pair(18), Some((16, 18)));
        assert_eq!(syntax.bracket_pair(17), Some((16, 18)));
        // Inside the block, away from brackets: the enclosing braces.
        assert_eq!(syntax.bracket_pair(8), Some((7, 22)));
    }

    #[test]
    fn selection_expands_through_the_tree() {
        let text = "fn f() { let x = 1 + 2; }";
        let (_, syntax) = rust(text);
        let lit = syntax.expand_selection(17..17).unwrap();
        assert_eq!(&text[lit.clone()], "1");
        let sum = syntax.expand_selection(lit).unwrap();
        assert_eq!(&text[sum.clone()], "1 + 2");
        let mut r = sum;
        while let Some(next) = syntax.expand_selection(r.clone()) {
            r = next;
        }
        assert_eq!(r, 0..text.len());
    }

    /// The edit that inserts `text` at byte `at` of `rope`, applied to both.
    fn insert(rope: &mut Rope, syntax: &mut Syntax, at: usize, text: &str) {
        let start_position = point_at(rope, at);
        rope.insert(rope.byte_to_char(at), text);
        syntax.edit(&InputEdit {
            start_byte: at,
            old_end_byte: at,
            new_end_byte: at + text.len(),
            start_position,
            old_end_position: start_position,
            new_end_position: point_at(rope, at + text.len()),
        });
    }

    /// The node kinds of the whole tree, to compare with a fresh parse.
    fn sexp(syntax: &Syntax) -> String {
        syntax.tree.as_ref().unwrap().root_node().to_sexp()
    }

    fn fresh(rope: &Rope) -> String {
        let (_, syntax) = rust(&rope.to_string());
        sexp(&syntax)
    }

    #[test]
    fn budgeted_parses_finish_or_give_way() {
        let config = rust_config();
        // Big enough that tree-sitter checks the clock before it is done.
        let rope = Rope::from_str(&"fn main() { let x = [1, 2, 3]; }\n".repeat(20_000));
        let mut syntax = Syntax::new(config, &rope).unwrap();
        assert!(!syntax.is_current());
        // No time at all: it gives way to a background job.
        assert!(!syntax.reparse_within(&rope, Duration::ZERO));
        assert!(
            syntax.reparse_within(&rope, Duration::from_secs(5)) || {
                // A slow machine may still decline after the failed attempt; a job works.
                let job = syntax.start_job(&rope).unwrap();
                !syntax.finish_job(job.run())
            }
        );
        assert!(syntax.is_current());
        assert_eq!(sexp(&syntax), fresh(&rope));
    }

    #[test]
    fn edits_during_a_background_parse_are_replayed() {
        let (mut rope, mut syntax) = rust("fn a() {}\n");
        insert(&mut rope, &mut syntax, 0, "fn b() {}\n");
        let job = syntax.start_job(&rope).unwrap();
        assert!(syntax.start_job(&rope).is_none(), "one job at a time");
        // More typing while the job runs.
        let end = rope.len_bytes();
        insert(&mut rope, &mut syntax, end, "struct S;\n");
        // The job's tree is for the text before that edit: it is replayed, and the tree
        // still needs one more parse.
        assert!(syntax.finish_job(job.run()));
        assert!(!syntax.is_current());
        let job = syntax.start_job(&rope).unwrap();
        assert!(!syntax.finish_job(job.run()));
        assert!(syntax.is_current());
        assert_eq!(sexp(&syntax), fresh(&rope));
    }

    #[test]
    fn a_dropped_tree_ignores_the_job_in_flight() {
        let (rope, mut syntax) = rust("fn a() {}\n");
        let mut rope2 = rope.clone();
        insert(&mut rope2, &mut syntax, 0, "// x\n");
        let old_job = syntax.start_job(&rope2).unwrap();
        syntax.invalidate();
        // The old job's result is thrown away and a new parse is asked for.
        assert!(syntax.finish_job(old_job.run()));
        assert!(syntax.tree.is_none());
        let job = syntax.start_job(&rope2).unwrap();
        assert!(!syntax.finish_job(job.run()));
        assert_eq!(sexp(&syntax), fresh(&rope2));
    }

    #[test]
    fn comment_tokens() {
        let rs = comment_tokens_for_path(Path::new("a.rs")).unwrap();
        assert_eq!(rs.line, Some("//"));
        assert_eq!(
            comment_tokens_for_path(Path::new("x.py")).unwrap().line,
            Some("#")
        );
        assert_eq!(
            comment_tokens_for_path(Path::new("x.md")).unwrap().line,
            None
        );
        assert!(comment_tokens_for_path(Path::new("x.unknown")).is_none());
        assert_eq!(
            comment_tokens_for_path(Path::new(".gitignore"))
                .unwrap()
                .line,
            Some("#")
        );
    }

    #[test]
    fn highlights_rust_keyword_and_survives_edits() {
        let config = rust_config();
        let mut rope = Rope::from_str("fn main() {}\n");
        let mut syntax = Syntax::new(config, &rope).unwrap();
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert!(
            spans.iter().any(|(r, _)| *r == (0..2)),
            "`fn` not highlighted"
        );

        // Insert "pub " at the start and update incrementally.
        let start = point_at(&rope, 0);
        rope.insert(0, "pub ");
        syntax.edit(&InputEdit {
            start_byte: 0,
            old_end_byte: 0,
            new_end_byte: 4,
            start_position: start,
            old_end_position: start,
            new_end_position: point_at(&rope, 4),
        });
        syntax.reparse(&rope);
        let spans = syntax.highlights(&rope, 0..rope.len_bytes());
        assert!(
            spans.iter().any(|(r, _)| *r == (4..6)),
            "`fn` lost after edit"
        );
    }
}
