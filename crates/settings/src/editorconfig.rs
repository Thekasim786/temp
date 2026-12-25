//! `.editorconfig` files: how a project wants its files written, for every editor.
//! The format is described at <https://spec.editorconfig.org>.
//!
//! The files come from whoever made the project, so sizes are limited, and patterns become
//! regular expressions that can't take long on any input.

use std::fs::File;
use std::io::Read as _;
use std::path::Path;

use regex::{Regex, RegexBuilder};

pub const FILE_NAME: &str = ".editorconfig";

const MAX_BYTES: u64 = 256 * 1024;
const MAX_SECTIONS: usize = 1000;
const MAX_PATTERN: usize = 4096;
/// Folders looked at above a file.
const MAX_DEPTH: usize = 64;

/// What the files say about one file. `None` where they say nothing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EditorConfig {
    pub tabs: Option<bool>,
    pub indent_size: Option<usize>,
    pub tab_width: Option<usize>,
    pub trim_trailing: Option<bool>,
    pub final_newline: Option<bool>,
    /// Line endings: "\r\n" or "\n".
    pub crlf: Option<bool>,
}

/// `indent_size`, before it is known what "tab" stands for.
#[derive(Clone, Copy, PartialEq)]
enum Size {
    Columns(usize),
    Tab,
}

#[derive(Default)]
struct Found {
    tabs: Option<bool>,
    size: Option<Size>,
    tab_width: Option<usize>,
    trim_trailing: Option<bool>,
    final_newline: Option<bool>,
    crlf: Option<bool>,
}

/// What applies to the file at `path` (absolute). Reads the `.editorconfig` files of its
/// folder and those above, up to one that says it is the top: not for the UI thread.
pub fn for_file(path: &Path) -> EditorConfig {
    let mut files = Vec::new();
    for folder in path.ancestors().skip(1).take(MAX_DEPTH) {
        let Some(text) = read(&folder.join(FILE_NAME)) else {
            continue;
        };
        let top = is_root(&text);
        files.push((folder, text));
        if top {
            break;
        }
    }
    let mut found = Found::default();
    // The nearest file has the last word.
    for (folder, text) in files.iter().rev() {
        if let Ok(name) = path.strip_prefix(folder) {
            let name = name.to_string_lossy().replace('\\', "/");
            apply(text, &name, &mut found);
        }
    }
    found.finish()
}

fn read(path: &Path) -> Option<String> {
    // Not a pipe or a device, which could make reading wait forever.
    if !path.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let text = String::from_utf8_lossy(&bytes);
    Some(text.trim_start_matches('\u{feff}').to_owned())
}

enum Line<'a> {
    Section(&'a str),
    Pair(String, &'a str),
}

fn lines(text: &str) -> impl Iterator<Item = Line<'_>> {
    text.lines().filter_map(|line| {
        let line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            return None;
        }
        if let Some(pattern) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            return Some(Line::Section(pattern));
        }
        let (key, value) = line.split_once('=')?;
        Some(Line::Pair(key.trim().to_ascii_lowercase(), value.trim()))
    })
}

/// Whether the part before the first section says `root = true`.
fn is_root(text: &str) -> bool {
    lines(text)
        .map_while(|line| match line {
            Line::Pair(key, value) => Some(key == "root" && value.eq_ignore_ascii_case("true")),
            Line::Section(_) => None,
        })
        .any(|root| root)
}

/// Adds what `text` says about the file `name` (relative to its folder, with "/").
fn apply(text: &str, name: &str, found: &mut Found) {
    let (mut applies, mut sections) = (false, 0);
    for line in lines(text) {
        match line {
            Line::Section(pattern) => {
                sections += 1;
                if sections > MAX_SECTIONS {
                    return;
                }
                applies = matches(pattern, name);
            }
            Line::Pair(key, value) if applies => found.set(&key, &value.to_ascii_lowercase()),
            Line::Pair(..) => {}
        }
    }
}

impl Found {
    /// Values that make no sense are left out; "unset" takes back an earlier one.
    fn set(&mut self, key: &str, value: &str) {
        fn put<T>(slot: &mut Option<T>, value: &str, new: Option<T>) {
            if value == "unset" || new.is_some() {
                *slot = new;
            }
        }
        let flag = || value.parse::<bool>().ok();
        let columns = || {
            let n = value.parse::<usize>().ok()?;
            (1..=text::indent::MAX_INDENT).contains(&n).then_some(n)
        };
        match key {
            "indent_style" => {
                let tabs = match value {
                    "tab" => Some(true),
                    "space" => Some(false),
                    _ => None,
                };
                put(&mut self.tabs, value, tabs);
            }
            "indent_size" => {
                let size = match value {
                    "tab" => Some(Size::Tab),
                    _ => columns().map(Size::Columns),
                };
                put(&mut self.size, value, size);
            }
            "tab_width" => put(&mut self.tab_width, value, columns()),
            "trim_trailing_whitespace" => put(&mut self.trim_trailing, value, flag()),
            "insert_final_newline" => put(&mut self.final_newline, value, flag()),
            "end_of_line" => {
                let crlf = match value {
                    "crlf" => Some(true),
                    "lf" => Some(false),
                    // "cr" alone has not been used since the classic Mac OS.
                    _ => None,
                };
                put(&mut self.crlf, value, crlf);
            }
            _ => {}
        }
    }

    fn finish(self) -> EditorConfig {
        let size = match self.size {
            Some(Size::Columns(n)) => Some(n),
            Some(Size::Tab) => self.tab_width,
            // Tabs, with only their width given.
            None if self.tabs == Some(true) => self.tab_width,
            None => None,
        };
        EditorConfig {
            tabs: self.tabs,
            indent_size: size,
            tab_width: self.tab_width.or(size),
            trim_trailing: self.trim_trailing,
            final_newline: self.final_newline,
            crlf: self.crlf,
        }
    }
}

/// Whether the section `pattern` is about the file `name`.
fn matches(pattern: &str, name: &str) -> bool {
    if pattern.len() > MAX_PATTERN {
        return false;
    }
    let Some((regex, ranges)) = compile(pattern) else {
        return false;
    };
    let Some(captures) = regex.captures(name) else {
        return false;
    };
    (ranges.iter().enumerate()).all(|(i, &(low, high))| {
        captures
            .get(i + 1)
            .and_then(|m| m.as_str().parse::<i64>().ok())
            .is_some_and(|n| (low..=high).contains(&n))
    })
}

/// The pattern as a regular expression, with the bounds of the numbers it captures.
fn compile(pattern: &str) -> Option<(Regex, Vec<(i64, i64)>)> {
    let chars: Vec<char> = pattern.chars().collect();
    // Without a slash, the name may be in any folder below.
    let anywhere = !pattern.contains('/');
    let start = usize::from(chars.first() == Some(&'/'));
    let braces = balanced(&chars);
    let mut out = String::from(if anywhere { "^(?:.*/)?" } else { "^" });
    let mut ranges = Vec::new();
    let mut depth = 0;
    let mut i = start;
    while i < chars.len() {
        match chars[i] {
            '\\' => {
                i += 1;
                push(&mut out, *chars.get(i).unwrap_or(&'\\'));
            }
            '*' if chars.get(i + 1) == Some(&'*') => {
                i += 1;
                // "a/**/b" is also "a/b".
                if chars.get(i + 1) == Some(&'/') && (i < 2 || chars[i - 2] == '/') {
                    i += 1;
                    out.push_str("(?:.*/)?");
                } else {
                    out.push_str(".*");
                }
            }
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            '[' => match class(&chars, i) {
                Some((text, end)) => {
                    out.push_str(&text);
                    i = end;
                }
                None => push(&mut out, '['),
            },
            '{' if braces => {
                let end = (i..chars.len()).find(|&j| chars[j] == '}')?;
                let inside: String = chars[i + 1..end].iter().collect();
                if let Some((low, high)) = number_range(&inside) {
                    ranges.push((low.min(high), low.max(high)));
                    out.push_str(r"([+-]?\d+)");
                    i = end;
                } else if inside.contains(['{', ',']) {
                    depth += 1;
                    out.push_str("(?:");
                } else {
                    // "{single}" means just that.
                    push(&mut out, '{');
                    inside.chars().for_each(|c| push(&mut out, c));
                    push(&mut out, '}');
                    i = end;
                }
            }
            ',' if depth > 0 => out.push('|'),
            '}' if depth > 0 => {
                depth -= 1;
                out.push(')');
            }
            c => push(&mut out, c),
        }
        i += 1;
    }
    out.push('$');
    let regex = RegexBuilder::new(&out).size_limit(1 << 20).build().ok()?;
    Some((regex, ranges))
}

fn push(out: &mut String, c: char) {
    out.push_str(&regex::escape(c.encode_utf8(&mut [0; 4])));
}

/// Whether every brace has its other half.
fn balanced(chars: &[char]) -> bool {
    let (mut depth, mut escaped) = (0usize, false);
    for &c in chars {
        match c {
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '{' => depth += 1,
            '}' if depth == 0 => return false,
            '}' => depth -= 1,
            _ => {}
        }
    }
    depth == 0
}

/// The set of characters starting at `chars[start]`, a "[", and where it ends. `None` if
/// it is no set: not closed, or with a slash in it.
fn class(chars: &[char], start: usize) -> Option<(String, usize)> {
    let mut i = start + 1;
    let not = chars.get(i) == Some(&'!');
    i += usize::from(not);
    let first = i;
    let mut out = String::from(if not { "[^/" } else { "[" });
    loop {
        match *chars.get(i)? {
            ']' if i > first => {
                out.push(']');
                return Some((out, i));
            }
            '/' => return None,
            '-' if i > first && chars.get(i + 1).is_some_and(|c| *c != ']') => out.push('-'),
            '\\' => {
                i += 1;
                literal(&mut out, *chars.get(i)?);
            }
            c => literal(&mut out, c),
        }
        i += 1;
    }
}

/// A character inside a set.
fn literal(out: &mut String, c: char) {
    if c.is_ascii_punctuation() {
        out.push('\\');
    }
    out.push(c);
}

/// The numbers of "1..20".
fn number_range(text: &str) -> Option<(i64, i64)> {
    let (low, high) = text.split_once("..")?;
    Some((low.parse().ok()?, high.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patterns_choose_files() {
        for (pattern, yes, no) in [
            ("*", &["a.rs", "b/c.rs", ".x"][..], &[][..]),
            ("*.py", &["a.py", "b/a.py"], &["a.pyc", "a_py"]),
            ("Makefile", &["Makefile", "x/Makefile"], &["Makefile2"]),
            (
                "lib/**.js",
                &["lib/a.js", "lib/x/a.js"],
                &["a.js", "x/lib/a.js"],
            ),
            ("/top.txt", &["top.txt"], &["x/top.txt"]),
            ("a/**/b", &["a/b", "a/x/y/b"], &["ab", "a/xb"]),
            ("*.{js,ts}", &["a.js", "a.ts"], &["a.jsts", "a.{js,ts}"]),
            ("{package.json,.x{a,b}}", &["package.json", ".xa"], &[".x"]),
            ("{single}.b", &["{single}.b"], &["single.b"]),
            ("{a.b", &["{a.b"], &["a.b"]),
            ("f{1..20}", &["f1", "f20", "x/f7"], &["f0", "f21", "fx"]),
            ("[a-c].x", &["a.x", "c.x"], &["d.x", "-.x"]),
            ("[!ab].x", &["c.x"], &["a.x", "b.x", "/.x"]),
            ("a?c", &["abc"], &["a/c", "ac"]),
            (r"\*.x", &["*.x"], &["a.x"]),
            ("a+(b)|c", &["a+(b)|c"], &["aab", "c"]),
            ("é[é]", &["éé"], &["ée"]),
        ] {
            for name in yes {
                assert!(matches(pattern, name), "{pattern} must match {name}");
            }
            for name in no {
                assert!(!matches(pattern, name), "{pattern} must not match {name}");
            }
        }
    }

    #[test]
    fn a_hostile_pattern_takes_no_time() {
        let started = std::time::Instant::now();
        let name = "a".repeat(2000);
        for pattern in [
            "*a".repeat(1000),
            "{a,".repeat(1000) + &"}".repeat(1000),
            "[".repeat(4000),
            "{1..9}".repeat(600),
        ] {
            matches(&pattern, &name);
        }
        assert!(started.elapsed().as_secs() < 5);
    }

    fn of(text: &str, name: &str) -> EditorConfig {
        let mut found = Found::default();
        apply(text, name, &mut found);
        found.finish()
    }

    #[test]
    fn values_are_read_and_wrong_ones_left_out() {
        let text = "root = true\n; note\n[*]\nIndent_Style = SPACE\nindent_size=2\n\
                    trim_trailing_whitespace = true\nend_of_line = lf\n\
                    [*.go]\nindent_style = tab\nindent_size = tab\ntab_width = 8\n\
                    [*.md]\ntrim_trailing_whitespace = false\nindent_size = 99999999999999999999\n\
                    end_of_line = unset\ninsert_final_newline = maybe\n";
        let rust = of(text, "a.rs");
        assert_eq!((rust.tabs, rust.indent_size), (Some(false), Some(2)));
        assert_eq!((rust.tab_width, rust.crlf), (Some(2), Some(false)));
        let go = of(text, "x/a.go");
        assert_eq!(
            (go.tabs, go.indent_size, go.tab_width),
            (Some(true), Some(8), Some(8))
        );
        let notes = of(text, "a.md");
        assert_eq!(
            (notes.trim_trailing, notes.indent_size),
            (Some(false), Some(2))
        );
        assert_eq!((notes.crlf, notes.final_newline), (None, None));
        assert_eq!(of("indent_size = 3", "a"), EditorConfig::default());
    }

    #[test]
    fn nearer_files_win_up_to_the_top_one() {
        let dir = std::env::temp_dir().join(format!("knurl-ec-{}", std::process::id()));
        let inner = dir.join("top").join("inner");
        std::fs::create_dir_all(&inner).unwrap();
        let put = |folder: &Path, text: &str| std::fs::write(folder.join(FILE_NAME), text).unwrap();
        put(&dir, "[*]\ninsert_final_newline = true\n");
        put(
            &dir.join("top"),
            "\u{feff}root=true\n[*]\nindent_size = 8\ntab_width = 3\n",
        );
        put(&inner, "[*.x]\nindent_size = 2\n");
        let config = for_file(&inner.join("a.x"));
        assert_eq!((config.indent_size, config.tab_width), (Some(2), Some(3)));
        assert_eq!(config.final_newline, None, "not from above the top file");
        assert_eq!(for_file(&inner.join("a.y")).indent_size, Some(8));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
