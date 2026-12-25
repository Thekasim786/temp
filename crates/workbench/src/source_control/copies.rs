//! What the agent panel needs of the repository for its copies ([`git::copies`]).

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use git::copies::{self, BroughtIn, WorkCopy};
use git::{Git, GitError, ops};
use gpui::{App, Context};

use super::{SourceControl, State};

impl SourceControl {
    /// Git and the repository's top folder, once it is known, trusted and usable.
    pub(crate) fn copies_repo(&self) -> Option<(Git, PathBuf)> {
        if self.state != State::Ready {
            return None;
        }
        Some((self.git().cloned()?, self.repo.as_ref()?.root.clone()))
    }

    /// Commits what changed in `copy` with `message` and merges it into the user's files,
    /// left for them to commit. `root` is the repository the copy is of. `then` gets what
    /// came of it. Returns whether it started.
    pub(crate) fn bring_in(
        &mut self,
        copy: WorkCopy,
        message: String,
        root: PathBuf,
        cx: &mut Context<Self>,
        then: impl FnOnce(Option<BroughtIn>, &mut App) + 'static,
    ) -> bool {
        if self.repo.as_ref().is_none_or(|repo| repo.root != root) {
            return false;
        }
        let unsaved = self.unsaved_in_repo(cx);
        if !unsaved.is_empty() {
            self.say(
                format!(
                    "Save or revert your changes first ({}): bringing changes in can change \
                     these files.",
                    unsaved.join(", ")
                ),
                cx,
            );
            return false;
        }
        // What came of it, and git's message for the merge commit.
        type Done = (BroughtIn, Option<String>);
        let done: Arc<Mutex<Option<Done>>> = Arc::default();
        let result = done.clone();
        self.run_op_then(
            "Bring In",
            cx,
            move |git, root, cancel| {
                copies::save(git, root, &copy, &message, cancel)?;
                let brought = copies::bring_in(git, root, &copy, cancel)?;
                let prepared = match brought {
                    BroughtIn::Nothing => None,
                    _ => ops::merge_message(git, root).ok().flatten(),
                };
                let mut slot = done.lock().map_err(|_| GitError::Cancelled)?;
                *slot = Some((brought, prepared));
                Ok(Some(match brought {
                    BroughtIn::Nothing => "Your branch has all of it already.".into(),
                    BroughtIn::Ready => "The agent's changes are in your files, staged. Look at \
                                         them, then commit (or run Git: Abort Merge)."
                        .into(),
                    BroughtIn::Conflicts => "The agent's changes and yours meet in some places: \
                                             resolve the files under Merge Changes, stage them \
                                             and commit (or run Git: Abort Merge)."
                        .into(),
                }))
            },
            move |this, _, cx| {
                let done = result.lock().ok().and_then(|mut done| done.take());
                let brought = done.as_ref().map(|(brought, _)| *brought);
                if let Some(message) = done.and_then(|(_, message)| message) {
                    this.offer_message(message, cx);
                }
                then(brought, cx);
            },
        )
    }
}
