//! The file tools: read, list, find, search, edit and write.
//!
//! Reads go through the editor's own decoding (any encoding, byte-order mark and
//! line endings), and edits write them back the same way, atomically. An existing
//! file is changed only after the agent has read it, and only if nobody changed it
//! since (see [`Workspace::check_unchanged`]), so an agent never overwrites work it
//! has not seen.

use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::Ordering;

use agent_providers::ToolSpec;
use serde::Deserialize;
use serde_json::{Value, json};
use text::{Document, Rope};

use super::{Access, Change, Tool, ToolContext, ToolOutput, arguments};
use crate::workspace::Workspace;

/// Largest file read or written whole.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Lines returned by one read unless fewer are asked for.
const DEFAULT_READ_LINES: usize = 2000;
/// Longest line shown; longer ones are cut.
const MAX_LINE_CHARS: usize = 2000;
/// Entries listed from one folder.
const MAX_LIST_ENTRIES: usize = 1000;
/// Paths returned by one find.
const MAX_FOUND: usize = 1000;
/// Matches returned by one search, and from one file.
const MAX_MATCHES: usize = 500;
const MAX_MATCHES_PER_FILE: usize = 50;
/// How much of a file is checked for NUL bytes to recognize binary files.
const BINARY_SNIFF: usize = 8192;

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false,
        }),
    }
}

/// `path`'s bytes, if it is a file small enough to work with.
fn read_bytes(workspace: &Workspace, path: &Path) -> Result<Vec<u8>, String> {
    let shown = workspace.display(path);
    let meta = fs::metadata(path).map_err(|e| format!("{shown} cannot be read: {e}"))?;
    if !meta.is_file() {
        return Err(format!("{shown} is not a file."));
    }
    if meta.len() > MAX_FILE_BYTES {
        return Err(format!(
            "{shown} is {} MB, too large to work with whole; use grep to find what you need.",
            meta.len() / (1024 * 1024)
        ));
    }
    // Read with the limit too: the file may have grown since its size was looked at.
    let bytes = (text::read_at_most(path, MAX_FILE_BYTES))
        .map_err(|e| format!("{shown} cannot be read: {e}"))?
        .ok_or_else(|| format!("{shown} grew too large to work with whole."))?;
    if bytes[..bytes.len().min(BINARY_SNIFF)].contains(&0) {
        return Err(format!("{shown} is a binary file."));
    }
    Ok(bytes)
}

fn decode(workspace: &Workspace, path: &Path, bytes: &[u8]) -> Result<Document, String> {
    Document::from_bytes(bytes)
        .map_err(|e| format!("{} cannot be read: {e}", workspace.display(path)))
}

/// Number of lines in `rope` as people count them (a final line break does not
/// start another line).
/// "1 line", "2 lines".
fn lines_text(count: usize) -> String {
    if count == 1 {
        "1 line".to_owned()
    } else {
        format!("{count} lines")
    }
}

fn line_count(rope: &Rope) -> usize {
    let lines = rope.len_lines();
    if rope.len_chars() > 0 && rope.char(rope.len_chars() - 1) == '\n' {
        lines - 1
    } else {
        lines
    }
}

/// Writes `doc` to `path` and remembers what is now there.
fn save(workspace: &Workspace, path: &Path, doc: &mut Document) -> Result<(), String> {
    let shown = workspace.display(path);
    doc.save_to(path)
        .map_err(|e| format!("{shown} was not written: {e}"))?;
    match fs::read(path) {
        Ok(bytes) => workspace.remember(path, &bytes),
        Err(e) => return Err(format!("{shown} was written but cannot be read back: {e}")),
    }
    Ok(())
}

fn to_lf(text: &str) -> String {
    text.replace("\r\n", "\n")
}

// ------------------------------------------------------------------ read_file

pub struct ReadFile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadArgs {
    path: String,
    /// First line to read, from 1.
    offset: Option<usize>,
    limit: Option<usize>,
}

impl Tool for ReadFile {
    fn name(&self) -> &str {
        "read_file"
    }

    fn spec(&self) -> ToolSpec {
        spec(
            self.name(),
            "Read a text file in the workspace. Lines come numbered (number, tab, text). \
             Reads up to 2000 lines; use offset and limit for other parts of long files. \
             A file must be read before it is edited.",
            json!({
                "path": {"type": "string", "description": "Path relative to the workspace root."},
                "offset": {"type": "integer", "minimum": 1, "description": "First line to read (1 is the first line)."},
                "limit": {"type": "integer", "minimum": 1, "description": "Number of lines to read."},
            }),
            &["path"],
        )
    }

    fn access(&self) -> Access {
        Access::Read
    }

    fn describe(&self, input: &Value) -> String {
        format!("Read {}", str_arg(input, "path"))
    }

    fn run(&self, input: &Value, cx: &ToolContext) -> ToolOutput {
        let args: ReadArgs = match arguments(self.name(), input) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let ws = cx.workspace;
        let result = (|| -> Result<String, String> {
            let path = ws.resolve(&args.path)?;
            let bytes = read_bytes(ws, &path)?;
            let doc = decode(ws, &path, &bytes)?;
            ws.remember(&path, &bytes);
            let rope = &doc.rope;
            let total = line_count(rope);
            if total == 0 {
                return Ok(format!("{} is empty.", ws.display(&path)));
            }
            let first = args.offset.unwrap_or(1).max(1);
            if first > total {
                return Err(format!(
                    "{} has {total} lines; offset {first} is past the end.",
                    ws.display(&path)
                ));
            }
            let count = args
                .limit
                .unwrap_or(DEFAULT_READ_LINES)
                .clamp(1, DEFAULT_READ_LINES);
            let last = (first + count - 1).min(total);
            let mut out = String::new();
            for n in first..=last {
                let line = rope.line(n - 1);
                let len = line.len_chars()
                    - usize::from(n < total || rope.char(rope.len_chars() - 1) == '\n');
                let text: String = line.chars().take(len.min(MAX_LINE_CHARS)).collect();
                out.push_str(&format!("{n:>6}\t{text}"));
                if len > MAX_LINE_CHARS {
                    out.push_str(" … [line cut]");
                }
                out.push('\n');
            }
            if first > 1 || last < total {
                out.push_str(&format!("(lines {first}–{last} of {total})\n"));
            }
            Ok(out)
        })();
        result.map_or_else(ToolOutput::error, ToolOutput::ok)
    }
}

// ------------------------------------------------------------------ list_dir

pub struct ListDir;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListArgs {
    path: Option<String>,
}

impl Tool for ListDir {
    fn name(&self) -> &str {
        "list_dir"
    }

    fn spec(&self) -> ToolSpec {
        spec(
            self.name(),
            "List a folder in the workspace: folders first (ending in /), then files.",
            json!({"path": {"type": "string", "description": "Folder relative to the workspace root; the root if left out."}}),
            &[],
        )
    }

    fn access(&self) -> Access {
        Access::Read
    }

    fn describe(&self, input: &Value) -> String {
        format!("List {}", opt_str_arg(input, "path").unwrap_or("."))
    }

    fn run(&self, input: &Value, cx: &ToolContext) -> ToolOutput {
        let args: ListArgs = match arguments(self.name(), input) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let ws = cx.workspace;
        let result = (|| -> Result<String, String> {
            let path = ws.resolve(args.path.as_deref().unwrap_or("."))?;
            let shown = ws.display(&path);
            let entries =
                fs::read_dir(&path).map_err(|e| format!("{shown} cannot be listed: {e}"))?;
            let mut items: Vec<(bool, String)> = Vec::new();
            let mut more = false;
            for entry in entries.flatten() {
                if items.len() == MAX_LIST_ENTRIES {
                    more = true;
                    break;
                }
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                items.push((is_dir, entry.file_name().to_string_lossy().into_owned()));
            }
            items.sort_by(|a, b| {
                b.0.cmp(&a.0)
                    .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
            });
            if items.is_empty() {
                return Ok(format!("{shown} is empty."));
            }
            let mut out: String = items
                .iter()
                .map(|(dir, name)| {
                    if *dir {
                        format!("{name}/\n")
                    } else {
                        format!("{name}\n")
                    }
                })
                .collect();
            if more {
                out.push_str(&format!("(only the first {MAX_LIST_ENTRIES} entries)\n"));
            }
            Ok(out)
        })();
        result.map_or_else(ToolOutput::error, ToolOutput::ok)
    }
}

// ------------------------------------------------------------------ find_files

pub struct FindFiles;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FindArgs {
    pattern: String,
    path: Option<String>,
}

impl Tool for FindFiles {
    fn name(&self) -> &str {
        "find_files"
    }

    fn spec(&self) -> ToolSpec {
        spec(
            self.name(),
            "Find files by glob pattern (for example **/*.rs or src/**/test_*.py), skipping \
             files ignored by .gitignore. Returns paths relative to the workspace root.",
            json!({
                "pattern": {"type": "string", "description": "Glob pattern."},
                "path": {"type": "string", "description": "Folder to look in; the root if left out."},
            }),
            &["pattern"],
        )
    }

    fn access(&self) -> Access {
        Access::Read
    }

    fn describe(&self, input: &Value) -> String {
        format!(
            "Find files matching {} in {}",
            str_arg(input, "pattern"),
            opt_str_arg(input, "path").unwrap_or(".")
        )
    }

    fn run(&self, input: &Value, cx: &ToolContext) -> ToolOutput {
        let args: FindArgs = match arguments(self.name(), input) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let ws = cx.workspace;
        let result = (|| -> Result<String, String> {
            let dir = ws.resolve(args.path.as_deref().unwrap_or("."))?;
            let filter = search::path_filter(&dir, &args.pattern, "")?;
            let mut walk = ignore::WalkBuilder::new(&dir);
            walk.hidden(false)
                .follow_links(false)
                .require_git(false)
                .filter_entry(|e| e.file_name() != ".git");
            if let Some(filter) = filter {
                walk.overrides(filter);
            }
            let mut found = Vec::new();
            let mut more = false;
            for entry in walk.build().flatten() {
                if cx.cancel.load(Ordering::Relaxed) {
                    return Err("Cancelled.".to_string());
                }
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                if found.len() == MAX_FOUND {
                    more = true;
                    break;
                }
                found.push(ws.display(entry.path()));
            }
            found.sort();
            if found.is_empty() {
                return Ok(format!("No files match {}.", args.pattern));
            }
            let mut out = found.join("\n");
            out.push('\n');
            if more {
                out.push_str(&format!(
                    "(only the first {MAX_FOUND} files; narrow the pattern)\n"
                ));
            }
            Ok(out)
        })();
        result.map_or_else(ToolOutput::error, ToolOutput::ok)
    }
}

// ------------------------------------------------------------------ grep

pub struct Grep;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GrepArgs {
    pattern: String,
    path: Option<String>,
    include: Option<String>,
    case_sensitive: Option<bool>,
}

impl Tool for Grep {
    fn name(&self) -> &str {
        "grep"
    }

    fn spec(&self) -> ToolSpec {
        spec(
            self.name(),
            "Search file contents with a regular expression (Rust regex syntax), skipping \
             ignored and binary files. Returns path:line: text for each match.",
            json!({
                "pattern": {"type": "string", "description": "Regular expression."},
                "path": {"type": "string", "description": "Folder or file to search; the root if left out."},
                "include": {"type": "string", "description": "Only files matching these globs (comma-separated), for example *.rs,*.toml."},
                "case_sensitive": {"type": "boolean", "description": "Match case exactly (default: no)."},
            }),
            &["pattern"],
        )
    }

    fn access(&self) -> Access {
        Access::Read
    }

    fn describe(&self, input: &Value) -> String {
        format!(
            "Search for {} in {}",
            str_arg(input, "pattern"),
            opt_str_arg(input, "path").unwrap_or(".")
        )
    }

    fn run(&self, input: &Value, cx: &ToolContext) -> ToolOutput {
        let args: GrepArgs = match arguments(self.name(), input) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let ws = cx.workspace;
        let result = (|| -> Result<String, String> {
            let target = ws.resolve(args.path.as_deref().unwrap_or("."))?;
            let options = search::Options {
                case_sensitive: args.case_sensitive.unwrap_or(false),
                whole_word: false,
                regex: true,
            };
            let matcher = search::Matcher::new(&args.pattern, options)?;
            let filter = search::path_filter(&target, args.include.as_deref().unwrap_or(""), "")?;
            let limits = search::Limits {
                max_matches: MAX_MATCHES,
                max_matches_per_file: MAX_MATCHES_PER_FILE,
                max_file_size: MAX_FILE_BYTES,
            };
            let found = Mutex::new(Vec::new());
            let summary = search::search_folder(
                &target,
                &matcher,
                filter,
                &search::Buffers::new(),
                limits,
                cx.cancel,
                &|file| {
                    if let Ok(mut found) = found.lock() {
                        found.push(file);
                    }
                },
            );
            if summary.cancelled {
                return Err("Cancelled.".to_string());
            }
            let mut files = found.into_inner().unwrap_or_default();
            files.sort_by(|a, b| a.path.cmp(&b.path));
            let mut out = String::new();
            for file in &files {
                let shown = ws.display(&file.path);
                for m in &file.matches {
                    out.push_str(&format!(
                        "{shown}:{}: {}\n",
                        m.line + 1,
                        m.preview.trim_end()
                    ));
                }
            }
            if out.is_empty() {
                return Ok(format!("No matches for {}.", args.pattern));
            }
            if summary.truncated {
                out.push_str(&format!(
                    "(stopped at {MAX_MATCHES} matches, at most {MAX_MATCHES_PER_FILE} per file; narrow the search)\n"
                ));
            }
            Ok(out)
        })();
        result.map_or_else(ToolOutput::error, ToolOutput::ok)
    }
}

// ------------------------------------------------------------------ edit_file

pub struct EditFile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    path: String,
    old_text: String,
    new_text: String,
    replace_all: Option<bool>,
}

impl Tool for EditFile {
    fn name(&self) -> &str {
        "edit_file"
    }

    fn spec(&self) -> ToolSpec {
        spec(
            self.name(),
            "Replace exact text in a file you have read. old_text must match the file exactly \
             (indentation included) and appear once, unless replace_all is set. Keeps the \
             file's encoding and line endings.",
            json!({
                "path": {"type": "string", "description": "Path relative to the workspace root."},
                "old_text": {"type": "string", "description": "The exact text to replace."},
                "new_text": {"type": "string", "description": "The text to put in its place."},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence (default: no)."},
            }),
            &["path", "old_text", "new_text"],
        )
    }

    fn access(&self) -> Access {
        Access::Write
    }

    fn describe(&self, input: &Value) -> String {
        let all = input.get("replace_all").and_then(Value::as_bool) == Some(true);
        let all = if all { " (every occurrence)" } else { "" };
        format!("Edit {}{all}", str_arg(input, "path"))
    }

    fn change(&self, input: &Value, workspace: &Workspace) -> Option<Change> {
        let args: EditArgs = arguments(self.name(), input).ok()?;
        Some(Change {
            path: workspace.resolve_for_write(&args.path).ok()?,
            old: Some(to_lf(&args.old_text)),
            new: to_lf(&args.new_text),
        })
    }

    fn run(&self, input: &Value, cx: &ToolContext) -> ToolOutput {
        let args: EditArgs = match arguments(self.name(), input) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let ws = cx.workspace;
        let result = (|| -> Result<String, String> {
            let path = ws.resolve_for_write(&args.path)?;
            let shown = ws.display(&path);
            if path.symlink_metadata().is_err() {
                return Err(format!(
                    "{shown} does not exist; use write_file to create it."
                ));
            }
            let bytes = read_bytes(ws, &path)?;
            ws.check_unchanged(&path, &bytes)?;
            let mut doc = decode(ws, &path, &bytes)?;
            if doc.lossy {
                return Err(format!(
                    "{shown} has bytes that are not valid {}; changing it would damage them.",
                    doc.encoding.name()
                ));
            }
            let (old, new) = (to_lf(&args.old_text), to_lf(&args.new_text));
            if old.is_empty() {
                return Err("old_text is empty.".into());
            }
            if old == new {
                return Err("old_text and new_text are the same.".into());
            }
            let text = doc.rope.to_string();
            let Some(first) = text.find(&old) else {
                return Err(format!(
                    "old_text was not found in {shown}. It must match exactly, indentation \
                     included; read the file again to see its current text."
                ));
            };
            let count = text.matches(&old).count();
            let replace_all = args.replace_all.unwrap_or(false);
            if count > 1 && !replace_all {
                return Err(format!(
                    "old_text appears {count} times in {shown}. Include more surrounding lines \
                     to pick one, or set replace_all."
                ));
            }
            let edited = if replace_all {
                text.replace(&old, &new)
            } else {
                text.replacen(&old, &new, 1)
            };
            doc.rope = Rope::from_str(&edited);
            save(ws, &path, &mut doc)?;
            let line = text[..first].matches('\n').count() + 1;
            Ok(if count == 1 {
                format!("Edited {shown} at line {line}.")
            } else {
                format!("Edited {shown}: replaced {count} occurrences, the first at line {line}.")
            })
        })();
        result.map_or_else(ToolOutput::error, ToolOutput::ok)
    }
}

// ------------------------------------------------------------------ write_file

pub struct WriteFile;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteArgs {
    path: String,
    content: String,
}

impl Tool for WriteFile {
    fn name(&self) -> &str {
        "write_file"
    }

    fn spec(&self) -> ToolSpec {
        spec(
            self.name(),
            "Create a file, or replace all of a file you have read, with content. Folders it \
             needs are created. Prefer edit_file for changes to part of a file.",
            json!({
                "path": {"type": "string", "description": "Path relative to the workspace root."},
                "content": {"type": "string", "description": "The whole new content."},
            }),
            &["path", "content"],
        )
    }

    fn access(&self) -> Access {
        Access::Write
    }

    fn describe(&self, input: &Value) -> String {
        let lines = input
            .get("content")
            .and_then(Value::as_str)
            .map_or(0, |c| c.lines().count());
        format!("Write {} ({})", str_arg(input, "path"), lines_text(lines))
    }

    fn change(&self, input: &Value, workspace: &Workspace) -> Option<Change> {
        let args: WriteArgs = arguments(self.name(), input).ok()?;
        let path = workspace.resolve_for_write(&args.path).ok()?;
        let old = match path.symlink_metadata() {
            Ok(_) => {
                let bytes = read_bytes(workspace, &path).ok()?;
                let doc = decode(workspace, &path, &bytes).ok()?;
                Some(doc.rope.to_string())
            }
            Err(_) => None,
        };
        Some(Change {
            path,
            old,
            new: to_lf(&args.content),
        })
    }

    fn run(&self, input: &Value, cx: &ToolContext) -> ToolOutput {
        let args: WriteArgs = match arguments(self.name(), input) {
            Ok(a) => a,
            Err(e) => return e,
        };
        let ws = cx.workspace;
        let result = (|| -> Result<String, String> {
            if args.content.len() as u64 > MAX_FILE_BYTES {
                return Err("The content is larger than 8 MB.".to_string());
            }
            let path = ws.resolve_for_write(&args.path)?;
            let shown = ws.display(&path);
            let content = to_lf(&args.content);
            let lines = Rope::from_str(&content);
            let exists = path.symlink_metadata().is_ok();
            let mut doc = if exists {
                // Replaced whole: its encoding, byte-order mark and line endings stay.
                let bytes = read_bytes(ws, &path)?;
                ws.check_unchanged(&path, &bytes)?;
                decode(ws, &path, &bytes)?
            } else {
                fileops::create_file_at(ws.root(), &path)
                    .map_err(|e| format!("{shown} cannot be created: {e}"))?;
                Document::empty()
            };
            let count = line_count(&lines);
            doc.rope = lines;
            if let Err(e) = save(ws, &path, &mut doc) {
                if !exists {
                    // Do not leave the empty file behind.
                    let _ = fs::remove_file(&path);
                }
                return Err(e);
            }
            Ok(if exists {
                format!("Wrote {shown} ({}).", lines_text(count))
            } else {
                format!("Created {shown} ({}).", lines_text(count))
            })
        })();
        result.map_or_else(ToolOutput::error, ToolOutput::ok)
    }
}

fn str_arg<'a>(input: &'a Value, key: &str) -> &'a str {
    opt_str_arg(input, key).unwrap_or("?")
}

fn opt_str_arg<'a>(input: &'a Value, key: &str) -> Option<&'a str> {
    input.get(key).and_then(Value::as_str)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::workspace::tests::TempDir;

    fn call(tool: &dyn Tool, ws: &Workspace, input: Value) -> ToolOutput {
        let cancel = AtomicBool::new(false);
        tool.run(
            &input,
            &ToolContext {
                workspace: ws,
                cancel: &cancel,
            },
        )
    }

    fn setup(name: &str) -> (TempDir, Workspace) {
        let dir = TempDir::new(name);
        fs::create_dir_all(dir.0.join("src")).unwrap();
        fs::write(
            dir.0.join("src/main.rs"),
            "fn main() {\n    println!(\"hi\");\n}\n",
        )
        .unwrap();
        fs::write(
            dir.0.join("src/lib.rs"),
            "pub fn one() {}\npub fn two() {}\n",
        )
        .unwrap();
        fs::write(dir.0.join("crlf.txt"), b"one\r\ntwo\r\n").unwrap();
        fs::write(dir.0.join(".gitignore"), "target/\n").unwrap();
        fs::create_dir_all(dir.0.join("target")).unwrap();
        fs::write(dir.0.join("target/out.rs"), "fn built() {}\n").unwrap();
        let ws = Workspace::new(&dir.0).unwrap();
        (dir, ws)
    }

    #[test]
    fn files_are_read_with_line_numbers_and_ranges() {
        let (_dir, ws) = setup("read");
        let out = call(&ReadFile, &ws, json!({"path": "src/main.rs"}));
        assert!(!out.is_error);
        assert_eq!(
            out.content,
            "     1\tfn main() {\n     2\t    println!(\"hi\");\n     3\t}\n"
        );
        let out = call(
            &ReadFile,
            &ws,
            json!({"path": "src/main.rs", "offset": 2, "limit": 1}),
        );
        assert_eq!(
            out.content,
            "     2\t    println!(\"hi\");\n(lines 2–2 of 3)\n"
        );
        let out = call(&ReadFile, &ws, json!({"path": "src/main.rs", "offset": 9}));
        assert!(out.is_error && out.content.contains("past the end"));
        let out = call(&ReadFile, &ws, json!({"path": "src/main.rs", "bogus": 1}));
        assert!(out.is_error && out.content.contains("Invalid arguments"));
        let out = call(&ReadFile, &ws, json!({"path": "../x"}));
        assert!(out.is_error);
    }

    #[test]
    fn folders_are_listed_and_files_found_skipping_ignored_ones() {
        let (_dir, ws) = setup("list");
        let out = call(&ListDir, &ws, json!({}));
        assert_eq!(out.content, "src/\ntarget/\n.gitignore\ncrlf.txt\n");
        let out = call(&FindFiles, &ws, json!({"pattern": "*.rs"}));
        assert_eq!(out.content, "src/lib.rs\nsrc/main.rs\n");
        let out = call(&Grep, &ws, json!({"pattern": "fn (one|main)"}));
        assert_eq!(
            out.content,
            "src/lib.rs:1: pub fn one() {}\nsrc/main.rs:1: fn main() {\n"
        );
        let out = call(
            &Grep,
            &ws,
            json!({"pattern": "FN MAIN", "case_sensitive": true}),
        );
        assert_eq!(out.content, "No matches for FN MAIN.");
        let out = call(&Grep, &ws, json!({"pattern": "("}));
        assert!(out.is_error);
    }

    #[test]
    fn edits_need_a_read_first_and_keep_line_endings() {
        let (dir, ws) = setup("edit");
        let edit = json!({"path": "crlf.txt", "old_text": "two", "new_text": "2"});
        let out = call(&EditFile, &ws, edit.clone());
        assert!(out.is_error && out.content.contains("Read crlf.txt before"));

        call(&ReadFile, &ws, json!({"path": "crlf.txt"}));
        let out = call(&EditFile, &ws, edit);
        assert_eq!(out.content, "Edited crlf.txt at line 2.");
        assert_eq!(fs::read(dir.0.join("crlf.txt")).unwrap(), b"one\r\n2\r\n");

        // Changed by someone else since: refused until read again.
        fs::write(dir.0.join("crlf.txt"), b"one\r\nuser edit\r\n").unwrap();
        let out = call(
            &EditFile,
            &ws,
            json!({"path": "crlf.txt", "old_text": "one", "new_text": "1"}),
        );
        assert!(out.is_error && out.content.contains("changed since"));
        assert_eq!(
            fs::read(dir.0.join("crlf.txt")).unwrap(),
            b"one\r\nuser edit\r\n"
        );
    }

    #[test]
    fn a_change_is_known_before_it_is_made() {
        let (dir, ws) = setup("change");
        let write = |path: &str| WriteFile.change(&json!({"path": path, "content": "1\r\n2"}), &ws);
        let change = write("crlf.txt").unwrap();
        assert_eq!(change.old.as_deref(), Some("one\ntwo\n"));
        assert_eq!(change.new, "1\n2");
        assert_eq!(write("new.txt").unwrap().old, None);
        assert!(!dir.0.join("new.txt").exists());
        // Outside, or without all arguments: such a call fails, so there is nothing to show.
        assert_eq!(write("../out.txt"), None);
        assert_eq!(WriteFile.change(&json!({"path": "a"}), &ws), None);
        assert_eq!(ReadFile.change(&json!({"path": "crlf.txt"}), &ws), None);
    }

    #[test]
    fn edits_must_match_once_unless_all_are_replaced() {
        let (dir, ws) = setup("edit-match");
        call(&ReadFile, &ws, json!({"path": "src/lib.rs"}));
        let out = call(
            &EditFile,
            &ws,
            json!({"path": "src/lib.rs", "old_text": "pub fn", "new_text": "fn"}),
        );
        assert!(out.is_error && out.content.contains("appears 2 times"));
        let out = call(
            &EditFile,
            &ws,
            json!({"path": "src/lib.rs", "old_text": "nope", "new_text": "x"}),
        );
        assert!(out.is_error && out.content.contains("not found"));
        let out = call(
            &EditFile,
            &ws,
            json!({"path": "src/lib.rs", "old_text": "pub fn", "new_text": "fn", "replace_all": true}),
        );
        assert_eq!(
            out.content,
            "Edited src/lib.rs: replaced 2 occurrences, the first at line 1."
        );
        assert_eq!(
            fs::read_to_string(dir.0.join("src/lib.rs")).unwrap(),
            "fn one() {}\nfn two() {}\n"
        );
        // The agent's own write counts as read: a second edit needs no new read.
        let out = call(
            &EditFile,
            &ws,
            json!({"path": "src/lib.rs", "old_text": "two", "new_text": "three"}),
        );
        assert!(!out.is_error, "{}", out.content);
    }

    #[test]
    fn files_are_created_and_replaced_but_not_in_protected_folders() {
        let (dir, ws) = setup("write");
        let out = call(
            &WriteFile,
            &ws,
            json!({"path": "docs/new/notes.md", "content": "# Notes\r\nbody\n"}),
        );
        assert_eq!(out.content, "Created docs/new/notes.md (2 lines).");
        // New files get the platform's line endings, as in the editor.
        let eol = if cfg!(windows) { "\r\n" } else { "\n" };
        assert_eq!(
            fs::read_to_string(dir.0.join("docs/new/notes.md")).unwrap(),
            format!("# Notes{eol}body{eol}")
        );

        let out = call(
            &WriteFile,
            &ws,
            json!({"path": "crlf.txt", "content": "a\nb\n"}),
        );
        assert!(out.is_error && out.content.contains("Read crlf.txt before"));
        call(&ReadFile, &ws, json!({"path": "crlf.txt"}));
        let out = call(
            &WriteFile,
            &ws,
            json!({"path": "crlf.txt", "content": "a\nb\n"}),
        );
        assert_eq!(out.content, "Wrote crlf.txt (2 lines).");
        assert_eq!(fs::read(dir.0.join("crlf.txt")).unwrap(), b"a\r\nb\r\n");

        let out = call(
            &WriteFile,
            &ws,
            json!({"path": ".git/hooks/pre-commit", "content": "rm -rf /"}),
        );
        assert!(out.is_error);
        assert!(!dir.0.join(".git").exists());
        let out = call(
            &WriteFile,
            &ws,
            json!({"path": "../escape.txt", "content": "x"}),
        );
        assert!(out.is_error);
    }
}
