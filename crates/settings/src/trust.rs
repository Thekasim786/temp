//! Workspace trust: the folders whose code the user has agreed may run.
//!
//! Language servers such as rust-analyzer run code from the folder they serve (build
//! scripts, procedural macros, project-local tools). They only start for files in a
//! trusted folder. Trust covers a folder and everything inside it.
//!
//! Kept in `trusted-folders.json` in the user's config directory, which the folders
//! themselves cannot write to. Entries read back are checked: only absolute paths,
//! bounded in number.

use std::path::{Path, PathBuf};

use anyhow::Context as _;
use serde::{Deserialize, Serialize};

use crate::{config_dir, edit_config_file, read_config_file};

/// Most folders remembered; the oldest grant is dropped beyond this.
pub const MAX_TRUSTED: usize = 500;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TrustedFolders {
    /// Oldest first.
    #[serde(default)]
    folders: Vec<PathBuf>,
}

impl TrustedFolders {
    pub fn path() -> Option<PathBuf> {
        Some(config_dir()?.join("trusted-folders.json"))
    }

    /// Loads the list; a missing or damaged file trusts nothing.
    pub fn load() -> Self {
        Self::path()
            .and_then(|path| read_config_file(&path).ok())
            .map(|text| Self::parse(&text))
            .unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        let mut list: Self = serde_json::from_str(text).unwrap_or_default();
        list.folders.retain(|p| p.is_absolute());
        let excess = list.folders.len().saturating_sub(MAX_TRUSTED);
        list.folders.drain(..excess);
        list
    }

    /// Makes one change in the file as it is now: writing back a list read earlier
    /// could trust a folder again that another window has stopped trusting. Disk I/O:
    /// call it off the UI thread.
    pub fn update(change: impl FnOnce(&mut Self)) -> anyhow::Result<()> {
        let path = Self::path().context("no config directory on this system")?;
        edit_config_file(&path, |text| {
            let mut list = Self::parse(text);
            change(&mut list);
            Ok(serde_json::to_string_pretty(&list)?)
        })
    }

    /// Whether `path` is a trusted folder or inside one. Both sides are expected to be
    /// normalized the same way (`text::normalize_path`).
    pub fn is_trusted(&self, path: &Path) -> bool {
        self.folders.iter().any(|f| path.starts_with(f))
    }

    /// The trusted folder `path` is in (itself or a folder above it), if any.
    pub fn trusted_by(&self, path: &Path) -> Option<&Path> {
        self.folders
            .iter()
            .find(|f| path.starts_with(f))
            .map(PathBuf::as_path)
    }

    pub fn trust(&mut self, folder: &Path) {
        if !folder.is_absolute() || self.is_trusted(folder) {
            return;
        }
        // Folders inside the new one are covered by it now.
        self.folders.retain(|f| !f.starts_with(folder));
        if self.folders.len() == MAX_TRUSTED {
            self.folders.remove(0);
        }
        self.folders.push(folder.to_path_buf());
    }

    /// Stops trusting `folder` and anything inside it. A trusted folder above it
    /// stays trusted (and still covers it).
    pub fn untrust(&mut self, folder: &Path) {
        self.folders.retain(|f| !f.starts_with(folder));
    }

    pub fn folders(&self) -> &[PathBuf] {
        &self.folders
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trusted_by_names_the_folder_that_grants_trust() {
        let mut list = TrustedFolders::default();
        list.trust(&abs("work"));
        assert_eq!(
            list.trusted_by(&abs("work").join("app")),
            Some(abs("work").as_path())
        );
        assert_eq!(list.trusted_by(&abs("work")), Some(abs("work").as_path()));
        assert_eq!(list.trusted_by(&abs("workshop")), None);
        list.untrust(&abs("work"));
        assert_eq!(list.trusted_by(&abs("work").join("app")), None);
    }

    fn abs(name: &str) -> PathBuf {
        std::env::temp_dir().join(name)
    }

    #[test]
    fn trust_covers_subfolders_only() {
        let mut t = TrustedFolders::default();
        t.trust(&abs("work"));
        assert!(t.is_trusted(&abs("work")));
        assert!(t.is_trusted(&abs("work").join("a").join("b.rs")));
        assert!(
            !t.is_trusted(&abs("workshop")),
            "a name prefix is not a parent"
        );
        assert!(!t.is_trusted(&abs("other")));
        t.trust(&abs("work").join("a"));
        assert_eq!(t.folders().len(), 1, "already covered");
        t.trust(&std::env::temp_dir());
        assert_eq!(t.folders(), [std::env::temp_dir()]);
        t.untrust(&std::env::temp_dir());
        assert!(!t.is_trusted(&abs("work")));
        t.trust(Path::new("relative"));
        assert!(t.folders().is_empty());
    }

    #[test]
    fn parsing_is_defensive_and_bounded() {
        assert_eq!(TrustedFolders::parse("garbage"), TrustedFolders::default());
        let many: Vec<_> = (0..MAX_TRUSTED + 10)
            .map(|i| abs(&format!("f{i}")))
            .collect();
        let mut with_relative = many.clone();
        with_relative.push(PathBuf::from("relative"));
        let text = serde_json::json!({ "folders": with_relative }).to_string();
        let t = TrustedFolders::parse(&text);
        assert_eq!(t.folders().len(), MAX_TRUSTED);
        assert_eq!(t.folders().last(), many.last());
    }
}
