//! Cherry-pick, revert, checking out a commit, and tags.

use std::sync::{Arc, Mutex};

use git::pick::{self, Replayed};
use git::{Head, ops};
use gpui::{Context, PromptLevel, Window, prelude::*};

use super::{Replay, ScmEvent, SourceControl, Tag, short_oid, usual_remote};

/// What a tag is picked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagUse {
    Delete,
    Push,
}

/// "Cherry-Pick" or "Revert", as messages name it.
fn name(what: Replay) -> &'static str {
    match what {
        Replay::CherryPick => "Cherry-Pick",
        Replay::Revert => "Revert",
    }
}

impl SourceControl {
    /// Cherry-picks or reverts a commit of the graph on the current branch.
    pub fn replay(&mut self, what: Replay, oid: String, subject: String, cx: &mut Context<Self>) {
        let doing = match what {
            Replay::CherryPick => "cherry-picking",
            Replay::Revert => "reverting",
        };
        if !self.check_ready(cx) || !self.settled(doing, cx) {
            return;
        }
        // Conflicts leave git's message for the commit, which goes into the message box.
        let prepared: Arc<Mutex<Option<String>>> = Arc::default();
        let found = prepared.clone();
        let subject: String = subject.chars().take(80).collect();
        self.run_op_then(
            name(what),
            cx,
            move |git, root, cancel| {
                Ok(Some(match pick::replay(git, root, what, &oid, cancel)? {
                    Replayed::Done => match what {
                        Replay::CherryPick => format!("Cherry-picked “{subject}”."),
                        Replay::Revert => format!("Reverted “{subject}” with a new commit."),
                    },
                    Replayed::Nothing => {
                        format!("Nothing to do: the branch already has the result of {doing} “{subject}”.")
                    }
                    Replayed::Conflicts => {
                        if let Ok(mut slot) = found.lock() {
                            *slot = ops::merge_message(git, root).ok().flatten();
                        }
                        format!(
                            "The {} stopped on conflicts: resolve the files under Merge Changes, stage them and commit (or run Git: Abort Cherry-Pick or Revert).",
                            name(what).to_lowercase()
                        )
                    }
                }))
            },
            move |this, _, cx| {
                let message = prepared.lock().ok().and_then(|mut m| m.take());
                if let Some(message) = message {
                    this.offer_message(message, cx);
                }
            },
        );
    }

    /// Asks, then puts the files back as they were before the cherry-pick or revert.
    pub(super) fn abort_replay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let waiting =
            cx.background_spawn(async move { pick::replay_in_progress(&git, &repo.root) });
        cx.spawn_in(window, async move |this, cx| {
            let what = match waiting.await {
                Ok(Some(what)) => what,
                other => {
                    let why = match other {
                        Err(err) => format!("Abort: {err}"),
                        Ok(_) => "There is no cherry-pick or revert to abort.".into(),
                    };
                    this.update(cx, |this, cx| this.say(why, cx)).ok();
                    return;
                }
            };
            let answer = this.update_in(cx, |_, window, cx| {
                crate::questions::ask(
                    PromptLevel::Warning,
                    &format!("Abort the {}?", name(what).to_lowercase()),
                    Some("Files go back to how they were before it: conflict resolutions and other changes made since are lost."),
                    &["Abort", "Cancel"],
                    window, cx,
                )
            });
            if let Ok(answer) = answer
                && answer.await == Ok(0)
            {
                this.update(cx, |this, cx| {
                    this.run_op_then(
                        "Abort",
                        cx,
                        move |git, root, _| {
                            pick::abort_replay(git, root, what)?;
                            let what = name(what).to_lowercase();
                            Ok(Some(format!("The {what} was aborted.")))
                        },
                        |this, ok, cx| {
                            if ok {
                                this.withdraw_message(cx);
                            }
                        },
                    );
                })
                .ok();
            }
        })
        .detach();
    }

    /// Checks out a commit of the graph, on no branch.
    pub fn checkout_commit(&mut self, oid: String, cx: &mut Context<Self>) {
        if !self.check_ready(cx) || !self.settled("checking out a commit", cx) {
            return;
        }
        self.run_op("Check Out", cx, move |git, root, _| {
            pick::checkout_commit(git, root, &oid)?;
            Ok(Some(format!(
                "At {}, on no branch: create a branch to keep commits you make here.",
                short_oid(&oid)
            )))
        });
    }

    // ------------------------------------------------------------------- tags

    /// Create Tag: at the commit HEAD is at.
    pub(super) fn tag_head(&mut self, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        match self.head_oid().map(String::from) {
            Some(oid)
                if !matches!(self.status.as_ref().map(|s| &s.head), Some(Head::Unborn(_))) =>
            {
                cx.emit(ScmEvent::AskTag(oid))
            }
            _ => self.say("Make a first commit first.".into(), cx),
        }
    }

    pub fn create_tag(
        &mut self,
        name: String,
        message: String,
        oid: String,
        cx: &mut Context<Self>,
    ) {
        self.run_op("Create Tag", cx, move |git, root, _| {
            let (name, message) = (name.trim(), message.trim());
            let message = (!message.is_empty()).then_some(message);
            pick::create_tag(git, root, name, &oid, message)?;
            Ok(Some(format!("Tagged {} “{name}”.", short_oid(&oid))))
        });
    }

    /// Lists the tags to delete or push (shown by the workspace).
    pub(super) fn pick_tag(&mut self, purpose: TagUse, cx: &mut Context<Self>) {
        if !self.check_ready(cx) {
            return;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let list = cx.background_spawn(async move { pick::tags(&git, &repo.root) });
        cx.spawn(async move |this, cx| {
            let list = list.await;
            this.update(cx, |this, cx| match list {
                Ok(list) if list.is_empty() => this.say("There are no tags.".into(), cx),
                Ok(list) => cx.emit(ScmEvent::PickTag(purpose, list)),
                Err(err) => this.say(format!("Tags could not be listed: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Asks, then deletes or pushes the tag picked.
    pub fn tag_picked(
        &mut self,
        purpose: TagUse,
        tag: Tag,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let remotes = cx.background_spawn(async move {
            match purpose {
                TagUse::Delete => Vec::new(),
                TagUse::Push => ops::remotes(&git, &repo.root).unwrap_or_default(),
            }
        });
        cx.spawn_in(window, async move |this, cx| {
            let remote = usual_remote(remotes.await);
            let (question, detail, yes) = match (purpose, &remote) {
                (TagUse::Delete, _) => (
                    format!("Delete the tag “{}”?", tag.name),
                    "Only on this computer: a copy that was pushed stays on the remote.",
                    "Delete Tag",
                ),
                (TagUse::Push, Some(remote)) => (
                    format!("Push the tag “{}” to “{remote}”?", tag.name),
                    "Everyone who can read that repository will see it.",
                    "Push Tag",
                ),
                (TagUse::Push, None) => {
                    let why = "There is no remote named “origin” and not exactly one other: push the tag in the terminal.";
                    this.update(cx, |this, cx| this.say(why.into(), cx)).ok();
                    return;
                }
            };
            let answer = this.update_in(cx, |_, window, cx| {
                crate::questions::ask(PromptLevel::Warning, &question, Some(detail), &[yes, "Cancel"], window, cx)
            });
            let Ok(answer) = answer else { return };
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                this.run_op(yes, cx, move |git, root, cancel| {
                    Ok(Some(match remote {
                        None => {
                            pick::delete_tag(git, root, &tag)?;
                            format!("Deleted the tag “{}”.", tag.name)
                        }
                        Some(remote) => {
                            pick::push_tag(git, root, &remote, &tag, cancel)?;
                            format!("Pushed the tag “{}” to “{remote}”.", tag.name)
                        }
                    }))
                });
            })
            .ok();
        })
        .detach();
    }
}
