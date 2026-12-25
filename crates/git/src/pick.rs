//! Taking single commits: cherry-pick, revert and checkout; and tags. Every function
//! blocks: call them off the UI thread.

use std::path::Path;

use crate::command::{Cancel, Git, GitError, Request};
use crate::history::is_oid;
use crate::ops::{COMMIT_TIMEOUT, LOCAL_TIMEOUT, NETWORK_TIMEOUT, resolve};
use crate::{Kind, ops};

/// At most this many tags are listed (newest first).
pub const MAX_TAGS: usize = 1_000;

/// Making a new commit out of an existing one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replay {
    /// What the commit changed, again, on the current branch.
    CherryPick,
    /// The opposite of what it changed.
    Revert,
}

impl Replay {
    fn command(self) -> &'static str {
        match self {
            Replay::CherryPick => "cherry-pick",
            Replay::Revert => "revert",
        }
    }

    /// The reference git keeps while it waits for conflicts to be resolved.
    fn head(self) -> &'static str {
        match self {
            Replay::CherryPick => "CHERRY_PICK_HEAD",
            Replay::Revert => "REVERT_HEAD",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replayed {
    Done,
    /// Files conflict: they have to be resolved, staged and committed.
    Conflicts,
    /// The current branch already is as the commit would make it.
    Nothing,
}

fn checked(oid: &str) -> Result<&str, GitError> {
    if is_oid(oid) {
        Ok(oid)
    } else {
        Err(GitError::Parse("commit id".into()))
    }
}

/// Cherry-picks or reverts commit `oid`. A merge is taken as what it brought into its
/// first parent.
pub fn replay(
    git: &Git,
    root: &Path,
    what: Replay,
    oid: &str,
    cancel: &Cancel,
) -> Result<Replayed, GitError> {
    checked(oid)?;
    if replay_in_progress(git, root)?.is_some() {
        return Err(GitError::Failed {
            code: None,
            message: "A cherry-pick or revert is already waiting: commit it or abort it first"
                .into(),
        });
    }
    let mut req = Request::new(root, &[what.command()]);
    if what == Replay::Revert {
        req.args.push("--no-edit".into());
    }
    if resolve(git, root, &format!("{oid}^2"))?.is_some() {
        req.args.extend(["-m".into(), "1".into()]);
    }
    req.args.push(oid.into());
    // Commit hooks run.
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    let error = match git.run(req) {
        Ok(_) => return Ok(Replayed::Done),
        Err(error @ GitError::Failed { .. }) => error,
        Err(error) => return Err(error),
    };
    let status = ops::status(git, root, None)?;
    if status.entries.iter().any(|e| e.conflict.is_some()) {
        return Ok(Replayed::Conflicts);
    }
    let changed = status.entries.iter().any(|e| {
        let tracked = |k: Kind| k != Kind::Untracked;
        e.staged.is_some() || e.unstaged.is_some_and(tracked)
    });
    // It stops without conflicts when nothing is left to commit. (With changes there, a
    // hook refused the commit, or it never started: git's own words say which.)
    if !changed && replay_in_progress(git, root)? == Some(what) {
        abort_replay(git, root, what)?;
        return Ok(Replayed::Nothing);
    }
    Err(error)
}

/// The cherry-pick or revert that waits for its conflicts to be resolved.
pub fn replay_in_progress(git: &Git, root: &Path) -> Result<Option<Replay>, GitError> {
    for what in [Replay::CherryPick, Replay::Revert] {
        if resolve(git, root, what.head())?.is_some() {
            return Ok(Some(what));
        }
    }
    Ok(None)
}

/// Stops it and puts the files back as they were before it.
pub fn abort_replay(git: &Git, root: &Path, what: Replay) -> Result<(), GitError> {
    let mut req = Request::new(root, &[what.command(), "--abort"]);
    req.timeout = LOCAL_TIMEOUT;
    git.run(req).map(drop)
}

/// Puts the files at commit `oid`, on no branch (a detached HEAD).
pub fn checkout_commit(git: &Git, root: &Path, oid: &str) -> Result<(), GitError> {
    let mut req = Request::new(root, &["switch", "--detach"]);
    req.args.push(checked(oid)?.into());
    req.timeout = LOCAL_TIMEOUT;
    git.run(req).map(drop)
}

/// A tag, as the list shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tag {
    pub name: String,
    /// What it is now (a commit, or the tag's own object), to delete no other.
    pub oid: String,
    /// The first line of its message, or of its commit's.
    pub subject: String,
}

/// The tags, newest first.
pub fn tags(git: &Git, root: &Path) -> Result<Vec<Tag>, GitError> {
    let count = format!("--count={MAX_TAGS}");
    let mut req = Request::new(
        root,
        &[
            "for-each-ref",
            "--sort=-creatordate",
            &count,
            "--format=%(objectname)%00%(refname:strip=2)%00%(contents:subject)",
            "refs/tags",
        ],
    );
    req.optional_locks = false;
    let out = git.run(req)?;
    String::from_utf8_lossy(&out)
        .lines()
        .map(|line| {
            let mut fields = line.splitn(3, '\0');
            match (fields.next(), fields.next(), fields.next()) {
                (Some(oid), Some(name), Some(subject)) if is_oid(oid) => Ok(Tag {
                    name: name.into(),
                    oid: oid.into(),
                    subject: subject.into(),
                }),
                _ => Err(GitError::Parse("tag list".into())),
            }
        })
        .collect()
}

/// Tags commit `oid` with a new tag, which keeps `message` if there is one.
pub fn create_tag(
    git: &Git,
    root: &Path,
    name: &str,
    oid: &str,
    message: Option<&str>,
) -> Result<(), GitError> {
    checked(oid)?;
    let invalid = || GitError::Failed {
        code: None,
        message: format!("“{name}” is not a valid tag name"),
    };
    // git accepts a leading dash in the check, but not as a tag.
    if name.starts_with('-') {
        return Err(invalid());
    }
    let mut req = Request::new(root, &["check-ref-format"]);
    req.args.push(format!("refs/tags/{name}").into());
    req.optional_locks = false;
    git.run(req).map_err(|e| match e {
        GitError::Failed { .. } => invalid(),
        e => e,
    })?;
    let mut req = Request::new(root, &["tag"]);
    if let Some(message) = message {
        req.args.extend(["-a".into(), "-F".into(), "-".into()]);
        req.stdin = Some(message.as_bytes().to_vec());
    }
    req.args.extend(["--".into(), name.into(), oid.into()]);
    req.timeout = LOCAL_TIMEOUT;
    git.run(req).map(drop)
}

/// Deletes `tag` here, if it is still what the list showed.
pub fn delete_tag(git: &Git, root: &Path, tag: &Tag) -> Result<(), GitError> {
    let mut req = Request::new(root, &["update-ref", "-d"]);
    req.args.push(format!("refs/tags/{}", tag.name).into());
    req.args.push(checked(&tag.oid)?.into());
    req.timeout = LOCAL_TIMEOUT;
    git.run(req).map(drop)
}

/// Pushes one tag to `remote`. A different tag of that name there is not replaced.
pub fn push_tag(
    git: &Git,
    root: &Path,
    remote: &str,
    tag: &Tag,
    cancel: &Cancel,
) -> Result<(), GitError> {
    let mut req = Request::new(root, &["push", "--quiet", "--end-of-options"]);
    req.args.push(remote.into());
    req.args
        .push(format!("refs/tags/{0}:refs/tags/{0}", tag.name).into());
    req.timeout = NETWORK_TIMEOUT;
    req.cancel = Some(cancel);
    git.run(req).map(drop)
}
