//! Edits from a server, made safe to apply: text edits for one document (formatting,
//! rename, code actions) and workspace edits that touch several files.
//!
//! A server's edits all refer to the text as it was when it answered. They are
//! converted to the editor's char offsets, checked (sorted, never overlapping, within
//! limits), their line breaks normalized to the editor's `\n`, and trimmed to the part
//! that really changes, so a formatter that sends the whole file back does not move
//! every cursor and fold.
//!
//! A workspace edit may also create, rename and delete files, in an order that matters:
//! an edit can change a file an earlier step created or renamed. [`plan`] plays the
//! steps through against what is on disk, without touching it, and returns what to do:
//! the edits to files that exist now, then the file operations in order (a new file
//! carries its text). Anything that cannot be played through cleanly is refused before
//! anything changes.

use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};

use lsp_types::{
    DocumentChangeOperation, DocumentChanges, OneOf, ResourceOp, TextEdit, WorkspaceEdit,
};
use text::Rope;
use text::ops::Edit;

use crate::position::{Encoding, range_from_lsp};
use crate::uri;

/// Edits accepted for one document.
pub const MAX_EDITS: usize = 100_000;
/// Files one workspace edit may change, and file operations it may make.
pub const MAX_FILES: usize = 2_000;

/// The edits a workspace edit makes to one file.
#[derive(Clone, Debug)]
pub struct FileEdit {
    pub path: PathBuf,
    /// The document version the edits were made for, when the server said.
    pub version: Option<i32>,
    pub edits: Vec<TextEdit>,
}

/// Converts a server's `edits` to `rope` into editor edits: sorted by position,
/// non-overlapping, each in the original text (apply them from the last to the first).
pub fn text_edits(
    rope: &Rope,
    edits: &[TextEdit],
    encoding: Encoding,
) -> Result<Vec<Edit>, String> {
    if edits.len() > MAX_EDITS {
        return Err(format!(
            "the server sent {} edits, more than {MAX_EDITS}",
            edits.len()
        ));
    }
    let mut out: Vec<Edit> = edits
        .iter()
        .map(|e| {
            Edit::new(
                range_from_lsp(rope, e.range, encoding),
                normalize_newlines(&e.new_text),
            )
        })
        .collect();
    // Stable: inserts at one position keep the server's order, as the protocol says.
    out.sort_by_key(|e| e.range.start);
    if out.windows(2).any(|w| w[1].range.start < w[0].range.end) {
        return Err("the server sent overlapping edits".into());
    }
    Ok(out.into_iter().filter_map(|e| minimize(rope, e)).collect())
}

/// Creating, renaming or deleting a file or folder, as a server asked.
#[derive(Clone, Debug, PartialEq)]
pub enum FileOp {
    Create {
        path: PathBuf,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    Rename {
        from: PathBuf,
        to: PathBuf,
        overwrite: bool,
        ignore_if_exists: bool,
    },
    Delete {
        path: PathBuf,
        recursive: bool,
        ignore_if_not_exists: bool,
    },
}

/// One step of a workspace edit, in the server's order.
#[derive(Clone, Debug)]
pub enum Step {
    Edit(FileEdit),
    Op(FileOp),
}

/// Reads a workspace edit into its steps, in order. Edits to anything but local files
/// are refused, and so are file operations on paths that are not plain absolute paths
/// (with `.` or `..` in them). Whether the steps fit together is [`plan`]'s job.
pub fn workspace_edit(edit: WorkspaceEdit) -> Result<Vec<Step>, String> {
    let mut steps: Vec<Step> = Vec::new();
    let mut total = 0usize;
    let mut push = |step: Step| -> Result<(), String> {
        if steps.len() == MAX_FILES {
            return Err(format!("it changes more than {MAX_FILES} files"));
        }
        if let Step::Edit(file) = &step {
            total += file.edits.len();
            if total > MAX_EDITS {
                return Err(format!("it makes more than {MAX_EDITS} edits"));
            }
        }
        steps.push(step);
        Ok(())
    };
    let file_edit = |uri: &str, version: Option<i32>, edits: Vec<TextEdit>| {
        let path = uri::to_path(uri)
            .ok_or_else(|| format!("it changes {uri}, which is not a local file"))?;
        Ok::<_, String>(Step::Edit(FileEdit {
            path,
            version,
            edits,
        }))
    };
    // `documentChanges` wins over `changes` when a server sends both.
    match edit.document_changes {
        Some(DocumentChanges::Edits(list)) => {
            for e in list {
                push(file_edit(
                    e.text_document.uri.as_str(),
                    e.text_document.version,
                    plain(e.edits),
                )?)?;
            }
        }
        Some(DocumentChanges::Operations(ops)) => {
            for op in ops {
                let step = match op {
                    DocumentChangeOperation::Edit(e) => file_edit(
                        e.text_document.uri.as_str(),
                        e.text_document.version,
                        plain(e.edits),
                    )?,
                    DocumentChangeOperation::Op(op) => Step::Op(file_op(op)?),
                };
                push(step)?;
            }
        }
        None => {
            // A map has no order; sorting keeps the result the same every time.
            let mut changes: Vec<_> = edit.changes.into_iter().flatten().collect();
            changes.sort_by(|a, b| a.0.as_str().cmp(b.0.as_str()));
            for (uri, edits) in changes {
                push(file_edit(uri.as_str(), None, edits)?)?;
            }
        }
    }
    Ok(steps)
}

fn file_op(op: ResourceOp) -> Result<FileOp, String> {
    let yes = |flag: Option<bool>| flag == Some(true);
    Ok(match op {
        ResourceOp::Create(c) => FileOp::Create {
            path: op_path(c.uri.as_str())?,
            overwrite: yes(c.options.as_ref().and_then(|o| o.overwrite)),
            ignore_if_exists: yes(c.options.as_ref().and_then(|o| o.ignore_if_exists)),
        },
        ResourceOp::Rename(r) => FileOp::Rename {
            from: op_path(r.old_uri.as_str())?,
            to: op_path(r.new_uri.as_str())?,
            overwrite: yes(r.options.as_ref().and_then(|o| o.overwrite)),
            ignore_if_exists: yes(r.options.as_ref().and_then(|o| o.ignore_if_exists)),
        },
        ResourceOp::Delete(d) => FileOp::Delete {
            path: op_path(d.uri.as_str())?,
            recursive: yes(d.options.as_ref().and_then(|o| o.recursive)),
            ignore_if_not_exists: yes(d.options.as_ref().and_then(|o| o.ignore_if_not_exists)),
        },
    })
}

/// The path of a file operation: local, absolute, and without `.` or `..`, so what it
/// names is plain to see and check.
fn op_path(uri: &str) -> Result<PathBuf, String> {
    let path =
        uri::to_path(uri).ok_or_else(|| format!("it changes {uri}, which is not a local file"))?;
    let plain = path.is_absolute()
        && path.components().all(|c| match c {
            Component::CurDir | Component::ParentDir => false,
            Component::Normal(name) => name != "." && name != "..",
            _ => true,
        })
        && path.file_name().is_some();
    if !plain {
        return Err(format!(
            "it names the path {}, which is not allowed",
            path.display()
        ));
    }
    Ok(path)
}

/// What is at a path, for [`plan`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
}

/// A file operation to carry out, after the edits of a [`Plan`].
#[derive(Clone, Debug, PartialEq)]
pub enum PlannedOp {
    /// Make a new file (and any folders it needs) holding `edits` applied to empty
    /// text. With `replace`, the file there now is moved to the trash first.
    Create {
        path: PathBuf,
        edits: Vec<TextEdit>,
        replace: bool,
    },
    /// Rename or move a file or folder. With `replace`, the file at `to` is moved to
    /// the trash first.
    Rename {
        from: PathBuf,
        to: PathBuf,
        replace: bool,
    },
    /// Move a file or folder to the trash; a folder only if empty unless `recursive`.
    Delete { path: PathBuf, recursive: bool },
}

/// What a workspace edit does, ready to carry out: first `edits` (to files that exist
/// now, by their present paths), then `ops` in order.
#[derive(Clone, Debug, Default)]
pub struct Plan {
    pub edits: Vec<FileEdit>,
    pub ops: Vec<PlannedOp>,
}

impl Plan {
    /// Paths whose present file or folder the plan moves to the trash.
    pub fn removed(&self) -> impl Iterator<Item = &Path> {
        self.ops.iter().filter_map(|op| match op {
            PlannedOp::Delete { path, .. } => Some(path.as_path()),
            PlannedOp::Create {
                path,
                replace: true,
                ..
            } => Some(path.as_path()),
            PlannedOp::Rename {
                to, replace: true, ..
            } => Some(to.as_path()),
            _ => None,
        })
    }
}

/// A file as the steps are played through: one that exists now (by index into the
/// original paths), or the one made by a create step (by index into the ops).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Ident {
    Old(usize),
    New(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Node {
    File(Ident),
    Dir,
    Absent,
}

/// How paths are compared: Windows file names ignore case.
fn key(path: &Path) -> PathBuf {
    if cfg!(windows) {
        PathBuf::from(path.to_string_lossy().to_lowercase())
    } else {
        path.to_path_buf()
    }
}

/// Plays `steps` through, asking `exists` what is on disk now (it should also say
/// `File` for a file open in a tab but not yet saved). Refuses, with a reason for the
/// user: an edit to a file that does not exist or that is a folder; a file edited in
/// two separate steps; creating or renaming onto something that exists, unless the
/// server allowed it (never onto a folder); and any step inside a folder that an
/// earlier step moved or deleted, or a folder move or delete after a step inside it.
/// Edits to a file that a later step deletes or replaces are dropped.
pub fn plan(steps: Vec<Step>, exists: impl FnMut(&Path) -> Option<Kind>) -> Result<Plan, String> {
    let mut sim = Sim {
        exists,
        olds: Vec::new(),
        old_index: HashMap::new(),
        changed: HashMap::new(),
        sealed: Vec::new(),
    };
    let mut plan = Plan::default();
    let mut edited: Vec<Ident> = Vec::new();
    // Old files to leave unedited, because a later step removes them.
    let mut dropped: Vec<usize> = Vec::new();
    let mut deleted_dirs: Vec<PathBuf> = Vec::new();
    let remove = |node: Node, dropped: &mut Vec<usize>| {
        if let Node::File(Ident::Old(i)) = node {
            dropped.push(i);
        }
    };

    for step in steps {
        match step {
            Step::Edit(file) => {
                let ident = match sim.lookup(&file.path)? {
                    Node::File(ident) => ident,
                    Node::Dir => return Err(format!("{} is a folder", file.path.display())),
                    Node::Absent => {
                        return Err(format!("{} does not exist", file.path.display()));
                    }
                };
                if edited.contains(&ident) {
                    return Err(format!(
                        "it changes {} in several separate steps",
                        file.path.display()
                    ));
                }
                edited.push(ident);
                match ident {
                    Ident::Old(i) => {
                        sim.olds[i].1 = Some(plan.edits.len());
                        plan.edits.push(FileEdit {
                            path: sim.olds[i].0.clone(),
                            ..file
                        });
                    }
                    Ident::New(op) => {
                        if let PlannedOp::Create { edits, .. } = &mut plan.ops[op] {
                            *edits = file.edits;
                        }
                    }
                }
            }
            Step::Op(FileOp::Create {
                path,
                overwrite,
                ignore_if_exists,
            }) => {
                let node = sim.lookup(&path)?;
                let replace = match node {
                    Node::Absent => false,
                    Node::Dir => return Err(format!("{} is a folder", path.display())),
                    Node::File(_) if overwrite => true,
                    Node::File(_) if ignore_if_exists => continue,
                    Node::File(_) => {
                        return Err(format!("{} already exists", path.display()));
                    }
                };
                if replace {
                    remove(node, &mut dropped);
                }
                sim.changed
                    .insert(key(&path), Node::File(Ident::New(plan.ops.len())));
                plan.ops.push(PlannedOp::Create {
                    path,
                    edits: Vec::new(),
                    replace,
                });
            }
            Step::Op(FileOp::Rename {
                from,
                to,
                overwrite,
                ignore_if_exists,
            }) => {
                let (kf, kt) = (key(&from), key(&to));
                let source = sim.lookup(&from)?;
                if source == Node::Absent {
                    return Err(format!("{} does not exist", from.display()));
                }
                if from == to {
                    continue;
                }
                // Only the case of the name changes (on Windows): the same file.
                let same = kf == kt;
                if !same && kt.starts_with(&kf) {
                    return Err(format!("{} cannot be moved into itself", from.display()));
                }
                let target = if same { Node::Absent } else { sim.lookup(&to)? };
                let replace = match (source, target) {
                    (_, Node::Absent) => false,
                    (_, Node::Dir) => return Err(format!("{} is a folder", to.display())),
                    (Node::File(_), Node::File(_)) if overwrite => true,
                    (_, Node::File(_)) if ignore_if_exists => continue,
                    (_, Node::File(_)) => {
                        return Err(format!("{} already exists", to.display()));
                    }
                };
                if replace {
                    remove(target, &mut dropped);
                }
                if source == Node::Dir {
                    sim.check_folder(&from, &kf)?;
                    sim.sealed.push(kf.clone());
                    sim.sealed.push(kt.clone());
                }
                sim.changed.insert(kf, Node::Absent);
                sim.changed.insert(kt, source);
                plan.ops.push(PlannedOp::Rename { from, to, replace });
            }
            Step::Op(FileOp::Delete {
                path,
                recursive,
                ignore_if_not_exists,
            }) => {
                let k = key(&path);
                let node = sim.lookup(&path)?;
                match node {
                    Node::Absent if ignore_if_not_exists => continue,
                    Node::Absent => return Err(format!("{} does not exist", path.display())),
                    Node::Dir => {
                        sim.check_folder(&path, &k)?;
                        sim.sealed.push(k.clone());
                        deleted_dirs.push(k.clone());
                    }
                    Node::File(_) => remove(node, &mut dropped),
                }
                sim.changed.insert(k, Node::Absent);
                plan.ops.push(PlannedOp::Delete { path, recursive });
            }
        }
        if plan.ops.len() > MAX_FILES {
            return Err(format!("it makes more than {MAX_FILES} file operations"));
        }
    }

    // Edits to files that end up in the trash are not made.
    let mut skip: Vec<usize> = dropped.iter().filter_map(|&i| sim.olds[i].1).collect();
    skip.extend(plan.edits.iter().enumerate().filter_map(|(i, f)| {
        let k = key(&f.path);
        deleted_dirs.iter().any(|d| k.starts_with(d)).then_some(i)
    }));
    if !skip.is_empty() {
        let mut i = 0;
        plan.edits.retain(|_| {
            i += 1;
            !skip.contains(&(i - 1))
        });
    }
    plan.edits.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(plan)
}

/// The state of [`plan`] as it plays the steps through.
struct Sim<F> {
    exists: F,
    /// Paths of the files that exist now, and where each one's edits are in the plan.
    olds: Vec<(PathBuf, Option<usize>)>,
    old_index: HashMap<PathBuf, usize>,
    /// What the steps so far changed, by key.
    changed: HashMap<PathBuf, Node>,
    /// Folders moved or deleted (by their old and new keys): nothing inside them may be
    /// touched afterwards.
    sealed: Vec<PathBuf>,
}

impl<F: FnMut(&Path) -> Option<Kind>> Sim<F> {
    fn lookup(&mut self, path: &Path) -> Result<Node, String> {
        let k = key(path);
        if self.sealed.iter().any(|d| k != *d && k.starts_with(d)) {
            return Err(format!(
                "it changes {} after moving or deleting the folder it is in",
                path.display()
            ));
        }
        if let Some(node) = self.changed.get(&k) {
            return Ok(*node);
        }
        Ok(match (self.exists)(path) {
            Some(Kind::File) => {
                let olds = &mut self.olds;
                let i = *self.old_index.entry(k).or_insert_with(|| {
                    olds.push((path.to_path_buf(), None));
                    olds.len() - 1
                });
                Node::File(Ident::Old(i))
            }
            Some(Kind::Dir) => Node::Dir,
            None => Node::Absent,
        })
    }

    /// A folder may be moved or deleted only as it is now, and only before any file
    /// operation inside it.
    fn check_folder(&self, path: &Path, k: &Path) -> Result<(), String> {
        if self.changed.keys().any(|c| c.starts_with(k)) {
            return Err(format!(
                "it moves or deletes the folder {} after changing what is in it",
                path.display()
            ));
        }
        Ok(())
    }
}

fn plain(edits: Vec<OneOf<TextEdit, lsp_types::AnnotatedTextEdit>>) -> Vec<TextEdit> {
    edits
        .into_iter()
        .map(|e| match e {
            OneOf::Left(e) => e,
            OneOf::Right(annotated) => annotated.text_edit,
        })
        .collect()
}

/// The editor keeps `\n` line breaks only (a file's own style is restored on save).
fn normalize_newlines(text: &str) -> String {
    if text.contains('\r') {
        text.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        text.to_string()
    }
}

/// Shrinks `edit` to the part that differs from the text it replaces; `None` when it
/// changes nothing.
fn minimize(rope: &Rope, edit: Edit) -> Option<Edit> {
    let Edit { range, text } = edit;
    let old = rope.slice(range.clone());
    let old_len = old.len_chars();
    let new_len = text.chars().count();
    let prefix = old
        .chars()
        .zip(text.chars())
        .take_while(|(a, b)| a == b)
        .count();
    let room = old_len.min(new_len) - prefix;
    let suffix = old
        .chars_at(old_len)
        .reversed()
        .zip(text.chars().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    if prefix == old_len && prefix == new_len {
        return None;
    }
    let byte = |n: usize| text.char_indices().nth(n).map_or(text.len(), |(b, _)| b);
    let kept = text[byte(prefix)..byte(new_len - suffix)].to_string();
    Some(Edit::new(range.start + prefix..range.end - suffix, kept))
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp_types::{Position, Range};
    use serde_json::json;

    fn edit(sl: u32, sc: u32, el: u32, ec: u32, text: &str) -> TextEdit {
        TextEdit {
            range: Range::new(Position::new(sl, sc), Position::new(el, ec)),
            new_text: text.into(),
        }
    }

    fn apply(rope: &Rope, edits: &[Edit]) -> String {
        let mut r = rope.clone();
        for e in edits.iter().rev() {
            r.remove(e.range.clone());
            r.insert(e.range.start, &e.text);
        }
        r.to_string()
    }

    #[test]
    fn edits_are_sorted_trimmed_and_normalized() {
        let rope = Rope::from("fn main() {\nlet x=1;\n}\n");
        // Out of order, one a no-op, one with CRLF, one replacing more than it changes.
        let edits = [
            edit(1, 0, 1, 8, "    let x = 1;"),
            edit(0, 0, 0, 2, "fn"),
            edit(2, 1, 2, 1, "\r\n// end"),
        ];
        let out = text_edits(&rope, &edits, Encoding::Utf8).unwrap();
        assert_eq!(out.len(), 2, "{out:?}");
        assert_eq!(
            apply(&rope, &out),
            "fn main() {\n    let x = 1;\n}\n// end\n"
        );
        // Only the changed part of the line is replaced.
        assert_eq!(out[0].range, 12..18);
        assert_eq!(out[0].text, "    let x = ");
    }

    #[test]
    fn a_whole_file_replacement_shrinks_to_the_change() {
        let rope = Rope::from("a\nb\nc\n");
        let out = text_edits(&rope, &[edit(0, 0, 99, 0, "a\nB\nc\n")], Encoding::Utf16).unwrap();
        assert_eq!(out, vec![Edit::new(2..3, "B")]);
        assert!(
            text_edits(&rope, &[edit(0, 0, 99, 0, "a\nb\nc\n")], Encoding::Utf16)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn inserts_at_one_place_keep_their_order_and_overlaps_are_refused() {
        let rope = Rope::from("xy");
        let out = text_edits(
            &rope,
            &[edit(0, 1, 0, 1, "a"), edit(0, 1, 0, 1, "b")],
            Encoding::Utf8,
        )
        .unwrap();
        assert_eq!(apply(&rope, &out), "xaby");
        let err = text_edits(
            &rope,
            &[edit(0, 0, 0, 2, "z"), edit(0, 1, 0, 2, "w")],
            Encoding::Utf8,
        );
        assert!(err.is_err());
    }

    /// The plan for `value` against a disk holding `files` and `dirs`.
    fn plan_for(value: serde_json::Value, files: &[&Path], dirs: &[&Path]) -> Result<Plan, String> {
        let steps = workspace_edit(serde_json::from_value(value).unwrap())?;
        plan(steps, |p| {
            if files.contains(&p) {
                Some(Kind::File)
            } else if dirs.contains(&p) {
                Some(Kind::Dir)
            } else {
                None
            }
        })
    }

    fn change(text: &str) -> serde_json::Value {
        json!({ "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 0 } }, "newText": text })
    }

    fn u(path: &Path) -> String {
        uri::from_path(path).unwrap()
    }

    #[test]
    fn workspace_edits_in_both_shapes() {
        let file = |name: &str| std::env::temp_dir().join(name);
        let (a, b) = (file("a.rs"), file("b.rs"));
        let edit = json!({ "changes": { u(&b): [change("z")], u(&a): [change("z")] } });
        let plan = plan_for(edit, &[&a, &b], &[]).unwrap();
        assert_eq!(
            plan.edits
                .iter()
                .map(|f| f.path.clone())
                .collect::<Vec<_>>(),
            vec![a.clone(), b.clone()]
        );
        assert!(plan.ops.is_empty());

        let annotated =
            json!({ "range": change("")["range"], "newText": "q", "annotationId": "x" });
        let edit = json!({ "documentChanges": [
            { "textDocument": { "uri": u(&a), "version": 4 }, "edits": [change("z"), annotated] }
        ] });
        let plan = plan_for(edit, &[&a], &[]).unwrap();
        assert_eq!(
            (plan.edits[0].version, plan.edits[0].edits.len()),
            (Some(4), 2)
        );
        assert_eq!(plan.edits[0].edits[1].new_text, "q");
    }

    #[test]
    fn workspace_edits_that_cannot_be_applied_whole_are_refused() {
        let a = std::env::temp_dir().join("a.rs");
        let edit = |path: &Path| json!({ "textDocument": { "uri": u(path), "version": null }, "edits": [change("z")] });
        let refused = |value: serde_json::Value| plan_for(value, &[&a], &[]).is_err();
        // The same file edited in two steps.
        assert!(refused(json!({ "documentChanges": [edit(&a), edit(&a)] })));
        // Not a local file.
        assert!(refused(
            json!({ "changes": { "https://example.com/a.rs": [change("z")] } })
        ));
        // A file that does not exist.
        let missing = std::env::temp_dir().join("missing.rs");
        assert!(refused(json!({ "documentChanges": [edit(&missing)] })));
        // Paths with `..` in file operations.
        assert!(refused(json!({ "documentChanges": [
            { "kind": "create", "uri": "file:///tmp/x/../../etc/passwd" }
        ] })));
    }

    #[test]
    fn files_are_created_renamed_and_edited_in_order() {
        let dir = std::env::temp_dir().join("plan");
        let (old, new, made) = (
            dir.join("old.rs"),
            dir.join("new.rs"),
            dir.join("sub/made.rs"),
        );
        let edit = |path: &Path, text: &str| json!({ "textDocument": { "uri": u(path), "version": null }, "edits": [change(text)] });
        let plan = plan_for(
            json!({ "documentChanges": [
                { "kind": "rename", "oldUri": u(&old), "newUri": u(&new) },
                // Edits the renamed file by its new name: made to the old one, first.
                edit(&new, "renamed"),
                { "kind": "create", "uri": u(&made) },
                edit(&made, "fresh"),
            ] }),
            &[&old],
            &[&dir],
        )
        .unwrap();
        assert_eq!(plan.edits.len(), 1);
        assert_eq!(plan.edits[0].path, old);
        assert_eq!(plan.edits[0].edits[0].new_text, "renamed");
        assert_eq!(
            plan.ops[0],
            PlannedOp::Rename {
                from: old.clone(),
                to: new.clone(),
                replace: false
            }
        );
        match &plan.ops[1] {
            PlannedOp::Create {
                path,
                edits,
                replace: false,
            } => {
                assert_eq!((path, edits[0].new_text.as_str()), (&made, "fresh"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(plan.removed().count(), 0);

        // The old name is gone after the rename, and the new one is taken.
        assert!(
            plan_for(
                json!({ "documentChanges": [
                { "kind": "rename", "oldUri": u(&old), "newUri": u(&new) },
                edit(&old, "x"),
            ] }),
                &[&old],
                &[&dir],
            )
            .is_err()
        );
        assert!(
            plan_for(
                json!({ "documentChanges": [{ "kind": "create", "uri": u(&old) }] }),
                &[&old],
                &[],
            )
            .is_err()
        );
    }

    #[test]
    fn replacing_and_deleting_follow_the_servers_options() {
        let dir = std::env::temp_dir().join("plan2");
        let (a, b) = (dir.join("a.rs"), dir.join("b.rs"));
        let edit = |path: &Path| json!({ "textDocument": { "uri": u(path), "version": null }, "edits": [change("z")] });
        // Ignored when it exists: the edit goes to the existing file.
        let plan = plan_for(
            json!({ "documentChanges": [
                { "kind": "create", "uri": u(&a), "options": { "ignoreIfExists": true } },
                edit(&a),
            ] }),
            &[&a],
            &[],
        )
        .unwrap();
        assert!(plan.ops.is_empty());
        assert_eq!(plan.edits[0].path, a);

        // Overwriting moves the old file to the trash, and edits made to it are dropped.
        let plan = plan_for(
            json!({ "documentChanges": [
                edit(&b),
                { "kind": "rename", "oldUri": u(&a), "newUri": u(&b), "options": { "overwrite": true } },
            ] }),
            &[&a, &b],
            &[],
        )
        .unwrap();
        assert!(plan.edits.is_empty());
        assert_eq!(plan.removed().collect::<Vec<_>>(), vec![b.as_path()]);

        // Never onto a folder.
        assert!(plan_for(
            json!({ "documentChanges": [
                { "kind": "rename", "oldUri": u(&a), "newUri": u(&dir), "options": { "overwrite": true } },
            ] }),
            &[&a],
            &[&dir],
        )
        .is_err());

        // Deleting what is not there: refused unless the server said to ignore it.
        let gone = dir.join("gone.rs");
        let delete = |ignore: bool| {
            json!({ "documentChanges": [
            { "kind": "delete", "uri": u(&gone), "options": { "ignoreIfNotExists": ignore } },
        ] })
        };
        assert!(plan_for(delete(false), &[], &[]).is_err());
        assert!(plan_for(delete(true), &[], &[]).unwrap().ops.is_empty());
    }

    #[test]
    fn folders_are_moved_or_deleted_only_as_they_are_now() {
        let root = std::env::temp_dir().join("plan3");
        let (dir, moved) = (root.join("dir"), root.join("moved"));
        let inner = dir.join("x.rs");
        let edit = |path: &Path| json!({ "textDocument": { "uri": u(path), "version": null }, "edits": [change("z")] });
        // An edit inside, then the folder deleted: the edit is dropped.
        let plan = plan_for(
            json!({ "documentChanges": [
                edit(&inner),
                { "kind": "delete", "uri": u(&dir), "options": { "recursive": true } },
            ] }),
            &[&inner],
            &[&dir, &root],
        )
        .unwrap();
        assert!(plan.edits.is_empty());
        assert_eq!(plan.removed().collect::<Vec<_>>(), vec![dir.as_path()]);

        // Nothing inside a moved folder may be touched afterwards, by either name.
        for later in [edit(&inner), edit(&moved.join("x.rs"))] {
            assert!(
                plan_for(
                    json!({ "documentChanges": [
                    { "kind": "rename", "oldUri": u(&dir), "newUri": u(&moved) },
                    later,
                ] }),
                    &[&inner],
                    &[&dir, &root],
                )
                .is_err()
            );
        }
        // Nor a folder moved after a file operation inside it, nor into itself.
        assert!(
            plan_for(
                json!({ "documentChanges": [
                { "kind": "create", "uri": u(&dir.join("new.rs")) },
                { "kind": "rename", "oldUri": u(&dir), "newUri": u(&moved) },
            ] }),
                &[],
                &[&dir, &root],
            )
            .is_err()
        );
        assert!(
            plan_for(
                json!({ "documentChanges": [
                { "kind": "rename", "oldUri": u(&dir), "newUri": u(&dir.join("deeper")) },
            ] }),
                &[],
                &[&dir, &root],
            )
            .is_err()
        );
    }
}
