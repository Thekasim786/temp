//! Breakpoints kept between runs, in `breakpoints.json` in the configuration folder,
//! keyed by each file's absolute path.
//!
//! It is our own state file, but it is still read as untrusted input: bounded in size
//! and count, lines and texts cleaned, anything malformed skipped.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use editor::{Breakpoint, MAX_BREAKPOINTS_PER_FILE};
use serde::{Deserialize, Serialize};

/// Most files whose breakpoints are kept.
pub const MAX_FILES: usize = 2000;
/// Largest breakpoints.json read.
const MAX_BYTES: u64 = 8 * 1024 * 1024;
/// Lines past this are not believed (a file is never that long in practice).
const MAX_LINE: usize = 100_000_000;

pub fn path() -> Option<PathBuf> {
    settings::config_dir().map(|d| d.join("breakpoints.json"))
}

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    version: u32,
    files: BTreeMap<String, Vec<SavedBreakpoint>>,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct SavedBreakpoint {
    /// 1-based, as people read it.
    line: usize,
    #[serde(default = "yes")]
    enabled: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hit_condition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    log_message: Option<String>,
}

fn yes() -> bool {
    true
}

/// Reads the saved breakpoints; a missing, oversized or unreadable file gives none.
pub fn load() -> HashMap<PathBuf, Vec<Breakpoint>> {
    let Some(path) = path() else {
        return HashMap::new();
    };
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > MAX_BYTES) {
        return HashMap::new();
    }
    settings::read_config_file(&path)
        .ok()
        .map(|text| from_text(&text))
        .unwrap_or_default()
}

/// Saves what changed since `before` (as last read or saved), leaving the breakpoints
/// other windows set in other files as they are.
pub fn save(
    before: &HashMap<PathBuf, Vec<Breakpoint>>,
    files: &HashMap<PathBuf, Vec<Breakpoint>>,
) -> anyhow::Result<()> {
    let Some(path) = path() else {
        return Ok(());
    };
    settings::edit_config_file(&path, |text| {
        let mut saved = from_text(text);
        merge(&mut saved, before, files);
        Ok(to_text(&saved))
    })
}

fn merge(
    saved: &mut HashMap<PathBuf, Vec<Breakpoint>>,
    before: &HashMap<PathBuf, Vec<Breakpoint>>,
    files: &HashMap<PathBuf, Vec<Breakpoint>>,
) {
    let none = Vec::new();
    for path in before.keys().chain(files.keys()) {
        let now = files.get(path).unwrap_or(&none);
        if now != before.get(path).unwrap_or(&none) {
            saved.insert(path.clone(), now.clone());
        }
    }
}

pub fn to_text(files: &HashMap<PathBuf, Vec<Breakpoint>>) -> String {
    let mut saved = Saved {
        version: 1,
        files: BTreeMap::new(),
    };
    for (path, list) in files {
        if list.is_empty() || saved.files.len() == MAX_FILES {
            continue;
        }
        let list = list
            .iter()
            .take(MAX_BREAKPOINTS_PER_FILE)
            .map(|b| SavedBreakpoint {
                line: b.line + 1,
                enabled: b.enabled,
                condition: b.condition.clone(),
                hit_condition: b.hit_condition.clone(),
                log_message: b.log_message.clone(),
            })
            .collect();
        saved
            .files
            .insert(path.to_string_lossy().into_owned(), list);
    }
    serde_json::to_string_pretty(&saved).unwrap_or_else(|_| "{}".into()) + "\n"
}

pub fn from_text(text: &str) -> HashMap<PathBuf, Vec<Breakpoint>> {
    let Ok(saved) = serde_json::from_str::<Saved>(text) else {
        return HashMap::new();
    };
    let mut files = HashMap::new();
    for (path, list) in saved.files.into_iter().take(MAX_FILES) {
        let path = PathBuf::from(path);
        if !path.is_absolute() || list.is_empty() {
            continue;
        }
        let mut list: Vec<Breakpoint> = list
            .into_iter()
            .take(MAX_BREAKPOINTS_PER_FILE)
            .filter(|b| (1..=MAX_LINE).contains(&b.line))
            .map(|b| Breakpoint {
                line: b.line - 1,
                enabled: b.enabled,
                condition: b.condition,
                hit_condition: b.hit_condition,
                log_message: b.log_message,
                verified: None,
            })
            .collect();
        // The file's length is not known here: lines are checked when it opens.
        editor::normalize_breakpoints(&mut list, MAX_LINE);
        if !list.is_empty() {
            files.insert(text::normalize_path(Path::new(&path)), list);
        }
    }
    files
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_keeps_what_other_windows_saved() {
        let file = |name: &str| std::env::temp_dir().join(name);
        let at = |line| vec![Breakpoint::new(line)];
        let before = HashMap::from([(file("a"), at(1)), (file("b"), at(2))]);
        // This window moved the one in a and removed b's.
        let now = HashMap::from([(file("a"), at(5)), (file("b"), Vec::new())]);
        // Another one added c.
        let mut saved = before.clone();
        saved.insert(file("c"), at(3));
        merge(&mut saved, &before, &now);
        assert_eq!(saved[&file("a")], at(5));
        assert!(saved[&file("b")].is_empty());
        assert_eq!(saved[&file("c")], at(3));
        // Unchanged here: theirs stays.
        saved.insert(file("a"), at(9));
        merge(&mut saved, &now, &now);
        assert_eq!(saved[&file("a")], at(9));
    }

    #[test]
    fn breakpoints_round_trip_and_bad_entries_are_dropped() {
        let file = std::env::temp_dir().join("a.py");
        let mut files = HashMap::new();
        files.insert(
            file.clone(),
            vec![
                Breakpoint::new(0),
                Breakpoint {
                    enabled: false,
                    condition: Some("x > 1".into()),
                    log_message: Some("x is {x}".into()),
                    verified: Some(true),
                    ..Breakpoint::new(9)
                },
            ],
        );
        files.insert(std::env::temp_dir().join("empty.py"), Vec::new());
        let text = to_text(&files);
        assert!(text.contains("\"line\": 10") && !text.contains("empty.py"));
        let back = from_text(&text);
        assert_eq!(back.len(), 1);
        let list = &back[&text::normalize_path(&file)];
        assert_eq!(list.len(), 2);
        assert_eq!(list[1].line, 9);
        assert!(!list[1].enabled);
        assert_eq!(list[1].condition.as_deref(), Some("x > 1"));
        // What the debugger said is not kept.
        assert_eq!(list[1].verified, None);

        let odd = r#"{"version": 1, "files": {
            "relative.py": [{"line": 1}],
            "/abs/b.py": [{"line": 0}, {"line": 3}, {"line": 3}, {"line": 2, "condition": " "}]
        }}"#;
        let back = from_text(odd);
        if cfg!(unix) {
            let list = &back[Path::new("/abs/b.py")];
            assert_eq!(list.iter().map(|b| b.line).collect::<Vec<_>>(), [1, 2]);
            assert_eq!(list[0].condition, None);
        }
        assert!(!back.keys().any(|p| p.ends_with("relative.py")));
        assert!(from_text("not json").is_empty());
    }
}
