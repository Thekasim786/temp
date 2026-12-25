//! Watching a folder for changes made outside the editor.
//!
//! The system reports changes one by one, often many at once (a build, a git
//! checkout). They are collected on a thread and handed over in batches after a short
//! quiet period, with duplicates removed and the batch size bounded, so the UI does
//! one refresh per burst.
//!
//! Changes inside a `.git` folder are not listed, but a batch that touched git's state
//! (the index, HEAD, branches, merge state; not its object store or lock files) also
//! reports [`Change::Repository`], so Source Control can refresh. A repository folder
//! outside the watched folder can be watched with [`Watcher::repository`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use anyhow::Result;
use notify::{RecommendedWatcher, RecursiveMode, Watcher as _};

/// A batch is sent this long after the last change...
const QUIET: Duration = Duration::from_millis(120);
/// ...or this long after the first, whichever comes first.
const MAX_WAIT: Duration = Duration::from_millis(600);
/// More distinct paths than this in one batch become a full rescan.
const MAX_PATHS: usize = 2_000;
/// Changes inside these folders are not reported (version control internals).
const IGNORED: &[&str] = &[".git", ".hg", ".svn"];
/// Parts of a git folder whose changes say nothing about the repository's state.
const GIT_NOISE: &[&str] = &["objects", "logs", "lfs", "hooks", "fsmonitor--daemon"];

/// What changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// These paths were created, changed, renamed or removed.
    Paths(Vec<PathBuf>),
    /// Too much changed, or the system lost track: re-read everything.
    Rescan,
    /// Git's state changed (a commit, staging, a branch switch, a fetch).
    Repository,
}

/// Watches a folder and everything in it while it is alive.
pub struct Watcher {
    _watcher: RecommendedWatcher,
}

impl Watcher {
    /// Starts watching `root`. `on_change` is called on a background thread.
    pub fn new(root: &Path, on_change: impl FnMut(Change) + Send + 'static) -> Result<Self> {
        Self::start(root, None, on_change)
    }

    /// Watches a repository's git folder (one outside the open folder) and reports
    /// only [`Change::Repository`].
    pub fn repository(
        git_dir: &Path,
        on_change: impl FnMut(Change) + Send + 'static,
    ) -> Result<Self> {
        Self::start(git_dir, Some(git_dir.to_path_buf()), on_change)
    }

    fn start(
        root: &Path,
        git_dir: Option<PathBuf>,
        on_change: impl FnMut(Change) + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<Option<Vec<PathBuf>>>();
        let mut watcher =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                // A closed channel means the batching thread ended; nothing to do then.
                let _ = tx.send(match event {
                    Ok(event) if event.need_rescan() => None,
                    Ok(event) => Some(event.paths),
                    Err(_) => None,
                });
            })?;
        watcher.watch(root, RecursiveMode::Recursive)?;
        std::thread::Builder::new()
            .name("folder-watcher".into())
            .spawn(move || batch(rx, git_dir.as_deref(), on_change))?;
        Ok(Self { _watcher: watcher })
    }
}

fn ignored(path: &Path) -> bool {
    path.components()
        .any(|c| IGNORED.iter().any(|name| c.as_os_str() == *name))
}

/// Whether a change at `path` changed git's state: something in a `.git` folder (or
/// in `git_dir`, when watching one) other than its object store, logs and lock files.
fn touches_repository(path: &Path, git_dir: Option<&Path>) -> bool {
    let inside = match git_dir.and_then(|dir| path.strip_prefix(dir).ok()) {
        Some(rest) => rest,
        None => {
            let mut components = path.components();
            if !components.any(|c| c.as_os_str() == ".git") {
                return false;
            }
            components.as_path()
        }
    };
    if inside
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("lock"))
    {
        return false;
    }
    match inside.components().next() {
        Some(first) => !GIT_NOISE.iter().any(|n| first.as_os_str() == *n),
        // The git folder itself (created or removed).
        None => true,
    }
}

/// Collects events into batches until the watcher (the sender) is dropped. With
/// `git_dir`, only repository changes are reported.
fn batch(
    rx: mpsc::Receiver<Option<Vec<PathBuf>>>,
    git_dir: Option<&Path>,
    mut on_change: impl FnMut(Change),
) {
    while let Ok(first) = rx.recv() {
        let started = Instant::now();
        let mut paths: HashSet<PathBuf> = HashSet::new();
        let mut rescan = false;
        let mut repository = false;
        let mut add = |event: Option<Vec<PathBuf>>, paths: &mut HashSet<PathBuf>| match event {
            None => {
                rescan = true;
                repository = true;
            }
            Some(list) => {
                for path in list {
                    if !repository && touches_repository(&path, git_dir) {
                        repository = true;
                    }
                    if !rescan && git_dir.is_none() && !ignored(&path) {
                        paths.insert(path);
                    }
                }
                if paths.len() > MAX_PATHS {
                    rescan = true;
                    paths.clear();
                }
            }
        };
        add(first, &mut paths);
        let mut closed = false;
        loop {
            let left = MAX_WAIT.saturating_sub(started.elapsed());
            if left.is_zero() {
                break;
            }
            match rx.recv_timeout(QUIET.min(left)) {
                Ok(event) => add(event, &mut paths),
                Err(RecvTimeoutError::Timeout) => break,
                // Deliver what was collected, then stop.
                Err(RecvTimeoutError::Disconnected) => {
                    closed = true;
                    break;
                }
            }
        }
        if git_dir.is_some() {
            rescan = false;
        }
        if rescan {
            on_change(Change::Rescan);
        } else if !paths.is_empty() {
            on_change(Change::Paths(paths.into_iter().collect()));
        }
        if repository {
            on_change(Change::Repository);
        }
        if closed {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bursts_become_one_batch_without_duplicates() {
        let (tx, rx) = mpsc::channel();
        let a = PathBuf::from("/r/a.txt");
        let b = PathBuf::from("/r/b.txt");
        tx.send(Some(vec![a.clone()])).unwrap();
        tx.send(Some(vec![a.clone(), b.clone()])).unwrap();
        tx.send(Some(vec![PathBuf::from("/r/.git/index")])).unwrap();
        drop(tx);
        let mut got = Vec::new();
        batch(rx, None, |c| got.push(c));
        assert_eq!(got.len(), 2);
        let Change::Paths(mut paths) = got.remove(0) else {
            panic!("expected paths");
        };
        paths.sort();
        assert_eq!(paths, vec![a, b]);
        // The index changed too: git's state is reported separately.
        assert_eq!(got, vec![Change::Repository]);
    }

    #[test]
    fn only_changes_to_gits_state_refresh_source_control() {
        let p = |s: &str| PathBuf::from(s);
        for yes in [
            "/r/.git/index",
            "/r/.git/HEAD",
            "/r/.git/refs/heads/main",
            "/r/.git",
        ] {
            assert!(touches_repository(&p(yes), None), "{yes}");
        }
        for no in [
            "/r/src/main.rs",
            "/r/.git/objects/ab/cdef",
            "/r/.git/index.lock",
            "/r/.git/logs/HEAD",
            "/r/.gitignore",
        ] {
            assert!(!touches_repository(&p(no), None), "{no}");
        }
        // A git folder watched on its own (outside the open folder).
        let dir = p("/repo/.git");
        assert!(touches_repository(&p("/repo/.git/HEAD"), Some(&dir)));
        assert!(!touches_repository(&p("/repo/.git/objects/1"), Some(&dir)));

        let (tx, rx) = mpsc::channel();
        tx.send(Some(vec![p("/r/.git/objects/x"), p("/r/.git/index.lock")]))
            .unwrap();
        drop(tx);
        let mut got = Vec::new();
        batch(rx, None, |c| got.push(c));
        assert_eq!(got, vec![]);
    }

    #[test]
    fn floods_and_lost_events_become_a_rescan() {
        let (tx, rx) = mpsc::channel();
        let many: Vec<PathBuf> = (0..MAX_PATHS + 1)
            .map(|i| PathBuf::from(format!("/r/{i}")))
            .collect();
        tx.send(Some(many)).unwrap();
        drop(tx);
        let mut got = Vec::new();
        batch(rx, None, |c| got.push(c));
        assert_eq!(got, vec![Change::Rescan]);

        // Lost events: everything is read again, git's state included.
        let (tx, rx) = mpsc::channel();
        tx.send(None).unwrap();
        drop(tx);
        let mut got = Vec::new();
        batch(rx, None, |c| got.push(c));
        assert_eq!(got, vec![Change::Rescan, Change::Repository]);
    }

    #[test]
    fn a_real_change_is_reported() {
        let dir = std::env::temp_dir().join(format!("fileops-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let dir = std::fs::canonicalize(&dir).unwrap();
        let (tx, rx) = mpsc::channel();
        let watcher = Watcher::new(&dir, move |c| {
            let _ = tx.send(c);
        })
        .unwrap();
        std::fs::write(dir.join("new.txt"), "x").unwrap();
        let change = rx.recv_timeout(Duration::from_secs(5)).expect("a change");
        match change {
            Change::Paths(paths) => {
                assert!(paths.iter().any(|p| p.ends_with("new.txt")), "{paths:?}")
            }
            Change::Rescan | Change::Repository => {}
        }
        drop(watcher);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
