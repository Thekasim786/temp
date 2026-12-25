//! Problem matchers: finding the errors and warnings in what a task prints, as
//! tasks.json describes them (`problemMatcher`), or for the compilers known here.
//!
//! The patterns come from tasks.json and the text from any program, so both are
//! untrusted: patterns run on an engine whose time grows with the text only (it has no
//! look-ahead, unlike VS Code's), their size is bounded, and so is what is found.

use std::path::{Component, Path, PathBuf};

use regex::{Captures, Regex, RegexBuilder};
use serde_json::{Map, Value};

/// Most problems taken from one task's output.
pub const MAX_FOUND: usize = 1_000;
/// Most matchers a task has, and most lines one of them spans.
const MAX_MATCHERS: usize = 20;
const MAX_PATTERNS: usize = 20;
/// Longest pattern, and the memory a compiled one may take.
const MAX_PATTERN_CHARS: usize = 4_000;
const MAX_COMPILED_BYTES: usize = 1024 * 1024;
/// Longest message kept.
const MAX_MESSAGE_CHARS: usize = 2_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
    Info,
}

/// A problem in a task's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    /// As printed.
    pub file: String,
    /// The folder a relative `file` is in, as written; the task's own when `None`.
    pub base: Option<String>,
    /// 0-based, like the column (in chars).
    pub line: u32,
    pub column: u32,
    pub severity: Severity,
    pub message: String,
    pub code: Option<String>,
    pub source: Option<String>,
}

/// What a task's output says so far.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scan {
    pub found: Vec<Found>,
    /// A background task finished its first round of work.
    pub ready: bool,
}

#[derive(Clone, Debug)]
struct Pattern {
    regex: Regex,
    /// The groups that hold each part.
    file: Option<usize>,
    line: Option<usize>,
    column: Option<usize>,
    /// "line", "line,column" or a range, in one group.
    location: Option<usize>,
    severity: Option<usize>,
    code: Option<usize>,
    message: Option<usize>,
    /// The last pattern goes on matching the lines after it, a problem each.
    repeats: bool,
}

#[derive(Clone, Debug)]
struct Background {
    begins: Option<Regex>,
    ends: Regex,
}

/// One problem matcher.
#[derive(Clone, Debug)]
pub struct Matcher {
    source: Option<String>,
    severity: Severity,
    base: Option<String>,
    /// One for each line of a problem.
    patterns: Vec<Pattern>,
    background: Option<Background>,
}

impl PartialEq for Matcher {
    fn eq(&self, other: &Self) -> bool {
        format!("{self:?}") == format!("{other:?}")
    }
}

/// Reads `problemMatcher`: a name, a matcher, or a list of either. The ones that can't
/// be used are left out, with why.
pub fn read(value: &Value) -> (Vec<Matcher>, Vec<String>) {
    let list = match value {
        Value::Array(list) => list.as_slice(),
        one => std::slice::from_ref(one),
    };
    let (mut matchers, mut problems) = (Vec::new(), Vec::new());
    for item in list.iter().take(MAX_MATCHERS) {
        let read = match item {
            Value::String(name) => named(name),
            Value::Object(o) => described(o),
            _ => Err("a problem matcher must be a name or an object".into()),
        };
        match read {
            Ok(mut some) => matchers.append(&mut some),
            Err(problem) => problems.push(problem),
        }
    }
    (matchers, problems)
}

/// The matcher for what `program` prints, for tasks that name none.
pub fn for_program(program: &str) -> Vec<Matcher> {
    let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
    let name = name.split('.').next().unwrap_or(name).to_ascii_lowercase();
    let matcher = match name.as_str() {
        "cargo" | "rustc" => "$rustc",
        "tsc" => "$tsc",
        "go" => "$go",
        "gcc" | "g++" | "cc" | "c++" | "clang" | "clang++" | "make" | "cmake" | "ninja" => "$gcc",
        "dotnet" | "msbuild" => "$msCompile",
        "eslint" => "$eslint-stylish",
        "javac" | "mvn" | "mvnw" | "gradle" | "gradlew" => "$javac",
        "dart" | "flutter" => "$dart",
        _ => return Vec::new(),
    };
    named(matcher).unwrap_or_default()
}

fn compile(text: &str) -> Result<Regex, String> {
    if text.chars().count() > MAX_PATTERN_CHARS {
        return Err("a pattern in \"problemMatcher\" is too long".into());
    }
    RegexBuilder::new(text)
        .size_limit(MAX_COMPILED_BYTES)
        .build()
        .map_err(|e| match e {
            regex::Error::CompiledTooBig(_) => {
                "a pattern in \"problemMatcher\" is too large".to_owned()
            }
            e => {
                // Its last line says what is wrong; the others show where.
                let why = e.to_string();
                let why = why.lines().last().unwrap_or_default().trim().to_owned();
                format!("a pattern in \"problemMatcher\" can't be used ({why})")
            }
        })
}

/// A pattern of a known matcher: its text and, in order, what its groups hold.
fn known(text: &str, groups: &str) -> Result<Pattern, String> {
    let group = |name: char| groups.find(name).map(|i| i + 1);
    Ok(Pattern {
        regex: compile(text)?,
        file: group('f'),
        line: group('l'),
        column: group('c'),
        location: None,
        severity: group('s'),
        code: group('k'),
        message: group('m'),
        repeats: groups.ends_with('*'),
    })
}

/// The matchers known by name.
fn named(name: &str) -> Result<Vec<Matcher>, String> {
    let make = |source: &str, patterns: &[(&str, &str)]| -> Result<Matcher, String> {
        Ok(Matcher {
            source: Some(source.into()),
            severity: Severity::Error,
            base: None,
            patterns: (patterns.iter())
                .map(|(text, groups)| known(text, groups))
                .collect::<Result<_, _>>()?,
            background: None,
        })
    };
    const TSC: &str = r"^\s*(.+?)\((\d+),(\d+)\): (error|warning|info)\s+(TS\d+)\s*: (.*)$";
    const TSC_PRETTY: &str = r"^(.+?):(\d+):(\d+) - (error|warning|info)\s+(TS\d+)\s*: (.*)$";
    let list = match name {
        "$rustc" | "$rustc-watch" => vec![
            make(
                "rustc",
                &[
                    (r"^(error|warning)(?:\[(\w+)\])?: (.+)$", "skm"),
                    (r"^\s*--> (.+?):(\d+):(\d+)\s*$", "flc"),
                ],
            )?,
            make(
                "test",
                &[
                    (
                        r"^thread '.*' (?:\(\d+\) )?panicked at (.+?):(\d+):(\d+):$",
                        "flc",
                    ),
                    (r"^(.+)$", "m"),
                ],
            )?,
        ],
        "$tsc" | "$tsc-watch" => {
            let mut list = vec![
                make("ts", &[(TSC, "flcskm")])?,
                make("ts", &[(TSC_PRETTY, "flcskm")])?,
            ];
            if name.ends_with("watch") {
                list[0].background = Some(Background {
                    begins: Some(compile(
                        r"Starting compilation in watch mode|Starting incremental compilation",
                    )?),
                    ends: compile(r"Found \d+ errors?\. Watching for file changes")?,
                });
            }
            list
        }
        "$gcc" => vec![make(
            "gcc",
            &[(
                r"^(.+?):(\d+):(\d+):\s+(?:fatal )?(error|warning|note):\s+(.*)$",
                "flcsm",
            )],
        )?],
        "$go" => vec![make(
            "go",
            &[(
                r"^\s*(?:vet: )?((?:[A-Za-z]:)?[^\s:][^:]*\.go):(\d+):(?:(\d+):)? (.*)$",
                "flcm",
            )],
        )?],
        "$msCompile" => vec![make(
            "msbuild",
            &[(
                r"^\s*(.+?)\((\d+)(?:,(\d+))?(?:,\d+,\d+)?\)\s*:\s+(?:fatal )?(error|warning|info)\s+(\w+)\s*:\s*(.*?)(?:\s+\[[^\]]+\])?$",
                "flcskm",
            )],
        )?],
        "$eslint-compact" => vec![make(
            "eslint",
            &[(
                r"^(.+): line (\d+), col (\d+), (Error|Warning|Info) - (.+?)(?: \(([^()]+)\))?$",
                "flcsmk",
            )],
        )?],
        "$eslint-stylish" => vec![make(
            "eslint",
            &[
                (r"^((?:[A-Za-z]:)?[\\/.].*)$", "f"),
                (
                    r"^\s+(\d+):(\d+)\s+(error|warning|info)\s+(.+?)(?:\s\s+(\S+))?$",
                    "lcsmk*",
                ),
            ],
        )?],
        "$javac" => vec![
            make(
                "java",
                &[(
                    r"^(.+\.(?:java|scala|groovy)):(\d+): (error|warning): (.*)$",
                    "flsm",
                )],
            )?,
            make(
                "java",
                &[(
                    r"^\[(ERROR|WARNING)\] (.+\.\w+):\[(\d+),(\d+)\] (.*)$",
                    "sflcm",
                )],
            )?,
            make(
                "kotlin",
                &[(
                    r"^([ew]): (?:file://)?(.+\.kts?):(\d+):(\d+):? (.*)$",
                    "sflcm",
                )],
            )?,
        ],
        "$dart" => vec![make(
            "dart",
            &[(
                r"^(.+\.dart):(\d+):(\d+): (Error|Warning|Info): (.*)$",
                "flcsm",
            )],
        )?],
        other => {
            let other: String = other.chars().take(60).collect();
            return Err(format!(
                "the problem matcher \"{other}\" is not known here (it may come from a VS Code extension)"
            ));
        }
    };
    Ok(list)
}

fn severity(text: &str) -> Option<Severity> {
    let first = text.trim().chars().next()?.to_ascii_lowercase();
    match (first, text.trim().to_ascii_lowercase().as_str()) {
        ('e', _) | (_, "fatal error" | "fatal") => Some(Severity::Error),
        ('w', _) => Some(Severity::Warning),
        ('i', _) | (_, "note" | "hint") => Some(Severity::Info),
        _ => None,
    }
}

/// A matcher written out in tasks.json.
fn described(o: &Map<String, Value>) -> Result<Vec<Matcher>, String> {
    let text = |key: &str| o.get(key).and_then(Value::as_str);
    let mut matchers = match text("base") {
        Some(base) => named(base)?,
        None => vec![Matcher {
            source: None,
            severity: Severity::Error,
            base: None,
            patterns: Vec::new(),
            background: None,
        }],
    };
    match o.get("pattern") {
        None if text("base").is_none() => {
            return Err("\"pattern\" is missing in \"problemMatcher\"".into());
        }
        None => {}
        // Only names of whole matchers are known, whose patterns are the same.
        Some(Value::String(name)) => {
            let patterns = named(name)?;
            matchers.truncate(1);
            matchers = patterns
                .into_iter()
                .map(|p| Matcher {
                    patterns: p.patterns,
                    ..matchers[0].clone()
                })
                .collect();
        }
        Some(value) => {
            let list = match value {
                Value::Array(list) => list.as_slice(),
                one => std::slice::from_ref(one),
            };
            if list.is_empty() || list.len() > MAX_PATTERNS {
                return Err("\"pattern\" in \"problemMatcher\" has no usable length".into());
            }
            let patterns = list.iter().map(pattern).collect::<Result<Vec<_>, _>>()?;
            matchers.truncate(1);
            matchers[0].patterns = patterns;
        }
    }
    let base = match o.get("fileLocation") {
        Some(Value::Array(list)) => list.get(1).and_then(Value::as_str).map(str::to_owned),
        _ => None,
    };
    let background = match o.get("background").or_else(|| o.get("watching")) {
        Some(Value::Object(b)) => {
            let regex = |key: &str| match b.get(key) {
                Some(Value::String(s)) => compile(s).map(Some),
                Some(Value::Object(p)) => match p.get("regexp").and_then(Value::as_str) {
                    Some(s) => compile(s).map(Some),
                    None => Ok(None),
                },
                _ => Ok(None),
            };
            let begins = regex("beginsPattern")?;
            regex("endsPattern")?.map(|ends| Background { begins, ends })
        }
        _ => None,
    };
    for (i, matcher) in matchers.iter_mut().enumerate() {
        if let Some(source) = text("source").or_else(|| text("owner")) {
            matcher.source = Some(source.chars().take(60).collect());
        }
        if let Some(s) = text("severity").and_then(severity) {
            matcher.severity = s;
        }
        if base.is_some() {
            matcher.base.clone_from(&base);
        }
        if i == 0 && background.is_some() {
            matcher.background.clone_from(&background);
        }
    }
    Ok(matchers)
}

fn pattern(value: &Value) -> Result<Pattern, String> {
    let regexp = value.get("regexp").and_then(Value::as_str);
    let regexp = regexp.ok_or("\"regexp\" is missing in \"problemMatcher\"")?;
    let regex = compile(regexp)?;
    let group = |key: &str| {
        let group = value.get(key).and_then(Value::as_u64)?;
        usize::try_from(group).ok()
    };
    let mut pattern = Pattern {
        file: group("file"),
        line: group("line"),
        column: group("column"),
        location: group("location"),
        severity: group("severity"),
        code: group("code"),
        message: group("message"),
        repeats: value.get("loop").and_then(Value::as_bool) == Some(true),
        regex,
    };
    let nothing_said = [
        pattern.file,
        pattern.line,
        pattern.location,
        pattern.message,
        pattern.severity,
        pattern.code,
    ];
    if nothing_said.iter().all(Option::is_none) && pattern.regex.captures_len() > 1 {
        // VS Code's defaults.
        pattern.file = Some(1);
        pattern.line = Some(2);
        pattern.column = Some(3);
        pattern.message = Some(0);
    }
    Ok(pattern)
}

/// What the lines of one problem said so far.
#[derive(Clone, Default)]
struct Parts {
    file: Option<String>,
    line: Option<u32>,
    column: Option<u32>,
    severity: Option<Severity>,
    code: Option<String>,
    message: Option<String>,
}

impl Parts {
    fn add(&mut self, pattern: &Pattern, found: &Captures) {
        let text = |group: Option<usize>| {
            let text = found.get(group?)?.as_str().trim();
            (!text.is_empty()).then(|| text.chars().take(MAX_MESSAGE_CHARS).collect::<String>())
        };
        let number = |group: Option<usize>| text(group)?.parse::<u32>().ok();
        self.file = self.file.take().or_else(|| text(pattern.file));
        self.line = self.line.or_else(|| number(pattern.line));
        self.column = self.column.or_else(|| number(pattern.column));
        if let Some(location) = text(pattern.location) {
            let mut numbers = location
                .split([',', ':', '.'])
                .map(|n| n.trim().parse().ok());
            self.line = self.line.or_else(|| numbers.next().flatten());
            self.column = self.column.or_else(|| numbers.next().flatten());
        }
        self.severity = (self.severity).or_else(|| severity(&text(pattern.severity)?));
        self.code = self.code.take().or_else(|| text(pattern.code));
        self.message = self.message.take().or_else(|| text(pattern.message));
    }

    fn finish(self, matcher: &Matcher) -> Option<Found> {
        Some(Found {
            file: self.file?,
            base: matcher.base.clone(),
            line: self.line.unwrap_or(1).saturating_sub(1),
            column: self.column.unwrap_or(1).saturating_sub(1),
            severity: self.severity.unwrap_or(matcher.severity),
            message: self.message?,
            code: self.code,
            source: matcher.source.clone(),
        })
    }
}

impl Matcher {
    /// Puts in what the variables in its folder stand for.
    pub fn fill_in(&mut self, vars: &crate::Variables) -> Result<(), String> {
        if let Some(base) = &mut self.base {
            *base = crate::variables::substitute(base, vars)?;
        }
        Ok(())
    }

    /// The problem that starts at `lines[at]`, or several; returns the lines used.
    fn match_at(&self, lines: &[String], at: usize, found: &mut Vec<Found>) -> usize {
        let mut parts = Parts::default();
        let last = self.patterns.len().saturating_sub(1);
        for (i, pattern) in self.patterns.iter().enumerate() {
            let Some(captures) = lines.get(at + i).and_then(|l| pattern.regex.captures(l)) else {
                return 0;
            };
            if i < last {
                parts.add(pattern, &captures);
                continue;
            }
            let mut used = i;
            let mut next = Some(captures);
            while let Some(captures) = next.take() {
                let mut this = parts.clone();
                this.add(pattern, &captures);
                if found.len() < MAX_FOUND {
                    found.extend(this.finish(self));
                }
                used += 1;
                if pattern.repeats {
                    next = (lines.get(at + used)).and_then(|l| pattern.regex.captures(l));
                }
            }
            return used;
        }
        0
    }
}

/// Whether `matchers` can tell when a background task is ready.
pub fn tells_ready(matchers: &[Matcher]) -> bool {
    matchers.iter().any(|m| m.background.is_some())
}

/// Looks through all of a task's output so far. For a task that works in rounds (a
/// watcher), only the last one's problems count.
pub fn scan(matchers: &[Matcher], lines: &[String]) -> Scan {
    let mut scan = Scan::default();
    let mut from = 0;
    for background in matchers.iter().filter_map(|m| m.background.as_ref()) {
        scan.ready |= lines.iter().any(|l| background.ends.is_match(l));
        if let Some(begins) = &background.begins {
            let last = lines.iter().rposition(|l| begins.is_match(l));
            from = from.max(last.unwrap_or(0));
        }
    }
    let lines = &lines[from..];
    for matcher in matchers {
        let mut at = 0;
        while at < lines.len() && scan.found.len() < MAX_FOUND {
            at += matcher.match_at(lines, at, &mut scan.found).max(1);
        }
    }
    // Compilers repeat themselves (a summary, a second target).
    let mut seen = std::collections::HashSet::new();
    (scan.found).retain(|f| seen.insert((f.file.clone(), f.line, f.column, f.message.clone())));
    scan
}

/// The drive or share a Windows path starts with.
fn prefix(path: &Path) -> Option<std::path::Prefix<'_>> {
    match path.components().next() {
        Some(Component::Prefix(p)) => Some(p.kind()),
        _ => None,
    }
}

/// The file a problem is in: `file` as printed, in `base` when relative. `None` for one
/// on another computer, which even looking at would sign the user in to, unless the
/// folder is there itself.
pub fn resolve(file: &str, base: &Path) -> Option<PathBuf> {
    let mut file = file.strip_prefix("file://").unwrap_or(file);
    // "/C:/x", from a file URL.
    let bytes = file.as_bytes();
    if cfg!(windows) && bytes.len() > 2 && bytes[0] == b'/' && bytes[2] == b':' {
        file = &file[1..];
    }
    if file.is_empty() || file.contains('\0') {
        return None;
    }
    let mut path = PathBuf::new();
    for part in base.join(file).components() {
        match part {
            Component::CurDir => {}
            Component::ParentDir => {
                path.pop();
            }
            part => path.push(part),
        }
    }
    let allowed = match prefix(&path) {
        Some(std::path::Prefix::Disk(_)) => true,
        Some(other) => prefix(base) == Some(other),
        None => !cfg!(windows),
    };
    (allowed && path.is_absolute()).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    /// "file:line:column severity code message" of each problem.
    fn found(name: &str, text: &str) -> Vec<String> {
        let scan = scan(&named(name).unwrap(), &lines(text));
        let show = |f: Found| {
            let code = f.code.unwrap_or_else(|| "-".into());
            let severity = f.severity;
            format!(
                "{}:{}:{} {severity:?} {code} {}",
                f.file,
                f.line + 1,
                f.column + 1,
                f.message
            )
        };
        scan.found.into_iter().map(show).collect()
    }

    #[test]
    fn compilers_are_understood() {
        let rust = "   Compiling x v0.1.0\nerror[E0308]: mismatched types\n --> src\\main.rs:2:18\n  |\nwarning: unused variable: `x`\n  --> src/lib.rs:7:9\nerror: could not compile `x`\n";
        assert_eq!(
            found("$rustc", rust),
            [
                "src\\main.rs:2:18 Error E0308 mismatched types",
                "src/lib.rs:7:9 Warning - unused variable: `x`"
            ]
        );
        let panic = "thread 'tests::a' (123) panicked at src/lib.rs:9:5:\nassertion failed: x\n";
        assert_eq!(
            found("$rustc", panic),
            ["src/lib.rs:9:5 Error - assertion failed: x"]
        );
        let ts = "src/a.ts(3,5): error TS2322: Type 'a' is wrong.\nsrc/b.ts:4:1 - error TS1005: ';' expected.\n";
        assert_eq!(
            found("$tsc", ts),
            [
                "src/a.ts:3:5 Error TS2322 Type 'a' is wrong.",
                "src/b.ts:4:1 Error TS1005 ';' expected."
            ]
        );
        let c = "C:\\x\\a.c:4:2: warning: unused [-Wunused]\nb.c:1:10: fatal error: no.h: No such file\n";
        assert_eq!(
            found("$gcc", c),
            [
                "C:\\x\\a.c:4:2 Warning - unused [-Wunused]",
                "b.c:1:10 Error - no.h: No such file"
            ]
        );
        let go = "# example\n./main.go:7:2: undefined: x\n    a_test.go:12: got 1\n";
        assert_eq!(
            found("$go", go),
            [
                "./main.go:7:2 Error - undefined: x",
                "a_test.go:12:1 Error - got 1"
            ]
        );
        // msbuild prints each twice.
        let cs = "C:\\p\\A.cs(5,9): error CS0103: The name 'x' [C:\\p\\p.csproj]\n  C:\\p\\A.cs(5,9): error CS0103: The name 'x' [C:\\p\\p.csproj]\n";
        assert_eq!(
            found("$msCompile", cs),
            ["C:\\p\\A.cs:5:9 Error CS0103 The name 'x'"]
        );
        let java = "A.java:3: error: ';' expected\n[ERROR] /p/B.java:[4,7] cannot find symbol\ne: file:///p/C.kt:1:2 Unresolved reference\n";
        assert_eq!(
            found("$javac", java),
            [
                "A.java:3:1 Error - ';' expected",
                "/p/B.java:4:7 Error - cannot find symbol",
                "/p/C.kt:1:2 Error - Unresolved reference"
            ]
        );
        let dart = "lib/main.dart:3:4: Error: Expected ';' after this.\n";
        assert_eq!(
            found("$dart", dart),
            ["lib/main.dart:3:4 Error - Expected ';' after this."]
        );
    }

    #[test]
    fn a_repeating_pattern_finds_several_in_a_file() {
        let eslint = "\n/p/a.js\n  1:5   error    'x' is unused  no-unused-vars\n  2:1   warning  Odd\n\n/p/b.js\n  9:9   error    Bad  no-bad\n\n3 problems\n";
        assert_eq!(
            found("$eslint-stylish", eslint),
            [
                "/p/a.js:1:5 Error no-unused-vars 'x' is unused",
                "/p/a.js:2:1 Warning - Odd",
                "/p/b.js:9:9 Error no-bad Bad"
            ]
        );
    }

    #[test]
    fn matchers_written_out_are_read() {
        let (matchers, problems) = read(&json!([
            {
                "owner": "mine", "severity": "warning",
                "fileLocation": ["relative", "${workspaceFolder}/sub"],
                "pattern": {"regexp": "^(\\S+)@(\\d+,\\d+) (.*)$", "file": 1, "location": 2, "message": 3}
            },
            {"base": "$gcc", "source": "cc"},
            {"pattern": {"regexp": "^(.*)\\/(\\d+)\\/(\\d+)$"}}
        ]));
        assert_eq!(problems, Vec::<String>::new());
        let scan = scan(
            &matchers,
            &lines("a.x@3,4 wrong\nb.c:1:2: error: bad\nq/5/6\n"),
        );
        let [a, b, c] = scan.found.as_slice() else {
            panic!("{:?}", scan.found);
        };
        assert_eq!((a.line, a.column, a.severity), (2, 3, Severity::Warning));
        assert_eq!(a.base.as_deref(), Some("${workspaceFolder}/sub"));
        assert_eq!(b.source.as_deref(), Some("cc"));
        // Without groups, the first ones are the file, the line and the column.
        assert_eq!((c.file.as_str(), c.line, c.column), ("q", 4, 5));
    }

    #[test]
    fn bad_matchers_are_told_and_left_out() {
        let (matchers, problems) = read(&json!([
            "$jshint",
            "$go",
            {"pattern": {"regexp": "(?=x)y"}},
            {"pattern": {"regexp": "((a{1000}){1000}){1000}"}},
            {"owner": "x"},
            7
        ]));
        assert_eq!((matchers.len(), problems.len()), (1, 5), "{problems:?}");
        assert!(problems[0].contains("$jshint"));
        assert!(problems[1].contains("look-around"), "{}", problems[1]);
    }

    #[test]
    fn a_watcher_is_ready_after_a_round_and_keeps_the_last() {
        let watch = named("$tsc-watch").unwrap();
        assert!(tells_ready(&watch) && !tells_ready(&named("$tsc").unwrap()));
        let start = "Starting compilation in watch mode...\na.ts(1,1): error TS1: One\n";
        assert!(!scan(&watch, &lines(start)).ready);
        let first = format!("{start}Found 1 error. Watching for file changes.\n");
        let one = scan(&watch, &lines(&first));
        assert!(one.ready && one.found.len() == 1);
        let fixed = format!("{first}File change detected. Starting incremental compilation...\n");
        let none = scan(&watch, &lines(&fixed));
        assert!(none.ready && none.found.is_empty());
    }

    #[test]
    fn what_is_found_is_bounded() {
        let many: Vec<String> = (0..MAX_FOUND * 2)
            .map(|i| format!("a.c:{i}:1: error: e{i}"))
            .collect();
        assert_eq!(scan(&named("$gcc").unwrap(), &many).found.len(), MAX_FOUND);
    }

    #[test]
    fn programs_have_their_matcher() {
        assert!(!for_program("C:\\Rust\\bin\\cargo.exe").is_empty());
        assert!(!for_program("./gradlew").is_empty());
        assert!(for_program("echo").is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn files_are_found_but_never_on_another_computer() {
        let base = Path::new("C:\\p");
        let at = |file: &str| resolve(file, base);
        assert_eq!(at("src/./a/../b.rs"), Some("C:\\p\\src\\b.rs".into()));
        assert_eq!(at("D:\\x\\b.rs"), Some("D:\\x\\b.rs".into()));
        assert_eq!(at("/C:/x/b.kt"), Some("C:\\x\\b.kt".into()));
        for far in [
            "\\\\evil\\share\\a.c",
            "//evil/share/a.c",
            "file:////evil/share/a.c",
            "\\\\?\\UNC\\evil\\share\\a.c",
            "\\\\.\\pipe\\x",
            "",
        ] {
            assert_eq!(at(far), None, "{far}");
        }
        let share = Path::new("\\\\work\\code\\p");
        assert!(resolve("a.c", share).is_some());
        assert!(resolve("\\\\other\\code\\a.c", share).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn files_are_found() {
        let at = |file: &str| resolve(file, Path::new("/p"));
        assert_eq!(at("src/./a/../b.rs"), Some("/p/src/b.rs".into()));
        assert_eq!(at("/x/b.rs"), Some("/x/b.rs".into()));
        assert_eq!(at(""), None);
    }
}
