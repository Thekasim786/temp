//! Formatting with Prettier, for the web languages it supports.
//!
//! Prettier is used when `editor.defaultFormatter` names it (`"prettier"`, or the VS
//! Code extension's id `"esbenp.prettier-vscode"`, so copied settings keep working),
//! globally or in a `"[language]"` block, and for a file no language server can format.
//!
//! The project's own Prettier (`node_modules/prettier`, nearest the file) wins over a
//! global install, as in VS Code. It is started as `node <prettier's script>`: the
//! `.cmd` launchers npm makes on Windows go through cmd.exe, which would read a file
//! name as part of a command line. Prettier loads the project's configuration and
//! plugins, which are code, so it only runs in a trusted folder (checked by the
//! caller). It gets the editor's text on standard input, never the file on disk, and
//! has a time limit and an output limit; its answer becomes the few line edits that
//! turn the text into it, so cursors and undo behave as with any formatter.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use gpui::BackgroundExecutor;
use serde_json::Value;
use text::ops::Edit;
use text::{Rope, line_diff};

use crate::child_process::{Unfinished, run_to_end};

/// The setting that chooses the formatter.
pub(crate) const DEFAULT_FORMATTER: &str = "editor.defaultFormatter";
/// How long Prettier may take before it is stopped.
pub(crate) const TIME_LIMIT: Duration = Duration::from_secs(10);
/// Documents larger than this are not sent.
const MAX_INPUT_BYTES: usize = 16 * 1024 * 1024;
/// package.json files larger than this are not read.
const MAX_PACKAGE_JSON: u64 = 1024 * 1024;
/// Folders looked through for `node_modules`.
const MAX_DEPTH: usize = 64;
/// Lines of Prettier's error output kept for the message.
const MAX_ERROR_CHARS: usize = 600;

/// The language id (VS Code's) of a file Prettier formats, from its extension.
pub(crate) fn language_id(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    Some(match ext.as_str() {
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "json" | "json5" => "json",
        "jsonc" => "jsonc",
        "css" => "css",
        "scss" => "scss",
        "less" => "less",
        "html" | "htm" => "html",
        "vue" => "vue",
        "md" | "markdown" => "markdown",
        "mdx" => "mdx",
        "yaml" | "yml" => "yaml",
        "graphql" | "gql" => "graphql",
        "hbs" | "handlebars" => "handlebars",
        _ => return None,
    })
}

/// Whether an `editor.defaultFormatter` value names Prettier.
pub(crate) fn is_prettier(value: Option<&Value>) -> bool {
    matches!(
        value.and_then(Value::as_str),
        Some("prettier" | "esbenp.prettier-vscode")
    )
}

/// The Prettier to run.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Found {
    pub node: PathBuf,
    /// Prettier's command-line script (its package's `bin`).
    pub script: PathBuf,
}

/// Finds Prettier for `file`: the nearest `node_modules/prettier` from the file's
/// folder up to `workspace` (or the top), then a global install. Touches the disk.
pub(crate) fn find(file: &Path, workspace: Option<&Path>) -> Result<Found, String> {
    let node = procs::find_program("node")
        .filter(|n| !is_batch_file(n))
        .ok_or("Prettier needs Node.js, which was not found on PATH.")?;
    let mut dir = file.parent();
    for _ in 0..MAX_DEPTH {
        let Some(d) = dir else { break };
        if let Some(script) = script_in(&d.join("node_modules").join("prettier")) {
            return Ok(Found { node, script });
        }
        if Some(d) == workspace {
            break;
        }
        dir = d.parent();
    }
    global_packages(&node)
        .into_iter()
        .find_map(|dir| script_in(&dir.join("prettier")))
        .map(|script| Found {
            node: node.clone(),
            script,
        })
        .ok_or_else(|| {
            "Prettier was not found: install it in the project (npm install --save-dev \
             prettier) or globally (npm install --global prettier)."
                .into()
        })
}

/// Where npm puts global packages: next to Node on Windows (and in the user's npm
/// folder), under `lib` beside Node's `bin` folder elsewhere.
fn global_packages(node: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    // The real program, not a link to it (Homebrew, nvm).
    let node = node.canonicalize().unwrap_or_else(|_| node.to_path_buf());
    if let Some(bin) = node.parent() {
        if cfg!(windows) {
            dirs.push(bin.join("node_modules"));
        } else if let Some(prefix) = bin.parent() {
            dirs.push(prefix.join("lib").join("node_modules"));
        }
    }
    if cfg!(windows)
        && let Some(roaming) = dirs::data_dir()
    {
        dirs.push(roaming.join("npm").join("node_modules"));
    }
    dirs
}

/// Prettier's script in package folder `package`, from its package.json `bin`,
/// checked to stay inside the package.
fn script_in(package: &Path) -> Option<PathBuf> {
    let manifest = package.join("package.json");
    let meta = manifest.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_PACKAGE_JSON {
        return None;
    }
    let bytes = text::read_at_most(&manifest, MAX_PACKAGE_JSON).ok()??;
    let json: Value = serde_json::from_slice(&bytes).ok()?;
    if json.get("name").and_then(Value::as_str) != Some("prettier") {
        return None;
    }
    let bin = match json.get("bin")? {
        Value::String(path) => path.as_str(),
        Value::Object(map) => map.get("prettier")?.as_str()?,
        _ => return None,
    };
    let root = package.canonicalize().ok()?;
    let script = root.join(bin).canonicalize().ok()?;
    // Node cannot load a script from a verbatim path (the `\\?\` kind).
    (script.starts_with(&root) && script.is_file()).then(|| text::normalize_path(&script))
}

fn is_batch_file(path: &Path) -> bool {
    cfg!(windows)
        && path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| e.eq_ignore_ascii_case("cmd") || e.eq_ignore_ascii_case("bat"))
}

/// Runs Prettier on `text` as if it were the file at `path` (for its parser and
/// configuration), optionally only `range` (chars), and returns the formatted text
/// with "\n" line endings. Gives up after `limit`. Polls without blocking a thread, so
/// dropping the future stops Prettier.
pub(crate) async fn format(
    executor: BackgroundExecutor,
    found: Found,
    path: PathBuf,
    text: String,
    range: Option<Range<usize>>,
    limit: Duration,
) -> Result<String, String> {
    if text.len() > MAX_INPUT_BYTES {
        return Err("The file is too large for Prettier (16 MB at most).".into());
    }
    let mut command = Command::new(&found.node);
    command
        .arg(&found.script)
        .arg("--stdin-filepath")
        .arg(&path);
    if let Some(range) = &range {
        // Prettier counts in UTF-16 units, as JavaScript strings do.
        let (start, end) = utf16_range(&text, range.clone());
        command
            .arg("--range-start")
            .arg(start.to_string())
            .arg("--range-end")
            .arg(end.to_string());
    }
    if let Some(dir) = path.parent().filter(|d| d.is_dir()) {
        command.current_dir(dir);
    }
    // Room for the formatted text, which may grow (but not without bound).
    let max_output = (text.len() * 2 + (1 << 20)).min(4 * MAX_INPUT_BYTES) as u64;
    let done = run_to_end(executor, command, text.into_bytes(), max_output, limit)
        .await
        .map_err(|e| match e {
            Unfinished::TooSlow => format!(
                "Prettier did not finish within {} s and was stopped.",
                limit.as_secs()
            ),
            Unfinished::Failed(e) => format!("Prettier could not be run: {e}"),
        })?;
    if !done.status.success() {
        return Err(error_message(&done.errors));
    }
    if done.overflow {
        return Err("Prettier's output was larger than expected; nothing was changed.".into());
    }
    let output = String::from_utf8(done.output)
        .map_err(|_| "Prettier's output was not UTF-8.".to_string())?;
    Ok(if output.contains('\r') {
        output.replace("\r\n", "\n")
    } else {
        output
    })
}

/// Prettier's error, cleaned: its first lines, without colors or control characters.
fn error_message(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let mut message = String::new();
    let mut in_escape = false;
    for c in text.chars() {
        if c == '\x1b' {
            in_escape = true;
        } else if in_escape {
            in_escape = !c.is_ascii_alphabetic();
        } else if c == '\n' {
            message.push(' ');
        } else if !c.is_control() {
            message.push(c);
        }
        if message.len() >= MAX_ERROR_CHARS {
            break;
        }
    }
    let message = message.split_whitespace().collect::<Vec<_>>().join(" ");
    if message.is_empty() {
        "Prettier failed without saying why.".into()
    } else {
        format!("Prettier: {message}")
    }
}

/// A char range as UTF-16 offsets.
fn utf16_range(text: &str, range: Range<usize>) -> (usize, usize) {
    let mut units = 0;
    let (mut start, mut end) = (None, None);
    for (i, c) in text.chars().enumerate() {
        if i == range.start {
            start = Some(units);
        }
        if i == range.end {
            end = Some(units);
            break;
        }
        units += c.len_utf16();
    }
    let start = start.unwrap_or(units);
    (start, end.unwrap_or(units).max(start))
}

/// The edits (char ranges in `current`) that turn it into `formatted`: one per changed
/// group of lines, or a single whole replacement when the texts are too large to
/// compare line by line.
pub(crate) fn edits(current: &Rope, formatted: &str) -> Vec<Edit> {
    match line_diff::line_changes(formatted, current) {
        Some(changes) => changes
            .into_iter()
            .map(|c| Edit::new(c.range, line_diff::lines_text(formatted, c.base)))
            .collect(),
        None => vec![Edit::new(0..current.len_chars(), formatted)],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(text: &str, edits: &[Edit]) -> String {
        let mut chars: Vec<char> = text.chars().collect();
        for e in edits.iter().rev() {
            chars.splice(e.range.clone(), e.text.chars());
        }
        chars.into_iter().collect()
    }

    #[test]
    fn edits_turn_the_text_into_the_formatted_one() {
        let cases = [
            ("a\nb\nc\n", "a\nb\nc\n"),
            ("const x={a:1}\nlet y\n", "const x = { a: 1 };\nlet y;\n"),
            ("a\nb", "a\nb\n"),
            ("a\n\n\n\nb\n", "a\n\nb\n"),
            ("", "x\n"),
            ("x\n", ""),
            ("é = 1\nñ=2\n", "é = 1\nñ = 2\n"),
            ("1\n2\n3\n4\n5\n", "0\n1\n2\n3b\n4\n5\n6\n"),
        ];
        for (before, after) in cases {
            let rope = Rope::from_str(before);
            let edits = edits(&rope, after);
            assert_eq!(apply(before, &edits), after, "{before:?} -> {after:?}");
            // Sorted and apart, as the editor requires.
            assert!(edits.windows(2).all(|w| w[0].range.end <= w[1].range.start));
        }
        // Unchanged lines are left alone: only the middle line is touched.
        let edits = edits(&Rope::from_str("a\nb=1\nc\n"), "a\nb = 1\nc\n");
        assert_eq!(edits.len(), 1);
        assert_eq!(edits[0].range, 2..6);
    }

    #[test]
    fn languages_and_settings() {
        assert_eq!(language_id(Path::new("App.TSX")), Some("typescriptreact"));
        assert_eq!(language_id(Path::new("a.rs")), None);
        assert!(is_prettier(Some(&Value::from("esbenp.prettier-vscode"))));
        assert!(is_prettier(Some(&Value::from("prettier"))));
        assert!(!is_prettier(Some(&Value::from("rust-lang.rust-analyzer"))));
        assert!(!is_prettier(None));
    }

    #[test]
    fn ranges_are_counted_in_utf16() {
        // "😀" is one char but two UTF-16 units.
        assert_eq!(utf16_range("a😀bc", 2..4), (3, 5));
        assert_eq!(utf16_range("ab", 1..9), (1, 2));
    }

    #[test]
    fn errors_are_one_clean_line() {
        let raw =
            b"\x1b[31m[error]\x1b[39m a.ts: SyntaxError: ';' expected. (1:9)\n\x07> 1 | let x = \n";
        assert_eq!(
            error_message(raw),
            "Prettier: [error] a.ts: SyntaxError: ';' expected. (1:9) > 1 | let x ="
        );
        assert_eq!(error_message(b""), "Prettier failed without saying why.");
    }

    #[test]
    fn the_script_must_be_inside_its_package() {
        let dir = std::env::temp_dir().join(format!("knurl-prettier-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let package = dir.join("node_modules").join("prettier");
        std::fs::create_dir_all(package.join("bin")).unwrap();
        std::fs::write(package.join("bin").join("prettier.cjs"), "").unwrap();
        std::fs::write(dir.join("evil.js"), "").unwrap();
        let manifest = |bin: Value| {
            let json = serde_json::json!({ "name": "prettier", "bin": bin });
            std::fs::write(package.join("package.json"), json.to_string()).unwrap();
        };
        manifest(Value::from("./bin/prettier.cjs"));
        let script = script_in(&package).unwrap();
        assert!(script.ends_with("prettier.cjs"));
        assert!(!script.to_string_lossy().starts_with(r"\\?\"));
        manifest(serde_json::json!({ "prettier": "bin/prettier.cjs" }));
        assert!(script_in(&package).is_some());
        manifest(Value::from("../../evil.js"));
        assert_eq!(script_in(&package), None);
        manifest(Value::from("./bin/missing.cjs"));
        assert_eq!(script_in(&package), None);
        // Some other package under that name.
        std::fs::write(
            package.join("package.json"),
            r#"{"name":"x","bin":"bin/prettier.cjs"}"#,
        )
        .unwrap();
        assert_eq!(script_in(&package), None);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
