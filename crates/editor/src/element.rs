//! Draws the editor: gutter (line numbers, fold chevrons), visible rows with syntax
//! colors, find matches, selections, cursors and scrollbar.
//!
//! Only rows inside the viewport are shaped, highlighted and painted, so cost per frame
//! depends on window size, not file size. Rows come from the display map (folds hidden,
//! long lines wrapped); a line longer than [`LONG_LINE_CHARS`] is never copied whole,
//! only the slice on screen is read and shaped.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use gpui::{
    App, Bounds, ContentMask, DispatchPhase, ElementId, ElementInputHandler, Entity,
    GlobalElementId, Hsla, InspectorElementId, LayoutId, MouseDownEvent, MouseMoveEvent, PaintQuad,
    Pixels, Point, Position, ShapedLine, Style, TextAlign, TextRun, TransformationMatrix,
    UnderlineStyle, Window, fill, point, px, relative, size,
};

use crate::decorations;
use crate::display_map::{self, LONG_LINE_CHARS, is_fold_header};
use crate::editor::Editor;
use crate::guides;
use crate::sticky::{self, Stuck};
use crate::view_options::Whitespace;
use text::line_diff::{ChangeKind, LineChange};
use text::{Rope, Selection, line_len, line_text};
use ui::{Icon, theme};

use crate::intel::{Diagnostic, InlayHint, Severity};
use crate::intel_view::squiggle_color;
use crate::lens::LensAction;
use crate::minimap::{self, Geometry};
use crate::semantic;

/// Code lenses drawn after one line.
const MAX_LENSES_A_LINE: usize = 6;

const GUTTER_PADDING: f32 = 16.0;
const TEXT_PADDING: f32 = 8.0;
const SINGLE_LINE_PADDING: f32 = 6.0;
const CURSOR_WIDTH: f32 = 2.0;
const SCROLLBAR_WIDTH: f32 = 14.0;
const MIN_THUMB_HEIGHT: f32 = 24.0;
const FOLD_ICON: f32 = 14.0;
/// Room between the line numbers and the fold chevrons for the change bars.
const CHANGE_BAR_AREA: f32 = 6.0;
/// Breakpoint dots, in the gutter's left padding.
const BREAKPOINT_DOT: f32 = 10.0;
const CHANGE_BAR_WIDTH: f32 = 3.0;
/// Keep the cursor this far from the left/right edge when scrolling horizontally.
const H_SCROLL_MARGIN: f32 = 48.0;
/// Extra columns shaped on each side of the visible part of a long line.
const SLICE_MARGIN: usize = 16;
/// How far below a line to look for the next non-blank line when deciding whether it
/// starts a foldable region (per visible line, per frame).
const FOLD_HEADER_SCAN: usize = 200;

/// Text as drawn: tabs expanded to spaces and inlay hints put in, plus a map from char
/// column to byte offset in the drawn text (one entry per char, plus one for the end).
///
/// A column's byte is where a cursor before that char is drawn: before any hint at
/// that column, so typing at a type hint's spot goes before the hint.
pub struct DisplayLine {
    pub text: String,
    col_to_byte: Vec<usize>,
    inlays: Vec<InlaySpan>,
}

/// An inlay hint in a [`DisplayLine`]: the column it comes before, its bytes in the
/// drawn text (padding included) and those of its label.
struct InlaySpan {
    col: usize,
    bytes: Range<usize>,
    label: Range<usize>,
}

impl DisplayLine {
    pub fn new(source: &str, tab: usize) -> Self {
        Self::with_inlays(source, &[], tab)
    }

    /// `inlays` are (column, hint) pairs sorted by column; hints past the end go at
    /// the end. Hints do not move tab stops, which are `tab` columns apart: tabs line up
    /// as in the text.
    pub fn with_inlays(source: &str, inlays: &[(usize, &InlayHint)], tab: usize) -> Self {
        let mut text = String::with_capacity(source.len());
        let mut col_to_byte = Vec::with_capacity(source.len() + 1);
        let mut spans = Vec::with_capacity(inlays.len());
        let mut next = inlays.iter().peekable();
        let mut put = |text: &mut String, col: usize, hint: &InlayHint| {
            let start = text.len();
            if hint.padding_left {
                text.push(' ');
            }
            let label_start = text.len();
            text.push_str(&hint.label);
            let label_end = text.len();
            if hint.padding_right {
                text.push(' ');
            }
            spans.push(InlaySpan {
                col,
                bytes: start..text.len(),
                label: label_start..label_end,
            });
        };
        let mut visual = 0;
        let mut cols = 0;
        for (col, ch) in source.chars().enumerate() {
            col_to_byte.push(text.len());
            while let Some((_, hint)) = next.next_if(|(c, _)| *c <= col) {
                put(&mut text, col, hint);
            }
            if ch == '\t' {
                let n = tab - visual % tab;
                text.extend(std::iter::repeat_n(' ', n));
                visual += n;
            } else {
                text.push(ch);
                visual += 1;
            }
            cols = col + 1;
        }
        col_to_byte.push(text.len());
        for (_, hint) in next {
            put(&mut text, cols, hint);
        }
        Self {
            text,
            col_to_byte,
            inlays: spans,
        }
    }

    #[cfg(test)]
    pub fn len_chars(&self) -> usize {
        self.col_to_byte.len() - 1
    }

    pub fn byte_for_col(&self, col: usize) -> usize {
        self.col_to_byte[col.min(self.col_to_byte.len() - 1)]
    }

    pub fn col_for_byte(&self, byte: usize) -> usize {
        self.col_to_byte
            .partition_point(|&b| b <= byte)
            .saturating_sub(1)
    }

    /// The bytes of each hint's label, for its background.
    fn inlay_labels(&self) -> impl Iterator<Item = Range<usize>> + '_ {
        self.inlays.iter().map(|s| s.label.clone())
    }

    /// Text runs for per-char colors (hints in `inlay`), merging neighbors of the same
    /// color.
    fn runs(&self, colors: &[Hsla], font: &gpui::Font, inlay: Hsla) -> Vec<TextRun> {
        let mut runs: Vec<TextRun> = Vec::new();
        let mut push = |len: usize, color: Hsla| {
            if len == 0 {
                return;
            }
            match runs.last_mut() {
                Some(run) if run.color == color => run.len += len,
                _ => runs.push(TextRun {
                    len,
                    font: font.clone(),
                    color,
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }),
            }
        };
        let mut spans = self.inlays.iter().peekable();
        for (col, color) in colors.iter().enumerate() {
            let mut start = self.byte_for_col(col);
            while let Some(span) = spans.next_if(|s| s.col <= col) {
                push(span.bytes.len(), inlay);
                start = span.bytes.end;
            }
            push(self.byte_for_col(col + 1).saturating_sub(start), *color);
        }
        for span in spans {
            push(span.bytes.len(), inlay);
        }
        runs
    }
}

/// The runs covering bytes `start..end` of the text `runs` describe.
fn slice_runs(runs: &[TextRun], start: usize, end: usize) -> Vec<TextRun> {
    let mut out = Vec::new();
    let mut at = 0;
    for run in runs {
        let (s, e) = (at, at + run.len);
        at = e;
        let (s, e) = (s.max(start), e.min(end));
        if s < e {
            out.push(TextRun {
                len: e - s,
                ..run.clone()
            });
        }
        if at >= end {
            break;
        }
    }
    out
}

#[derive(Clone)]
pub struct ScrollbarLayout {
    pub track: Bounds<Pixels>,
    pub thumb: Bounds<Pixels>,
    /// Maximum vertical scroll offset in pixels.
    pub scroll_range: f32,
}

/// One painted row: all of a line, one wrapped part of it, or the visible slice of a
/// long one.
/// Where the minimap is.
#[derive(Clone)]
pub struct MinimapLayout {
    pub bounds: Bounds<Pixels>,
    pub(crate) geometry: Geometry,
    pub slider: ScrollbarLayout,
}

pub struct RowLayout {
    pub line: usize,
    /// The line's char columns this row shows.
    pub cols: Range<usize>,
    /// The row ends its line: a cursor at `cols.end` is drawn here, not on the next row.
    pub ends_line: bool,
    pub y: f32,
    /// Absolute x where `cols.start` is drawn.
    pub x0: f32,
    dl: Rc<DisplayLine>,
    /// The line column `dl`'s column 0 stands for (non-zero for a slice of a long line).
    col_base: usize,
    /// Where this row starts in `dl.text`.
    b0: usize,
    shaped: ShapedLine,
}

impl RowLayout {
    /// Absolute x of line column `col` (clamped to this row).
    pub fn x_for(&self, col: usize) -> f32 {
        let col = col.clamp(self.cols.start, self.cols.end);
        let byte = self.dl.byte_for_col(col - self.col_base) - self.b0;
        self.x0 + f32::from(self.shaped.x_for_index(byte))
    }

    /// The line column nearest absolute x. On a row that does not end its line, the
    /// row's last column at most, so a click past its end stays on it.
    pub fn col_for_x(&self, x: f32) -> usize {
        let index = self.shaped.closest_index_for_x(px((x - self.x0).max(0.)));
        let col = self.col_base + self.dl.col_for_byte(self.b0 + index);
        let col = col.clamp(self.cols.start, self.cols.end);
        if !self.ends_line && col == self.cols.end && col > self.cols.start {
            col - 1
        } else {
            col
        }
    }

    pub fn contains(&self, col: usize) -> bool {
        self.cols.contains(&col) || (self.ends_line && col == self.cols.end)
    }
}

/// Something in the gutter or text that toggles a fold when clicked.
#[derive(Clone, Copy)]
pub struct FoldHit {
    pub bounds: Bounds<Pixels>,
    pub line: usize,
}

/// Geometry from the last paint, used to map mouse and IME positions back to text.
pub struct LayoutCache {
    /// The whole editor.
    pub bounds: Bounds<Pixels>,
    pub text_bounds: Bounds<Pixels>,
    pub gutter_bounds: Bounds<Pixels>,
    pub line_height: f32,
    /// Display row of `rows[0]`, and the absolute y of its top.
    pub first_row: usize,
    pub row0_y: f32,
    pub rows: Vec<RowLayout>,
    pub scrollbar: Option<ScrollbarLayout>,
    pub minimap: Option<MinimapLayout>,
    pub fold_hits: Vec<FoldHit>,
    /// Code lenses that do something.
    pub lens_hits: Vec<(Bounds<Pixels>, Arc<LensAction>)>,
    /// Change bars in the gutter, with the start of the change each shows (a click
    /// opens the change peek).
    pub change_hits: Vec<(Bounds<Pixels>, usize)>,
    /// Width of the strip at the gutter's left where a click sets a breakpoint (0 where
    /// there are none: inputs and diff editors).
    pub breakpoint_margin: f32,
    /// Headers stuck at the top, the one in front first.
    pub sticky: Vec<(Bounds<Pixels>, usize)>,
}

impl LayoutCache {
    /// What the code lens at `position` does.
    pub fn lens_at(&self, position: Point<Pixels>) -> Option<&Arc<LensAction>> {
        if self.sticky_line_at(position).is_some() || !self.text_bounds.contains(&position) {
            return None;
        }
        (self.lens_hits.iter())
            .find(|(bounds, _)| bounds.contains(&position))
            .map(|(_, action)| action)
    }

    /// The line of the header stuck at the top that is at `position`.
    pub fn sticky_line_at(&self, position: Point<Pixels>) -> Option<usize> {
        (self.sticky.iter())
            .find(|(bounds, _)| bounds.contains(&position))
            .map(|(_, line)| *line)
    }

    /// The line whose breakpoint spot is at `position`, if any.
    pub fn breakpoint_line_at(&self, position: Point<Pixels>) -> Option<usize> {
        let x = f32::from(position.x - self.gutter_bounds.left());
        if self.breakpoint_margin <= 0. || x < 0. || x >= self.breakpoint_margin {
            return None;
        }
        if !self.gutter_bounds.contains(&position) || self.sticky_line_at(position).is_some() {
            return None;
        }
        self.row_at_y(f32::from(position.y)).map(|r| r.line)
    }
}

impl LayoutCache {
    /// The painted row showing line column `col` of `line`.
    pub fn row_for(&self, line: usize, col: usize) -> Option<&RowLayout> {
        let from = self.rows.partition_point(|r| r.line < line);
        self.rows[from..]
            .iter()
            .take_while(|r| r.line == line)
            .find(|r| r.contains(col))
    }

    /// The painted row at absolute y, if any.
    pub fn row_at_y(&self, y: f32) -> Option<&RowLayout> {
        let i = ((y - self.row0_y) / self.line_height).floor();
        (i >= 0.).then(|| self.rows.get(i as usize)).flatten()
    }
}

/// A header stuck at the top, over the text.
struct StickyRow {
    background: PaintQuad,
    number: (Point<Pixels>, ShapedLine),
    text: (Point<Pixels>, ShapedLine),
}

pub struct EditorElement {
    pub editor: Entity<Editor>,
}

pub struct Prepaint {
    gutter_bounds: Bounds<Pixels>,
    text_bounds: Bounds<Pixels>,
    background_quads: Vec<PaintQuad>,
    gutter_lines: Vec<(Point<Pixels>, ShapedLine)>,
    gutter_icons: Vec<(Bounds<Pixels>, Icon, Hsla)>,
    /// Change bars (lines that differ from git's copy).
    gutter_quads: Vec<PaintQuad>,
    text_lines: Vec<(Point<Pixels>, ShapedLine)>,
    cursors: Vec<PaintQuad>,
    sticky: Vec<StickyRow>,
    /// Dots for blanks.
    marks_over_text: Vec<PaintQuad>,
    /// Wavy underlines under problems: origin, width, style.
    squiggles: Vec<(Point<Pixels>, Pixels, UnderlineStyle)>,
    scrollbar_thumb: Option<PaintQuad>,
    minimap: Vec<PaintQuad>,
    /// Problem marks on the scrollbar.
    scroll_marks: Vec<PaintQuad>,
    cache: Option<LayoutCache>,
}

/// What is drawn in filler row `row` (above `line`, or after the text from
/// `text_rows` on), in the inline diff view.
fn removed_row<'a>(
    diff: &'a crate::DiffDecor,
    rope: &Rope,
    display: &crate::display_map::DisplayMap,
    row: usize,
    text_rows: usize,
    line: usize,
) -> Option<&'a crate::RemovedRow> {
    use crate::RemovedLines;
    if diff.removed.is_empty() {
        return None;
    }
    let (at, k) = if row >= text_rows {
        (RemovedLines::AFTER_END, row - text_rows)
    } else {
        let block = display
            .first_row(line)
            .checked_sub(display.spacer_rows(line))?;
        (rope.line_to_char(line), row.checked_sub(block)?)
    };
    let i = diff.removed.binary_search_by_key(&at, |r| r.at).ok()?;
    diff.removed[i].rows.get(k)
}

/// The colors of `lines` (sorted) from the highlights in `bytes`, per line. Later ones
/// in a line take precedence.
fn line_colors(
    syntax: &syntax::Syntax,
    capture_colors: &[Option<Hsla>],
    rope: &Rope,
    lines: &[usize],
    bytes: Range<usize>,
) -> Vec<Vec<(Range<usize>, Hsla)>> {
    let mut out = vec![Vec::new(); lines.len()];
    for (range, capture) in syntax.highlights(rope, bytes) {
        let Some(color) = capture_colors.get(capture as usize).copied().flatten() else {
            continue;
        };
        let first_line = rope.byte_to_line(range.start);
        let last_line = rope.byte_to_line(range.end);
        let from = lines.partition_point(|&l| l < first_line);
        for (i, _) in lines[from..]
            .iter()
            .enumerate()
            .take_while(|(_, l)| **l <= last_line)
        {
            out[from + i].push((range.clone(), color));
        }
    }
    out
}

/// How strong the colors are in the minimap: it is not to be read.
const MINIMAP_STRENGTH: f32 = 0.6;

/// The bars of `rows`, in the colors of the syntax.
fn minimap_rows(
    syntax: Option<&syntax::Syntax>,
    capture_colors: &[Option<Hsla>],
    rope: &Rope,
    display: &display_map::DisplayMap,
    rows: Range<usize>,
) -> Vec<Rc<[minimap::Bar]>> {
    let foreground: Hsla = theme::foreground().into();
    let texts = minimap::row_texts(rope, display, rows);
    let mut lines: Vec<usize> = texts.iter().flatten().map(|t| t.line).collect();
    lines.dedup();
    let place = |t: &minimap::RowText| {
        let start = rope.line_to_char(t.line);
        start + t.cols.start..start + t.cols.end
    };
    let mut colored = vec![Vec::new(); lines.len()];
    let (first, last) = (texts.iter().flatten().next(), texts.iter().flatten().last());
    if let (Some(syntax), Some(first), Some(last)) = (syntax, first, last) {
        let bytes = rope.char_to_byte(place(first).start)..rope.char_to_byte(place(last).end);
        if bytes.len() <= minimap::MAX_COLORED_BYTES {
            colored = line_colors(syntax, capture_colors, rope, &lines, bytes);
        }
    }
    let bars = |text: &minimap::RowText| {
        let chars = place(text);
        let highlights = (lines.binary_search(&text.line)).map_or(&[][..], |i| &colored[i]);
        let mut colors = colors_for(rope, highlights, chars.start, chars.end, foreground);
        for color in &mut colors {
            color.a *= MINIMAP_STRENGTH;
        }
        let text_chars = rope.slice(chars).chars().zip(colors);
        minimap::bars(text_chars, text.indent, display.tab_width())
    };
    (texts.iter())
        .map(|text| text.as_ref().map_or_else(|| [].into(), bars))
        .collect()
}

/// Lines of the older version further apart than this are highlighted separately.
const OLDER_LINES_APART: usize = 200;

/// The older version's lines on screen in the inline diff view.
struct OlderLines<'a> {
    rope: &'a Rope,
    /// Changed words, char ranges, sorted.
    words: &'a [Range<usize>],
    /// Those lines, sorted, and the colors of each.
    lines: Vec<usize>,
    colors: Vec<Vec<(Range<usize>, Hsla)>>,
    /// Columns between tab stops.
    tab: usize,
    /// The line drawn last (the rows of a wrapped line share it).
    current: Option<(usize, DisplayLine, Vec<TextRun>)>,
}

impl<'a> OlderLines<'a> {
    fn new(
        buffer: &'a crate::Buffer,
        words: &'a [Range<usize>],
        rows: &[Option<&crate::RemovedRow>],
    ) -> Self {
        let rope = &buffer.doc().rope;
        let mut lines: Vec<usize> = rows
            .iter()
            .flatten()
            .filter_map(|row| match row {
                crate::RemovedRow::Text { line, .. } => Some(*line),
                crate::RemovedRow::More(_) => None,
            })
            .filter(|&line| line < rope.len_lines())
            .collect();
        lines.sort_unstable();
        lines.dedup();
        let colors = match &buffer.syntax {
            Some(syntax) => lines
                .chunk_by(|a, b| b - a <= OLDER_LINES_APART)
                .flat_map(|near| {
                    let start = rope.line_to_byte(near[0]);
                    let last = near[near.len() - 1];
                    let shown = line_len(rope, last).min(LONG_LINE_CHARS);
                    let end = rope.char_to_byte(rope.line_to_char(last) + shown);
                    line_colors(syntax, &buffer.capture_colors, rope, near, start..end)
                })
                .collect(),
            None => vec![Vec::new(); lines.len()],
        };
        Self {
            rope,
            tab: buffer.style().indent.tab_width(),
            words,
            lines,
            colors,
            current: None,
        }
    }

    /// Columns `cols` of `line` as drawn: the text, its colors, and the byte ranges of
    /// its changed words.
    fn row(
        &mut self,
        line: usize,
        cols: &Range<usize>,
        font: &gpui::Font,
        foreground: Hsla,
    ) -> (String, Vec<TextRun>, Vec<Range<usize>>) {
        let Ok(at) = self.lines.binary_search(&line) else {
            return Default::default();
        };
        let start = self.rope.line_to_char(line);
        if self.current.as_ref().is_none_or(|c| c.0 != line) {
            let end = start + line_len(self.rope, line).min(LONG_LINE_CHARS);
            let dl = DisplayLine::new(&self.rope.slice(start..end).to_string(), self.tab);
            let colors = colors_for(self.rope, &self.colors[at], start, end, foreground);
            let runs = dl.runs(&colors, font, foreground);
            self.current = Some((line, dl, runs));
        }
        let Some((_, dl, runs)) = &self.current else {
            return Default::default();
        };
        let (b0, b1) = (dl.byte_for_col(cols.start), dl.byte_for_col(cols.end));
        let (from, to) = (start + cols.start, start + cols.end);
        let first = self.words.partition_point(|w| w.end <= from);
        let words = self.words[first..]
            .iter()
            .take_while(|w| w.start < to)
            .map(|w| {
                let byte = |pos: usize| dl.byte_for_col(pos.clamp(from, to) - start) - b0;
                byte(w.start)..byte(w.end)
            })
            .filter(|w| !w.is_empty())
            .collect();
        (dl.text[b0..b1].to_string(), slice_runs(runs, b0, b1), words)
    }
}

/// A breakpoint's mark: a dot, hollow when the debugger could not place it, gray when
/// disabled; log points are squares (diamonds in VS Code), and conditional ones have a
/// bar across.
fn breakpoint_mark(b: &crate::Breakpoint, bounds: Bounds<Pixels>, scale: f32) -> PaintQuad {
    let color: Hsla = if !b.enabled {
        theme::breakpoint_disabled().into()
    } else if b.verified == Some(false) {
        theme::breakpoint_unverified().into()
    } else {
        theme::breakpoint().into()
    };
    let radius = if b.is_log_point() {
        px(2. * scale)
    } else {
        bounds.size.width / 2.
    };
    let hollow = !b.enabled || b.verified == Some(false);
    let quad = if hollow {
        gpui::outline(bounds, color, gpui::BorderStyle::Solid)
            .border_widths(px((1.5 * scale).max(1.)))
    } else if b.is_conditional() {
        // A ring with a solid center line: still reads as "a breakpoint, but".
        gpui::quad(
            bounds,
            radius,
            color.opacity(0.35),
            px((2. * scale).max(1.)),
            color,
            gpui::BorderStyle::Solid,
        )
    } else {
        fill(bounds, color)
    };
    quad.corner_radii(radius)
}

fn shape(window: &Window, text: String, runs: &[TextRun]) -> ShapedLine {
    let font_size = window.text_style().font_size.to_pixels(window.rem_size());
    window
        .text_system()
        .shape_line(text.into(), font_size, runs, None)
}

fn shape_plain(window: &Window, text: String, color: Hsla) -> ShapedLine {
    let runs = if text.is_empty() {
        vec![]
    } else {
        vec![TextRun {
            len: text.len(),
            font: window.text_style().font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        }]
    };
    shape(window, text, &runs)
}

/// A row to draw, before shaping.
struct RowSpec {
    line: usize,
    sub: usize,
    cols: Range<usize>,
    ends_line: bool,
    /// Indent of a wrapped continuation row, in columns.
    indent: usize,
    /// Read only this part of the line (it is a long one).
    slice: bool,
    /// An empty filler row (diff editor), above `line` or after the last line.
    filler: bool,
}

impl RowSpec {
    /// A filler row; `col` is where a click on it puts the cursor in `line`.
    fn filler(line: usize, col: usize) -> Self {
        Self {
            line,
            sub: 0,
            cols: col..col,
            ends_line: false,
            indent: 0,
            slice: false,
            filler: true,
        }
    }
}

impl gpui::Element for EditorElement {
    type RequestLayoutState = ();
    type PrepaintState = Prepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        // Fill the parent exactly.
        let style = Style {
            position: Position::Absolute,
            size: size(relative(1.).into(), relative(1.).into()),
            ..Default::default()
        };
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let (single_line, text_box, total_lines, in_diff) = {
            let editor = self.editor.read(cx);
            (
                editor.single_line,
                editor.text_box,
                editor.rope.len_lines(),
                editor.diff.is_some(),
            )
        };
        // One-line inputs and text boxes have no line numbers or change bars.
        let gutterless = single_line || text_box;

        // Fixed sizes below are at 100% zoom; the rem size carries the zoom level.
        let scale = f32::from(window.rem_size()) / theme::BASE_REM;
        let gutter_padding = GUTTER_PADDING * scale;
        let cursor_width = (CURSOR_WIDTH * scale).max(1.);
        let scrollbar_size = SCROLLBAR_WIDTH * scale;
        let lh = f32::from(window.line_height());
        let foreground: Hsla = theme::foreground().into();
        let inlay_foreground: Hsla = theme::inlay_hint_foreground().into();
        let font = window.text_style().font();

        // Gutter wide enough for the largest line number (none for one-line inputs).
        let digits = total_lines.to_string().len().max(2);
        let digit_sample = shape_plain(window, "0".repeat(digits), foreground);
        let char_width = f32::from(digit_sample.x_for_index(1)).max(1.);
        let numbers_width = if gutterless {
            0.
        } else {
            char_width * digits as f32
        };
        let gutter_width = if gutterless {
            0.
        } else {
            numbers_width + gutter_padding * 2.0 + CHANGE_BAR_AREA * scale
        };
        let width = f32::from(bounds.size.width);
        let height = f32::from(bounds.size.height);
        let options = crate::view_options();
        let minimap = (options.minimap && !gutterless && !in_diff)
            .then(|| Geometry::new((width, height), lh, total_lines, 0., scale))
            .flatten();
        let minimap_width = minimap.map_or(0., |m| m.width);
        // What is to the right of the text.
        let scrollbar_width = minimap_width + if single_line { 0. } else { scrollbar_size };
        let text_padding = scale
            * if single_line {
                SINGLE_LINE_PADDING
            } else {
                TEXT_PADDING
            };

        let left = f32::from(bounds.left());
        let top = f32::from(bounds.top());
        let gutter_bounds = Bounds::new(bounds.origin, size(px(gutter_width), bounds.size.height));
        let text_bounds = Bounds::new(
            point(px(left + gutter_width), bounds.top()),
            size(
                px((width - gutter_width - scrollbar_width).max(0.)),
                bounds.size.height,
            ),
        );
        let text_width = f32::from(text_bounds.size.width) - text_padding;

        // The wrap width follows the view's width; bring the display map up to date
        // (a no-op unless the width, the setting or the text changed underneath it).
        let viewport = ((text_width - cursor_width) / char_width).floor().max(1.) as usize;
        self.editor.update(cx, |editor, cx| {
            let rope = editor.rope.clone();
            editor.display.apply(&[], &rope);
            if in_diff {
                // The two sides wrap alike, to line up row for row: the diff editor
                // sets the width, from the narrower one's.
                if editor.diff_columns != Some(viewport) {
                    editor.diff_columns = Some(viewport);
                    cx.notify();
                }
            } else {
                let wrap = if single_line {
                    None
                } else if text_box {
                    Some(viewport)
                } else {
                    display_map::word_wrap().cols(viewport)
                };
                editor.display.set_wrap(&rope, wrap);
            }
            let tab = editor.indent(cx).tab_width();
            editor.display.set_tab_width(&rope, tab);
        });

        let editor = self.editor.read(cx);
        let buffer = editor.buffer().read(cx);
        // Rope clones are O(1), so taking a snapshot is cheap.
        let rope = editor.rope.clone();
        let display = &editor.display;
        let tab = display.tab_width();
        // The syntax tree describes the buffer's text; it matches this view's text
        // whenever the view is up to date, which it always is by the time it paints.
        let syntax = buffer
            .syntax
            .as_ref()
            .filter(|_| buffer.version() == editor.version);
        // Problems are kept in the buffer's text too.
        let diagnostics: &[Diagnostic] = if buffer.version() == editor.version {
            buffer.diagnostics()
        } else {
            &[]
        };
        // Breakpoints and the stopped line, kept in the buffer's text too; not in
        // inputs or diff editors.
        let with_breakpoints = !(editor.single_line || editor.text_box || editor.diff.is_some())
            && buffer.version() == editor.version;
        let breakpoints: &[crate::Breakpoint] = if with_breakpoints {
            buffer.breakpoints()
        } else {
            &[]
        };
        let execution = buffer.execution().filter(|_| with_breakpoints);
        let hovered_breakpoint = editor.hovered_breakpoint.filter(|_| with_breakpoints);
        let primary = editor.sels.primary();
        let mut scroll = editor.scroll;
        if let Some(top) = editor.restored_top {
            scroll.y = top * lh;
        } else if let Some(last) = &editor.layout
            && last.line_height != lh
        {
            // Zoomed, or another font size: the same line stays at the top.
            scroll.y *= lh / last.line_height;
        }
        let autoscroll = editor.autoscroll;
        let center_cursor = editor.center_cursor;
        let cursor_visible = editor.cursor_visible;
        let wrapping = display.wrap_cols().is_some();
        let total_rows = display.row_count(&rope);

        // Keep the cursor visible after it moves.
        if autoscroll {
            let cursor_y = display.row_of(&rope, primary.head) as f32 * lh;
            if center_cursor {
                scroll.y = cursor_y - (height - lh) / 2.;
            } else if cursor_y < scroll.y {
                scroll.y = cursor_y;
            } else if cursor_y + lh > scroll.y + height {
                scroll.y = cursor_y + lh - height;
            }
            if !wrapping {
                let (line, col) = text::line_col(&rope, primary.head);
                let cursor_x = if line_len(&rope, line) > LONG_LINE_CHARS {
                    // Long lines are drawn on a fixed grid (see the slices below).
                    col as f32 * char_width
                } else {
                    let dl = line_with_inlays(editor, &rope, line);
                    let byte = dl.byte_for_col(col);
                    f32::from(shape_plain(window, dl.text, foreground).x_for_index(byte))
                };
                let margin = if single_line {
                    0.
                } else {
                    H_SCROLL_MARGIN * scale
                };
                if cursor_x < scroll.x + margin {
                    scroll.x = (cursor_x - margin).max(0.);
                } else if cursor_x > scroll.x + text_width - margin - cursor_width {
                    scroll.x = cursor_x - text_width + margin + cursor_width;
                }
            }
        }
        // Allow scrolling until the last row reaches the top, like VS Code; a text box
        // only scrolls as far as its text overflows.
        let scroll_range = if text_box {
            (total_rows as f32 * lh - height).max(0.)
        } else {
            (total_rows.saturating_sub(1)) as f32 * lh
        };
        scroll.y = if single_line {
            0.
        } else {
            scroll.y.clamp(0., scroll_range)
        };
        scroll.x = if wrapping { 0. } else { scroll.x.max(0.) };

        // Never most of a low view.
        let most = (options.sticky_lines).min((height / lh * 0.4) as usize);
        let stuck: Vec<Stuck> = if gutterless || in_diff || most == 0 {
            Vec::new()
        } else {
            let mut cache = editor.sticky.borrow_mut();
            let mut at = |scroll: f32| {
                let around = |line| cache.headers(editor.version, &rope, syntax, line, tab);
                sticky::stack(&rope, display, around, scroll, lh, most)
            };
            let mut stuck = at(scroll.y);
            if autoscroll {
                // The cursor must not end up under them.
                let cursor_y = display.row_of(&rope, primary.head) as f32 * lh;
                let covered = stuck.len() as f32 * lh;
                if (scroll.y..scroll.y + covered).contains(&cursor_y) {
                    scroll.y = (cursor_y - covered).max(0.);
                    stuck = at(scroll.y);
                }
            }
            stuck
        };
        let stuck_count = stuck.len();

        let first_row = (scroll.y / lh).floor() as usize;
        let last_row = (((scroll.y + height) / lh).ceil() as usize).min(total_rows);
        // One-line inputs center their text vertically.
        let row0_y = if single_line {
            top + ((height - lh) / 2.).max(0.)
        } else {
            top - scroll.y + first_row as f32 * lh
        };
        let text_x0 = f32::from(text_bounds.left()) + text_padding - scroll.x;
        let visible_cols = (text_width / char_width).ceil() as usize + 1;

        // The rows on screen.
        let mut specs: Vec<RowSpec> = Vec::new();
        // Where the text ends: rows after it are filler (diff editor).
        let text_rows = total_rows - display.trailing_spacer();
        let last_line_end = line_len(&rope, total_lines - 1);
        if first_row >= text_rows {
            for _ in first_row..last_row {
                specs.push(RowSpec::filler(total_lines - 1, last_line_end));
            }
        } else if first_row < last_row {
            let (mut line, mut sub) = display.line_at_row(&rope, first_row);
            let mut row = first_row;
            // Filler rows above the first line on screen that are still to draw.
            let mut filler = display.first_row(line).saturating_sub(first_row);
            'rows: while row < last_row {
                for _ in 0..filler {
                    if row >= last_row {
                        break 'rows;
                    }
                    specs.push(RowSpec::filler(line, 0));
                    row += 1;
                }
                let len = line_len(&rope, line);
                let long = len > LONG_LINE_CHARS;
                if wrapping {
                    let rows = display.line_rows(&rope, line);
                    for s in sub..rows.count() {
                        if row >= last_row {
                            break 'rows;
                        }
                        specs.push(RowSpec {
                            line,
                            sub: s,
                            cols: rows.row(s),
                            ends_line: s + 1 == rows.count(),
                            indent: if s > 0 { rows.indent } else { 0 },
                            slice: long,
                            filler: false,
                        });
                        row += 1;
                    }
                } else {
                    let cols = if long {
                        let c0 = ((scroll.x / char_width).floor() as usize)
                            .saturating_sub(SLICE_MARGIN)
                            .min(len);
                        c0..(c0 + visible_cols + 2 * SLICE_MARGIN).min(len)
                    } else {
                        0..len
                    };
                    specs.push(RowSpec {
                        line,
                        sub: 0,
                        ends_line: cols.end == len,
                        cols,
                        indent: 0,
                        slice: long,
                        filler: false,
                    });
                    row += 1;
                }
                sub = 0;
                let next = display.next_visible(line + 1);
                if next >= total_lines {
                    // Filler after the last line.
                    while row < last_row {
                        specs.push(RowSpec::filler(line, last_line_end));
                        row += 1;
                    }
                    break;
                }
                line = next;
                filler = display.spacer_rows(line);
            }
        }

        // Syntax colors for the text on screen, bucketed per visible line.
        let vis_lines: Vec<usize> = {
            let mut v: Vec<usize> = specs.iter().map(|s| s.line).collect();
            v.dedup();
            v
        };
        let line_highlights = match (syntax, specs.first(), specs.last()) {
            (Some(syntax), Some(first), Some(last)) => {
                let start = rope.char_to_byte(rope.line_to_char(first.line) + first.cols.start);
                let end = rope.char_to_byte(rope.line_to_char(last.line) + last.cols.end);
                line_colors(
                    syntax,
                    &buffer.capture_colors,
                    &rope,
                    &vis_lines,
                    start..end,
                )
            }
            _ => vec![Vec::new(); vis_lines.len()],
        };

        // And by meaning, from a language server.
        let tokens = &editor.intel.tokens.items;
        let meanings = semantic::Colors::of_theme();

        let mut background_quads = Vec::new();
        // Under everything else.
        for column in options.rulers.iter().filter(|_| !gutterless) {
            background_quads.push(fill(
                Bounds::new(
                    point(px(text_x0 + *column as f32 * char_width), bounds.top()),
                    size(px(scale.max(1.)), bounds.size.height),
                ),
                theme::ruler(),
            ));
        }
        if options.guides && !gutterless {
            let size_of_level = editor.indent(cx).size();
            let levels: Vec<usize> = (specs.iter())
                .map(|spec| match spec.filler {
                    true => 0,
                    false => guides::level(&rope, spec.line, size_of_level, tab),
                })
                .collect();
            let cursor_line = rope.char_to_line(primary.head.min(rope.len_chars()));
            let active = (specs.iter())
                .position(|spec| spec.line == cursor_line && !spec.filler)
                .filter(|_| options.active_guide)
                .and_then(|at| guides::active(&levels, at));
            let deepest = levels.iter().copied().max().unwrap_or(0);
            // One quad for a guide's whole length, not one for each row.
            // Levels, not columns: a guide at level `l` sits at column `l * size_of_level`.
            let last_column = visible_cols + scroll.x as usize;
            for level in 0..deepest.min(last_column.div_ceil(size_of_level.max(1))) {
                let x = px(text_x0 + (level * size_of_level) as f32 * char_width);
                let mut row = 0;
                while row < levels.len() {
                    let is_active = |row: usize| {
                        active
                            .as_ref()
                            .is_some_and(|(l, rows)| *l == level && rows.contains(&row))
                    };
                    let start = row;
                    let highlighted = is_active(start);
                    while row < levels.len() && levels[row] > level && is_active(row) == highlighted
                    {
                        row += 1;
                    }
                    if row == start {
                        row += 1;
                        continue;
                    }
                    let color = match highlighted {
                        true => theme::active_indent_guide(),
                        false => theme::indent_guide(),
                    };
                    background_quads.push(fill(
                        Bounds::new(
                            point(x, px(row0_y + start as f32 * lh)),
                            size(px(scale.max(1.)), px((row - start) as f32 * lh)),
                        ),
                        color,
                    ));
                }
            }
        }
        let mut gutter_lines = Vec::new();
        let mut gutter_icons = Vec::new();
        let mut text_lines = Vec::new();
        let mut rows: Vec<RowLayout> = Vec::with_capacity(specs.len());
        let mut cursors = Vec::new();
        let mut fold_hits = Vec::new();
        let mut lens_hits = Vec::new();
        let matches = &editor.search_matches;
        let symbol_marks = editor.symbol_highlights();
        let scope: &[Selection] = editor.find_scope.as_ref().map_or(&[], |s| s.all());
        // Only the selections on screen are looked at (there may be thousands).
        let visible_sels: &[Selection] = match (specs.first(), specs.last()) {
            (Some(first), Some(last)) => {
                let all = editor.sels.all();
                let start = rope.line_to_char(first.line) + first.cols.start;
                let end = rope.line_to_char(last.line) + last.cols.end;
                let from = editor.sels.first_ending_at_or_after(start);
                let to = from + all[from..].partition_point(|s| s.range().start <= end);
                &all[from..to]
            }
            _ => &[],
        };
        // Problems on screen, least severe first so errors are drawn on top. Hints get
        // no squiggle (they show on hover), as in VS Code.
        let mut visible_diags: Vec<&Diagnostic> = match (specs.first(), specs.last()) {
            (Some(first), Some(last)) => {
                let start = rope.line_to_char(first.line) + first.cols.start;
                let end = rope.line_to_char(last.line) + last.cols.end;
                let upto = diagnostics.partition_point(|d| d.range.start <= end);
                diagnostics[..upto]
                    .iter()
                    .filter(|d| d.range.end >= start && d.severity != Severity::Hint)
                    .collect()
            }
            _ => Vec::new(),
        };
        visible_diags.sort_by_key(|d| std::cmp::Reverse(d.severity));
        // What extensions mark.
        let decorated = match (specs.first(), specs.last()) {
            (Some(first), Some(last))
                if !buffer.decorations().is_empty() && buffer.version() == editor.version =>
            {
                let end = rope.line_to_char(last.line) + line_len(&rope, last.line);
                decorations::visible(buffer.decorations(), rope.line_to_char(first.line)..end)
            }
            _ => Vec::new(),
        };
        // What to write after each line on screen that has problems.
        let mut problem_notes: HashMap<usize, (Severity, String)> = HashMap::new();
        if crate::problems_after_lines() && !single_line && !text_box {
            let mut by_line: HashMap<usize, Vec<&Diagnostic>> = HashMap::new();
            for d in visible_diags.iter().rev() {
                let line = rope.char_to_line(d.range.start.min(rope.len_chars()));
                by_line.entry(line).or_default().push(d);
            }
            problem_notes = by_line
                .into_iter()
                .filter_map(|(line, list)| Some((line, crate::intel::after_line(&list)?)))
                .collect();
        }
        let mut squiggles = Vec::new();
        let mut marks_over_text = Vec::new();
        let squiggle_y = lh - 2.5 * scale;
        let fold_icon = FOLD_ICON * scale;
        let bar_area_x = left + gutter_padding + numbers_width;
        let fold_x = bar_area_x + CHANGE_BAR_AREA * scale + (gutter_padding - fold_icon) / 2.;
        // Change bars on screen: (kind, first line, last line, drawn under the line
        // rather than above it). Few: at most about one per visible line.
        let line_changes: &[LineChange] =
            if gutterless || in_diff || buffer.version() != editor.version {
                &[]
            } else {
                buffer.line_changes()
            };
        let visible_changes: Vec<(ChangeKind, usize, usize, bool, usize)> =
            match (specs.first(), specs.last()) {
                (Some(first), Some(last)) if !line_changes.is_empty() => {
                    let start = rope.line_to_char(first.line);
                    let end = rope.line_to_char(last.line) + line_len(&rope, last.line) + 1;
                    let from = line_changes.partition_point(|c| c.range.end < start);
                    line_changes[from..]
                        .iter()
                        .take_while(|c| c.range.start <= end)
                        .map(|c| {
                            let first = rope.char_to_line(c.range.start);
                            let last = if c.range.is_empty() {
                                first
                            } else {
                                rope.char_to_line(c.range.end - 1)
                            };
                            let below = rope.line_to_char(first) != c.range.start;
                            (c.kind, first, last, below, c.range.start)
                        })
                        .collect()
                }
                _ => Vec::new(),
            };
        let mut gutter_quads = Vec::new();
        let mut change_hits = Vec::new();
        let diff = editor.diff.as_ref();
        // Who last changed the cursor's line (Git blame), after its text.
        let line_note = editor.inline_line_note();
        let (diff_line_color, diff_word_color) = match diff {
            Some(d) if d.original => (theme::diff_removed_line(), theme::diff_removed()),
            _ => (theme::diff_inserted_line(), theme::diff_inserted()),
        };

        // The older version's lines among these rows (the inline diff view).
        let removed: Vec<Option<&crate::RemovedRow>> = match diff {
            Some(diff) if !diff.removed.is_empty() => specs
                .iter()
                .enumerate()
                .map(|(i, spec)| {
                    let row = first_row + i;
                    (spec.filler)
                        .then(|| removed_row(diff, &rope, display, row, text_rows, spec.line))
                        .flatten()
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut older = diff
            .and_then(|d| d.older.as_ref())
            .filter(|_| removed.iter().any(Option::is_some))
            .and_then(|older| {
                let buffer = older.buffer.read(cx);
                (buffer.version() == older.version)
                    .then(|| OlderLines::new(buffer, &older.words, &removed))
            });

        // The line being drawn: its whole drawn text and colors, shared by its rows.
        let mut current: Option<(usize, Rc<DisplayLine>, Vec<TextRun>)> = None;
        for (i, spec) in specs.iter().enumerate() {
            let y = row0_y + i as f32 * lh;
            let line = spec.line;
            if spec.filler {
                // Nothing here on this side of the diff: a shaded row, across the gutter
                // too; or, in the inline view, a line the older version had.
                let removed = removed.get(i).copied().flatten();
                let shade = if removed.is_some() {
                    theme::diff_removed_line()
                } else {
                    theme::diff_filler()
                };
                background_quads.push(fill(
                    Bounds::new(
                        point(text_bounds.left(), px(y)),
                        size(text_bounds.size.width, px(lh)),
                    ),
                    shade,
                ));
                gutter_quads.push(fill(
                    Bounds::new(point(px(left), px(y)), size(px(gutter_width), px(lh))),
                    shade,
                ));
                // The removed text is only drawn: the row itself stays empty, so a
                // click on it acts as on any filler row.
                match (removed, &mut older) {
                    (Some(crate::RemovedRow::Text { line, cols, indent }), Some(older)) => {
                        let (text, runs, words) = older.row(*line, cols, &font, foreground);
                        let shaped = shape(window, text, &runs);
                        let x0 = text_x0 + *indent as f32 * char_width;
                        for word in words {
                            let x = |byte: usize| px(x0) + shaped.x_for_index(byte);
                            background_quads.push(fill(
                                Bounds::from_corners(
                                    point(x(word.start), px(y)),
                                    point(x(word.end), px(y + lh)),
                                ),
                                theme::diff_removed(),
                            ));
                        }
                        text_lines.push((point(px(x0), px(y)), shaped));
                    }
                    (Some(crate::RemovedRow::More(n)), _) => {
                        let note = format!("\u{22ef} {n} more removed lines");
                        let note = shape_plain(window, note, theme::gutter_foreground().into());
                        text_lines.push((point(px(text_x0), px(y)), note));
                    }
                    _ => {}
                }
                let shaped = shape(window, String::new(), &[]);
                rows.push(RowLayout {
                    line,
                    cols: spec.cols.clone(),
                    ends_line: false,
                    y,
                    x0: text_x0,
                    dl: Rc::new(DisplayLine::new("", tab)),
                    col_base: spec.cols.start,
                    b0: 0,
                    shaped,
                });
                continue;
            }
            let line_start = rope.line_to_char(line);
            let line_end = line_start + line_len(&rope, line);
            let bucket = &line_highlights[vis_lines.partition_point(|&l| l < line)];

            // Text, colors and shaping for this row.
            let (dl, col_base, b0, runs) = if spec.slice {
                let from = line_start + spec.cols.start;
                let to = line_start + spec.cols.end;
                let text: String = if editor.masked {
                    mask(to - from)
                } else {
                    rope.slice(from..to).chunks().collect()
                };
                let dl = DisplayLine::new(&text, tab);
                let mut colors = colors_for(&rope, bucket, from, to, foreground);
                semantic::recolor(&mut colors, from, tokens, &meanings);
                decorations::recolor(&mut colors, from, &decorated);
                let runs = dl.runs(&colors, &font, inlay_foreground);
                (Rc::new(dl), spec.cols.start, 0, runs)
            } else {
                if !matches!(&current, Some((l, ..)) if *l == line) {
                    let dl = line_with_inlays(editor, &rope, line);
                    let mut colors = colors_for(&rope, bucket, line_start, line_end, foreground);
                    semantic::recolor(&mut colors, line_start, tokens, &meanings);
                    decorations::recolor(&mut colors, line_start, &decorated);
                    let runs = dl.runs(&colors, &font, inlay_foreground);
                    current = Some((line, Rc::new(dl), runs));
                }
                let Some((_, dl, runs)) = &current else {
                    continue;
                };
                let dl = dl.clone();
                let b0 = dl.byte_for_col(spec.cols.start);
                // The line's last row also shows hints after its last char.
                let b1 = if spec.ends_line {
                    dl.text.len()
                } else {
                    dl.byte_for_col(spec.cols.end)
                };
                (dl, 0, b0, slice_runs(runs, b0, b1))
            };
            let b1 = if spec.ends_line && !spec.slice {
                dl.text.len()
            } else {
                dl.byte_for_col(spec.cols.end - col_base)
            };
            let shaped = shape(window, dl.text[b0..b1].to_string(), &runs);
            let x0 = if spec.slice && !wrapping {
                text_x0 + spec.cols.start as f32 * char_width
            } else {
                text_x0 + spec.indent as f32 * char_width
            };
            let row = RowLayout {
                line,
                cols: spec.cols.clone(),
                ends_line: spec.ends_line,
                y,
                x0,
                dl,
                col_base,
                b0,
                shaped: shaped.clone(),
            };
            // Inlay hints sit on a faint background.
            for label in row.dl.inlay_labels() {
                if label.start < b0 || label.end > b1 {
                    continue;
                }
                let x0 = row.x0 + f32::from(shaped.x_for_index(label.start - b0));
                let x1 = row.x0 + f32::from(shaped.x_for_index(label.end - b0));
                background_quads.push(
                    fill(
                        Bounds::from_corners(
                            point(px(x0), px(y + 1.)),
                            point(px(x1), px(y + lh - 1.)),
                        ),
                        theme::inlay_hint_background(),
                    )
                    .corner_radii(px(3. * scale)),
                );
            }
            let row_start = line_start + spec.cols.start;
            let row_end = line_start + spec.cols.end;
            let x_of = |pos: usize| row.x_for(pos - line_start);
            // Past the row's text: a selected line break shows as one more space.
            let row_tail = |past_end: bool| {
                if past_end && spec.ends_line {
                    x_of(row_end) + char_width
                } else {
                    x_of(row_end)
                }
            };
            let band = |color: Hsla| {
                fill(
                    Bounds::new(
                        point(text_bounds.left(), px(y)),
                        size(text_bounds.size.width, px(lh)),
                    ),
                    color,
                )
            };
            // A range [s, e) touches this row (empty ranges too when at a cursor spot).
            let overlaps = |s: usize, e: usize| {
                e > row_start && (s < row_end || (spec.ends_line && s <= row_end))
            };

            // Selections touching this line (sorted, so a binary search finds the first).
            let on_line = {
                let from = visible_sels.partition_point(|s| s.range().end < line_start);
                let n = visible_sels[from..].partition_point(|s| s.range().start <= line_end);
                &visible_sels[from..from + n]
            };
            let head_here = |s: &Selection| s.head >= line_start && s.head <= line_end;
            let has_cursor = on_line.iter().any(head_here);
            let folded = display.fold_at(line).is_some();
            // Lines the diff marks as added (or removed, on the old side), and the words
            // that changed in them.
            if let Some(diff) = diff {
                let at = diff.lines.partition_point(|r| r.end <= line_start);
                if diff
                    .lines
                    .get(at)
                    .is_some_and(|r| r.start <= line_start && line_start < r.end)
                {
                    background_quads.push(band(diff_line_color.into()));
                    gutter_quads.push(fill(
                        Bounds::new(point(px(left), px(y)), size(px(gutter_width), px(lh))),
                        diff_line_color,
                    ));
                }
                let first_word = diff.words.partition_point(|r| r.end <= row_start);
                for r in diff.words[first_word..]
                    .iter()
                    .take_while(|r| r.start <= row_end)
                {
                    if r.is_empty() || !overlaps(r.start, r.end) {
                        continue;
                    }
                    let x0 = x_of(r.start.max(row_start));
                    let x1 = if r.end > row_end {
                        row_tail(r.end > line_end)
                    } else {
                        x_of(r.end)
                    };
                    background_quads.push(fill(
                        Bounds::from_corners(point(px(x0), px(y)), point(px(x1), px(y + lh))),
                        diff_word_color,
                    ));
                }
            }
            if folded {
                background_quads.push(band(theme::fold_background().into()));
            } else if !gutterless && on_line.iter().any(|s| s.is_empty() && head_here(s)) {
                background_quads.push(band(theme::current_line().into()));
            }
            // Where the debugged program is stopped (or the chosen frame's line).
            if let Some(e) = execution.filter(|e| e.line == line) {
                let color = if e.top {
                    theme::stack_frame_line()
                } else {
                    theme::focused_stack_frame_line()
                };
                background_quads.push(band(color.into()));
            }

            // The text Find in Selection searches.
            for r in scope.iter().map(Selection::range) {
                if r.is_empty() || !overlaps(r.start, r.end) {
                    continue;
                }
                let x0 = x_of(r.start.max(row_start));
                let x1 = if r.end > row_end {
                    row_tail(true)
                } else {
                    x_of(r.end)
                };
                background_quads.push(fill(
                    Bounds::from_corners(point(px(x0), px(y)), point(px(x1), px(y + lh))),
                    theme::find_scope(),
                ));
            }

            // What extensions mark, under what the editor itself marks.
            let mut decorated_note = None;
            for (mark, look) in &decorated {
                let (start, end) = (mark.range.start, mark.range.end);
                if let Some((text, color)) = &mark.after
                    && spec.ends_line
                    && end >= line_start
                    && end <= line_end
                {
                    decorated_note = Some((text.to_string(), *color));
                }
                if look.whole_line {
                    if let Some(color) = look
                        .background
                        .filter(|_| start <= line_end && end >= line_start)
                    {
                        background_quads.push(band(color));
                    }
                    continue;
                }
                if start == end || !overlaps(start, end) {
                    continue;
                }
                let bounds = Bounds::from_corners(
                    point(px(x_of(start.max(row_start))), px(y)),
                    point(px(x_of(end.min(row_end))), px(y + lh)),
                );
                if look.background.is_some() || look.border.is_some() {
                    let mut quad = fill(
                        bounds,
                        look.background.unwrap_or_else(gpui::transparent_black),
                    );
                    if let Some(border) = look.border {
                        quad = quad.border_widths(px(scale.max(1.))).border_color(border);
                    }
                    background_quads.push(quad);
                }
            }

            // Other places the symbol at the cursor appears.
            let first_mark = symbol_marks.partition_point(|(r, _)| r.end <= row_start);
            for (r, write) in symbol_marks[first_mark..]
                .iter()
                .take_while(|(r, _)| r.start <= row_end)
            {
                if !overlaps(r.start, r.end) {
                    continue;
                }
                let x0 = x_of(r.start.max(row_start));
                let x1 = x_of(r.end.min(row_end));
                background_quads.push(fill(
                    Bounds::from_corners(point(px(x0), px(y)), point(px(x1), px(y + lh))),
                    if *write {
                        theme::word_highlight_strong()
                    } else {
                        theme::word_highlight()
                    },
                ));
            }

            // Find matches on this row.
            let first_match = matches.partition_point(|m| m.end <= row_start);
            for m in matches[first_match..]
                .iter()
                .take_while(|m| m.start <= row_end)
            {
                if !overlaps(m.start, m.end) {
                    continue;
                }
                let x0 = x_of(m.start.max(row_start));
                let x1 = x_of(m.end.min(row_end));
                background_quads.push(fill(
                    Bounds::from_corners(point(px(x0), px(y)), point(px(x1), px(y + lh))),
                    theme::search_match(),
                ));
            }

            for s in on_line {
                let range = s.range();
                if !s.is_empty() && overlaps(range.start, range.end) {
                    let x0 = x_of(range.start.max(row_start));
                    let x1 = if range.end > row_end {
                        row_tail(range.end > line_end)
                    } else {
                        x_of(range.end)
                    };
                    background_quads.push(fill(
                        Bounds::from_corners(point(px(x0), px(y)), point(px(x1), px(y + lh))),
                        theme::selection(),
                    ));
                }
                if cursor_visible && s.head >= line_start && row.contains(s.head - line_start) {
                    cursors.push(fill(
                        Bounds::new(
                            point(px(x_of(s.head)), px(y)),
                            size(px(cursor_width), px(lh)),
                        ),
                        theme::cursor(),
                    ));
                }
            }

            if options.whitespace != Whitespace::None && !gutterless {
                let selected: Vec<Range<usize>> = (on_line.iter())
                    .map(Selection::range)
                    .filter(|r| !r.is_empty() && overlaps(r.start, r.end))
                    .map(|r| r.start.saturating_sub(line_start)..r.end - line_start)
                    .collect();
                let wanted = options.whitespace != Whitespace::Selection || !selected.is_empty();
                let text: String = match wanted {
                    true => rope.slice(row_start..row_end).chunks().collect(),
                    false => String::new(),
                };
                let from = spec.cols.start;
                let marks =
                    guides::blanks(&text, from, spec.ends_line, options.whitespace, &selected);
                for (column, is_tab) in marks {
                    let x = x_of(line_start + column);
                    let dot = if is_tab { 1. } else { 2. } * scale;
                    // A dot for a space, a dash as long as the tab for a tab.
                    let (x, long) = match is_tab {
                        true => (
                            x + 2. * scale,
                            x_of(line_start + column + 1) - x - 4. * scale,
                        ),
                        false => (x + (char_width - dot) / 2., dot),
                    };
                    marks_over_text.push(fill(
                        Bounds::new(
                            point(px(x), px(y + (lh - dot) / 2.)),
                            size(px(long.max(dot)), px(dot)),
                        ),
                        theme::whitespace(),
                    ));
                }
            }

            // Squiggles under problems. An empty range, or one that is only the line
            // break, is marked under one char at its position.
            for d in &visible_diags {
                let (s, e) = (d.range.start, d.range.end);
                let (x0, x1) = if s < row_end && e > row_start {
                    (x_of(s.max(row_start)), x_of(e.min(row_end)))
                } else if s >= row_start
                    && s <= row_end
                    && (s < row_end || spec.ends_line)
                    && (s == e || s == row_end)
                {
                    let x = x_of(s);
                    (x, x + char_width)
                } else {
                    continue;
                };
                squiggles.push((
                    point(px(x0), px(y + squiggle_y)),
                    px((x1 - x0).max(char_width * 0.6)),
                    UnderlineStyle {
                        thickness: px(scale.max(1.)),
                        color: Some(squiggle_color(d.severity)),
                        wavy: true,
                    },
                ));
            }

            // A folded line ends with a marker; clicking it unfolds.
            if folded && spec.ends_line {
                let marker = match display.fold_at(line).filter(|_| in_diff) {
                    Some(fold) => format!(" \u{22ef} {} unchanged lines ", fold.end - fold.start),
                    None => " \u{22ef} ".into(),
                };
                let marker = shape_plain(window, marker, theme::gutter_foreground().into());
                let mx = x_of(row_end) + char_width;
                let marker_bounds = Bounds::new(
                    point(px(mx), px(y + lh * 0.15)),
                    size(marker.width, px(lh * 0.7)),
                );
                background_quads.push(fill(marker_bounds, theme::fold_background()));
                text_lines.push((point(px(mx), px(y)), marker));
                fold_hits.push(FoldHit {
                    bounds: marker_bounds,
                    line,
                });
            }
            // After the text and any hints at its end (and the fold marker).
            let mut end = x_of(row_end).max(row.x0 + f32::from(row.shaped.width))
                + char_width * if folded { 6. } else { 3. };
            if spec.ends_line && !single_line {
                let start = rope.line_to_char(line);
                let lenses = editor.lenses_in(start, start + line_len(&rope, line));
                for lens in lenses.iter().take(MAX_LENSES_A_LINE) {
                    let color = match lens.action {
                        Some(_) => theme::lens_foreground(),
                        None => theme::gutter_foreground(),
                    };
                    let shaped = shape_plain(window, lens.title.to_string(), color.into());
                    let width = shaped.width;
                    if let Some(action) = &lens.action {
                        let bounds = Bounds::new(point(px(end), px(y)), size(width, px(lh)));
                        lens_hits.push((bounds, action.clone()));
                    }
                    text_lines.push((point(px(end), px(y)), shaped));
                    end += f32::from(width) + char_width * 2.;
                }
                if !lenses.is_empty() {
                    end += char_width;
                }
            }
            // A problem says more than who changed the line last.
            let note = (spec.ends_line)
                .then(
                    || match (problem_notes.remove(&line), decorated_note, &line_note) {
                        (Some((severity, text)), ..) => Some((text, squiggle_color(severity))),
                        (None, Some(note), _) => Some(note),
                        (None, None, Some((at, text))) if *at == line => {
                            Some((text.to_string(), theme::gutter_foreground().into()))
                        }
                        _ => None,
                    },
                )
                .flatten();
            if let Some((note, color)) = note {
                let shaped = shape_plain(window, note, color);
                text_lines.push((point(px(end), px(y)), shaped));
            }

            for &(kind, first, last, below, at) in &visible_changes {
                if line < first || line > last {
                    continue;
                }
                let bar_x = bar_area_x + (CHANGE_BAR_AREA - CHANGE_BAR_WIDTH) / 2. * scale;
                // The whole bar area is clickable, a little wider than the bar: the
                // row for a bar, a row's height centred on the wedge for removed lines.
                let hit = |top: f32| {
                    Bounds::new(
                        point(px(bar_area_x - 2. * scale), px(top)),
                        size(px((CHANGE_BAR_AREA + 4.) * scale), px(lh)),
                    )
                };
                match kind {
                    ChangeKind::Deleted => {
                        // A short wedge on the boundary where lines were removed.
                        let edge = if below && spec.ends_line {
                            y + lh
                        } else if !below && spec.sub == 0 {
                            y
                        } else {
                            continue;
                        };
                        change_hits.push((hit(edge - lh / 2.), at));
                        gutter_quads.push(fill(
                            Bounds::new(
                                point(px(bar_area_x), px(edge - 2. * scale)),
                                size(px(CHANGE_BAR_AREA * scale + 3. * scale), px(4. * scale)),
                            ),
                            theme::gutter_deleted(),
                        ));
                    }
                    ChangeKind::Added | ChangeKind::Modified => {
                        change_hits.push((hit(y), at));
                        let color = if kind == ChangeKind::Added {
                            theme::gutter_added()
                        } else {
                            theme::gutter_modified()
                        };
                        gutter_quads.push(fill(
                            Bounds::new(
                                point(px(bar_x), px(y)),
                                size(px(CHANGE_BAR_WIDTH * scale), px(lh)),
                            ),
                            color,
                        ));
                    }
                }
            }

            if !gutterless && spec.sub == 0 {
                let number_color = if has_cursor {
                    theme::gutter_active_foreground()
                } else {
                    theme::gutter_foreground()
                };
                let number = shape_plain(window, (line + 1).to_string(), number_color.into());
                let number_x = left + gutter_padding + numbers_width - f32::from(number.width);
                gutter_lines.push((point(px(number_x), px(y)), number));

                if with_breakpoints {
                    // The breakpoint dot (or a faint one under the mouse), then the
                    // stopped-line arrow on top.
                    let dot = BREAKPOINT_DOT * scale;
                    let dot_bounds = Bounds::new(
                        point(
                            px(left + (gutter_padding - dot) / 2.),
                            px(y + (lh - dot) / 2.),
                        ),
                        size(px(dot), px(dot)),
                    );
                    let at = breakpoints.binary_search_by_key(&line, |b| b.line).ok();
                    if let Some(b) = at.map(|i| &breakpoints[i]) {
                        gutter_quads.push(breakpoint_mark(b, dot_bounds, scale));
                    } else if hovered_breakpoint == Some(line) {
                        let faint: Hsla = theme::breakpoint().into();
                        gutter_quads
                            .push(fill(dot_bounds, faint.opacity(0.4)).corner_radii(px(dot / 2.)));
                    }
                    if execution.is_some_and(|e| e.line == line) {
                        let arrow = (gutter_padding - 2. * scale).min(lh);
                        gutter_icons.push((
                            Bounds::new(
                                point(px(left + scale), px(y + (lh - arrow) / 2.)),
                                size(px(arrow), px(arrow)),
                            ),
                            Icon::DebugStackFrame,
                            theme::stack_frame_arrow().into(),
                        ));
                    }
                }

                // Fold chevrons: always for folded lines, faintly for foldable ones.
                let icon = if folded {
                    Some((Icon::ChevronRight, 1.))
                } else if !in_diff && is_fold_header(&rope, line, FOLD_HEADER_SCAN, tab) {
                    Some((Icon::ChevronDown, 0.55))
                } else {
                    None
                };
                if let Some((icon, alpha)) = icon {
                    let color: Hsla = theme::folding_control().into();
                    let icon_bounds = Bounds::new(
                        point(px(fold_x), px(y + (lh - fold_icon) / 2.)),
                        size(px(fold_icon), px(fold_icon)),
                    );
                    gutter_icons.push((icon_bounds, icon, color.opacity(alpha)));
                    fold_hits.push(FoldHit {
                        bounds: Bounds::new(
                            point(px(fold_x - 2. * scale), px(y)),
                            size(px(gutter_padding), px(lh)),
                        ),
                        line,
                    });
                }
            }

            text_lines.push((point(px(x0), px(y)), shaped));
            rows.push(row);
        }

        // The headers stuck at the top. The one pushed out goes behind those above it.
        let mut sticky_rows = Vec::new();
        let mut sticky_hits = Vec::new();
        for (index, stuck) in stuck.iter().enumerate() {
            let y = top + stuck.y;
            let line = stuck.line;
            let start = rope.line_to_char(line);
            let end = start + line_len(&rope, line).min(LONG_LINE_CHARS);
            let bytes = rope.char_to_byte(start)..rope.char_to_byte(end);
            let bucket = match syntax {
                Some(syntax) => {
                    line_colors(syntax, &buffer.capture_colors, &rope, &[line], bytes).pop()
                }
                None => None,
            };
            let text: String = rope.slice(start..end).chunks().collect();
            let dl = DisplayLine::new(&text, tab);
            let mut colors = colors_for(&rope, &bucket.unwrap_or_default(), start, end, foreground);
            semantic::recolor(&mut colors, start, tokens, &meanings);
            let runs = dl.runs(&colors, &font, inlay_foreground);
            let text = shape(window, dl.text, &runs);
            let color = theme::gutter_foreground().into();
            let number = shape_plain(window, (line + 1).to_string(), color);
            let number_x = left + gutter_padding + numbers_width - f32::from(number.width);
            let bounds = Bounds::new(
                point(px(left), px(y)),
                size(px(width - scrollbar_width), px(lh)),
            );
            let mut background = fill(bounds, theme::sticky_background());
            if index + 1 == stuck_count {
                background = background
                    .border_color(theme::sticky_border())
                    .border_widths(gpui::Edges {
                        bottom: px(scale.max(1.)),
                        ..Default::default()
                    });
            }
            sticky_hits.push((bounds, line));
            sticky_rows.push(StickyRow {
                background,
                number: (point(px(number_x), px(y)), number),
                text: (point(px(text_x0), px(y)), text),
            });
        }
        sticky_rows.reverse();

        // Vertical scrollbar, shown when the content is taller than the view.
        let content_height = scroll_range + height;
        let scrollbar =
            (!single_line && scroll_range > 0. && content_height > height * 1.01).then(|| {
                let track = Bounds::new(
                    point(px(left + width - scrollbar_size), bounds.top()),
                    size(px(scrollbar_size), bounds.size.height),
                );
                let thumb_height = (height * height / content_height)
                    .max(MIN_THUMB_HEIGHT * scale)
                    .min(height);
                let thumb_top = top + (scroll.y / scroll_range) * (height - thumb_height);
                let inset = 3. * scale;
                let thumb = Bounds::new(
                    point(px(left + width - scrollbar_size + inset), px(thumb_top)),
                    size(px(scrollbar_size - 2. * inset), px(thumb_height)),
                );
                ScrollbarLayout {
                    track,
                    thumb,
                    scroll_range,
                }
            });
        // The minimap, now that it is known how far the text is scrolled.
        let mut minimap_quads = Vec::new();
        let mut minimap_late = false;
        let minimap = (minimap.is_some())
            .then(|| Geometry::new((width, height), lh, total_rows, scroll.y, scale))
            .flatten()
            .map(|map| {
                let corner = point(px(left + width - scrollbar_size - map.width), bounds.top());
                let area = Bounds::new(corner, size(px(map.width), bounds.size.height));
                let rows = map.rows(height, total_rows);
                let mut cache = editor.minimap.borrow_mut();
                let source = minimap::Source {
                    version: editor.version,
                    parsed: syntax.is_some_and(syntax::Syntax::is_current),
                    look: minimap::Look::new(theme::generation(), display),
                };
                minimap_late = cache.prepare(source, rows.clone(), Instant::now(), |rows| {
                    minimap_rows(syntax, &buffer.capture_colors, &rope, display, rows)
                });
                // The slider is under the text's bars.
                let slider = Bounds::new(
                    point(corner.x, px(top + map.slider_top)),
                    size(px(map.width), px(map.slider_height)),
                );
                minimap_quads.push(fill(slider, theme::scrollbar_thumb().opacity(0.5)));
                let bar_height = (map.row_height * 0.75).max(1.);
                for row in rows {
                    let y = top + (row as f32 - map.first_row) * map.row_height;
                    for bar in cache.row(row) {
                        let x = f32::from(corner.x) + f32::from(bar.start) * map.column_width;
                        let wide = f32::from(bar.len) * map.column_width;
                        let wide = wide.min(f32::from(area.right()) - x);
                        if wide > 0. {
                            let place =
                                Bounds::new(point(px(x), px(y)), size(px(wide), px(bar_height)));
                            minimap_quads.push(fill(place, bar.color));
                        }
                    }
                }
                MinimapLayout {
                    bounds: area,
                    geometry: map,
                    slider: ScrollbarLayout {
                        track: Bounds::new(corner, size(px(map.width), px(map.extent))),
                        thumb: slider,
                        scroll_range,
                    },
                }
            });
        let scrollbar_thumb = scrollbar
            .as_ref()
            .map(|s| fill(s.thumb, theme::scrollbar_thumb()));
        // Errors and warnings marked along the scrollbar, one mark per pixel row.
        let mut scroll_marks = Vec::new();
        if let Some(track) = scrollbar.as_ref().map(|s| s.track)
            && total_rows > 0
        {
            let track_top = f32::from(track.top());
            let track_h = f32::from(track.size.height);
            let mark_h = (2. * scale).max(2.);
            let mark_w = f32::from(track.size.width) / 3.;
            let mark_x = f32::from(track.right()) - mark_w;
            let mut last: Option<(i32, Severity)> = None;
            let mut marks: Vec<(i32, Severity)> = diagnostics
                .iter()
                .filter(|d| d.severity <= Severity::Warning)
                .map(|d| {
                    let row = display.row_of(&rope, d.range.start.min(rope.len_chars()));
                    let y = track_top + row as f32 / total_rows as f32 * (track_h - mark_h);
                    (y as i32, d.severity)
                })
                .collect();
            marks.sort();
            for mark in marks {
                if last.is_some_and(|l| l.0 == mark.0) {
                    continue;
                }
                last = Some(mark);
                scroll_marks.push(fill(
                    Bounds::new(
                        point(px(mark_x), px(mark.0 as f32)),
                        size(px(mark_w), px(mark_h)),
                    ),
                    squiggle_color(mark.1),
                ));
            }
        }

        let visible_lines = match (specs.first(), specs.last()) {
            (Some(first), Some(last)) => first.line..last.line + 1,
            _ => 0..0,
        };
        self.editor.update(cx, |editor, cx| {
            editor.scroll = scroll;
            editor.restored_top = None;
            if editor.painted_scroll != scroll {
                editor.painted_scroll = scroll;
                editor.scrolled(cx);
            }
            editor.autoscroll = false;
            editor.center_cursor = false;
            editor.lines_shown(visible_lines, cx);
            if minimap_late && editor.minimap_task.is_none() {
                editor.minimap_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(minimap::REFRESH).await;
                    this.update(cx, |this, cx| {
                        this.minimap_task = None;
                        cx.notify();
                    })
                    .ok();
                }));
            }
        });

        Prepaint {
            gutter_bounds,
            text_bounds,
            background_quads,
            gutter_lines,
            gutter_icons,
            gutter_quads,
            text_lines,
            cursors,
            sticky: sticky_rows,
            marks_over_text,
            squiggles,
            scrollbar_thumb,
            minimap: minimap_quads,
            scroll_marks,
            cache: Some(LayoutCache {
                bounds,
                text_bounds,
                gutter_bounds,
                line_height: lh,
                first_row,
                row0_y,
                rows,
                scrollbar,
                minimap,
                fold_hits,
                lens_hits,
                change_hits,
                breakpoint_margin: if with_breakpoints { gutter_padding } else { 0. },
                sticky: sticky_hits,
            }),
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.editor.read(cx).focus_handle.clone();
        // Routes typed text and IME composition to the editor.
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.editor.clone()),
            cx,
        );
        let line_height = window.line_height();
        // The mouse leaving the editor closes a hover popup it opened.
        let editor = self.editor.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && !bounds.contains(&event.position) {
                editor.update(cx, |editor, cx| editor.hover_left(cx));
            }
        });
        // A click elsewhere in the window (another panel, the status bar) closes the
        // popups. Clicks on a completion row stop before they get here.
        let editor = self.editor.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, _, cx| {
            if phase == DispatchPhase::Bubble && !bounds.contains(&event.position) {
                editor.update(cx, |editor, cx| editor.hide_popups(cx));
            }
        });

        window.with_content_mask(
            Some(ContentMask {
                bounds: prepaint.text_bounds,
            }),
            |window| {
                for quad in prepaint.background_quads.drain(..) {
                    window.paint_quad(quad);
                }
                for (origin, line) in &prepaint.text_lines {
                    line.paint(*origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
                for mark in prepaint.marks_over_text.drain(..) {
                    window.paint_quad(mark);
                }
                for (origin, width, style) in prepaint.squiggles.drain(..) {
                    window.paint_underline(origin, width, &style);
                }
                if focus_handle.is_focused(window) {
                    for cursor in prepaint.cursors.drain(..) {
                        window.paint_quad(cursor);
                    }
                }
            },
        );

        window.with_content_mask(
            Some(ContentMask {
                bounds: prepaint.gutter_bounds,
            }),
            |window| {
                for quad in prepaint.gutter_quads.drain(..) {
                    window.paint_quad(quad);
                }
                for (origin, line) in &prepaint.gutter_lines {
                    line.paint(*origin, line_height, TextAlign::Left, None, window, cx)
                        .ok();
                }
                for (bounds, icon, color) in prepaint.gutter_icons.drain(..) {
                    window
                        .paint_svg(
                            bounds,
                            icon.path().into(),
                            None,
                            TransformationMatrix::unit(),
                            color,
                            cx,
                        )
                        .ok();
                }
            },
        );

        for row in prepaint.sticky.drain(..) {
            window.paint_quad(row.background);
            let (at, number) = row.number;
            (number.paint(at, line_height, TextAlign::Left, None, window, cx)).ok();
            let mask = Some(ContentMask {
                bounds: prepaint.text_bounds,
            });
            window.with_content_mask(mask, |window| {
                let (at, text) = row.text;
                (text.paint(at, line_height, TextAlign::Left, None, window, cx)).ok();
            });
        }

        if let Some(map) = prepaint.cache.as_ref().and_then(|c| c.minimap.as_ref()) {
            let mask = Some(ContentMask { bounds: map.bounds });
            window.with_content_mask(mask, |window| {
                for quad in prepaint.minimap.drain(..) {
                    window.paint_quad(quad);
                }
            });
        }
        if let Some(thumb) = prepaint.scrollbar_thumb.take() {
            window.paint_quad(thumb);
        }
        for mark in prepaint.scroll_marks.drain(..) {
            window.paint_quad(mark);
        }

        let cache = prepaint.cache.take();
        self.editor.update(cx, |editor, _| editor.layout = cache);
    }
}

/// What a masked editor draws for `chars` characters: as many dots, so columns,
/// selections and the cursor line up with the hidden text.
fn mask(chars: usize) -> String {
    "\u{2022}".repeat(chars)
}

/// Per-char colors for chars `from..to` of the text, from syntax highlights (byte
/// ranges; later ones override earlier ones).
/// A line as drawn, with the view's inlay hints in it.
fn line_with_inlays(editor: &Editor, rope: &Rope, line: usize) -> DisplayLine {
    let start = rope.line_to_char(line);
    let end = start + line_len(rope, line);
    let tab = editor.display.tab_width();
    if editor.masked {
        return DisplayLine::new(&mask(end - start), tab);
    }
    let hints: Vec<(usize, &InlayHint)> = editor
        .inlays_in(start, end)
        .iter()
        .map(|h| (h.offset - start, h))
        .collect();
    DisplayLine::with_inlays(&line_text(rope, line), &hints, tab)
}

fn colors_for(
    rope: &Rope,
    highlights: &[(Range<usize>, Hsla)],
    from: usize,
    to: usize,
    foreground: Hsla,
) -> Vec<Hsla> {
    let mut colors = vec![foreground; to - from];
    let (from_byte, to_byte) = (rope.char_to_byte(from), rope.char_to_byte(to));
    for (r, color) in highlights {
        let s = rope.byte_to_char(r.start.clamp(from_byte, to_byte)) - from;
        let e = rope.byte_to_char(r.end.clamp(from_byte, to_byte)) - from;
        if s < e {
            colors[s..e].fill(*color);
        }
    }
    colors
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_mask_keeps_columns_in_place() {
        let dl = DisplayLine::new(&mask(3), 4);
        assert_eq!(dl.text, "\u{2022}\u{2022}\u{2022}");
        assert_eq!(dl.byte_for_col(2), 2 * '\u{2022}'.len_utf8());
        assert_eq!(dl.byte_for_col(3), dl.text.len());
        assert_eq!(mask(0), "");
    }

    #[test]
    fn display_line_maps_tabs() {
        let dl = DisplayLine::new("a\tb", 4);
        assert_eq!(dl.text, "a   b");
        assert_eq!(dl.len_chars(), 3);
        assert_eq!(dl.byte_for_col(1), 1);
        assert_eq!(dl.byte_for_col(2), 4);
        assert_eq!(dl.col_for_byte(2), 1);
        assert_eq!(dl.col_for_byte(4), 2);
        assert_eq!(dl.byte_for_col(99), 5);
    }

    #[test]
    fn inlay_hints_are_drawn_between_chars_without_moving_columns() {
        let hint = |label: &str, padding_left: bool| InlayHint {
            offset: 0,
            label: label.to_string().into(),
            padding_left,
            padding_right: false,
        };
        let (ty, end) = (hint(": i32", false), hint("end", true));
        // A hint before the tab, and one past the end of the line.
        let dl = DisplayLine::with_inlays("let x\t= 1", &[(5, &ty), (99, &end)], 4);
        // The tab still reaches the next tab stop of the text, as if the hint were not there.
        assert_eq!(dl.text, "let x: i32   = 1 end");
        assert_eq!(dl.len_chars(), 9);
        // A cursor at the hint's column is drawn before it; the next column after it.
        assert_eq!(dl.byte_for_col(5), 5);
        assert_eq!(dl.byte_for_col(6), 13);
        assert_eq!(dl.byte_for_col(9), 16);
        // A click on the hint lands at its column.
        assert_eq!(dl.col_for_byte(7), 5);
        assert_eq!(dl.col_for_byte(13), 6);
        assert_eq!(dl.inlay_labels().collect::<Vec<_>>(), vec![5..10, 17..20]);

        let (red, black, gray) = (gpui::red(), gpui::black(), gpui::white());
        let mut colors = vec![black; 9];
        colors[..3].fill(red);
        let runs = dl.runs(&colors, &gpui::font("Mono"), gray);
        let got: Vec<(usize, Hsla)> = runs.iter().map(|r| (r.len, r.color)).collect();
        assert_eq!(
            got,
            vec![(3, red), (2, black), (5, gray), (6, black), (4, gray)]
        );
        assert_eq!(got.iter().map(|r| r.0).sum::<usize>(), dl.text.len());
    }

    #[test]
    fn runs_are_cut_to_a_row() {
        let run = |len| TextRun {
            len,
            font: gpui::font("Mono"),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = [run(3), run(4), run(5)];
        let lens = |v: Vec<TextRun>| v.iter().map(|r| r.len).collect::<Vec<_>>();
        assert_eq!(lens(slice_runs(&runs, 0, 12)), vec![3, 4, 5]);
        assert_eq!(lens(slice_runs(&runs, 2, 8)), vec![1, 4, 1]);
        assert_eq!(lens(slice_runs(&runs, 7, 7)), Vec::<usize>::new());
    }
}
