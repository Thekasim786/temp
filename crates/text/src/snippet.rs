//! Snippets: text with places to fill in, in the syntax VS Code and the Language Server
//! Protocol share: `$1`, `${1:default}`, `${1|one,two|}`, `$NAME`, `${NAME:default}`.
//!
//! A snippet comes from outside (an extension, a language server), so nothing in it is an
//! error: what cannot be understood is plain text, and its size is bounded even when its
//! placeholders repeat each other. Transforms (`${1/regex/format/}`) are read but not
//! applied: the place gets the plain value.

use std::collections::HashMap;
use std::ops::Range;

/// Placeholders inside placeholders.
const MAX_DEPTH: usize = 16;
/// Pieces and repeats worked through, against snippets that multiply themselves.
const MAX_WORK: usize = 50_000;
const MAX_CHARS: usize = 200_000;

/// A snippet ready to insert.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snippet {
    pub text: String,
    /// The places to visit, in order. Never empty: the last is where the cursor ends up.
    pub stops: Vec<Stop>,
}

/// A place to visit. Several ranges are filled in together.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Stop {
    /// Char ranges in [`Snippet::text`].
    pub ranges: Vec<Range<usize>>,
    /// The stops (as indices) whose text this one is part of.
    pub within: Vec<usize>,
}

#[derive(Debug)]
enum Node {
    Text(String),
    /// A numbered place, with its default if one is written here.
    Place(u32, Option<Vec<Node>>),
    Variable(String, Option<Vec<Node>>),
}

struct Parser<'a> {
    chars: &'a [char],
    at: usize,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.at).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        let eaten = self.peek() == Some(c);
        self.at += eaten as usize;
        eaten
    }

    fn take_while(&mut self, f: impl Fn(char) -> bool) -> String {
        let start = self.at;
        while self.peek().is_some_and(&f) {
            self.at += 1;
        }
        self.chars[start..self.at].iter().collect()
    }

    /// Everything up to the end, or up to the "}" that closes a default (`depth` > 0).
    fn nodes(&mut self, depth: usize) -> Vec<Node> {
        let mut nodes = Vec::new();
        let mut text = String::new();
        while let Some(c) = self.peek() {
            match c {
                '}' if depth > 0 => break,
                '\\' if matches!(self.chars.get(self.at + 1), Some('$' | '}' | '\\')) => {
                    text.push(self.chars[self.at + 1]);
                    self.at += 2;
                }
                '$' => {
                    let start = self.at;
                    match self.place(depth) {
                        Some(node) => {
                            if !text.is_empty() {
                                nodes.push(Node::Text(std::mem::take(&mut text)));
                            }
                            nodes.push(node);
                        }
                        None => {
                            text.push('$');
                            self.at = start + 1;
                        }
                    }
                }
                c => {
                    text.push(c);
                    self.at += 1;
                }
            }
        }
        if !text.is_empty() {
            nodes.push(Node::Text(text));
        }
        nodes
    }

    /// What follows a "$"; `None` if that is not a place or variable.
    fn place(&mut self, depth: usize) -> Option<Node> {
        self.at += 1;
        let braces = self.eat('{');
        let digits = self.take_while(|c| c.is_ascii_digit());
        let name = match digits.is_empty() {
            true => self.take_while(|c| c.is_ascii_alphanumeric() || c == '_'),
            false => String::new(),
        };
        if digits.is_empty() && name.is_empty() {
            return None;
        }
        let number = match digits.is_empty() {
            true => None,
            false => Some(digits.parse().ok()?),
        };
        let mut default = None;
        if braces {
            match self.peek()? {
                ':' if depth < MAX_DEPTH => {
                    self.at += 1;
                    default = Some(self.nodes(depth + 1));
                }
                '|' if number.is_some() => {
                    self.at += 1;
                    default = Some(vec![Node::Text(self.first_choice()?)]);
                }
                '/' => self.skip_transform(),
                _ => {}
            }
            // One left open at the very end is closed there.
            if !self.eat('}') && self.at < self.chars.len() {
                return None;
            }
        }
        Some(match number {
            Some(n) => Node::Place(n, default),
            None => Node::Variable(name, default),
        })
    }

    /// The first of `one,two|`, moving past the "|".
    fn first_choice(&mut self) -> Option<String> {
        let mut first = String::new();
        let mut done = false;
        loop {
            let c = self.peek()?;
            self.at += 1;
            match c {
                '|' => return Some(first),
                ',' => done = true,
                '\\' if matches!(self.peek(), Some(',' | '|' | '\\' | '$' | '}')) => {
                    if !done {
                        first.extend(self.peek());
                    }
                    self.at += 1;
                }
                c if !done => first.push(c),
                _ => {}
            }
        }
    }

    /// Moves to the "}" that ends `/regex/format/options}`.
    fn skip_transform(&mut self) {
        let mut open = 0;
        while let Some(c) = self.peek() {
            match c {
                '\\' => self.at += 1,
                '{' => open += 1,
                '}' if open == 0 => return,
                '}' => open -= 1,
                _ => {}
            }
            self.at += 1;
        }
    }
}

/// Writes nodes out as text and notes where the places are.
struct Writer<'a> {
    /// The default of each number, from the first place that has one.
    defaults: HashMap<u32, &'a [Node]>,
    variable: &'a dyn Fn(&str) -> Option<String>,
    text: String,
    chars: usize,
    work: usize,
    /// The numbers whose text is being written.
    open: Vec<u32>,
    places: Vec<(u32, Range<usize>, Vec<u32>)>,
}

impl<'a> Writer<'a> {
    fn push(&mut self, text: &str) {
        let left = MAX_CHARS.saturating_sub(self.chars);
        let taken: String = text.chars().take(left).collect();
        self.chars += taken.chars().count();
        self.text.push_str(&taken);
    }

    fn write(&mut self, nodes: &'a [Node]) {
        for node in nodes {
            if self.work == MAX_WORK || self.chars >= MAX_CHARS {
                return;
            }
            self.work += 1;
            match node {
                Node::Text(text) => self.push(text),
                Node::Place(n, own) => {
                    let start = self.chars;
                    let default = own.as_deref().or_else(|| self.defaults.get(n).copied());
                    let within = self.open.clone();
                    // One inside itself stays empty.
                    if let Some(default) = default
                        && !self.open.contains(n)
                        && self.open.len() < MAX_DEPTH
                    {
                        self.open.push(*n);
                        self.write(default);
                        self.open.pop();
                    }
                    self.places.push((*n, start..self.chars, within));
                }
                Node::Variable(name, default) => match (self.variable)(name) {
                    Some(value) => self.push(&value),
                    // Not a variable we know: `$this` in PHP, most likely.
                    None => match default {
                        Some(default) => self.write(default),
                        None => self.push(name),
                    },
                },
            }
        }
    }
}

fn find_defaults<'a>(nodes: &'a [Node], defaults: &mut HashMap<u32, &'a [Node]>) {
    for node in nodes {
        match node {
            Node::Text(_) => {}
            Node::Place(n, Some(default)) => {
                defaults.entry(*n).or_insert(default);
                find_defaults(default, defaults);
            }
            Node::Variable(_, Some(default)) => find_defaults(default, defaults),
            Node::Place(_, None) | Node::Variable(_, None) => {}
        }
    }
}

impl Snippet {
    /// Reads `source`; `variable` gives the value of a variable such as "TM_FILENAME", if
    /// it has one.
    pub fn parse(source: &str, variable: &dyn Fn(&str) -> Option<String>) -> Self {
        let chars: Vec<char> = source.chars().take(MAX_CHARS).collect();
        let nodes = Parser {
            chars: &chars,
            at: 0,
        }
        .nodes(0);
        let mut defaults = HashMap::new();
        find_defaults(&nodes, &mut defaults);
        let mut writer = Writer {
            defaults,
            variable,
            text: String::new(),
            chars: 0,
            work: 0,
            open: Vec::new(),
            places: Vec::new(),
        };
        writer.write(&nodes);

        // In the order of their numbers, 0 last.
        let mut numbers: Vec<u32> = writer.places.iter().map(|p| p.0).collect();
        numbers.sort_unstable_by_key(|n| (*n == 0, *n));
        numbers.dedup();
        let index = |n: u32| numbers.iter().position(|m| *m == n);
        let mut stops = vec![Stop::default(); numbers.len()];
        for (n, range, within) in writer.places {
            let Some(stop) = index(n).and_then(|i| stops.get_mut(i)) else {
                continue;
            };
            stop.ranges.push(range);
            for outer in within.into_iter().filter_map(index) {
                if !stop.within.contains(&outer) {
                    stop.within.push(outer);
                }
            }
        }
        for stop in &mut stops {
            stop.ranges.sort_unstable_by_key(|r| (r.start, r.end));
        }
        if numbers.last() != Some(&0) {
            stops.push(Stop {
                ranges: std::iter::once(writer.chars..writer.chars).collect(),
                within: Vec::new(),
            });
        }
        Self {
            text: writer.text,
            stops,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(source: &str) -> Snippet {
        Snippet::parse(source, &|name| {
            (name == "TM_FILENAME").then(|| "main.rs".to_string())
        })
    }

    fn ranges(snippet: &Snippet) -> Vec<Vec<Range<usize>>> {
        snippet.stops.iter().map(|s| s.ranges.clone()).collect()
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn places_are_visited_in_order_and_repeats_together() {
        let s = parse("for (let ${1:i} = 0; $1 < ${2:n}; $1++) {\n\t$0\n}");
        assert_eq!(s.text, "for (let i = 0; i < n; i++) {\n\t\n}");
        assert_eq!(
            ranges(&s),
            [vec![9..10, 16..17, 23..24], vec![20..21], vec![31..31]]
        );
        // Without $0 the cursor ends after the text.
        let s = parse("a($1)");
        assert_eq!(ranges(&s), [vec![2..2], vec![3..3]]);
        assert_eq!(ranges(&parse("plain")), [vec![5..5]]);
        assert_eq!(ranges(&parse("")), [vec![0..0]]);
    }

    #[test]
    #[allow(clippy::single_range_in_vec_init)]
    fn places_inside_places_know_it() {
        let s = parse("f(${1:a, ${2:b}})");
        assert_eq!(s.text, "f(a, b)");
        assert_eq!(ranges(&s), [vec![2..6], vec![5..6], vec![7..7]]);
        assert_eq!(s.stops[1].within, [0]);
        assert!(s.stops[0].within.is_empty());
    }

    #[test]
    fn variables_choices_escapes_and_transforms() {
        let text = |source| parse(source).text;
        assert_eq!(text("$TM_FILENAME ${TM_FILENAME}"), "main.rs main.rs");
        assert_eq!(text("${NOPE:x$1y} $NOPE."), "xy NOPE.");
        assert_eq!(text("${1|one,two|}"), "one");
        assert_eq!(text(r"${1|a\,b,c|}"), "a,b");
        assert_eq!(text(r"\$5 \} \\ \n $"), r"$5 } \ \n $");
        assert_eq!(text("${1:Name} ${1/(.*)/${1:/upcase}/}!"), "Name Name!");
        assert_eq!(text("${TM_FILENAME/(.*)\\..+$/$1/}"), "main.rs");
    }

    #[test]
    fn broken_snippets_are_text() {
        let text = |source| parse(source).text;
        assert_eq!(text("a ${ b"), "a ${ b");
        assert_eq!(text("${1:a"), "a");
        assert_eq!(text("${1|a"), "${1|a");
        assert_eq!(text("${1 x}"), "${1 x}");
        assert_eq!(text("$99999999999"), "$99999999999");
        assert_eq!(text("}{$}"), "}{$}");
    }

    #[test]
    fn a_snippet_cannot_grow_without_end() {
        assert_eq!(parse("${1:a$1}").text, "a");
        assert_eq!(parse("${1:$2}${2:$1b}").text, "bb");
        // Each place repeats the next one ten times.
        let mut source = String::new();
        for n in 1..15 {
            let inner = format!("${}", n + 1).repeat(10);
            source.push_str(&format!("${{{n}:{inner}}}"));
        }
        source.push_str("${15:xxxxxxxxxx}");
        let s = parse(&source);
        assert!(s.text.len() <= MAX_CHARS);
        parse(&"${1:".repeat(10_000));
        parse(&"${1/{".repeat(10_000));
    }
}
