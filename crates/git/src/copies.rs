//! Working copies for agents: worktrees of the user's repository, each on a branch of its
//! own, so several agents can work at once without touching the user's files or each
//! other's.
//!
//! - A copy starts at the user's last commit. It lives in a folder of ours outside the
//!   project, so no file watcher, search or build tool of the project finds it.
//! - Nothing reaches the user's branch until they bring it in, as a merge that is not
//!   committed: it can be looked at, changed, committed or aborted like any other.
//! - **An agent can write anything in its copy**, also the `.git` file that says where the
//!   repository is. Pointed elsewhere, git would run the programs that repository's
//!   settings name. So git runs in a copy only after [`check`] found the file as git
//!   made it.
//! - Only copies that git itself lists in our folder are ever removed.

use std::path::{Path, PathBuf};

use crate::command::{Cancel, Git, GitError, Request};
use crate::graph::ChangedFile;
use crate::ops::{self, COMMIT_TIMEOUT, LOCAL_TIMEOUT};
use crate::{history, repo};

/// Every branch of a copy starts with this.
const PREFIX: &str = "agent/";
/// Most copies of one repository at a time.
pub const MAX_COPIES: usize = 30;

/// An agent's own copy of the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkCopy {
    /// Its top folder.
    pub root: PathBuf,
    pub branch: String,
}

impl WorkCopy {
    /// Its name: the branch without the part all have.
    pub fn name(&self) -> &str {
        self.branch.strip_prefix(PREFIX).unwrap_or(&self.branch)
    }
}

/// What a copy has that the user's branch does not.
#[derive(Clone, Debug, PartialEq)]
pub struct Work {
    /// The commit both have.
    pub base: String,
    /// The copy's last commit.
    pub tip: String,
    pub files: Vec<ChangedFile>,
    /// More files changed than are listed.
    pub cut: bool,
}

/// What came of bringing a copy's work in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BroughtIn {
    /// The user's branch had all of it.
    Nothing,
    /// In the user's files, staged, not committed.
    Ready,
    /// The same, but both changed the same lines somewhere.
    Conflicts,
}

fn failed(message: impl Into<String>) -> GitError {
    GitError::Failed {
        code: None,
        message: message.into(),
    }
}

fn text(out: &[u8]) -> String {
    String::from_utf8_lossy(out).trim().to_string()
}

/// The folder under `base` for the copies of the repository at `root`: its name, for
/// people, and a number made from the whole path, since names repeat.
pub fn folder(base: &Path, root: &Path) -> PathBuf {
    let path = root.to_string_lossy();
    let path = if cfg!(windows) {
        path.replace('/', "\\").to_lowercase()
    } else {
        path.into_owned()
    };
    // FNV-1a: must stay the same in every version, which the standard hasher does not
    // promise.
    let hash = (path.bytes()).fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3)
    });
    let name: String = (root.file_name().unwrap_or_default().to_string_lossy())
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
        .take(24)
        .collect();
    base.join(format!("{name}-{hash:016x}"))
}

/// Makes a copy of the last commit of the repository at `root`, in `folder`.
pub fn create(
    git: &Git,
    root: &Path,
    folder: &Path,
    cancel: &Cancel,
) -> Result<WorkCopy, GitError> {
    let head = ops::head_commit(git, root)?.ok_or_else(|| {
        failed("a copy starts from the last commit, and this repository has none yet")
    })?;
    create_at(git, root, folder, &head, cancel)
}

/// Makes a copy of commit `start`, a full id, in `folder`.
fn create_at(
    git: &Git,
    root: &Path,
    folder: &Path,
    start: &str,
    cancel: &Cancel,
) -> Result<WorkCopy, GitError> {
    if !history::is_oid(start) {
        return Err(GitError::Parse("commit id".into()));
    }
    let mut req = Request::new(root, &["for-each-ref", "--format=%(refname)"]);
    req.args.push(format!("refs/heads/{PREFIX}").into());
    req.optional_locks = false;
    let refs = text(&git.run(req)?);
    let taken = |name: &str| {
        let path = format!("refs/heads/{PREFIX}{name}");
        // A name in use may have more below it, which rules it out just the same.
        refs.lines().any(|r| {
            r.strip_prefix(&path)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        }) || folder.join(name).symlink_metadata().is_ok()
    };
    if list(git, root, folder)?.len() >= MAX_COPIES {
        return Err(failed(format!(
            "there are {MAX_COPIES} copies of this project already; remove some first"
        )));
    }
    let name = (1..=10_000)
        .map(|n| format!("copy-{n}"))
        .find(|name| !taken(name))
        .ok_or_else(|| failed("no free name for another copy"))?;
    std::fs::create_dir_all(folder)
        .map_err(|e| failed(format!("{} cannot be created: {e}", folder.display())))?;
    let copy = WorkCopy {
        root: folder.join(&name),
        branch: format!("{PREFIX}{name}"),
    };
    let mut req = Request::new(root, &["worktree", "add", "--quiet", "--no-track", "-b"]);
    req.args.push((&copy.branch).into());
    req.args.push((&copy.root).into());
    req.args.push(start.into());
    // A large project takes a while to write out.
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    if let Err(err) = git.run(req) {
        // Not half a copy: what was written of it goes, as far as git knows it.
        let _ = remove(git, root, folder, &copy);
        return Err(err);
    }
    Ok(copy)
}

/// The copies in `folder`, as git has them on record, by name.
pub fn list(git: &Git, root: &Path, folder: &Path) -> Result<Vec<WorkCopy>, GitError> {
    // Resolved, since git writes paths its own way.
    let Ok(folder) = std::fs::canonicalize(folder) else {
        return Ok(Vec::new());
    };
    let mut req = Request::new(root, &["worktree", "list", "--porcelain"]);
    req.optional_locks = false;
    let mut copies = parse_list(&String::from_utf8_lossy(&git.run(req)?));
    copies.retain(|copy| {
        (copy.root.parent()).is_some_and(|p| std::fs::canonicalize(p).is_ok_and(|p| p == folder))
    });
    for copy in &mut copies {
        // Written this system's way.
        copy.root = copy.root.components().collect();
    }
    copies.sort_by_cached_key(|c| (c.branch.len(), c.branch.clone()));
    Ok(copies)
}

/// Every worktree in git's answer, as a copy named after its folder: an agent may have
/// switched to another branch in it, and it is still that copy.
fn parse_list(out: &str) -> Vec<WorkCopy> {
    out.lines()
        .filter_map(|line| line.strip_prefix("worktree "))
        .filter_map(|path| {
            let root = PathBuf::from(path);
            let name = root.file_name()?.to_str()?;
            Some(WorkCopy {
                branch: format!("{PREFIX}{name}"),
                root,
            })
        })
        .collect()
}

/// Whether the copy is on its own branch, as it was made.
fn on_own_branch(git: &Git, copy: &WorkCopy) -> Result<bool, GitError> {
    let mut req = Request::new(&copy.root, &["symbolic-ref", "--quiet", "HEAD"]);
    req.optional_locks = false;
    match git.run(req) {
        Ok(out) => Ok(text(&out).strip_prefix("refs/heads/") == Some(copy.branch.as_str())),
        // On no branch at all.
        Err(GitError::Failed { code: Some(1), .. }) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Makes sure `copy` belongs to the repository at `root`, and still says so itself.
fn check(git: &Git, root: &Path, copy: &WorkCopy) -> Result<(), GitError> {
    let mut req = Request::new(root, &["rev-parse", "--git-common-dir"]);
    req.optional_locks = false;
    let common = root.join(text(&git.run(req)?));
    let records = std::fs::canonicalize(common.join("worktrees")).ok();
    let own = repo::discover(&copy.root)
        .filter(|found| found.root == copy.root)
        .and_then(|found| std::fs::canonicalize(found.git_dir).ok());
    let belongs = match (records, own) {
        // Its folder there is made by git; nothing deeper is one.
        (Some(records), Some(own)) => own.parent() == Some(records.as_path()),
        _ => false,
    };
    if belongs {
        Ok(())
    } else {
        Err(failed(format!(
            "the copy “{}” does not point at this repository any more, so git is not run in it",
            copy.name()
        )))
    }
}

/// Commits all that changed in `copy`, on its own branch. Hooks that check a commit do not
/// run: they do when the user commits what they brought in. Returns whether there was
/// anything.
pub fn save(
    git: &Git,
    root: &Path,
    copy: &WorkCopy,
    message: &str,
    cancel: &Cancel,
) -> Result<bool, GitError> {
    check(git, root, copy)?;
    if !on_own_branch(git, copy)? {
        return Err(failed(format!(
            "the agent switched to another branch in its copy; ask it to go back to “{}”",
            copy.branch
        )));
    }
    ops::stage_all(git, &copy.root)?;
    let mut req = Request::new(&copy.root, &["diff", "--cached", "--quiet"]);
    req.optional_locks = false;
    match git.run(req) {
        Ok(_) => return Ok(false),
        Err(GitError::Failed { code: Some(1), .. }) => {}
        Err(err) => return Err(err),
    }
    let mut req = Request::new(&copy.root, &["commit", "--quiet", "--no-verify", "-F", "-"]);
    req.stdin = Some(message.as_bytes().to_vec());
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    git.run(req)?;
    Ok(true)
}

/// What the copy's branch has that the user's commit does not; with `since`, a full commit
/// id, what it has that that commit does not: the work of the copy's own agent, when the
/// copy began with the work of others ([`create_on`]).
pub fn work(
    git: &Git,
    root: &Path,
    copy: &WorkCopy,
    since: Option<&str>,
    cancel: &Cancel,
) -> Result<Work, GitError> {
    if since.is_some_and(|since| !history::is_oid(since)) {
        return Err(GitError::Parse("commit id".into()));
    }
    let mut oids = Vec::new();
    for args in [
        vec!["rev-parse", "--verify", "--quiet"],
        vec!["merge-base", since.unwrap_or("HEAD")],
    ] {
        let mut req = Request::new(root, &args);
        req.args.push(format!("refs/heads/{}", copy.branch).into());
        req.optional_locks = false;
        let oid = text(&git.run(req)?);
        if !history::is_oid(&oid) {
            return Err(GitError::Parse("commit id".into()));
        }
        oids.push(oid);
    }
    let [tip, base] = <[String; 2]>::try_from(oids).unwrap_or_default();
    let (files, cut) = ops::commit_files(git, root, &tip, Some(&base), cancel)?;
    Ok(Work {
        base,
        tip,
        files,
        cut,
    })
}

/// What changed from commit `base` to `tip`, as text; `None` if it is longer than `most`
/// bytes. Programs that settings or files name for showing changes are not run.
pub fn changes(
    git: &Git,
    root: &Path,
    base: &str,
    tip: &str,
    most: usize,
    cancel: &Cancel,
) -> Result<Option<String>, GitError> {
    if !history::is_oid(base) || !history::is_oid(tip) {
        return Err(GitError::Parse("commit id".into()));
    }
    let args = ["diff", "--no-ext-diff", "--no-textconv", "--no-color", "-M"];
    let mut req = Request::new(root, &args);
    req.args.extend([base.into(), tip.into(), "--".into()]);
    req.optional_locks = false;
    req.max_output = most;
    req.cancel = Some(cancel);
    match git.run(req) {
        Ok(out) => Ok(Some(String::from_utf8_lossy(&out).into_owned())),
        Err(GitError::TooMuchOutput) => Ok(None),
        Err(err) => Err(err),
    }
}

/// The work of several copies in a new one.
#[derive(Debug)]
pub struct Gathered {
    pub copy: WorkCopy,
    /// The titles of those that conflict with the ones before.
    pub left_out: Vec<String>,
}

/// Makes a new copy and merges `parts` (each with a title for its commits) into it, in
/// their order. What conflicts is left out; the parts stay as they are.
pub fn gather(
    git: &Git,
    root: &Path,
    folder: &Path,
    parts: &[(String, WorkCopy)],
    cancel: &Cancel,
) -> Result<Gathered, GitError> {
    for (title, part) in parts {
        save(git, root, part, title, cancel)?;
    }
    let copy = create(git, root, folder, cancel)?;
    let mut left_out = Vec::new();
    for (title, part) in parts {
        match merge_part(git, &copy, title, part, cancel) {
            Ok(true) => {}
            Ok(false) => left_out.push(title.clone()),
            Err(err) => {
                // Half of it is worth nothing. It is a fresh copy: all in it is elsewhere.
                let _ = remove(git, root, folder, &copy);
                return Err(err);
            }
        }
    }
    Ok(Gathered { copy, left_out })
}

/// A copy that begins with the work of others.
#[derive(Debug)]
pub enum Based {
    /// `start`: the commit it began at, to tell its own work from theirs.
    Made { copy: WorkCopy, start: String },
    /// The titles of the parts that conflict with the ones before: no copy was made.
    Conflicts(Vec<String>),
}

/// Makes a copy that begins with the work of `parts` (each with a title for its commits):
/// on the last commit of the one, or, for several, with all of them merged into a copy of
/// the user's last commit in their order, as [`gather`] does. Each part's own history is
/// kept, so when they are gathered later nothing of theirs comes in twice.
pub fn create_on(
    git: &Git,
    root: &Path,
    folder: &Path,
    parts: &[(String, WorkCopy)],
    cancel: &Cancel,
) -> Result<Based, GitError> {
    for (title, part) in parts {
        save(git, root, part, title, cancel)?;
    }
    let copy = match parts {
        [] => create(git, root, folder, cancel)?,
        [(_, part)] => {
            let tip = ops::resolve(git, root, &format!("refs/heads/{}", part.branch))?
                .ok_or_else(|| failed(format!("the branch “{}” is gone", part.branch)))?;
            create_at(git, root, folder, &tip, cancel)?
        }
        _ => {
            let copy = create(git, root, folder, cancel)?;
            let mut conflicts = Vec::new();
            for (title, part) in parts {
                match merge_part(git, &copy, title, part, cancel) {
                    Ok(true) => {}
                    Ok(false) => conflicts.push(title.clone()),
                    Err(err) => {
                        let _ = remove(git, root, folder, &copy);
                        return Err(err);
                    }
                }
            }
            if !conflicts.is_empty() {
                // A fresh copy: all in it is elsewhere.
                let _ = remove(git, root, folder, &copy);
                return Ok(Based::Conflicts(conflicts));
            }
            copy
        }
    };
    // Nobody but git has worked in it yet.
    match ops::head_commit(git, &copy.root) {
        Ok(Some(start)) if history::is_oid(&start) => Ok(Based::Made { copy, start }),
        result => {
            let _ = remove(git, root, folder, &copy);
            Err(result.err().unwrap_or(GitError::Parse("commit id".into())))
        }
    }
}

/// Merges `part` into `copy`; `false`, and nothing changed, if they conflict.
fn merge_part(
    git: &Git,
    copy: &WorkCopy,
    title: &str,
    part: &WorkCopy,
    cancel: &Cancel,
) -> Result<bool, GitError> {
    let mut req = Request::new(
        &copy.root,
        &["merge", "--no-ff", "--no-verify", "--quiet", "-m"],
    );
    req.args.push(title.into());
    req.args.push(format!("refs/heads/{}", part.branch).into());
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    match git.run(req) {
        Ok(_) => Ok(true),
        Err(err @ GitError::Failed { .. }) => match ops::merge_in_progress(git, &copy.root)? {
            true => ops::abort_merge(git, &copy.root).map(|()| false),
            false => Err(err),
        },
        Err(err) => Err(err),
    }
}

/// Whether removing `copy` would lose something: changes not committed in it, or commits
/// the user's branch does not have.
pub fn has_unique_work(git: &Git, root: &Path, copy: &WorkCopy) -> Result<bool, GitError> {
    if !ops::branch_merged(git, root, &copy.branch)? {
        return Ok(true);
    }
    check(git, root, copy)?;
    Ok(!on_own_branch(git, copy)? || !ops::status(git, &copy.root, None)?.entries.is_empty())
}

/// Merges the copy's commits into the user's files, without committing. Git refuses, and
/// changes nothing, if that would overwrite changes the user has not committed.
pub fn bring_in(
    git: &Git,
    root: &Path,
    copy: &WorkCopy,
    cancel: &Cancel,
) -> Result<BroughtIn, GitError> {
    if ops::merge_in_progress(git, root)? {
        return Err(failed(
            "a merge is not finished yet: commit it or abort it first",
        ));
    }
    if ops::branch_merged(git, root, &copy.branch)? {
        return Ok(BroughtIn::Nothing);
    }
    let mut req = Request::new(root, &["merge", "--no-ff", "--no-commit", "--quiet"]);
    // Git would offer the branch's full name, which is only here so that a tag of the same
    // name can't be meant.
    req.args.push("-m".into());
    req.args
        .push(format!("Merge branch '{}'", copy.branch).into());
    req.args.push(format!("refs/heads/{}", copy.branch).into());
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    match git.run(req) {
        Ok(_) => Ok(BroughtIn::Ready),
        Err(err @ GitError::Failed { .. }) => match ops::merge_in_progress(git, root)? {
            true => Ok(BroughtIn::Conflicts),
            false => Err(err),
        },
        Err(err) => Err(err),
    }
}

/// Deletes the copy's folder and branch, with all that is only there. No program may be
/// using the folder any more.
pub fn remove(git: &Git, root: &Path, folder: &Path, copy: &WorkCopy) -> Result<(), GitError> {
    // Only what git says is a copy of ours.
    if list(git, root, folder)?.contains(copy) {
        if copy.root.symlink_metadata().is_ok() {
            // Not by git, which may follow links in it (as package managers make) out of
            // the folder.
            fileops::delete_permanently(folder, &copy.root)
                .map_err(|e| failed(format!("the copy could not be deleted: {e:#}")))?;
        }
        let mut req = Request::new(root, &["worktree", "remove", "--force"]);
        req.args.push((&copy.root).into());
        req.timeout = LOCAL_TIMEOUT;
        git.run(req)?;
    }
    if copy.branch.starts_with(PREFIX) {
        ops::delete_branch(git, root, &copy.branch)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::tests::repo;

    /// A repository with a commit, and an empty folder for its copies.
    fn setup(name: &str) -> Option<(Git, PathBuf, PathBuf, Cancel)> {
        let (git, dir) = repo(name)?;
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        std::fs::write(dir.join(".gitignore"), "ignored/\n").unwrap();
        let cancel = Cancel::default();
        ops::stage_all(&git, &dir).unwrap();
        ops::commit(&git, &dir, "first", &cancel).unwrap();
        let copies = folder(&std::env::temp_dir().join("knurl-copies-test"), &dir);
        let _ = std::fs::remove_dir_all(&copies);
        Some((git, dir, copies, cancel))
    }

    fn read(path: PathBuf) -> String {
        std::fs::read_to_string(path).unwrap()
    }

    #[test]
    fn parts_are_put_together_without_the_ones_that_conflict() {
        let Some((git, dir, copies, cancel)) = setup("copies-gather") else {
            return;
        };
        let parts: Vec<_> = (["ONE\ntwo\nthree\n", "one\ntwo\nTHREE\n", "1\ntwo\nthree\n"].iter())
            .enumerate()
            .map(|(i, text)| {
                let copy = create(&git, &dir, &copies, &cancel).unwrap();
                std::fs::write(copy.root.join("a.txt"), text).unwrap();
                std::fs::write(copy.root.join(format!("{i}.txt")), "new\n").unwrap();
                (format!("-part {i}"), copy)
            })
            .collect();
        let made = gather(&git, &dir, &copies, &parts, &cancel).unwrap();
        assert_eq!(made.left_out, ["-part 2"]);
        assert_eq!(read(made.copy.root.join("a.txt")), "ONE\ntwo\nTHREE\n");
        assert!(!made.copy.root.join("2.txt").exists());
        // The parts are as they were, and so are the user's files.
        assert_eq!(read(parts[2].1.root.join("a.txt")), "1\ntwo\nthree\n");
        assert_eq!(read(dir.join("a.txt")), "one\ntwo\nthree\n");

        let found = work(&git, &dir, &made.copy, None, &cancel).unwrap();
        assert_eq!(found.files.len(), 3);
        let text = changes(&git, &dir, &found.base, &found.tip, 4096, &cancel).unwrap();
        assert!(text.unwrap().contains("+THREE\n"));
        let long = changes(&git, &dir, &found.base, &found.tip, 10, &cancel).unwrap();
        assert_eq!(long, None);
        assert!(changes(&git, &dir, "--output=x", &found.tip, 10, &cancel).is_err());

        assert_eq!(
            bring_in(&git, &dir, &made.copy, &cancel).unwrap(),
            BroughtIn::Ready
        );
        ops::commit(&git, &dir, "together", &cancel).unwrap();
        // What was brought in is safe to delete; what was left out is not.
        assert!(!has_unique_work(&git, &dir, &parts[0].1).unwrap());
        assert!(has_unique_work(&git, &dir, &parts[2].1).unwrap());
        for (_, copy) in parts.iter().chain([&(String::new(), made.copy)]) {
            remove(&git, &dir, &copies, copy).unwrap();
        }
        assert!(list(&git, &dir, &copies).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&copies).unwrap();
    }

    #[test]
    fn a_part_begins_with_the_work_it_needs() {
        let Some((git, dir, copies, cancel)) = setup("copies-based") else {
            return;
        };
        let edit = |text: &str, file: &str| {
            let copy = create(&git, &dir, &copies, &cancel).unwrap();
            std::fs::write(copy.root.join(file), text).unwrap();
            copy
        };
        let a = edit("ONE\ntwo\nthree\n", "a.txt");
        let c = edit("c\n", "c.txt");
        let x = edit("uno\ntwo\nthree\n", "a.txt");

        // On the one it needs: its work is there, uncommitted changes of that one included.
        let Based::Made { copy: b, start } =
            create_on(&git, &dir, &copies, &[("A".into(), a.clone())], &cancel).unwrap()
        else {
            panic!("a copy was expected");
        };
        assert_eq!(read(b.root.join("a.txt")), "ONE\ntwo\nthree\n");
        std::fs::write(b.root.join("a.txt"), "ONE\ntwo\nthree\nfour\n").unwrap();
        save(&git, &dir, &b, "B", &cancel).unwrap();
        // Its own work is told apart from the one it began with.
        let own = work(&git, &dir, &b, Some(&start), &cancel).unwrap();
        assert_eq!(own.base, start);
        let text = changes(&git, &dir, &own.base, &own.tip, 4096, &cancel).unwrap();
        let text = text.unwrap();
        assert!(text.contains("+four") && !text.contains("+ONE"), "{text}");
        assert_eq!(work(&git, &dir, &b, None, &cancel).unwrap().files.len(), 1);
        assert!(work(&git, &dir, &b, Some("HEAD"), &cancel).is_err());

        // On several: merged first.
        let both = [("A".to_owned(), a.clone()), ("C".to_owned(), c.clone())];
        let Based::Made { copy: d, .. } = create_on(&git, &dir, &copies, &both, &cancel).unwrap()
        else {
            panic!("a copy was expected");
        };
        assert_eq!(read(d.root.join("a.txt")), "ONE\ntwo\nthree\n");
        assert_eq!(read(d.root.join("c.txt")), "c\n");
        std::fs::write(d.root.join("d.txt"), "d\n").unwrap();
        std::fs::write(d.root.join("c.txt"), "c\nand d\n").unwrap();

        // Ones that conflict: no copy at all.
        let clash = [("A".to_owned(), a.clone()), ("X".to_owned(), x.clone())];
        let before = list(&git, &dir, &copies).unwrap().len();
        let found = create_on(&git, &dir, &copies, &clash, &cancel).unwrap();
        assert!(
            matches!(&found, Based::Conflicts(titles) if titles == &["X"]),
            "{found:?}"
        );
        assert_eq!(list(&git, &dir, &copies).unwrap().len(), before);

        // All together: those that began with others' work bring nothing of theirs twice.
        let parts = [
            ("A".to_owned(), a.clone()),
            ("C".to_owned(), c.clone()),
            ("B".to_owned(), b.clone()),
            ("D".to_owned(), d.clone()),
        ];
        let made = gather(&git, &dir, &copies, &parts, &cancel).unwrap();
        assert!(made.left_out.is_empty(), "{:?}", made.left_out);
        assert_eq!(
            read(made.copy.root.join("a.txt")),
            "ONE\ntwo\nthree\nfour\n"
        );
        assert_eq!(read(made.copy.root.join("c.txt")), "c\nand d\n");
        assert_eq!(read(made.copy.root.join("d.txt")), "d\n");

        for copy in list(&git, &dir, &copies).unwrap() {
            remove(&git, &dir, &copies, &copy).unwrap();
        }
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&copies).unwrap();
    }

    #[test]
    fn work_in_a_copy_is_reviewed_and_brought_in() {
        let Some((git, dir, copies, cancel)) = setup("copies-work") else {
            return;
        };
        assert!(list(&git, &dir, &copies).unwrap().is_empty());
        let one = create(&git, &dir, &copies, &cancel).unwrap();
        let two = create(&git, &dir, &copies, &cancel).unwrap();
        assert_eq!((one.name(), two.name()), ("copy-1", "copy-2"));
        assert_eq!(
            list(&git, &dir, &copies).unwrap(),
            [one.clone(), two.clone()]
        );
        assert!(!has_unique_work(&git, &dir, &one).unwrap());
        assert!(!save(&git, &dir, &one, "nothing", &cancel).unwrap());

        // A hook that refuses every commit: the user's commits, not the agent's.
        let hooks = dir.join(".git").join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::write(hooks.join("pre-commit"), "#!/bin/sh\nexit 1\n").unwrap();

        std::fs::write(one.root.join("a.txt"), "ONE\ntwo\nthree\n").unwrap();
        std::fs::write(one.root.join("new file.txt"), "new\n").unwrap();
        std::fs::create_dir_all(one.root.join("ignored")).unwrap();
        std::fs::write(one.root.join("ignored").join("x"), "x").unwrap();
        assert!(has_unique_work(&git, &dir, &one).unwrap());
        assert!(save(&git, &dir, &one, "-m \"odd\"\n", &cancel).unwrap());
        let found = work(&git, &dir, &one, None, &cancel).unwrap();
        let names: Vec<_> = (found.files.iter())
            .map(|f| (f.status, f.path.display()))
            .collect();
        assert_eq!(names, [('M', "a.txt".into()), ('A', "new file.txt".into())]);
        // The user's files are as they were.
        assert_eq!(read(dir.join("a.txt")), "one\ntwo\nthree\n");

        // Changes of the user's that it would overwrite: nothing happens.
        std::fs::write(dir.join("a.txt"), "mine\n").unwrap();
        assert!(bring_in(&git, &dir, &one, &cancel).is_err());
        assert_eq!(read(dir.join("a.txt")), "mine\n");
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();

        // Others stay as they are, also when it is taken back.
        std::fs::write(dir.join("own.txt"), "own\n").unwrap();
        let result = bring_in(&git, &dir, &one, &cancel).unwrap();
        assert_eq!(result, BroughtIn::Ready);
        let message = ops::merge_message(&git, &dir).unwrap().unwrap();
        assert_eq!(message.trim(), "Merge branch 'agent/copy-1'");
        assert_eq!(read(dir.join("a.txt")), "ONE\ntwo\nthree\n");
        assert!(bring_in(&git, &dir, &two, &cancel).is_err());
        ops::abort_merge(&git, &dir).unwrap();
        assert_eq!(read(dir.join("a.txt")), "one\ntwo\nthree\n");
        assert_eq!(read(dir.join("own.txt")), "own\n");

        // Brought in and committed: the copy has nothing of its own.
        std::fs::remove_file(hooks.join("pre-commit")).unwrap();
        bring_in(&git, &dir, &one, &cancel).unwrap();
        ops::commit(&git, &dir, "agent's work", &cancel).unwrap();
        assert!(!has_unique_work(&git, &dir, &one).unwrap());
        let again = bring_in(&git, &dir, &one, &cancel).unwrap();
        assert_eq!(again, BroughtIn::Nothing);

        // Both changed the same line.
        std::fs::write(two.root.join("a.txt"), "uno\ntwo\nthree\n").unwrap();
        save(&git, &dir, &two, "other", &cancel).unwrap();
        let result = bring_in(&git, &dir, &two, &cancel).unwrap();
        assert_eq!(result, BroughtIn::Conflicts);
        ops::abort_merge(&git, &dir).unwrap();

        // The agent went to another branch: still the same copy.
        ops::create_branch(&git, &two.root, "elsewhere").unwrap();
        assert!(save(&git, &dir, &two, "x", &cancel).is_err());
        assert!(has_unique_work(&git, &dir, &two).unwrap());
        assert_eq!(list(&git, &dir, &copies).unwrap().len(), 2);

        remove(&git, &dir, &copies, &one).unwrap();
        remove(&git, &dir, &copies, &two).unwrap();
        assert!(!one.root.exists() && list(&git, &dir, &copies).unwrap().is_empty());
        let branches = ops::branches(&git, &dir).unwrap();
        assert!(branches.iter().all(|b| !b.name.starts_with(PREFIX)));
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&copies).unwrap();
    }

    #[test]
    fn a_copy_that_points_elsewhere_is_left_alone() {
        let Some((git, dir, copies, cancel)) = setup("copies-check") else {
            return;
        };
        let copy = create(&git, &dir, &copies, &cancel).unwrap();
        // A repository made by the agent, whose settings run a program.
        let evil = copy.root.join("evil");
        std::fs::create_dir_all(&evil).unwrap();
        ops::init(&git, &evil).unwrap();
        let evil = evil.join(".git");
        for pointer in [
            format!("gitdir: {}\n", evil.display()),
            // The user's repository itself, and one inside another copy's record.
            format!("gitdir: {}\n", dir.join(".git").display()),
            "gitdir: evil/.git\n".into(),
        ] {
            std::fs::write(copy.root.join(".git"), pointer).unwrap();
            assert!(save(&git, &dir, &copy, "x", &cancel).is_err());
            assert!(has_unique_work(&git, &dir, &copy).is_err());
        }
        // Without it, git would look in the folders above.
        std::fs::remove_file(copy.root.join(".git")).unwrap();
        assert!(save(&git, &dir, &copy, "x", &cancel).is_err());

        // Something that is no copy of ours is not removed.
        let other = WorkCopy {
            root: dir.clone(),
            branch: "agent/none".into(),
        };
        assert!(remove(&git, &dir, &copies, &other).is_err());
        assert!(dir.join("a.txt").exists());
        // The copy still can be.
        remove(&git, &dir, &copies, &copy).unwrap();
        assert!(!copy.root.exists());
        std::fs::remove_dir_all(&dir).unwrap();
        std::fs::remove_dir_all(&copies).unwrap();
    }

    #[test]
    fn git_s_list_is_read() {
        let out = "worktree C:/r\nHEAD 1\nbranch refs/heads/main\n\n\
                   worktree C:/c/copy-1\nHEAD 1\nbranch refs/heads/agent/copy-1\n\n\
                   worktree C:/c/x\nHEAD 1\ndetached\n\n\
                   worktree C:/c/y\nHEAD 1\nbranch refs/heads/other\nlocked\n";
        let found = parse_list(out);
        assert_eq!(found.len(), 4);
        assert_eq!(found[1].root, Path::new("C:/c/copy-1"));
        assert_eq!(found[1].name(), "copy-1");
        assert_eq!(found[3].branch, "agent/y");
    }

    #[test]
    fn folders_are_told_apart_by_their_whole_path() {
        let base = Path::new("base");
        let (a, b) = (
            folder(base, Path::new("/x/my app!")),
            folder(base, Path::new("/y/my app!")),
        );
        assert_ne!(a, b);
        let name = a.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("myapp-") && name.len() == 6 + 16, "{name}");
        assert_eq!(a, folder(base, Path::new("/x/my app!")));
    }
}
