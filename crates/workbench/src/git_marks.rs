//! Git's view of the open folder for file lists: which files changed, and which folders
//! have changes in them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use git::status::{Entry, Kind};
use gpui::Rgba;
use ui::theme;

/// How a changed file is marked. Ordered: a folder shows the strongest mark inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    Untracked,
    Added,
    Renamed,
    Modified,
    Conflict,
}

impl Mark {
    /// `None` for deleted files, which are in no list.
    fn of(entry: &Entry) -> Option<Self> {
        if entry.conflict.is_some() {
            return Some(Mark::Conflict);
        }
        // The working tree's change is the newer one.
        Some(match entry.unstaged.or(entry.staged)? {
            Kind::Untracked => Mark::Untracked,
            Kind::Added | Kind::Copied => Mark::Added,
            Kind::Renamed => Mark::Renamed,
            Kind::Modified | Kind::TypeChanged => Mark::Modified,
            Kind::Deleted => return None,
        })
    }

    pub fn letter(self) -> &'static str {
        match self {
            Mark::Untracked => "U",
            Mark::Added => "A",
            Mark::Renamed => "R",
            Mark::Modified => "M",
            Mark::Conflict => "!",
        }
    }

    pub fn color(self) -> Rgba {
        match self {
            Mark::Untracked => theme::git_untracked(),
            Mark::Added => theme::git_added(),
            Mark::Renamed => theme::git_renamed(),
            Mark::Modified => theme::git_modified(),
            Mark::Conflict => theme::git_conflicting(),
        }
    }
}

/// The marks of one repository, by full path. Bounded by the entries of a status.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GitMarks {
    marks: HashMap<PathBuf, Mark>,
}

impl GitMarks {
    /// Marks the changed files and every folder above them, up to `root` (the
    /// repository's top folder, itself unmarked).
    pub fn new(root: &Path, entries: &[Entry]) -> Self {
        let mut marks: HashMap<PathBuf, Mark> = HashMap::with_capacity(entries.len());
        for entry in entries {
            let (Some(mark), Some(path)) = (Mark::of(entry), entry.path.to_path(root)) else {
                continue;
            };
            for dir in path.ancestors().skip(1).take_while(|d| *d != root) {
                match marks.get_mut(dir) {
                    // The folders above are marked at least this strongly already.
                    Some(known) if *known >= mark => break,
                    Some(known) => *known = mark,
                    None => {
                        marks.insert(dir.to_path_buf(), mark);
                    }
                }
            }
            marks.insert(path, mark);
        }
        Self { marks }
    }

    pub fn get(&self, path: &Path) -> Option<Mark> {
        self.marks.get(path).copied()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::RepoPath;
    use git::status::Conflict;

    fn entry(path: &str, staged: Option<Kind>, unstaged: Option<Kind>) -> Entry {
        Entry {
            path: RepoPath(path.as_bytes().to_vec()),
            orig: None,
            staged,
            unstaged,
            conflict: None,
            submodule: false,
        }
    }

    #[test]
    fn folders_show_the_strongest_change_inside() {
        let root = Path::new("/w");
        let mut clash = entry("deep/x/y.rs", None, None);
        clash.conflict = Some(Conflict::BothModified);
        let marks = GitMarks::new(
            root,
            &[
                entry("src/new.rs", None, Some(Kind::Untracked)),
                entry("src/main.rs", Some(Kind::Added), Some(Kind::Modified)),
                entry("src/other.rs", None, Some(Kind::Untracked)),
                entry("deep/x/new.rs", None, Some(Kind::Untracked)),
                clash,
                entry("top.rs", Some(Kind::Added), None),
            ],
        );
        let get = |p: &str| marks.get(&root.join(p));
        assert_eq!(get("src/new.rs"), Some(Mark::Untracked));
        assert_eq!(get("src/main.rs"), Some(Mark::Modified));
        assert_eq!(get("src"), Some(Mark::Modified));
        assert_eq!(get("deep"), Some(Mark::Conflict));
        assert_eq!(get("deep/x"), Some(Mark::Conflict));
        assert_eq!(get("top.rs"), Some(Mark::Added));
        assert_eq!(get("src/clean.rs"), None);
        assert_eq!(marks.get(root), None);
    }

    #[test]
    fn deleted_files_mark_nothing() {
        let marks = GitMarks::new(
            Path::new("/w"),
            &[entry("gone/a.rs", None, Some(Kind::Deleted))],
        );
        assert_eq!(marks, GitMarks::default());
    }
}
