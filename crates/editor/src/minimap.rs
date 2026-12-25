//! The minimap: the text as small bars along the right edge, off unless
//! `editor.minimap.enabled` says so.
//!
//! - **Bounded:** what is drawn depends on the height of the view and [`COLUMNS`], never
//!   on the size of the file.
//! - **Little work:** rows are kept once worked out, so scrolling only adds the rows that
//!   come into view, and while one types they are worked out anew at most every
//!   [`REFRESH`].

use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::Hsla;
use text::Rope;

use crate::display_map::{DisplayMap, LineRows};

/// The columns of a row that are drawn.
pub(crate) const COLUMNS: usize = 120;
/// The height of a row and the width of a column, at 100% zoom.
const ROW_HEIGHT: f32 = 2.;
const COLUMN_WIDTH: f32 = 1.;
/// The most of a view that it takes; narrower than `LEAST`, it isn't shown.
const MOST: f32 = 0.15;
const LEAST: f32 = 40.;
/// How long a change to the text may go undrawn.
pub(crate) const REFRESH: Duration = Duration::from_millis(200);
/// Rows whose text spans more than this are drawn in one color.
pub(crate) const MAX_COLORED_BYTES: usize = 256 * 1024;

/// Where it goes in a view and how it scrolls, in pixels from the view's top.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Geometry {
    pub width: f32,
    pub row_height: f32,
    pub column_width: f32,
    /// The part that stands for what is in view.
    pub slider_top: f32,
    pub slider_height: f32,
    /// How far down the slider goes at the end of the text.
    pub extent: f32,
    /// The row at its top; the fraction is what is scrolled out.
    pub first_row: f32,
}

impl Geometry {
    /// `None` when the view is too narrow. `scroll` goes from 0 to the last row at the top.
    pub fn new(
        view: (f32, f32),
        line_height: f32,
        rows: usize,
        scroll: f32,
        zoom: f32,
    ) -> Option<Self> {
        let (view_width, height) = view;
        let width = (COLUMNS as f32 * COLUMN_WIDTH * zoom).min(view_width * MOST);
        if width < LEAST * zoom || height <= 0. || line_height <= 0. {
            return None;
        }
        let row_height = (ROW_HEIGHT * zoom).max(1.);
        let top_row = (scroll / line_height).max(0.);
        let last = rows.saturating_sub(1) as f32;
        let slider_height = (height / line_height * row_height).min(height);
        let extent = (last * row_height + slider_height).min(height);
        let fraction = if last > 0. {
            (top_row / last).min(1.)
        } else {
            0.
        };
        let slider_top = fraction * (extent - slider_height);
        Some(Self {
            width,
            row_height,
            column_width: COLUMN_WIDTH * zoom,
            slider_top,
            slider_height,
            extent,
            first_row: (top_row - slider_top / row_height).max(0.),
        })
    }

    /// The rows in view, of `rows`.
    pub fn rows(&self, height: f32, rows: usize) -> Range<usize> {
        let first = (self.first_row as usize).min(rows);
        let last = (self.first_row + height / self.row_height).ceil() as usize;
        first..last.clamp(first, rows)
    }

    /// The row drawn `y` below the top.
    pub fn row_at(&self, y: f32) -> f32 {
        self.first_row + y.max(0.) / self.row_height
    }
}

/// Chars of one color beside each other.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Bar {
    pub start: u16,
    pub len: u16,
    pub color: Hsla,
}

/// The bars of a row, from its chars and their colors. Tabs go to the next stop.
pub(crate) fn bars(
    chars: impl Iterator<Item = (char, Hsla)>,
    indent: usize,
    tab: usize,
) -> Rc<[Bar]> {
    let mut found: Vec<Bar> = Vec::new();
    let mut column = indent;
    for (ch, color) in chars {
        if column >= COLUMNS {
            break;
        }
        let width = match ch {
            '\t' => tab.max(1) - column % tab.max(1),
            _ => 1,
        };
        if !ch.is_whitespace() {
            match found.last_mut() {
                Some(bar) if bar.color == color && usize::from(bar.start + bar.len) == column => {
                    bar.len += 1;
                }
                _ => found.push(Bar {
                    start: column as u16,
                    len: 1,
                    color,
                }),
            }
        }
        column += width;
    }
    found.into()
}

/// What the kept rows were worked out from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Source {
    pub version: u64,
    /// Whether the syntax tree was that of this text.
    pub parsed: bool,
    pub look: Look,
}

/// What else than the text decides how rows look: a change shows at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Look {
    pub theme: u64,
    /// Of folds, wrapping and tabs.
    pub layout: u64,
}

impl Look {
    pub fn new(theme: u64, display: &DisplayMap) -> Self {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::hash::DefaultHasher::new();
        for fold in display.folds() {
            (fold.start, fold.end).hash(&mut hasher);
        }
        display.spacers().hash(&mut hasher);
        (display.wrap_cols(), display.tab_width()).hash(&mut hasher);
        Self {
            theme,
            layout: hasher.finish(),
        }
    }
}

/// The rows worked out so far, one after the other.
#[derive(Default)]
pub(crate) struct Cache {
    source: Option<Source>,
    built: Option<Instant>,
    first: usize,
    rows: VecDeque<Rc<[Bar]>>,
}

impl Cache {
    /// Makes sure of the rows `wanted`, asking `build` for those that are missing. True if
    /// they are of an earlier text and to be asked for again after [`REFRESH`].
    pub fn prepare(
        &mut self,
        source: Source,
        wanted: Range<usize>,
        now: Instant,
        mut build: impl FnMut(Range<usize>) -> Vec<Rc<[Bar]>>,
    ) -> bool {
        if self.source != Some(source) {
            let same_look = self.source.is_some_and(|s| s.look == source.look);
            let recent = (self.built).is_some_and(|at| now.duration_since(at) < REFRESH);
            if same_look && recent {
                return true;
            }
            self.source = Some(source);
            self.built = Some(now);
            self.rows.clear();
        }
        let have = self.first..self.first + self.rows.len();
        if have.is_empty() || wanted.start > have.end || wanted.end < have.start {
            self.rows = build(wanted.clone()).into();
            self.first = wanted.start;
            return false;
        }
        if wanted.start < have.start {
            for row in build(wanted.start..have.start).into_iter().rev() {
                self.rows.push_front(row);
            }
            self.first = wanted.start;
        }
        if wanted.end > have.end {
            self.rows.extend(build(have.end..wanted.end));
        }
        // Only those in view are kept.
        self.rows.drain(..wanted.start - self.first);
        self.first = wanted.start;
        self.rows.truncate(wanted.len());
        false
    }

    pub fn row(&self, row: usize) -> &[Bar] {
        (row.checked_sub(self.first))
            .and_then(|i| self.rows.get(i))
            .map_or(&[], |bars| bars)
    }
}

/// The text of a row: a line's columns, and how far a wrapped row is moved in.
#[derive(Debug, PartialEq)]
pub(crate) struct RowText {
    pub line: usize,
    pub cols: Range<usize>,
    pub indent: usize,
}

/// The text of `rows`; `None` for filler rows. Columns past what is drawn are left out.
pub(crate) fn row_texts(
    rope: &Rope,
    display: &DisplayMap,
    rows: Range<usize>,
) -> Vec<Option<RowText>> {
    let mut wrapped: Option<(usize, LineRows)> = None;
    rows.map(|row| {
        if display.is_spacer_row(rope, row) {
            return None;
        }
        let (line, sub) = display.line_at_row(rope, row);
        let (cols, indent) = if display.wrap_cols().is_none() {
            (0..text::line_len(rope, line), 0)
        } else {
            // A long line has many rows and is read once.
            if wrapped.as_ref().is_none_or(|(l, _)| *l != line) {
                wrapped = Some((line, display.line_rows(rope, line)));
            }
            let (_, rows) = wrapped.as_ref()?;
            let indent = if sub > 0 { rows.indent } else { 0 };
            (rows.row(sub), indent)
        };
        Some(RowText {
            line,
            cols: cols.start..cols.end.min(cols.start + COLUMNS),
            indent,
        })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Hsla = Hsla {
        h: 0.,
        s: 1.,
        l: 0.5,
        a: 1.,
    };
    const BLUE: Hsla = Hsla {
        h: 0.6,
        s: 1.,
        l: 0.5,
        a: 1.,
    };

    fn at(rows: usize, scroll: f32) -> Geometry {
        Geometry::new((1000., 800.), 20., rows, scroll, 1.).unwrap()
    }

    #[test]
    fn a_short_file_stays_and_the_slider_moves() {
        let top = at(100, 0.);
        assert_eq!((top.first_row, top.slider_top), (0., 0.));
        // 40 lines in view, 2 pixels each.
        assert_eq!(top.slider_height, 80.);
        assert_eq!(top.rows(800., 100), 0..100);
        let down = at(100, 50. * 20.);
        assert!(down.first_row < 0.01);
        assert!((down.slider_top - 100.).abs() < 0.01);
    }

    #[test]
    fn a_long_file_scrolls_so_that_the_slider_stays_in_view() {
        let rows = 100_000;
        for top_row in [0., 10., 50_000., 99_999.] {
            let map = at(rows, top_row * 20.);
            assert!(map.slider_top >= 0. && map.slider_top + map.slider_height <= 800.01);
            // The slider's top is at the first line in view.
            assert!(
                (map.row_at(map.slider_top) - top_row).abs() < 0.1,
                "{map:?}"
            );
            assert!(map.rows(800., rows).len() <= 401);
        }
        assert!((at(rows, 99_999. * 20.).slider_top - 720.).abs() < 0.01);
    }

    #[test]
    fn it_leaves_narrow_and_empty_views_alone() {
        assert_eq!(Geometry::new((200., 800.), 20., 10, 0., 1.), None);
        assert_eq!(Geometry::new((1000., 0.), 20., 10, 0., 1.), None);
        let narrow = Geometry::new((400., 800.), 20., 10, 0., 1.).unwrap();
        assert!((narrow.width - 60.).abs() < 0.01);
        for rows in [0, 1] {
            let map = at(rows, 0.);
            assert_eq!((map.slider_top, map.first_row), (0., 0.));
        }
    }

    #[test]
    fn chars_of_one_color_make_one_bar() {
        let row = "\tif ab".chars().zip([RED, RED, RED, RED, BLUE, BLUE]);
        let bar = |start, len, color| Bar { start, len, color };
        assert_eq!(*bars(row, 0, 4), [bar(4, 2, RED), bar(7, 2, BLUE)]);
        let long = std::iter::repeat_n(('x', RED), 5000);
        assert_eq!(*bars(long, 10, 4), [bar(10, 110, RED)]);
    }

    #[test]
    fn scrolling_only_adds_the_rows_that_come_into_view() {
        let source = Source {
            version: 1,
            parsed: true,
            look: Look {
                theme: 1,
                layout: 1,
            },
        };
        let mut cache = Cache::default();
        let now = Instant::now();
        let mut asked = Vec::new();
        let mut get = |cache: &mut Cache, source, wanted: Range<usize>, now| {
            asked.clear();
            let late = cache.prepare(source, wanted, now, |rows| {
                asked.push((rows.start, rows.end));
                rows.map(|r| bars([('x', RED)].into_iter(), r % 100, 4))
                    .collect()
            });
            (late, asked.clone())
        };
        assert_eq!(
            get(&mut cache, source, 10..20, now),
            (false, vec![(10, 20)])
        );
        assert_eq!(get(&mut cache, source, 10..20, now), (false, vec![]));
        assert_eq!(
            get(&mut cache, source, 12..22, now),
            (false, vec![(20, 22)])
        );
        assert_eq!(get(&mut cache, source, 9..19, now), (false, vec![(9, 12)]));
        for row in 9..19 {
            assert_eq!(usize::from(cache.row(row)[0].start), row);
        }
        assert!(cache.row(8).is_empty() && cache.row(19).is_empty());
        assert_eq!(
            get(&mut cache, source, 50..60, now),
            (false, vec![(50, 60)])
        );
        // Typing: the old rows for a moment, then new ones. Another theme: at once.
        let typed = Source {
            version: 2,
            ..source
        };
        assert_eq!(get(&mut cache, typed, 50..60, now), (true, vec![]));
        let later = now + REFRESH;
        assert_eq!(
            get(&mut cache, typed, 50..60, later),
            (false, vec![(50, 60)])
        );
        let look = Look {
            theme: 2,
            layout: 1,
        };
        let themed = Source { look, ..typed };
        assert_eq!(
            get(&mut cache, themed, 50..60, later),
            (false, vec![(50, 60)])
        );
    }

    #[test]
    fn rows_follow_folds_and_wrapping() {
        let rope = Rope::from_str(&format!("a\n  b\n  c\nd{}\n", "x".repeat(300)));
        let mut display = DisplayMap::default();
        let texts = row_texts(&rope, &display, 0..4);
        assert_eq!(texts[3].as_ref().unwrap().cols, 0..COLUMNS);
        display.fold(&rope, crate::display_map::Fold { start: 0, end: 2 });
        let lines = |display: &DisplayMap, rows| -> Vec<(usize, Range<usize>)> {
            let texts = row_texts(&rope, display, rows);
            texts
                .into_iter()
                .flatten()
                .map(|t| (t.line, t.cols))
                .collect()
        };
        assert_eq!(lines(&display, 0..2), [(0, 0..1), (3, 0..COLUMNS)]);
        display.set_wrap(&rope, Some(100));
        assert_eq!(lines(&display, 1..3), [(3, 0..100), (3, 100..200)]);
    }
}
