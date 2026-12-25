//! Code of one language inside another's file: scripts and styles in HTML, Vue and Svelte,
//! and fenced blocks in Markdown. Each piece has a parse tree of its own, whose positions
//! are the document's.
//!
//! The pieces are looked for after each parse of the document around them. One that no edit
//! touched keeps its tree.

use std::ops::{ControlFlow, Range};
use std::sync::Arc;
use std::time::Instant;

use ropey::Rope;
use tree_sitter::{InputEdit, Node, ParseOptions, ParseState, Parser, Point, Tree};

use crate::languages::{LanguageConfig, LanguageDef, Rules, language_by_name, language_by_tag};
use crate::{chunk_at, point_at};

/// Most pieces colored in one document.
const MAX_PIECES: usize = 1000;
/// Nodes looked at between two looks at the clock.
const NODES_PER_CHECK: usize = 256;

/// What an embedded piece is, and where.
#[derive(Clone, PartialEq)]
struct Found {
    language: &'static str,
    /// Its text: byte ranges, sorted, never empty. Several if the lines have something of
    /// the document around them in front ("> " in a Markdown quote).
    ranges: Vec<Range<usize>>,
}

#[derive(Clone)]
pub(crate) struct Embedded {
    found: Found,
    pub language: &'static LanguageDef,
    /// `None` if the language has no grammar.
    parsed: Option<(Arc<LanguageConfig>, Tree)>,
    /// Edited since it was parsed.
    touched: bool,
}

impl Embedded {
    pub fn bytes(&self) -> Range<usize> {
        let ranges = &self.found.ranges;
        ranges[0].start..ranges[ranges.len() - 1].end
    }

    pub fn tree(&self) -> Option<&Tree> {
        self.parsed.as_ref().map(|(_, tree)| tree)
    }

    pub fn config(&self) -> Option<&Arc<LanguageConfig>> {
        self.parsed.as_ref().map(|(config, _)| config)
    }

    /// Moves it with an edit of the document.
    pub fn edit(&mut self, edit: &InputEdit) {
        let all = self.bytes();
        if edit.start_byte > all.end {
            return;
        }
        self.touched |= edit.old_end_byte >= all.start;
        let moved = |at: usize| {
            if at >= edit.old_end_byte {
                at - edit.old_end_byte + edit.new_end_byte
            } else {
                at.min(edit.start_byte)
            }
        };
        for range in &mut self.found.ranges {
            let start = moved(range.start);
            *range = start..moved(range.end).max(start);
        }
        if let Some((_, tree)) = &mut self.parsed {
            tree.edit(edit);
        }
    }
}

/// Whether files of `language` can have others inside.
pub(crate) fn has_embedded(language: &str) -> bool {
    matches!(
        language,
        "Astro" | "Handlebars" | "HTML" | "Markdown" | "Svelte" | "Vue"
    )
}

/// The embedded pieces of the document `tree` is for, in order. Those in `old` that did not
/// change are kept. With a `deadline`, `None` if it passes or a language is not compiled
/// yet; without one, languages are compiled here.
pub(crate) fn parse(
    tree: &Tree,
    rope: &Rope,
    old: &[Embedded],
    deadline: Option<Instant>,
) -> Option<Vec<Embedded>> {
    let found = find(tree, rope, deadline)?;
    let mut pieces = Vec::with_capacity(found.len());
    for found in found {
        let Some(language) = language_by_name(found.language) else {
            continue;
        };
        let start = found.ranges[0].start;
        let near = old.partition_point(|piece| piece.bytes().end < start);
        let before = (old.get(near)).filter(|piece| piece.found.language == found.language);
        if let Some(same) = before.filter(|piece| !piece.touched && piece.found == found) {
            pieces.push(same.clone());
            continue;
        }
        if deadline.is_some() && language.needs_loading() {
            return None;
        }
        let parsed = match language.load() {
            Some(config) => match &config.rules {
                Rules::Grammar {
                    language: grammar, ..
                } => {
                    let before = before.and_then(Embedded::tree);
                    let tree = parse_piece(grammar, rope, &found.ranges, before, deadline)?;
                    Some((config, tree))
                }
                Rules::Words(_) => None,
            },
            None => None,
        };
        pieces.push(Embedded {
            found,
            language,
            parsed,
            touched: false,
        });
    }
    Some(pieces)
}

fn parse_piece(
    grammar: &tree_sitter::Language,
    rope: &Rope,
    ranges: &[Range<usize>],
    old: Option<&Tree>,
    deadline: Option<Instant>,
) -> Option<Tree> {
    let mut parser = Parser::new();
    parser.set_language(grammar).ok()?;
    let ranges: Vec<tree_sitter::Range> = (ranges.iter())
        .map(|r| tree_sitter::Range {
            start_byte: r.start,
            end_byte: r.end,
            start_point: point_at(rope, r.start),
            end_point: point_at(rope, r.end),
        })
        .collect();
    parser.set_included_ranges(&ranges).ok()?;
    let mut past_deadline = |_: &ParseState| match passed(deadline) {
        true => ControlFlow::Break(()),
        false => ControlFlow::Continue(()),
    };
    parser.parse_with_options(
        &mut |byte: usize, _: Point| chunk_at(rope, byte),
        old,
        Some(ParseOptions::new().progress_callback(&mut past_deadline)),
    )
}

fn passed(deadline: Option<Instant>) -> bool {
    deadline.is_some_and(|deadline| Instant::now() >= deadline)
}

/// Walks the tree for the pieces, passing over what cannot have any. `None` if `deadline`
/// passes first.
fn find(tree: &Tree, rope: &Rope, deadline: Option<Instant>) -> Option<Vec<Found>> {
    let mut found = Vec::new();
    let mut cursor = tree.walk();
    let mut seen = 0usize;
    loop {
        seen += 1;
        if seen.is_multiple_of(NODES_PER_CHECK) && passed(deadline) {
            return None;
        }
        let node = cursor.node();
        let inside = match node.kind() {
            "script_element" | "style_element" => {
                found.extend(element(node, rope));
                false
            }
            "fenced_code_block" => {
                found.extend(fenced(node, rope));
                false
            }
            "minus_metadata" => {
                found.extend(piece("YAML", node, rope));
                false
            }
            "plus_metadata" => {
                found.extend(piece("TOML", node, rope));
                false
            }
            "html_block" => {
                found.extend(piece("HTML", node, rope));
                false
            }
            "svelte_raw_text" => {
                found.extend(piece("JavaScript", node, rope));
                false
            }
            "start_tag" | "end_tag" | "self_closing_tag" | "text" | "comment" | "paragraph"
            | "inline" | "pipe_table" | "atx_heading" => false,
            _ => true,
        };
        if found.len() >= MAX_PIECES {
            return Some(found);
        }
        if inside && cursor.goto_first_child() {
            continue;
        }
        while !cursor.goto_next_sibling() {
            if !cursor.goto_parent() {
                return Some(found);
            }
        }
    }
}

fn children<'t>(node: Node<'t>) -> impl Iterator<Item = Node<'t>> {
    (0..node.named_child_count()).filter_map(move |i| node.named_child(i as u32))
}

fn child<'t>(node: Node<'t>, kind: &str) -> Option<Node<'t>> {
    children(node).find(|child| child.kind() == kind)
}

/// The short text of a node such as a name; nothing if it is long.
fn word(node: Node, rope: &Rope) -> String {
    let bytes = node.byte_range();
    if bytes.len() > 64 || bytes.end > rope.len_bytes() {
        return String::new();
    }
    let text = rope.byte_slice(bytes).to_string();
    text.trim_matches(['"', '\'']).to_ascii_lowercase()
}

/// The content of `node`, without what the document around it put into it.
fn piece(language: &'static str, node: Node, rope: &Rope) -> Option<Found> {
    let whole = node.byte_range();
    let end = whole.end.min(rope.len_bytes());
    let mut ranges = Vec::new();
    let mut from = whole.start;
    for quote in children(node).filter(|child| child.kind() == "block_continuation") {
        let quote = quote.byte_range();
        if quote.start > from {
            ranges.push(from..quote.start);
        }
        from = from.max(quote.end);
    }
    if end > from {
        ranges.push(from..end);
    }
    (!ranges.is_empty()).then_some(Found { language, ranges })
}

/// A script or style, in the language its tag says.
fn element(node: Node, rope: &Rope) -> Option<Found> {
    let text = child(node, "raw_text")?;
    let attribute = |name: &str| {
        let attributes = children(child(node, "start_tag")?).filter(|n| n.kind() == "attribute");
        attributes
            .filter(|n| child(*n, "attribute_name").is_some_and(|n| word(n, rope) == name))
            .find_map(|n| {
                let value = child(n, "quoted_attribute_value").or(child(n, "attribute_value"))?;
                Some(word(value, rope))
            })
    };
    let lang = attribute("lang").filter(|lang| !lang.is_empty());
    let language = if node.kind() == "style_element" {
        match lang {
            Some(lang) => language_by_tag(&lang)?.name,
            None => "CSS",
        }
    } else {
        match (lang, attribute("type").as_deref()) {
            (Some(lang), _) => language_by_tag(&lang)?.name,
            (None, None | Some("" | "module" | "text/babel" | "text/jsx")) => "JavaScript",
            (None, Some(kind)) if kind.ends_with("javascript") => "JavaScript",
            (None, Some(kind)) if kind.ends_with("json") || kind == "importmap" => "JSON",
            // Templates and the like.
            _ => return None,
        }
    };
    piece(language, text, rope)
}

/// A fenced block of Markdown that names a language we know.
fn fenced(node: Node, rope: &Rope) -> Option<Found> {
    let name = word(child(child(node, "info_string")?, "language")?, rope);
    // Such as "rust,ignore" or "{python}".
    let name = name.trim_start_matches(['{', '.']);
    let name = name.split([',', '{', '}', ':']).next().unwrap_or_default();
    piece(
        language_by_tag(name)?.name,
        child(node, "code_fence_content")?,
        rope,
    )
}
