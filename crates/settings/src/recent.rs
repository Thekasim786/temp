//! Recently opened folders and files, for the Welcome page and Open Recent (Ctrl+R).
//!
//! Kept in `recent.json` next to the settings, separate from them: it changes on every
//! open and is not something people edit by hand. Paths read back from the file are
//! only shown and offered for opening; callers check they still exist before use.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::{config_dir, edit_config_file, read_config_file};

/// Entries kept per list.
pub const MAX_RECENT: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Recent {
    /// Most recent first.
    #[serde(default)]
    pub folders: Vec<PathBuf>,
    /// Most recent first.
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

/// Something that happened to the lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecentChange {
    Folder(PathBuf),
    File(PathBuf),
    /// Forgotten (for example because it no longer exists).
    Remove(PathBuf),
}

impl Recent {
    pub fn path() -> Option<PathBuf> {
        Some(config_dir()?.join("recent.json"))
    }

    /// Loads the lists; a missing or damaged file gives empty lists (it is only history).
    pub fn load() -> Self {
        Self::path()
            .and_then(|path| read_config_file(&path).ok())
            .and_then(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Option<Self> {
        if text.trim().is_empty() {
            return None;
        }
        let mut recent: Self = serde_json::from_str(text).ok()?;
        // Never trust the file's sizes or contents beyond what we would have written.
        for list in [&mut recent.folders, &mut recent.files] {
            list.retain(|p| p.is_absolute());
            dedup_keep_first(list);
            list.truncate(MAX_RECENT);
        }
        Some(recent)
    }

    /// Makes `changes` in the file, which other windows change too, and returns the
    /// lists as they are now. Disk I/O: call it off the UI thread.
    pub fn save(changes: &[RecentChange]) -> anyhow::Result<Self> {
        let path = Self::path().context("no config directory on this system")?;
        let mut recent = Self::default();
        edit_config_file(&path, |text| {
            recent = Self::parse(text).unwrap_or_default();
            for change in changes {
                recent.apply(change);
            }
            Ok(serde_json::to_string_pretty(&recent)?)
        })?;
        Ok(recent)
    }

    pub fn apply(&mut self, change: &RecentChange) {
        match change {
            RecentChange::Folder(path) => push_front(&mut self.folders, path),
            RecentChange::File(path) => push_front(&mut self.files, path),
            RecentChange::Remove(path) => {
                self.folders.retain(|p| p != path);
                self.files.retain(|p| p != path);
            }
        }
    }
}

fn push_front(list: &mut Vec<PathBuf>, path: &Path) {
    if list.first().is_some_and(|p| p == path) {
        return;
    }
    list.retain(|p| p != path);
    list.insert(0, path.to_path_buf());
    list.truncate(MAX_RECENT);
}

fn dedup_keep_first(list: &mut Vec<PathBuf>) {
    let mut seen = std::collections::HashSet::new();
    list.retain(|p| seen.insert(p.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn most_recent_first_without_duplicates_and_bounded() {
        let mut r = Recent::default();
        r.apply(&RecentChange::Folder(abs("a")));
        r.apply(&RecentChange::Folder(abs("b")));
        r.apply(&RecentChange::Folder(abs("a")));
        assert_eq!(r.folders, vec![abs("a"), abs("b")]);
        for i in 0..MAX_RECENT + 5 {
            r.apply(&RecentChange::File(abs(&format!("f{i}"))));
        }
        assert_eq!(r.files.len(), MAX_RECENT);
        assert_eq!(r.files[0], abs(&format!("f{}", MAX_RECENT + 4)));
        r.apply(&RecentChange::Remove(abs("a")));
        assert_eq!(r.folders, vec![abs("b")]);
    }

    #[test]
    fn parsing_is_defensive() {
        assert_eq!(Recent::parse(""), None);
        assert_eq!(Recent::parse("not json"), None);
        let a = abs("a");
        let text = serde_json::json!({
            "folders": [a, "relative/path", a],
            "unknown": 1
        })
        .to_string();
        let r = Recent::parse(&text).unwrap();
        assert_eq!(r.folders, vec![a]);
        assert!(r.files.is_empty());
    }
}
