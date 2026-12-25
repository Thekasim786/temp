//! Reading a `.vsix`: a zip file from a stranger.
//!
//! The few JSON files that are needed are read into memory by name, each with a size
//! limit, so a small archive cannot grow into a huge one. Only programs the user wants are
//! unpacked ([`Package::unpack`]), and only to paths that can't lead anywhere else.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use anyhow::{Context as _, Result, bail};
use serde::de::DeserializeOwned;
use zip::ZipArchive;
use zip::result::ZipError;

/// Largest package opened. Real ones with bundled programs reach about 100 MB.
pub(crate) const MAX_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;
/// Largest file read from one, unpacked.
const MAX_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Most that is read from one package in all.
const MAX_TOTAL_BYTES: u64 = 64 * 1024 * 1024;
/// Where a package keeps the extension itself.
const ROOT: &str = "extension";

pub(crate) struct Package {
    archive: ZipArchive<BufReader<File>>,
    largest: u64,
    left: u64,
}

/// Most that is unpacked from a package: one file, and all of them.
pub(crate) struct Limits {
    pub file: u64,
    pub total: u64,
}

impl Package {
    pub fn open(path: &Path) -> Result<Self> {
        let file =
            File::open(path).with_context(|| format!("could not open {}", path.display()))?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > MAX_PACKAGE_BYTES {
            bail!("the file is too large for an extension");
        }
        let archive =
            ZipArchive::new(BufReader::new(file)).context("this is not a .vsix extension")?;
        // Every entry is looked at to unpack it: far more than any extension has is refused
        // here, not walked through.
        if archive.len() > MAX_ENTRIES {
            bail!("it has more than {MAX_ENTRIES} entries, more than an extension has");
        }
        Ok(Self {
            archive,
            largest: MAX_FILE_BYTES,
            left: MAX_TOTAL_BYTES,
        })
    }

    pub fn with_limits(self, Limits { file, total }: Limits) -> Self {
        Self {
            largest: file,
            left: total,
            ..self
        }
    }

    /// The text of the file at `path` (from [`resolve`]), or `None` if there is none.
    pub fn text(&mut self, path: &str) -> Result<Option<String>> {
        let Some(bytes) = self.bytes(path, self.largest)? else {
            return Ok(None);
        };
        let text = String::from_utf8(bytes).with_context(|| format!("{path} is not UTF-8"))?;
        Ok(Some(match text.strip_prefix('\u{feff}') {
            Some(rest) => rest.to_owned(),
            None => text,
        }))
    }

    /// What is in the file at `path` (from [`resolve`]), if it has at most `largest` bytes.
    /// `None` if there is none.
    pub fn bytes(&mut self, path: &str, largest: u64) -> Result<Option<Vec<u8>>> {
        let entry = match self.archive.by_name(&format!("{ROOT}/{path}")) {
            Ok(entry) => entry,
            Err(ZipError::FileNotFound) => return Ok(None),
            Err(err) => return Err(err).with_context(|| format!("could not read {path}")),
        };
        // The size an archive states may be a lie: what is read is what counts.
        let limit = largest.min(self.left);
        let mut bytes = Vec::new();
        entry
            .take(limit + 1)
            .read_to_end(&mut bytes)
            .with_context(|| format!("could not read {path}"))?;
        if bytes.len() as u64 > limit {
            bail!("{path} is too large");
        }
        self.left -= bytes.len() as u64;
        Ok(Some(bytes))
    }

    /// Reads the file at `path` as JSON, with the comments and trailing commas VS Code
    /// allows.
    pub fn json<T: DeserializeOwned>(&mut self, path: &str) -> Result<T> {
        let text = self
            .text(path)?
            .with_context(|| format!("{path} is missing from the package"))?;
        settings::jsonc::parse(&text).with_context(|| format!("{path} is not valid"))
    }
}

/// Most files unpacked from one package.
const MAX_UNPACKED: usize = 20_000;
/// Most entries a package may have, files it is not unpacked for included.
const MAX_ENTRIES: usize = 100_000;

impl Package {
    pub fn has(&self, path: &str) -> bool {
        self.archive
            .index_for_name(&format!("{ROOT}/{path}"))
            .is_some()
    }

    /// Writes the files that `keep` picks (by their path from the extension's root) into
    /// `folder`, which is new and empty. Fails on a path that could lead elsewhere.
    pub fn unpack(&mut self, folder: &Path, keep: impl Fn(&str) -> bool) -> Result<()> {
        let mut files = 0;
        for index in 0..self.archive.len() {
            let entry = self.archive.by_index(index)?;
            let Some(path) = (entry.name()?.strip_prefix(ROOT))
                .and_then(|path| path.strip_prefix('/'))
                .filter(|path| !path.ends_with('/') && keep(path))
                .map(str::to_owned)
            else {
                continue;
            };
            if entry.is_symlink() || !plain_path(&path) {
                bail!("it has a file with a path that is not allowed");
            }
            files += 1;
            if files > MAX_UNPACKED {
                bail!("it has too many files");
            }
            let to = path
                .split('/')
                .fold(folder.to_path_buf(), |to, part| to.join(part));
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            // Two entries with one name (also "A" and "a") are refused rather than merged.
            let mut file = File::create_new(&to)
                .with_context(|| format!("could not write {}", to.display()))?;
            let limit = self.largest.min(self.left);
            let written = std::io::copy(&mut entry.take(limit + 1), &mut file)?;
            if written > limit {
                bail!("{path} is too large");
            }
            self.left -= written;
        }
        Ok(())
    }
}

/// Whether every part of `path` is an ordinary file name on every system: no `..`, no
/// drive or stream, no device such as `NUL`, no trailing dot that Windows drops.
fn plain_path(path: &str) -> bool {
    path.len() <= 400
        && path.split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or_default().trim_end();
            let device = ["con", "prn", "aux", "nul", "conin$", "conout$"]
                .iter()
                .any(|name| stem.eq_ignore_ascii_case(name))
                || (stem.chars().count() == 4
                    && stem.get(..3).is_some_and(|s| {
                        s.eq_ignore_ascii_case("com") || s.eq_ignore_ascii_case("lpt")
                    })
                    && stem.ends_with(|c: char| c.is_ascii_digit() || "¹²³".contains(c)));
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.contains(|c: char| c.is_control() || "\\:*?\"<>|".contains(c))
                && !device
        })
}

/// `path`, written in the file `from`, as a path from the extension's root. `None` if it
/// leaves the extension.
pub(crate) fn resolve(from: &str, path: &str) -> Option<String> {
    let mut parts: Vec<&str> = match path.starts_with(['/', '\\']) {
        true => Vec::new(),
        false => from.split('/').collect(),
    };
    if !parts.is_empty() {
        parts.pop();
    }
    for part in path.split(['/', '\\']) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ordinary_paths_are_unpacked() {
        for path in [
            "dist/server.js",
            "a/.b/c-d_e.json",
            "dist/typeshed/console.pyi",
            "é/x",
        ] {
            assert!(plain_path(path), "{path}");
        }
        for path in [
            "",
            "../x",
            "a/../b",
            "/x",
            "a//b",
            "a\\b",
            "c:/x",
            "a:b",
            "nul",
            "a/CON.js",
            "com1",
            "a/lpt9.txt",
            "x.",
            "x ",
            "a/. /b",
            "a\n",
            "a*",
        ] {
            assert!(!plain_path(path), "{path:?}");
        }
    }

    #[test]
    fn paths_stay_inside_the_extension() {
        let at = |from, path| resolve(from, path);
        assert_eq!(
            at("package.json", "./themes/a.json").as_deref(),
            Some("themes/a.json")
        );
        assert_eq!(
            at("themes/a.json", "b.json").as_deref(),
            Some("themes/b.json")
        );
        assert_eq!(
            at("themes/a.json", "..\\base/c.json").as_deref(),
            Some("base/c.json")
        );
        assert_eq!(at("themes/a.json", "/x.json").as_deref(), Some("x.json"));
        assert_eq!(at("package.json", "../../etc/passwd"), None);
        assert_eq!(at("themes/a.json", "a/../../../b"), None);
        assert_eq!(at("package.json", "."), None);
    }
}
