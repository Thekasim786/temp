//! Git, without any UI (ADR-015: the git command line for status and every change,
//! so hooks, signing, credential helpers and the user's config behave exactly as in a
//! terminal).
//!
//! - [`repo`]: finding the repository a folder is in, by reading the filesystem only.
//! - [`command`]: running git safely: an argument list, literal paths passed on
//!   stdin, bounded output, a time limit, cancellation, and no inherited repository
//!   overrides.
//! - [`status`], [`refs`], [`blobs`], [`history`], [`graph`]: parsing git's
//!   machine-readable output (and laying out the commit graph).
//! - [`clone`]: getting a repository from an address the user typed.
//! - [`copies`]: worktrees for agents to work in.
//! - [`ops`]: the operations Source Control offers.
//!
//! Git runs code from a repository's config and hooks, so callers only use this for
//! folders the user trusts.

pub mod blobs;
pub mod clone;
pub mod command;
pub mod copies;
pub mod graph;
pub mod history;
pub mod log;
pub mod ops;
pub mod pick;
pub mod refs;
pub mod repo;
pub mod status;

pub use command::{Cancel, Git, GitError};
pub use repo::Repo;
pub use status::{Conflict, Entry, Head, Kind, Status};

/// A path inside the repository as git writes it: relative to the top folder, "/"
/// separated, in the bytes git uses (UTF-8 on Windows).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoPath(pub Vec<u8>);

impl RepoPath {
    /// The path under `root`, or `None` if it cannot be a path on this system or
    /// would leave `root` (never from git, but checked anyway).
    pub fn to_path(&self, root: &std::path::Path) -> Option<std::path::PathBuf> {
        let mut path = root.to_path_buf();
        for part in self.0.split(|&b| b == b'/') {
            if part.is_empty() || part == b"." || part == b".." {
                return None;
            }
            path.push(os_str(part)?);
        }
        Some(path)
    }

    /// The path in `root`'s repository for `path`, if it is inside `root`.
    pub fn from_path(root: &std::path::Path, path: &std::path::Path) -> Option<Self> {
        let rest = path.strip_prefix(root).ok()?;
        let mut bytes = Vec::new();
        for part in rest.components() {
            let std::path::Component::Normal(name) = part else {
                return None;
            };
            if !bytes.is_empty() {
                bytes.push(b'/');
            }
            bytes.extend_from_slice(os_bytes(name)?);
        }
        (!bytes.is_empty()).then_some(Self(bytes))
    }

    /// The path as a command-line argument (relative to the repository's top folder),
    /// or `None` if it cannot be one on this system.
    pub fn to_arg(&self) -> Option<std::ffi::OsString> {
        os_str(&self.0).map(std::ffi::OsStr::to_os_string)
    }

    /// For showing: invalid UTF-8 is replaced.
    pub fn display(&self) -> String {
        String::from_utf8_lossy(&self.0).into_owned()
    }

    /// The last part of the path.
    pub fn file_name(&self) -> String {
        let name = self.0.rsplit(|&b| b == b'/').next().unwrap_or(&self.0);
        String::from_utf8_lossy(name).into_owned()
    }

    /// Everything before the last part ("" at the top).
    pub fn parent(&self) -> String {
        match self.0.iter().rposition(|&b| b == b'/') {
            Some(i) => String::from_utf8_lossy(&self.0[..i]).into_owned(),
            None => String::new(),
        }
    }
}

#[cfg(unix)]
fn os_str(bytes: &[u8]) -> Option<&std::ffi::OsStr> {
    use std::os::unix::ffi::OsStrExt;
    Some(std::ffi::OsStr::from_bytes(bytes))
}

#[cfg(not(unix))]
fn os_str(bytes: &[u8]) -> Option<&std::ffi::OsStr> {
    std::str::from_utf8(bytes).ok().map(std::ffi::OsStr::new)
}

#[cfg(unix)]
fn os_bytes(s: &std::ffi::OsStr) -> Option<&[u8]> {
    use std::os::unix::ffi::OsStrExt;
    Some(s.as_bytes())
}

#[cfg(not(unix))]
fn os_bytes(s: &std::ffi::OsStr) -> Option<&[u8]> {
    s.to_str().map(str::as_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn repo_paths_stay_inside_the_repository() {
        let root = Path::new(if cfg!(windows) { "C:\\r" } else { "/r" });
        let p = RepoPath(b"src/main.rs".to_vec());
        assert_eq!(p.to_path(root).unwrap(), root.join("src").join("main.rs"));
        assert_eq!(
            RepoPath::from_path(root, &root.join("src").join("main.rs")),
            Some(p.clone())
        );
        assert_eq!(p.file_name(), "main.rs");
        assert_eq!(p.parent(), "src");
        for bad in [&b"../x"[..], b"a/../../x", b"/abs", b"a//b", b"."] {
            assert_eq!(RepoPath(bad.to_vec()).to_path(root), None, "{bad:?}");
        }
        assert_eq!(RepoPath::from_path(root, Path::new("/elsewhere/x")), None);
        assert_eq!(RepoPath::from_path(root, root), None);
    }
}
