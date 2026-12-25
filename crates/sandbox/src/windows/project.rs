//! Opening a project folder to the sandbox account, and what of it stays closed.

use std::fs::{self, File, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use sha2::{Digest, Sha256};

use super::access::{self, Right};
use super::sys::{Sid, random};

/// Folders (or files) through which a command could make programs of the user run something,
/// or change what agents may do. The same ones are closed to the agent's file tools.
const LOCKED: [&str; 4] = [".git", ".hg", ".svn", ".knurl"];
/// In how many folders they are looked for, the nearest to the top first, however deep.
pub const MAX_FOLDERS: usize = 20_000;

/// Most projects that are open to the sandbox. One more closes the one used longest ago.
pub const SLOTS: u8 = 64;
/// The number no project has: every command carries the mark for it.
pub const NO_PROJECT: u8 = 0;

/// The right to run a command. Commands run one at a time: to Windows they are all the same
/// account, so one could take over the helper of another in the moment it starts.
pub struct Turn {
    /// Locked until this is dropped, also if the process is ended.
    _lock: File,
    dir: PathBuf,
}

impl Turn {
    /// `None` while another command runs, also one of another program of the user.
    pub fn take() -> Result<Option<Self>, String> {
        let dir = data()?;
        let failed = |e: io::Error| format!("The sandbox can't use {}: {e}.", dir.display());
        fs::create_dir_all(&dir).map_err(failed)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("running"))
            .map_err(failed)?;
        match lock.try_lock() {
            Ok(()) => Ok(Some(Self { _lock: lock, dir })),
            Err(TryLockError::WouldBlock) => Ok(None),
            Err(TryLockError::Error(e)) => Err(failed(e)),
        }
    }

    /// Where the sandbox keeps what it knows.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// A new folder that the command's programs take for the user's: they keep settings and
    /// temporary files there. The helper deletes it, see [`clear_homes`].
    pub fn home(&self, account: &Sid) -> Result<PathBuf, String> {
        let homes = self.dir.join("homes");
        let failed = |e: io::Error| format!("The sandbox can't use {}: {e}.", homes.display());
        let error = |code: u32| io::Error::from_raw_os_error(code as i32);
        let mut name = [0; 8];
        random(&mut name).map_err(error).map_err(failed)?;
        let home = homes.join(format!("{:016x}", u64::from_ne_bytes(name)));
        fs::create_dir_all(&homes).map_err(failed)?;
        pass(&homes, account);
        if !access::has(&homes, account, Right::Change).map_err(|e| failed(error(e)))? {
            access::set(&homes, &[(account, Right::Change)]).map_err(|e| failed(error(e)))?;
        }
        for folder in ["", "Temp", "Roaming", "Local"] {
            fs::create_dir(home.join(folder)).map_err(failed)?;
        }
        Ok(home)
    }
}

/// Deletes the folders of runs that ended, all but `current`. For the helper, as the account:
/// programs make files that only the account can open. What is left is tried again next time.
pub fn clear_homes(homes: &Path, current: Option<&Path>) {
    for entry in fs::read_dir(homes).into_iter().flatten().flatten() {
        let path = entry.path();
        if current != Some(path.as_path()) {
            // Neither follows links.
            let _ = fs::remove_dir_all(&path).or_else(|_| fs::remove_file(&path));
        }
    }
}

/// Folders made in the project since `start` that only the account can open, as Python does
/// with temporary ones, get the entries of the folder around them again. For the helper.
pub fn reopen(root: &Path, start: SystemTime) {
    let new = |entry: &fs::DirEntry| {
        let meta = entry.metadata().ok()?;
        Some(meta.is_dir() && meta.created().ok()? >= start)
    };
    walk(root, &mut |entry| {
        if new(entry) == Some(true) && access::is_private(&entry.path()) == Ok(true) {
            let _ = access::inherit(&entry.path());
        }
        true
    });
}

/// Lets `account` see that the folders above `path` exist. One that is not the user's to
/// change stays as it is; most programs manage.
pub fn pass(path: &Path, account: &Sid) {
    for above in path.ancestors().skip(1) {
        let _ = access::let_pass(above, account);
    }
}

/// What is written down about a project that is open.
struct Note {
    file: PathBuf,
    slot: u8,
    root: PathBuf,
}

impl Note {
    fn read(file: PathBuf) -> Option<Self> {
        let text = fs::read_to_string(&file).ok()?;
        let (slot, root) = text.split_once('\n')?;
        let slot = slot
            .parse()
            .ok()
            .filter(|slot| (1..=SLOTS).contains(slot))?;
        let root = PathBuf::from(root);
        Some(Self { file, slot, root })
    }

    /// Of every open project, the one used longest ago first.
    fn all(dir: &Path) -> Vec<Self> {
        let used = |note: &Self| fs::metadata(&note.file).and_then(|m| m.modified()).ok();
        let files = fs::read_dir(dir).into_iter().flatten().flatten();
        let mut notes: Vec<_> = files.filter_map(|file| Self::read(file.path())).collect();
        notes.sort_by_key(used);
        notes
    }

    /// Takes back what [`Project::open`] did.
    fn close(self, account_name: &str, account: &Sid) {
        if self.root.is_dir() {
            for path in locked(&self.root).0 {
                let _ = access::forget(&path, &[account]);
            }
            let mark = Sid::not_for(account_name, self.slot);
            let _ = access::forget(&self.root, &[account, &mark]);
            for above in self.root.ancestors().skip(1) {
                let _ = access::forget_pass(above, account);
            }
        }
        let _ = fs::remove_file(&self.file);
    }
}

pub struct Project {
    pub root: PathBuf,
    /// Its number among the open ones, for [`Sid::not_for`].
    pub slot: u8,
    /// Opened now, and too large to look through for all that is [`LOCKED`]: the user is
    /// told once.
    pub too_large: bool,
}

impl Project {
    /// Lets `account` read and change the folder `root`, except for what is [`LOCKED`]. Slow
    /// the first time for a folder with many files.
    pub fn open(
        turn: &Turn,
        account_name: &str,
        account: &Sid,
        root: &Path,
    ) -> Result<Self, String> {
        let root = plain(root)?;
        let failed = |code: u32| {
            let why = match code {
                access::NOT_SUPPORTED => "its drive has no file permissions".to_owned(),
                code => format!("error {code}"),
            };
            let root = root.display();
            format!("{root} could not be opened to the sandbox: {why}.")
        };
        let projects = turn.dir.join("projects");
        let file = projects.join(digest(&root));

        // Closed before the rest is opened, so there is no moment without.
        let (locked, whole) = locked(&root);
        for path in locked {
            if !access::has(&path, account, Right::Locked).map_err(failed)? {
                access::set(&path, &[(account, Right::Locked)]).map_err(failed)?;
            }
        }
        pass(&root, account);
        if let Some(note) = Note::read(file.clone()) {
            let mark = Sid::not_for(account_name, note.slot);
            if access::has(&root, account, Right::Change).map_err(failed)?
                && access::has(&root, &mark, Right::Locked).map_err(failed)?
            {
                // It was used now; see `Note::all`.
                let now = File::options().append(true).open(&file);
                let _ = now.and_then(|file| file.set_modified(SystemTime::now()));
                let slot = note.slot;
                let too_large = false;
                return Ok(Self {
                    root,
                    slot,
                    too_large,
                });
            }
            // Made anew, or a copy.
            let _ = fs::remove_file(&file);
        }
        let mut notes = Note::all(&projects);
        notes.retain(|note| {
            // Deleted, and not just on a drive that is not there now.
            let drive = note.root.ancestors().last().is_some_and(Path::is_dir);
            let gone = drive && !note.root.exists();
            if gone {
                let _ = fs::remove_file(&note.file);
            }
            !gone
        });
        if notes.len() >= usize::from(SLOTS) {
            notes.remove(0).close(account_name, account);
        }
        let slot = (1..=SLOTS)
            .find(|slot| notes.iter().all(|note| note.slot != *slot))
            .ok_or("Too many projects are open to the sandbox.")?;
        let mark = Sid::not_for(account_name, slot);
        // Both at once: a file is never open to this project's commands and to others.
        access::set(&root, &[(account, Right::Change), (&mark, Right::Locked)]).map_err(failed)?;
        // Only now: if this is interrupted, some files are not open yet.
        fs::create_dir_all(&projects)
            .and_then(|()| fs::write(&file, format!("{slot}\n{}", root.display())))
            .map_err(|e| format!("The sandbox could not keep a note of the folder: {e}."))?;
        let too_large = !whole;
        Ok(Self {
            root,
            slot,
            too_large,
        })
    }

    /// Takes away what a command made that it may not have, and says so. Git would refuse to
    /// use such a folder anyway, since another account owns it; other programs may not.
    pub fn clean(&self, account: &Sid) -> Vec<String> {
        let mut notes = Vec::new();
        for path in locked(&self.root).0 {
            if access::is_owner(&path, account) != Ok(true) {
                continue;
            }
            let removed = match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => fs::remove_dir_all(&path),
                Ok(_) => fs::remove_file(&path).or_else(|_| fs::remove_dir(&path)),
                Err(e) => Err(e),
            };
            let shown = path.strip_prefix(&self.root).unwrap_or(&path).display();
            notes.push(match removed {
                Ok(()) => format!(
                    "The command made {shown}, which commands in the sandbox may not; it was \
                     removed."
                ),
                Err(e) => format!(
                    "The command made {shown}, which commands in the sandbox may not, and it \
                     could not be removed ({e}). Look at it before you use it."
                ),
            });
        }
        notes
    }
}

/// The name of the note about a folder.
pub fn digest(folder: &Path) -> String {
    let digest = Sha256::digest(folder.to_string_lossy().to_lowercase().as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// `root` as an ordinary path, if it may be opened to commands.
pub fn plain(root: &Path) -> Result<PathBuf, String> {
    let refuse = |why: &str| {
        let root = root.display();
        Err(format!("{root} can't be opened to commands: {why}."))
    };
    let Ok(real) = fs::canonicalize(root) else {
        return refuse("the folder can't be read");
    };
    let Some(text) = real.to_str() else {
        return refuse("its name is not Unicode");
    };
    let text = text.strip_prefix(r"\\?\").unwrap_or(text);
    if !text.as_bytes().get(1).is_some_and(|c| *c == b':') {
        return refuse("it is not on a drive of this computer");
    }
    let real = PathBuf::from(text);
    if !real.is_dir() {
        return refuse("it is not a folder");
    }
    // Opening one of these would open what the sandbox is there to protect.
    let too_wide = [
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "SystemRoot",
        "ProgramFiles",
    ]
    .iter()
    .filter_map(std::env::var_os)
    .filter_map(|dir| fs::canonicalize(dir).ok())
    .filter_map(|dir| {
        dir.to_str()
            .map(|d| d.trim_start_matches(r"\\?\").to_lowercase())
    })
    .any(|dir| Path::new(&dir).starts_with(text.to_lowercase()));
    if real.parent().is_none() || too_wide {
        return refuse("it holds much more than a project or a program");
    }
    Ok(real)
}

/// Everything called like one of [`LOCKED`] in the project, and whether all of it was looked
/// through.
fn locked(root: &Path) -> (Vec<PathBuf>, bool) {
    let mut found = Vec::new();
    let whole = walk(root, &mut |entry| {
        let name = entry.file_name();
        let locked = LOCKED.iter().any(|l| name.eq_ignore_ascii_case(l));
        if locked {
            found.push(entry.path());
        }
        !locked
    });
    (found, whole)
}

/// Shows `look` what is in `root` and below, except in folders where it says no, the folders
/// nearest to the top first. Links are not followed. Whether it got through all of it within
/// [`MAX_FOLDERS`].
pub fn walk(root: &Path, look: &mut dyn FnMut(&fs::DirEntry) -> bool) -> bool {
    walk_within(root, MAX_FOLDERS, look)
}

fn walk_within(root: &Path, most: usize, look: &mut dyn FnMut(&fs::DirEntry) -> bool) -> bool {
    let mut level = vec![root.to_path_buf()];
    let mut left = most;
    while !level.is_empty() {
        let mut next = Vec::new();
        for dir in level {
            if left == 0 {
                return false;
            }
            left -= 1;
            for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
                if look(&entry) && entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    next.push(entry.path());
                }
            }
        }
        level = next;
    }
    true
}

/// Where the sandbox keeps what it knows. Only the user can read it.
pub fn data() -> Result<PathBuf, String> {
    let data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let data = data.filter(|dir| dir.is_absolute());
    let data = data.ok_or("The folder for the data of programs is not known.")?;
    // Where the editor's old name kept it, until the editor has moved its folder.
    let old = data.join("swiftedit").join("sandbox"); // (old name)
    let new = data.join("knurl").join("sandbox");
    Ok(if !new.exists() && old.is_dir() {
        old
    } else {
        new
    })
}

/// Closes every project and every folder of programs again, before the account goes. Errors
/// are left: without the account the entries mean nothing.
pub fn close_all(turn: &Turn, account_name: &str, account: &Sid) {
    let dir = turn.dir();
    for folder in super::tools::listed(dir) {
        let _ = super::tools::forbid(turn, account, &folder);
    }
    for note in Note::all(&dir.join("projects")) {
        note.close(account_name, account);
    }
    for above in dir.join("homes").ancestors().skip(1) {
        let _ = access::forget_pass(above, account);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_that_hold_more_than_a_project_are_refused() {
        let home = std::env::var("USERPROFILE").unwrap();
        let parent = Path::new(&home).parent().unwrap().to_owned();
        for wide in [r"C:\", &home, parent.to_str().unwrap(), r"C:\Windows"] {
            assert!(plain(Path::new(wide)).is_err(), "{wide}");
        }
        assert!(plain(Path::new(r"\\localhost\share")).is_err());
        assert!(plain(&std::env::temp_dir()).is_ok());
    }

    #[test]
    fn what_is_locked_is_found_however_deep() {
        let dir = std::env::temp_dir().join(format!("sandbox-locked-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join(".GIT/hooks/.git")).unwrap();
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::write(dir.join("a/b/.git"), "gitdir: x").unwrap();
        fs::write(dir.join(".gitignore"), "").unwrap();
        fs::create_dir_all(dir.join("src/github.com/org/repo/.git/hooks")).unwrap();
        let (mut found, whole) = locked(&dir);
        found.sort();
        let deep = dir.join("src/github.com/org/repo/.git");
        assert_eq!(found, [dir.join(".GIT"), dir.join("a/b/.git"), deep]);
        assert!(whole);
        // Too many folders: it says so.
        assert!(!walk_within(&dir, 3, &mut |_| true));
        assert!(walk_within(&dir, 100, &mut |_| true));
        fs::remove_dir_all(&dir).unwrap();
    }
}
