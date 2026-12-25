//! Claude Code's tools described for the editor: a title, a kind, the files they touch
//! and the changes they make, from the tool's name and input.
//!
//! The input comes from the model and is untrusted: only fields of the expected type
//! are used, long values are cut, and a tool this module does not know is still shown
//! (by name, with its input).

use std::path::{Component, Path, PathBuf};

use acp::types::{
    ContentBlock, PlanEntry, PlanPriority, PlanStatus, ToolCallContent, ToolCallLocation, ToolKind,
};
use serde_json::Value;

/// Longest text of a file change kept for its preview.
const MAX_CHANGE_TEXT: usize = 256 * 1024;
/// Longest other text kept (a command, a prompt, a tool's input).
const MAX_TEXT: usize = 16 * 1024;
/// Edits of one multi-edit shown.
const MAX_EDITS: usize = 16;
/// Items of one to-do list shown.
const MAX_TODOS: usize = 64;
/// Longest title part taken from the input (a path, a pattern, a URL).
const MAX_TITLE_PART: usize = 300;

/// A tool call as the editor shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Described {
    pub title: String,
    pub kind: ToolKind,
    pub content: Vec<ToolCallContent>,
    pub locations: Vec<ToolCallLocation>,
    /// A file the tool changes, if any, for warning about changes outside the folder.
    pub changes: Option<PathBuf>,
}

/// Describes tool `name` called with `input`. Paths inside `root` are shown relative
/// to it.
pub fn describe(name: &str, input: &Value, root: &Path) -> Described {
    let text = |key: &str| input.get(key).and_then(Value::as_str);
    let shown = |path: &str| shown_path(path, root);
    let mut d = Described {
        title: name.into(),
        kind: ToolKind::Other,
        content: Vec::new(),
        locations: Vec::new(),
        changes: None,
    };
    match name {
        "Read" => {
            d.kind = ToolKind::Read;
            if let Some(path) = text("file_path") {
                d.title = format!("Read {}", shown(path));
                let line = input
                    .get("offset")
                    .and_then(Value::as_u64)
                    .and_then(|l| u32::try_from(l).ok());
                d.locations.push(location(path, line));
            }
        }
        "Write" => {
            d.kind = ToolKind::Edit;
            if let Some(path) = text("file_path") {
                d.title = format!("Write {}", shown(path));
                d.locations.push(location(path, None));
                d.changes = Some(PathBuf::from(path));
                if let Some(content) = text("content") {
                    d.content.push(change(path, None, content));
                }
            }
        }
        "Edit" => {
            d.kind = ToolKind::Edit;
            if let Some(path) = text("file_path") {
                d.title = format!("Edit {}", shown(path));
                d.locations.push(location(path, None));
                d.changes = Some(PathBuf::from(path));
                if let (Some(old), Some(new)) = (text("old_string"), text("new_string")) {
                    d.content.push(change(path, Some(old), new));
                }
            }
        }
        "MultiEdit" => {
            d.kind = ToolKind::Edit;
            if let Some(path) = text("file_path") {
                d.title = format!("Edit {}", shown(path));
                d.locations.push(location(path, None));
                d.changes = Some(PathBuf::from(path));
                let edits = input.get("edits").and_then(Value::as_array);
                for edit in edits.into_iter().flatten().take(MAX_EDITS) {
                    let old = edit.get("old_string").and_then(Value::as_str);
                    let new = edit.get("new_string").and_then(Value::as_str);
                    if let (Some(old), Some(new)) = (old, new) {
                        d.content.push(change(path, Some(old), new));
                    }
                }
            }
        }
        "NotebookEdit" => {
            d.kind = ToolKind::Edit;
            if let Some(path) = text("notebook_path") {
                d.title = format!("Edit notebook {}", shown(path));
                d.locations.push(location(path, None));
                d.changes = Some(PathBuf::from(path));
            }
            if let Some(source) = text("new_source") {
                d.content.push(plain(source));
            }
        }
        "Bash" | "PowerShell" => {
            d.kind = ToolKind::Execute;
            if let Some(command) = text("command") {
                // The command itself, not the model's description of it, is what the
                // user approves.
                d.title = format!("Run {}", one_line(command));
                let mut shown = String::new();
                if let Some(description) = text("description") {
                    shown.push_str(description);
                    shown.push_str("\n\n");
                }
                shown.push_str(command);
                d.content.push(plain(&shown));
            }
        }
        "Glob" => {
            d.kind = ToolKind::Search;
            if let Some(pattern) = text("pattern") {
                d.title = format!("Find files matching {}", one_line(pattern));
                if let Some(path) = text("path") {
                    d.title.push_str(&format!(" in {}", shown(path)));
                }
            }
        }
        "Grep" => {
            d.kind = ToolKind::Search;
            if let Some(pattern) = text("pattern") {
                d.title = format!("Search for {}", one_line(pattern));
                if let Some(path) = text("path") {
                    d.title.push_str(&format!(" in {}", shown(path)));
                }
            }
        }
        "WebFetch" => {
            d.kind = ToolKind::Fetch;
            if let Some(url) = text("url") {
                d.title = format!("Fetch {}", one_line(url));
            }
            if let Some(prompt) = text("prompt") {
                d.content.push(plain(prompt));
            }
        }
        "WebSearch" => {
            d.kind = ToolKind::Fetch;
            if let Some(query) = text("query") {
                d.title = format!("Search the web for {}", one_line(query));
            }
        }
        "Task" | "Agent" => {
            d.kind = ToolKind::Think;
            d.title = match text("description") {
                Some(description) => format!("Subagent: {}", one_line(description)),
                None => "Subagent".into(),
            };
            if let Some(prompt) = text("prompt") {
                d.content.push(plain(prompt));
            }
        }
        "ExitPlanMode" => {
            d.kind = ToolKind::SwitchMode;
            d.title = "Leave plan mode and start working".into();
            if let Some(plan) = text("plan") {
                d.content.push(plain(plan));
            }
        }
        "EnterPlanMode" => {
            d.kind = ToolKind::SwitchMode;
            d.title = "Switch to plan mode".into();
        }
        _ => {
            d.title = match name.strip_prefix("mcp__").and_then(|r| r.split_once("__")) {
                Some((server, tool)) => format!("{server}: {tool}"),
                None => name.into(),
            };
            if input.as_object().is_some_and(|o| !o.is_empty()) {
                let json = serde_json::to_string_pretty(input).unwrap_or_default();
                d.content.push(plain(&json));
            }
        }
    }
    d
}

/// The to-do list of a `TodoWrite` call, as a plan.
pub fn plan(input: &Value) -> Option<Vec<PlanEntry>> {
    let todos = input.get("todos")?.as_array()?;
    Some(
        todos
            .iter()
            .take(MAX_TODOS)
            .filter_map(|todo| {
                let content = todo.get("content")?.as_str()?;
                let status = match todo.get("status").and_then(Value::as_str) {
                    Some("completed") => PlanStatus::Completed,
                    Some("in_progress") => PlanStatus::InProgress,
                    _ => PlanStatus::Pending,
                };
                Some(PlanEntry {
                    content: cut(content, MAX_TITLE_PART).into(),
                    priority: PlanPriority::Medium,
                    status,
                })
            })
            .collect(),
    )
}

/// Whether `path` is inside `root`, judged on the path's text alone (no disk access,
/// so it is cheap enough for the UI thread). `..` is resolved; on Windows letters are
/// compared without case. Used for warnings, not as a security boundary: Claude Code
/// applies its own rules to the files it touches.
pub fn inside(path: &Path, root: &Path) -> bool {
    relative(path, root).is_some()
}

fn relative(path: &Path, root: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    let path = normalize(path);
    let root = normalize(root);
    let mut rest = path.iter();
    for want in root.iter() {
        let got = rest.next()?;
        let same = if cfg!(windows) {
            got.to_string_lossy()
                .eq_ignore_ascii_case(&want.to_string_lossy())
        } else {
            got == want
        };
        if !same {
            return None;
        }
    }
    Some(rest.collect())
}

/// `.` and `..` resolved on the text of the path.
fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn shown_path(path: &str, root: &Path) -> String {
    let shown = match relative(Path::new(path), root) {
        Some(rel) if !rel.as_os_str().is_empty() => rel.to_string_lossy().into_owned(),
        _ => path.to_string(),
    };
    one_line(&shown)
}

fn location(path: &str, line: Option<u32>) -> ToolCallLocation {
    ToolCallLocation {
        path: PathBuf::from(path),
        line,
    }
}

fn change(path: &str, old: Option<&str>, new: &str) -> ToolCallContent {
    ToolCallContent::Diff {
        path: PathBuf::from(path),
        old_text: old.map(|o| cut(o, MAX_CHANGE_TEXT).into()),
        new_text: cut(new, MAX_CHANGE_TEXT).into(),
    }
}

pub(crate) fn plain(text: &str) -> ToolCallContent {
    ToolCallContent::Content {
        content: ContentBlock::text(cut(text, MAX_TEXT)),
    }
}

/// The first line of `text`, cut short; marked when anything was left out.
fn one_line(text: &str) -> String {
    let first = text.lines().next().unwrap_or("");
    let mut out = cut(first, MAX_TITLE_PART).to_string();
    if out.len() < text.trim_end().len() {
        out.push('…');
    }
    out
}

/// `text` cut to at most `max` bytes, at a character boundary.
pub(crate) fn cut(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn root() -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(r"C:\work\proj")
        } else {
            PathBuf::from("/work/proj")
        }
    }

    fn file(name: &str) -> String {
        root().join(name).to_string_lossy().into_owned()
    }

    #[test]
    fn file_tools_show_paths_inside_the_folder_relative() {
        let d = describe(
            "Read",
            &json!({"file_path": file("src/a.rs"), "offset": 40}),
            &root(),
        );
        assert_eq!(d.kind, ToolKind::Read);
        assert_eq!(
            d.title,
            format!("Read {}", Path::new("src").join("a.rs").display())
        );
        assert_eq!(d.locations[0].line, Some(40));
        assert_eq!(d.changes, None);

        let d = describe(
            "Edit",
            &json!({"file_path": file("a.rs"), "old_string": "x", "new_string": "y"}),
            &root(),
        );
        assert_eq!((d.kind, d.title.as_str()), (ToolKind::Edit, "Edit a.rs"));
        assert!(
            matches!(&d.content[0], ToolCallContent::Diff { old_text: Some(o), new_text, .. }
            if o == "x" && new_text == "y")
        );
        assert_eq!(d.changes.as_deref(), Some(Path::new(&file("a.rs"))));

        let d = describe(
            "Write",
            &json!({"file_path": file("new.txt"), "content": "hi"}),
            &root(),
        );
        assert!(matches!(
            &d.content[0],
            ToolCallContent::Diff { old_text: None, .. }
        ));

        let outside = if cfg!(windows) {
            r"C:\other\x"
        } else {
            "/other/x"
        };
        let d = describe(
            "Write",
            &json!({"file_path": outside, "content": ""}),
            &root(),
        );
        assert_eq!(d.title, format!("Write {outside}"));
    }

    #[test]
    fn commands_are_shown_as_run_not_as_described() {
        let d = describe(
            "Bash",
            &json!({"command": "rm -rf build\necho done", "description": "Clean up"}),
            &root(),
        );
        assert_eq!(d.kind, ToolKind::Execute);
        assert_eq!(d.title, "Run rm -rf build…");
        let ToolCallContent::Content {
            content: ContentBlock::Text { text },
        } = &d.content[0]
        else {
            panic!("{:?}", d.content)
        };
        assert!(text.starts_with("Clean up") && text.ends_with("rm -rf build\necho done"));
    }

    #[test]
    fn unknown_and_malformed_input_is_still_shown() {
        let d = describe(
            "mcp__github__create_issue",
            &json!({"title": "Bug"}),
            &root(),
        );
        assert_eq!(d.title, "github: create_issue");
        assert_eq!(d.content.len(), 1);
        let d = describe("Read", &json!({"file_path": 7}), &root());
        assert_eq!(d.title, "Read");
        assert!(d.locations.is_empty());
        let d = describe("Edit", &Value::Null, &root());
        assert!(d.content.is_empty() && d.changes.is_none());
        let huge = "é".repeat(MAX_CHANGE_TEXT);
        let d = describe(
            "Write",
            &json!({"file_path": file("a"), "content": huge}),
            &root(),
        );
        let ToolCallContent::Diff { new_text, .. } = &d.content[0] else {
            panic!()
        };
        assert!(new_text.len() <= MAX_CHANGE_TEXT);
    }

    #[test]
    fn todo_lists_become_plans() {
        let plan = plan(&json!({"todos": [
            {"content": "Read code", "status": "completed", "activeForm": "Reading"},
            {"content": "Fix bug", "status": "in_progress"},
            {"content": "Test", "status": "weird"},
            {"status": "pending"}
        ]}))
        .unwrap();
        let statuses: Vec<_> = plan.iter().map(|e| e.status).collect();
        assert_eq!(
            statuses,
            [
                PlanStatus::Completed,
                PlanStatus::InProgress,
                PlanStatus::Pending
            ]
        );
        assert!(super::plan(&json!({"todos": "no"})).is_none());
    }

    #[test]
    fn inside_is_judged_on_the_text_of_the_path() {
        assert!(inside(&root().join("a/b"), &root()));
        assert!(inside(&root(), &root()));
        assert!(!inside(&root().join("../x"), &root()));
        assert!(!inside(Path::new("relative"), &root()));
        let sibling = root().with_file_name("proj2");
        assert!(!inside(&sibling, &root()));
        if cfg!(windows) {
            assert!(inside(Path::new(r"c:\WORK\proj\a"), &root()));
        }
    }
}
