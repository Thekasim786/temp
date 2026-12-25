//! Finding the repository a folder belongs to by reading the filesystem only, so
//! nothing from the repository runs before the user trusts it.

use std::path::{Path, PathBuf};

/// The longest `.git` file read (a worktree or submodule pointer is one short line).
const MAX_GITFILE_BYTES: u64 = 4096;

/// Where a repository is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repo {
    /// The top folder of the working tree.
    pub root: PathBuf,
    /// Git's own folder: `root/.git`, or where a `.git` file points (worktrees,
    /// submodules).
    pub git_dir: PathBuf,
}

/// Whether a rebase is stopped in the repository whose git folder is `git_dir` (a
/// worktree's own folder holds its rebase). Reads the folder, runs no git.
pub fn rebase_in_progress(git_dir: &Path) -> bool {
    git_dir.join("rebase-merge").is_dir() || git_dir.join("rebase-apply").is_dir()
}

/// The branch a stopped rebase is rebasing ("main"), from git's own record of it;
/// `None` when no rebase is stopped or it started from a detached HEAD.
pub fn rebase_branch(git_dir: &Path) -> Option<String> {
    use std::io::Read;
    ["rebase-merge", "rebase-apply"].iter().find_map(|dir| {
        let file = std::fs::File::open(git_dir.join(dir).join("head-name")).ok()?;
        let mut text = String::new();
        // A ref name: short, bounded anyway.
        file.take(1024).read_to_string(&mut text).ok()?;
        let name = text.trim().strip_prefix("refs/heads/")?;
        (!name.is_empty()).then(|| name.to_string())
    })
}

/// The repository `start` is in: the nearest folder at or above it with a `.git`
/// folder, or a `.git` file pointing at one. Bare repositories are not looked for.
pub fn discover(start: &Path) -> Option<Repo> {
    let mut dir = Some(start);
    while let Some(current) = dir {
        let dot_git = current.join(".git");
        if let Ok(meta) = std::fs::symlink_metadata(&dot_git) {
            if meta.is_dir() {
                if is_git_dir(&dot_git) {
                    return Some(Repo {
                        root: current.to_path_buf(),
                        git_dir: dot_git,
                    });
                }
            } else if meta.is_file()
                && let Some(git_dir) = read_gitfile(&dot_git, current)
            {
                return Some(Repo {
                    root: current.to_path_buf(),
                    git_dir,
                });
            }
        }
        dir = current.parent();
    }
    None
}

/// Whether `dir` looks like git's folder (HEAD and objects present).
fn is_git_dir(dir: &Path) -> bool {
    dir.join("HEAD").is_file() && (dir.join("objects").is_dir() || dir.join("commondir").is_file())
}

/// Reads a `.git` file ("gitdir: <path>", relative to the folder it is in).
fn read_gitfile(file: &Path, folder: &Path) -> Option<PathBuf> {
    use std::io::Read;
    let mut text = String::new();
    std::fs::File::open(file)
        .ok()?
        .take(MAX_GITFILE_BYTES)
        .read_to_string(&mut text)
        .ok()?;
    let target = text.lines().next()?.strip_prefix("gitdir:")?.trim();
    if target.is_empty() {
        return None;
    }
    let path = folder.join(target);
    is_git_dir(&path).then_some(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repositories_are_found_from_inside_them() {
        let base = std::env::temp_dir().join(format!("git-discover-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let repo = base.join("repo");
        std::fs::create_dir_all(repo.join(".git").join("objects")).unwrap();
        std::fs::write(repo.join(".git").join("HEAD"), "ref: refs/heads/main\n").unwrap();
        std::fs::create_dir_all(repo.join("src").join("deep")).unwrap();
        let found = discover(&repo.join("src").join("deep")).unwrap();
        assert_eq!(found.root, repo);
        assert_eq!(found.git_dir, repo.join(".git"));

        // A worktree: a .git file pointing elsewhere.
        let tree = base.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join(".git"), "gitdir: ../repo/.git\n").unwrap();
        let found = discover(&tree).unwrap();
        assert_eq!(found.root, tree);
        assert_eq!(found.git_dir, tree.join("../repo/.git"));

        // A .git folder that is not a repository, and a .git file pointing nowhere.
        let fake = base.join("fake");
        std::fs::create_dir_all(fake.join(".git")).unwrap();
        let broken = fake.join("broken");
        std::fs::create_dir_all(&broken).unwrap();
        std::fs::write(broken.join(".git"), "gitdir: nowhere\n").unwrap();
        assert_eq!(
            discover(&broken)
                .map(|r| r.root)
                .filter(|r| r.starts_with(&base)),
            None
        );
        std::fs::remove_dir_all(&base).unwrap();
    }
}
