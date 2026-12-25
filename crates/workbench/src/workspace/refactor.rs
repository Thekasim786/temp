//! Language actions that list or change code, possibly across files: Format Document
//! and Format Selection, Go to References, Rename Symbol and Quick Fix (code actions).
//! The edits they get from language servers are applied by `apply_edit`.

use std::path::{Path, PathBuf};

use editor::{
    Buffer, Editor, FormatDocument, FormatSelection, GoToReferences, QuickFix, RenameSymbol,
};
use futures::channel::oneshot;
use gpui::{App, Context, Entity, SharedString, Window};
use text::{Indent, Rope};

use super::{Asking, Workspace};
use crate::language_servers::{CodeAction, LanguageServers, Target};
use crate::quick_input::{ListItem, Pick};

/// What an [`crate::quick_input::Mode::Items`] or [`crate::quick_input::Mode::Text`] quick input was opened for.
pub(super) enum QuickPurpose {
    /// A file to attach to the agent's next message (Go to File's list).
    AttachFile,
    Rename {
        buffer: Entity<Buffer>,
        offset: usize,
        old: String,
    },
    CodeActions(Vec<CodeAction>),
    /// Branches to switch to (Source Control).
    Checkout(Vec<git::refs::Branch>),
    /// The address of a repository to clone.
    CloneFrom,
    /// A name for a new branch.
    CreateBranch,
    /// Branches to merge or delete.
    BranchFor(crate::source_control::BranchUse, Vec<git::refs::Branch>),
    /// Stashes to apply, pop or drop.
    Stash(crate::source_control::StashUse, Vec<git::history::Stash>),
    /// A message for a new stash.
    StashMessage {
        untracked: bool,
    },
    /// Commits from a file's history, to see what one changed.
    FileCommit(Vec<git::history::FileCommit>),
    /// The commit graph's menu for one commit.
    GraphCommit {
        oid: String,
        subject: String,
    },
    /// A name for a new branch at this commit.
    BranchAt(String),
    /// Something waits for the text typed.
    Answer(oneshot::Sender<String>),
    /// Something waits for the index of the row picked.
    Choose(oneshot::Sender<usize>),
    /// The same, for several rows.
    ChooseSome(oneshot::Sender<Vec<usize>>),
    /// What to do with the breakpoint spot on a line.
    BreakpointMenu {
        buffer: Entity<Buffer>,
        line: usize,
        actions: Vec<super::debug::BreakpointAction>,
    },
    /// How to indent a file; `None` to find out by itself.
    Indentation {
        buffer: Entity<Buffer>,
        choices: Vec<Option<Indent>>,
    },
    /// Reopen or save with another encoding.
    EncodingUse(Entity<Editor>),
    /// The encoding for that.
    Encoding {
        editor: Entity<Editor>,
        reopen: bool,
    },
    /// The line endings: LF, CRLF.
    LineEndings(Entity<Editor>),
    /// A breakpoint's condition, hit count or log message.
    BreakpointText {
        buffer: Entity<Buffer>,
        line: usize,
        field: super::debug::BreakpointField,
    },
    /// An expression to add to Watch.
    WatchExpression,
}

impl Workspace {
    /// The editor of an open tab showing `path` (every view of a file shares one
    /// document, so any of them will do).
    pub(super) fn editor_for_path(&self, path: &Path, cx: &App) -> Option<Entity<Editor>> {
        // The document's editor, also when its tab shows it another way (a preview, an
        // extension's editor of the file).
        self.all_tabs()
            .filter(|t| t.path(cx).as_deref() == Some(path))
            .find_map(|t| t.doc_editor().cloned())
    }

    /// The active editor and the language servers, or a message saying why not.
    pub(super) fn language_target(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Entity<LanguageServers>, Entity<Editor>)> {
        let servers = LanguageServers::global(cx)?;
        let editor = self.active_editor(cx)?;
        Some((servers, editor))
    }

    // ---------------------------------------------------------------- formatting

    pub(super) fn format_document(
        &mut self,
        _: &FormatDocument,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.format(false, window, cx);
    }

    pub(super) fn format_selection(
        &mut self,
        _: &FormatSelection,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.format(true, window, cx);
    }

    /// Formats the document, or the selection (the cursor's line when nothing is
    /// selected).
    fn format(&mut self, selection: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some((servers, editor)) = self.language_target(cx) else {
            return;
        };
        let (buffer, range) = {
            let e = editor.read(cx);
            let sel = e.primary();
            let range = if sel.is_empty() {
                let rope = e.rope();
                let line = rope.char_to_line(sel.head);
                rope.line_to_char(line)..rope.line_to_char(line) + text::line_len(rope, line)
            } else {
                sel.range()
            };
            (e.buffer().clone(), range)
        };
        let range = selection.then_some(range);
        let Some(task) = servers.update(cx, |s, cx| s.format(&buffer, range, cx)) else {
            let what = if selection {
                "a selection of this file"
            } else {
                "this file"
            };
            return self.notify_message(format!("Nothing here can format {what}."), cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Err(err) => this.notify_message(format!("Format: {err}"), cx),
                Ok(formatted) if formatted.edits.is_empty() => {}
                Ok(formatted) => {
                    let applied = editor.update(cx, |e, cx| {
                        e.apply_edits(&formatted.edits, formatted.version, window, cx)
                    });
                    if !applied {
                        this.notify_message(
                            "The file changed while it was being formatted; format it again."
                                .into(),
                            cx,
                        );
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    // ---------------------------------------------------------------- references

    /// Shift+F12: every reference to the symbol at the cursor, in a list to pick from.
    pub(super) fn go_to_references(
        &mut self,
        _: &GoToReferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((servers, editor)) = self.language_target(cx) else {
            return;
        };
        let (buffer, head, word) = {
            let e = editor.read(cx);
            let head = e.primary().head;
            let range = text::word_range(e.rope(), head);
            (e.buffer().clone(), head, e.rope().slice(range).to_string())
        };
        let Some(task) = servers.update(cx, |s, cx| s.references(&buffer, head, cx)) else {
            return self.notify_message(
                "No language server can find references in this file.".into(),
                cx,
            );
        };
        cx.spawn_in(window, async move |this, cx| {
            let targets = match task.await {
                Ok(targets) => targets,
                Err(err) => {
                    this.update(cx, |this, cx| {
                        this.notify_message(format!("References: {err}"), cx)
                    })
                    .ok();
                    return;
                }
            };
            if targets.is_empty() {
                this.update(cx, |this, cx| {
                    this.notify_message("No references found.".into(), cx)
                })
                .ok();
                return;
            }
            this.update_in(cx, |this, window, cx| {
                let count = targets.len();
                let prompt = format!(
                    "{count} reference{} to “{word}”",
                    if count == 1 { "" } else { "s" }
                );
                this.list_targets(targets, prompt, window, cx);
            })
            .ok();
        })
        .detach();
    }

    // ---------------------------------------------------------------- rename

    /// F2: asks for a new name for the symbol at the cursor, then renames it
    /// everywhere the server finds it.
    pub(super) fn rename_symbol(
        &mut self,
        _: &RenameSymbol,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((servers, editor)) = self.language_target(cx) else {
            return;
        };
        let (buffer, head) = {
            let e = editor.read(cx);
            (e.buffer().clone(), e.primary().head)
        };
        let Some(task) = servers.update(cx, |s, cx| s.prepare_rename(&buffer, head, cx)) else {
            return self.notify_message("No language server can rename in this file.".into(), cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Err(err) => this.notify_message(format!("Rename: {err}"), cx),
                Ok(None) => this.notify_message("Nothing here can be renamed.".into(), cx),
                Ok(Some(target)) => {
                    let (range, old) = (target.range, target.name);
                    let prompt = format!("New name for “{old}”, then Enter (Escape cancels)");
                    let purpose = QuickPurpose::Rename {
                        buffer,
                        offset: range.start,
                        old: old.clone(),
                    };
                    let asking = Asking {
                        prompt: Some(prompt.into()),
                        initial: Some(old),
                        confirm: "Rename to",
                        ..Asking::default()
                    };
                    this.ask_text(asking, window, cx);
                    this.quick_purpose = Some(purpose);
                }
            })
            .ok();
        })
        .detach();
    }

    fn rename_to(
        &mut self,
        buffer: Entity<Buffer>,
        offset: usize,
        old: String,
        new: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if new == old {
            return;
        }
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let Some(task) = servers.update(cx, |s, cx| s.rename(&buffer, offset, new.clone(), cx))
        else {
            return self.notify_message("The language server stopped; try again.".into(), cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let edit = match task.await {
                Ok(edit) => edit,
                Err(err) => {
                    this.update(cx, |this, cx| {
                        this.notify_message(format!("Rename: {err}"), cx)
                    })
                    .ok();
                    return;
                }
            };
            let Ok(applying) = this.update_in(cx, |this, window, cx| {
                this.apply_workspace_edit(edit, window, cx)
            }) else {
                return;
            };
            let result = applying.await;
            this.update(cx, |this, cx| {
                let message = match result {
                    Ok(applied) if applied.is_empty() => {
                        format!("Nothing to rename from “{old}”.")
                    }
                    Ok(applied) => format!("Renamed “{old}” to “{new}”: {}.", applied.summary()),
                    Err(err) => format!("Rename: {err}"),
                };
                this.notify_message(message, cx);
            })
            .ok();
        })
        .detach();
    }

    // ---------------------------------------------------------------- code actions

    /// Ctrl+.: the fixes and refactorings the server offers for the selection or the
    /// cursor, in a list to pick from.
    pub(super) fn quick_fix(&mut self, _: &QuickFix, window: &mut Window, cx: &mut Context<Self>) {
        let Some((servers, editor)) = self.language_target(cx) else {
            return;
        };
        let (buffer, range) = {
            let e = editor.read(cx);
            (e.buffer().clone(), e.primary().range())
        };
        let Some(task) = servers.update(cx, |s, cx| s.code_actions(&buffer, range, cx)) else {
            return self.notify_message(
                "No language server offers code actions for this file.".into(),
                cx,
            );
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                let actions = match result {
                    Ok(actions) if actions.is_empty() => {
                        return this.notify_message("No code actions available here.".into(), cx);
                    }
                    Ok(actions) => actions,
                    Err(err) => return this.notify_message(format!("Code actions: {err}"), cx),
                };
                let items = actions
                    .iter()
                    .enumerate()
                    .map(|(i, a)| ListItem {
                        label: a.title.clone(),
                        detail: a
                            .disabled
                            .as_ref()
                            .map(|reason| SharedString::from(format!("unavailable: {reason}")))
                            .unwrap_or_default(),
                        tag: a.kind.as_ref().map(|k| kind_label(k)),
                        pick: Pick::Item(i),
                    })
                    .collect();
                this.open_quick_list(items, "Code actions".into(), window, cx);
                this.quick_purpose = Some(QuickPurpose::CodeActions(actions));
            })
            .ok();
        })
        .detach();
    }

    fn run_code_action(&mut self, action: CodeAction, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(reason) = &action.disabled {
            return self.notify_message(format!("“{}” is unavailable: {reason}", action.title), cx);
        }
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let resolving = servers.read(cx).resolve_code_action(&action, cx);
        let title = action.title.clone();
        cx.spawn_in(window, async move |this, cx| {
            let outcome: Result<Option<String>, String> = async {
                let resolved = resolving.await?;
                let mut summary = None;
                if let Some(edit) = resolved.edit {
                    let edit = edit?;
                    let applying = this
                        .update_in(cx, |this, window, cx| {
                            this.apply_workspace_edit(edit, window, cx)
                        })
                        .map_err(|_| "the window closed".to_string())?;
                    summary = Some(applying.await?.summary());
                }
                if let Some(command) = resolved.command {
                    let running =
                        servers.update(cx, |s, cx| s.execute_command(resolved.server, command, cx));
                    running.await?;
                }
                Ok(summary)
            }
            .await;
            this.update(cx, |this, cx| match outcome {
                Ok(Some(summary)) => this.notify_message(format!("{title}: {summary}."), cx),
                Ok(None) => {}
                Err(err) => this.notify_message(format!("{title}: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// A pick from a list or prompt this module opened.
    pub(super) fn run_quick_purpose(
        &mut self,
        pick: Pick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (self.quick_purpose.take(), pick) {
            (
                Some(QuickPurpose::Rename {
                    buffer,
                    offset,
                    old,
                }),
                Pick::Text(new),
            ) => self.rename_to(buffer, offset, old, new, window, cx),
            (Some(QuickPurpose::CloneFrom), Pick::Text(address)) => {
                self.clone_from(&address, window, cx)
            }
            (Some(QuickPurpose::CodeActions(mut actions)), Pick::Item(i)) if i < actions.len() => {
                let action = actions.swap_remove(i);
                self.run_code_action(action, window, cx);
            }
            (
                Some(
                    purpose @ (QuickPurpose::Checkout(_)
                    | QuickPurpose::CreateBranch
                    | QuickPurpose::BranchFor(..)
                    | QuickPurpose::Stash(..)
                    | QuickPurpose::StashMessage { .. }
                    | QuickPurpose::FileCommit(_)
                    | QuickPurpose::GraphCommit { .. }
                    | QuickPurpose::BranchAt(_)),
                ),
                pick,
            ) => self.run_scm_pick(purpose, pick, window, cx),
            // Fails only if nothing waits any more.
            (Some(QuickPurpose::Answer(answer)), Pick::Text(text)) => {
                let _ = answer.send(text);
            }
            (Some(QuickPurpose::Choose(answer)), Pick::Item(i)) => {
                let _ = answer.send(i);
            }
            (Some(QuickPurpose::ChooseSome(answer)), Pick::Items(some)) => {
                let _ = answer.send(some);
            }
            (Some(QuickPurpose::Indentation { buffer, choices }), Pick::Item(i)) => {
                if let Some(choice) = choices.get(i).copied() {
                    buffer.update(cx, |b, cx| b.choose_indent(choice, cx));
                }
            }
            (Some(QuickPurpose::EncodingUse(editor)), Pick::Item(i)) => {
                self.encoding_list(editor, i == 0, window, cx)
            }
            (Some(QuickPurpose::Encoding { editor, reopen }), Pick::Item(i)) => {
                super::file_format::use_encoding(&editor, i, reopen, window, cx)
            }
            (Some(QuickPurpose::LineEndings(editor)), Pick::Item(i)) => {
                editor.update(cx, |e, cx| e.set_crlf(i == 1, cx))
            }
            (
                Some(QuickPurpose::BreakpointMenu {
                    buffer,
                    line,
                    actions,
                }),
                Pick::Item(i),
            ) => {
                if let Some(action) = actions.get(i).copied() {
                    self.breakpoint_action(buffer, line, action, window, cx);
                }
            }
            (
                Some(QuickPurpose::BreakpointText {
                    buffer,
                    line,
                    field,
                }),
                Pick::Text(text),
            ) => self.breakpoint_text(buffer, line, field, text, cx),
            (Some(QuickPurpose::WatchExpression), Pick::Text(text)) => {
                let text = text.trim().to_string();
                if !text.is_empty() {
                    self.add_watch(text, window, cx);
                }
            }
            _ => {}
        }
    }
}

/// List rows for references: the line of code, and where it is. Files not open are
/// read once each; a file that cannot be read still lists its references.
pub(super) fn reference_items(
    targets: Vec<Target>,
    open: Vec<(PathBuf, Rope)>,
    root: Option<&Path>,
) -> Vec<ListItem> {
    let mut texts: Vec<(PathBuf, Option<Rope>)> =
        open.into_iter().map(|(p, r)| (p, Some(r))).collect();
    let mut rows: Vec<(PathBuf, usize, usize, ListItem)> = Vec::with_capacity(targets.len());
    for target in targets {
        let rope = match texts.iter().find(|(p, _)| *p == target.path) {
            Some((_, rope)) => rope.clone(),
            None => {
                let rope = text::Document::open(&target.path).ok().map(|d| d.rope);
                texts.push((target.path.clone(), rope.clone()));
                rope
            }
        };
        let (line, col, code) = match &rope {
            Some(rope) => {
                let start = target.char_range(rope).start;
                let (line, col) = text::line_col(rope, start);
                let code: String = text::line_text(rope, line)
                    .trim()
                    .chars()
                    .take(200)
                    .collect();
                (line, col, code)
            }
            None => (
                target.range.start.line as usize,
                target.range.start.character as usize,
                String::new(),
            ),
        };
        let shown = root
            .and_then(|r| target.path.strip_prefix(r).ok())
            .unwrap_or(&target.path)
            .display()
            .to_string();
        let item = ListItem {
            label: if code.is_empty() {
                shown.clone().into()
            } else {
                code.into()
            },
            detail: format!("{shown}:{}", line + 1).into(),
            tag: None,
            pick: Pick::File {
                path: target.path.clone(),
                line: Some((line + 1, Some(col + 1))),
            },
        };
        rows.push((target.path, line, col, item));
    }
    rows.sort_by(|a, b| (&a.0, a.1, a.2).cmp(&(&b.0, b.1, b.2)));
    rows.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1 && a.2 == b.2);
    rows.into_iter().map(|(_, _, _, item)| item).collect()
}

/// A short word for a code action's kind.
fn kind_label(kind: &str) -> SharedString {
    let label = match kind.split('.').next().unwrap_or(kind) {
        "quickfix" => "fix",
        "refactor" => "refactor",
        "source" => "source",
        _ => return SharedString::default(),
    };
    label.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp::lsp_types::{Position, Range};

    #[test]
    fn references_are_listed_with_their_line_in_file_order() {
        let root = std::env::temp_dir().join("refs-root");
        let a = root.join("a.rs");
        let b = root.join("b.rs");
        let target = |path: &Path, line: u32, ch: u32| Target {
            path: path.to_path_buf(),
            range: Range::new(Position::new(line, ch), Position::new(line, ch + 1)),
            encoding: lsp::Encoding::Utf8,
        };
        let open = vec![
            (a.clone(), Rope::from("fn x() {}\n  let y = x();\n")),
            (b.clone(), Rope::from("x\n")),
        ];
        let items = reference_items(
            vec![
                target(&b, 0, 0),
                target(&a, 1, 10),
                target(&a, 0, 3),
                target(&a, 0, 3),
            ],
            open,
            Some(&root),
        );
        let detail: Vec<String> = items.iter().map(|i| i.detail.to_string()).collect();
        assert_eq!(detail.len(), 3, "the duplicate is dropped");
        assert_eq!(items[0].label.as_ref(), "fn x() {}");
        assert_eq!(items[1].label.as_ref(), "let y = x();");
        assert!(
            detail[0].ends_with("a.rs:1") && detail[2].ends_with("b.rs:1"),
            "{detail:?}"
        );
        assert_eq!(
            items[1].pick,
            Pick::File {
                path: a,
                line: Some((2, Some(11)))
            }
        );
    }

    #[test]
    fn kinds_get_short_labels() {
        assert_eq!(kind_label("refactor.extract").as_ref(), "refactor");
        assert_eq!(kind_label("x").as_ref(), "");
    }
}
