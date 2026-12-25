//! The text of the Debug Console and of the Output channels: the program's output, the debugger's messages, and
//! expressions typed there with their results.
//!
//! Output arrives in arbitrary pieces, so a line is only complete at its line break;
//! the unfinished last piece is shown as it is until the rest arrives. Terminal escape
//! sequences (colors) are removed, lines are cut to a maximum length and only the
//! newest lines are kept.

use std::collections::VecDeque;

use gpui::SharedString;

/// Lines kept.
pub const MAX_LINES: usize = 5000;
/// Longest line kept (longer ones are cut).
pub const MAX_LINE_CHARS: usize = 4000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The program's standard output.
    Output,
    /// Its error output, and failures.
    Error,
    Warning,
    /// What the debugger says (session started, program exited).
    Info,
    /// An expression typed into the console.
    Input,
    /// Its value.
    Result,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    pub text: SharedString,
    pub kind: Kind,
}

#[derive(Default)]
pub struct Console {
    lines: VecDeque<Line>,
    /// The last line, while its line break has not arrived.
    partial: Option<(String, Kind)>,
    /// How many whole lines were taken away from the front, ever.
    removed: u64,
    /// Bumped on every change, so views redraw only when needed.
    pub generation: u64,
}

/// How far a view has shown a [`Console`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shown {
    generation: u64,
    removed: u64,
    /// Whole lines ever added, and rows shown (an unfinished line has one too).
    finished: u64,
    rows: usize,
}

/// What a view must change in its rows: first `gone` rows go from the front, then the
/// rows of `old` (counted after that) are replaced by `new` ones.
#[derive(Clone, Debug, PartialEq)]
pub struct Change {
    pub gone: usize,
    pub old: std::ops::Range<usize>,
    pub new: usize,
}

impl Console {
    /// What changed since `shown`, which is brought up to date; `None` if nothing did.
    pub fn changes(&self, shown: &mut Shown) -> Option<Change> {
        if shown.generation == self.generation {
            return None;
        }
        let gone = (self.removed - shown.removed).min(shown.rows as u64) as usize;
        let rows = shown.rows - gone;
        // Whole lines never change; an unfinished one may have.
        let same = (shown.finished.saturating_sub(self.removed) as usize).min(rows);
        let change = Change {
            gone,
            old: same..rows,
            new: self.len() - same,
        };
        *shown = Shown {
            generation: self.generation,
            removed: self.removed,
            finished: self.removed + self.lines.len() as u64,
            rows: self.len(),
        };
        Some(change)
    }

    /// Every line, the unfinished one last.
    pub fn len(&self) -> usize {
        self.lines.len() + usize::from(self.partial.is_some())
    }

    /// Line `i` (the unfinished one is the last).
    pub fn line(&self, i: usize) -> Option<Line> {
        if let Some(line) = self.lines.get(i) {
            return Some(line.clone());
        }
        let (text, kind) = self.partial.as_ref().filter(|_| i == self.lines.len())?;
        Some(Line {
            text: text.clone().into(),
            kind: *kind,
        })
    }

    /// Everything, as text.
    pub fn text(&self) -> String {
        let mut out = String::new();
        for line in &self.lines {
            out.push_str(&line.text);
            out.push('\n');
        }
        if let Some((partial, _)) = &self.partial {
            out.push_str(partial);
        }
        out
    }

    pub fn clear(&mut self) {
        self.removed += self.lines.len() as u64;
        self.lines.clear();
        self.partial = None;
        self.generation += 1;
    }

    /// Adds program output (or any text) that may hold several lines or part of one.
    pub fn push(&mut self, text: &str, kind: Kind) {
        let text = strip_escapes(text);
        let mut pieces = text.split('\n').peekable();
        while let Some(piece) = pieces.next() {
            let piece = piece.strip_suffix('\r').unwrap_or(piece);
            let last = pieces.peek().is_none();
            let mut current = match self.partial.take() {
                Some((mut start, k)) if k == kind => {
                    start.push_str(piece);
                    start
                }
                Some((start, k)) => {
                    // Another stream interrupts an unfinished line: it ends there.
                    self.finish(start, k);
                    piece.to_string()
                }
                None => piece.to_string(),
            };
            cut(&mut current);
            if last {
                if !current.is_empty() {
                    self.partial = Some((current, kind));
                }
            } else {
                self.finish(current, kind);
            }
        }
        self.generation += 1;
    }

    /// Adds one whole line (a message, an expression or its value).
    pub fn push_line(&mut self, text: &str, kind: Kind) {
        if let Some((start, k)) = self.partial.take() {
            self.finish(start, k);
        }
        for line in strip_escapes(text).lines() {
            let mut line = line.to_string();
            cut(&mut line);
            self.finish(line, kind);
        }
        self.generation += 1;
    }

    fn finish(&mut self, text: String, kind: Kind) {
        if self.lines.len() == MAX_LINES {
            self.lines.pop_front();
            self.removed += 1;
        }
        self.lines.push_back(Line {
            text: text.into(),
            kind,
        });
    }
}

fn cut(text: &mut String) {
    if let Some((at, _)) = text.char_indices().nth(MAX_LINE_CHARS) {
        text.truncate(at);
        text.push('…');
    }
}

/// Removes terminal escape sequences (colors, cursor moves) and other control
/// characters except tabs and line breaks.
pub fn strip_escapes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek() {
                // CSI: ESC [ parameters... final byte in @..~
                Some('[') => {
                    chars.next();
                    for c in chars.by_ref() {
                        if ('@'..='~').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC: ESC ] ... BEL or ESC \
                Some(']') => {
                    chars.next();
                    while let Some(c) = chars.next() {
                        if c == '\x07' || (c == '\x1b' && chars.peek() == Some(&'\\')) {
                            if c == '\x1b' {
                                chars.next();
                            }
                            break;
                        }
                    }
                }
                _ => {
                    chars.next();
                }
            },
            '\t' | '\n' | '\r' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(console: &Console) -> Vec<String> {
        (0..console.len())
            .map(|i| console.line(i).unwrap().text.to_string())
            .collect()
    }

    #[test]
    fn pieces_join_into_lines() {
        let mut c = Console::default();
        c.push("hel", Kind::Output);
        assert_eq!(texts(&c), ["hel"]);
        c.push("lo\r\nwor", Kind::Output);
        c.push("ld\n\nnext", Kind::Output);
        assert_eq!(texts(&c), ["hello", "world", "", "next"]);
        // Another stream ends the unfinished line.
        c.push("oops\n", Kind::Error);
        assert_eq!(texts(&c), ["hello", "world", "", "next", "oops"]);
        assert_eq!(c.line(4).unwrap().kind, Kind::Error);
        c.push_line("> 1 + 1\n", Kind::Input);
        assert_eq!(c.len(), 6);
        c.clear();
        assert_eq!(c.len(), 0);
    }

    #[test]
    fn the_console_is_bounded() {
        let mut c = Console::default();
        for i in 0..MAX_LINES + 10 {
            c.push(&format!("{i}\n"), Kind::Output);
        }
        assert_eq!(c.len(), MAX_LINES);
        assert_eq!(c.line(0).unwrap().text.as_ref(), "10");
        c.push(&"x".repeat(MAX_LINE_CHARS * 3), Kind::Output);
        assert_eq!(
            c.line(c.len() - 1).unwrap().text.chars().count(),
            MAX_LINE_CHARS + 1
        );
    }

    #[test]
    fn views_learn_only_what_changed() {
        let mut c = Console::default();
        let mut shown = Shown::default();
        // What a view shows if it applies the changes.
        let mut rows: Vec<String> = Vec::new();
        let mut follow = |c: &Console| {
            let change = c.changes(&mut shown)?;
            rows.drain(..change.gone);
            let new = texts(c).split_off(change.old.start);
            assert_eq!(new.len(), change.new);
            rows.splice(change.old.clone(), new);
            assert_eq!(rows, texts(c));
            Some(change)
        };
        assert_eq!(follow(&c), None);
        c.push("one\ntw", Kind::Output);
        follow(&c);
        c.push("o", Kind::Output);
        let change = follow(&c).unwrap();
        assert_eq!((change.gone, change.old, change.new), (0, 1..2, 1));
        c.push("\nthree\n", Kind::Output);
        follow(&c);
        assert_eq!(follow(&c), None);
        // Cleared and filled again in between.
        c.clear();
        c.push("four\n", Kind::Output);
        follow(&c);
        c.clear();
        follow(&c);
        for step in [10, MAX_LINES, 7, MAX_LINES * 2 + 3] {
            for i in 0..step {
                c.push(&format!("{i}\n"), Kind::Output);
            }
            c.push("part", Kind::Error);
            follow(&c);
        }
        c.push_line("end", Kind::Info);
        assert_eq!(follow(&c).unwrap().gone, 2);
    }

    #[test]
    fn escapes_are_removed() {
        assert_eq!(
            strip_escapes("\x1b[1;31mred\x1b[0m \x1b]0;title\x07ok\x1b]8;;x\x1b\\\x07\tz"),
            "red ok\tz"
        );
    }
}
