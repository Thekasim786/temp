//! Sticky scroll: the first lines of the class, function and so on that are scrolled
//! into stay at the top.
//!
//! The syntax tree says what is around a line, and indentation which of it matters: a
//! header is indented less than what it holds. Without a tree, indentation alone does.

use std::collections::HashMap;
use std::rc::Rc;

use syntax::Syntax;
use text::{Rope, line_len};

use crate::display_map::{DisplayMap, indent_of};

/// How far up a header is looked for without a syntax tree.
const MAX_LINES_UP: usize = 2000;
/// How far down a blank line looks for the text it belongs to.
const MAX_BLANK_LINES: usize = 50;
/// Lines before a declaration that belong to it, such as `@Override`.
const MAX_ANNOTATIONS: usize = 10;
/// Lines whose headers are remembered.
const MAX_CACHED: usize = 512;

/// The first line of something that holds other lines.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Header {
    pub line: usize,
    /// Its last line, if known.
    pub last: Option<usize>,
}

/// A header at the top of the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Stuck {
    pub line: usize,
    /// From the view's top. Less than its place when what it holds ends there: then it
    /// is pushed out.
    pub y: f32,
}

/// The headers around lines looked at lately, for one state of the text and its tree.
#[derive(Default)]
pub(crate) struct Cache {
    state: Option<(u64, bool, usize)>,
    found: HashMap<usize, Rc<[Header]>>,
}

impl Cache {
    pub fn headers(
        &mut self,
        version: u64,
        rope: &Rope,
        syntax: Option<&Syntax>,
        line: usize,
        tab: usize,
    ) -> Rc<[Header]> {
        let state = (version, syntax.is_some_and(Syntax::is_current), tab);
        if self.state != Some(state) || self.found.len() >= MAX_CACHED {
            self.found.clear();
            self.state = Some(state);
        }
        (self.found.entry(line))
            .or_insert_with(|| headers(rope, syntax, line, tab).into())
            .clone()
    }
}

/// What `line` is inside of, from the outside in.
fn headers(rope: &Rope, syntax: Option<&Syntax>, line: usize, tab: usize) -> Vec<Header> {
    let lines = rope.len_lines();
    let text = (line..lines.min(line + MAX_BLANK_LINES))
        .find_map(|l| indent_of(rope.line(l), tab).map(|indent| (l, indent)));
    let Some((target, mut indent)) = text else {
        return Vec::new();
    };
    let mut found = Vec::new();
    let mut consider = |start: usize, last: Option<usize>| {
        if start >= line || indent == 0 {
            return;
        }
        let line = named_line(rope, start, line);
        match indent_of(rope.line(line), tab) {
            Some(own) if own < indent && says_something(rope, line) => {
                indent = own;
                found.push(Header { line, last });
            }
            _ => {}
        }
    };
    match syntax {
        Some(syntax) => {
            let slice = rope.line(target);
            let blank = slice.chars().take_while(|c| c.is_whitespace()).count();
            let byte = rope.char_to_byte(rope.line_to_char(target) + blank);
            for (start, last) in syntax.scopes_at(byte).into_iter().rev() {
                consider(start, Some(last));
            }
        }
        None => {
            for start in (target.saturating_sub(MAX_LINES_UP)..target).rev() {
                consider(start, None);
            }
        }
    }
    found.reverse();
    found
}

/// Past the annotations a declaration starts with.
fn named_line(rope: &Rope, start: usize, before: usize) -> usize {
    let annotation = |l: usize| {
        let mut chars = rope.line(l).chars();
        chars.find(|c| !c.is_whitespace()) == Some('@')
    };
    let end = before.min(start + MAX_ANNOTATIONS);
    match (start..end).find(|&l| !annotation(l)) {
        Some(line) if annotation(start) => line,
        _ => start,
    }
}

/// Not just an opening bracket on a line of its own.
fn says_something(rope: &Rope, line: usize) -> bool {
    rope.line(line).chars().any(char::is_alphanumeric)
}

/// Which headers stick when the view is scrolled down by `scroll` pixels, with rows
/// `height` high. `headers` gives those around a line.
pub(crate) fn stack(
    rope: &Rope,
    display: &DisplayMap,
    mut headers: impl FnMut(usize) -> Rc<[Header]>,
    scroll: f32,
    height: f32,
    most: usize,
) -> Vec<Stuck> {
    let rows = display.row_count(rope);
    let row_of = |line: usize| display.row_of(rope, rope.line_to_char(line));
    // The first row that is whole, and the one that may be scrolled out in part.
    let whole = (scroll / height).ceil() as usize;
    let partly = (scroll / height).floor() as usize;
    let mut stack: Vec<Stuck> = Vec::new();
    while stack.len() < most {
        let place = stack.len();
        let y = place as f32 * height;
        let mut header_at = |row: usize| {
            if row >= rows {
                return None;
            }
            let around = headers(display.line_at_row(rope, row).0);
            let header = *around.get(place)?;
            let same = |(stuck, header): (&Stuck, &Header)| stuck.line == header.line;
            // Not one still in the view by itself, or under the headers of something else.
            let natural = row_of(header.line) as f32 * height - scroll;
            (natural < y && stack.iter().zip(around.iter()).all(same)).then_some(header)
        };
        // When the whole row is past what the header holds, the header is on its way out.
        let Some(header) = header_at(whole + place).or_else(|| header_at(partly + place)) else {
            break;
        };
        let end = header.last.map_or(f32::INFINITY, |last| {
            let last = last.min(rope.len_lines() - 1);
            let end = rope.line_to_char(last) + line_len(rope, last);
            (display.row_of(rope, end) + 1) as f32 * height - scroll
        });
        stack.push(Stuck {
            line: header.line,
            y: y.min(end - height),
        });
        if end - height < y {
            break;
        }
    }
    stack
}

#[cfg(test)]
mod tests {
    use super::*;

    const PYTHON: &str = "\
class Shop:
    @cached
    def total(self):
        for a in b:
            one
            two

            three
        return x

    def next(self):
        pass
        pass
        pass

def main():
    pass
";

    fn syntax(name: &str, rope: &Rope) -> Syntax {
        let language = syntax::language_by_name(name).unwrap();
        let config = language.load().unwrap();
        let mut syntax = Syntax::new(config, rope).unwrap();
        syntax.reparse(rope);
        syntax
    }

    fn lines(text: &str, language: Option<&str>, line: usize) -> Vec<usize> {
        let rope = Rope::from_str(text);
        let syntax = language.map(|name| syntax(name, &rope));
        let found = headers(&rope, syntax.as_ref(), line, 4);
        found.iter().map(|h| h.line).collect()
    }

    #[test]
    fn what_a_line_is_inside_of() {
        for language in [Some("Python"), None] {
            assert_eq!(lines(PYTHON, language, 5), [0, 2, 3], "{language:?}");
            assert_eq!(lines(PYTHON, language, 6), [0, 2, 3], "{language:?}");
            assert_eq!(lines(PYTHON, language, 8), [0, 2], "{language:?}");
            assert_eq!(lines(PYTHON, language, 10), [0], "{language:?}");
            assert_eq!(lines(PYTHON, language, 0), [0; 0], "{language:?}");
            assert_eq!(lines(PYTHON, language, 15), [0; 0], "{language:?}");
        }
    }

    #[test]
    fn an_opening_bracket_alone_is_no_header() {
        let text = "int main()\n{\n    if (x)\n    {\n        return 1;\n    }\n}\n";
        assert_eq!(lines(text, Some("C"), 4), [0, 2]);
    }

    #[test]
    fn headers_stick_and_are_pushed_out() {
        let rope = Rope::from_str(PYTHON);
        let syntax = syntax("Python", &rope);
        let display = DisplayMap::default();
        let at = |scroll: f32, most: usize| {
            let around = |line| headers(&rope, Some(&syntax), line, 4).into();
            let stack = stack(&rope, &display, around, scroll, 10., most);
            (stack.iter().map(|s| (s.line, s.y))).collect::<Vec<_>>()
        };
        assert_eq!(at(0., 5), []);
        assert_eq!(at(5., 5), [(0, 0.)]);
        // `total` is under the class's header, the loop under both.
        assert_eq!(at(30., 5), [(0, 0.), (2, 10.), (3, 20.)]);
        assert_eq!(at(30., 2), [(0, 0.), (2, 10.)]);
        // `total` ends with line 8, whose lower edge comes up to 15 here.
        assert_eq!(at(75., 5), [(0, 0.), (2, 5.)]);
        // Past the end.
        assert_eq!(at(1000., 5), []);
    }
}
