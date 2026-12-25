//! The folder an agent works in: the path rules of [`fileops::Confined`] (every path
//! the model names stays inside the folder, and never writes where code or policy
//! lives), plus what the agent has read, so a file is changed only as it was read.

use std::collections::HashMap;
use std::collections::hash_map::DefaultHasher;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use fileops::Confined;

/// Files whose reads are remembered (enough for any session).
const MAX_TRACKED: usize = 10_000;

#[derive(Debug)]
pub struct Workspace {
    paths: Confined,
    tracker: Mutex<Tracker>,
}

impl Workspace {
    pub fn new(root: &Path) -> Result<Self, String> {
        Ok(Self {
            paths: Confined::new(root)?,
            tracker: Mutex::default(),
        })
    }

    pub fn root(&self) -> &Path {
        self.paths.root()
    }

    /// The path `input` names, checked to be inside the workspace. It need not exist.
    pub fn resolve(&self, input: &str) -> Result<PathBuf, String> {
        self.paths.resolve(input)
    }

    /// Like [`Self::resolve`], for a path the agent will write or create.
    pub fn resolve_for_write(&self, input: &str) -> Result<PathBuf, String> {
        self.paths.resolve_for_write(input)
    }

    /// `path` (inside the workspace) as the model sees it: relative, with `/`.
    pub fn display(&self, path: &Path) -> String {
        self.paths.display(path)
    }

    /// Remembers that the agent has seen `path` as `bytes`.
    pub(crate) fn remember(&self, path: &Path, bytes: &[u8]) {
        if let Ok(mut tracker) = self.tracker.lock() {
            tracker.remember(path, fingerprint(bytes));
        }
    }

    /// Whether `bytes` (the file now) are what the agent last saw at `path`: an
    /// existing file is changed only after it was read, and only if nobody changed
    /// it since.
    pub(crate) fn check_unchanged(&self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let seen = self.tracker.lock().ok().and_then(|t| t.get(path));
        match seen {
            None => Err(format!("Read {} before changing it.", self.display(path))),
            Some(f) if f != fingerprint(bytes) => Err(format!(
                "{} changed since it was read. Read it again before changing it.",
                self.display(path)
            )),
            Some(_) => Ok(()),
        }
    }
}

fn fingerprint(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

/// What the agent last saw of each file, the oldest forgotten first past the limit.
#[derive(Debug, Default)]
struct Tracker {
    seen: HashMap<PathBuf, (u64, u64)>,
    clock: u64,
}

impl Tracker {
    fn remember(&mut self, path: &Path, fingerprint: u64) {
        self.clock += 1;
        if self.seen.len() >= MAX_TRACKED
            && !self.seen.contains_key(path)
            && let Some(oldest) = self
                .seen
                .iter()
                .min_by_key(|(_, (_, at))| *at)
                .map(|(p, _)| p.clone())
        {
            self.seen.remove(&oldest);
        }
        self.seen
            .insert(path.to_path_buf(), (fingerprint, self.clock));
    }

    fn get(&self, path: &Path) -> Option<u64> {
        self.seen.get(path).map(|(f, _)| *f)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fresh folder for one test, removed when dropped.
    pub(crate) struct TempDir(pub PathBuf);

    impl TempDir {
        pub(crate) fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("agent-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_file_is_changed_only_as_it_was_read() {
        let dir = TempDir::new("tracker");
        let ws = Workspace::new(&dir.0).unwrap();
        let path = ws.resolve("a.txt").unwrap();
        assert!(
            ws.check_unchanged(&path, b"one")
                .unwrap_err()
                .starts_with("Read a.txt")
        );
        ws.remember(&path, b"one");
        assert!(ws.check_unchanged(&path, b"one").is_ok());
        assert!(
            ws.check_unchanged(&path, b"two")
                .unwrap_err()
                .contains("changed since")
        );
    }
}
