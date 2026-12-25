//! Source Control commands beyond staging and committing: stashes, merging,
//! rebasing and deleting branches, undoing the last commit, aborting a merge, a
//! file's history and blame.
//!
//! Each one that can lose work asks first, and each checks right before it runs that
//! what it acts on is still what the user picked (the stash list, HEAD), since a
//! terminal may have changed the repository meanwhile.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use git::history::{Blame, FileCommit, Stash};
use git::{GitError, Head, Kind, RepoPath, ops};
use gpui::{Context, Entity, PromptLevel, Task, Window, prelude::*};

use editor::Buffer;

use super::{Compare, Rev, ScmEvent, SourceControl, State};

/// What a rebase that stopped says.
const REBASE_STOPPED: &str = "The rebase stopped on conflicts: resolve the files under Merge Changes, stage them, then Continue Rebase (or Git: Abort Rebase).";

/// Files larger than this are not blamed.
const MAX_BLAME_BYTES: usize = 8 * 1024 * 1024;

/// Where the commit graph reads from.
#[derive(Clone)]
pub struct GraphSource {
    pub git: git::Git,
    /// The repository's top folder.
    pub root: PathBuf,
    /// The commit HEAD is at.
    pub head: Option<String>,
    /// HEAD is not on a branch (it is then labeled on its own).
    pub detached: bool,
}

/// What a branch is picked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BranchUse {
    Merge,
    Delete,
    /// Rebase the current branch onto it.
    Rebase,
}

/// What a stash is picked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StashUse {
    Apply,
    Pop,
    Drop,
}

impl StashUse {
    pub fn prompt(self) -> &'static str {
        match self {
            StashUse::Apply => "Pick a stash to apply",
            StashUse::Pop => "Pick a stash to pop (apply, then drop it)",
            StashUse::Drop => "Pick a stash to drop",
        }
    }
}

impl SourceControl {
    pub(super) fn check_ready(&mut self, cx: &mut Context<Self>) -> bool {
        if self.state == State::Ready && self.status.is_some() {
            return true;
        }
        let reason = if self.state == State::Ready {
            "Source Control is still reading the repository.".to_string()
        } else {
            self.unavailable_reason()
        };
        self.say(reason, cx);
        false
    }

    /// Open documents in the repository with unsaved changes, by name.
    pub(super) fn unsaved_in_repo(&mut self, cx: &gpui::App) -> Vec<String> {
        let Some(root) = self.repo.as_ref().map(|r| r.root.clone()) else {
            return Vec::new();
        };
        self.open_buffers()
            .iter()
            .filter_map(|b| {
                let doc = b.read(cx).doc();
                let path = doc.path.as_deref()?;
                (doc.dirty && path.starts_with(&root)).then(|| doc.file_name())
            })
            .collect()
    }

    // ------------------------------------------------------------------ stash

    /// Stash (and Stash Including New Files): asks for a message, after warning that
    /// unsaved edits are not part of it.
    pub(super) fn stash(&mut self, untracked: bool, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let Some(status) = &self.status else {
            return;
        };
        if status.entries.iter().any(|e| e.conflict.is_some()) {
            return self.say("Resolve the merge conflicts before stashing.".into(), cx);
        }
        let any = status.entries.iter().any(|e| {
            e.staged.is_some()
                || e.unstaged
                    .is_some_and(|k| untracked || k != Kind::Untracked)
        });
        if !any {
            return self.say(
                if untracked {
                    "There are no changes to stash."
                } else {
                    "There are no changes to stash (new files are only stashed by Stash (Include Untracked))."
                }
                .into(),
                cx,
            );
        }
        let unsaved = self.unsaved_in_repo(cx);
        if unsaved.is_empty() {
            return cx.emit(ScmEvent::AskStashMessage { untracked });
        }
        let answer = crate::questions::ask(
            PromptLevel::Warning,
            "Some files have unsaved changes. They are not stashed: only what is saved is. Stash anyway?",
            Some(&super::list_detail(&unsaved)),
            &["Stash Anyway", "Cancel"],
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |_, cx| cx.emit(ScmEvent::AskStashMessage { untracked }))
                    .ok();
            }
        })
        .detach();
    }

    /// Makes the stash, with the message typed after [`ScmEvent::AskStashMessage`].
    pub fn stash_with_message(&mut self, message: String, untracked: bool, cx: &mut Context<Self>) {
        self.run_op("Stash", cx, move |git, root, _| {
            let saved = ops::stash_push(git, root, Some(&message), untracked)?;
            Ok(Some(
                if saved {
                    "Stashed your changes."
                } else {
                    "There were no changes to stash."
                }
                .into(),
            ))
        });
    }

    /// Apply Latest Stash / Pop Latest Stash.
    pub(super) fn apply_latest_stash(&mut self, pop: bool, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let label = if pop { "Pop Stash" } else { "Apply Stash" };
        self.run_op(label, cx, move |git, root, _| {
            let list = ops::stashes(git, root)?;
            let Some(latest) = list.first() else {
                return Ok(Some("There are no stashes.".into()));
            };
            ops::stash_apply(git, root, latest, pop)?;
            Ok(Some(format!("{}: “{}”.", label, latest.message)))
        });
    }

    /// Lists the stashes to pick one for `purpose` (shown by the workspace).
    pub(super) fn pick_stash(&mut self, purpose: StashUse, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let list = cx.background_spawn(async move { ops::stashes(&git, &repo.root) });
        cx.spawn(async move |this, cx| {
            let list = list.await;
            this.update(cx, |this, cx| match list {
                Ok(list) if list.is_empty() => this.say("There are no stashes.".into(), cx),
                Ok(list) => cx.emit(ScmEvent::PickStash(purpose, list)),
                Err(err) => this.say(format!("Stashes could not be listed: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Applies, pops or drops the stash picked; dropping asks first.
    pub fn stash_picked(
        &mut self,
        purpose: StashUse,
        stash: Stash,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match purpose {
            StashUse::Apply | StashUse::Pop => {
                let pop = purpose == StashUse::Pop;
                let label = if pop { "Pop Stash" } else { "Apply Stash" };
                self.run_op(label, cx, move |git, root, _| {
                    ops::stash_apply(git, root, &stash, pop)?;
                    Ok(Some(format!("{label}: “{}”.", stash.message)))
                });
            }
            StashUse::Drop => {
                let answer = crate::questions::ask(
                    PromptLevel::Warning,
                    &format!("Drop the stash “{}”?", stash.message),
                    Some("Its changes are deleted. This cannot be undone."),
                    &["Drop Stash", "Cancel"],
                    window,
                    cx,
                );
                cx.spawn(async move |this, cx| {
                    if answer.await != Ok(0) {
                        return;
                    }
                    this.update(cx, |this, cx| {
                        this.run_op("Drop Stash", cx, move |git, root, _| {
                            ops::stash_drop(git, root, &stash)?;
                            Ok(Some(format!("Dropped “{}”.", stash.message)))
                        });
                    })
                    .ok();
                })
                .detach();
            }
        }
    }

    // ------------------------------------------------------------ branches

    /// Lists the branches to merge or delete (shown by the workspace): any other
    /// branch to merge, other local branches to delete.
    pub(super) fn pick_branch_for(&mut self, purpose: BranchUse, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let unborn = matches!(self.status.as_ref().map(|s| &s.head), Some(Head::Unborn(_)));
        if unborn && purpose != BranchUse::Delete {
            return self.say("Make a first commit first.".into(), cx);
        }
        if purpose == BranchUse::Rebase && !self.rebase_ready(cx) {
            return;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let list = cx.background_spawn(async move { ops::branches(&git, &repo.root) });
        cx.spawn(async move |this, cx| {
            let list = list.await;
            this.update(cx, |this, cx| match list {
                Ok(list) => {
                    let list: Vec<_> = list
                        .into_iter()
                        .filter(|b| !b.current && (purpose != BranchUse::Delete || !b.remote))
                        .collect();
                    if list.is_empty() {
                        this.say("There are no other branches.".into(), cx);
                    } else {
                        cx.emit(ScmEvent::PickBranchFor(purpose, list));
                    }
                }
                Err(err) => this.say(format!("Branches could not be listed: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Merges or deletes the branch picked.
    pub fn branch_picked(
        &mut self,
        purpose: BranchUse,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match purpose {
            BranchUse::Merge => self.merge(name, cx),
            BranchUse::Delete => self.delete_branch(name, window, cx),
            BranchUse::Rebase => self.rebase(name, window, cx),
        }
    }

    fn merge(&mut self, name: String, cx: &mut Context<Self>) {
        // A merge that stops on conflicts leaves git's message for the merge commit,
        // which goes into the message box.
        let prepared: Arc<Mutex<Option<String>>> = Arc::default();
        let found = prepared.clone();
        self.run_op_then(
            "Merge",
            cx,
            move |git, root, cancel| match ops::merge(git, root, &name, cancel) {
                Ok(()) => Ok(Some(format!("Merged “{name}”."))),
                Err(err) if matches!(err, GitError::Failed { .. }) => {
                    if !ops::merge_in_progress(git, root)? {
                        return Err(err);
                    }
                    if let Ok(mut slot) = found.lock() {
                        *slot = ops::merge_message(git, root).ok().flatten();
                    }
                    Ok(Some(format!(
                        "Merging “{name}” stopped on conflicts: resolve the files under Merge Changes, stage them and commit (or run Git: Abort Merge)."
                    )))
                }
                Err(err) => Err(err),
            },
            move |this, _, cx| {
                let message = prepared.lock().ok().and_then(|mut m| m.take());
                if let Some(message) = message {
                    this.offer_message(message, cx);
                }
            },
        );
    }

    fn delete_branch(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let check = name.clone();
        let merged =
            cx.background_spawn(async move { ops::branch_merged(&git, &repo.root, &check) });
        cx.spawn_in(window, async move |this, cx| {
            let merged = merged.await;
            this.update_in(cx, |this, window, cx| {
                let run = |this: &mut Self, name: String, cx: &mut Context<Self>| {
                    this.run_op("Delete Branch", cx, move |git, root, _| {
                        ops::delete_branch(git, root, &name)?;
                        Ok(Some(format!("Deleted “{name}”.")))
                    });
                };
                match merged {
                    Ok(true) => run(this, name, cx),
                    Ok(false) => {
                        let answer = crate::questions::ask(
                            PromptLevel::Warning,
                            &format!("“{name}” has commits that are not in the current branch. Delete it anyway?"),
                            Some("No branch will point at those commits any more. Git keeps them for a while (see git reflog), then they are gone."),
                            &["Delete Branch", "Cancel"],
                            window, cx,
                        );
                        cx.spawn(async move |this, cx| {
                            if answer.await == Ok(0) {
                                this.update(cx, |this, cx| run(this, name, cx)).ok();
                            }
                        })
                        .detach();
                    }
                    Err(err) => this.say(format!("Delete Branch: {err}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------ commits

    /// Undo Last Commit: the branch goes back one commit and its changes stay staged;
    /// its message returns to the message box. Asks first if it was already pushed.
    pub(super) fn undo_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let Some(status) = &self.status else {
            return;
        };
        let Some(head) = status.head_oid.clone() else {
            return self.say("There is no commit to undo.".into(), cx);
        };
        if status.entries.iter().any(|e| e.conflict.is_some()) {
            return self.say("Finish or abort the merge first.".into(), cx);
        }
        let pushed = status
            .upstream
            .clone()
            .filter(|_| status.ahead == 0 && matches!(status.head, Head::Branch(_)));
        let Some(upstream) = pushed else {
            return self.start_undo(head, cx);
        };
        let answer = crate::questions::ask(
            PromptLevel::Warning,
            &format!("The last commit is already pushed to “{upstream}”. Undo it anyway?"),
            Some(
                "Your branch will no longer have it, so the next push needs it back (or a force push).",
            ),
            &["Undo Commit", "Cancel"],
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await == Ok(0) {
                this.update(cx, |this, cx| this.start_undo(head, cx)).ok();
            }
        })
        .detach();
    }

    fn start_undo(&mut self, head: String, cx: &mut Context<Self>) {
        let message: Arc<Mutex<Option<String>>> = Arc::default();
        let found = message.clone();
        self.run_op_then(
            "Undo Commit",
            cx,
            move |git, root, _| {
                let text = ops::undo_commit(git, root, &head)?;
                if let Ok(mut slot) = found.lock() {
                    *slot = Some(text);
                }
                Ok(Some(
                    "Undid the last commit: its changes are staged.".into(),
                ))
            },
            move |this, ok, cx| {
                let text = message.lock().ok().and_then(|mut m| m.take());
                if let (true, Some(text)) = (ok, text) {
                    this.offer_message(text, cx);
                }
            },
        );
    }

    /// Puts `text` in the commit message box, unless something is typed there.
    pub(super) fn offer_message(&mut self, text: String, cx: &mut Context<Self>) {
        if self.message.read(cx).rope().len_chars() == 0 {
            self.offered = Some(text.clone());
            self.set_message = Some(text);
            cx.notify();
        }
    }

    /// Takes the offered message back, unless it was edited: what it was for is aborted.
    pub(super) fn withdraw_message(&mut self, cx: &mut Context<Self>) {
        if let Some(offered) = self.offered.take()
            && *self.message.read(cx).rope() == offered.as_str()
        {
            self.set_message = Some(String::new());
            cx.notify();
        }
    }

    /// Abort Merge: asks, then puts the files back as they were before the merge.
    pub(super) fn abort_merge(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let merging = cx.background_spawn(async move { ops::merge_in_progress(&git, &repo.root) });
        cx.spawn_in(window, async move |this, cx| {
            let merging = merging.await;
            this.update_in(cx, |this, window, cx| match merging {
                Ok(false) => this.say("There is no merge to abort.".into(), cx),
                Err(err) => this.say(format!("Abort Merge: {err}"), cx),
                Ok(true) => {
                    let answer = crate::questions::ask(
                        PromptLevel::Warning,
                        "Abort the merge?",
                        Some("Files go back to how they were before the merge: conflict resolutions and other changes made since are lost."),
                        &["Abort Merge", "Cancel"],
                        window, cx,
                    );
                    cx.spawn(async move |this, cx| {
                        if answer.await != Ok(0) {
                            return;
                        }
                        this.update(cx, |this, cx| {
                            this.run_op_then(
                                "Abort Merge",
                                cx,
                                |git, root, _| {
                                    ops::abort_merge(git, root)?;
                                    Ok(Some("The merge was aborted.".into()))
                                },
                                |this, ok, cx| {
                                    if ok {
                                        this.withdraw_message(cx);
                                    }
                                },
                            );
                        })
                        .ok();
                    })
                    .detach();
                }
            })
            .ok();
        })
        .detach();
    }

    // ----------------------------------------------------------------- rebase

    /// Whether a rebase can start: none running, nothing uncommitted (a rebase
    /// rewrites the files), no unsaved files in the repository.
    fn rebase_ready(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(status) = &self.status else {
            return false;
        };
        let changed = status
            .entries
            .iter()
            .any(|e| e.staged.is_some() || e.unstaged.is_some_and(|k| k != Kind::Untracked));
        if !self.settled("rebasing", cx) {
            return false;
        }
        if changed {
            self.say("Commit or stash your changes before rebasing.".into(), cx);
        }
        !changed
    }

    /// Whether git may change the repository's files now, to do `what` ("rebasing"):
    /// nothing waits for conflicts to be resolved, and no file in it has unsaved edits.
    pub(super) fn settled(&mut self, what: &str, cx: &mut Context<Self>) -> bool {
        let Some(status) = &self.status else {
            return false;
        };
        let why = if status.rebasing {
            "A rebase is already stopped: continue or abort it first.".to_string()
        } else if status.entries.iter().any(|e| e.conflict.is_some()) {
            "Resolve the merge conflicts first.".to_string()
        } else {
            let unsaved = self.unsaved_in_repo(cx);
            if unsaved.is_empty() {
                return true;
            }
            format!(
                "Save or close these files before {what}: {}.",
                unsaved.join(", ")
            )
        };
        self.say(why, cx);
        false
    }

    /// Rebases the current branch onto `onto`, asking first when that rewrites
    /// commits already pushed.
    fn rebase(&mut self, onto: String, window: &mut Window, cx: &mut Context<Self>) {
        // Checked again: files may have changed while the list was open.
        if !self.check_ready(cx) || !self.rebase_ready(cx) {
            return;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let check = onto.clone();
        let pushed =
            cx.background_spawn(
                async move { ops::pushed_commits_rewritten(&git, &repo.root, &check) },
            );
        cx.spawn_in(window, async move |this, cx| {
            let pushed = pushed.await;
            this.update_in(cx, |this, window, cx| match pushed {
                Ok(0) => this.start_rebase(onto, cx),
                Ok(n) => {
                    let what = if n == 1 {
                        "1 commit that is".to_string()
                    } else {
                        format!("{n} commits that are")
                    };
                    let answer = crate::questions::ask(
                        PromptLevel::Warning,
                        &format!("Rebasing onto “{onto}” rewrites {what} already pushed. Rebase anyway?"),
                        Some("Pushing the branch afterwards needs a force push, which replaces those commits for everyone who has them."),
                        &["Rebase", "Cancel"],
                        window, cx,
                    );
                    cx.spawn(async move |this, cx| {
                        if answer.await == Ok(0) {
                            this.update(cx, |this, cx| this.start_rebase(onto, cx)).ok();
                        }
                    })
                    .detach();
                }
                Err(err) => this.say(format!("Rebase: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn start_rebase(&mut self, onto: String, cx: &mut Context<Self>) {
        let Some(git_dir) = self.repo.as_ref().map(|r| r.git_dir.clone()) else {
            return;
        };
        self.run_op("Rebase", cx, move |git, root, cancel| {
            match ops::rebase(git, root, &onto, cancel) {
                Ok(()) => Ok(Some(format!("Rebased onto “{onto}”."))),
                Err(GitError::Failed { .. }) if git::repo::rebase_in_progress(&git_dir) => {
                    Ok(Some(REBASE_STOPPED.to_string()))
                }
                Err(err) => Err(err),
            }
        });
    }

    /// Commits the resolved files and goes on with the rebase (the Commit button
    /// while a rebase is stopped).
    pub(super) fn continue_rebase(&mut self, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let Some(status) = &self.status else {
            return;
        };
        if !status.rebasing {
            return self.say("There is no rebase to continue.".into(), cx);
        }
        if status.entries.iter().any(|e| e.conflict.is_some()) {
            return self.say(
                "Resolve the conflicts and stage the files before continuing.".into(),
                cx,
            );
        }
        if status
            .entries
            .iter()
            .any(|e| e.unstaged.is_some_and(|k| k != Kind::Untracked))
        {
            return self.say(
                "Stage your changes (or discard them) before continuing the rebase.".into(),
                cx,
            );
        }
        let Some(git_dir) = self.repo.as_ref().map(|r| r.git_dir.clone()) else {
            return;
        };
        self.run_op(
            "Continue Rebase",
            cx,
            move |git, root, cancel| match ops::continue_rebase(git, root, cancel) {
                Ok(()) => Ok(Some("The rebase is finished.".into())),
                Err(GitError::Failed { .. }) if git::repo::rebase_in_progress(&git_dir) => {
                    Ok(Some(REBASE_STOPPED.to_string()))
                }
                Err(err) => Err(err),
            },
        );
    }

    pub(super) fn abort_rebase(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        if !self.status.as_ref().is_some_and(|s| s.rebasing) {
            return self.say("There is no rebase to abort.".into(), cx);
        }
        let answer = crate::questions::ask(
            PromptLevel::Warning,
            "Abort the rebase?",
            Some(
                "The branch goes back to where it was before the rebase: conflict resolutions made since are lost.",
            ),
            &["Abort Rebase", "Cancel"],
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                this.run_op("Abort Rebase", cx, |git, root, _| {
                    ops::abort_rebase(git, root)?;
                    Ok(Some("The rebase was aborted.".into()))
                });
            })
            .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------------ graph

    /// What the commit graph reads from, or why it can't be shown.
    pub fn graph_source(&self) -> Result<GraphSource, String> {
        if self.state != State::Ready {
            return Err(self.unavailable_reason());
        }
        let Some(status) = &self.status else {
            return Err("Source Control is still reading the repository.".into());
        };
        if matches!(status.head, Head::Unborn(_)) {
            return Err("There are no commits yet.".into());
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.as_ref()) else {
            return Err(self.unavailable_reason());
        };
        Ok(GraphSource {
            git,
            root: repo.root.clone(),
            head: status.head_oid.clone(),
            detached: matches!(status.head, Head::Detached(_)),
        })
    }

    /// Makes branch `name` at commit `oid` (from the commit graph), without switching.
    pub fn create_branch_at(&mut self, name: String, oid: String, cx: &mut Context<Self>) {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        self.run_op("Create Branch", cx, move |git, root, _| {
            let name = ops::check_branch_name(git, root, &name)?;
            ops::create_branch_at(git, root, &name, &oid)?;
            Ok(Some(format!(
                "Created “{name}” at {}.",
                super::short_oid(&oid)
            )))
        });
    }

    // ------------------------------------------------------------------ blame

    /// The commit HEAD is at, when known (blame is redone when it changes).
    pub fn head_oid(&self) -> Option<&str> {
        self.status.as_ref()?.head_oid.as_deref()
    }

    /// Lists the commits that changed `active` (following renames), to pick one and
    /// see what it changed.
    pub(super) fn file_history(&mut self, active: Option<PathBuf>, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let Some(active) = active else {
            return self.say("Open a file to see its history.".into(), cx);
        };
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let Some(path) = RepoPath::from_path(&repo.root, &active) else {
            return self.say("This file is not in the repository.".into(), cx);
        };
        let name: gpui::SharedString = path.display().into();
        let status = self.status.as_ref();
        if status.is_some_and(|s| s.head_oid.is_none()) {
            return self.say("There are no commits yet.".into(), cx);
        }
        let new = status.is_some_and(|s| {
            s.entries
                .iter()
                .any(|e| e.path == path && e.unstaged == Some(Kind::Untracked))
        });
        if new {
            return self.say(format!("“{name}” is new: it has no history yet."), cx);
        }
        self.history_cancel.cancel();
        self.history_cancel = git::Cancel::default();
        let cancel = self.history_cancel.clone();
        let list =
            cx.background_spawn(async move { ops::file_history(&git, &repo.root, &path, &cancel) });
        cx.spawn(async move |this, cx| {
            let list = list.await;
            this.update(cx, |this, cx| match list {
                Ok(list) if list.is_empty() => {
                    this.say(format!("No commit has changed “{name}”."), cx)
                }
                Ok(list) => cx.emit(ScmEvent::PickFileCommit(name, list)),
                Err(GitError::Cancelled) => {}
                Err(err) => this.say(format!("The file's history could not be read: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// What `commit` changed in its file: the version before it beside its own. `None`
    /// if the file's name can't be a path here.
    pub fn file_commit_change(&self, commit: &FileCommit) -> Option<(PathBuf, Compare)> {
        // A file the commit added has no earlier version, even when the commit has a
        // parent.
        let before = commit
            .parent
            .as_deref()
            .filter(|_| commit.status != 'A')
            .map(|parent| (parent, commit.old_path.as_ref().unwrap_or(&commit.path)));
        self.commit_change(&commit.oid, before, &commit.path)
    }

    /// What commit `oid` changed in the file at `path` (its name in that commit):
    /// `before` is the commit with the earlier version, and the file's name there.
    pub fn commit_change(
        &self,
        oid: &str,
        before: Option<(&str, &RepoPath)>,
        path: &RepoPath,
    ) -> Option<(PathBuf, Compare)> {
        let file = path.to_path(&self.repo.as_ref()?.root)?;
        let compare = Compare::Versions {
            old: before.map(|(parent, p)| (Rev::Commit(parent.to_string()), p.clone())),
            new: Some((Rev::Commit(oid.to_string()), path.clone())),
        };
        Some((file, compare))
    }

    /// The repository's top folder, if there is one.
    pub fn repo_root(&self) -> Option<&std::path::Path> {
        self.repo.as_ref().map(|r| r.root.as_path())
    }

    /// Who last changed each line of `buffer`'s text as it is now (version given), in
    /// the background. `None` when it can't be blamed: not in a trusted repository, a
    /// new file, no commits yet, or too large. Starting one cancels the one before.
    pub fn blame(
        &mut self,
        buffer: &Entity<Buffer>,
        cx: &mut Context<Self>,
    ) -> Option<(u64, Task<Result<Blame, GitError>>)> {
        if self.state != State::Ready {
            return None;
        }
        let status = self.status.as_ref()?;
        status.head_oid.as_ref()?;
        let (git, repo) = (self.git().cloned()?, self.repo.clone()?);
        let b = buffer.read(cx);
        let doc = b.doc();
        let path = RepoPath::from_path(&repo.root, doc.path.as_deref()?)?;
        let untracked = status.entries.iter().any(|e| {
            e.path == path && (e.unstaged == Some(Kind::Untracked) || e.staged == Some(Kind::Added))
        });
        if untracked || doc.rope.len_bytes() > MAX_BLAME_BYTES {
            return None;
        }
        let version = b.version();
        let text = doc.rope.clone();
        let (encoding, bom, crlf) = (doc.encoding, doc.bom, doc.crlf);
        self.blame_cancel.cancel();
        self.blame_cancel = git::Cancel::default();
        let cancel = self.blame_cancel.clone();
        Some((
            version,
            cx.background_spawn(async move {
                let bytes = text::encode_text(&text.to_string(), encoding, bom, crlf)
                    .map_err(|e| GitError::Parse(e.to_string()))?;
                ops::blame(&git, &repo.root, &path, bytes, &cancel)
            }),
        ))
    }
}
