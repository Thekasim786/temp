//! What a window had open and the text not saved yet, kept on disk so that neither a
//! restart nor a crash loses it.
//!
//! Every open folder has a folder of its own under `sessions`, with a numbered place
//! ("slot") for each window that has it open at the same time:
//!
//! ```text
//! sessions/<hash of the folder>/folder          which folder it is, for people
//! sessions/<hash of the folder>/0/lock          locked while a window uses the slot
//! sessions/<hash of the folder>/0/session.json  the tabs
//! sessions/<hash of the folder>/0/<id>.backup   the text of one unsaved document
//! ```
//!
//! The lock ends with the program, however that ends, so a slot is free exactly when
//! nobody uses it. A window that restores takes along the unsaved text of the free
//! slots beside its own: nothing waits for a second window that may never open.
//!
//! All of this is disk I/O: call it off the UI thread.

mod backup;
mod model;

use std::fs::{self, File, TryLockError};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::SystemTime;

use anyhow::{Context as _, bail, ensure};
use sha2::{Digest, Sha256};
use text::{DiskState, Document};

pub use backup::MAX_BACKUP_BYTES;
pub use model::{
    Child, CustomEditor, Group, MAX_GROUPS, MAX_PAGE_STATE, MAX_PAGES, MAX_TABS, Node, Page,
    Session, Sizes, Tab, View,
};

/// Windows on one folder at the same time.
const MAX_SLOTS: usize = 32;
/// Unsaved documents kept per window. Closing the window asks about any others.
pub const MAX_BACKUPS: usize = 256;
/// Folders whose tabs are remembered. Unsaved text is never forgotten this way.
const MAX_FOLDERS: usize = 300;
const MAX_SESSION_BYTES: u64 = 4 * 1024 * 1024;

const FOLDER_FILE: &str = "folder";
const LOCK_FILE: &str = "lock";
const SESSION_FILE: &str = "session.json";
const BACKUP: &str = "backup";
const TEMPORARY: &str = "tmp";
/// A backup that can't be read is kept under this ending, and not tried again.
const DAMAGED: &str = "damaged";
/// The ending of a [`FolderFile`]. A folder with one is never forgotten by [`prune`].
const JSON: &str = "json";

/// Names a backup. Only ever made of chars that are safe in a file name.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct BackupId(String);

impl BackupId {
    /// One never used before, by any window.
    pub fn unique() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        Self(format!("{nanos:x}-{:x}-{count:x}", std::process::id()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn of_file(path: &Path) -> Option<Self> {
        let id = path.file_stem()?.to_str()?;
        let safe = !id.is_empty()
            && id.len() <= 80
            && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        safe.then(|| Self(id.into()))
    }
}

/// How a window starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// With what was open last time.
    Restore,
    /// Empty. What other windows left stays where it is.
    Fresh,
}

/// What a window finds.
#[derive(Default)]
pub struct Restored {
    pub session: Session,
    /// The unsaved documents. A tab names the one it shows; the others were left by
    /// other windows, or the tabs were lost.
    pub documents: Vec<(BackupId, Document)>,
    /// What went wrong, for the user.
    pub problems: Vec<String>,
}

/// A window's place on disk, its own until this is dropped.
pub struct Store {
    dir: PathBuf,
    _lock: File,
}

impl Store {
    /// Takes a place under `base` for a window on `folder` (or on none).
    pub fn open(
        base: &Path,
        folder: Option<&Path>,
        opening: Opening,
    ) -> anyhow::Result<(Self, Restored)> {
        let home = base.join(key(folder));
        create_private_dir(&home)?;
        if let Some(folder) = folder {
            let note = home.join(FOLDER_FILE);
            if !note.exists() {
                replace(&note, folder.to_string_lossy().as_bytes())?;
            }
        }
        let store = Self::claim(&home, opening)?;
        store.remove_temporary_files();
        let mut restored = Restored::default();
        match opening {
            Opening::Fresh => ignore_missing(fs::remove_file(store.dir.join(SESSION_FILE)))?,
            Opening::Restore => {
                // Unsaved text of a window without a folder comes along to wherever the
                // user goes next, or it would only be found by closing the folder.
                let no_folder = folder.map(|_| base.join(key(None)));
                for home in [Some(home), no_folder].into_iter().flatten() {
                    store.take_over_free_slots(&home, &mut restored.problems);
                }
                restored.session = store.read_session(&mut restored.problems);
                store.read_backups(&mut restored);
                store.drop_missing_files(&mut restored.session);
            }
        }
        Ok((store, restored))
    }

    fn claim(home: &Path, opening: Opening) -> anyhow::Result<Self> {
        for slot in 0..MAX_SLOTS {
            let dir = home.join(slot.to_string());
            create_private_dir(&dir)?;
            if let Some(lock) = lock(&dir)?
                && (opening == Opening::Restore || backups(&dir)?.is_empty())
            {
                return Ok(Self { dir, _lock: lock });
            }
        }
        bail!("too many windows have this folder open")
    }

    /// Moves the backups of the slots no window uses into this one.
    fn take_over_free_slots(&self, home: &Path, problems: &mut Vec<String>) {
        for slot in 0..MAX_SLOTS {
            let dir = home.join(slot.to_string());
            if dir == self.dir || !dir.is_dir() {
                continue;
            }
            let moved = (|| -> anyhow::Result<()> {
                let Some(_lock) = lock(&dir)? else {
                    return Ok(());
                };
                for (id, file) in backups(&dir)? {
                    fs::rename(&file, self.backup_file(&id))?;
                }
                Ok(())
            })();
            if let Err(err) = moved {
                problems.push(format!(
                    "Unsaved text in {} could not be restored: {err:#}",
                    dir.display()
                ));
            }
        }
    }

    fn read_session(&self, problems: &mut Vec<String>) -> Session {
        // Only tabs are lost with a damaged file; the backups are read without it.
        let file = self.dir.join(SESSION_FILE);
        let mut bytes = Vec::new();
        let read =
            File::open(&file).and_then(|f| f.take(MAX_SESSION_BYTES).read_to_end(&mut bytes));
        match read {
            Err(err) if err.kind() == io::ErrorKind::NotFound => Session::default(),
            Err(err) => {
                problems.push(format!("The open tabs could not be read: {err}"));
                Session::default()
            }
            Ok(_) => match serde_json::from_slice::<Session>(&bytes) {
                Ok(session) => session.clean(),
                Err(err) => {
                    // Kept aside to look at, as it will be written over (not counted as
                    // unsaved text, so the folder can still be forgotten).
                    let _ = fs::rename(&file, file.with_extension("json.bad"));
                    problems.push(format!(
                        "The open tabs could not be restored ({err}); unsaved text was read without them."
                    ));
                    Session::default()
                }
            },
        }
    }

    fn read_backups(&self, restored: &mut Restored) {
        let files = match backups(&self.dir) {
            Ok(files) => files,
            Err(err) => {
                let dir = self.dir.display();
                let problem = format!("Unsaved text in {dir} could not be read: {err:#}");
                return restored.problems.push(problem);
            }
        };
        for (id, file) in files {
            match backup::read(&file) {
                // Saved after all: the program ended before it could remove the backup.
                Ok(doc) if is_on_disk(&doc) => {
                    let _ = fs::remove_file(&file);
                }
                Ok(doc) => restored.documents.push((id, doc)),
                Err(err) => {
                    let kept = file.with_extension(DAMAGED);
                    let kept = match fs::rename(&file, &kept) {
                        Ok(()) => kept,
                        Err(_) => file,
                    };
                    restored.problems.push(format!(
                        "An unsaved file could not be restored: {err:#}. Its text may still be readable in {}",
                        kept.display()
                    ));
                }
            }
        }
    }

    /// Takes out the tabs of files that are gone.
    fn drop_missing_files(&self, session: &mut Session) {
        for group in &mut session.groups {
            let (active, mut index, mut before) = (group.active, 0, 0);
            group.tabs.retain(|tab| {
                let keep = tab.backup.is_some()
                    || tab.page.is_some()
                    || tab.path.as_ref().is_some_and(|p| p.is_file());
                before += usize::from(keep && index < active);
                index += 1;
                keep
            });
            group.active = before.min(group.tabs.len().saturating_sub(1));
        }
    }

    fn backup_file(&self, id: &BackupId) -> PathBuf {
        self.dir.join(&id.0).with_extension(BACKUP)
    }

    /// Keeps the text of `doc`, instead of what was kept under `id` before.
    pub fn back_up(&self, id: &BackupId, doc: &Document) -> anyhow::Result<()> {
        let file = self.backup_file(id);
        let temporary = file.with_extension(TEMPORARY);
        let written = backup::write(&temporary, doc)
            .and_then(|()| text::rename_over(&temporary, &file).map_err(Into::into));
        if written.is_err() {
            let _ = fs::remove_file(&temporary);
        }
        written
    }

    /// Forgets the text kept under `id`, if there is any.
    pub fn forget(&self, id: &BackupId) -> anyhow::Result<()> {
        Ok(ignore_missing(fs::remove_file(self.backup_file(id)))?)
    }

    /// Forgets all unsaved text of this window: another place has it now.
    pub fn forget_all(&self) -> anyhow::Result<()> {
        for (id, _) in backups(&self.dir)? {
            self.forget(&id)?;
        }
        Ok(())
    }

    /// Keeps which tabs are open.
    pub fn save_session(&self, session: &Session) -> anyhow::Result<()> {
        replace(&self.dir.join(SESSION_FILE), &serde_json::to_vec(session)?)
    }

    fn remove_temporary_files(&self) {
        for entry in fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == TEMPORARY) {
                let _ = fs::remove_file(path);
            }
        }
    }
}

/// What [`FolderFile::read`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    Nothing,
    /// Another window has it.
    Elsewhere,
    Bytes(Vec<u8>),
}

/// A small file of a folder's own beside its windows' places, such as a task that is not
/// finished: `sessions/<hash of the folder>/<name>.json`. One window at a time has it: the
/// one that read or wrote it holds `<name>.lock` until it removes the file or ends.
///
/// All of this is disk I/O: call it off the UI thread.
pub struct FolderFile {
    home: PathBuf,
    folder: PathBuf,
    name: &'static str,
    lock: Option<File>,
}

impl FolderFile {
    /// The file `name` (lowercase letters and `-`) of `folder`, under `base`. Touches no disk.
    pub fn new(base: &Path, folder: &Path, name: &'static str) -> Self {
        debug_assert!(
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
        );
        Self {
            home: base.join(key(Some(folder))),
            folder: folder.to_path_buf(),
            name,
            lock: None,
        }
    }

    fn path(&self, ending: &str) -> PathBuf {
        self.home.join(format!("{}.{ending}", self.name))
    }

    /// Takes it for this window; `false` if another has it.
    fn take(&mut self) -> anyhow::Result<bool> {
        if self.lock.is_some() {
            return Ok(true);
        }
        create_private_dir(&self.home)?;
        let note = self.home.join(FOLDER_FILE);
        if !note.exists() {
            replace(&note, self.folder.to_string_lossy().as_bytes())?;
        }
        self.lock = lock_file(&self.path(LOCK_FILE))?;
        Ok(self.lock.is_some())
    }

    /// Reads it, if it is at most `most` bytes, and keeps it for this window. When there
    /// is none, this window lets go of it.
    pub fn read(&mut self, most: u64) -> anyhow::Result<Found> {
        if !self.path(JSON).exists() {
            self.lock = None;
            return Ok(Found::Nothing);
        }
        if !self.take()? {
            return Ok(Found::Elsewhere);
        }
        let mut bytes = Vec::new();
        match File::open(self.path(JSON)) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                self.lock = None;
                return Ok(Found::Nothing);
            }
            file => file?.take(most.saturating_add(1)).read_to_end(&mut bytes)?,
        };
        ensure!(bytes.len() as u64 <= most, "it is larger than {most} bytes");
        Ok(Found::Bytes(bytes))
    }

    /// Puts `bytes` in its place in one step.
    pub fn write(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        ensure!(
            self.take()?,
            "another window on this folder keeps one of its own"
        );
        replace(&self.path(JSON), bytes)
    }

    /// Deletes it, and lets go of it.
    pub fn remove(&mut self) -> anyhow::Result<()> {
        if !self.path(JSON).exists() {
            self.lock = None;
            return Ok(());
        }
        ensure!(self.take()?, "another window on this folder has it");
        ignore_missing(fs::remove_file(self.path(JSON)))?;
        self.lock = None;
        Ok(())
    }
}

/// The folders with unsaved text that no window has open.
pub fn waiting(base: &Path) -> Vec<String> {
    let mut found = Vec::new();
    for home in homes(base) {
        let has_text = (0..MAX_SLOTS).any(|slot| {
            let dir = home.join(slot.to_string());
            backups(&dir).is_ok_and(|files| !files.is_empty())
                && lock(&dir).is_ok_and(|lock| lock.is_some())
        });
        if has_text && let Ok(folder) = fs::read_to_string(home.join(FOLDER_FILE)) {
            found.push(folder);
        }
    }
    found.sort();
    found
}

/// Forgets the tabs of the folders not opened for the longest time, when there are very
/// many. A folder with unsaved text always stays.
pub fn prune(base: &Path) {
    let mut homes: Vec<(SystemTime, PathBuf)> = homes(base)
        .map(|home| {
            let used = fs::metadata(home.join("0").join(SESSION_FILE)).and_then(|m| m.modified());
            (used.unwrap_or(SystemTime::UNIX_EPOCH), home)
        })
        .collect();
    let excess = homes.len().saturating_sub(MAX_FOLDERS);
    if excess == 0 {
        return;
    }
    homes.sort();
    let homes = homes
        .into_iter()
        .filter(|(_, home)| !holds_folder_files(home));
    for (_, home) in homes.take(excess) {
        // Held until the folder is gone, so that no window starts using it meanwhile.
        let mut locks = Vec::new();
        let unused = (0..MAX_SLOTS)
            .map(|slot| home.join(slot.to_string()))
            .filter(|dir| dir.is_dir())
            .all(|dir| {
                let Ok(Some(lock)) = lock(&dir) else {
                    return false;
                };
                locks.push(lock);
                holds_no_text(&dir)
            });
        if unused {
            let _ = fs::remove_dir_all(&home);
        }
    }
}

fn holds_folder_files(home: &Path) -> bool {
    fs::read_dir(home).is_ok_and(|entries| {
        (entries.flatten()).any(|e| e.path().extension().is_some_and(|e| e == JSON))
    })
}

fn holds_no_text(slot: &Path) -> bool {
    fs::read_dir(slot).is_ok_and(|mut entries| {
        entries.all(|entry| {
            entry
                .is_ok_and(|e| !(e.path().extension()).is_some_and(|e| e == BACKUP || e == DAMAGED))
        })
    })
}

fn homes(base: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
}

/// The name of a folder's place: the same for every spelling of its path.
fn key(folder: Option<&Path>) -> String {
    let Some(folder) = folder else {
        return "no-folder".into();
    };
    let path = text::normalize_path(folder);
    let mut name = path.as_os_str().as_encoded_bytes().to_vec();
    if cfg!(windows) {
        name = path.to_string_lossy().to_lowercase().into_bytes();
    }
    Sha256::digest(&name)[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn is_on_disk(doc: &Document) -> bool {
    let Some(path) = &doc.path else {
        return false;
    };
    // Most differ in size already (three bytes in the file for one here at most, plus
    // the line endings): then the file is not even read.
    let len = doc.rope.len_bytes() as u64;
    let near = |file: u64| file <= len.saturating_mul(3) + 16 && len <= file.saturating_mul(3) + 16;
    // The same text saved another way (line endings, encoding, byte-order mark) is a
    // change the user has not saved yet: the backup stays.
    DiskState::read(path).is_some_and(|state| near(state.to_parts().0))
        && Document::open(path).is_ok_and(|on_disk| {
            on_disk.rope == doc.rope
                && on_disk.crlf == doc.crlf
                && on_disk.mixed_line_endings == doc.mixed_line_endings
                && on_disk.encoding == doc.encoding
                && on_disk.bom == doc.bom
        })
}

/// The backups in `slot`, oldest first.
fn backups(slot: &Path) -> io::Result<Vec<(BackupId, PathBuf)>> {
    let entries = match fs::read_dir(slot) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        entries => entries?,
    };
    let mut found = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|e| e == BACKUP)
            && let Some(id) = BackupId::of_file(&path)
        {
            found.push((id, path));
        }
    }
    found.sort_by(|a, b| a.1.cmp(&b.1));
    Ok(found)
}

/// Locks `slot` until the file is dropped; `None` if a window has it.
fn lock(slot: &Path) -> anyhow::Result<Option<File>> {
    lock_file(&slot.join(LOCK_FILE))
}

/// Locks the file at `path`, made if need be, until it is dropped; `None` if a window has
/// it.
fn lock_file(path: &Path) -> anyhow::Result<Option<File>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        // Some network folders can't lock: go on as if this were the only window.
        Err(TryLockError::Error(err)) if err.kind() == io::ErrorKind::Unsupported => Ok(Some(file)),
        Err(TryLockError::Error(err)) => {
            Err(err).with_context(|| format!("could not lock {}", path.display()))
        }
    }
}

/// Puts `bytes` in place of the file at `path` in one step. Not forced down to the disk:
/// after a power cut the old tabs, or none, are fine.
fn replace(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    ensure!(bytes.len() as u64 <= MAX_SESSION_BYTES, "it is too large");
    let temporary = path.with_extension(TEMPORARY);
    private_file(&temporary)?.write_all(bytes)?;
    Ok(text::rename_over(&temporary, path)?)
}

/// A new file only the user can read: unsaved text may be anything.
fn private_file(path: &Path) -> io::Result<File> {
    let mut options = File::options();
    options.create(true).truncate(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// (On Windows the user's profile already keeps other users out.)
fn create_private_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests;
