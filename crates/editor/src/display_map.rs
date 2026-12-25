//! Display rows: how the document's lines map to rows on screen once folded regions
//! are hidden, long lines wrap, and empty filler rows (spacers, which line up the two
//! sides of a diff) are put between lines.
//!
//! With word wrap off, nothing folded and no spacers the map is the identity (row =
//! line) and holds no data, so plain editing pays nothing for it. Otherwise it keeps a row count per
//! line (0 for hidden lines) in blocks with running sums, so finding the row of a line,
//! or the line at a row, costs a binary search plus one block scan, and an edit only
//! recounts the lines it touched.
//!
//! No GPUI here: everything is plain data, tested on its own.

use std::ops::Range;
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

use text::ops::Edit;
use text::{Indent, Rope, RopeSlice};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::UnicodeWidthStr;

/// Most folds one document keeps; Fold All stops there.
pub const MAX_FOLDS: usize = 10_000;
/// Most lines with filler rows above them.
pub const MAX_SPACERS: usize = 10_000;
/// Lines longer than this (in chars) are never read whole while drawing: they wrap
/// every `cols` chars instead of at word ends, and only their visible part is shaped.
pub const LONG_LINE_CHARS: usize = 10_000;
/// Narrowest wrap width, so a tiny window cannot turn a file into millions of rows.
pub const MIN_WRAP_COLS: usize = 10;
/// Lines per block of row counts.
const BLOCK: usize = 512;

/// How lines wrap: VS Code's `editor.wordWrap` and `editor.wordWrapColumn`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WordWrap {
    Off,
    /// At the window's edge.
    On,
    /// At a fixed column.
    Column(usize),
    /// At the window's edge or the column, whichever comes first.
    Bounded(usize),
}

/// Most columns `editor.wordWrapColumn` may ask for.
pub const MAX_WRAP_COLUMN: usize = 10_000;
const DEFAULT_WRAP_COLUMN: usize = 80;

impl WordWrap {
    /// From the settings' values; anything unknown means off.
    pub fn from_setting(mode: Option<&str>, column: Option<u64>) -> Self {
        let column = column
            .and_then(|c| usize::try_from(c).ok())
            .unwrap_or(DEFAULT_WRAP_COLUMN)
            .clamp(MIN_WRAP_COLS, MAX_WRAP_COLUMN);
        match mode {
            Some("on") => Self::On,
            Some("wordWrapColumn") => Self::Column(column),
            Some("bounded") => Self::Bounded(column),
            _ => Self::Off,
        }
    }

    /// The wrap width for a view `viewport` columns wide.
    pub fn cols(self, viewport: usize) -> Option<usize> {
        match self {
            Self::Off => None,
            Self::On => Some(viewport),
            Self::Column(c) => Some(c),
            Self::Bounded(c) => Some(c.min(viewport)),
        }
    }
}

// One setting for every editor in the process, read each paint (two atomic loads).
static WRAP_MODE: AtomicU8 = AtomicU8::new(0);
static WRAP_COLUMN: AtomicUsize = AtomicUsize::new(DEFAULT_WRAP_COLUMN);

/// Sets how every editor wraps lines. Views pick it up on their next paint.
pub fn set_word_wrap(wrap: WordWrap) {
    let (mode, column) = match wrap {
        WordWrap::Off => (0, DEFAULT_WRAP_COLUMN),
        WordWrap::On => (1, DEFAULT_WRAP_COLUMN),
        WordWrap::Column(c) => (2, c),
        WordWrap::Bounded(c) => (3, c),
    };
    WRAP_COLUMN.store(column, Ordering::Relaxed);
    WRAP_MODE.store(mode, Ordering::Relaxed);
}

pub fn word_wrap() -> WordWrap {
    let column = WRAP_COLUMN.load(Ordering::Relaxed);
    match WRAP_MODE.load(Ordering::Relaxed) {
        1 => WordWrap::On,
        2 => WordWrap::Column(column),
        3 => WordWrap::Bounded(column),
        _ => WordWrap::Off,
    }
}

/// A folded region: line `start` stays visible, lines `start + 1 ..= end` are hidden.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Fold {
    pub start: usize,
    pub end: usize,
}

/// Row counts per line, in blocks, with running sums of lines and rows per block.
#[derive(Clone, Debug)]
struct RowIndex {
    blocks: Vec<Vec<u32>>,
    /// `line_prefix[b]` / `row_prefix[b]`: lines / rows in `blocks[..b]`. One longer
    /// than `blocks`.
    line_prefix: Vec<usize>,
    row_prefix: Vec<usize>,
}

impl RowIndex {
    fn new(counts: Vec<u32>) -> Self {
        let mut index = Self {
            blocks: chunk(counts),
            line_prefix: Vec::new(),
            row_prefix: Vec::new(),
        };
        index.resum(0);
        index
    }

    /// Recomputes the running sums from block `from` on.
    fn resum(&mut self, from: usize) {
        let from = from.min(self.line_prefix.len().saturating_sub(1));
        self.line_prefix.truncate(from + 1);
        self.row_prefix.truncate(from + 1);
        if self.line_prefix.is_empty() {
            self.line_prefix.push(0);
            self.row_prefix.push(0);
        }
        let (mut lines, mut rows) = (self.line_prefix[from], self.row_prefix[from]);
        for block in &self.blocks[from..] {
            lines += block.len();
            rows += block.iter().map(|&c| c as usize).sum::<usize>();
            self.line_prefix.push(lines);
            self.row_prefix.push(rows);
        }
    }

    fn lines(&self) -> usize {
        self.line_prefix.last().copied().unwrap_or(0)
    }

    fn rows(&self) -> usize {
        self.row_prefix.last().copied().unwrap_or(0)
    }

    /// Block and index within it of `line` (the end if `line` is past it).
    fn locate(&self, line: usize) -> (usize, usize) {
        let last = self.blocks.len() - 1;
        let b = self
            .line_prefix
            .partition_point(|&p| p <= line)
            .saturating_sub(1)
            .min(last);
        (b, (line - self.line_prefix[b]).min(self.blocks[b].len()))
    }

    fn get(&self, line: usize) -> u32 {
        let (b, i) = self.locate(line);
        self.blocks[b].get(i).copied().unwrap_or(0)
    }

    fn first_row(&self, line: usize) -> usize {
        let (b, i) = self.locate(line);
        self.row_prefix[b]
            + self.blocks[b][..i]
                .iter()
                .map(|&c| c as usize)
                .sum::<usize>()
    }

    /// The line holding display row `row` and the row's index within that line; `None`
    /// past the last row.
    fn line_at_row(&self, row: usize) -> Option<(usize, usize)> {
        if row >= self.rows() {
            return None;
        }
        let b = self.row_prefix[1..]
            .partition_point(|&p| p <= row)
            .min(self.blocks.len() - 1);
        let mut acc = self.row_prefix[b];
        for (i, &c) in self.blocks[b].iter().enumerate() {
            let c = c as usize;
            if acc + c > row {
                return Some((self.line_prefix[b] + i, row - acc));
            }
            acc += c;
        }
        None
    }

    /// Replaces the counts of `lines` with `counts`.
    fn splice(&mut self, lines: Range<usize>, counts: impl IntoIterator<Item = u32>) {
        let (b0, i0) = self.locate(lines.start);
        let (b1, i1) = if lines.end > lines.start {
            let (b, i) = self.locate(lines.end - 1);
            (b, i + 1)
        } else {
            (b0, i0)
        };
        let mut merged = Vec::with_capacity(BLOCK * 2);
        merged.extend_from_slice(&self.blocks[b0][..i0]);
        merged.extend(counts);
        merged.extend_from_slice(&self.blocks[b1][i1.min(self.blocks[b1].len())..]);
        let replacement = if merged.len() <= BLOCK * 2 {
            vec![merged]
        } else {
            chunk(merged)
        };
        self.blocks.splice(b0..=b1, replacement);
        self.blocks.retain(|b| !b.is_empty());
        if self.blocks.is_empty() {
            self.blocks.push(Vec::new());
        }
        self.resum(b0);
    }
}

fn chunk(counts: Vec<u32>) -> Vec<Vec<u32>> {
    let mut blocks: Vec<Vec<u32>> = counts.chunks(BLOCK).map(<[u32]>::to_vec).collect();
    if blocks.is_empty() {
        blocks.push(Vec::new());
    }
    blocks
}

/// Where a line breaks into rows when it may be `cols` columns wide: the char column
/// each continuation row starts at goes into `breaks`, and the continuation rows'
/// indent (in columns) is returned.
///
/// Breaks go after spaces when a word would cross the edge, inside a word only when it
/// is longer than a row, and never inside a grapheme cluster. Continuation rows are
/// indented like the line, unless that would leave them less than half the width.
pub fn wrap_line(text: &str, cols: usize, breaks: &mut Vec<usize>, tab: usize) -> usize {
    breaks.clear();
    let cols = cols.max(1);
    // Every char is at least one byte, and only tabs are wider than their bytes.
    if text.len() <= cols && !text.contains('\t') {
        return 0;
    }
    let mut tab_col = 0;
    let indent: usize = text
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .map(|c| {
            let w = if c == '\t' { tab - tab_col % tab } else { 1 };
            tab_col += w;
            w
        })
        .sum();
    let indent = if indent * 2 > cols { 0 } else { indent };

    let mut state = Wrapper {
        tab,
        cols,
        indent,
        breaks,
        tab_col: 0,
        row_width: 0,
        row_start: 0,
        candidate: None,
        prev_space: false,
        content: false,
    };
    if text.is_ascii() {
        for (col, byte) in text.bytes().enumerate() {
            state.step(col, byte == b' ' || byte == b'\t', byte == b'\t', 1);
        }
    } else {
        let mut col = 0;
        for g in text.graphemes(true) {
            let tab = g == "\t";
            let space = tab || g == " ";
            state.step(col, space, tab, g.width());
            col += g.chars().count();
        }
    }
    indent
}

struct Wrapper<'a> {
    /// Columns between tab stops.
    tab: usize,
    cols: usize,
    indent: usize,
    breaks: &'a mut Vec<usize>,
    /// Column for tab stops, counted from the line start as the drawn text does.
    tab_col: usize,
    row_width: usize,
    row_start: usize,
    /// The latest word start in this row, with the row width before it.
    candidate: Option<(usize, usize)>,
    prev_space: bool,
    /// Past the line's leading indentation (breaking inside it would leave a blank row).
    content: bool,
}

impl Wrapper<'_> {
    fn step(&mut self, col: usize, space: bool, tab: bool, width: usize) {
        let width = if tab {
            self.tab - self.tab_col % self.tab
        } else {
            width
        };
        if !space && self.prev_space && self.content {
            self.candidate = Some((col, self.row_width));
        }
        if self.row_width + width > self.cols && col > self.row_start {
            match self.candidate.filter(|&(c, _)| c > self.row_start) {
                Some((c, before)) => {
                    self.breaks.push(c);
                    self.row_width = self.indent + (self.row_width - before);
                    self.row_start = c;
                }
                None => {
                    self.breaks.push(col);
                    self.row_width = self.indent;
                    self.row_start = col;
                }
            }
            self.candidate = None;
        }
        self.row_width += width;
        self.tab_col += width;
        self.prev_space = space;
        self.content |= !space;
    }
}

/// The rows of one line: where each starts (char columns) and the indent of all rows
/// after the first.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LineRows {
    /// Start column of each row; the first is always 0.
    pub starts: Vec<usize>,
    pub indent: usize,
    /// Chars in the line (without its line break).
    pub len: usize,
}

impl LineRows {
    pub fn count(&self) -> usize {
        self.starts.len()
    }

    /// Columns `start..end` of row `i`.
    pub fn row(&self, i: usize) -> Range<usize> {
        let start = self.starts.get(i).copied().unwrap_or(self.len);
        let end = self.starts.get(i + 1).copied().unwrap_or(self.len);
        start..end
    }

    /// The row a cursor at `col` is drawn on: a break column belongs to the row it starts.
    pub fn row_of(&self, col: usize) -> usize {
        self.starts.partition_point(|&s| s <= col).saturating_sub(1)
    }
}

/// See the module docs.
#[derive(Clone, Debug)]
pub struct DisplayMap {
    wrap_cols: Option<usize>,
    /// Columns between tab stops.
    tab: usize,
    /// Sorted by start, then by end (outer first). Folds may nest.
    folds: Vec<Fold>,
    /// Hidden line ranges, merged from the folds; sorted and disjoint.
    hidden: Vec<Range<usize>>,
    /// `None` while the map is the identity.
    rows: Option<RowIndex>,
    /// The text `rows` was counted for, while `rows` is kept.
    base: Option<Rope>,
    /// Empty rows above lines: (line, rows), sorted by line, one entry per line. A line
    /// equal to the line count means after the last line. Moved along with edits.
    spacers: Vec<(usize, u32)>,
    /// The user can't fold (the diff editor, whose sides must stay lined up: it sets
    /// the same folds on both with [`DisplayMap::set_layout`]).
    no_folds: bool,
}

impl Default for DisplayMap {
    fn default() -> Self {
        Self {
            wrap_cols: None,
            tab: Indent::default().tab_width(),
            folds: Vec::new(),
            hidden: Vec::new(),
            rows: None,
            base: None,
            spacers: Vec::new(),
            no_folds: false,
        }
    }
}

impl DisplayMap {
    pub fn tab_width(&self) -> usize {
        self.tab
    }

    /// Shows tab characters `columns` wide.
    pub fn set_tab_width(&mut self, rope: &Rope, columns: usize) {
        let columns = columns.max(1);
        if columns != self.tab {
            self.tab = columns;
            if self.wrap_cols.is_some() {
                self.rebuild(rope);
            }
        }
    }

    pub fn wrap_cols(&self) -> Option<usize> {
        self.wrap_cols
    }

    pub fn folds(&self) -> &[Fold] {
        &self.folds
    }

    /// Wraps lines at `cols` columns, or stops wrapping with `None`.
    pub fn set_wrap(&mut self, rope: &Rope, cols: Option<usize>) {
        let cols = cols.map(|c| c.max(MIN_WRAP_COLS));
        if cols != self.wrap_cols {
            self.wrap_cols = cols;
            self.rebuild(rope);
        }
    }

    /// Display rows in the document (filler rows included).
    pub fn row_count(&self, rope: &Rope) -> usize {
        match &self.rows {
            Some(rows) => rows.rows().max(1) + self.trailing_spacer(),
            None => rope.len_lines(),
        }
    }

    /// The first display row of `line`'s text (for a hidden line, the row after its
    /// fold's). Filler rows above the line come before it.
    pub fn first_row(&self, line: usize) -> usize {
        match &self.rows {
            Some(rows) => rows.first_row(line) + self.spacer_rows(line),
            None => line,
        }
    }

    /// The line at display row `row` and the row's index within that line's text. A
    /// filler row gives the line below it, at its first row; rows past the end give the
    /// last line's last row.
    pub fn line_at_row(&self, rope: &Rope, row: usize) -> (usize, usize) {
        match &self.rows {
            Some(rows) => match rows.line_at_row(row) {
                Some((line, sub)) => (line, sub.saturating_sub(self.spacer_rows(line))),
                None => {
                    let line = self.prev_visible(rope.len_lines() - 1);
                    let count = rows.get(line) as usize - self.spacer_rows(line);
                    (line, count.saturating_sub(1))
                }
            },
            None => (row.min(rope.len_lines() - 1), 0),
        }
    }

    // ------------------------------------------------------------------ spacers

    /// The filler rows: (line they are above, rows), sorted by line.
    pub fn spacers(&self) -> &[(usize, u32)] {
        &self.spacers
    }

    /// Empty rows shown above `line` (0 for hidden lines).
    pub fn spacer_rows(&self, line: usize) -> usize {
        if self.spacers.is_empty() || self.is_hidden(line) {
            return 0;
        }
        match self.spacers.binary_search_by_key(&line, |s| s.0) {
            Ok(i) => self.spacers[i].1 as usize,
            Err(_) => 0,
        }
    }

    /// Empty rows after the last line.
    pub fn trailing_spacer(&self) -> usize {
        let lines = self.rows.as_ref().map_or(usize::MAX, RowIndex::lines);
        self.spacers
            .iter()
            .rev()
            .take_while(|s| s.0 >= lines)
            .map(|s| s.1 as usize)
            .sum()
    }

    /// Whether display row `row` is a filler row rather than text.
    pub fn is_spacer_row(&self, rope: &Rope, row: usize) -> bool {
        match &self.rows {
            Some(rows) if !self.spacers.is_empty() => match rows.line_at_row(row) {
                Some((line, sub)) => sub < self.spacer_rows(line),
                None => row < self.row_count(rope),
            },
            _ => false,
        }
    }

    /// The nearest text row to `row`, looking down (`forward`) or up first. Filler rows
    /// at the very top or bottom fall back to the other direction.
    pub fn text_row(&self, rope: &Rope, row: usize, forward: bool) -> usize {
        if !self.is_spacer_row(rope, row) {
            return row;
        }
        let (line, _) = self.line_at_row(rope, row);
        let below = self.first_row(line);
        let past_end = below < row;
        if forward && !past_end {
            return below;
        }
        // The last text row above the filler: the end of the line before it.
        let above = if past_end {
            Some(line)
        } else {
            line.checked_sub(1).map(|l| self.prev_visible(l))
        };
        match above {
            Some(prev) => self.first_row(prev) + self.line_rows(rope, prev).count() - 1,
            None => below,
        }
    }

    /// Sets the filler rows: (line, rows) pairs, where a line equal to the line count
    /// means after the last line. Returns whether anything changed.
    pub fn set_spacers(&mut self, rope: &Rope, list: Vec<(usize, u32)>) -> bool {
        let mut list: Vec<(usize, u32)> = list
            .into_iter()
            .filter(|s| s.1 > 0)
            .map(|(line, rows)| (line.min(rope.len_lines()), rows))
            .collect();
        list.sort_by_key(|s| s.0);
        list.dedup_by(|b, a| {
            if a.0 == b.0 {
                a.1 = a.1.saturating_add(b.1);
                true
            } else {
                false
            }
        });
        list.truncate(MAX_SPACERS);
        if list == self.spacers {
            return false;
        }
        let old = std::mem::replace(&mut self.spacers, list);
        if self.rows.is_none() || self.base_differs(rope) {
            self.rebuild(rope);
            return true;
        }
        // Recount only the lines whose filler changed (both lists are sorted).
        let mut lines: Vec<usize> = old
            .iter()
            .chain(&self.spacers)
            .map(|s| s.0)
            .filter(|&l| l < rope.len_lines())
            .collect();
        lines.sort_unstable();
        lines.dedup();
        if lines.len() > 256 {
            self.rebuild(rope);
            return true;
        }
        for line in lines {
            let count = self.count_line(rope.line(line), line);
            if let Some(rows) = &mut self.rows {
                rows.splice(line..line + 1, [count]);
            }
        }
        if !self.needs_index() {
            self.rows = None;
            self.base = None;
        }
        true
    }

    /// Sets how one side of a diff is laid out, all at once: the wrap width, the filler
    /// rows (as in [`Self::set_spacers`]) and the folds (sorted by start, not nested),
    /// replacing the ones there. Returns whether anything changed.
    pub fn set_layout(
        &mut self,
        rope: &Rope,
        wrap: Option<usize>,
        spacers: Vec<(usize, u32)>,
        mut folds: Vec<Fold>,
    ) -> bool {
        folds.retain(|f| f.start < f.end && f.end < rope.len_lines());
        folds.truncate(MAX_FOLDS);
        let wrap = wrap.map(|c| c.max(MIN_WRAP_COLS));
        if wrap == self.wrap_cols && folds == self.folds {
            return self.set_spacers(rope, spacers);
        }
        self.wrap_cols = wrap;
        self.hidden = merge_hidden(&folds);
        self.folds = folds;
        // Dropped first, so that the rows are counted once, with everything set.
        self.rows = None;
        self.base = None;
        if !self.set_spacers(rope, spacers) {
            self.rebuild(rope);
        }
        true
    }

    /// Whether rows differ from lines (otherwise no index is kept).
    fn needs_index(&self) -> bool {
        self.wrap_cols.is_some() || !self.folds.is_empty() || !self.spacers.is_empty()
    }

    /// Moves the filler rows along with edits (`spans` as in `apply_descending`, in
    /// text order): fillers below an edit move with the lines, fillers above lines an
    /// edit replaced stay inside its new lines.
    fn map_spacers(&mut self, spans: &[(Range<usize>, usize, usize, usize, isize)]) {
        if self.spacers.is_empty() {
            return;
        }
        let mut i = 0;
        let mut shift = 0isize;
        let mut mapped: Vec<(usize, u32)> = Vec::with_capacity(self.spacers.len());
        for &(line, rows) in &self.spacers {
            while i < spans.len() && spans[i].2 < line {
                shift += spans[i].4;
                i += 1;
            }
            let new = match spans.get(i) {
                // `line` was one of the lines this edit replaced.
                Some(s) if s.1 < line => (s.1 as isize + shift) as usize + (line - s.1).min(s.3),
                _ => (line as isize + shift).max(0) as usize,
            };
            match mapped.last_mut() {
                Some(last) if last.0 == new => last.1 = last.1.saturating_add(rows),
                _ => mapped.push((new, rows)),
            }
        }
        self.spacers = mapped;
    }

    pub fn is_hidden(&self, line: usize) -> bool {
        let i = self.hidden.partition_point(|r| r.end <= line);
        self.hidden.get(i).is_some_and(|r| r.contains(&line))
    }

    /// `line`, or the next line after it that is not hidden.
    pub fn next_visible(&self, line: usize) -> usize {
        let i = self.hidden.partition_point(|r| r.end <= line);
        match self.hidden.get(i) {
            Some(r) if r.contains(&line) => r.end,
            _ => line,
        }
    }

    /// `line`, or the nearest line before it that is not hidden.
    pub fn prev_visible(&self, line: usize) -> usize {
        let i = self.hidden.partition_point(|r| r.end <= line);
        match self.hidden.get(i) {
            Some(r) if r.contains(&line) => r.start.saturating_sub(1),
            _ => line,
        }
    }

    /// How line `line` splits into rows (one row when not wrapping).
    pub fn line_rows(&self, rope: &Rope, line: usize) -> LineRows {
        line_rows(rope, line, self.wrap_cols, self.tab)
    }

    /// Display row of the cursor at char `pos`, and the row's index within its line.
    pub fn row_of(&self, rope: &Rope, pos: usize) -> usize {
        let pos = pos.min(rope.len_chars());
        let line = rope.char_to_line(pos);
        let first = self.first_row(line);
        if self.wrap_cols.is_none() {
            return first;
        }
        first
            + self
                .line_rows(rope, line)
                .row_of(pos - rope.line_to_char(line))
    }

    /// Where a cursor moved to `pos` lands when that is inside folded lines: past the
    /// fold (moving forward) or at the end of its header line (moving back).
    pub fn skip_hidden(&self, rope: &Rope, pos: usize, forward: bool) -> usize {
        if self.hidden.is_empty() {
            return pos;
        }
        let pos = pos.min(rope.len_chars());
        let line = rope.char_to_line(pos);
        if !self.is_hidden(line) {
            return pos;
        }
        if forward {
            let next = self.next_visible(line);
            if next < rope.len_lines() {
                return rope.line_to_char(next);
            }
        }
        let header = self.prev_visible(line);
        rope.line_to_char(header) + line_len(rope.line(header))
    }

    /// Whether any line is hidden.
    pub fn has_folds(&self) -> bool {
        !self.folds.is_empty()
    }

    // ------------------------------------------------------------------ folding

    /// The fold whose header is `line`, if any (the outermost).
    pub fn fold_at(&self, line: usize) -> Option<Fold> {
        let i = self.folds.partition_point(|f| f.start < line);
        self.folds.get(i).filter(|f| f.start == line).copied()
    }

    /// Folds `start..=end` (header `start`). False if it is not a valid region, already
    /// folded, or the fold limit is reached.
    pub fn fold(&mut self, rope: &Rope, fold: Fold) -> bool {
        if !self.insert_fold(rope, fold) {
            return false;
        }
        let hidden = fold.start + 1..fold.end + 1;
        self.after_folds_changed(rope, std::slice::from_ref(&hidden));
        true
    }

    /// Folds many regions at once.
    pub fn fold_many(&mut self, rope: &Rope, folds: impl IntoIterator<Item = Fold>) -> usize {
        let mut added = 0;
        for fold in folds {
            if self.insert_fold(rope, fold) {
                added += 1;
            }
        }
        if added > 0 {
            self.after_folds_changed(rope, &[]);
        }
        added
    }

    /// Turns folding off (unfolding everything) or back on.
    pub fn set_folding(&mut self, rope: &Rope, allowed: bool) {
        let was_allowed = !std::mem::replace(&mut self.no_folds, !allowed);
        // Folds set while it is off stay until it is turned on or off again.
        if was_allowed != allowed && !self.folds.is_empty() {
            self.unfold_where(rope, |_| true);
        }
    }

    fn insert_fold(&mut self, rope: &Rope, fold: Fold) -> bool {
        if self.no_folds
            || fold.end <= fold.start
            || fold.end >= rope.len_lines()
            || self.folds.len() >= MAX_FOLDS
        {
            return false;
        }
        let at = self.folds.partition_point(|f| {
            (f.start, std::cmp::Reverse(f.end)) < (fold.start, std::cmp::Reverse(fold.end))
        });
        if self.folds.get(at) == Some(&fold) {
            return false;
        }
        self.folds.insert(at, fold);
        true
    }

    /// Removes the folds `keep` rejects. Returns how many were removed.
    pub fn unfold_where(&mut self, rope: &Rope, mut remove: impl FnMut(&Fold) -> bool) -> usize {
        let mut removed = Vec::new();
        self.folds.retain(|f| {
            let gone = remove(f);
            if gone {
                removed.push(f.start + 1..f.end + 1);
            }
            !gone
        });
        if !removed.is_empty() {
            self.after_folds_changed(rope, &removed);
        }
        removed.len()
    }

    /// Recounts after folds were added or removed. `changed` lists the line ranges
    /// whose hidden state may differ; empty means recount everything.
    fn after_folds_changed(&mut self, rope: &Rope, changed: &[Range<usize>]) {
        self.hidden = merge_hidden(&self.folds);
        if self.rows.is_none() || changed.is_empty() || self.base_differs(rope) {
            return self.rebuild(rope);
        }
        for range in changed {
            let range = range.start..range.end.min(rope.len_lines());
            let counts: Vec<u32> = range
                .clone()
                .map(|line| self.count_line(rope.line(line), line))
                .collect();
            if let Some(rows) = &mut self.rows {
                rows.splice(range, counts);
            }
        }
        if !self.needs_index() {
            self.rows = None;
            self.base = None;
        }
    }

    // -------------------------------------------------------------- following edits

    /// Follows `edits` (made one after another) that turned the map's text into `new`.
    pub fn apply(&mut self, edits: &[Edit], new: &Rope) {
        let Some(base) = self.base.clone() else {
            return;
        };
        if edits.is_empty() {
            if self.base_differs(new) {
                self.reset(new);
            }
            return;
        }
        // What the edits say the length becomes, to catch edits that do not match.
        let expected = edits.iter().fold(base.len_chars() as isize, |n, e| {
            n + e.text.chars().count() as isize - e.range.end.saturating_sub(e.range.start) as isize
        });
        let descending = edits
            .windows(2)
            .all(|w| w[1].range.end <= w[0].range.start && w[1].range.start <= w[1].range.end);
        let ok = if descending {
            self.apply_descending(&base, new, edits)
        } else {
            // Replay the edits one at a time: each one alone is in descending order.
            let mut text = base;
            let mut ok = true;
            for edit in edits {
                let len = text.len_chars();
                let range =
                    edit.range.start.min(len)..edit.range.end.clamp(edit.range.start.min(len), len);
                let before = text.clone();
                text.remove(range.clone());
                text.insert(range.start, &edit.text);
                let one = [Edit::new(range, edit.text.clone())];
                if !self.apply_descending(&before, &text, &one) {
                    ok = false;
                    break;
                }
            }
            ok
        };
        let lines_match = self
            .rows
            .as_ref()
            .is_some_and(|r| r.lines() == new.len_lines());
        if !ok || expected != new.len_chars() as isize || !lines_match {
            // The edits did not describe the change; start over without folds rather
            // than hide the wrong lines.
            self.reset(new);
        } else {
            self.base = Some(new.clone());
        }
    }

    /// The text changed in a way not described by edits: folds are dropped.
    pub fn reset(&mut self, rope: &Rope) {
        self.folds.clear();
        self.hidden.clear();
        let lines = rope.len_lines();
        let mut kept: Vec<(usize, u32)> = Vec::with_capacity(self.spacers.len());
        for &(line, rows) in &self.spacers {
            let line = line.min(lines);
            match kept.last_mut() {
                Some(last) if last.0 == line => last.1 = last.1.saturating_add(rows),
                _ => kept.push((line, rows)),
            }
        }
        self.spacers = kept;
        self.rebuild(rope);
    }

    /// Edits in `base` coordinates, last in the text first, not overlapping.
    fn apply_descending(&mut self, base: &Rope, new: &Rope, edits: &[Edit]) -> bool {
        let len = base.len_chars();
        // In text order: (chars, base lines, inserted line breaks, line delta).
        let mut spans: Vec<(Range<usize>, usize, usize, usize, isize)> =
            Vec::with_capacity(edits.len());
        for edit in edits.iter().rev() {
            if edit.range.start > edit.range.end || edit.range.end > len {
                return false;
            }
            let l0 = base.char_to_line(edit.range.start);
            let l1 = base.char_to_line(edit.range.end);
            let k = edit.text.bytes().filter(|&b| b == b'\n').count();
            spans.push((
                edit.range.clone(),
                l0,
                l1,
                k,
                k as isize - (l1 - l0) as isize,
            ));
        }

        self.map_spacers(&spans);

        // Folds: drop the ones an edit reaches into, move the rest.
        let mut dropped = false;
        if !self.folds.is_empty() {
            let mut shift_before = Vec::with_capacity(spans.len() + 1);
            shift_before.push(0isize);
            for s in &spans {
                shift_before.push(shift_before.last().copied().unwrap_or(0) + s.4);
            }
            let ends: Vec<usize> = spans.iter().map(|s| s.0.end).collect();
            let starts: Vec<usize> = spans.iter().map(|s| s.0.start).collect();
            let mut kept = Vec::with_capacity(self.folds.len());
            for fold in &self.folds {
                if fold.end >= base.len_lines() {
                    dropped = true;
                    continue;
                }
                // The header's line break up to the end of the last hidden line.
                let header_end = base.line_to_char(fold.start + 1) - 1;
                let region_end = base.line_to_char(fold.end) + line_len(base.line(fold.end));
                // Edits are sorted and disjoint: the first one ending after the header
                // break is the only one that can reach into the region first.
                let i = ends.partition_point(|&e| e <= header_end);
                let touched = i < spans.len() && starts[i] < region_end && ends[i] > header_end;
                if touched {
                    dropped = true;
                    continue;
                }
                let shift = shift_before[i];
                kept.push(Fold {
                    start: (fold.start as isize + shift) as usize,
                    end: (fold.end as isize + shift) as usize,
                });
            }
            self.folds = kept;
            self.hidden = merge_hidden(&self.folds);
        }
        if dropped {
            self.rebuild(new);
            return true;
        }

        // Row counts: splice each edit's lines, last first so earlier lines keep their
        // numbers, counting the new lines in the new text.
        let mut shift_after: isize = spans.iter().map(|s| s.4).sum();
        let mut updates = Vec::with_capacity(spans.len());
        for s in spans.iter().rev() {
            shift_after -= s.4;
            let first_new = (s.1 as isize + shift_after) as usize;
            updates.push((s.1..s.2 + 1, first_new..first_new + s.3 + 1));
        }
        for (old, new_lines) in updates {
            if new_lines.end > new.len_lines() {
                return false;
            }
            let counts: Vec<u32> = new_lines
                .clone()
                .map(|line| self.count_line(new.line(line), line))
                .collect();
            match &mut self.rows {
                Some(rows) if old.end <= rows.lines() => rows.splice(old, counts),
                _ => return false,
            }
        }
        true
    }

    // ------------------------------------------------------------------ counting

    fn base_differs(&self, rope: &Rope) -> bool {
        match (&self.base, &self.rows) {
            (Some(base), Some(rows)) => {
                base.len_chars() != rope.len_chars()
                    || base.len_bytes() != rope.len_bytes()
                    || rows.lines() != rope.len_lines()
            }
            _ => false,
        }
    }

    /// Counts every line again.
    fn rebuild(&mut self, rope: &Rope) {
        if !self.needs_index() {
            self.rows = None;
            self.base = None;
            return;
        }
        let mut counts = Vec::with_capacity(rope.len_lines());
        let mut hidden = self.hidden.iter().peekable();
        for (line, slice) in rope.lines().enumerate() {
            while hidden.peek().is_some_and(|r| r.end <= line) {
                hidden.next();
            }
            let is_hidden = hidden.peek().is_some_and(|r| r.contains(&line));
            counts.push(if is_hidden {
                0
            } else {
                self.wrap_count(slice) + self.spacer_rows(line) as u32
            });
        }
        counts.resize(rope.len_lines(), 1);
        self.rows = Some(RowIndex::new(counts));
        self.base = Some(rope.clone());
    }

    fn count_line(&self, slice: RopeSlice, line: usize) -> u32 {
        if self.is_hidden(line) {
            0
        } else {
            self.wrap_count(slice) + self.spacer_rows(line) as u32
        }
    }

    /// Rows a visible line takes.
    fn wrap_count(&self, slice: RopeSlice) -> u32 {
        wrap_count(slice, self.wrap_cols, self.tab)
    }
}

/// Rows a line takes when lines wrap at `wrap` columns.
fn wrap_count(slice: RopeSlice, wrap: Option<usize>, tab: usize) -> u32 {
    let Some(cols) = wrap else {
        return 1;
    };
    let len = line_len(slice);
    if len > LONG_LINE_CHARS {
        return len.div_ceil(cols).max(1).min(u32::MAX as usize) as u32;
    }
    if slice.len_bytes() <= cols + 1 && !slice.chunks().any(|c| c.contains('\t')) {
        return 1;
    }
    let mut breaks = Vec::new();
    wrap_line(&line_string(slice), cols, &mut breaks, tab);
    (breaks.len() + 1) as u32
}

/// How line `line` splits into rows when lines wrap at `wrap` columns.
pub fn line_rows(rope: &Rope, line: usize, wrap: Option<usize>, tab: usize) -> LineRows {
    let slice = rope.line(line);
    let len = line_len(slice);
    let mut starts = vec![0];
    let mut indent = 0;
    if let Some(cols) = wrap {
        if len > LONG_LINE_CHARS {
            starts.extend((1..len.div_ceil(cols)).map(|r| r * cols));
        } else if slice.len_bytes() > cols || slice.chunks().any(|c| c.contains('\t')) {
            let text = line_string(slice);
            let mut breaks = Vec::new();
            indent = wrap_line(&text, cols, &mut breaks, tab);
            starts.extend(breaks);
        }
    }
    LineRows {
        starts,
        indent,
        len,
    }
}

/// Rows that lines `lines` of `rope` take when they wrap at `wrap` columns, as a
/// [`DisplayMap`] set to that width shows them.
pub fn wrapped_rows(rope: &Rope, lines: Range<usize>, wrap: Option<usize>, tab: usize) -> usize {
    let end = lines.end.min(rope.len_lines());
    if wrap.is_none() || lines.start >= end {
        return lines.len();
    }
    rope.lines_at(lines.start)
        .take(end - lines.start)
        .map(|l| wrap_count(l, wrap, tab) as usize)
        .sum()
}

/// Chars in a line, without its line break.
fn line_len(slice: RopeSlice) -> usize {
    let n = slice.len_chars();
    if n > 0 && slice.char(n - 1) == '\n' {
        n - 1
    } else {
        n
    }
}

/// A line's text without its line break.
fn line_string(slice: RopeSlice) -> String {
    let mut text = String::with_capacity(slice.len_bytes());
    for chunk in slice.chunks() {
        text.push_str(chunk);
    }
    if text.ends_with('\n') {
        text.pop();
    }
    text
}

fn merge_hidden(folds: &[Fold]) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    // Folds are sorted by start, so one pass merges them.
    for f in folds {
        let r = f.start + 1..f.end + 1;
        match out.last_mut() {
            Some(last) if r.start <= last.end => last.end = last.end.max(r.end),
            _ => out.push(r),
        }
    }
    out
}

/// Indentation-based folding regions within `lines`: a line followed by lines indented
/// deeper (blank lines in between belong to the region) folds down to the last deeper
/// line. Returns regions sorted by start, at most `limit`. One pass over the lines.
pub fn indent_regions(rope: &Rope, lines: Range<usize>, limit: usize, tab: usize) -> Vec<Fold> {
    let mut regions = Vec::new();
    // Open headers: (line, indent).
    let mut stack: Vec<(usize, usize)> = Vec::new();
    let first = lines.start.min(rope.len_lines());
    let mut last_content = first;
    let count = lines.end.min(rope.len_lines()).saturating_sub(first);
    for (i, slice) in rope.lines_at(first).take(count).enumerate() {
        let line = first + i;
        let Some(indent) = indent_of(slice, tab) else {
            continue;
        };
        while let Some(&(header, header_indent)) = stack.last() {
            if header_indent < indent {
                break;
            }
            stack.pop();
            if last_content > header {
                regions.push(Fold {
                    start: header,
                    end: last_content,
                });
            }
        }
        stack.push((line, indent));
        last_content = line;
    }
    while let Some((header, _)) = stack.pop() {
        if last_content > header {
            regions.push(Fold {
                start: header,
                end: last_content,
            });
        }
    }
    // A header whose next content line is not deeper got an empty region above and
    // was skipped; the rest may still be nested only partly deeper (a dedent ends it).
    regions.retain(|f| f.end > f.start);
    regions.sort_by_key(|f| (f.start, std::cmp::Reverse(f.end)));
    regions.truncate(limit);
    regions
}

/// The innermost indentation region with header `line` or containing it, looking at
/// no more than `max_lines` lines around it.
pub fn region_at(rope: &Rope, line: usize, max_lines: usize, tab: usize) -> Option<Fold> {
    let line = line.min(rope.len_lines() - 1);
    // A header: the next content line is deeper.
    region_from(rope, line, max_lines, tab).or_else(|| enclosing_region(rope, line, max_lines, tab))
}

/// The innermost region around `line` whose header is above it.
pub fn enclosing_region(rope: &Rope, line: usize, max_lines: usize, tab: usize) -> Option<Fold> {
    let last = rope.len_lines() - 1;
    let line = line.min(last);
    let own = (line..=last.min(line + max_lines))
        .find_map(|l| indent_of(rope.line(l), tab))
        .unwrap_or(0);
    let mut want = own;
    let lowest = line.saturating_sub(max_lines);
    for l in (lowest..line).rev() {
        let Some(indent) = indent_of(rope.line(l), tab) else {
            continue;
        };
        if indent < want {
            if let Some(fold) = region_from(rope, l, max_lines, tab)
                && fold.end >= line
            {
                return Some(fold);
            }
            want = indent;
            if want == 0 {
                break;
            }
        }
    }
    None
}

/// The region with header `line`, if the next content line is deeper.
pub fn region_from(rope: &Rope, line: usize, max_lines: usize, tab: usize) -> Option<Fold> {
    let last = rope.len_lines() - 1;
    let indent = indent_of(rope.line(line), tab)?;
    let mut end = None;
    for l in line + 1..=last.min(line.saturating_add(max_lines)) {
        match indent_of(rope.line(l), tab) {
            None => continue,
            Some(i) if i > indent => end = Some(l),
            Some(_) => break,
        }
    }
    end.map(|end| Fold { start: line, end })
}

/// Whether `line` starts an indentation region: the next non-blank line (within
/// `max_lines`) is indented deeper.
pub fn is_fold_header(rope: &Rope, line: usize, max_lines: usize, tab: usize) -> bool {
    let Some(indent) = indent_of(rope.line(line), tab) else {
        return false;
    };
    let last = rope.len_lines() - 1;
    (line + 1..=last.min(line.saturating_add(max_lines)))
        .find_map(|l| indent_of(rope.line(l), tab))
        .is_some_and(|next| next > indent)
}

/// Screen column of char column `col` in a line, with tabs expanded (no copy of the line).
pub fn visual_col_in(line: RopeSlice, col: usize, tab: usize) -> usize {
    line.chars().take(col).fold(
        0,
        |v, ch| {
            if ch == '\t' { v + tab - v % tab } else { v + 1 }
        },
    )
}

/// Char column of a line closest to screen column `target`, tabs expanded, not past
/// the line's end.
pub fn col_for_visual_in(line: RopeSlice, target: usize, tab: usize) -> usize {
    let mut v = 0;
    let mut col = 0;
    for ch in line.chars() {
        if v >= target || ch == '\n' {
            return col;
        }
        v += if ch == '\t' { tab - v % tab } else { 1 };
        col += 1;
    }
    col
}

/// Indent width of a line, or `None` for a blank one.
pub(crate) fn indent_of(slice: RopeSlice, tab: usize) -> Option<usize> {
    let mut width = 0;
    for c in slice.chars() {
        match c {
            ' ' => width += 1,
            '\t' => width += tab - width % tab,
            '\n' | '\r' => return None,
            _ => return Some(width),
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows_of(map: &DisplayMap, rope: &Rope) -> Vec<usize> {
        (0..rope.len_lines())
            .map(|l| {
                if map.is_hidden(l) {
                    0
                } else if map.wrap_cols.is_some() {
                    map.line_rows(rope, l).count()
                } else {
                    1
                }
            })
            .collect()
    }

    /// The row index agrees with counting every line from scratch (filler rows above
    /// each line included).
    fn check(map: &DisplayMap, rope: &Rope) {
        let text_rows = rows_of(map, rope);
        let expected: Vec<usize> = text_rows
            .iter()
            .enumerate()
            .map(|(l, &n)| if n == 0 { 0 } else { n + map.spacer_rows(l) })
            .collect();
        if let Some(rows) = &map.rows {
            let got: Vec<usize> = (0..rope.len_lines())
                .map(|l| rows.get(l) as usize)
                .collect();
            assert_eq!(got, expected, "row counts");
            assert_eq!(rows.rows(), expected.iter().sum::<usize>());
        }
        let mut row = 0;
        for (line, &n) in text_rows.iter().enumerate() {
            if n > 0 {
                for k in 0..map.spacer_rows(line) {
                    assert!(map.is_spacer_row(rope, row + k), "filler above {line}");
                    assert_eq!(map.line_at_row(rope, row + k), (line, 0));
                }
                row += map.spacer_rows(line);
                assert_eq!(map.first_row(line), row, "first row of line {line}");
                for sub in 0..n {
                    assert_eq!(map.line_at_row(rope, row + sub), (line, sub));
                    assert!(!map.is_spacer_row(rope, row + sub));
                }
            }
            row += n;
        }
        if map.rows.is_some() {
            assert_eq!(map.row_count(rope), row.max(1) + map.trailing_spacer());
        }
    }

    fn wrapped(text: &str, cols: usize) -> (Vec<usize>, usize) {
        let mut breaks = Vec::new();
        let indent = wrap_line(text, cols, &mut breaks, 4);
        (breaks, indent)
    }

    #[test]
    fn wrap_breaks_after_spaces_and_inside_long_words() {
        assert_eq!(wrapped("short", 10), (vec![], 0));
        // "hello world again": "world" does not fit after "hello ".
        assert_eq!(wrapped("hello world again", 10).0, vec![6, 12]);
        // A word longer than a row breaks inside it.
        assert_eq!(wrapped("abcdefghijklmnop", 5).0, vec![5, 10, 15]);
    }

    #[test]
    fn a_long_first_word_does_not_leave_a_blank_row() {
        assert_eq!(wrapped("    abcdefghijkl", 10).0, vec![10]);
    }

    #[test]
    fn continuation_rows_keep_the_indent_unless_too_deep() {
        let (breaks, indent) = wrapped("    aaaa bbbb cccc dddd", 14);
        assert_eq!(indent, 4);
        // Rows: "    aaaa bbbb " (14), then indented "cccc dddd" (4 + 9).
        assert_eq!(breaks, vec![14]);
        let (_, indent) = wrapped(&format!("{}x yyyyyyyyyy", " ".repeat(12)), 20);
        assert_eq!(indent, 0);
    }

    #[test]
    fn wide_chars_and_clusters_wrap_whole() {
        // Each CJK char is two columns: three fit in six.
        assert_eq!(wrapped("一二三四五", 6).0, vec![3]);
        // A family emoji (5 chars, one cluster) is never split.
        let family = "👨\u{200d}👩\u{200d}👧";
        let text = format!("ab{family}cd");
        let (breaks, _) = wrapped(&text, 3);
        assert!(breaks.iter().all(|&b| b <= 2 || b >= 7), "{breaks:?}");
    }

    #[test]
    fn identity_until_wrapping_or_folding() {
        let rope = Rope::from_str("a\nb\nc");
        let map = DisplayMap::default();
        assert_eq!(map.row_count(&rope), 3);
        assert_eq!(map.line_at_row(&rope, 1), (1, 0));
        assert_eq!(map.line_at_row(&rope, 99), (2, 0));
        assert!(map.rows.is_none());
    }

    #[test]
    fn wrapped_rows_map_both_ways() {
        let text = "one two three four five six\nx\n\nseven eight nine ten eleven";
        let rope = Rope::from_str(text);
        let mut map = DisplayMap::default();
        map.set_wrap(&rope, Some(10));
        check(&map, &rope);
        assert!(map.row_count(&rope) > rope.len_lines());
        // A cursor at a row start is drawn on that row.
        let lr = map.line_rows(&rope, 0);
        assert_eq!(map.row_of(&rope, lr.starts[1]), 1);
        map.set_wrap(&rope, None);
        assert!(map.rows.is_none());
    }

    #[test]
    fn folds_hide_lines_and_unfold() {
        let rope = Rope::from_str("fn a() {\n  x\n  y\n}\nfn b() {\n  z\n}\n");
        let mut map = DisplayMap::default();
        assert!(map.fold(&rope, Fold { start: 0, end: 2 }));
        assert!(
            !map.fold(&rope, Fold { start: 0, end: 2 }),
            "already folded"
        );
        assert!(!map.fold(&rope, Fold { start: 3, end: 3 }), "empty region");
        assert!(map.is_hidden(1) && map.is_hidden(2) && !map.is_hidden(3));
        assert_eq!(map.row_count(&rope), rope.len_lines() - 2);
        assert_eq!(map.line_at_row(&rope, 1), (3, 0));
        assert_eq!(map.next_visible(1), 3);
        assert_eq!(map.prev_visible(2), 0);
        check(&map, &rope);
        assert_eq!(map.unfold_where(&rope, |f| f.start == 0), 1);
        assert!(map.rows.is_none(), "back to the identity");
    }

    #[test]
    fn nested_folds_merge() {
        let rope = Rope::from_str("a\n b\n  c\n  d\n e\nf");
        let mut map = DisplayMap::default();
        map.fold(&rope, Fold { start: 1, end: 3 });
        map.fold(&rope, Fold { start: 0, end: 4 });
        assert_eq!(map.hidden, vec![1..5]);
        check(&map, &rope);
        // Unfolding the outer one keeps the inner one.
        map.unfold_where(&rope, |f| f.start == 0);
        assert_eq!(map.hidden, vec![2..4]);
        check(&map, &rope);
    }

    #[test]
    fn edits_move_folds_and_recount_only_touched_lines() {
        let mut rope = Rope::from_str("top\nfn a() {\n  x\n  y\n}\nlong line here that wraps\n");
        let mut map = DisplayMap::default();
        map.set_wrap(&rope, Some(10));
        map.fold(&rope, Fold { start: 1, end: 3 });
        // Two new lines above the fold, as one command makes them (last edit first).
        let edits = [Edit::new(3..3, "\nnew\nmore"), Edit::new(0..0, "")];
        let mut new = rope.clone();
        new.insert(3, "\nnew\nmore");
        map.apply(&edits, &new);
        rope = new;
        assert_eq!(map.folds(), &[Fold { start: 3, end: 5 }]);
        check(&map, &rope);
        // Typing on the folded header keeps the fold.
        let at = rope.line_to_char(3) + 2;
        let mut new = rope.clone();
        new.insert(at, "zz");
        map.apply(&[Edit::new(at..at, "zz")], &new);
        rope = new;
        assert_eq!(map.folds(), &[Fold { start: 3, end: 5 }]);
        check(&map, &rope);
        // Deleting into the hidden lines unfolds.
        let from = rope.line_to_char(4) - 1;
        let mut new = rope.clone();
        new.remove(from..from + 3);
        map.apply(&[Edit::new(from..from + 3, "")], &new);
        rope = new;
        assert!(map.folds().is_empty());
        check(&map, &rope);
    }

    #[test]
    fn edits_in_any_order_are_followed() {
        let rope = Rope::from_str("aaaa bbbb cccc dddd\nshort\nanother long line of text\n");
        let mut map = DisplayMap::default();
        map.set_wrap(&rope, Some(10));
        // Ascending edits: the second is in the text after the first.
        let edits = [Edit::new(0..0, "x\n"), Edit::new(10..12, "")];
        let mut new = rope.clone();
        new.insert(0, "x\n");
        new.remove(10..12);
        map.apply(&edits, &new);
        check(&map, &new);
    }

    #[test]
    fn edits_that_do_not_match_reset_instead_of_lying() {
        let rope = Rope::from_str("a\n b\n c\nd");
        let mut map = DisplayMap::default();
        map.fold(&rope, Fold { start: 0, end: 2 });
        let other = Rope::from_str("completely\ndifferent\ntext\nhere\nnow");
        map.apply(&[Edit::new(0..1, "z")], &other);
        assert!(map.folds().is_empty());
        assert!(map.rows.is_none());
    }

    #[test]
    fn many_lines_across_blocks() {
        let text: String = (0..3000)
            .map(|i| {
                if i % 7 == 0 {
                    "a fairly long line that will wrap at twenty columns\n".to_string()
                } else {
                    format!("{i}\n")
                }
            })
            .collect();
        let mut rope = Rope::from_str(&text);
        let mut map = DisplayMap::default();
        map.set_wrap(&rope, Some(20));
        map.fold(
            &rope,
            Fold {
                start: 100,
                end: 900,
            },
        );
        check(&map, &rope);
        // Delete a big range below the fold and add lines above it.
        let from = rope.line_to_char(1000);
        let to = rope.line_to_char(2500);
        let edits = [Edit::new(from..to, "one\ntwo\n"), Edit::new(5..5, "\n\n\n")];
        let mut new = rope.clone();
        new.remove(from..to);
        new.insert(from, "one\ntwo\n");
        new.insert(5, "\n\n\n");
        map.apply(&edits, &new);
        rope = new;
        assert_eq!(
            map.folds(),
            &[Fold {
                start: 103,
                end: 903
            }]
        );
        check(&map, &rope);
    }

    /// Random edit batches, in both orders, with wrapping and folds: after every batch
    /// the index must match counting from scratch, and folds must stay valid.
    #[test]
    fn random_edits_keep_the_index_exact() {
        let mut seed = 0x2545_f491_4f6c_dd1d_u64;
        let mut next = move |n: usize| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % n.max(1) as u64) as usize
        };
        let pieces = [
            "",
            "x",
            "\n",
            "  indented\n",
            "word word word ",
            "\n\n",
            "é\u{301}",
        ];
        let start: String = (0..60)
            .map(|i| format!("{}line {i} with some words\n", " ".repeat(i % 3 * 2)))
            .collect();
        let mut rope = Rope::from_str(&start);
        let mut map = DisplayMap::default();
        map.set_wrap(&rope, Some(12));
        for round in 0..400 {
            if round % 25 == 0 {
                map.fold_many(&rope, indent_regions(&rope, 0..rope.len_lines(), 20, 4));
            }
            if round % 60 == 30 {
                map.set_wrap(
                    &rope,
                    if map.wrap_cols().is_some() {
                        None
                    } else {
                        Some(12)
                    },
                );
            }
            // A batch of up to 4 edits, descending (as commands make them) or not.
            let mut new = rope.clone();
            let mut edits = Vec::new();
            let descending = next(2) == 0;
            let mut limit = new.len_chars();
            for _ in 0..1 + next(4) {
                let len = new.len_chars();
                let (a, b) = if descending {
                    let a = next(limit + 1);
                    (a, (a + next(6)).min(limit))
                } else {
                    let a = next(len + 1);
                    (a, (a + next(6)).min(len))
                };
                let text = pieces[next(pieces.len())];
                // Keep clusters whole so char ranges stay meaningful.
                new.remove(a..b);
                new.insert(a, text);
                edits.push(Edit::new(a..b, text));
                limit = a;
            }
            map.apply(&edits, &new);
            rope = new;
            check(&map, &rope);
            for f in map.folds() {
                assert!(f.start < f.end && f.end < rope.len_lines(), "{f:?}");
            }
        }
    }

    #[test]
    fn long_lines_wrap_at_fixed_widths() {
        let text = "x".repeat(LONG_LINE_CHARS + 5);
        let rope = Rope::from_str(&text);
        let mut map = DisplayMap::default();
        map.set_wrap(&rope, Some(100));
        let rows = map.line_rows(&rope, 0);
        assert_eq!(rows.count(), (LONG_LINE_CHARS + 5).div_ceil(100));
        assert_eq!(rows.row(1), 100..200);
        check(&map, &rope);
    }

    #[test]
    fn tabs_expand_to_tab_stops() {
        let rope = Rope::from_str("\tx\nab\tx");
        for tab in [2, 4, 8] {
            assert_eq!(visual_col_in(rope.line(0), 1, tab), tab);
            assert_eq!(visual_col_in(rope.line(1), 3, tab), tab.max(4));
            assert_eq!(col_for_visual_in(rope.line(0), tab, tab), 1);
        }
        // A wider tab makes a wrapped line take more rows.
        let rope = Rope::from_str(&"\ta".repeat(5));
        let mut map = DisplayMap::default();
        map.set_wrap(&rope, Some(20));
        let before = map.row_count(&rope);
        map.set_tab_width(&rope, 8);
        assert!(map.row_count(&rope) > before);
        check(&map, &rope);
    }

    #[test]
    fn indentation_regions() {
        let rope = Rope::from_str("fn a() {\n    x\n\n    if y {\n        z\n    }\n}\nend\n");
        let regions = indent_regions(&rope, 0..rope.len_lines(), 100, 4);
        assert_eq!(
            regions,
            vec![Fold { start: 0, end: 5 }, Fold { start: 3, end: 4 }]
        );
        assert_eq!(region_at(&rope, 0, 100, 4), Some(Fold { start: 0, end: 5 }));
        assert_eq!(region_at(&rope, 4, 100, 4), Some(Fold { start: 3, end: 4 }));
        assert_eq!(region_at(&rope, 1, 100, 4), Some(Fold { start: 0, end: 5 }));
        assert_eq!(region_at(&rope, 7, 100, 4), None);
        assert_eq!(indent_regions(&rope, 0..rope.len_lines(), 1, 4).len(), 1);
        // Only the regions inside a range of lines.
        assert_eq!(
            indent_regions(&rope, 3..6, 100, 4),
            vec![Fold { start: 3, end: 4 }]
        );
        assert_eq!(
            enclosing_region(&rope, 3, 100, 4),
            Some(Fold { start: 0, end: 5 })
        );
    }

    #[test]
    fn a_diff_layout_is_set_at_once() {
        let text: String = (0..40).map(|i| format!("line {i}\n")).collect();
        let rope = Rope::from_str(&text);
        let mut map = DisplayMap::default();
        map.set_folding(&rope, false);
        let fold = Fold { start: 5, end: 20 };
        assert!(!map.fold(&rope, fold));
        assert!(map.set_layout(&rope, None, vec![(3, 2)], vec![fold]));
        assert_eq!(map.row_count(&rope), 41 + 2 - 15);
        assert!(!map.set_layout(&rope, None, vec![(3, 2)], vec![fold]));
        // Setting the marks again keeps the folds.
        map.set_folding(&rope, false);
        assert_eq!(map.folds(), &[fold]);
        // Only the filler changes, then the width and the folds.
        assert!(map.set_layout(&rope, None, vec![(3, 5)], vec![fold]));
        assert_eq!(map.row_count(&rope), 41 + 5 - 15);
        assert!(map.set_layout(&rope, Some(10), vec![(3, 5)], Vec::new()));
        assert_eq!(map.row_count(&rope), 41 + 5);
        // Folds past the end are left out.
        let bad = Fold { start: 30, end: 41 };
        map.set_layout(&rope, None, Vec::new(), vec![bad]);
        assert_eq!(map.row_count(&rope), 41);
    }

    #[test]
    fn rows_counted_apart_match_the_map() {
        let rope = Rope::from_str("a long line that wraps\n\tand a tab here\nshort\n");
        for wrap in [None, Some(10), Some(14)] {
            let mut map = DisplayMap::default();
            map.set_wrap(&rope, wrap);
            assert_eq!(wrapped_rows(&rope, 0..4, wrap, 4), map.row_count(&rope));
            assert_eq!(
                wrapped_rows(&rope, 1..2, wrap, 4),
                map.line_rows(&rope, 1).count()
            );
        }
        assert_eq!(wrapped_rows(&rope, 2..2, Some(10), 4), 0);
    }

    #[test]
    fn filler_rows_sit_between_lines_and_follow_edits() {
        let rope = Rope::from_str("a\nb\nc\nd\n");
        let mut map = DisplayMap::default();
        // Two rows above "b", one after the last line.
        assert!(map.set_spacers(&rope, vec![(1, 2), (rope.len_lines(), 1)]));
        assert!(!map.set_spacers(&rope, vec![(1, 2), (rope.len_lines(), 1)]));
        check(&map, &rope);
        assert_eq!(map.first_row(1), 3);
        assert_eq!(map.row_count(&rope), rope.len_lines() + 3);
        assert!(map.is_spacer_row(&rope, 1) && map.is_spacer_row(&rope, 2));
        assert!(map.is_spacer_row(&rope, map.row_count(&rope) - 1));
        // Moving through filler rows lands on text, in the direction of travel.
        assert_eq!(map.text_row(&rope, 1, true), 3);
        assert_eq!(map.text_row(&rope, 2, false), 0);
        let last = map.row_count(&rope) - 1;
        assert_eq!(map.text_row(&rope, last, true), map.first_row(4));
        // A line typed above "b" moves its filler down with it.
        let mut new = rope.clone();
        new.insert(0, "x\n");
        map.apply(&[Edit::new(0..0, "x\n")], &new);
        check(&map, &new);
        assert_eq!(map.spacer_rows(2), 2);
        assert_eq!(map.spacer_rows(1), 0);
        assert_eq!(map.trailing_spacer(), 1);
        // Deleting the lines around "b" keeps the filler inside what is left.
        let mut after = new.clone();
        after.remove(2..6); // "a\nb\n"
        map.apply(&[Edit::new(2..6, "")], &after);
        check(&map, &after);
        assert_eq!(map.spacer_rows(1), 2);
        // Clearing them goes back to the identity map.
        assert!(map.set_spacers(&after, Vec::new()));
        assert!(map.rows.is_none());
        // With wrapping on, filler rows add to the wrapped rows.
        let rope = Rope::from_str("one two three four five\nsix\n");
        map.set_wrap(&rope, Some(10));
        map.set_spacers(&rope, vec![(1, 3)]);
        check(&map, &rope);
    }
}
