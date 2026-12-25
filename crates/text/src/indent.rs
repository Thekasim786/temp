//! How a file is indented and tidied up: what Tab inserts, how wide a tab character is
//! shown, and what happens to white space and line endings on save.

use ropey::Rope;

use crate::ops::Edit;

/// The widest indentation or tab anyone may ask for.
pub const MAX_INDENT: usize = 16;

/// Lines looked at to find out how a file is indented.
const DETECT_LINES: usize = 10_000;

/// White space looked at in each of them.
const DETECT_COLUMNS: usize = 200;

/// What one level of indentation is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Indent {
    /// Tab characters, not spaces.
    pub tabs: bool,
    /// Columns in one level.
    size: usize,
    /// Columns a tab character takes on screen.
    tab_width: usize,
}

impl Default for Indent {
    fn default() -> Self {
        Self::spaces(4)
    }
}

impl Indent {
    /// Sizes out of range are brought into it.
    pub fn new(tabs: bool, size: usize, tab_width: usize) -> Self {
        Self {
            tabs,
            size: size.clamp(1, MAX_INDENT),
            tab_width: tab_width.clamp(1, MAX_INDENT),
        }
    }

    pub fn spaces(size: usize) -> Self {
        Self::new(false, size, size)
    }

    pub fn tabs(width: usize) -> Self {
        Self::new(true, width, width)
    }

    pub fn size(&self) -> usize {
        self.size
    }

    pub fn tab_width(&self) -> usize {
        self.tab_width
    }

    /// White space `columns` wide, from the start of a line.
    pub fn text(&self, columns: usize) -> String {
        if self.tabs {
            let spaces = columns % self.tab_width;
            "\t".repeat(columns / self.tab_width) + &" ".repeat(spaces)
        } else {
            " ".repeat(columns)
        }
    }

    /// One level, from the start of a line.
    pub fn unit(&self) -> String {
        self.text(self.size)
    }

    /// What the Tab key inserts at screen column `column`.
    pub fn at_column(&self, column: usize) -> String {
        // A level that is not a whole number of tabs can't be made of tabs alone.
        if self.tabs && self.size.is_multiple_of(self.tab_width) {
            return "\t".repeat(self.size / self.tab_width);
        }
        " ".repeat(self.size - column % self.size)
    }
}

/// How a file is indented already.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Detected {
    pub tabs: bool,
    /// Columns in one level, if the file is indented with spaces and shows it.
    pub size: Option<usize>,
}

/// Looks at how the text is indented. `None` if nothing in it is.
pub fn detect(rope: &Rope) -> Option<Detected> {
    let (mut tabs, mut spaces) = (0usize, 0usize);
    // How often a line is this much deeper than the one before.
    let mut steps = [0usize; 9];
    let mut previous = 0;
    for line in rope.lines().take(DETECT_LINES) {
        let mut depth = 0;
        let mut first = None;
        for c in line.chars().take(DETECT_COLUMNS) {
            match c {
                '\t' if depth == 0 => {
                    first = Some('\t');
                    break;
                }
                ' ' => depth += 1,
                c => {
                    first = Some(c);
                    break;
                }
            }
        }
        match first {
            // Blank, or too deep to tell.
            None | Some('\n' | '\r') => continue,
            Some('\t') => {
                tabs += 1;
                previous = 0;
                continue;
            }
            // The further lines of a block comment are one column off.
            Some('*') if depth % 2 == 1 => continue,
            Some(_) => {}
        }
        // One space is alignment, not indentation.
        spaces += usize::from(depth > 1);
        if depth > previous
            && let Some(count) = steps.get_mut(depth - previous)
        {
            *count += 1;
        }
        previous = depth;
    }
    if tabs == 0 && spaces == 0 {
        return None;
    }
    if tabs >= spaces {
        return Some(Detected {
            tabs: true,
            size: None,
        });
    }
    // The most common step; the smaller of two that are as common.
    let size = (2..steps.len())
        .rev()
        .filter(|&n| steps[n] > 0)
        .max_by_key(|&n| (steps[n], steps.len() - n));
    Some(Detected { tabs: false, size })
}

/// What a file is written like.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileStyle {
    pub indent: Indent,
    /// Editing the name of a tag also edits that of its pair.
    pub rename_tags: bool,
    /// On save, spaces and tabs at the ends of lines go.
    pub trim_trailing: bool,
    /// On save, a last line without a line break gets one.
    pub final_newline: bool,
    /// On save, all line endings become "\r\n" (`true`) or "\n" (`false`).
    pub crlf: Option<bool>,
    /// Brackets and quotes that close themselves.
    pub pairs: crate::pairs::PairSettings,
}

impl FileStyle {
    /// The changes to make to the text before it is saved, in order.
    pub fn tidy(&self, rope: &Rope) -> Vec<Edit> {
        let mut edits = Vec::new();
        if self.trim_trailing {
            let mut start = 0;
            for line in rope.lines() {
                let len = line.len_chars();
                let mut end = len;
                if end > 0 && line.char(end - 1) == '\n' {
                    end -= 1;
                }
                let blank = (line.chars_at(end).reversed())
                    .take_while(|c| matches!(c, ' ' | '\t'))
                    .count();
                if blank > 0 {
                    edits.push(Edit::new(start + end - blank..start + end, ""));
                }
                start += len;
            }
        }
        let len = rope.len_chars();
        if self.final_newline && len > 0 && rope.char(len - 1) != '\n' {
            match edits.last_mut() {
                // Nothing would be left of the last line: the one before ends the file.
                Some(last)
                    if last.range.end == len
                        && (last.range.start == 0 || rope.char(last.range.start - 1) == '\n') => {}
                Some(last) if last.range.end == len => last.text = "\n".into(),
                _ => edits.push(Edit::new(len..len, "\n")),
            }
        }
        edits
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::apply;

    fn found(text: &str) -> Option<(bool, Option<usize>)> {
        detect(&Rope::from_str(text)).map(|d| (d.tabs, d.size))
    }

    #[test]
    fn indentation_is_found() {
        assert_eq!(found("a\nb\n\n"), None);
        assert_eq!(found("a\n\tb\n\t\tc\n"), Some((true, None)));
        assert_eq!(
            found("a:\n  b:\n    c: 1\n  d: 2\n"),
            Some((false, Some(2)))
        );
        assert_eq!(
            found("f {\n    a\n    b {\n        c\n"),
            Some((false, Some(4)))
        );
        // Block comments, blank lines and one odd line do not count for much.
        let text = "/*\n * a\n * b\n */\nf {\n    a\n\n    b {\n        c\n    }\n}\ng(a,\n  b)\n";
        assert_eq!(found(text), Some((false, Some(4))));
        // Mostly tabs.
        assert_eq!(found("a\n\tb\n\tc\n  d\n"), Some((true, None)));
        // Spaces, but every line as deep as the next.
        assert_eq!(found(&"            a\n".repeat(3)), Some((false, None)));
    }

    #[test]
    fn tab_inserts_what_the_file_uses() {
        let two = Indent::spaces(2);
        assert_eq!((two.unit(), two.at_column(3)), ("  ".into(), " ".into()));
        let tab = Indent::tabs(8);
        assert_eq!((tab.unit(), tab.at_column(3)), ("\t".into(), "\t".into()));
        // Half a tab per level, as in old GNU code.
        let half = Indent::new(true, 4, 8);
        assert_eq!(
            (half.text(4), half.text(12)),
            ("    ".into(), "\t    ".into())
        );
        assert_eq!(half.at_column(0), "    ");
        // Nothing divides by zero.
        assert_eq!(Indent::new(true, 0, 0).at_column(5), "\t");
        assert_eq!(Indent::spaces(1000).size(), MAX_INDENT);
    }

    #[test]
    fn a_file_is_tidied() {
        let both = FileStyle {
            trim_trailing: true,
            final_newline: true,
            ..FileStyle::default()
        };
        let tidy = |style: &FileStyle, text: &str| {
            let rope = Rope::from_str(text);
            apply(&rope, &style.tidy(&rope)).to_string()
        };
        for (text, result) in [
            ("a  \n\t\nb\t ", "a\n\nb\n"),
            ("a\n  ", "a\n"),
            ("a\nb", "a\nb\n"),
            ("a\n", "a\n"),
            ("", ""),
            ("  ", ""),
            ("é \u{a0}\n", "é \u{a0}\n"),
        ] {
            assert_eq!(tidy(&both, text), result, "{text:?}");
        }
        assert_eq!(tidy(&FileStyle::default(), "a  "), "a  ");
        let trim = FileStyle {
            final_newline: false,
            ..both
        };
        assert_eq!(tidy(&trim, "a  "), "a");
    }
}
