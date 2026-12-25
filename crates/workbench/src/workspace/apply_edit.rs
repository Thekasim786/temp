//! Applying the edits language servers send: text changes across files, and creating,
//! renaming and deleting files.
//!
//! **All or nothing, as far as possible.** The server's steps are first played through
//! against what is on disk ([`lsp::edits::plan`]), every path a file operation names is
//! checked to be inside the open folder, every file to change is read, and every edit
//! checked, before anything changes. Removing anything (a delete, or a create or rename
//! that replaces a file) is shown to the user first, and only ever moves files to the
//! system trash. Files open in tabs change in their editors (one undo step each, left
//! unsaved for review); other files are changed on disk with atomic writes that keep
//! their encoding and line endings. File operations then run in the server's order; if
//! one fails the rest are not made, and the message says so.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use editor::Editor;
use gpui::{AppContext, Context, Entity, PromptLevel, Task, Window};
use lsp::edits::{FileEdit, Kind, Plan, PlannedOp, Step};
use text::Rope;

use super::Workspace;
use crate::consent;
use crate::file_tree::TRASH_NAME;
use crate::language_servers::{ApplyEditRequest, LanguageServers, ServerEdit};

/// Files named in the confirmation before anything is removed.
const NAMED_IN_PROMPT: usize = 8;

/// What applying an edit changed.
#[derive(Debug, Default, PartialEq)]
pub(super) struct Applied {
    files: usize,
    edits: usize,
    /// Files changed in their editors, still unsaved.
    unsaved: usize,
    created: usize,
    renamed: usize,
    removed: usize,
}

impl Applied {
    pub(super) fn is_empty(&self) -> bool {
        self.edits == 0 && self.created == 0 && self.renamed == 0 && self.removed == 0
    }

    pub(super) fn summary(&self) -> String {
        let plural =
            |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
        let mut parts = Vec::new();
        if self.edits > 0 || self.is_empty() {
            parts.push(format!(
                "{} in {}",
                plural(self.edits, "change", "changes"),
                plural(self.files, "file", "files")
            ));
        }
        for (n, what) in [
            (self.created, "created"),
            (self.renamed, "renamed"),
            (self.removed, "moved to the trash"),
        ] {
            if n > 0 {
                parts.push(format!("{} {what}", plural(n, "file", "files")));
            }
        }
        let mut text = parts.join(", ");
        if self.unsaved > 0 {
            text.push_str(&format!(
                "; {} open in tabs {} not saved yet",
                plural(self.unsaved, "file", "files"),
                if self.unsaved == 1 { "is" } else { "are" }
            ));
        }
        text
    }
}

/// A plan with what is needed to carry it out, made on a background thread.
struct Prepared {
    /// Text edits to files open in tabs, by their (normalized) paths.
    open: Vec<FileEdit>,
    /// Closed files, read and changed in memory: the document to save, and how many
    /// edits changed it.
    closed: Vec<(PathBuf, text::Document, usize)>,
    ops: Vec<Op>,
}

/// A file operation, with the paths as the editor knows them.
struct Op {
    planned: PlannedOp,
    /// For a rename, the source as open tabs name it; for a delete or a replacement,
    /// what is removed.
    known: Option<PathBuf>,
    /// The text of a new file.
    doc: Option<text::Document>,
}

/// What one file operation did, for the tabs to follow.
enum Done {
    Created,
    Renamed { from: PathBuf, to: PathBuf },
    Removed(PathBuf),
}

impl Workspace {
    /// A server's `workspace/applyEdit`, sent while running a command the user chose.
    pub(super) fn apply_server_edit(
        &mut self,
        request: &ApplyEditRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let request = request.clone();
        let edit = match request.edit.clone() {
            Ok(edit) => edit,
            Err(reason) => {
                self.notify_message(
                    format!("A language server edit was not applied: {reason}."),
                    cx,
                );
                return request.respond(Err(reason));
            }
        };
        let applying = self.apply_workspace_edit(edit, window, cx);
        cx.spawn(async move |this, cx| {
            let result = applying.await;
            if let Err(err) = &result {
                let label = request
                    .label
                    .clone()
                    .unwrap_or_else(|| "A language server edit".into());
                this.update(cx, |this, cx| {
                    this.notify_message(format!("{label} was not applied: {err}"), cx)
                })
                .ok();
            }
            request.respond(result.map(|_| ()));
        })
        .detach();
    }

    /// Applies a server's edit (see the module comment).
    pub(super) fn apply_workspace_edit(
        &mut self,
        edit: ServerEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<Result<Applied, String>> {
        let ServerEdit {
            steps,
            encoding,
            confined,
        } = edit;
        let root = self.root(cx);
        if root.is_none() && steps.iter().any(|s| matches!(s, Step::Op(_))) {
            return Task::ready(Err(
                "it creates, renames or deletes files, which needs an open folder".into(),
            ));
        }
        // Files open in tabs exist for the plan even when they are not saved yet. A file
        // only an extension's own editor shows has no text here: it is changed on disk.
        let open_paths: Vec<PathBuf> = (self.all_tabs())
            .filter(|t| t.doc_editor().is_some())
            .filter_map(|t| t.path(cx))
            .collect();
        let servers = LanguageServers::global(cx);
        cx.spawn_in(window, async move |this, cx| {
            let gone = |_| "the window closed".to_string();
            let prepared = cx
                .background_spawn(
                    async move { prepare(steps, &open_paths, root, encoding, confined) },
                )
                .await?;
            let removed: Vec<PathBuf> = prepared
                .ops
                .iter()
                .filter(|op| !matches!(op.planned, PlannedOp::Rename { replace: false, .. }))
                .filter_map(|op| op.known.clone())
                .collect();
            if !removed.is_empty() {
                let answer = this
                    .update_in(cx, |this, window, cx| {
                        let root = this.root(cx);
                        let names: Vec<String> = removed
                            .iter()
                            .take(NAMED_IN_PROMPT)
                            .map(|p| shown(p, root.as_deref()))
                            .collect();
                        let more = removed.len().saturating_sub(NAMED_IN_PROMPT);
                        let mut detail = format!(
                            "The language server's change moves {} to the {TRASH_NAME}:\n{}",
                            if removed.len() == 1 { "this" } else { "these" },
                            names.join("\n")
                        );
                        if more > 0 {
                            detail.push_str(&format!("\n…and {more} more"));
                        }
                        consent::ask(
                            PromptLevel::Warning,
                            "Apply this change?",
                            &detail,
                            "Apply",
                            "Cancel",
                            window,
                            cx,
                        )
                    })
                    .map_err(gone)?;
                if !answer.await {
                    return Err("cancelled".into());
                }
            }

            // Edits to open files, checked against their editors' text now.
            let Prepared { open, closed, ops } = prepared;
            let in_editors = this
                .update_in(cx, |this, window, cx| -> Result<(usize, usize), String> {
                    if let Some((path, ..)) = closed
                        .iter()
                        .find(|(path, ..)| this.editor_for_path(path, cx).is_some())
                    {
                        return Err(format!(
                            "{} was opened meanwhile; try again",
                            path.display()
                        ));
                    }
                    for path in &removed {
                        if let Some(unsaved) = this.unsaved_under(path, cx) {
                            return Err(format!(
                                "{} has unsaved changes; save or close it first",
                                unsaved.display()
                            ));
                        }
                    }
                    let mut changes: Vec<(Entity<Editor>, u64, Vec<text::ops::Edit>)> = Vec::new();
                    for file in &open {
                        let Some(editor) = this.editor_for_path(&file.path, cx) else {
                            return Err(format!(
                                "{} was closed meanwhile; try again",
                                file.path.display()
                            ));
                        };
                        let buffer = editor.read(cx).buffer().clone();
                        if let (Some(version), Some(servers)) = (file.version, &servers) {
                            let current = servers.update(cx, |s, cx| {
                                s.flush(&buffer, cx);
                                s.server_version(buffer.entity_id())
                            });
                            if current.is_some_and(|c| c != version) {
                                return Err(format!(
                                    "{} changed after the language server looked at it; try again",
                                    file.path.display()
                                ));
                            }
                        }
                        let e = editor.read(cx);
                        let edits = lsp::edits::text_edits(e.rope(), &file.edits, encoding)
                            .map_err(|err| format!("{}: {err}", file.path.display()))?;
                        changes.push((editor.clone(), e.version(), edits));
                    }
                    let (mut count, mut files) = (0, 0);
                    for (editor, version, edits) in &changes {
                        if !edits.is_empty() {
                            count += edits.len();
                            files += 1;
                            editor.update(cx, |e, cx| e.apply_edits(edits, *version, window, cx));
                        }
                    }
                    Ok((count, files))
                })
                .map_err(gone)??;
            let (in_editors, unsaved) = in_editors;

            // Closed files are written, then the file operations run in order.
            let on_disk: usize = closed.iter().map(|(_, _, n)| n).sum();
            let changed_on_disk = closed.iter().filter(|(_, _, n)| *n > 0).count();
            let root = this.update(cx, |this, cx| this.root(cx)).map_err(gone)?;
            let (errors, done, failed) = cx
                .background_spawn(async move {
                    let errors: Vec<String> = closed
                        .into_iter()
                        .filter(|(_, _, n)| *n > 0)
                        .filter_map(|(path, mut doc, _)| {
                            // Read before the user was asked: another program's change
                            // since then is not overwritten.
                            if doc.disk_status() != text::DiskStatus::Unchanged {
                                return Some(format!(
                                    "{} changed on disk meanwhile; it was left as it is",
                                    path.display()
                                ));
                            }
                            doc.save_to(&path)
                                .err()
                                .map(|e| format!("{}: {e:#}", path.display()))
                        })
                        .collect();
                    let mut done = Vec::new();
                    let mut failed = None;
                    if !ops.is_empty() {
                        match root {
                            Some(root) => {
                                for op in ops {
                                    if let Err(err) = run(&root, op, &mut done) {
                                        failed = Some(err);
                                        break;
                                    }
                                }
                            }
                            None => failed = Some("the folder was closed".into()),
                        }
                    }
                    (errors, done, failed)
                })
                .await;

            // Tabs follow what was renamed and close for what was removed.
            let mut applied = Applied {
                files: unsaved + changed_on_disk,
                edits: in_editors + on_disk,
                unsaved,
                ..Applied::default()
            };
            this.update_in(cx, |this, window, cx| {
                let mut touched: Vec<PathBuf> = Vec::new();
                for step in &done {
                    match step {
                        Done::Created => applied.created += 1,
                        Done::Renamed { from, to } => {
                            applied.renamed += 1;
                            this.follow_rename(from, to, cx);
                            touched.extend([from.clone(), to.clone()]);
                        }
                        Done::Removed(path) => {
                            applied.removed += 1;
                            this.close_removed(path, window, cx);
                            touched.push(path.clone());
                        }
                    }
                }
                if !touched.is_empty()
                    && let Some(tree) = &this.file_tree
                {
                    tree.update(cx, |tree, cx| tree.invalidate(&touched, cx));
                }
            })
            .map_err(gone)?;
            if let Some(first) = errors.first() {
                return Err(format!(
                    "{} file(s) could not be saved ({first}); the other changes were made",
                    errors.len()
                ));
            }
            if let Some(err) = failed {
                let made = applied.created + applied.renamed + applied.removed;
                return Err(if made == 0 {
                    format!("{err}; the text changes were made, no files were changed")
                } else {
                    format!("{err}; the changes before it were made")
                });
            }
            Ok(applied)
        })
    }
}

/// Plays the steps through, checks every path a file operation names, and reads and
/// changes every closed file in memory. Runs on a background thread.
fn prepare(
    steps: Vec<Step>,
    open_paths: &[PathBuf],
    root: Option<PathBuf>,
    encoding: lsp::Encoding,
    confined: bool,
) -> Result<Prepared, String> {
    // A file on another computer is not even looked at: on Windows that alone offers the
    // user's sign-in to it. Before anything below touches the disk.
    for path in steps.iter().flat_map(step_paths) {
        if fileops::is_other_computer(path, root.as_deref()) {
            return Err(format!("{} is on another computer", path.display()));
        }
    }
    let open_paths: HashSet<&Path> = open_paths.iter().map(PathBuf::as_path).collect();
    let is_open = |path: &Path| open_paths.contains(path);
    let plan: Plan = lsp::edits::plan(steps, |path| match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Some(Kind::Dir),
        Ok(_) => Some(Kind::File),
        Err(_) if is_open(&text::normalize_path(path)) => Some(Kind::File),
        Err(_) => None,
    })?;
    // Every file this changes on disk, whoever sent the edit (a language server's rename
    // or code action, or an extension): inside the open folder and outside the folders
    // that hold code to run or policy (`.git`, `.knurl`, ...). Files open in tabs are the
    // user's own choice and are changed in the editor, where saving is up to them; an
    // extension with limits (`confined`) gets the same rule for those too.
    let rules = (root.as_deref())
        .map(|root| fileops::Confined::new(&text::normalize_path(root)))
        .transpose()?;
    let check = |path: &Path| -> Result<(), String> {
        let Some(rules) = &rules else {
            return Err(format!(
                "it changes {}, which is not open, and no folder is open",
                path.display()
            ));
        };
        let real = real_path(path);
        let named = real
            .to_str()
            .ok_or_else(|| format!("{} is not valid Unicode", path.display()))?;
        rules.resolve_for_write(named).map(drop)
    };
    for op in &plan.ops {
        let paths: &[&PathBuf] = match op {
            PlannedOp::Create { path, .. } | PlannedOp::Delete { path, .. } => &[path],
            PlannedOp::Rename { from, to, .. } => &[from, to],
        };
        for path in paths {
            check(path)?;
        }
    }

    let mut open = Vec::new();
    let mut closed = Vec::new();
    for file in plan.edits {
        let path = text::normalize_path(&file.path);
        if is_open(&path) {
            if confined {
                check(&path)?;
            }
            open.push(FileEdit { path, ..file });
        } else {
            check(&path)?;
            closed.push(on_disk(FileEdit { path, ..file }, encoding)?);
        }
    }
    let ops = plan
        .ops
        .into_iter()
        .map(|planned| {
            let (known, doc) = match &planned {
                PlannedOp::Create {
                    path,
                    edits,
                    replace,
                } => {
                    let mut doc = text::Document::empty();
                    let changes = lsp::edits::text_edits(&Rope::new(), edits, encoding)
                        .map_err(|e| format!("{}: {e}", path.display()))?;
                    doc.rope = text::ops::apply(&doc.rope, &changes);
                    (replace.then(|| text::normalize_path(path)), Some(doc))
                }
                PlannedOp::Rename { from, .. } => (Some(text::normalize_path(from)), None),
                PlannedOp::Delete { path, .. } => (Some(text::normalize_path(path)), None),
            };
            Ok(Op {
                planned,
                known,
                doc,
            })
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Prepared { open, closed, ops })
}

/// The paths a step names.
fn step_paths(step: &Step) -> Vec<&Path> {
    match step {
        Step::Edit(file) => vec![file.path.as_path()],
        Step::Op(
            lsp::edits::FileOp::Create { path, .. } | lsp::edits::FileOp::Delete { path, .. },
        ) => {
            vec![path.as_path()]
        }
        Step::Op(lsp::edits::FileOp::Rename { from, to, .. }) => vec![from.as_path(), to.as_path()],
    }
}

/// `path` with its existing part resolved on disk (links followed, as Windows spells
/// it), so it can be compared with the resolved folder; a part that does not exist yet
/// is kept as named.
fn real_path(path: &Path) -> PathBuf {
    let mut existing = path;
    let mut rest = Vec::new();
    while existing.symlink_metadata().is_err() {
        match (existing.file_name(), existing.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
    let mut real = text::normalize_path(existing);
    real.extend(rest.iter().rev());
    real
}

/// Reads `file` and applies its edits in memory: the document to save, and how many
/// edits changed it.
fn on_disk(
    file: FileEdit,
    encoding: lsp::Encoding,
) -> Result<(PathBuf, text::Document, usize), String> {
    let name = file.path.display().to_string();
    if !file.path.is_file() {
        return Err(format!("{name} does not exist"));
    }
    let mut doc = text::Document::open(&file.path).map_err(|e| format!("{name}: {e:#}"))?;
    if doc.lossy {
        return Err(format!(
            "{name} has bytes that are not valid {}; nothing was changed",
            doc.encoding.name()
        ));
    }
    let edits = lsp::edits::text_edits(&doc.rope, &file.edits, encoding)
        .map_err(|e| format!("{name}: {e}"))?;
    if !edits.is_empty() {
        doc.rope = text::ops::apply(&doc.rope, &edits);
        doc.dirty = true;
    }
    Ok((file.path, doc, edits.len()))
}

/// Carries out one file operation (on a background thread), noting what it did.
fn run(root: &Path, op: Op, done: &mut Vec<Done>) -> Result<(), String> {
    let fail = |e: anyhow::Error| format!("{e:#}");
    // What a replacing create or rename removes first, if it is still there.
    let replace = |path: &Path, known: Option<PathBuf>, done: &mut Vec<Done>| {
        if path.symlink_metadata().is_ok() {
            fileops::trash(root, path).map_err(fail)?;
            done.push(Done::Removed(
                known.unwrap_or_else(|| text::normalize_path(path)),
            ));
        }
        Ok::<_, String>(())
    };
    match op.planned {
        PlannedOp::Create {
            path,
            replace: replacing,
            ..
        } => {
            if replacing {
                replace(&path, op.known, done)?;
            }
            fileops::create_file_at(root, &path).map_err(fail)?;
            done.push(Done::Created);
            if let Some(mut doc) = op.doc
                && doc.rope.len_chars() > 0
            {
                doc.save_to(&path)
                    .map_err(|e| format!("{}: {e:#}", path.display()))?;
            }
        }
        PlannedOp::Rename {
            from,
            to,
            replace: replacing,
        } => {
            // A replacing rename never removes the file it renames (a change of case
            // only, on a system where names ignore case).
            if replacing && !same_file(&from, &to) {
                replace(&to, None, done)?;
            }
            fileops::move_to(root, &from, &to).map_err(fail)?;
            done.push(Done::Renamed {
                from: op.known.unwrap_or_else(|| from.clone()),
                to: text::normalize_path(&to),
            });
        }
        PlannedOp::Delete { path, recursive } => {
            let meta = path
                .symlink_metadata()
                .map_err(|_| format!("{} does not exist", path.display()))?;
            if meta.is_dir() && !recursive {
                let empty = std::fs::read_dir(&path)
                    .map(|mut d| d.next().is_none())
                    .unwrap_or(false);
                if !empty {
                    return Err(format!("the folder {} is not empty", path.display()));
                }
            }
            fileops::trash(root, &path).map_err(fail)?;
            done.push(Done::Removed(
                op.known.unwrap_or_else(|| text::normalize_path(&path)),
            ));
        }
    }
    Ok(())
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// `path` as shown to the user: relative to the open folder when inside it.
fn shown(path: &Path, root: Option<&Path>) -> String {
    root.and_then(|r| path.strip_prefix(r).ok())
        .unwrap_or(path)
        .display()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_say_what_changed_and_what_is_unsaved() {
        let applied = Applied {
            files: 3,
            edits: 7,
            unsaved: 1,
            ..Applied::default()
        };
        assert_eq!(
            applied.summary(),
            "7 changes in 3 files; 1 file open in tabs is not saved yet"
        );
        let applied = Applied {
            files: 1,
            edits: 2,
            created: 1,
            renamed: 2,
            ..Applied::default()
        };
        assert_eq!(
            applied.summary(),
            "2 changes in 1 file, 1 file created, 2 files renamed"
        );
        let applied = Applied {
            removed: 1,
            ..Applied::default()
        };
        assert_eq!(applied.summary(), "1 file moved to the trash");
        assert!(Applied::default().is_empty());
        assert_eq!(Applied::default().summary(), "0 changes in 0 files");
    }

    #[test]
    fn a_server_edit_creates_renames_and_deletes_inside_the_folder() {
        let root = std::env::temp_dir().join(format!("apply-edit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let root = text::normalize_path(&root);
        std::fs::write(root.join("old.rs"), "fn a() {}\n").unwrap();
        let uri = |p: &Path| lsp::uri::from_path(p).unwrap();
        let edit: lsp::lsp_types::WorkspaceEdit = serde_json::from_value(serde_json::json!({
            "documentChanges": [
                { "textDocument": { "uri": uri(&root.join("old.rs")), "version": null },
                  "edits": [{ "range": { "start": { "line": 0, "character": 3 }, "end": { "line": 0, "character": 4 } }, "newText": "b" }] },
                { "kind": "rename", "oldUri": uri(&root.join("old.rs")), "newUri": uri(&root.join("sub").join("new.rs")) },
                { "kind": "create", "uri": uri(&root.join("made.rs")) },
                { "textDocument": { "uri": uri(&root.join("made.rs")), "version": null },
                  "edits": [{ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": "// new\n" }] },
            ]
        }))
        .unwrap();
        let steps = lsp::edits::workspace_edit(edit).unwrap();
        let prepared =
            prepare(steps, &[], Some(root.clone()), lsp::Encoding::Utf16, false).unwrap();
        assert!(prepared.open.is_empty());
        let mut done = Vec::new();
        for (path, mut doc, n) in prepared.closed {
            assert_eq!(n, 1);
            doc.save_to(&path).unwrap();
        }
        for op in prepared.ops {
            run(&root, op, &mut done).unwrap();
        }
        let read = |p: &Path| std::fs::read_to_string(p).unwrap().replace("\r\n", "\n");
        assert_eq!(read(&root.join("sub").join("new.rs")), "fn b() {}\n");
        assert_eq!(read(&root.join("made.rs")), "// new\n");
        assert!(!root.join("old.rs").exists());
        assert!(matches!(done[0], Done::Renamed { .. }));
        assert!(matches!(done[1], Done::Created));

        // Anything outside the open folder is refused before anything changes.
        let outside = root.parent().unwrap().join("apply-edit-outside.rs");
        let edit: lsp::lsp_types::WorkspaceEdit = serde_json::from_value(serde_json::json!({
            "documentChanges": [
                { "kind": "create", "uri": uri(&root.join("first.rs")) },
                { "kind": "create", "uri": uri(&outside) },
            ]
        }))
        .unwrap();
        let steps = lsp::edits::workspace_edit(edit).unwrap();
        assert!(prepare(steps, &[], Some(root.clone()), lsp::Encoding::Utf16, false).is_err());
        assert!(!root.join("first.rs").exists() && !outside.exists());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// A rename or code action changes closed files too: they must be inside the open
    /// folder and outside `.git`, or nothing changes (review finding: these edits skipped
    /// the folder check).
    #[test]
    fn edits_to_closed_files_stay_inside_the_folder_and_out_of_git() {
        let base = std::env::temp_dir().join(format!("apply-edit-closed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let root = base.join("project");
        std::fs::create_dir_all(root.join(".git").join("hooks")).unwrap();
        let root = text::normalize_path(&root);
        let outside = base.join("outside.rs");
        let hook = root.join(".git").join("hooks").join("pre-commit");
        let inside = root.join("lib.rs");
        for file in [&outside, &hook, &inside] {
            std::fs::write(file, "a\n").unwrap();
        }
        let edit_of = |path: &Path| {
            let edit: lsp::lsp_types::WorkspaceEdit = serde_json::from_value(serde_json::json!({
                "changes": { lsp::uri::from_path(path).unwrap().to_string(): [
                    { "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 1 } }, "newText": "b" }
                ] }
            }))
            .unwrap();
            lsp::edits::workspace_edit(edit).unwrap()
        };
        let prepared = |path: &Path, root: Option<PathBuf>| {
            prepare(edit_of(path), &[], root, lsp::Encoding::Utf16, false)
        };
        assert!(prepared(&outside, Some(root.clone())).is_err());
        assert!(prepared(&hook, Some(root.clone())).is_err());
        assert!(prepared(&inside, None).is_err());
        assert_eq!(
            prepared(&inside, Some(root.clone())).unwrap().closed.len(),
            1
        );
        // A file open in a tab is the user's own and changes in the editor.
        let opened = [text::normalize_path(&outside)];
        let open = |confined| {
            prepare(
                edit_of(&outside),
                &opened,
                Some(root.clone()),
                lsp::Encoding::Utf16,
                confined,
            )
        };
        assert_eq!(open(false).unwrap().open.len(), 1);
        // Not for an extension with limits: it changes files of the folder only.
        assert!(open(true).is_err());
        #[cfg(windows)]
        assert!(prepared(Path::new(r"\\host\share\a.rs"), Some(root.clone())).is_err());
        let _ = std::fs::remove_dir_all(&base);
    }
}
