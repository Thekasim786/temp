//! Markdown, read into blocks and drawn as our own elements: CommonMark with tables,
//! strikethrough and task lists.
//!
//! - **Nothing runs or loads:** no HTML is produced or rendered (raw HTML in the text
//!   is shown as the text it is), and images are not fetched, since that would reach
//!   whatever address the text names; an image shows as a link with its description.
//! - **Links are checked:** only `http`/`https` addresses and file paths become links,
//!   and the caller decides what a click does (a file path must still be confined to
//!   the open folder there). The address is shown on hover, so link text cannot hide
//!   where it goes. `javascript:`, `data:` and every other scheme stay plain text.
//! - **Parsed once:** [`parse`] does the work; the caller keeps the result and parses
//!   again only after the text changed. Drawing ([`render`]) does no parsing.
//! - **Bounded:** at most [`MAX_BLOCKS`] blocks; the rest of the text is shown as it
//!   was written, as one plain block, so very long text costs one more element and not
//!   thousands. Tables keep at most [`MAX_COLUMNS`] columns and [`MAX_ROWS`] rows.
//!   A whole document is read with [`parse_document`], whose blocks are kept small
//!   enough to be drawn one at a time ([`render_block`]) in a list.
//!
//! The caller cleans the text first (control characters, bidirectional overrides).

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    App, ClickEvent, ClipboardItem, Div, ElementId, FontStyle, FontWeight, HighlightStyle, Hsla,
    InteractiveElement, InteractiveText, IntoElement, ParentElement, SharedString, Stateful,
    StatefulInteractiveElement, StrikethroughStyle, Styled, StyledText, UnderlineStyle, Window,
    div, prelude::FluentBuilder, px,
};
use pulldown_cmark::{Alignment, CodeBlockKind, Event, Options, Parser, Tag, TagEnd};

use crate::theme::{self, scaled};

/// Blocks read from one text; the rest is shown as written.
pub const MAX_BLOCKS: usize = 2000;
/// Columns kept of a table.
pub const MAX_COLUMNS: usize = 32;
/// Rows kept of a table.
pub const MAX_ROWS: usize = 1000;
/// Longest link target that is followed.
const MAX_LINK: usize = 2048;
/// Characters kept of a code block's language name.
const MAX_LANGUAGE: usize = 32;
/// Nesting shown for lists and quotes; deeper levels are drawn at this depth.
const MAX_DEPTH: usize = 8;
/// Width of a list marker's column, and of one level of list indentation.
const MARKER_WIDTH: f32 = 18.;

/// Blocks read from a document; the rest is left out ([`Markdown::cut`]).
pub const MAX_DOCUMENT_BLOCKS: usize = 50_000;
/// Rows of a document's table drawn as one block; a longer table is several blocks
/// that join without a seam, so only the rows in view cost anything.
const TABLE_CHUNK: usize = 40;
/// Bytes of text kept in one block of a document.
const MAX_BLOCK_BYTES: usize = 64 * 1024;

/// Text read as Markdown.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Markdown {
    pub blocks: Vec<Block>,
    /// Some of a document was left out, being past the limits.
    pub cut: bool,
}

impl Markdown {
    /// The block of the heading an in-page link (`#some-heading`) names.
    pub fn heading(&self, anchor: &str) -> Option<usize> {
        let anchor = anchor.to_lowercase();
        let mut seen: HashMap<String, usize> = HashMap::new();
        self.blocks.iter().position(|block| {
            let BlockKind::Heading { text, .. } = &block.kind else {
                return false;
            };
            let slug = heading_slug(&text.text);
            // Headings with the same text are told apart by a number.
            let count = seen.entry(slug.clone()).or_default();
            let name = match *count {
                0 => slug,
                n => format!("{slug}-{n}"),
            };
            *count += 1;
            name == anchor
        })
    }

    /// The block shown for line `line` (0-based) of the source: the last one that
    /// starts at or before it.
    pub fn block_at_line(&self, line: u32) -> usize {
        let next = self.blocks.partition_point(|b| b.line <= line);
        let at = next.saturating_sub(1);
        // The first of the blocks starting on that line.
        match self.blocks.get(at) {
            Some(block) => self.blocks.partition_point(|b| b.line < block.line),
            None => 0,
        }
    }
}

/// A heading's name in links: lowercase, spaces as `-`, punctuation left out.
fn heading_slug(text: &str) -> String {
    text.trim()
        .to_lowercase()
        .chars()
        .filter_map(|c| match c {
            ' ' => Some('-'),
            c if c.is_alphanumeric() || c == '-' || c == '_' => Some(c),
            _ => None,
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    /// Lists this block is inside (at most [`MAX_DEPTH`]).
    pub indent: u8,
    /// Quotes this block is inside (at most [`MAX_DEPTH`]).
    pub quote: u8,
    /// The line of the source it starts on, from 0.
    pub line: u32,
    pub kind: BlockKind,
}

impl Block {
    /// Whether both look the same, wherever they are in the source.
    pub fn looks_like(&self, other: &Self) -> bool {
        self.indent == other.indent && self.quote == other.quote && self.kind == other.kind
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum BlockKind {
    Paragraph(Inline),
    Heading {
        level: u8,
        text: Inline,
    },
    /// The first block of a list item, after its marker: "•", "3.", or "○" and "✓"
    /// for open and done tasks (text marks, so no font draws them as emoji).
    Item {
        marker: SharedString,
        text: Inline,
    },
    Code {
        /// The language named after the opening fence, or empty.
        language: SharedString,
        text: SharedString,
    },
    Table {
        align: Vec<Align>,
        /// Empty when this goes on with the rows of the table block before it.
        header: Vec<Inline>,
        rows: Vec<Vec<Inline>>,
        /// Rows left out past [`MAX_ROWS`].
        more_rows: usize,
    },
    Rule,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Center,
    Right,
}

/// A run of text with inline styles and links.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Inline {
    pub text: SharedString,
    /// Styled byte ranges of `text`: sorted, not overlapping, on char boundaries.
    pub runs: Arc<[(Range<usize>, Style)]>,
    /// Links: byte ranges of `text`, sorted, not overlapping.
    pub links: Arc<[(Range<usize>, Link)]>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Style {
    pub strong: bool,
    pub emphasis: bool,
    pub strike: bool,
    pub code: bool,
    pub link: bool,
}

/// Where a link goes. Built only by [`parse_link`], so it is always one of these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    /// An `http` or `https` address, as normalized by the URL parser.
    Web(SharedString),
    /// A file path as written (relative or absolute; not yet checked against a
    /// folder), and a line number from `#L12` or `:12`.
    File {
        path: SharedString,
        line: Option<u32>,
    },
    /// A heading of the same document (only from [`parse_document`]).
    Heading(SharedString),
}

impl Link {
    /// What the link goes to, as shown on hover.
    pub fn target(&self) -> SharedString {
        match self {
            Link::Web(url) => url.clone(),
            Link::File {
                path,
                line: Some(line),
            } => format!("{path}:{line}").into(),
            Link::File { path, line: None } => path.clone(),
            Link::Heading(name) => format!("#{name}").into(),
        }
    }
}

/// Reads a message as Markdown.
pub fn parse(text: &str) -> Markdown {
    read(
        text,
        Limits {
            blocks: MAX_BLOCKS,
            block_bytes: usize::MAX,
            table_chunk: usize::MAX,
            document: false,
        },
    )
}

/// Reads a whole document as Markdown, for drawing block by block. Links to its own
/// headings work; past [`MAX_DOCUMENT_BLOCKS`] the rest is left out.
pub fn parse_document(text: &str) -> Markdown {
    read(
        text,
        Limits {
            blocks: MAX_DOCUMENT_BLOCKS,
            block_bytes: MAX_BLOCK_BYTES,
            table_chunk: TABLE_CHUNK,
            document: true,
        },
    )
}

#[derive(Clone, Copy)]
struct Limits {
    blocks: usize,
    /// Text kept in one block.
    block_bytes: usize,
    /// Rows of a table in one block.
    table_chunk: usize,
    /// A whole document: links to its own headings are kept, and text past the limits
    /// is left out instead of shown as written.
    document: bool,
}

fn read(text: &str, limits: Limits) -> Markdown {
    let options =
        Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS;
    let mut builder = Builder::new(limits);
    // Lines are counted along with the events, whose starts only move forward.
    let (mut line, mut counted) = (0u32, 0usize);
    for (event, range) in Parser::new_ext(text, options).into_offset_iter() {
        let starts = match &event {
            Event::Start(tag) => starts_block(tag),
            Event::Rule => true,
            _ => false,
        };
        if !starts {
            builder.event(event);
            continue;
        }
        if range.start > counted {
            line += text.as_bytes()[counted..range.start]
                .iter()
                .filter(|&&b| b == b'\n')
                .count() as u32;
            counted = range.start;
        }
        if builder.blocks.len() >= limits.blocks {
            builder.flush();
            if limits.document {
                builder.cut = true;
            } else {
                builder.blocks.push(Block {
                    indent: 0,
                    quote: 0,
                    line,
                    kind: BlockKind::Paragraph(Inline {
                        text: text[range.start..].trim_end().to_owned().into(),
                        ..Inline::default()
                    }),
                });
            }
            return builder.finish();
        }
        // What was read before ends here, and belongs to the line it started on.
        if event == Event::Rule {
            builder.flush_marker();
            builder.line = line;
            builder.event(event);
        } else {
            builder.event(event);
            builder.line = line;
        }
    }
    builder.flush();
    builder.flush_marker();
    builder.finish()
}

fn starts_block(tag: &Tag) -> bool {
    matches!(
        tag,
        Tag::Paragraph
            | Tag::Heading { .. }
            | Tag::BlockQuote(_)
            | Tag::CodeBlock(_)
            | Tag::HtmlBlock
            | Tag::List(_)
            | Tag::Item
            | Tag::Table(_)
    )
}

struct InlineBuilder {
    /// Bytes of text kept.
    max: usize,
    /// Text was left out.
    cut: bool,
    text: String,
    runs: Vec<(Range<usize>, Style)>,
    links: Vec<(Range<usize>, Link)>,
}

impl InlineBuilder {
    fn new(max: usize) -> Self {
        Self {
            max,
            cut: false,
            text: String::new(),
            runs: Vec::new(),
            links: Vec::new(),
        }
    }

    /// Forgets the text so far.
    fn clear(&mut self) {
        self.text.clear();
        self.runs.clear();
        self.links.clear();
    }

    fn push(&mut self, s: &str, style: Style) {
        let kept = fitting(s, self.max.saturating_sub(self.text.len()));
        self.cut |= kept.len() < s.len();
        let s = kept;
        if s.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(s);
        let end = self.text.len();
        if style == Style::default() {
            return;
        }
        if let Some((range, last)) = self.runs.last_mut()
            && *last == style
            && range.end == start
        {
            range.end = end;
            return;
        }
        self.runs.push((start..end, style));
    }

    fn is_blank(&self) -> bool {
        self.text.trim().is_empty()
    }

    /// The text so far, with trailing white space removed; leaves the builder empty.
    fn take(&mut self) -> Inline {
        let mut text = std::mem::take(&mut self.text);
        text.truncate(text.trim_end().len());
        let end = text.len();
        let clip = |r: &Range<usize>| r.start.min(end)..r.end.min(end);
        let runs: Vec<_> = self
            .runs
            .drain(..)
            .map(|(r, s)| (clip(&r), s))
            .filter(|(r, _)| !r.is_empty())
            .collect();
        let links: Vec<_> = self
            .links
            .drain(..)
            .map(|(r, l)| (clip(&r), l))
            .filter(|(r, _)| !r.is_empty())
            .collect();
        Inline {
            text: text.into(),
            runs: runs.into(),
            links: links.into(),
        }
    }
}

/// The longest start of `s` that is at most `room` bytes, on a char boundary.
fn fitting(s: &str, room: usize) -> &str {
    if s.len() <= room {
        return s;
    }
    let mut end = room;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[derive(Default)]
struct TableBuilder {
    align: Vec<Align>,
    header: Vec<Inline>,
    rows: Vec<Vec<Inline>>,
    row: Vec<Inline>,
    more_rows: usize,
}

struct Builder {
    limits: Limits,
    cut: bool,
    /// The source line of the block being read.
    line: u32,
    blocks: Vec<Block>,
    inline: InlineBuilder,
    strong: u32,
    emphasis: u32,
    strike: u32,
    /// Open links: where their text starts, and the target if it may be followed.
    links: Vec<(usize, Option<Link>)>,
    /// Open lists: the next number of an ordered one.
    lists: Vec<Option<u64>>,
    /// The marker of a list item whose first block has not come yet.
    marker: Option<SharedString>,
    quote: usize,
    heading: Option<u8>,
    code: Option<(SharedString, String)>,
    table: Option<TableBuilder>,
}

impl Builder {
    fn new(limits: Limits) -> Self {
        Self {
            limits,
            cut: false,
            line: 0,
            blocks: Vec::new(),
            inline: InlineBuilder::new(limits.block_bytes),
            strong: 0,
            emphasis: 0,
            strike: 0,
            links: Vec::new(),
            lists: Vec::new(),
            marker: None,
            quote: 0,
            heading: None,
            code: None,
            table: None,
        }
    }

    fn finish(self) -> Markdown {
        Markdown {
            blocks: self.blocks,
            cut: self.cut || self.inline.cut,
        }
    }

    fn style(&self) -> Style {
        Style {
            strong: self.strong > 0,
            emphasis: self.emphasis > 0,
            strike: self.strike > 0,
            code: false,
            link: self.links.iter().any(|(_, l)| l.is_some()),
        }
    }

    fn push(&mut self, kind: BlockKind) {
        self.blocks.push(Block {
            indent: self.lists.len().min(MAX_DEPTH) as u8,
            quote: self.quote.min(MAX_DEPTH) as u8,
            line: self.line,
            kind,
        });
    }

    /// Adds a table, as several blocks if it is long.
    fn push_table(&mut self, table: TableBuilder) {
        let mut header = table.header;
        let mut rows = table.rows;
        let first_row = self.line + 2;
        let mut part = 1;
        while rows.len() > self.limits.table_chunk {
            let rest = rows.split_off(self.limits.table_chunk);
            self.push(BlockKind::Table {
                align: table.align.clone(),
                header: std::mem::take(&mut header),
                rows: std::mem::replace(&mut rows, rest),
                more_rows: 0,
            });
            // Each row is a line of the source, after the header and the line under it.
            self.line = first_row + (part * self.limits.table_chunk) as u32;
            part += 1;
        }
        self.push(BlockKind::Table {
            align: table.align,
            header,
            rows,
            more_rows: table.more_rows,
        });
    }

    /// Ends the text read so far as a block, if there is any.
    fn flush(&mut self) {
        if self.inline.is_blank() {
            self.inline.clear();
            return;
        }
        let text = self.inline.take();
        let kind = match (self.marker.take(), self.heading) {
            (Some(marker), _) => BlockKind::Item { marker, text },
            (None, Some(level)) => BlockKind::Heading { level, text },
            (None, None) => BlockKind::Paragraph(text),
        };
        self.push(kind);
    }

    /// Shows a list item's marker on its own when what follows cannot carry it (a
    /// code block, a nested list, an empty item).
    fn flush_marker(&mut self) {
        self.flush();
        if let Some(marker) = self.marker.take() {
            self.push(BlockKind::Item {
                marker,
                text: Inline::default(),
            });
        }
    }

    fn text(&mut self, s: &str) {
        if let Some((_, code)) = &mut self.code {
            let kept = fitting(s, self.limits.block_bytes.saturating_sub(code.len()));
            self.cut |= kept.len() < s.len();
            code.push_str(kept);
        } else {
            let style = self.style();
            self.inline.push(s, style);
        }
    }

    fn event(&mut self, event: Event) {
        match event {
            Event::Start(tag) => self.start(tag),
            Event::End(tag) => self.end(tag),
            Event::Text(s) | Event::Html(s) | Event::InlineHtml(s) => self.text(&s),
            Event::Code(s) => {
                let style = Style {
                    code: true,
                    ..self.style()
                };
                self.inline.push(&s, style);
            }
            Event::SoftBreak => self.text(" "),
            Event::HardBreak => self.text("\n"),
            Event::Rule => {
                self.flush_marker();
                self.push(BlockKind::Rule);
            }
            Event::TaskListMarker(done) => {
                self.marker = Some(if done { "✓" } else { "○" }.into());
            }
            // Not enabled; shown as written if they ever come.
            Event::FootnoteReference(s) | Event::InlineMath(s) | Event::DisplayMath(s) => {
                self.text(&s)
            }
        }
    }

    fn start(&mut self, tag: Tag) {
        match tag {
            Tag::Paragraph | Tag::HtmlBlock => self.flush(),
            Tag::Heading { level, .. } => {
                self.flush();
                self.heading = Some(level as u8);
            }
            Tag::BlockQuote(_) => {
                self.flush_marker();
                self.quote += 1;
            }
            Tag::CodeBlock(kind) => {
                self.flush_marker();
                let language = match kind {
                    CodeBlockKind::Fenced(info) => info
                        .split_whitespace()
                        .next()
                        .unwrap_or("")
                        .chars()
                        .take(MAX_LANGUAGE)
                        .collect::<String>(),
                    CodeBlockKind::Indented => String::new(),
                };
                self.code = Some((language.into(), String::new()));
            }
            Tag::List(first) => {
                self.flush_marker();
                self.lists.push(first);
            }
            Tag::Item => {
                self.flush_marker();
                let marker = match self.lists.last_mut() {
                    Some(Some(n)) => {
                        let marker = format!("{n}.");
                        *n = n.saturating_add(1);
                        marker
                    }
                    _ => "•".to_owned(),
                };
                self.marker = Some(marker.into());
            }
            Tag::Table(align) => {
                self.flush_marker();
                self.table = Some(TableBuilder {
                    align: align
                        .into_iter()
                        .take(MAX_COLUMNS)
                        .map(|a| match a {
                            Alignment::Center => Align::Center,
                            Alignment::Right => Align::Right,
                            Alignment::None | Alignment::Left => Align::Left,
                        })
                        .collect(),
                    ..TableBuilder::default()
                });
            }
            Tag::TableHead | Tag::TableRow => {
                if let Some(table) = &mut self.table {
                    table.row.clear();
                }
            }
            Tag::TableCell => self.inline.clear(),
            Tag::Emphasis => self.emphasis += 1,
            Tag::Strong => self.strong += 1,
            Tag::Strikethrough => self.strike += 1,
            Tag::Link { dest_url, .. } | Tag::Image { dest_url, .. } => {
                let link = match dest_url.strip_prefix('#') {
                    Some(name) if self.limits.document => heading_link(name),
                    _ => parse_link(&dest_url),
                };
                self.links.push((self.inline.text.len(), link));
            }
            Tag::FootnoteDefinition(_)
            | Tag::DefinitionList
            | Tag::DefinitionListTitle
            | Tag::DefinitionListDefinition
            | Tag::Superscript
            | Tag::Subscript
            | Tag::MetadataBlock(_) => {}
        }
    }

    fn end(&mut self, tag: TagEnd) {
        match tag {
            TagEnd::Paragraph | TagEnd::HtmlBlock => self.flush(),
            TagEnd::Heading(_) => {
                self.flush();
                self.heading = None;
            }
            TagEnd::BlockQuote(_) => {
                self.flush_marker();
                self.quote = self.quote.saturating_sub(1);
            }
            TagEnd::CodeBlock => {
                if let Some((language, mut text)) = self.code.take() {
                    if text.ends_with('\n') {
                        text.pop();
                    }
                    self.push(BlockKind::Code {
                        language,
                        text: text.into(),
                    });
                }
            }
            TagEnd::List(_) => {
                self.flush_marker();
                self.lists.pop();
            }
            TagEnd::Item => self.flush_marker(),
            TagEnd::TableCell => {
                let cell = self.inline.take();
                if let Some(table) = &mut self.table
                    && table.row.len() < MAX_COLUMNS
                {
                    table.row.push(cell);
                }
            }
            TagEnd::TableHead => {
                if let Some(table) = &mut self.table {
                    table.header = std::mem::take(&mut table.row);
                }
            }
            TagEnd::TableRow => {
                if let Some(table) = &mut self.table {
                    let row = std::mem::take(&mut table.row);
                    if table.rows.len() < MAX_ROWS {
                        table.rows.push(row);
                    } else {
                        table.more_rows += 1;
                    }
                }
            }
            TagEnd::Table => {
                if let Some(t) = self.table.take() {
                    self.push_table(t);
                }
            }
            TagEnd::Emphasis => self.emphasis = self.emphasis.saturating_sub(1),
            TagEnd::Strong => self.strong = self.strong.saturating_sub(1),
            TagEnd::Strikethrough => self.strike = self.strike.saturating_sub(1),
            TagEnd::Link | TagEnd::Image => {
                if let Some((start, link)) = self.links.pop() {
                    if matches!(tag, TagEnd::Image) && self.inline.text.len() == start {
                        let style = self.style();
                        let style = Style {
                            link: style.link || link.is_some(),
                            ..style
                        };
                        self.inline.push("image", style);
                    }
                    if let Some(link) = link {
                        let end = self.inline.text.len();
                        if end > start {
                            self.inline.links.push((start..end, link));
                        }
                    }
                }
            }
            TagEnd::FootnoteDefinition
            | TagEnd::DefinitionList
            | TagEnd::DefinitionListTitle
            | TagEnd::DefinitionListDefinition
            | TagEnd::Superscript
            | TagEnd::Subscript
            | TagEnd::MetadataBlock(_) => {}
        }
    }
}

/// Reads a link target. Only web addresses (`http`, `https`) and file paths are
/// links; every other scheme (`javascript:`, `data:`, `mailto:`, ...) is not.
pub fn parse_link(target: &str) -> Option<Link> {
    let target = target.trim();
    if target.is_empty() || target.len() > MAX_LINK || target.contains(char::is_control) {
        return None;
    }
    if is_windows_path(target) {
        return file_link(target);
    }
    match url::Url::parse(target) {
        Ok(url) => match url.scheme() {
            "http" | "https" if url.host().is_some() => {
                Some(Link::Web(url.as_str().to_owned().into()))
            }
            "file" => {
                let line = url.fragment().and_then(line_from_fragment);
                let path = url.to_file_path().ok()?;
                Some(Link::File {
                    path: path.to_string_lossy().into_owned().into(),
                    line,
                })
            }
            // "main.rs:12" reads as a URL with the scheme "main.rs".
            _ if split_line(target).1.is_some() => file_link(target),
            _ => None,
        },
        Err(url::ParseError::RelativeUrlWithoutBase) => file_link(target),
        Err(_) => None,
    }
}

/// A link to a heading of the same document.
fn heading_link(name: &str) -> Option<Link> {
    if name.is_empty() || name.len() > MAX_LINK {
        return None;
    }
    let name = percent_decode(name)?;
    if name.contains(char::is_control) {
        return None;
    }
    Some(Link::Heading(name.into()))
}

fn is_windows_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && matches!(b[2], b'\\' | b'/')
}

fn file_link(target: &str) -> Option<Link> {
    // In-page anchors and scheme-relative addresses ("//host/x") are not files.
    if target.starts_with('#') || target.starts_with("//") || target.starts_with("\\\\") {
        return None;
    }
    let (path, fragment) = match target.split_once('#') {
        Some((path, fragment)) => (path, Some(fragment)),
        None => (target, None),
    };
    let (path, line) = match fragment.and_then(line_from_fragment) {
        Some(line) => (path, Some(line)),
        None => split_line(path),
    };
    let path = percent_decode(path)?;
    if path.is_empty() || path.contains(char::is_control) {
        return None;
    }
    Some(Link::File {
        path: path.into(),
        line,
    })
}

/// The line of a `#L12`, `#L12-L20` or `#L12C3` fragment.
fn line_from_fragment(fragment: &str) -> Option<u32> {
    let digits = fragment.strip_prefix('L')?;
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse().ok().filter(|&n| n > 0)
}

/// `path:12` or `path:12:3` as the path and line 12.
fn split_line(path: &str) -> (&str, Option<u32>) {
    let mut rest = path;
    let mut numbers = Vec::new();
    for _ in 0..2 {
        match rest.rsplit_once(':') {
            Some((head, tail))
                if !head.is_empty()
                    && !tail.is_empty()
                    && tail.bytes().all(|b| b.is_ascii_digit()) =>
            {
                numbers.push(tail);
                rest = head;
            }
            _ => break,
        }
    }
    match numbers.last().and_then(|n| n.parse::<u32>().ok()) {
        Some(line) if line > 0 => (rest, Some(line)),
        _ => (path, None),
    }
}

/// Decodes `%XX` escapes; `None` if the result is not UTF-8.
fn percent_decode(s: &str) -> Option<String> {
    if !s.contains('%') {
        return Some(s.to_owned());
    }
    let hex = |b: u8| (b as char).to_digit(16);
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).copied().and_then(hex),
                bytes.get(i + 2).copied().and_then(hex),
            )
        {
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// What a click on a link does; the caller decides, since a file path means something
/// only relative to a folder.
pub type OnLink = Rc<dyn Fn(&Link, &mut Window, &mut App)>;

/// How big things are drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Text size at 100% zoom.
    text: f32,
    /// Heading sizes, as shares of the text size: levels 1, 2, 3 and deeper.
    headings: [f32; 4],
    /// Space above a heading.
    heading_space: f32,
    /// Space between blocks, and between the items of a list.
    gap: f32,
    item_gap: f32,
    /// A line under the headings of levels 1 and 2.
    underlined: bool,
    /// Space around a table's text.
    cell_padding: f32,
}

/// For messages in a panel.
pub const COMPACT: Look = Look {
    text: theme::UI_FONT_SIZE,
    headings: [1.3, 1.15, 1., 1.],
    heading_space: 4.,
    gap: 6.,
    item_gap: 2.,
    underlined: false,
    cell_padding: 4.,
};

/// For a document in an editor tab.
pub const DOCUMENT: Look = Look {
    text: 14.,
    headings: [2., 1.5, 1.25, 1.05],
    heading_space: 12.,
    gap: 14.,
    item_gap: 5.,
    underlined: true,
    cell_padding: 8.,
};

/// Draws `markdown`. `id` must be unique among its siblings: the code blocks and links
/// inside are identified under it.
pub fn render(id: impl Into<ElementId>, markdown: &Markdown, on_link: &OnLink) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .min_w_0()
        .children((0..markdown.blocks.len()).map(|i| render_block(markdown, i, &COMPACT, on_link)))
}

/// Draws one block of `markdown` with the space below it; nothing if there is no such
/// block. The parts inside are identified by `i`, so blocks can be siblings.
pub fn render_block(markdown: &Markdown, i: usize, look: &Look, on_link: &OnLink) -> Div {
    let mut row = div().flex().min_w_0();
    let Some(block) = markdown.blocks.get(i) else {
        return row;
    };
    for _ in 0..block.quote {
        row = row.child(
            div()
                .flex_none()
                .w(px(3.))
                .mr(scaled(8.))
                .rounded_sm()
                .bg(Hsla::from(theme::muted_foreground()).opacity(0.45)),
        );
    }
    let indent = match block.kind {
        BlockKind::Item { .. } => usize::from(block.indent).saturating_sub(1),
        _ => usize::from(block.indent),
    };
    // Space below: inside the row, so quote bars run on without a break.
    let space = match (&block.kind, markdown.blocks.get(i + 1).map(|b| &b.kind)) {
        (_, None) => 0.,
        (BlockKind::Item { .. }, Some(BlockKind::Item { .. })) => look.item_gap,
        (BlockKind::Table { .. }, Some(BlockKind::Table { header, .. })) if header.is_empty() => 0.,
        _ => look.gap,
    };
    // A quote that ends here leaves the space below it without a bar.
    let ends = (markdown.blocks.get(i + 1)).is_some_and(|next| next.quote < block.quote);
    if ends {
        row = row.pb(scaled(space));
    }
    row.child(
        div()
            .flex_1()
            .min_w_0()
            .pl(scaled(MARKER_WIDTH * indent as f32))
            .when(!ends, |d| d.pb(scaled(space)))
            .when(block.quote > 0, |d| d.text_color(theme::muted_foreground()))
            .child(block_body(i, block, look, on_link)),
    )
}

fn block_body(i: usize, block: &Block, look: &Look, on_link: &OnLink) -> gpui::AnyElement {
    match &block.kind {
        BlockKind::Paragraph(text) => inline(("md-text", i), text, on_link),
        BlockKind::Heading { level, text } => {
            let size = look.headings[usize::from(level.saturating_sub(1)).min(3)];
            div()
                .when(i > 0, |d| d.pt(scaled(look.heading_space)))
                .when(look.underlined && *level <= 2, |d| {
                    d.pb(scaled(4.)).border_b_1().border_color(theme::border())
                })
                .text_size(scaled(look.text * size))
                .font_weight(FontWeight::SEMIBOLD)
                .child(inline(("md-text", i), text, on_link))
                .into_any_element()
        }
        BlockKind::Item { marker, text } => div()
            .flex()
            .child(
                div()
                    .flex_none()
                    .min_w(scaled(MARKER_WIDTH))
                    .pr_1()
                    .text_color(theme::muted_foreground())
                    .child(marker.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(inline(("md-text", i), text, on_link)),
            )
            .into_any_element(),
        BlockKind::Code { language, text } => {
            let copied = text.clone();
            div()
                .flex()
                .flex_col()
                .rounded_sm()
                .border_1()
                .border_color(theme::border())
                .bg(theme::code_block_background())
                .child(
                    div()
                        .px_2()
                        .flex()
                        .justify_between()
                        .text_size(scaled(11.))
                        .text_color(theme::muted_foreground())
                        .child(language.clone())
                        .child(
                            div()
                                .id(("md-copy", i))
                                .cursor_pointer()
                                .hover(|d| d.text_color(theme::foreground()))
                                .child("Copy")
                                .on_click(move |_: &ClickEvent, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copied.to_string(),
                                    ))
                                }),
                        ),
                )
                .child(
                    div()
                        .id(("md-code", i))
                        .overflow_x_scroll()
                        .restrict_scroll_to_axis()
                        .px_2()
                        .pb_1()
                        .font_family(theme::FONT_FAMILY)
                        .text_size(scaled(look.text - 1.))
                        .child(div().whitespace_nowrap().child(text.clone())),
                )
                .into_any_element()
        }
        BlockKind::Table {
            align,
            header,
            rows,
            more_rows,
        } => {
            let columns = header
                .len()
                .max(rows.iter().map(Vec::len).max().unwrap_or(0))
                .clamp(1, MAX_COLUMNS);
            let mut grid = div()
                .grid()
                .grid_cols(columns as u16)
                .when(!header.is_empty(), |d| d.border_t_1())
                .border_l_1()
                .border_color(theme::border());
            let empty = Inline::default();
            let head = (!header.is_empty()).then_some(header);
            // Row 0 is the header, whether it is drawn or not.
            let first = usize::from(head.is_none());
            for (r, row) in (first..).zip(head.into_iter().chain(rows)) {
                for c in 0..columns {
                    let text = row.get(c).unwrap_or(&empty);
                    let cell = div()
                        .min_w_0()
                        .px(scaled(look.cell_padding))
                        .py(scaled(look.cell_padding / 4.))
                        .border_r_1()
                        .border_b_1()
                        .border_color(theme::border())
                        .when(r == 0, |d| {
                            d.font_weight(FontWeight::SEMIBOLD)
                                .bg(theme::code_block_background())
                        });
                    let cell = match align.get(c) {
                        Some(Align::Center) => cell.text_center(),
                        Some(Align::Right) => cell.text_right(),
                        _ => cell,
                    };
                    // Unique per cell: rows and columns are both bounded.
                    let id = ("md-cell", (i * (MAX_ROWS + 1) + r) * MAX_COLUMNS + c);
                    grid = grid.child(cell.child(inline(id, text, on_link)));
                }
            }
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(grid)
                .when(*more_rows > 0, |d| {
                    d.child(
                        div()
                            .text_color(theme::muted_foreground())
                            .child(format!("{more_rows} more rows are not shown.")),
                    )
                })
                .into_any_element()
        }
        BlockKind::Rule => div()
            .my(scaled(4.))
            .h(px(1.))
            .bg(theme::border())
            .into_any_element(),
    }
}

/// One run of styled text; links in it can be clicked and show their target on hover.
fn inline(id: (&'static str, usize), text: &Inline, on_link: &OnLink) -> gpui::AnyElement {
    let mut highlights = Vec::with_capacity(text.runs.len());
    let mut fonts = Vec::new();
    for (range, style) in text.runs.iter() {
        let mut h = HighlightStyle::default();
        if style.strong {
            h.font_weight = Some(FontWeight::SEMIBOLD);
        }
        if style.emphasis {
            h.font_style = Some(FontStyle::Italic);
        }
        if style.strike {
            h.strikethrough = Some(StrikethroughStyle {
                thickness: px(1.),
                color: None,
            });
        }
        if style.code {
            h.background_color = Some(theme::code_block_background().into());
            fonts.push((range.clone(), SharedString::from(theme::FONT_FAMILY)));
        }
        if style.link {
            h.color = Some(theme::link_foreground().into());
            h.underline = Some(UnderlineStyle {
                thickness: px(1.),
                color: None,
                wavy: false,
            });
        }
        highlights.push((range.clone(), h));
    }
    let styled = StyledText::new(text.text.clone())
        .with_highlights(highlights)
        .with_font_family_overrides(fonts);
    if text.links.is_empty() {
        return styled.into_any_element();
    }
    let links = text.links.clone();
    let ranges = links.iter().map(|(r, _)| r.clone()).collect();
    let on_link = on_link.clone();
    let hover = links.clone();
    InteractiveText::new(id, styled)
        .on_click(ranges, move |ix, window, cx| {
            if let Some((_, link)) = links.get(ix) {
                on_link(link, window, cx);
            }
        })
        .tooltip(move |ix, _, cx| {
            hover
                .iter()
                .find(|(r, _)| r.contains(&ix))
                .map(|(_, link)| crate::tooltip(link.target(), cx))
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(md: &str) -> Vec<BlockKind> {
        parse(md).blocks.into_iter().map(|b| b.kind).collect()
    }

    fn para(kind: &BlockKind) -> &Inline {
        match kind {
            BlockKind::Paragraph(t) | BlockKind::Item { text: t, .. } => t,
            BlockKind::Heading { text, .. } => text,
            other => panic!("not text: {other:?}"),
        }
    }

    #[test]
    fn blocks_are_read() {
        let md = "# Title\n\nSome *text* and **bold**.\n\n```rust\nfn main() {}\n```\n\n---\n\n> quoted\n";
        let blocks = parse(md).blocks;
        assert!(
            matches!(&blocks[0].kind, BlockKind::Heading { level: 1, text } if text.text == "Title")
        );
        assert_eq!(para(&blocks[1].kind).text, "Some text and bold.");
        assert!(matches!(
            &blocks[2].kind,
            BlockKind::Code { language, text } if language == "rust" && text == "fn main() {}"
        ));
        assert_eq!(blocks[3].kind, BlockKind::Rule);
        assert_eq!(blocks[4].quote, 1);
        assert_eq!(para(&blocks[4].kind).text, "quoted");
    }

    #[test]
    fn inline_styles_are_ranges_of_the_text() {
        let md = "a *b* **c** `d` ~~e~~";
        let kinds = kinds(md);
        let t = para(&kinds[0]);
        assert_eq!(t.text, "a b c d e");
        let styled: Vec<(&str, Style)> = t
            .runs
            .iter()
            .map(|(r, s)| (&t.text[r.clone()], *s))
            .collect();
        assert_eq!(
            styled,
            vec![
                (
                    "b",
                    Style {
                        emphasis: true,
                        ..Style::default()
                    }
                ),
                (
                    "c",
                    Style {
                        strong: true,
                        ..Style::default()
                    }
                ),
                (
                    "d",
                    Style {
                        code: true,
                        ..Style::default()
                    }
                ),
                (
                    "e",
                    Style {
                        strike: true,
                        ..Style::default()
                    }
                ),
            ]
        );
    }

    #[test]
    fn lists_have_markers_and_depth() {
        let md = "- one\n- two\n  1. inner\n  2. next\n- [x] done\n- [ ] todo\n";
        let blocks = parse(md).blocks;
        let items: Vec<(u8, String, String)> = blocks
            .iter()
            .map(|b| match &b.kind {
                BlockKind::Item { marker, text } => {
                    (b.indent, marker.to_string(), text.text.to_string())
                }
                other => panic!("not an item: {other:?}"),
            })
            .collect();
        assert_eq!(
            items,
            vec![
                (1, "•".into(), "one".into()),
                (1, "•".into(), "two".into()),
                (2, "1.".into(), "inner".into()),
                (2, "2.".into(), "next".into()),
                (1, "✓".into(), "done".into()),
                (1, "○".into(), "todo".into()),
            ]
        );
    }

    #[test]
    fn an_item_starting_with_code_keeps_its_marker() {
        let md = "1. ```\n   x\n   ```\n";
        let kinds = kinds(md);
        assert!(
            matches!(&kinds[0], BlockKind::Item { marker, text } if marker == "1." && text.text.is_empty())
        );
        assert!(matches!(&kinds[1], BlockKind::Code { text, .. } if text == "x"));
    }

    #[test]
    fn tables_are_read_and_bounded() {
        let md = "| a | b |\n|:-|-:|\n| 1 | **2** |\n";
        let small = kinds(md);
        let BlockKind::Table {
            align,
            header,
            rows,
            more_rows,
        } = &small[0]
        else {
            panic!("not a table: {small:?}");
        };
        assert_eq!(align, &vec![Align::Left, Align::Right]);
        assert_eq!(header[1].text, "b");
        assert_eq!(rows[0][1].text, "2");
        assert_eq!(*more_rows, 0);

        let mut big = String::from("|x|\n|-|\n");
        for i in 0..MAX_ROWS + 5 {
            big.push_str(&format!("|{i}|\n"));
        }
        let big = kinds(&big);
        let BlockKind::Table {
            rows, more_rows, ..
        } = &big[0]
        else {
            panic!("not a table");
        };
        assert_eq!(rows.len(), MAX_ROWS);
        assert_eq!(*more_rows, 5);
    }

    #[test]
    fn html_is_shown_as_text() {
        let kinds = kinds("<script>alert(1)</script>\n\nx <b>y</b>");
        assert_eq!(para(&kinds[0]).text, "<script>alert(1)</script>");
        assert_eq!(para(&kinds[1]).text, "x <b>y</b>");
    }

    #[test]
    fn only_web_and_file_links_are_followed() {
        assert_eq!(
            parse_link("https://example.com/a b"),
            Some(Link::Web("https://example.com/a%20b".into()))
        );
        for bad in [
            "javascript:alert(1)",
            "data:text/html,x",
            "mailto:a@b.c",
            "vbscript:x",
            "#section",
            "//evil.example/x",
            "\\\\server\\share\\x",
            "http://",
            "",
            "a\u{0}b",
        ] {
            assert_eq!(parse_link(bad), None, "{bad}");
        }
        let file = |path: &str, line| {
            Some(Link::File {
                path: path.into(),
                line,
            })
        };
        assert_eq!(parse_link("src/main.rs"), file("src/main.rs", None));
        assert_eq!(parse_link("src/main.rs#L42"), file("src/main.rs", Some(42)));
        assert_eq!(
            parse_link("src/main.rs#L4-L9"),
            file("src/main.rs", Some(4))
        );
        assert_eq!(parse_link("main.rs:12"), file("main.rs", Some(12)));
        assert_eq!(parse_link("main.rs:12:3"), file("main.rs", Some(12)));
        assert_eq!(parse_link("my%20file.rs"), file("my file.rs", None));
        assert_eq!(parse_link("C:\\x\\y.rs:7"), file("C:\\x\\y.rs", Some(7)));
        assert_eq!(parse_link("bad%FF.rs"), None);
    }

    #[test]
    fn links_cover_their_text_and_bad_ones_are_plain() {
        let kinds = kinds("see [the docs](https://example.com) or [this](javascript:x)");
        let t = para(&kinds[0]);
        assert_eq!(t.text, "see the docs or this");
        assert_eq!(t.links.len(), 1);
        let (range, link) = &t.links[0];
        assert_eq!(&t.text[range.clone()], "the docs");
        assert_eq!(link, &Link::Web("https://example.com/".into()));
        // The rejected link is not styled as one.
        assert!(
            t.runs
                .iter()
                .all(|(r, s)| !s.link || &t.text[r.clone()] == "the docs")
        );
    }

    #[test]
    fn images_are_not_loaded() {
        let kinds = kinds("![](https://example.com/x.png) ![logo](https://example.com/l.png)");
        let t = para(&kinds[0]);
        assert_eq!(t.text, "image logo");
        assert_eq!(t.links.len(), 2);
    }

    #[test]
    fn long_text_is_bounded() {
        let md: String = (0..MAX_BLOCKS + 50).map(|i| format!("p{i}\n\n")).collect();
        let blocks = parse(&md).blocks;
        assert_eq!(blocks.len(), MAX_BLOCKS + 1);
        let rest = para(&blocks[MAX_BLOCKS].kind);
        assert!(rest.text.starts_with(&format!("p{MAX_BLOCKS}")));
        assert!(rest.text.ends_with(&format!("p{}", MAX_BLOCKS + 49)));
    }

    #[test]
    fn deep_nesting_is_bounded() {
        let md = format!("{}deep", "> ".repeat(100));
        let blocks = parse(&md).blocks;
        assert_eq!(blocks.len(), 1);
        assert_eq!(usize::from(blocks[0].quote), MAX_DEPTH);
    }

    #[test]
    fn unfinished_text_still_reads() {
        // Streaming: the answer stops anywhere.
        for md in ["```py\nprint(1", "**bold", "[link](http", "| a |\n|-", "- "] {
            let _ = parse(md);
        }
        let kinds = kinds("```py\nprint(1");
        assert!(matches!(&kinds[0], BlockKind::Code { text, .. } if text == "print(1"));
    }

    #[test]
    fn runs_stay_on_char_boundaries_after_trimming() {
        let kinds = kinds("**héllo  **  \n");
        let t = para(&kinds[0]);
        for (r, _) in t.runs.iter() {
            assert!(t.text.is_char_boundary(r.start) && t.text.is_char_boundary(r.end));
            assert!(r.end <= t.text.len());
        }
    }

    #[test]
    fn blocks_know_their_source_line() {
        let md = "# A\n\ntext\nmore\n\n- one\n- two\n\n---\n\n```\ncode\n```\nlast\n";
        let parsed = parse_document(md);
        let lines: Vec<u32> = parsed.blocks.iter().map(|b| b.line).collect();
        assert_eq!(lines, vec![0, 2, 5, 6, 8, 10, 13]);
        assert_eq!(parsed.block_at_line(0), 0);
        assert_eq!(parsed.block_at_line(4), 1);
        assert_eq!(parsed.block_at_line(11), 5);
        assert_eq!(parsed.block_at_line(500), 6);
        assert_eq!(Markdown::default().block_at_line(3), 0);
    }

    #[test]
    fn heading_links_work_in_documents_only() {
        let md = "[go](#set-up--run) [x](#)\n\n## Set up & run\n\n## Twice\n\n## Twice\n";
        let parsed = parse_document(md);
        let text = para(&parsed.blocks[0].kind);
        assert_eq!(text.links.len(), 1);
        assert_eq!(text.links[0].1, Link::Heading("set-up--run".into()));
        assert_eq!(parsed.heading("set-up--run"), Some(1));
        assert_eq!(parsed.heading("Twice"), Some(2));
        assert_eq!(parsed.heading("twice-1"), Some(3));
        assert_eq!(parsed.heading("twice-2"), None);
        assert!(para(&parse(md).blocks[0].kind).links.is_empty());
    }

    #[test]
    fn a_long_table_is_drawn_in_parts() {
        let rows: String = (0..TABLE_CHUNK * 2 + 1)
            .map(|i| format!("|{i}|\n"))
            .collect();
        let md = format!("|h|\n|-|\n{rows}");
        let blocks = parse_document(&md).blocks;
        let sizes: Vec<(usize, usize)> = blocks
            .iter()
            .map(|b| match &b.kind {
                BlockKind::Table { header, rows, .. } => (header.len(), rows.len()),
                other => panic!("not a table: {other:?}"),
            })
            .collect();
        assert_eq!(sizes, vec![(1, TABLE_CHUNK), (0, TABLE_CHUNK), (0, 1)]);
        let lines: Vec<u32> = blocks.iter().map(|b| b.line).collect();
        let chunk = TABLE_CHUNK as u32;
        assert_eq!(lines, vec![0, 2 + chunk, 2 + chunk * 2]);
        assert_eq!(parse(&md).blocks.len(), 1);
    }

    #[test]
    fn documents_past_the_limits_are_cut() {
        let long = "é".repeat(MAX_BLOCK_BYTES);
        let parsed = parse_document(&long);
        assert!(parsed.cut);
        assert_eq!(para(&parsed.blocks[0].kind).text.len(), MAX_BLOCK_BYTES);
        let parsed = parse_document(&format!("```\n{long}\n```"));
        assert!(parsed.cut);
        let many: String = (0..MAX_DOCUMENT_BLOCKS + 5).map(|_| "p\n\n").collect();
        let parsed = parse_document(&many);
        assert!(parsed.cut);
        assert_eq!(parsed.blocks.len(), MAX_DOCUMENT_BLOCKS);
        assert!(!parse_document("short").cut);
    }
}
