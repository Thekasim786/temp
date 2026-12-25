//! A folder and the rules for every path an outside party (an AI agent) names in it.
//!
//! Paths come from a model or another program, so they are untrusted. A path is
//! relative to the root (or absolute inside it) and made of plain names: no `..`, no
//! other drive or root, and no name that Windows would read as something else (a
//! trailing dot or space, a `:` stream, a device name), so two spellings can never
//! reach one file. After that, the target is resolved on disk (links included) and
//! must still be inside the root. Writes are also refused in folders that would let
//! an agent run code or change its own permissions: `.git` (hooks) and `.knurl`
//! (agent policy).
//!
//! Resolving touches the disk: call it off the UI thread.

use std::path::{Component, Path, PathBuf};

/// Folders an agent may read but never write in, at any depth.
const PROTECTED: &[&str] = &[".git", ".hg", ".svn", ".knurl"];

/// A folder that paths are confined to.
#[derive(Clone, Debug)]
pub struct Confined {
    /// The root as given (shown in messages).
    root: PathBuf,
    /// The root resolved on disk.
    canonical: PathBuf,
}

impl Confined {
    pub fn new(root: &Path) -> Result<Self, String> {
        let canonical = std::fs::canonicalize(root)
            .map_err(|e| format!("The folder {} cannot be opened: {e}", root.display()))?;
        if !canonical.is_dir() {
            return Err(format!("{} is not a folder.", root.display()));
        }
        Ok(Self {
            root: root.to_path_buf(),
            canonical,
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The path `input` names, checked to be inside the folder. It need not exist.
    pub fn resolve(&self, input: &str) -> Result<PathBuf, String> {
        let path = self.lexical(input)?;
        let inside = if path.symlink_metadata().is_ok() {
            std::fs::canonicalize(&path).is_ok_and(|p| p.starts_with(&self.canonical))
        } else {
            // Not there yet: its nearest existing folder must be inside.
            crate::check_inside(
                &self.canonical,
                &self.canonical.join(self.relative_part(&path)),
            )
            .is_ok()
        };
        if inside {
            Ok(path)
        } else {
            Err(format!("{input} is outside the folder."))
        }
    }

    /// Like [`Self::resolve`], for a path the agent will write or create.
    pub fn resolve_for_write(&self, input: &str) -> Result<PathBuf, String> {
        let path = self.resolve(input)?;
        let relative = self.relative_part(&path);
        // As spelled, and where it really leads: a link inside the folder that points
        // into `.git` is as protected as `.git` itself.
        let leads_to = self.real_relative(&path);
        if is_protected(relative) || leads_to.as_deref().is_none_or(is_protected) {
            return Err(format!(
                "{input} is in a folder agents may not change (.git, .knurl, ...)."
            ));
        }
        if relative.as_os_str().is_empty() {
            return Err("The folder itself cannot be written.".into());
        }
        Ok(path)
    }

    /// `path` (inside the folder) as the model sees it: relative, with `/`.
    pub fn display(&self, path: &Path) -> String {
        let relative = self.relative_part(path);
        let parts: Vec<_> = relative
            .components()
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        if parts.is_empty() {
            ".".into()
        } else {
            parts.join("/")
        }
    }

    /// Where `path` (inside the folder) really leads, as [`Self::display`] shows it: links
    /// and Windows short names (`GIT~1`) resolved. `None` if that is outside. Disk I/O.
    pub fn display_real(&self, path: &Path) -> Option<String> {
        let real = self.real_relative(path)?;
        let parts: Vec<_> = (real.components())
            .map(|c| c.as_os_str().to_string_lossy())
            .collect();
        Some(if parts.is_empty() {
            ".".into()
        } else {
            parts.join("/")
        })
    }

    /// Where `path` really leads, relative to the resolved root: links followed for the
    /// part that exists, the rest appended as named. `None` if that is not inside.
    fn real_relative(&self, path: &Path) -> Option<PathBuf> {
        let mut existing = path;
        let mut rest = Vec::new();
        while existing.symlink_metadata().is_err() {
            rest.push(existing.file_name()?);
            existing = existing.parent()?;
        }
        let mut real = std::fs::canonicalize(existing).ok()?;
        real.extend(rest.iter().rev());
        real.strip_prefix(&self.canonical)
            .ok()
            .map(Path::to_path_buf)
    }

    fn relative_part<'a>(&self, path: &'a Path) -> &'a Path {
        path.strip_prefix(&self.root)
            .or_else(|_| path.strip_prefix(&self.canonical))
            .unwrap_or(path)
    }

    /// The root joined with `input`'s plain names; refused if `input` is anything
    /// else.
    fn lexical(&self, input: &str) -> Result<PathBuf, String> {
        let input = input.trim();
        if input.is_empty() || input.contains('\0') {
            return Err("A path must be given.".into());
        }
        let given = Path::new(input);
        let relative = if given.is_absolute() {
            given
                .strip_prefix(&self.root)
                .or_else(|_| given.strip_prefix(&self.canonical))
                .map_err(|_| format!("{input} is outside the folder."))?
        } else {
            given
        };
        let mut path = self.root.clone();
        for component in relative.components() {
            match component {
                Component::CurDir => {}
                Component::Normal(name) => {
                    let name = name
                        .to_str()
                        .ok_or_else(|| format!("{input} is not valid Unicode."))?;
                    crate::validate_name(name).map_err(|e| format!("{input}: {e}"))?;
                    path.push(name);
                }
                Component::ParentDir => {
                    return Err(format!("{input}: paths may not use “..”."));
                }
                Component::RootDir | Component::Prefix(_) => {
                    return Err(format!("{input} is outside the folder."));
                }
            }
        }
        Ok(path)
    }
}

/// Whether a relative path goes through a folder agents may not write in.
fn is_protected(relative: &Path) -> bool {
    relative.components().any(|c| {
        let Component::Normal(name) = c else {
            return false;
        };
        let name = name.to_string_lossy();
        PROTECTED.iter().any(|p| name.eq_ignore_ascii_case(p))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh folder for one test, removed when dropped.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("confined-{name}-{}", std::process::id()));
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
    fn paths_stay_inside_the_folder() {
        let dir = TempDir::new("paths");
        std::fs::create_dir_all(dir.0.join("src")).unwrap();
        std::fs::write(dir.0.join("src/main.rs"), "fn main() {}").unwrap();
        let ws = Confined::new(&dir.0).unwrap();

        assert_eq!(
            ws.resolve("src/main.rs").unwrap(),
            dir.0.join("src").join("main.rs")
        );
        assert_eq!(
            ws.resolve("./src/new.rs").unwrap(),
            dir.0.join("src").join("new.rs")
        );
        assert_eq!(
            ws.resolve("deep/new/file.rs").unwrap(),
            dir.0.join("deep/new/file.rs")
        );
        let absolute = dir.0.join("src").join("main.rs");
        assert!(ws.resolve(absolute.to_str().unwrap()).is_ok());
        assert_eq!(ws.display(&absolute), "src/main.rs");
        assert_eq!(ws.display(&ws.resolve(".").unwrap()), ".");

        for bad in [
            "../outside.txt",
            "src/../../outside.txt",
            "",
            "src/main.rs.",
            "src/main.rs:stream",
            "src/CON.txt",
            "a\0b",
        ] {
            assert!(ws.resolve(bad).is_err(), "{bad:?}");
        }
        let other = std::env::temp_dir().join("elsewhere.txt");
        assert!(ws.resolve(other.to_str().unwrap()).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_out_of_the_folder_are_refused() {
        let dir = TempDir::new("links");
        let outside = TempDir::new("links-outside");
        std::fs::write(outside.0.join("secret"), "x").unwrap();
        std::os::unix::fs::symlink(&outside.0, dir.0.join("out")).unwrap();
        let ws = Confined::new(&dir.0).unwrap();
        assert!(ws.resolve("out/secret").is_err());
        assert!(ws.resolve("out/new.txt").is_err());
    }

    #[test]
    fn agents_cannot_write_where_code_or_policy_lives() {
        let dir = TempDir::new("protected");
        let ws = Confined::new(&dir.0).unwrap();
        assert!(ws.resolve(".git/hooks/pre-commit").is_ok());
        assert!(ws.resolve_for_write(".git/hooks/pre-commit").is_err());
        assert!(ws.resolve_for_write("sub/.GIT/config").is_err());
        assert!(ws.resolve_for_write(".knurl/agent-policy.toml").is_err());
        assert!(ws.resolve_for_write(".").is_err());
        assert!(ws.resolve_for_write(".github/workflows/ci.yml").is_ok());
    }

    /// A link inside the folder that leads into `.git` must not open a way to write there.
    #[test]
    fn links_into_protected_folders_are_refused_for_writing() {
        let dir = TempDir::new("protected-links");
        std::fs::create_dir_all(dir.0.join(".git/hooks")).unwrap();
        if !link_folder(&dir.0.join(".git/hooks"), &dir.0.join("hooks")) {
            return; // This system lets no one make links (Windows without the right).
        }
        let ws = Confined::new(&dir.0).unwrap();
        assert!(ws.resolve("hooks/pre-commit").is_ok());
        assert!(ws.resolve_for_write("hooks/pre-commit").is_err());
        assert!(ws.resolve_for_write("hooks/new/deeper.sh").is_err());
        assert!(ws.resolve_for_write("hooks").is_err());
        assert!(ws.resolve_for_write("plain.txt").is_ok());
    }

    /// `GIT~1` is `.git` on Windows when short names are on (review finding).
    #[cfg(windows)]
    #[test]
    fn short_names_of_protected_folders_are_refused_for_writing() {
        let dir = TempDir::new("short-names");
        std::fs::create_dir_all(dir.0.join(".git/hooks")).unwrap();
        let ws = Confined::new(&dir.0).unwrap();
        if !dir.0.join("GIT~1").exists() {
            return; // Short names are off on this disk.
        }
        assert!(ws.resolve_for_write("GIT~1/hooks/pre-commit").is_err());
        assert!(ws.resolve_for_write("GIT~1/config").is_err());
        let real = ws.resolve("GIT~1/hooks").unwrap();
        assert_eq!(ws.display_real(&real).as_deref(), Some(".git/hooks"));
    }

    #[cfg(unix)]
    fn link_folder(target: &Path, link: &Path) -> bool {
        std::os::unix::fs::symlink(target, link).is_ok()
    }

    /// A junction needs no special right on Windows, so the test always runs there.
    #[cfg(windows)]
    fn link_folder(target: &Path, link: &Path) -> bool {
        std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .is_ok_and(|out| out.status.success())
    }
}
