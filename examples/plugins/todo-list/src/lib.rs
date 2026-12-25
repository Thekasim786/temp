//! An example plugin for Knurl with two views in the side bar: the TODO notes of the
//! file in front, and those of the whole folder.
//!
//! The editor asks for the rows while a view is open: again when the file has rested after
//! a change, or when files of the folder have changed.

wit_bindgen::generate!({
    path: "../../../crates/plugin-host/wit",
    world: "plugin-with-views",
});

use knurl::plugin::views::{Click, Place};
use knurl::plugin::workspace::{list_folder, read_file};

const WORDS: [&str; 4] = ["TODO", "FIXME", "HACK", "BUG"];
/// Files that are read. A call may read 2000.
const MAX_FILES: usize = 1500;
const MAX_ROWS: usize = 4000;
const FOLDERS_LEFT_OUT: [&str; 6] = ["node_modules", "target", "dist", "build", "out", "vendor"];
const EXTENSIONS: &str = "c cc cpp cs css dart go h hpp html java js jsx kt lua md php py rb rs \
                          scala sh sql svelte swift toml ts tsx txt vue yaml yml zig";

struct TodoList;

impl Guest for TodoList {
    fn run(command: String, _: Input) -> Result<Output, String> {
        Err(format!("there is no command {command}"))
    }

    fn view(id: String, input: Option<Input>) -> Result<Vec<Row>, String> {
        match (id.as_str(), input) {
            ("file", Some(input)) => Ok(notes(&input.text, 0, None)),
            ("folder", _) => folder(),
            _ => Err(format!("there is no view {id}")),
        }
    }
}

/// A row for each note in `text`.
fn notes(text: &str, depth: u32, file: Option<&str>) -> Vec<Row> {
    let rows = text.lines().enumerate().filter_map(|(at, line)| {
        let (word, rest) = note(line)?;
        let line = at as u32 + 1;
        Some(Row {
            depth,
            label: match rest {
                "" => word.into(),
                rest => format!("{word}: {rest}"),
            },
            detail: Some(format!("line {line}")),
            icon: None,
            click: Some(Click::Open(Place {
                file: file.map(Into::into),
                line,
            })),
            open: false,
        })
    });
    rows.collect()
}

/// The word of a note and what follows it: `// TODO(me): this` is a note, `TODOS` is none.
fn note(line: &str) -> Option<(&'static str, &str)> {
    let (at, word) = WORDS
        .iter()
        .filter_map(|word| Some((line.find(word)?, *word)))
        .min()?;
    let joined = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    let rest = &line[at + word.len()..];
    if joined(line[..at].chars().next_back()) || joined(rest.chars().next()) {
        return None;
    }
    let rest = match rest.strip_prefix('(').and_then(|r| r.split_once(')')) {
        Some((_, after)) => after,
        None => rest,
    };
    Some((word, rest.trim_start_matches([':', '-', ' ']).trim_end()))
}

/// The notes of all files, below the file they are in.
fn folder() -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    let mut files = 0;
    // The first folder has to be readable: otherwise the user should know why it is empty.
    let mut left = vec![(String::new(), list_folder(".")?)];
    while let Some((folder, entries)) = left.pop() {
        let (folders, inside): (Vec<_>, Vec<_>) = entries.into_iter().partition(|e| e.folder);
        for entry in inside {
            let read = entry.name.rsplit_once('.').is_some_and(|(_, extension)| {
                EXTENSIONS.split_whitespace().any(|known| known == extension)
            });
            if !read {
                continue;
            }
            files += 1;
            if files > MAX_FILES || rows.len() > MAX_ROWS {
                return Ok(rows);
            }
            let path = format!("{folder}{}", entry.name);
            // One that is not text, or too large, has no notes.
            let found = notes(&read_file(&path).unwrap_or_default(), 1, Some(&path));
            if found.is_empty() {
                continue;
            }
            rows.push(Row {
                depth: 0,
                label: entry.name.clone(),
                detail: Some(format!("{} in {}", found.len(), place(&folder))),
                icon: Some(entry.name),
                click: None,
                open: true,
            });
            rows.extend(found);
        }
        // The last one first: they are taken from the end.
        for entry in folders.into_iter().rev() {
            if entry.name.starts_with('.') || FOLDERS_LEFT_OUT.contains(&entry.name.as_str()) {
                continue;
            }
            let path = format!("{folder}{}", entry.name);
            if let Ok(entries) = list_folder(&path) {
                left.push((format!("{path}/"), entries));
            }
        }
    }
    Ok(rows)
}

fn place(folder: &str) -> &str {
    match folder {
        "" => "the folder itself",
        folder => folder.trim_end_matches('/'),
    }
}

export!(TodoList);
