//! The list of files in the open folder, for Go to File.
//!
//! Built on a background thread with a parallel walk that respects `.gitignore` and
//! `.ignore`, skips `.git`, never follows symbolic links (so a link cannot pull files
//! from outside the folder in, or loop), and stops at [`MAX_FILES`].

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

use ignore::{WalkBuilder, WalkState};

/// More files than this and the index stops growing (and says so).
pub const MAX_FILES: usize = 200_000;

pub struct FileEntry {
    /// Relative to the root, with the platform's separators. For matching and display.
    pub display: Box<str>,
    /// Byte offset of the file name within `display`.
    pub name_start: u32,
    /// The exact relative path, kept only when the name is not valid UTF-8 (so `display`
    /// is lossy and could not be used to open the file).
    exact: Option<Box<Path>>,
}

impl FileEntry {
    fn new(relative: &Path) -> Self {
        let lossy = relative.to_string_lossy();
        let exact = matches!(lossy, std::borrow::Cow::Owned(_)).then(|| relative.into());
        let display: Box<str> = lossy.into();
        let name_start = display.rfind(std::path::is_separator).map_or(0, |i| i + 1) as u32;
        Self {
            display,
            name_start,
            exact,
        }
    }

    pub fn name(&self) -> &str {
        &self.display[self.name_start as usize..]
    }

    /// The folder part, without the trailing separator ("" at the root).
    pub fn dir(&self) -> &str {
        self.display[..self.name_start as usize].trim_end_matches(std::path::is_separator)
    }
}

pub struct FileIndex {
    pub root: PathBuf,
    /// Sorted by `display`.
    pub entries: Vec<FileEntry>,
    /// The walk stopped at [`MAX_FILES`].
    pub truncated: bool,
}

impl FileIndex {
    pub fn empty(root: PathBuf) -> Self {
        Self {
            root,
            entries: Vec::new(),
            truncated: false,
        }
    }

    /// Walks `root`. Blocking and possibly slow: run it on a background thread.
    pub fn build(root: PathBuf) -> Self {
        let count = AtomicUsize::new(0);
        let (tx, rx) = mpsc::channel::<FileEntry>();
        let walker = WalkBuilder::new(&root)
            .hidden(false)
            .follow_links(false)
            .git_ignore(true)
            .git_global(true)
            .git_exclude(true)
            .ignore(true)
            .parents(true)
            .require_git(false)
            .filter_entry(|e| e.file_name() != ".git")
            .build_parallel();
        let root_ref = &root;
        let count_ref = &count;
        walker.run(|| {
            let tx = tx.clone();
            Box::new(move |entry| {
                let Ok(entry) = entry else {
                    return WalkState::Continue;
                };
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    return WalkState::Continue;
                }
                if count_ref.fetch_add(1, Ordering::Relaxed) >= MAX_FILES {
                    return WalkState::Quit;
                }
                if let Ok(relative) = entry.path().strip_prefix(root_ref)
                    && tx.send(FileEntry::new(relative)).is_err()
                {
                    return WalkState::Quit;
                }
                WalkState::Continue
            })
        });
        drop(tx);
        let mut entries: Vec<FileEntry> = rx.into_iter().collect();
        entries.sort_unstable_by(|a, b| a.display.cmp(&b.display));
        let truncated = count.load(Ordering::Relaxed) > MAX_FILES;
        Self {
            root,
            entries,
            truncated,
        }
    }

    /// The absolute path of entry `index`.
    pub fn path(&self, index: usize) -> Option<PathBuf> {
        let entry = self.entries.get(index)?;
        Some(match &entry.exact {
            Some(exact) => self.root.join(exact),
            None => self.root.join(&*entry.display),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn walks_respecting_gitignore_and_skipping_git() {
        let dir = std::env::temp_dir().join(format!("knurl-index-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        std::fs::create_dir_all(dir.join("target")).unwrap();
        std::fs::write(dir.join(".gitignore"), "target/\n").unwrap();
        std::fs::write(dir.join("src/main.rs"), "").unwrap();
        std::fs::write(dir.join(".git/config"), "").unwrap();
        std::fs::write(dir.join("target/out.bin"), "").unwrap();

        let index = FileIndex::build(dir.clone());
        let names: Vec<&str> = index.entries.iter().map(|e| &*e.display).collect();
        let main = Path::new("src").join("main.rs");
        assert_eq!(names, vec![".gitignore", main.to_str().unwrap()]);
        let e = &index.entries[1];
        assert_eq!((e.name(), e.dir()), ("main.rs", "src"));
        assert_eq!(index.path(1).unwrap(), dir.join(&main));
        assert!(!index.truncated);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
