//! Copying and moving files and folders into a folder of the open folder.
//!
//! Neither ever replaces anything. A copy whose name is taken gets a free one ("notes
//! copy.txt", "notes copy 2.txt"); a move onto a taken name fails, atomically where the
//! system allows it. Destinations are checked to be inside the open folder, a folder
//! cannot go into itself, and links are never followed, so a copy cannot pull in files
//! from elsewhere through a link.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use crate::{is_inside, same_file};

/// How many "copy N" names are tried before giving up.
const MAX_COPY_NAMES: usize = 1000;

/// The result of [`copy_into`].
#[derive(Debug)]
pub struct Copied {
    pub path: PathBuf,
    /// Links and other special files inside a copied folder, which were left out.
    pub skipped: usize,
}

/// The name of copy `n` (from 1) of a file or folder named `name`: "notes copy.txt",
/// "notes copy 2.txt". A name that already ends in "copy" or "copy N" is counted on
/// rather than growing ("notes copy copy.txt"). Folders keep dots in their names.
pub fn copy_name(name: &str, is_dir: bool, n: usize) -> String {
    let (stem, ext) = match name.rfind('.') {
        // A leading dot (".gitignore") starts the name, not an extension.
        Some(dot) if dot > 0 && !is_dir => name.split_at(dot),
        _ => (name, ""),
    };
    let base = strip_copy_suffix(stem);
    if n <= 1 {
        format!("{base} copy{ext}")
    } else {
        format!("{base} copy {n}{ext}")
    }
}

/// "notes copy" and "notes copy 3" become "notes"; other names are unchanged.
fn strip_copy_suffix(stem: &str) -> &str {
    if let Some(base) = stem.strip_suffix(" copy")
        && !base.is_empty()
    {
        return base;
    }
    if let Some((rest, number)) = stem.rsplit_once(' ')
        && !number.is_empty()
        && number.bytes().all(|b| b.is_ascii_digit())
        && let Some(base) = rest.strip_suffix(" copy")
        && !base.is_empty()
    {
        return base;
    }
    stem
}

/// `path` with the folder it is in resolved (links and `..` followed), but its own
/// name kept, so a link is named itself rather than what it points to.
pub(crate) fn resolve(path: &Path) -> Result<PathBuf> {
    let name = path
        .file_name()
        .with_context(|| format!("{} has no name", path.display()))?;
    let parent = path
        .parent()
        .with_context(|| format!("{} has no folder", path.display()))?;
    let parent =
        fs::canonicalize(parent).with_context(|| format!("{} not found", parent.display()))?;
    Ok(parent.join(name))
}

fn display_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    )
}

/// Checks that `dir` is a folder inside `root` and returns it resolved.
fn checked_destination(root: &Path, dir: &Path) -> Result<PathBuf> {
    if !is_inside(root, dir) {
        bail!("{} is outside the open folder", dir.display());
    }
    let resolved = fs::canonicalize(dir).with_context(|| format!("{} not found", dir.display()))?;
    if !resolved.is_dir() {
        bail!("{} is not a folder", dir.display());
    }
    Ok(resolved)
}

/// Copies `source` (a file, or a folder with everything in it) into folder `dest_dir`,
/// which must be inside `root`. The source may be anywhere, such as a file dropped from
/// another program. Nothing is replaced: if the name is taken, the copy gets a free
/// "copy" name. Links inside a copied folder are left out and counted. If the copy
/// fails part way, what it made is removed again.
pub fn copy_into(root: &Path, source: &Path, dest_dir: &Path) -> Result<Copied> {
    let dest = checked_destination(root, dest_dir)?;
    let shown = display_name(source);
    let meta = source
        .symlink_metadata()
        .with_context(|| format!("“{shown}” no longer exists"))?;
    if meta.file_type().is_symlink() {
        bail!("“{shown}” is a link; links are not copied");
    }
    let is_dir = meta.is_dir();
    if is_dir {
        let resolved = fs::canonicalize(source)?;
        if dest.starts_with(&resolved) {
            bail!("The folder “{shown}” cannot be copied into itself.");
        }
    }
    let name = source
        .file_name()
        .and_then(|n| n.to_str())
        .with_context(|| format!("“{shown}” has a name that is not valid Unicode"))?;

    let candidates = std::iter::once(name.to_string())
        .chain((1..MAX_COPY_NAMES).map(|n| copy_name(name, is_dir, n)));
    for candidate in candidates {
        let target = dest_dir.join(&candidate);
        // Creating the target first, failing if it exists, is what guarantees nothing
        // is overwritten, even if another program makes the same name meanwhile.
        let created = if is_dir {
            fs::create_dir(&target).map(|()| None)
        } else {
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map(Some)
        };
        let file = match created {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                return Err(err).with_context(|| format!("Could not copy “{shown}”"));
            }
        };
        let filled = match file {
            Some(file) => copy_file_contents(source, file).map(|()| 0),
            None => copy_tree(source, &target),
        };
        return match filled {
            Ok(skipped) => Ok(Copied {
                path: target,
                skipped,
            }),
            Err(err) => {
                // Only what this call created is removed: the target was new.
                let _ = if is_dir {
                    fs::remove_dir_all(&target)
                } else {
                    fs::remove_file(&target)
                };
                Err(err).with_context(|| format!("Could not copy “{shown}”"))
            }
        };
    }
    bail!("No free name was found for a copy of “{shown}”.")
}

/// Copies the bytes and permissions of file `source` into the new file `to`.
fn copy_file_contents(source: &Path, mut to: File) -> io::Result<()> {
    let mut from = File::open(source)?;
    io::copy(&mut from, &mut to)?;
    to.set_permissions(from.metadata()?.permissions())?;
    Ok(())
}

/// Copies what is in folder `from` into the new, empty folder `to`, without following
/// links. Returns how many links and special files were left out. Uses its own stack,
/// so a deep tree cannot overflow the thread's.
fn copy_tree(from: &Path, to: &Path) -> io::Result<usize> {
    let mut skipped = 0;
    let mut pending = vec![(from.to_path_buf(), to.to_path_buf())];
    while let Some((source, target)) = pending.pop() {
        for entry in fs::read_dir(&source)? {
            let entry = entry?;
            // Not followed: a link reports itself, not what it points to.
            let kind = entry.file_type()?;
            let destination = target.join(entry.file_name());
            if kind.is_dir() {
                fs::create_dir(&destination)?;
                pending.push((entry.path(), destination));
            } else if kind.is_file() {
                let file = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&destination)?;
                copy_file_contents(&entry.path(), file)?;
            } else {
                skipped += 1;
            }
        }
    }
    Ok(skipped)
}

/// Moves `source` (inside `root`) into folder `dest_dir` (inside `root`), keeping its
/// name. Never replaces anything there. Returns the new path, or `source` itself if it
/// is already in `dest_dir`.
pub fn move_into(root: &Path, source: &Path, dest_dir: &Path) -> Result<PathBuf> {
    let shown = display_name(source);
    if source.symlink_metadata().is_err() {
        bail!("“{shown}” no longer exists");
    }
    let resolved = resolve(source)?;
    let root_resolved = fs::canonicalize(root).context("The open folder no longer exists")?;
    if !resolved.starts_with(&root_resolved) || resolved == root_resolved || same_file(root, source)
    {
        bail!("“{shown}” cannot be moved");
    }
    let dest = checked_destination(root, dest_dir)?;
    if dest.starts_with(&resolved) {
        bail!("The folder “{shown}” cannot be moved into itself.");
    }
    if resolved.parent() == Some(dest.as_path()) {
        return Ok(source.to_path_buf());
    }
    let name = resolved.file_name().context("no name")?;
    match rename_no_replace(&resolved, &dest.join(name)) {
        Ok(()) => Ok(dest_dir.join(name)),
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => bail!(
            "“{shown}” already exists in “{}”. Rename one of them first.",
            display_name(dest_dir)
        ),
        Err(err) => Err(err).with_context(|| format!("Could not move “{shown}”")),
    }
}

/// Renames `from` to `to`, failing with `AlreadyExists` instead of replacing `to`. The
/// check and the rename are one step where the system offers it (Windows, Linux,
/// macOS), so another program cannot slip a file in between.
pub(crate) fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    imp::rename_no_replace(from, to)
}

/// For systems or file systems without an atomic no-replace rename: check, then
/// rename. Another program could make `to` in between; nothing better is available.
#[cfg_attr(windows, allow(dead_code))]
fn rename_checked(from: &Path, to: &Path) -> io::Result<()> {
    if to.symlink_metadata().is_ok() {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    fs::rename(from, to)
}

#[cfg(windows)]
mod imp {
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::Path;

    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

    fn wide(path: &Path) -> io::Result<Vec<u16>> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        if wide.contains(&0) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid path"));
        }
        wide.push(0);
        Ok(wide)
    }

    pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
        let (from, to) = (wide(from)?, wide(to)?);
        // Without MOVEFILE_REPLACE_EXISTING the move fails if `to` exists; without
        // MOVEFILE_COPY_ALLOWED it stays a rename on one volume, never a slow,
        // half-finishable copy.
        // SAFETY: both are NUL-terminated wide strings that outlive the call.
        if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
mod imp {
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
        let c_from = CString::new(from.as_os_str().as_bytes())?;
        let c_to = CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: both are NUL-terminated strings that outlive the call.
        let result = unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                c_from.as_ptr(),
                libc::AT_FDCWD,
                c_to.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        };
        if result == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            // Old kernels and some file systems (network, FUSE) lack the flag.
            Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => super::rename_checked(from, to),
            _ => Err(err),
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::ffi::CString;
    use std::io;
    use std::os::unix::ffi::OsStrExt;
    use std::path::Path;

    pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
        let c_from = CString::new(from.as_os_str().as_bytes())?;
        let c_to = CString::new(to.as_os_str().as_bytes())?;
        // SAFETY: both are NUL-terminated strings that outlive the call.
        let result = unsafe { libc::renamex_np(c_from.as_ptr(), c_to.as_ptr(), libc::RENAME_EXCL) };
        if result == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            // Some file systems (network, FAT) lack the flag.
            Some(libc::ENOTSUP | libc::EINVAL) => super::rename_checked(from, to),
            _ => Err(err),
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod imp {
    pub use super::rename_checked as rename_no_replace;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("fileops-tx-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::canonicalize(dir).unwrap()
    }

    #[test]
    fn copy_names_count_on() {
        assert_eq!(copy_name("notes.txt", false, 1), "notes copy.txt");
        assert_eq!(copy_name("notes.txt", false, 2), "notes copy 2.txt");
        assert_eq!(copy_name("notes copy.txt", false, 1), "notes copy.txt");
        assert_eq!(copy_name("notes copy 4.txt", false, 5), "notes copy 5.txt");
        assert_eq!(copy_name("archive.tar.gz", false, 1), "archive.tar copy.gz");
        assert_eq!(copy_name(".gitignore", false, 1), ".gitignore copy");
        assert_eq!(copy_name("Makefile", false, 3), "Makefile copy 3");
        assert_eq!(copy_name("my.folder", true, 1), "my.folder copy");
        // Only a whole "copy" word is counted on.
        assert_eq!(copy_name("photocopy.txt", false, 1), "photocopy copy.txt");
        assert_eq!(copy_name("copy.txt", false, 1), "copy copy.txt");
        assert_eq!(copy_name("v 2.txt", false, 1), "v 2 copy.txt");
    }

    #[test]
    fn copies_never_overwrite() {
        let root = temp_root("copy");
        let file = root.join("a.txt");
        fs::write(&file, "original").unwrap();
        let first = copy_into(&root, &file, &root).unwrap();
        assert_eq!(first.path, root.join("a copy.txt"));
        let second = copy_into(&root, &file, &root).unwrap();
        assert_eq!(second.path, root.join("a copy 2.txt"));
        // Copying a copy counts on from it.
        let third = copy_into(&root, &first.path, &root).unwrap();
        assert_eq!(third.path, root.join("a copy 3.txt"));
        for path in [&file, &first.path, &second.path, &third.path] {
            assert_eq!(fs::read_to_string(path).unwrap(), "original");
        }
        // Into another folder the name is kept when free.
        fs::create_dir(root.join("sub")).unwrap();
        let moved = copy_into(&root, &file, &root.join("sub")).unwrap();
        assert_eq!(moved.path, root.join("sub").join("a.txt"));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn folders_copy_with_everything_in_them() {
        let root = temp_root("tree");
        let dir = root.join("src");
        fs::create_dir_all(dir.join("deep/deeper")).unwrap();
        fs::write(dir.join("main.rs"), "fn main() {}").unwrap();
        fs::write(dir.join("deep/deeper/x.txt"), "x").unwrap();
        let copy = copy_into(&root, &dir, &root).unwrap();
        assert_eq!(copy.path, root.join("src copy"));
        assert_eq!(copy.skipped, 0);
        assert_eq!(
            fs::read_to_string(copy.path.join("deep/deeper/x.txt")).unwrap(),
            "x"
        );
        assert_eq!(
            fs::read_to_string(copy.path.join("main.rs")).unwrap(),
            "fn main() {}"
        );
        // Not into itself, nor into a folder inside it.
        assert!(copy_into(&root, &dir, &dir).is_err());
        assert!(copy_into(&root, &dir, &dir.join("deep")).is_err());
        assert!(!dir.join("src").exists() && !dir.join("deep/src").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn copies_go_only_inside_the_root() {
        let root = temp_root("copy-in");
        let outside = temp_root("copy-out");
        fs::write(outside.join("dropped.txt"), "from elsewhere").unwrap();
        fs::write(root.join("mine.txt"), "mine").unwrap();
        // A file from elsewhere may come in (a drop from another program)...
        let dropped = copy_into(&root, &outside.join("dropped.txt"), &root).unwrap();
        assert_eq!(fs::read_to_string(dropped.path).unwrap(), "from elsewhere");
        // ...but nothing goes out.
        assert!(copy_into(&root, &root.join("mine.txt"), &outside).is_err());
        assert!(!outside.join("mine.txt").exists());
        assert!(copy_into(&root, &root.join("missing.txt"), &root).is_err());
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_are_not_followed() {
        let root = temp_root("links");
        let outside = temp_root("links-out");
        fs::write(outside.join("secret.txt"), "secret").unwrap();
        let dir = root.join("d");
        fs::create_dir(&dir).unwrap();
        std::os::unix::fs::symlink(&outside, dir.join("escape")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.txt"), dir.join("file-link")).unwrap();
        let copy = copy_into(&root, &dir, &root).unwrap();
        assert_eq!(copy.skipped, 2);
        assert!(!copy.path.join("escape").exists());
        assert!(copy_into(&root, &dir.join("file-link"), &root).is_err());
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn moves_never_replace() {
        let root = temp_root("move");
        fs::create_dir_all(root.join("a/inner")).unwrap();
        fs::create_dir(root.join("b")).unwrap();
        fs::write(root.join("f.txt"), "moving").unwrap();
        fs::write(root.join("b/f.txt"), "staying").unwrap();
        let err = move_into(&root, &root.join("f.txt"), &root.join("b")).unwrap_err();
        assert!(err.to_string().contains("already exists"), "{err}");
        assert_eq!(fs::read_to_string(root.join("b/f.txt")).unwrap(), "staying");
        assert_eq!(fs::read_to_string(root.join("f.txt")).unwrap(), "moving");

        let moved = move_into(&root, &root.join("f.txt"), &root.join("a")).unwrap();
        assert_eq!(moved, root.join("a").join("f.txt"));
        assert_eq!(fs::read_to_string(&moved).unwrap(), "moving");
        // Already there: nothing to do.
        assert_eq!(move_into(&root, &moved, &root.join("a")).unwrap(), moved);
        // A folder moves with everything in it, but not into itself.
        assert!(move_into(&root, &root.join("a"), &root.join("a/inner")).is_err());
        assert!(move_into(&root, &root.join("a"), &root.join("a")).is_err());
        let folder = move_into(&root, &root.join("a"), &root.join("b")).unwrap();
        assert_eq!(fs::read_to_string(folder.join("f.txt")).unwrap(), "moving");
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn moves_stay_inside_the_root() {
        let root = temp_root("move-in");
        let outside = temp_root("move-out");
        fs::write(root.join("mine.txt"), "mine").unwrap();
        fs::write(outside.join("theirs.txt"), "theirs").unwrap();
        assert!(move_into(&root, &root.join("mine.txt"), &outside).is_err());
        assert!(move_into(&root, &outside.join("theirs.txt"), &root).is_err());
        assert!(move_into(&root, &root, &root).is_err());
        assert!(root.join("mine.txt").exists() && outside.join("theirs.txt").exists());
        fs::remove_dir_all(&root).unwrap();
        fs::remove_dir_all(&outside).unwrap();
    }

    #[test]
    fn renames_refuse_to_replace() {
        let root = temp_root("noreplace");
        fs::write(root.join("a"), "a").unwrap();
        fs::write(root.join("b"), "b").unwrap();
        let err = rename_no_replace(&root.join("a"), &root.join("b")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read_to_string(root.join("b")).unwrap(), "b");
        rename_no_replace(&root.join("a"), &root.join("c")).unwrap();
        assert_eq!(fs::read_to_string(root.join("c")).unwrap(), "a");
        fs::remove_dir_all(&root).unwrap();
    }
}
