//! What Source Control does, as git commands. Every function blocks: call them off
//! the UI thread.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use crate::RepoPath;
use crate::blobs::{self, Object};
use crate::command::{Cancel, Git, GitError, Request, args, pathspec_input};
use crate::graph::{self, ChangedFile, GraphCommit, GraphRef};
use crate::history::{self, Blame, Stash};
use crate::refs::{self, Branch};
use crate::status::{self, Status};

/// Commands that change files or the index (hooks may run).
pub(crate) const LOCAL_TIMEOUT: Duration = Duration::from_secs(120);
/// Commit hooks can run whole test suites.
pub(crate) const COMMIT_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Fetch, pull and push.
pub(crate) const NETWORK_TIMEOUT: Duration = Duration::from_secs(10 * 60);
/// Most bytes of file contents read for the change bars in one go.
const MAX_BLOB_OUTPUT: usize = 256 * 1024 * 1024;

fn run(git: &Git, req: Request<'_>) -> Result<Vec<u8>, GitError> {
    git.run(req)
}

/// The branch and changed files. Read-only: never takes the index lock.
pub fn status(git: &Git, root: &Path, cancel: Option<&Cancel>) -> Result<Status, GitError> {
    let mut req = Request::new(root, status::ARGS);
    req.optional_locks = false;
    req.max_output = 64 * 1024 * 1024;
    req.cancel = cancel;
    status::parse(&run(git, req)?)
}

/// Runs `git <list> --pathspec-from-file=- --pathspec-file-nul` with `paths` on stdin.
fn with_paths(
    git: &Git,
    root: &Path,
    list: &[&str],
    paths: &[RepoPath],
    timeout: Duration,
) -> Result<(), GitError> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut all = list.to_vec();
    all.extend(["--pathspec-from-file=-", "--pathspec-file-nul"]);
    let mut req = Request::new(root, &all);
    req.stdin = Some(pathspec_input(paths));
    req.timeout = timeout;
    run(git, req).map(drop)
}

/// Stages `paths` (new, changed and deleted files alike).
pub fn stage(git: &Git, root: &Path, paths: &[RepoPath]) -> Result<(), GitError> {
    with_paths(git, root, &["add", "-A"], paths, LOCAL_TIMEOUT)
}

/// Stages every change in the repository.
pub fn stage_all(git: &Git, root: &Path) -> Result<(), GitError> {
    let mut req = Request::new(root, &["add", "-A", "--", ":/"]);
    // ":/" is the top of the repository: pathspec magic, so literal paths are off for
    // this one command (the argument is ours, not a file name).
    req.args = args(&["--no-literal-pathspecs", "add", "-A", "--", ":/"]);
    req.timeout = LOCAL_TIMEOUT;
    run(git, req).map(drop)
}

/// Unstages `paths`. With no commit yet (`unborn`), they are taken out of the index.
pub fn unstage(git: &Git, root: &Path, paths: &[RepoPath], unborn: bool) -> Result<(), GitError> {
    if unborn {
        with_paths(
            git,
            root,
            &["rm", "--cached", "-r", "--quiet"],
            paths,
            LOCAL_TIMEOUT,
        )
    } else {
        with_paths(git, root, &["restore", "--staged"], paths, LOCAL_TIMEOUT)
    }
}

/// Throws away the unstaged changes to tracked `paths` (back to the index's copy).
pub fn discard(git: &Git, root: &Path, paths: &[RepoPath]) -> Result<(), GitError> {
    with_paths(git, root, &["restore", "--worktree"], paths, LOCAL_TIMEOUT)
}

/// Commits what is staged with `message` (passed on stdin, so any text is safe).
pub fn commit(git: &Git, root: &Path, message: &str, cancel: &Cancel) -> Result<(), GitError> {
    let mut req = Request::new(root, &["commit", "--quiet", "-F", "-"]);
    req.stdin = Some(message.as_bytes().to_vec());
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    run(git, req).map(drop)
}

/// Local and remote branches, newest first.
pub fn branches(git: &Git, root: &Path) -> Result<Vec<Branch>, GitError> {
    let list = refs::args();
    let list: Vec<&str> = list.iter().map(String::as_str).collect();
    let mut req = Request::new(root, &list);
    req.optional_locks = false;
    refs::parse(&run(git, req)?)
}

/// Checks `name` as a new branch name; git's normalized form if it is valid.
pub fn check_branch_name(git: &Git, root: &Path, name: &str) -> Result<String, GitError> {
    let mut req = Request::new(root, &["check-ref-format", "--branch"]);
    req.args.push(name.into());
    req.optional_locks = false;
    match run(git, req) {
        Ok(out) => Ok(String::from_utf8_lossy(&out).trim().to_string()),
        Err(GitError::Failed { .. }) => Err(GitError::Failed {
            code: None,
            message: format!("“{name}” is not a valid branch name"),
        }),
        Err(err) => Err(err),
    }
}

/// Switches to branch `name`; for a remote branch ("origin/x"), creates a local
/// branch that tracks it.
pub fn switch(git: &Git, root: &Path, name: &str, remote: bool) -> Result<(), GitError> {
    let mut req = if remote {
        Request::new(root, &["switch", "--track", "--end-of-options"])
    } else {
        Request::new(root, &["switch", "--end-of-options"])
    };
    req.args.push(name.into());
    req.timeout = LOCAL_TIMEOUT;
    run(git, req).map(drop)
}

/// Creates branch `name` (already checked) at HEAD and switches to it.
pub fn create_branch(git: &Git, root: &Path, name: &str) -> Result<(), GitError> {
    let mut req = Request::new(root, &["switch", "--create"]);
    req.args.push(name.into());
    req.timeout = LOCAL_TIMEOUT;
    run(git, req).map(drop)
}

/// Makes branch `name` (checked with [`check_branch_name`]) at commit `oid`, without
/// switching to it.
pub fn create_branch_at(git: &Git, root: &Path, name: &str, oid: &str) -> Result<(), GitError> {
    if !history::is_oid(oid) {
        return Err(GitError::Parse("commit id".into()));
    }
    let mut req = Request::new(root, &["branch", "--no-track"]);
    req.args.push(name.into());
    req.args.push(oid.into());
    req.timeout = LOCAL_TIMEOUT;
    run(git, req).map(drop)
}

/// Makes `folder` a repository.
pub fn init(git: &Git, folder: &Path) -> Result<(), GitError> {
    run(git, Request::new(folder, &["init", "--quiet"])).map(drop)
}

/// The names of the repository's remotes.
pub fn remotes(git: &Git, root: &Path) -> Result<Vec<String>, GitError> {
    let mut req = Request::new(root, &["remote"]);
    req.optional_locks = false;
    let out = run(git, req)?;
    Ok(String::from_utf8_lossy(&out)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(String::from)
        .collect())
}

fn network(git: &Git, root: &Path, list: &[&str], cancel: &Cancel) -> Result<(), GitError> {
    let mut req = Request::new(root, list);
    req.timeout = NETWORK_TIMEOUT;
    req.cancel = Some(cancel);
    run(git, req).map(drop)
}

pub fn fetch(git: &Git, root: &Path, cancel: &Cancel) -> Result<(), GitError> {
    network(git, root, &["fetch", "--quiet"], cancel)
}

/// Pulls into the current branch the way the user's config says (merge or rebase),
/// without opening an editor for a merge message.
pub fn pull(git: &Git, root: &Path, cancel: &Cancel) -> Result<(), GitError> {
    network(git, root, &["pull", "--quiet", "--no-edit"], cancel)
}

/// Pushes the current branch. Without an upstream, `publish_to` names the remote to
/// push it to (and track).
pub fn push(
    git: &Git,
    root: &Path,
    publish_to: Option<(&str, &str)>,
    cancel: &Cancel,
) -> Result<(), GitError> {
    match publish_to {
        None => network(git, root, &["push", "--quiet"], cancel),
        Some((remote, branch)) => {
            let mut req = Request::new(
                root,
                &["push", "--quiet", "--set-upstream", "--end-of-options"],
            );
            req.args.push(remote.into());
            req.args.push(format!("HEAD:refs/heads/{branch}").into());
            req.timeout = NETWORK_TIMEOUT;
            req.cancel = Some(cancel);
            run(git, req).map(drop)
        }
    }
}

/// The index's version of each of `paths` that has one (a plain, unconflicted
/// entry).
pub fn index_objects(
    git: &Git,
    root: &Path,
    paths: &[RepoPath],
) -> Result<HashMap<RepoPath, Object>, GitError> {
    let (input, asked) = blobs::index_input(paths);
    if asked.is_empty() {
        return Ok(HashMap::new());
    }
    let mut req = Request::new(root, &["cat-file", "--batch-check"]);
    req.stdin = Some(input);
    req.optional_locks = false;
    let found = blobs::parse_check(&run(git, req)?)?;
    if found.len() != asked.len() {
        return Err(GitError::Parse("index versions".into()));
    }
    Ok(asked
        .into_iter()
        .zip(found)
        .filter_map(|(i, object)| Some((paths[i].clone(), object?)))
        .collect())
}

/// The contents of the blobs `oids`.
pub fn read_blobs(
    git: &Git,
    root: &Path,
    oids: &[&String],
) -> Result<HashMap<String, Vec<u8>>, GitError> {
    if oids.is_empty() {
        return Ok(HashMap::new());
    }
    let mut req = Request::new(root, &["cat-file", "--batch"]);
    req.stdin = Some(blobs::object_input(oids.iter().copied()));
    req.optional_locks = false;
    req.max_output = MAX_BLOB_OUTPUT;
    blobs::parse_objects(&run(git, req)?)
}

/// The objects `path` has at each of `revs` ("" for the index, "HEAD" for the last
/// commit), `None` where it has none. Cheap: no contents are read.
pub fn version_objects(
    git: &Git,
    root: &Path,
    path: &RepoPath,
    revs: &[&str],
) -> Result<Vec<Option<Object>>, GitError> {
    let Some(input) = blobs::versions_input(path, revs) else {
        return Err(GitError::Parse("a file name with a line break".into()));
    };
    let mut req = Request::new(root, &["cat-file", "--batch-check"]);
    req.stdin = Some(input);
    req.optional_locks = false;
    let found = blobs::parse_check(&run(git, req)?)?;
    if found.len() != revs.len() {
        return Err(GitError::Parse("file versions".into()));
    }
    Ok(found)
}

/// The contents of `objects` (those up to `max_bytes`), in order; `None` for missing
/// or larger ones.
pub fn read_objects(
    git: &Git,
    root: &Path,
    objects: &[Option<Object>],
    max_bytes: u64,
) -> Result<Vec<Option<Vec<u8>>>, GitError> {
    let small = |o: &Option<Object>| o.clone().filter(|o| o.size <= max_bytes);
    let wanted: Vec<&String> = objects
        .iter()
        .flatten()
        .filter(|o| o.size <= max_bytes)
        .map(|o| &o.oid)
        .collect();
    let contents = read_blobs(git, root, &wanted)?;
    Ok(objects
        .iter()
        .map(|o| small(o).and_then(|o| contents.get(&o.oid).cloned()))
        .collect())
}

/// `path` at each of `revs`: its contents, or `None` where it has none (or it is
/// larger than `max_bytes`).
pub fn read_versions(
    git: &Git,
    root: &Path,
    path: &RepoPath,
    revs: &[&str],
    max_bytes: u64,
) -> Result<Vec<Option<Vec<u8>>>, GitError> {
    let objects = version_objects(git, root, path, revs)?;
    read_objects(git, root, &objects, max_bytes)
}

/// A file's entry in the index: its mode and object id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub mode: String,
    pub oid: String,
}

/// `path`'s entry in the index. `None` when it has none, is in a merge conflict, or is
/// not a regular file.
pub fn index_entry(
    git: &Git,
    root: &Path,
    path: &RepoPath,
) -> Result<Option<IndexEntry>, GitError> {
    let Some(arg) = path.to_arg() else {
        return Ok(None);
    };
    let mut req = Request::new(root, &["ls-files", "--stage", "-z", "--"]);
    req.args.push(arg);
    req.optional_locks = false;
    let out = run(git, req)?;
    let mut found = None;
    for record in out.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        // "<mode> <oid> <stage>\t<path>"
        let Some(tab) = record.iter().position(|&b| b == b'\t') else {
            return Err(GitError::Parse("index entry".into()));
        };
        if record[tab + 1..] != path.0[..] {
            continue;
        }
        let head = std::str::from_utf8(&record[..tab])
            .map_err(|_| GitError::Parse("index entry".into()))?;
        let mut parts = head.split(' ');
        let (Some(mode), Some(oid), Some(stage)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(GitError::Parse("index entry".into()));
        };
        if stage != "0" || found.is_some() {
            // A conflict (stages 1 to 3).
            return Ok(None);
        }
        found = Some(IndexEntry {
            mode: mode.to_string(),
            oid: oid.to_string(),
        });
    }
    Ok(found.filter(|e| e.mode == "100644" || e.mode == "100755"))
}

/// Replaces `path`'s contents in the index with `contents` (exact bytes: no line
/// ending or other filters), keeping its mode. Refused unless the index still holds
/// `expected_oid` for it, so a change made meanwhile (in a terminal) is not lost.
pub fn write_index_version(
    git: &Git,
    root: &Path,
    path: &RepoPath,
    expected_oid: &str,
    contents: &[u8],
) -> Result<(), GitError> {
    let changed = || GitError::Failed {
        code: None,
        message: "Git's copy of the file changed meanwhile. Try again.".into(),
    };
    let entry = index_entry(git, root, path)?.ok_or_else(changed)?;
    if entry.oid != expected_oid {
        return Err(changed());
    }
    let mut req = Request::new(root, &["hash-object", "-w", "--stdin", "--no-filters"]);
    req.stdin = Some(contents.to_vec());
    req.timeout = LOCAL_TIMEOUT;
    let out = run(git, req)?;
    let oid = std::str::from_utf8(&out)
        .map(str::trim)
        .ok()
        .filter(|o| (o.len() == 40 || o.len() == 64) && o.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| GitError::Parse("object id".into()))?
        .to_string();
    let mut info = format!("{} {oid}\t", entry.mode).into_bytes();
    info.extend_from_slice(&path.0);
    info.push(0);
    let mut req = Request::new(root, &["update-index", "-z", "--index-info"]);
    req.stdin = Some(info);
    req.timeout = LOCAL_TIMEOUT;
    run(git, req).map(drop)
}

// ------------------------------------------------------------------ stash

/// `git stash <args>`. Stash runs other git commands inside with pathspecs of its own
/// (to clean new files away, for one), which literal pathspecs would break; no
/// stash command here takes a path from the user.
fn stash_request<'a>(root: &'a Path, args: &[&str]) -> Request<'a> {
    let mut req = Request::new(root, &["--no-literal-pathspecs", "stash"]);
    req.args.extend(args.iter().map(std::ffi::OsString::from));
    req.timeout = LOCAL_TIMEOUT;
    req
}

/// The stash list, newest first.
pub fn stashes(git: &Git, root: &Path) -> Result<Vec<Stash>, GitError> {
    let max = format!("--max-count={}", history::MAX_STASHES);
    let mut req = stash_request(root, &["list", "-z", &max, history::STASH_FORMAT]);
    req.optional_locks = false;
    history::parse_stashes(&run(git, req)?)
}

/// The commit `rev` names, or `None` if it names none.
pub(crate) fn resolve(git: &Git, root: &Path, rev: &str) -> Result<Option<String>, GitError> {
    let mut req = Request::new(
        root,
        &["rev-parse", "--verify", "--quiet", "--end-of-options"],
    );
    req.args.push(format!("{rev}^{{commit}}").into());
    req.optional_locks = false;
    match run(git, req) {
        Ok(out) => Ok(Some(String::from_utf8_lossy(&out).trim().to_string())),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(None),
        Err(err) => Err(err),
    }
}

/// Saves the uncommitted changes (and new files, with `untracked`) as a stash and
/// cleans them from the folder. `false` when there was nothing to save.
pub fn stash_push(
    git: &Git,
    root: &Path,
    message: Option<&str>,
    untracked: bool,
) -> Result<bool, GitError> {
    let before = resolve(git, root, "refs/stash")?;
    let mut req = stash_request(root, &["push", "--quiet"]);
    if untracked {
        req.args.push("--include-untracked".into());
    }
    if let Some(message) = message.map(str::trim).filter(|m| !m.is_empty()) {
        req.args.push(format!("--message={message}").into());
    }
    run(git, req)?;
    Ok(resolve(git, root, "refs/stash")? != before)
}

/// Fails unless `stash` is still at its place in the list (another stash was not
/// made or dropped meanwhile, in a terminal).
fn check_stash(git: &Git, root: &Path, stash: &Stash) -> Result<(), GitError> {
    if resolve(git, root, &stash.name())?.as_deref() == Some(stash.oid.as_str()) {
        Ok(())
    } else {
        Err(GitError::Failed {
            code: None,
            message: "The stash list changed meanwhile. Try again.".into(),
        })
    }
}

/// Applies `stash` to the folder; `pop` also drops it if that went without conflicts.
pub fn stash_apply(git: &Git, root: &Path, stash: &Stash, pop: bool) -> Result<(), GitError> {
    check_stash(git, root, stash)?;
    let verb = if pop { "pop" } else { "apply" };
    let mut req = stash_request(root, &[verb, "--quiet"]);
    req.args.push(stash.name().into());
    run(git, req).map(drop)
}

/// Deletes `stash`.
pub fn stash_drop(git: &Git, root: &Path, stash: &Stash) -> Result<(), GitError> {
    check_stash(git, root, stash)?;
    let mut req = stash_request(root, &["drop", "--quiet"]);
    req.args.push(stash.name().into());
    run(git, req).map(drop)
}

// ------------------------------------------------------------ branches, history

/// Whether every commit of local branch `name` is in HEAD (deleting it loses nothing).
pub fn branch_merged(git: &Git, root: &Path, name: &str) -> Result<bool, GitError> {
    let mut req = Request::new(root, &["merge-base", "--is-ancestor", "--end-of-options"]);
    req.args.push(format!("refs/heads/{name}").into());
    req.args.push("HEAD".into());
    req.optional_locks = false;
    match run(git, req) {
        Ok(_) => Ok(true),
        Err(GitError::Failed { code: Some(1), .. }) => Ok(false),
        Err(err) => Err(err),
    }
}

/// Deletes local branch `name`, merged or not (the caller asks first when not).
pub fn delete_branch(git: &Git, root: &Path, name: &str) -> Result<(), GitError> {
    let mut req = Request::new(root, &["branch", "-D", "--end-of-options"]);
    req.args.push(name.into());
    req.timeout = LOCAL_TIMEOUT;
    run(git, req).map(drop)
}

/// The commit HEAD is at, if any.
pub fn head_commit(git: &Git, root: &Path) -> Result<Option<String>, GitError> {
    resolve(git, root, "HEAD")
}

/// Takes back commit `head` (which HEAD must still be at), keeping its changes staged:
/// the branch moves to its parent, or back to no commits if it was the first. Gives
/// the commit's message.
pub fn undo_commit(git: &Git, root: &Path, head: &str) -> Result<String, GitError> {
    if !history::is_oid(head) {
        return Err(GitError::Parse("commit id".into()));
    }
    let mut req = Request::new(root, &["log", "-1", "--format=%B", "--end-of-options"]);
    req.args.push(head.into());
    req.optional_locks = false;
    let message = String::from_utf8_lossy(&run(git, req)?)
        .trim_end()
        .to_string();
    let parent = resolve(git, root, &format!("{head}~1"))?;
    // update-ref with the old value moves the branch only if it is still at `head`.
    let mut req = match &parent {
        Some(parent) => {
            let mut req = Request::new(root, &["update-ref", "-m", "undo commit", "HEAD"]);
            req.args.push(parent.into());
            req
        }
        None => Request::new(root, &["update-ref", "-d", "HEAD"]),
    };
    req.args.push(head.into());
    req.timeout = LOCAL_TIMEOUT;
    run(git, req)?;
    Ok(message)
}

/// Merges `branch` into the current branch, with git's own merge message.
pub fn merge(git: &Git, root: &Path, branch: &str, cancel: &Cancel) -> Result<(), GitError> {
    let mut req = Request::new(root, &["merge", "--no-edit", "--end-of-options"]);
    req.args.push(branch.into());
    // Merge hooks can run as long as commit hooks.
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    run(git, req).map(drop)
}

/// Whether a merge is waiting for its conflicts to be resolved.
pub fn merge_in_progress(git: &Git, root: &Path) -> Result<bool, GitError> {
    Ok(resolve(git, root, "MERGE_HEAD")?.is_some())
}

/// The message git prepared for the merge commit, without its comment lines.
pub fn merge_message(git: &Git, root: &Path) -> Result<Option<String>, GitError> {
    let mut req = Request::new(root, &["rev-parse", "--git-path", "MERGE_MSG"]);
    req.optional_locks = false;
    let out = run(git, req)?;
    let path = root.join(String::from_utf8_lossy(&out).trim());
    let Ok(file) = std::fs::File::open(&path) else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    use std::io::Read;
    file.take(64 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| GitError::Parse(e.to_string()))?;
    let text: Vec<&str> = std::str::from_utf8(&bytes)
        .unwrap_or_default()
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect();
    let text = text.join("\n").trim().to_string();
    Ok((!text.is_empty()).then_some(text))
}

/// Stops the merge in progress and puts the files back as they were before it.
pub fn abort_merge(git: &Git, root: &Path) -> Result<(), GitError> {
    let mut req = Request::new(root, &["merge", "--abort"]);
    req.timeout = LOCAL_TIMEOUT;
    run(git, req).map(drop)
}

/// Replays the current branch's own commits on top of `onto` (a branch name). Fails
/// with git's exit code when it stops on conflicts; check
/// [`crate::repo::rebase_in_progress`] to tell that from a rebase that did not start.
pub fn rebase(git: &Git, root: &Path, onto: &str, cancel: &Cancel) -> Result<(), GitError> {
    let mut req = Request::new(root, &["rebase", "--end-of-options"]);
    req.args.push(onto.into());
    // Each replayed commit can run hooks.
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    run(git, req).map(drop)
}

/// Commits the resolved, staged files (keeping the commit's message) and replays the
/// rest; fails again if the next commit has conflicts too.
pub fn continue_rebase(git: &Git, root: &Path, cancel: &Cancel) -> Result<(), GitError> {
    let mut req = Request::new(root, &["rebase", "--continue"]);
    req.timeout = COMMIT_TIMEOUT;
    req.cancel = Some(cancel);
    run(git, req).map(drop)
}

/// Stops the rebase and puts the branch back where it was before it.
pub fn abort_rebase(git: &Git, root: &Path) -> Result<(), GitError> {
    let mut req = Request::new(root, &["rebase", "--abort"]);
    req.timeout = LOCAL_TIMEOUT;
    run(git, req).map(drop)
}

/// How many commits a rebase onto `onto` (a local or remote-tracking branch) would
/// rewrite that are already on the current branch's upstream (pushing afterwards
/// would need a force push). 0 when there is no upstream.
pub fn pushed_commits_rewritten(git: &Git, root: &Path, onto: &str) -> Result<u32, GitError> {
    let onto = match resolve(git, root, &format!("refs/heads/{onto}"))? {
        Some(oid) => Some(oid),
        None => resolve(git, root, &format!("refs/remotes/{onto}"))?,
    };
    let (Some(upstream), Some(head), Some(onto)) = (
        resolve(git, root, "@{upstream}")?,
        resolve(git, root, "HEAD")?,
        onto,
    ) else {
        return Ok(0);
    };
    // The pushed part of the branch ends where it and its upstream meet.
    let mut req = Request::new(root, &["merge-base", "--end-of-options"]);
    req.args.push(head.into());
    req.args.push(upstream.into());
    req.optional_locks = false;
    let base = match run(git, req) {
        Ok(out) => String::from_utf8_lossy(&out).trim().to_string(),
        Err(GitError::Failed { code: Some(1), .. }) => return Ok(0),
        Err(err) => return Err(err),
    };
    if !history::is_oid(&base) {
        return Err(GitError::Parse("merge base".into()));
    }
    // Rewritten: what the branch has that `onto` lacks; pushed: up to the base.
    let mut req = Request::new(root, &["rev-list", "--count", "--end-of-options"]);
    req.args.push(base.into());
    req.args.push(format!("^{onto}").into());
    req.optional_locks = false;
    let out = run(git, req)?;
    String::from_utf8_lossy(&out)
        .trim()
        .parse()
        .map_err(|_| GitError::Parse("commit count".into()))
}

/// The commits that changed `path` (following renames), newest first.
pub fn file_history(
    git: &Git,
    root: &Path,
    path: &RepoPath,
    cancel: &Cancel,
) -> Result<Vec<history::FileCommit>, GitError> {
    let Some(arg) = path.to_arg() else {
        return Err(GitError::Parse("file name".into()));
    };
    let max = format!("--max-count={}", history::MAX_HISTORY);
    let mut req = Request::new(
        root,
        &[
            "log",
            "--follow",
            "-z",
            "--name-status",
            "--no-color",
            &max,
            history::HISTORY_FORMAT,
            "--",
        ],
    );
    req.args.push(arg);
    req.optional_locks = false;
    req.cancel = Some(cancel);
    history::parse_file_history(&run(git, req)?, path)
}

/// One page of the commit graph: `count` commits after the first `skip`, children
/// before parents, over every branch, remote branch and tag, and HEAD.
pub fn graph_page(
    git: &Git,
    root: &Path,
    skip: usize,
    count: usize,
    cancel: &Cancel,
) -> Result<Vec<GraphCommit>, GitError> {
    let skip = format!("--skip={skip}");
    let max = format!("--max-count={count}");
    let mut req = Request::new(
        root,
        &[
            "log",
            "--date-order",
            "--no-color",
            // A signature check per commit would be slow and adds lines.
            "--no-show-signature",
            &skip,
            &max,
            graph::LOG_FORMAT,
            "--branches",
            "--remotes",
            "--tags",
            "HEAD",
            "--",
        ],
    );
    req.optional_locks = false;
    req.cancel = Some(cancel);
    graph::parse_log(&run(git, req)?)
}

/// The branches, remote branches and tags at each commit.
pub fn graph_refs(
    git: &Git,
    root: &Path,
) -> Result<std::collections::HashMap<String, Vec<GraphRef>>, GitError> {
    let list = graph::refs_args();
    let list: Vec<&str> = list.iter().map(String::as_str).collect();
    let mut req = Request::new(root, &list);
    req.optional_locks = false;
    graph::parse_refs(&run(git, req)?)
}

/// The files commit `oid` changed, compared with `parent` (its first parent; `None`
/// for a first commit); also whether the list was cut short.
pub fn commit_files(
    git: &Git,
    root: &Path,
    oid: &str,
    parent: Option<&str>,
    cancel: &Cancel,
) -> Result<(Vec<ChangedFile>, bool), GitError> {
    if !history::is_oid(oid) || parent.is_some_and(|p| !history::is_oid(p)) {
        return Err(GitError::Parse("commit id".into()));
    }
    let mut req = Request::new(
        root,
        &[
            "diff-tree",
            "-r",
            "-z",
            "-M",
            "--name-status",
            "--no-commit-id",
        ],
    );
    match parent {
        Some(parent) => req.args.push(parent.into()),
        None => req.args.push("--root".into()),
    }
    req.args.push(oid.into());
    req.optional_locks = false;
    req.cancel = Some(cancel);
    graph::parse_name_status(&run(git, req)?)
}

/// Who last changed each line of `path`, whose current text is `contents` (as the
/// bytes of the file would be: unsaved edits count as uncommitted lines).
pub fn blame(
    git: &Git,
    root: &Path,
    path: &RepoPath,
    contents: Vec<u8>,
    cancel: &Cancel,
) -> Result<Blame, GitError> {
    let Some(arg) = path.to_arg() else {
        return Err(GitError::Parse("file name".into()));
    };
    let mut req = Request::new(root, &["blame", "--porcelain", "--contents", "-", "--"]);
    req.args.push(arg);
    req.stdin = Some(contents);
    req.optional_locks = false;
    req.max_output = 256 * 1024 * 1024;
    req.cancel = Some(cancel);
    history::parse_blame(&run(git, req)?)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::status::{Head, Kind};

    /// A real repository in a temp folder, with a known identity.
    pub(crate) fn repo(name: &str) -> Option<(Git, std::path::PathBuf)> {
        let git = Git::find()?;
        let dir = std::env::temp_dir().join(format!("git-ops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let dir = std::path::PathBuf::from(text_path(&dir));
        init(&git, &dir).unwrap();
        for (key, value) in [
            ("user.name", "Test"),
            ("user.email", "test@example.invalid"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
        ] {
            run(&git, Request::new(&dir, &["config", key, value])).unwrap();
        }
        Some((git, dir))
    }

    /// Without the `\\?\` prefix canonicalize adds on Windows.
    fn text_path(path: &Path) -> String {
        let text = path.display().to_string();
        text.strip_prefix(r"\\?\").map(String::from).unwrap_or(text)
    }

    fn p(s: &str) -> RepoPath {
        RepoPath(s.as_bytes().to_vec())
    }

    #[test]
    fn the_commit_graph_of_a_real_repository() {
        let Some((git, dir)) = repo("graph") else {
            return;
        };
        let cancel = Cancel::default();
        let commit_file = |name: &str, text: &str, message: &str| {
            std::fs::write(dir.join(name), text).unwrap();
            stage(&git, &dir, &[p(name)]).unwrap();
            commit(&git, &dir, message, &cancel).unwrap();
        };
        commit_file("a.txt", "one\n", "first");
        let first = head_commit(&git, &dir).unwrap().unwrap();
        create_branch(&git, &dir, "side").unwrap();
        commit_file("b.txt", "side\n", "on side");
        switch(&git, &dir, "master", false)
            .or_else(|_| switch(&git, &dir, "main", false))
            .unwrap();
        commit_file("a.txt", "two\n", "on main");
        merge(&git, &dir, "side", &cancel).unwrap();
        let tip = head_commit(&git, &dir).unwrap().unwrap();
        create_branch_at(&git, &dir, "at-first", &first).unwrap();
        assert!(create_branch_at(&git, &dir, "bad", "HEAD~1").is_err());

        let page = graph_page(&git, &dir, 0, 100, &cancel).unwrap();
        assert_eq!(page.len(), 4);
        assert_eq!(page[0].oid, tip);
        assert_eq!(page[0].parents.len(), 2);
        assert_eq!(page.last().unwrap().oid, first);
        let rest = graph_page(&git, &dir, 3, 100, &cancel).unwrap();
        assert_eq!(rest.len(), 1);

        let mut layout = graph::Layout::default();
        let rows: Vec<_> = page.iter().map(|c| layout.push(c)).collect();
        assert_eq!(rows.iter().map(|r| r.width).max(), Some(2));
        assert_eq!(rows.last().unwrap().lane, 0);

        let refs = graph_refs(&git, &dir).unwrap();
        assert_eq!(refs[&tip][0].kind, graph::RefKind::Head);
        assert!(refs[&first].iter().any(|r| r.name == "at-first"));

        // The merge against its first parent brings in b.txt; the first commit adds a.txt.
        let (files, cut) =
            commit_files(&git, &dir, &tip, Some(&page[0].parents[0]), &cancel).unwrap();
        assert!(!cut);
        assert_eq!(files.len(), 1);
        assert_eq!((files[0].status, &files[0].path), ('A', &p("b.txt")));
        let (files, _) = commit_files(&git, &dir, &first, None, &cancel).unwrap();
        assert_eq!(files[0].path, p("a.txt"));
        assert!(commit_files(&git, &dir, "--output=x", None, &cancel).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn staging_committing_and_branches_in_a_real_repository() {
        let Some((git, dir)) = repo("flow") else {
            return;
        };
        let cancel = Cancel::default();
        let s = status(&git, &dir, None).unwrap();
        assert!(matches!(s.head, Head::Unborn(_)));

        // Odd names are just names: pathspec magic and leading dashes do nothing.
        std::fs::write(dir.join("a.txt"), "one\n").unwrap();
        std::fs::write(dir.join(":(glob)*"), "magic?\n").ok();
        std::fs::write(dir.join("-rf"), "dash\n").unwrap();
        let s = status(&git, &dir, None).unwrap();
        assert!(
            s.entries
                .iter()
                .all(|e| e.unstaged == Some(Kind::Untracked))
        );
        stage(&git, &dir, &[p("a.txt")]).unwrap();
        let s = status(&git, &dir, None).unwrap();
        let staged: Vec<_> = s.entries.iter().filter(|e| e.staged.is_some()).collect();
        assert_eq!(staged.len(), 1, "{:?}", s.entries);
        assert_eq!(staged[0].path, p("a.txt"));

        // Unstaging before the first commit, then again.
        unstage(&git, &dir, &[p("a.txt")], true).unwrap();
        let s = status(&git, &dir, None).unwrap();
        assert!(s.entries.iter().all(|e| e.staged.is_none()));
        stage(&git, &dir, &[p("a.txt"), p("-rf")]).unwrap();
        commit(&git, &dir, "first\n\n# not a comment, kept", &cancel).unwrap();
        let s = status(&git, &dir, None).unwrap();
        assert!(matches!(&s.head, Head::Branch(_)));
        assert!(s.entries.iter().all(|e| e.path != p("a.txt")));

        // A change, its index copy, and discarding it.
        std::fs::write(dir.join("a.txt"), "two\n").unwrap();
        let objects = index_objects(&git, &dir, &[p("a.txt"), p("missing.txt")]).unwrap();
        assert_eq!(objects.len(), 1);
        let object = objects[&p("a.txt")].clone();
        assert_eq!(object.size, 4);
        let blobs = read_blobs(&git, &dir, &[&object.oid]).unwrap();
        assert_eq!(blobs[&object.oid], b"one\n");
        discard(&git, &dir, &[p("a.txt")]).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("a.txt")).unwrap(), "one\n");

        // Staging part of a file: the index gets exactly the new bytes, only while it
        // still holds the version the change was made against.
        std::fs::write(dir.join("a.txt"), "one\nlocal\n").unwrap();
        let entry = index_entry(&git, &dir, &p("a.txt")).unwrap().unwrap();
        assert_eq!(entry.mode, "100644");
        assert_eq!(entry.oid, object.oid);
        assert!(write_index_version(&git, &dir, &p("a.txt"), "0000", b"x\n").is_err());
        write_index_version(&git, &dir, &p("a.txt"), &object.oid, b"one\nstaged\n").unwrap();
        let versions = read_versions(&git, &dir, &p("a.txt"), &["", "HEAD"], 1 << 20).unwrap();
        assert_eq!(versions[0].as_deref(), Some(&b"one\nstaged\n"[..]));
        assert_eq!(versions[1].as_deref(), Some(&b"one\n"[..]));
        let none = read_versions(&git, &dir, &p("nope.txt"), &["", "HEAD"], 1 << 20).unwrap();
        assert_eq!(none, vec![None, None]);
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "one\nlocal\n"
        );
        assert!(index_entry(&git, &dir, &p("nope.txt")).unwrap().is_none());
        // Back to the committed version for the rest of the test.
        unstage(&git, &dir, &[p("a.txt")], false).unwrap();
        discard(&git, &dir, &[p("a.txt")]).unwrap();

        // Branches.
        assert!(check_branch_name(&git, &dir, "bad..name").is_err());
        assert!(check_branch_name(&git, &dir, "-x").is_err());
        let name = check_branch_name(&git, &dir, "feature/x").unwrap();
        create_branch(&git, &dir, &name).unwrap();
        let list = branches(&git, &dir).unwrap();
        assert!(list.iter().any(|b| b.name == "feature/x" && b.current));
        let other = list.iter().find(|b| !b.current).unwrap().name.clone();
        switch(&git, &dir, &other, false).unwrap();
        assert_eq!(status(&git, &dir, None).unwrap().head, Head::Branch(other));

        // Stage everything, including a deletion.
        std::fs::remove_file(dir.join("-rf")).unwrap();
        stage_all(&git, &dir).unwrap();
        let s = status(&git, &dir, None).unwrap();
        assert!(s.entries.iter().any(|e| e.staged == Some(Kind::Deleted)));
        assert!(s.entries.iter().all(|e| e.unstaged.is_none()));
        assert!(remotes(&git, &dir).unwrap().is_empty());
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn picking_reverting_and_tagging_commits() {
        use crate::pick::{self, Replay, Replayed};
        let Some((git, dir)) = repo("pick") else {
            return;
        };
        let cancel = Cancel::default();
        let commit_file = |name: &str, text: &str, message: &str| {
            std::fs::write(dir.join(name), text).unwrap();
            stage_all(&git, &dir).unwrap();
            commit(&git, &dir, message, &cancel).unwrap();
            head_commit(&git, &dir).unwrap().unwrap()
        };
        let read = |name: &str| std::fs::read_to_string(dir.join(name)).ok();
        let replay = |what, oid: &str| pick::replay(&git, &dir, what, oid, &cancel);
        let first = commit_file("a.txt", "one\n", "first");
        create_branch(&git, &dir, "side").unwrap();
        let added = commit_file("b.txt", "side\n", "add b");
        let clashing = commit_file("a.txt", "side\n", "a on side");
        run(&git, Request::new(&dir, &["switch", "-"])).unwrap();
        let mine = commit_file("a.txt", "mine\n", "a on main");

        assert_eq!(replay(Replay::CherryPick, &added).unwrap(), Replayed::Done);
        assert_eq!(read("b.txt").unwrap(), "side\n");
        // Its changes are here already: nothing is left waiting.
        assert_eq!(
            replay(Replay::CherryPick, &added).unwrap(),
            Replayed::Nothing
        );
        assert_eq!(pick::replay_in_progress(&git, &dir).unwrap(), None);

        let before = head_commit(&git, &dir).unwrap();
        for what in [Replay::CherryPick, Replay::Revert] {
            assert_eq!(replay(what, &clashing).unwrap(), Replayed::Conflicts);
            assert_eq!(pick::replay_in_progress(&git, &dir).unwrap(), Some(what));
            // Another one has to wait.
            assert!(replay(what, &added).is_err());
            pick::abort_replay(&git, &dir, what).unwrap();
            assert_eq!(read("a.txt").unwrap(), "mine\n");
        }
        assert_eq!(head_commit(&git, &dir).unwrap(), before);

        // Conflicts resolved and committed keep the original message at hand.
        replay(Replay::CherryPick, &clashing).unwrap();
        std::fs::write(dir.join("a.txt"), "both\n").unwrap();
        stage_all(&git, &dir).unwrap();
        let message = merge_message(&git, &dir).unwrap().unwrap();
        assert!(message.starts_with("a on side"), "{message}");
        commit(&git, &dir, &message, &cancel).unwrap();
        assert_eq!(pick::replay_in_progress(&git, &dir).unwrap(), None);

        // A merge is reverted as what it brought in.
        create_branch(&git, &dir, "more").unwrap();
        commit_file("c.txt", "c\n", "add c");
        run(&git, Request::new(&dir, &["switch", "-"])).unwrap();
        commit_file("d.txt", "d\n", "add d");
        merge(&git, &dir, "more", &cancel).unwrap();
        let merged = head_commit(&git, &dir).unwrap().unwrap();
        assert_eq!(replay(Replay::Revert, &merged).unwrap(), Replayed::Done);
        assert_eq!((read("c.txt"), read("d.txt")), (None, Some("d\n".into())));

        // Changes that are not committed are never overwritten.
        std::fs::write(dir.join("a.txt"), "unsaved work\n").unwrap();
        assert!(replay(Replay::CherryPick, &mine).is_err());
        assert!(pick::checkout_commit(&git, &dir, &first).is_err());
        assert_eq!(read("a.txt").unwrap(), "unsaved work\n");
        discard(&git, &dir, &[p("a.txt")]).unwrap();
        pick::checkout_commit(&git, &dir, &first).unwrap();
        let s = status(&git, &dir, None).unwrap();
        assert!(matches!(s.head, Head::Detached(_)));
        for bad in ["--quit", "HEAD", ""] {
            assert!(replay(Replay::CherryPick, bad).is_err());
            assert!(pick::checkout_commit(&git, &dir, bad).is_err());
        }

        pick::create_tag(&git, &dir, "v1", &first, None).unwrap();
        pick::create_tag(&git, &dir, "v2/é", &mine, Some("Second\n\nmore")).unwrap();
        for bad in ["-d", "a b", "a..b", "", "v1"] {
            assert!(pick::create_tag(&git, &dir, bad, &first, None).is_err());
        }
        let tags = pick::tags(&git, &dir).unwrap();
        let find = |name: &str| tags.iter().find(|t| t.name == name).unwrap().clone();
        assert_eq!(tags.len(), 2);
        assert_eq!(find("v2/é").subject, "Second");
        assert_eq!(find("v1").oid, first);
        // Pushed to another repository.
        let remote = dir.with_extension("remote");
        std::fs::create_dir_all(&remote).unwrap();
        run(&git, Request::new(&remote, &["init", "--bare", "--quiet"])).unwrap();
        let mut add = Request::new(&dir, &["remote", "add", "origin"]);
        add.args.push(remote.clone().into());
        run(&git, add).unwrap();
        pick::push_tag(&git, &dir, "origin", &find("v2/é"), &cancel).unwrap();
        assert_eq!(pick::tags(&git, &remote).unwrap().len(), 1);
        // Moved meanwhile: not deleted.
        let mut stale = find("v1");
        stale.oid = mine.clone();
        assert!(pick::delete_tag(&git, &dir, &stale).is_err());
        pick::delete_tag(&git, &dir, &find("v1")).unwrap();
        assert_eq!(pick::tags(&git, &dir).unwrap().len(), 1);
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&remote).ok();
    }

    #[test]
    fn rebase_stops_aborts_and_continues() {
        let Some((git, dir)) = repo("rebase") else {
            return;
        };
        let cancel = Cancel::default();
        let git_dir = crate::repo::discover(&dir).unwrap().git_dir;
        let commit_file = |text: &str, message: &str| {
            std::fs::write(dir.join("a.txt"), text).unwrap();
            stage_all(&git, &dir).unwrap();
            commit(&git, &dir, message, &cancel).unwrap();
        };
        commit_file("one\n", "first");
        create_branch(&git, &dir, "other").unwrap();
        commit_file("other\n", "on other");
        let other = head_commit(&git, &dir).unwrap().unwrap();
        run(&git, Request::new(&dir, &["switch", "-"])).unwrap();
        commit_file("mine\n", "mine");
        let mine = head_commit(&git, &dir).unwrap().unwrap();
        assert_eq!(pushed_commits_rewritten(&git, &dir, "other").unwrap(), 0);
        // With "mine" on the upstream, rebasing would rewrite it.
        run(&git, Request::new(&dir, &["branch", "up"])).unwrap();
        run(
            &git,
            Request::new(&dir, &["branch", "--set-upstream-to=up"]),
        )
        .unwrap();
        assert_eq!(pushed_commits_rewritten(&git, &dir, "other").unwrap(), 1);
        assert_eq!(pushed_commits_rewritten(&git, &dir, "no-such").unwrap(), 0);

        // Both changed the same line: the rebase stops, and aborting puts it back.
        assert!(rebase(&git, &dir, "other", &cancel).is_err());
        assert!(crate::repo::rebase_in_progress(&git_dir));
        let branch = crate::repo::rebase_branch(&git_dir).unwrap();
        abort_rebase(&git, &dir).unwrap();
        assert_eq!(crate::repo::rebase_branch(&git_dir), None);
        let out = run(&git, Request::new(&dir, &["branch", "--show-current"])).unwrap();
        assert_eq!(String::from_utf8_lossy(&out).trim(), branch);
        assert!(!crate::repo::rebase_in_progress(&git_dir));
        assert_eq!(head_commit(&git, &dir).unwrap().unwrap(), mine);

        // Again, resolved this time: the commit keeps its message, on top of "other"
        // (no editor is waited for).
        assert!(rebase(&git, &dir, "other", &cancel).is_err());
        std::fs::write(dir.join("a.txt"), "resolved\n").unwrap();
        stage_all(&git, &dir).unwrap();
        continue_rebase(&git, &dir, &cancel).unwrap();
        assert!(!crate::repo::rebase_in_progress(&git_dir));
        let out = run(
            &git,
            Request::new(&dir, &["log", "-1", "--format=%s%x1f%P"]),
        )
        .unwrap();
        assert_eq!(
            String::from_utf8_lossy(&out).trim(),
            format!("mine\x1f{other}")
        );
    }

    #[test]
    fn stash_undo_merge_and_blame_in_a_real_repository() {
        let Some((git, dir)) = repo("history") else {
            return;
        };
        let cancel = Cancel::default();
        std::fs::write(dir.join("a.txt"), "one\ntwo\n").unwrap();
        stage_all(&git, &dir).unwrap();
        commit(&git, &dir, "first", &cancel).unwrap();
        let first = head_commit(&git, &dir).unwrap().unwrap();

        // History: the one commit so far.
        let log = file_history(&git, &dir, &p("a.txt"), &cancel).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!((log[0].oid.as_str(), log[0].status), (first.as_str(), 'A'));

        // Blame: committed lines and an unsaved one.
        let b = blame(
            &git,
            &dir,
            &p("a.txt"),
            b"one\nnew\ntwo\n".to_vec(),
            &cancel,
        )
        .unwrap();
        assert_eq!(b.lines.len(), 3);
        assert_eq!(b.commits[b.lines[0] as usize].oid, first);
        assert_eq!(b.commits[b.lines[0] as usize].summary, "first");
        assert_eq!(
            b.commits[b.lines[0] as usize]
                .path
                .as_ref()
                .map(|p| p.0.as_slice()),
            Some(&b"a.txt"[..])
        );
        assert!(b.commits[b.lines[1] as usize].is_uncommitted());

        // Stash and get it back.
        assert!(!stash_push(&git, &dir, None, false).unwrap());
        std::fs::write(dir.join("a.txt"), "changed\n").unwrap();
        std::fs::write(dir.join("new.txt"), "new\n").unwrap();
        assert!(stash_push(&git, &dir, Some("  my work "), true).unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "one\ntwo\n"
        );
        assert!(!dir.join("new.txt").exists());
        let list = stashes(&git, &dir).unwrap();
        assert_eq!(list.len(), 1);
        assert!(list[0].message.ends_with("my work"), "{:?}", list[0]);
        let mut moved = list[0].clone();
        moved.oid = first.clone();
        assert!(stash_apply(&git, &dir, &moved, true).is_err());
        stash_apply(&git, &dir, &list[0], false).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "changed\n"
        );
        assert!(dir.join("new.txt").exists());
        stash_drop(&git, &dir, &list[0]).unwrap();
        assert!(stashes(&git, &dir).unwrap().is_empty());
        std::fs::remove_file(dir.join("new.txt")).unwrap();
        discard(&git, &dir, &[p("a.txt")]).unwrap();

        // Undo a commit: its changes stay staged; HEAD must not have moved on.
        std::fs::write(dir.join("a.txt"), "one\ntwo\nthree\n").unwrap();
        stage_all(&git, &dir).unwrap();
        commit(&git, &dir, "second\n\nbody", &cancel).unwrap();
        let second = head_commit(&git, &dir).unwrap().unwrap();
        assert!(undo_commit(&git, &dir, &first).is_err());
        assert_eq!(undo_commit(&git, &dir, &second).unwrap(), "second\n\nbody");
        assert_eq!(head_commit(&git, &dir).unwrap(), Some(first.clone()));
        let s = status(&git, &dir, None).unwrap();
        assert!(s.entries.iter().any(|e| e.staged == Some(Kind::Modified)));

        // Branches: merged or not, merging, and a conflict aborted.
        commit(&git, &dir, "second", &cancel).unwrap();
        create_branch(&git, &dir, "side").unwrap();
        std::fs::write(dir.join("a.txt"), "side\n").unwrap();
        stage_all(&git, &dir).unwrap();
        commit(&git, &dir, "on side", &cancel).unwrap();
        let main = branches(&git, &dir)
            .unwrap()
            .into_iter()
            .find(|b| !b.current && !b.remote)
            .unwrap()
            .name;
        switch(&git, &dir, &main, false).unwrap();
        assert!(!branch_merged(&git, &dir, "side").unwrap());
        std::fs::write(dir.join("a.txt"), "main\n").unwrap();
        stage_all(&git, &dir).unwrap();
        commit(&git, &dir, "on main", &cancel).unwrap();
        assert!(merge(&git, &dir, "side", &cancel).is_err());
        assert!(merge_in_progress(&git, &dir).unwrap());
        assert!(merge_message(&git, &dir).unwrap().unwrap().contains("side"));
        abort_merge(&git, &dir).unwrap();
        assert!(!merge_in_progress(&git, &dir).unwrap());
        assert_eq!(
            std::fs::read_to_string(dir.join("a.txt")).unwrap(),
            "main\n"
        );
        delete_branch(&git, &dir, "side").unwrap();
        assert!(
            !branches(&git, &dir)
                .unwrap()
                .iter()
                .any(|b| b.name == "side")
        );

        // The first commit can be undone too (back to no commits).
        let dir2 = dir.join("sub");
        std::fs::create_dir(&dir2).unwrap();
        init(&git, &dir2).unwrap();
        for (key, value) in [("user.name", "T"), ("user.email", "t@example.invalid")] {
            run(&git, Request::new(&dir2, &["config", key, value])).unwrap();
        }
        std::fs::write(dir2.join("x"), "x\n").unwrap();
        stage_all(&git, &dir2).unwrap();
        commit(&git, &dir2, "root", &cancel).unwrap();
        let root = head_commit(&git, &dir2).unwrap().unwrap();
        undo_commit(&git, &dir2, &root).unwrap();
        assert_eq!(head_commit(&git, &dir2).unwrap(), None);
        std::fs::remove_dir_all(&dir).ok();
    }
}
