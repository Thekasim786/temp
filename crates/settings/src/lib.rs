//! User settings: a JSON file in the OS config directory
//! (`%APPDATA%\knurl` on Windows, `~/Library/Application Support/knurl` on macOS,
//! `~/.config/knurl` on Linux).
//!
//! Keys follow VS Code's names where one exists, and the file may contain comments and
//! trailing commas like VS Code's, so a copied `settings.json` just works. The editor
//! changes the file in place, touching only the keys it changes: comments, order and
//! unknown keys survive.

pub mod editorconfig;
pub mod jsonc;
mod recent;
mod trust;

pub use recent::{MAX_RECENT, Recent, RecentChange};
pub use trust::{MAX_TRUSTED, TrustedFolders};

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context as _, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Folder name under the OS config and local data directories.
const APP_DIR: &str = "knurl";
/// The editor's name before, whose folders are moved over once (old name).
const OLD_APP_DIR: &str = "swiftedit"; // (old name)

/// Each zoom level scales the interface by this factor, as in VS Code.
pub const ZOOM_STEP: f32 = 1.2;
pub const MIN_ZOOM_LEVEL: f32 = -5.0;
pub const MAX_ZOOM_LEVEL: f32 = 8.0;

const CONFIRM_DRAG_AND_DROP: &str = "explorer.confirmDragAndDrop";
const WORD_WRAP: &str = "editor.wordWrap";
const WORD_WRAP_COLUMN: &str = "editor.wordWrapColumn";
const BLAME_DECORATION: &str = "git.blame.editorDecoration.enabled";
const BREADCRUMBS: &str = "breadcrumbs.enabled";
const AUTO_REVEAL: &str = "explorer.autoReveal";
const DIFF_SIDE_BY_SIDE: &str = "diffEditor.renderSideBySide";
const DIFF_HIDE_UNCHANGED: &str = "diffEditor.hideUnchangedRegions.enabled";
const BLAME_STATUS_ITEM: &str = "git.blame.statusBarItem.enabled";
const AUTO_SAVE: &str = "files.autoSave";
const AUTO_SAVE_DELAY: &str = "files.autoSaveDelay";
const HOT_EXIT: &str = "files.hotExit";
const RESTORE_WINDOWS: &str = "window.restoreWindows";

/// Serializes changes to configuration files within this process.
static EDIT_LOCK: Mutex<()> = Mutex::new(());
/// Locked while another window (a process of its own) changes a configuration file.
const LOCK_FILE: &str = "config.lock";
/// How long to wait for that. Changes take milliseconds.
const LOCK_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Settings {
    /// Name of the color theme.
    #[serde(
        rename = "workbench.colorTheme",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub color_theme: Option<String>,

    /// Name of an extension's file icon theme. Without one, our own icons are used.
    #[serde(
        rename = "workbench.iconTheme",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub icon_theme: Option<String>,

    /// The first-run setup page has been completed or dismissed.
    #[serde(
        rename = "workbench.setupCompleted",
        default,
        skip_serializing_if = "is_false"
    )]
    pub setup_completed: bool,

    /// What to show at startup without a file to open: "welcomePage" (the default) or
    /// "none", as in VS Code.
    #[serde(
        rename = "workbench.startupEditor",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub startup_editor: Option<String>,

    /// Interface zoom: 0 is 100%, each step is 20% larger or smaller.
    #[serde(
        rename = "window.zoomLevel",
        default,
        skip_serializing_if = "is_zero",
        serialize_with = "as_written"
    )]
    pub zoom_level: f32,

    /// Everything else in the file, preserved on save.
    #[serde(flatten)]
    pub other: Map<String, Value>,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// Writes 1.2 as 1.2, not as the nearest f32 with all its digits.
fn as_written<S: serde::Serializer>(number: &f32, out: S) -> Result<S::Ok, S::Error> {
    out.serialize_f64(number.to_string().parse().unwrap_or(f64::from(*number)))
}

fn is_zero(f: &f32) -> bool {
    *f == 0.0
}

/// VS Code's `files.autoSave`: when files with unsaved changes are saved by themselves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AutoSave {
    #[default]
    Off,
    /// This long after the last change.
    AfterDelay(Duration),
    /// When the editor loses the focus, also to another window.
    OnFocusChange,
    /// When the window loses the focus.
    OnWindowChange,
}

/// The shortest `files.autoSaveDelay`: a save writes the whole file.
const MIN_AUTO_SAVE_DELAY: u64 = 100;
pub const DEFAULT_AUTO_SAVE_DELAY: Duration = Duration::from_secs(1);
const MAX_AUTO_SAVE_DELAY: u64 = 60 * 60 * 1000;

/// The command-line option for [`set_config_dir`], passed on to new windows.
pub const USER_DATA_DIR: &str = "--user-data-dir";

static CONFIG_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Uses `dir` instead of the usual folder, for the rest of the program. Call it before
/// anything is read.
pub fn set_config_dir(dir: &Path) -> std::io::Result<()> {
    CONFIG_DIR.set(std::path::absolute(dir)?).ok();
    Ok(())
}

/// The folder given to [`set_config_dir`], if one was.
pub fn chosen_config_dir() -> Option<&'static Path> {
    CONFIG_DIR.get().map(PathBuf::as_path)
}

/// Moves the folders the editor kept under its old name (settings, extensions, sessions,
/// copies of agents and the like) to the new name, once. Call it first thing, after
/// [`set_config_dir`]. When the settings folder can't be moved (an old window may still
/// use a file in it), it stays in use where it is, so nothing is split between two folders;
/// the problem is returned to be shown.
pub fn move_old_folders() -> Option<String> {
    let mut problems = Vec::new();
    if chosen_config_dir().is_none()
        && let Some(base) = dirs::config_dir()
        && let Err(err) = move_old_folder(&base)
    {
        let old = base.join(OLD_APP_DIR);
        problems.push(format!(
            "Your settings stay in {} for now: they could not be moved to {} ({err}). Close \
             all windows of the editor, also older ones, and start it again.",
            old.display(),
            base.join(APP_DIR).display()
        ));
        set_config_dir(&old).ok();
    }
    if let Some(base) = dirs::data_local_dir()
        && let Err(err) = move_old_folder(&base)
    {
        problems.push(format!(
            "The editor's local data stays in {} for now: it could not be moved ({err}).",
            base.join(OLD_APP_DIR).display()
        ));
    }
    (!problems.is_empty()).then(|| problems.join(" "))
}

/// Renames `base/<old name>` to `base/<new name>` when only the old one is there.
fn move_old_folder(base: &Path) -> std::io::Result<()> {
    let (old, new) = (base.join(OLD_APP_DIR), base.join(APP_DIR));
    if new.exists() || !old.is_dir() {
        return Ok(());
    }
    match std::fs::rename(&old, &new) {
        // Another window, started at the same moment, moved it.
        Err(_) if new.is_dir() && !old.exists() => Ok(()),
        done => done,
    }
}

/// The folder holding settings, keybindings and other user configuration.
pub fn config_dir() -> Option<PathBuf> {
    if let Some(dir) = chosen_config_dir() {
        return Some(dir.to_path_buf());
    }
    Some(dirs::config_dir()?.join(APP_DIR))
}

/// Writes a configuration file atomically, creating its folder if needed.
pub fn write_config_file(path: &Path, text: &str) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    text::write_atomically(path, text.as_bytes())
}

/// Largest configuration file read (settings, keybindings). Far beyond any real one; a
/// larger file is reported, not read, so it can't hold the editor up.
pub const MAX_CONFIG_BYTES: u64 = 16 * 1024 * 1024;

/// Reads a configuration file; a missing file reads as empty.
pub fn read_config_file(path: &Path) -> anyhow::Result<String> {
    use std::io::Read as _;
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(err) => return Err(err).with_context(|| format!("could not read {}", path.display())),
    };
    let mut text = String::new();
    file.take(MAX_CONFIG_BYTES + 1)
        .read_to_string(&mut text)
        .with_context(|| format!("could not read {}", path.display()))?;
    if text.len() as u64 > MAX_CONFIG_BYTES {
        anyhow::bail!(
            "{} is larger than {} MB; it was not read",
            path.display(),
            MAX_CONFIG_BYTES / (1024 * 1024)
        );
    }
    Ok(text)
}

/// Reads a configuration file, applies `edit` to its text and writes it back
/// atomically if that changed it. Other changes, in this window or another one, wait
/// until it is done, so none is lost. Disk I/O: call it off the UI thread.
pub fn edit_config_file(
    path: &Path,
    edit: impl FnOnce(&str) -> anyhow::Result<String>,
) -> anyhow::Result<()> {
    let _in_process = EDIT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let dir = path.parent().context("not a file in a folder")?;
    std::fs::create_dir_all(dir)?;
    // Unlocked when it is dropped, also if this process dies.
    let _between_processes = lock_file(&dir.join(LOCK_FILE), LOCK_WAIT)?;
    let text = read_config_file(path)?;
    let edited = edit(&text)?;
    if edited != text {
        write_config_file(path, &edited)?;
    }
    Ok(())
}

fn lock_file(path: &Path, wait: Duration) -> anyhow::Result<Option<File>> {
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    let give_up = Instant::now() + wait;
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(Some(file)),
            Err(TryLockError::WouldBlock) if Instant::now() < give_up => {
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(TryLockError::WouldBlock) => {
                bail!("another Knurl window has been changing the settings for too long")
            }
            // Some network folders cannot lock: go on as if this were the only window.
            Err(TryLockError::Error(e)) if e.kind() == std::io::ErrorKind::Unsupported => {
                return Ok(None);
            }
            Err(TryLockError::Error(e)) => {
                return Err(e).with_context(|| format!("could not lock {}", path.display()));
            }
        }
    }
}

impl Settings {
    /// Where the settings file lives, if the OS has a config directory.
    pub fn path() -> Option<PathBuf> {
        Some(config_dir()?.join("settings.json"))
    }

    /// Whether the Welcome page opens at startup.
    pub fn show_welcome_on_startup(&self) -> bool {
        self.startup_editor.as_deref() != Some("none")
    }

    /// Whether moving files by dragging them in the Explorer asks first. VS Code's
    /// `explorer.confirmDragAndDrop`: on unless set to `false` (any other value is
    /// ignored rather than invalidating the whole file).
    pub fn confirm_drag_and_drop(&self) -> bool {
        self.other
            .get(CONFIRM_DRAG_AND_DROP)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    pub fn set_confirm_drag_and_drop(&mut self, confirm: bool) {
        self.other
            .insert(CONFIRM_DRAG_AND_DROP.into(), Value::Bool(confirm));
    }

    /// VS Code's `editor.wordWrap`: "off", "on", "wordWrapColumn" or "bounded". A value
    /// of another type is ignored (the editor treats anything unknown as off).
    pub fn word_wrap(&self) -> Option<&str> {
        self.other.get(WORD_WRAP).and_then(Value::as_str)
    }

    pub fn set_word_wrap(&mut self, mode: &str) {
        self.other
            .insert(WORD_WRAP.into(), Value::String(mode.into()));
    }

    /// VS Code's `editor.wordWrapColumn`, if it is a whole number.
    pub fn word_wrap_column(&self) -> Option<u64> {
        self.other.get(WORD_WRAP_COLUMN).and_then(Value::as_u64)
    }

    /// VS Code's `git.blame.editorDecoration.enabled`: who last changed the cursor's
    /// line, shown after it. On unless set to `false`.
    pub fn git_blame_editor_decoration(&self) -> bool {
        self.other
            .get(BLAME_DECORATION)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    pub fn set_git_blame_editor_decoration(&mut self, on: bool) {
        self.other.insert(BLAME_DECORATION.into(), Value::Bool(on));
    }

    /// VS Code's `breadcrumbs.enabled`: the file's folders above the editor. On unless
    /// set to `false`.
    pub fn breadcrumbs(&self) -> bool {
        self.other
            .get(BREADCRUMBS)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// VS Code's `explorer.autoReveal`: the Explorer opens the folders of the file being
    /// edited and scrolls to it. On unless set to `false`.
    pub fn explorer_auto_reveal(&self) -> bool {
        self.other
            .get(AUTO_REVEAL)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    /// VS Code's `diffEditor.renderSideBySide`: the diff editor shows the two versions
    /// side by side (else inline, in one column). On unless set to `false`.
    pub fn diff_side_by_side(&self) -> bool {
        self.other
            .get(DIFF_SIDE_BY_SIDE)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    pub fn set_diff_side_by_side(&mut self, on: bool) {
        self.other.insert(DIFF_SIDE_BY_SIDE.into(), Value::Bool(on));
    }

    /// VS Code's `diffEditor.hideUnchangedRegions.enabled`: the diff editor hides the
    /// lines far from any change. Off unless set to `true`.
    pub fn diff_hide_unchanged(&self) -> bool {
        self.other
            .get(DIFF_HIDE_UNCHANGED)
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    pub fn set_diff_hide_unchanged(&mut self, on: bool) {
        self.other
            .insert(DIFF_HIDE_UNCHANGED.into(), Value::Bool(on));
    }

    /// VS Code's `git.blame.statusBarItem.enabled`: the same, in the status bar. On
    /// unless set to `false`.
    pub fn git_blame_status_bar_item(&self) -> bool {
        self.other
            .get(BLAME_STATUS_ITEM)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    }

    pub fn set_git_blame_status_bar_item(&mut self, on: bool) {
        self.other.insert(BLAME_STATUS_ITEM.into(), Value::Bool(on));
    }

    /// VS Code's `files.autoSave` and `files.autoSaveDelay` (milliseconds). Off unless
    /// set to one of its values.
    pub fn auto_save(&self) -> AutoSave {
        match self.other.get(AUTO_SAVE).and_then(Value::as_str) {
            Some("afterDelay") => {
                let delay = self.other.get(AUTO_SAVE_DELAY).and_then(Value::as_u64);
                let delay = delay.map(|ms| ms.clamp(MIN_AUTO_SAVE_DELAY, MAX_AUTO_SAVE_DELAY));
                AutoSave::AfterDelay(delay.map_or(DEFAULT_AUTO_SAVE_DELAY, Duration::from_millis))
            }
            Some("onFocusChange") => AutoSave::OnFocusChange,
            Some("onWindowChange") => AutoSave::OnWindowChange,
            _ => AutoSave::Off,
        }
    }

    /// Turns saving after a delay on, or saving by itself off.
    pub fn set_auto_save(&mut self, on: bool) {
        let mode = if on { "afterDelay" } else { "off" };
        self.other
            .insert(AUTO_SAVE.into(), Value::String(mode.into()));
    }

    /// VS Code's `files.hotExit`: closing the window keeps unsaved text for the next
    /// start instead of asking. On unless set to "off". (Its other two values differ
    /// for a program with several windows; each of ours is a program of its own.)
    pub fn hot_exit(&self) -> bool {
        self.other.get(HOT_EXIT).and_then(Value::as_str) != Some("off")
    }

    /// VS Code's `window.restoreWindows`: a window opens the files it had open last
    /// time. On unless set to "none".
    pub fn restore_tabs(&self) -> bool {
        self.other.get(RESTORE_WINDOWS).and_then(Value::as_str) != Some("none")
    }

    /// Every setting in the file by its name there.
    pub fn values(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(values)) => values,
            _ => Map::new(),
        }
    }

    /// Sets the setting named `key` in the file, or removes it. Fails, changing nothing,
    /// if it can't have that value.
    pub fn set_value(&mut self, key: &str, value: Option<Value>) -> anyhow::Result<()> {
        let mut values = self.values();
        match value {
            Some(value) => values.insert(key.to_owned(), value),
            None => values.remove(key),
        };
        *self = serde_json::from_value(Value::Object(values))
            .with_context(|| format!("\"{key}\" can't have this value"))?;
        Ok(())
    }

    /// Zoom level clamped to the supported range.
    pub fn zoom(&self) -> f32 {
        if self.zoom_level.is_finite() {
            self.zoom_level.clamp(MIN_ZOOM_LEVEL, MAX_ZOOM_LEVEL)
        } else {
            0.0
        }
    }

    /// Loads the settings. A missing file gives the defaults; an unreadable or invalid one
    /// also gives the defaults, with the reason, so a typo never stops the editor starting.
    pub fn load() -> (Self, Option<String>) {
        let Some(path) = Self::path() else {
            return (Self::default(), None);
        };
        match Self::load_from(&path) {
            Ok(settings) => (settings, None),
            Err(err) => (
                Self::default(),
                Some(format!("Settings ignored ({}): {err:#}", path.display())),
            ),
        }
    }

    fn load_from(path: &Path) -> anyhow::Result<Self> {
        Self::parse(&read_config_file(path)?)
    }

    fn parse(text: &str) -> anyhow::Result<Self> {
        if jsonc::is_blank(text) {
            return Ok(Self::default());
        }
        jsonc::parse(text).context("invalid JSON")
    }

    /// Loads, applies `change`, and writes back only the keys that changed, leaving the
    /// rest of the file (comments included) as it was. Refuses to touch a file that does
    /// not parse, so a half-edited settings file is never overwritten.
    ///
    /// This does disk I/O: call it off the UI thread.
    pub fn update(change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        let path = Self::path().context("no config directory on this system")?;
        Self::update_at(&path, change)
    }

    fn update_at(path: &Path, change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        edit_config_file(path, |original| Self::changed(path, original, change))
    }

    fn changed(
        path: &Path,
        original: &str,
        change: impl FnOnce(&mut Self),
    ) -> anyhow::Result<String> {
        let before = Self::parse(original).with_context(|| {
            format!(
                "{} has errors; fix them before changing settings",
                path.display()
            )
        })?;
        let mut after = before.clone();
        change(&mut after);
        let mut text = original.to_owned();
        if after == before {
            return Ok(text);
        }
        let (Value::Object(old), Value::Object(new)) = (
            serde_json::to_value(&before)?,
            serde_json::to_value(&after)?,
        ) else {
            bail!("settings did not serialize to an object");
        };
        for (key, value) in &new {
            if old.get(key) != Some(value) {
                text = jsonc::set_member(&text, key, Some(value))?;
            }
        }
        for key in old.keys().filter(|k| !new.contains_key(*k)) {
            text = jsonc::set_member(&text, key, None)?;
        }
        Ok(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_of_the_old_name_is_moved_once() {
        let base = std::env::temp_dir().join(format!("knurl-move-{}", std::process::id()));
        let (old, new) = (base.join(OLD_APP_DIR), base.join(APP_DIR));
        std::fs::create_dir_all(old.join("extensions")).unwrap();
        std::fs::write(old.join("settings.json"), "{}").unwrap();
        move_old_folder(&base).unwrap();
        assert!(!old.exists());
        assert_eq!(
            std::fs::read_to_string(new.join("settings.json")).unwrap(),
            "{}"
        );
        assert!(new.join("extensions").is_dir());
        // Both there (an old version ran again): the new one is kept, the old left alone.
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("settings.json"), "old").unwrap();
        move_old_folder(&base).unwrap();
        assert_eq!(
            std::fs::read_to_string(new.join("settings.json")).unwrap(),
            "{}"
        );
        assert_eq!(
            std::fs::read_to_string(old.join("settings.json")).unwrap(),
            "old"
        );
        // Neither there.
        std::fs::remove_dir_all(&base).unwrap();
        move_old_folder(&base).unwrap();
        assert!(!new.exists());
    }

    #[test]
    fn settings_by_their_names() {
        let mut s: Settings =
            serde_json::from_str(r#"{"window.zoomLevel": 1.2, "a.b": [1]}"#).unwrap();
        assert_eq!(s.values()["window.zoomLevel"], 1.2);
        s.set_value("workbench.colorTheme", Some("Dawn".into()))
            .unwrap();
        s.set_value("editor.fontSize", Some(15.into())).unwrap();
        s.set_value("a.b", None).unwrap();
        assert_eq!(s.color_theme.as_deref(), Some("Dawn"));
        let before = s.clone();
        assert!(s.set_value("workbench.colorTheme", Some(3.into())).is_err());
        assert_eq!(s, before);
        s.set_value("workbench.colorTheme", None).unwrap();
        let text = Settings::changed(Path::new("x"), "// mine\n{\"a.b\": [1]}", |t| *t = s);
        let text = text.unwrap();
        assert!(text.starts_with("// mine") && text.contains("\"editor.fontSize\": 15"));
        assert!(!text.contains("a.b"));
    }

    #[test]
    fn saving_by_itself_and_coming_back() {
        let read = |text: &str| serde_json::from_str::<Settings>(text).unwrap();
        let none = read("{}");
        assert_eq!(none.auto_save(), AutoSave::Off);
        assert!(none.hot_exit() && none.restore_tabs());
        let after = |ms| AutoSave::AfterDelay(Duration::from_millis(ms));
        for (text, mode) in [
            (r#"{"files.autoSave": "afterDelay"}"#, after(1000)),
            (
                r#"{"files.autoSave": "afterDelay", "files.autoSaveDelay": 0}"#,
                after(100),
            ),
            (
                r#"{"files.autoSave": "afterDelay", "files.autoSaveDelay": "x"}"#,
                after(1000),
            ),
            (
                r#"{"files.autoSave": "onFocusChange"}"#,
                AutoSave::OnFocusChange,
            ),
            (
                r#"{"files.autoSave": "onWindowChange"}"#,
                AutoSave::OnWindowChange,
            ),
            (r#"{"files.autoSave": true}"#, AutoSave::Off),
        ] {
            assert_eq!(read(text).auto_save(), mode, "{text}");
        }
        assert!(!read(r#"{"files.hotExit": "off"}"#).hot_exit());
        assert!(!read(r#"{"window.restoreWindows": "none"}"#).restore_tabs());
        let mut settings = none;
        settings.set_auto_save(true);
        assert_eq!(settings.auto_save(), after(1000));
        settings.set_auto_save(false);
        assert_eq!(settings.auto_save(), AutoSave::Off);
    }

    #[test]
    fn edits_wait_for_each_other() {
        let dir = std::env::temp_dir().join(format!("knurl-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("count.json");
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for _ in 0..5 {
                        edit_config_file(&path, |text| Ok(format!("{text}x"))).unwrap();
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        assert_eq!(read_config_file(&path).unwrap().len(), 40);

        // Another window holds the lock: wait, then say so instead of overwriting.
        let lock = dir.join(LOCK_FILE);
        let held = lock_file(&lock, Duration::ZERO).unwrap();
        assert!(held.is_some());
        assert!(lock_file(&lock, Duration::from_millis(30)).is_err());
        drop(held);
        assert!(lock_file(&lock, Duration::ZERO).is_ok());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn temp_file(name: &str, contents: &str) -> (PathBuf, PathBuf) {
        let dir =
            std::env::temp_dir().join(format!("knurl-settings-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("settings.json");
        std::fs::write(&path, contents).unwrap();
        (dir, path)
    }

    #[test]
    fn update_changes_only_what_changed() {
        let original = "{\n    // my theme\n    \"workbench.colorTheme\": \"Paper\",\n    \"editor.fontSize\": 15, // big\n}\n";
        let (dir, path) = temp_file("update", original);

        let settings = Settings::load_from(&path).unwrap();
        assert_eq!(settings.color_theme.as_deref(), Some("Paper"));
        assert_eq!(
            settings.other.get("editor.fontSize"),
            Some(&Value::from(15))
        );

        Settings::update_at(&path, |s| s.setup_completed = true).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("// my theme"));
        assert!(text.contains("// big"));
        assert!(text.contains("\"workbench.setupCompleted\": true"));

        Settings::update_at(&path, |s| s.color_theme = None).unwrap();
        let saved = Settings::load_from(&path).unwrap();
        assert_eq!(saved.color_theme, None);
        assert!(saved.setup_completed);
        assert_eq!(saved.other.get("editor.fontSize"), Some(&Value::from(15)));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drag_and_drop_confirmation_defaults_on() {
        let (dir, path) = temp_file("dnd", "{ \"explorer.confirmDragAndDrop\": \"no\" }");
        // A value of the wrong type is ignored, not fatal.
        assert!(Settings::load_from(&path).unwrap().confirm_drag_and_drop());
        Settings::update_at(&path, |s| s.set_confirm_drag_and_drop(false)).unwrap();
        assert!(!Settings::load_from(&path).unwrap().confirm_drag_and_drop());
        assert!(Settings::default().confirm_drag_and_drop());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn word_wrap_settings_are_read_leniently() {
        let (dir, path) = temp_file(
            "wrap",
            "{ \"editor.wordWrap\": 3, \"editor.wordWrapColumn\": \"wide\" }",
        );
        let settings = Settings::load_from(&path).unwrap();
        assert_eq!(settings.word_wrap(), None);
        assert_eq!(settings.word_wrap_column(), None);
        Settings::update_at(&path, |s| s.set_word_wrap("bounded")).unwrap();
        assert_eq!(
            Settings::load_from(&path).unwrap().word_wrap(),
            Some("bounded")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn git_blame_is_on_unless_turned_off() {
        let (dir, path) = temp_file(
            "blame",
            "{ \"git.blame.editorDecoration.enabled\": \"no\" }",
        );
        let settings = Settings::load_from(&path).unwrap();
        assert!(settings.git_blame_editor_decoration());
        assert!(settings.git_blame_status_bar_item());
        assert!(settings.diff_side_by_side());
        assert!(settings.breadcrumbs() && settings.explorer_auto_reveal());
        std::fs::write(
            &path,
            r#"{ "breadcrumbs.enabled": false, "explorer.autoReveal": false }"#,
        )
        .unwrap();
        let off = Settings::load_from(&path).unwrap();
        assert!(!off.breadcrumbs() && !off.explorer_auto_reveal());
        Settings::update_at(&path, |s| s.set_diff_side_by_side(false)).unwrap();
        assert!(!Settings::load_from(&path).unwrap().diff_side_by_side());
        assert!(!settings.diff_hide_unchanged());
        Settings::update_at(&path, |s| s.set_diff_hide_unchanged(true)).unwrap();
        assert!(Settings::load_from(&path).unwrap().diff_hide_unchanged());
        Settings::update_at(&path, |s| s.set_git_blame_status_bar_item(false)).unwrap();
        assert!(
            !Settings::load_from(&path)
                .unwrap()
                .git_blame_status_bar_item()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invalid_files_are_never_overwritten() {
        let broken = "{ \"workbench.colorTheme\": ";
        let (dir, path) = temp_file("broken", broken);
        assert!(Settings::update_at(&path, |s| s.setup_completed = true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_or_empty_file_gives_defaults() {
        let path = std::env::temp_dir().join("knurl-no-such-dir/settings.json");
        assert_eq!(Settings::load_from(&path).unwrap(), Settings::default());
        assert_eq!(
            Settings::parse("// nothing yet\n").unwrap(),
            Settings::default()
        );
    }

    #[test]
    fn zoom_is_clamped() {
        let s = Settings {
            zoom_level: 99.0,
            ..Default::default()
        };
        assert_eq!(s.zoom(), MAX_ZOOM_LEVEL);
        let s = Settings {
            zoom_level: f32::NAN,
            ..Default::default()
        };
        assert_eq!(s.zoom(), 0.0);
    }
}
