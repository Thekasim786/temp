//! File operations for the explorer, without any UI.
//!
//! Everything here treats names as untrusted input: a name is one path component,
//! checked before use, so a typed name can never reach outside the folder it is made
//! in. Creating and renaming never overwrite an existing file. Deleting moves to the
//! system trash; permanent deletion is a separate, explicit call.

mod confined;
mod transfer;
mod trash;
mod watch;

use std::fs::OpenOptions;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail};

pub use confined::Confined;
pub use transfer::{Copied, copy_into, copy_name, move_into};
pub use trash::move_to_trash;
pub use watch::{Change, Watcher};

/// Longest file name accepted (bytes). Most file systems allow 255.
const MAX_NAME_LEN: usize = 255;

/// Names Windows reserves for devices, in any case and with any extension.
const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// Checks that `name` can be used as one file or folder name on every platform we
/// support. Errors are worded for the user.
pub fn validate_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() {
        return Err("A file or folder name must be provided.".into());
    }
    if name == "." || name == ".." {
        return Err(format!("“{name}” is not a valid name."));
    }
    if name.contains(['/', '\\']) {
        return Err("A name cannot contain / or \\.".into());
    }
    if let Some(c) = name
        .chars()
        .find(|c| matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
    {
        return Err(format!("A name cannot contain {c}."));
    }
    if name.chars().any(char::is_control) {
        return Err("A name cannot contain control characters.".into());
    }
    if name.ends_with([' ', '.']) {
        return Err("A name cannot end with a space or a period.".into());
    }
    if name.starts_with(' ') {
        return Err("A name cannot start with a space.".into());
    }
    let stem = name.split('.').next().unwrap_or(name);
    if RESERVED.iter().any(|r| stem.eq_ignore_ascii_case(r)) {
        return Err(format!("“{stem}” is a reserved name on Windows."));
    }
    if name.len() > MAX_NAME_LEN {
        return Err("The name is too long.".into());
    }
    Ok(())
}

/// Whether `path` names a file on another computer (`\\host\share\...` on Windows), which
/// the open folder `root` is not on. Such a path must not even be looked at: on Windows,
/// looking makes the system connect to that computer and offer the user's sign-in (a
/// hash of their password), and the wait can freeze the caller. Checks the spelling only,
/// without touching the disk.
pub fn is_other_computer(path: &Path, root: Option<&Path>) -> bool {
    if !is_network_path(path) {
        return false;
    }
    // The user opened a folder on a share: its own files are fine.
    !root.is_some_and(|root| is_network_path(root) && starts_with_any_case(path, root))
}

/// A network path: `\\host\...`, `//host/...` or `\\?\UNC\host\...`. Not a drive seen
/// through `\\?\` or `\\.\`. Only Windows has these.
fn is_network_path(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    let Some(text) = path.to_str() else {
        return true; // Not a name we made: treated as the risky kind.
    };
    let text = text.replace('/', "\\");
    if let Some(rest) = text
        .strip_prefix("\\\\?\\")
        .or_else(|| text.strip_prefix("\\\\.\\"))
    {
        return rest
            .get(..4)
            .is_some_and(|start| start.eq_ignore_ascii_case("UNC\\"))
            || !(rest.len() >= 2
                && rest.as_bytes()[0].is_ascii_alphabetic()
                && rest.as_bytes()[1] == b':');
    }
    text.starts_with("\\\\")
}

/// `path` starts with `folder`, letters in any case (Windows names are), `\\?\UNC\host`
/// and `\\host` being one spelling.
fn starts_with_any_case(path: &Path, folder: &Path) -> bool {
    let plain = |p: &Path| {
        let text = p.to_string_lossy().replace('/', "\\").to_lowercase();
        match text.strip_prefix(r"\\?\unc\") {
            Some(rest) => format!(r"\\{rest}"),
            None => text,
        }
    };
    let (path, folder) = (plain(path), plain(folder));
    let folder = folder.trim_end_matches('\\');
    path.strip_prefix(folder)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// Whether `path` is `root` or inside it, after resolving both (so `..` and links
/// cannot escape).
pub fn is_inside(root: &Path, path: &Path) -> bool {
    match (std::fs::canonicalize(root), std::fs::canonicalize(path)) {
        (Ok(root), Ok(path)) => path.starts_with(root),
        _ => false,
    }
}

/// The folder `name` will be made in, checked to be inside `root`.
fn checked_dir(root: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    validate_name(name).map_err(anyhow::Error::msg)?;
    if !is_inside(root, dir) {
        bail!("{} is outside the open folder", dir.display());
    }
    Ok(dir.join(name))
}

/// Creates an empty file `name` in `dir` (inside `root`). Fails if it exists.
pub fn create_file(root: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    let path = checked_dir(root, dir, name)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
        .with_context(|| already_exists_or(&path, "Could not create"))?;
    Ok(path)
}

/// Creates folder `name` in `dir` (inside `root`). Fails if it exists.
pub fn create_dir(root: &Path, dir: &Path, name: &str) -> Result<PathBuf> {
    let path = checked_dir(root, dir, name)?;
    std::fs::create_dir(&path).with_context(|| already_exists_or(&path, "Could not create"))?;
    Ok(path)
}

fn already_exists_or(path: &Path, verb: &str) -> String {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    if path.symlink_metadata().is_ok() {
        format!("“{name}” already exists here")
    } else {
        format!("{verb} “{name}”")
    }
}

/// Renames `path` (inside `root`) to `new_name` in the same folder. Never replaces
/// another file; changing only the case of a name works on case-insensitive systems.
pub fn rename(root: &Path, path: &Path, new_name: &str) -> Result<PathBuf> {
    let dir = path.parent().context("cannot rename the root of a drive")?;
    let target = checked_dir(root, dir, new_name)?;
    if !is_inside(root, path)
        || std::fs::canonicalize(path).ok() == std::fs::canonicalize(root).ok()
    {
        bail!("{} cannot be renamed here", path.display());
    }
    if target == path {
        return Ok(target);
    }
    let renamed = if same_file(path, &target) {
        // Only the case changes, on a system where names ignore case: the same file.
        std::fs::rename(path, &target)
    } else {
        let from = transfer::resolve(path)?;
        let to = from.with_file_name(new_name);
        transfer::rename_no_replace(&from, &to)
    };
    match renamed {
        Ok(()) => Ok(target),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!("“{new_name}” already exists here")
        }
        Err(err) => Err(err).with_context(|| format!("Could not rename to “{new_name}”")),
    }
}

/// Checks that `path`, which may not exist yet, would be inside `root`: a plain
/// absolute path (no `.` or `..`), whose nearest existing folder is inside `root` once
/// links are resolved, and whose parts still to be made are valid names. Used for paths
/// that come from a program (a language server), not typed one name at a time.
fn check_new_path(root: &Path, path: &Path) -> Result<()> {
    // `\\?\` paths keep `.` and `..` as ordinary parts, so the text is checked too.
    let plain = path.is_absolute()
        && path.components().all(|c| match c {
            Component::CurDir | Component::ParentDir => false,
            Component::Normal(name) => name != "." && name != "..",
            _ => true,
        });
    if !plain {
        bail!("{} is not a plain path", path.display());
    }
    let root = std::fs::canonicalize(root).context("The open folder no longer exists")?;
    let mut missing = Vec::new();
    let mut dir = path;
    while dir.symlink_metadata().is_err() {
        missing.push(dir.file_name().context("no name")?);
        dir = dir.parent().context("no folder")?;
    }
    let resolved = std::fs::canonicalize(dir)?;
    if !resolved.starts_with(&root) || !resolved.is_dir() {
        bail!("{} is outside the open folder", path.display());
    }
    for name in missing {
        validate_name(&name.to_string_lossy()).map_err(anyhow::Error::msg)?;
    }
    Ok(())
}

/// Checks that `path` is inside `root` and is not `root` itself: resolved if it
/// exists, otherwise as [`check_new_path`] does for a path still to be made.
pub fn check_inside(root: &Path, path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok() {
        if !is_inside(root, path) || same_file(root, path) {
            bail!("{} is outside the open folder", path.display());
        }
        return Ok(());
    }
    check_new_path(root, path)
}

/// Makes the folders `path` (inside `root`) needs, checked again once they exist.
fn make_parent(root: &Path, path: &Path) -> Result<()> {
    let parent = path.parent().context("no folder")?;
    std::fs::create_dir_all(parent)
        .with_context(|| format!("Could not create {}", parent.display()))?;
    if !is_inside(root, parent) {
        bail!("{} is outside the open folder", path.display());
    }
    Ok(())
}

/// Creates the empty file `path` (inside `root`), and any folders it needs. Fails if
/// it exists.
pub fn create_file_at(root: &Path, path: &Path) -> Result<()> {
    if path.symlink_metadata().is_ok() {
        bail!("{} already exists", path.display());
    }
    check_new_path(root, path)?;
    make_parent(root, path)?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| already_exists_or(path, "Could not create"))?;
    Ok(())
}

/// Renames or moves `from` (inside `root`, not `root` itself) to `to` (inside `root`),
/// making the folders `to` needs. Never replaces anything; changing only the case of a
/// name works on case-insensitive systems.
pub fn move_to(root: &Path, from: &Path, to: &Path) -> Result<()> {
    if !is_inside(root, from) || same_file(root, from) {
        bail!("{} cannot be moved here", from.display());
    }
    if same_file(from, to) {
        // Only the case changes, on a system where names ignore case: the same file.
        return std::fs::rename(from, to)
            .with_context(|| format!("Could not rename {}", from.display()));
    }
    if to.symlink_metadata().is_ok() {
        bail!("{} already exists", to.display());
    }
    check_new_path(root, to)?;
    let source = transfer::resolve(from)?;
    if to.starts_with(from) || to.starts_with(&source) {
        bail!("{} cannot be moved into itself", from.display());
    }
    make_parent(root, to)?;
    let target = transfer::resolve(to)?;
    if target.starts_with(&source) {
        bail!("{} cannot be moved into itself", from.display());
    }
    match transfer::rename_no_replace(&source, &target) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!("{} already exists", to.display())
        }
        Err(err) => Err(err).with_context(|| format!("Could not move {}", from.display())),
    }
}

/// Whether two paths name the same file (true for `a.txt` and `A.txt` on a
/// case-insensitive file system).
pub(crate) fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Deletes `path` (inside `root`) for good: a file, or a folder with everything in
/// it. Links are removed, never followed.
pub fn delete_permanently(root: &Path, path: &Path) -> Result<()> {
    if !is_inside(root, path) || same_file(root, path) {
        bail!("{} cannot be deleted here", path.display());
    }
    let meta = path.symlink_metadata()?;
    if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
    .with_context(|| format!("Could not delete {}", path.display()))
}

/// Moves `path` (inside `root`) to the system trash.
pub fn trash(root: &Path, path: &Path) -> Result<()> {
    if !is_inside(root, path) || same_file(root, path) {
        bail!("{} cannot be deleted here", path.display());
    }
    move_to_trash(path)
}

/// Shows `path` in the system file manager. Arguments are passed as an array (no shell).
pub fn reveal(path: &Path) -> std::io::Result<()> {
    use std::process::Command;
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // Explorer wants `/select,"<path>"` as one raw argument. Windows paths cannot
        // contain `"`, so quoting cannot be broken out of.
        let path = path.display().to_string();
        if path.contains('"') {
            return Err(std::io::Error::other("invalid path"));
        }
        // Explorer's exit code is 1 even on success, so only spawning is checked.
        Command::new("explorer")
            .raw_arg(format!("/select,\"{path}\""))
            .spawn()?
            .wait()
            .map(|_| ())
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open")
            .arg("-R")
            .arg(path)
            .status()
            .and_then(exit_ok)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        Command::new("xdg-open")
            .arg(path.parent().unwrap_or(path))
            .status()
            .and_then(exit_ok)
    }
}

#[cfg(unix)]
fn exit_ok(status: std::process::ExitStatus) -> std::io::Result<()> {
    if status.success() {
        Ok(())
    } else {
        Err(std::io::Error::other(format!("exited with {status}")))
    }
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    #[test]
    fn paths_on_other_computers_are_known_by_their_spelling() {
        use super::is_other_computer as other;
        let root = Path::new(r"C:\work\project");
        for path in [
            r"\\host\share\a.txt",
            r"//host/share/a.txt",
            r"\\?\UNC\host\share\a",
            r"\\?\GLOBALROOT\x",
        ] {
            assert!(other(Path::new(path), Some(root)), "{path}");
            assert!(other(Path::new(path), None), "{path}");
        }
        for path in [r"C:\work\project\a.txt", r"\\?\C:\work\a.txt", r"D:\x"] {
            assert!(!other(Path::new(path), Some(root)), "{path}");
        }
        // A folder opened on a share: its own files only.
        let share = Path::new(r"\\host\share\project");
        assert!(!other(
            Path::new(r"\\HOST\Share\project\src\a.rs"),
            Some(share)
        ));
        assert!(other(Path::new(r"\\host\share\other\a.rs"), Some(share)));
        assert!(other(Path::new(r"\\evil\share\project\a.rs"), Some(share)));
        assert!(other(Path::new(r"\\host\share\project2\a.rs"), Some(share)));
        let verbatim = Path::new(r"\\?\UNC\host\share\project");
        assert!(!other(
            Path::new(r"\\host\share\project\a.rs"),
            Some(verbatim)
        ));
    }

    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fileops-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn files_are_created_and_moved_by_path_inside_the_root_only() {
        let root = temp_root("by-path");
        let made = root.join("a").join("b").join("new.rs");
        create_file_at(&root, &made).unwrap();
        assert!(made.is_file());
        assert!(create_file_at(&root, &made).is_err(), "never replaces");
        let outside = root.parent().unwrap().join("fileops-outside.rs");
        assert!(create_file_at(&root, &outside).is_err());
        // Joining onto a `\\?\` path resolves `..` at once, so build a plain one.
        let plain = root
            .to_string_lossy()
            .trim_start_matches(r"\\?\")
            .to_string();
        assert!(create_file_at(&root, &PathBuf::from(plain + "/a/../x.rs")).is_err());
        assert!(create_file_at(&root, &root.join("bad*name.rs")).is_err());

        let moved = root.join("c").join("moved.rs");
        move_to(&root, &made, &moved).unwrap();
        assert!(moved.is_file() && !made.exists());
        std::fs::write(&made, "taken").unwrap();
        assert!(move_to(&root, &moved, &made).is_err(), "never replaces");
        assert!(move_to(&root, &moved, &outside).is_err());
        assert!(move_to(&root, &root.join("a"), &root.join("a").join("b").join("in")).is_err());
        assert!(move_to(&root, &root, &root.join("x")).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn names_are_checked() {
        for ok in ["main.rs", ".gitignore", "a b", "naïve.txt", "console.log"] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "  ",
            ".",
            "..",
            "a/b",
            "a\\b",
            "../x",
            "x:y",
            "a*",
            "q?",
            "trail.",
            "trail ",
            " lead",
            "CON",
            "nul.txt",
            "com1",
            "con.d",
            "tab\there",
        ] {
            assert!(validate_name(bad).is_err(), "{bad:?}");
        }
        assert!(validate_name(&"x".repeat(300)).is_err());
    }

    #[test]
    fn create_never_overwrites() {
        let root = temp_root("create");
        let file = create_file(&root, &root, "a.txt").unwrap();
        std::fs::write(&file, "keep").unwrap();
        let err = create_file(&root, &root, "a.txt").unwrap_err();
        assert!(err.to_string().contains("already exists"), "{err}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "keep");
        let dir = create_dir(&root, &root, "sub").unwrap();
        assert!(dir.is_dir());
        assert!(create_dir(&root, &root, "sub").is_err());
        // A name cannot climb out, and a folder outside the root is refused.
        assert!(create_file(&root, &root, "../escape.txt").is_err());
        // "Outside" is a folder of this test's own, never a shared one.
        let outside = temp_root("create-outside");
        assert!(create_file(&root, &outside, "x.txt").is_err());
        assert!(!outside.join("x.txt").exists());
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn rename_refuses_to_replace() {
        let root = temp_root("rename");
        std::fs::write(root.join("a.txt"), "a").unwrap();
        std::fs::write(root.join("b.txt"), "b").unwrap();
        let err = rename(&root, &root.join("a.txt"), "b.txt").unwrap_err();
        assert!(err.to_string().contains("already exists"), "{err}");
        assert_eq!(std::fs::read_to_string(root.join("b.txt")).unwrap(), "b");
        let moved = rename(&root, &root.join("a.txt"), "c.txt").unwrap();
        assert_eq!(std::fs::read_to_string(moved).unwrap(), "a");
        // Only the case changes: allowed, even where names ignore case.
        let upper = rename(&root, &root.join("c.txt"), "C.txt").unwrap();
        assert!(upper.exists());
        assert!(rename(&root, &root, "x").is_err());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn permanent_delete_stays_inside_the_root() {
        let root = temp_root("delete");
        let dir = root.join("d");
        std::fs::create_dir_all(dir.join("inner")).unwrap();
        std::fs::write(dir.join("inner/f.txt"), "x").unwrap();
        assert!(delete_permanently(&root, &root).is_err());
        // A folder outside the root (this test's own) is refused and left intact.
        let outside = temp_root("delete-outside");
        std::fs::write(outside.join("keep.txt"), "x").unwrap();
        assert!(delete_permanently(&root, &outside).is_err());
        assert!(outside.join("keep.txt").exists());
        delete_permanently(&root, &dir).unwrap();
        assert!(!dir.exists());
        std::fs::remove_dir_all(&root).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }
}
