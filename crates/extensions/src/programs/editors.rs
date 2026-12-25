//! Editors of their own that extensions bring for some files (`contributes.customEditors`),
//! read without running anything. The extension shows them in a web page of its own; the
//! editor picks them by the file's name (ADR-041).

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{list, word};

/// Most editors of one extension, and most patterns of one editor.
const MAX_EDITORS: usize = 50;
const MAX_PATTERNS: usize = 20;
/// Longest pattern: longer ones are no file names anyone writes.
const MAX_PATTERN: usize = 200;

/// What happens when one of its editors is wanted, before its kind.
pub const CUSTOM_EDITOR: &str = "onCustomEditor:";

/// An editor of an extension.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProgramEditor {
    /// The extension's name for this kind of editor (`viewType`).
    pub view_type: String,
    /// As the user sees it.
    pub name: String,
    /// The files it is for: globs of their names, or of their paths when they have a `/`.
    pub patterns: Vec<String>,
    /// It opens these files unless the user says otherwise (`priority: "default"`); if not,
    /// only when chosen.
    pub default: bool,
}

impl ProgramEditor {
    /// Whether it is for the file at `path`.
    pub fn fits(&self, path: &std::path::Path) -> bool {
        let shown = path.to_string_lossy();
        self.patterns
            .iter()
            .any(|pattern| fits_file(pattern, &shown))
    }
}

/// Whether the file at `path` fits `pattern`, as VS Code matches editors to files: a pattern
/// without a `/` against the file's name, one with a `/` against its whole path; letters in
/// either case.
pub fn fits_file(pattern: &str, path: &str) -> bool {
    let path = path.replace('\\', "/").to_lowercase();
    let pattern = pattern.to_lowercase();
    match pattern.contains('/') {
        true => super::fits(
            pattern.trim_start_matches('/'),
            path.trim_start_matches('/'),
        ),
        false => super::fits(&pattern, path.rsplit('/').next().unwrap_or_default()),
    }
}

/// Its editors, at most [`MAX_EDITORS`].
pub(super) fn read(manifest: &Value, tr: &impl Fn(&str, usize) -> String) -> Vec<ProgramEditor> {
    let mut editors: Vec<ProgramEditor> = Vec::new();
    for editor in list(manifest["contributes"].get("customEditors")) {
        if editors.len() >= MAX_EDITORS {
            break;
        }
        let Some(view_type) = word(editor.get("viewType")) else {
            continue;
        };
        if editors.iter().any(|known| known.view_type == view_type) {
            continue;
        }
        let patterns: Vec<String> = list(editor.get("selector"))
            .filter_map(|selector| word(selector.get("filenamePattern")))
            .filter(|pattern| pattern.len() <= MAX_PATTERN)
            .take(MAX_PATTERNS)
            .collect();
        // One for no file is chosen by nobody.
        if patterns.is_empty() {
            continue;
        }
        let name = tr(editor["displayName"].as_str().unwrap_or(&view_type), 100);
        editors.push(ProgramEditor {
            name: if name.is_empty() {
                view_type.clone()
            } else {
                name
            },
            default: editor["priority"].as_str() != Some("option"),
            view_type,
            patterns,
        });
    }
    editors
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::path::Path;

    #[test]
    fn editors_are_read_as_written_and_bounded() {
        let manifest = json!({ "contributes": { "customEditors": [
            { "viewType": "draw.io", "displayName": "%name%",
              "selector": [{ "filenamePattern": "*.drawio" }, { "filenamePattern": "**/*.dio" }] },
            { "viewType": "hex", "displayName": "Hex", "priority": "option",
              "selector": [{ "filenamePattern": "*" }] },
            // No files, no kind, or a kind twice: left out.
            { "viewType": "none", "selector": [] },
            { "displayName": "Nameless", "selector": [{ "filenamePattern": "*.x" }] },
            { "viewType": "hex", "selector": [{ "filenamePattern": "*.y" }] },
            { "viewType": "plain", "selector": { "filenamePattern": "*.plain" } },
            { "viewType": "long", "selector": [{ "filenamePattern": "x".repeat(MAX_PATTERN + 1) }] },
        ] } });
        let tr = |text: &str, _: usize| match text {
            "%name%" => "Draw.io".to_owned(),
            other => other.to_owned(),
        };
        let editors = read(&manifest, &tr);
        let kinds: Vec<&str> = editors.iter().map(|e| e.view_type.as_str()).collect();
        assert_eq!(kinds, ["draw.io", "hex", "plain"]);
        assert_eq!(editors[0].name, "Draw.io");
        assert!(editors[0].default && !editors[1].default);
        assert_eq!(editors[0].patterns, ["*.drawio", "**/*.dio"]);
        // A selector without the list around it is read too; its name is its kind.
        assert_eq!(editors[2].name, "plain");

        let many: Vec<Value> = (0..MAX_EDITORS + 5)
            .map(|n| json!({ "viewType": format!("k{n}"), "selector": [{ "filenamePattern": "*.k" }] }))
            .collect();
        let manifest = json!({ "contributes": { "customEditors": many } });
        assert_eq!(read(&manifest, &tr).len(), MAX_EDITORS);
    }

    #[test]
    fn files_are_matched_by_name_or_by_path() {
        assert!(fits_file("*.drawio", "C:\\work\\Plan.DrawIO"));
        assert!(fits_file("*.{png,jpg}", "/home/me/a.jpg"));
        assert!(!fits_file("*.drawio", "/home/me/drawio"));
        // With a slash: the whole path.
        assert!(fits_file("**/*.dio", "C:\\work\\deep\\a.dio"));
        assert!(fits_file("**/docs/*.md", "/repo/docs/a.md"));
        assert!(!fits_file("**/docs/*.md", "/repo/src/a.md"));
        assert!(fits_file("*", "/any/file"));
        let editor = ProgramEditor {
            view_type: "x".into(),
            name: "X".into(),
            patterns: vec!["*.svg".into()],
            default: true,
        };
        assert!(editor.fits(Path::new("/a/b.SVG")));
        assert!(!editor.fits(Path::new("/a/b.svgz")));
    }
}
