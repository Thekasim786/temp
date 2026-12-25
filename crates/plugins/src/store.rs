//! The installed plugins: a folder each, in the user's settings folder.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, anyhow, bail};

use crate::{CODE, MANIFEST, Manifest};

/// The largest code file, in bytes.
pub const MAX_WASM: u64 = 16 * 1024 * 1024;
const MAX_MANIFEST: u64 = 256 * 1024;
/// Most plugins that are read.
const MAX_PLUGINS: usize = 200;

/// Where plugins are installed, if this system has a settings folder.
pub fn folder() -> Option<PathBuf> {
    Some(settings::config_dir()?.join("plugins"))
}

/// An installed plugin.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plugin {
    pub manifest: Manifest,
    /// Its code on disk, if it has any.
    pub code: Option<PathBuf>,
}

/// A plugin read from a folder, to be shown to the user and then installed: what is
/// installed is exactly what was read, also if the folder changes meanwhile.
#[derive(Debug)]
pub struct Package {
    pub manifest: Manifest,
    code: Option<Vec<u8>>,
}

impl Package {
    /// Reads the plugin in the folder `from`.
    pub fn read(from: &Path) -> Result<Self> {
        let manifest = from.join(MANIFEST);
        let bytes = read_bounded(&manifest, MAX_MANIFEST)
            .with_context(|| format!("no plugin was found: {MANIFEST} can't be read"))?;
        let manifest = Manifest::parse(&bytes).map_err(|e| anyhow!(e))?;
        let code = match &manifest.wasm {
            Some(wasm) => {
                let code = read_bounded(&from.join(wasm), MAX_WASM)
                    .with_context(|| format!("its code, {wasm}, can't be read"))?;
                if !code.starts_with(b"\0asm") {
                    bail!("{wasm} is not a WebAssembly file");
                }
                Some(code)
            }
            None => None,
        };
        Ok(Self { manifest, code })
    }

    /// Writes the plugin's code, if it has any, to a file in `scratch`, to try it before
    /// installing.
    pub fn write_code(&self, scratch: &Path) -> Result<Option<PathBuf>> {
        let Some(code) = &self.code else {
            return Ok(None);
        };
        let path = scratch.join(CODE);
        std::fs::write(&path, code)?;
        Ok(Some(path))
    }

    /// Installs it in `folder` ([`folder`]), in place of an older one.
    pub fn install(&self, folder: &Path) -> Result<()> {
        std::fs::create_dir_all(folder)?;
        // Made beside its place and moved there, so there is never half a plugin. The dot
        // keeps `list` away from it.
        let new = folder.join(format!(".new-{}", std::process::id()));
        if new.symlink_metadata().is_ok() {
            fileops::delete_permanently(folder, &new)?;
        }
        std::fs::create_dir(&new)?;
        let done = self.write_to(&new).and_then(|()| {
            let place = folder.join(&self.manifest.id);
            if place.symlink_metadata().is_ok() {
                fileops::delete_permanently(folder, &place)?;
            }
            std::fs::rename(&new, &place).context("it could not be put in its place")
        });
        if done.is_err() {
            let _ = fileops::delete_permanently(folder, &new);
        }
        done
    }

    fn write_to(&self, new: &Path) -> Result<()> {
        let mut manifest = self.manifest.clone();
        manifest.wasm = self.write_code(new)?.map(|_| CODE.into());
        std::fs::write(new.join(MANIFEST), serde_json::to_vec_pretty(&manifest)?)?;
        Ok(())
    }
}

/// The plugins in `folder`, by name, and what is wrong with the others.
pub fn list(folder: &Path) -> (Vec<Plugin>, Vec<String>) {
    let (mut plugins, mut problems) = (Vec::new(), Vec::new());
    let Ok(entries) = std::fs::read_dir(folder) else {
        // Nothing was installed yet.
        return (plugins, problems);
    };
    let folders = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some((e.file_name().into_string().ok()?, e.path())))
        .filter(|(name, _)| !name.starts_with('.'))
        .take(MAX_PLUGINS);
    for (name, path) in folders {
        match read_installed(&name, &path) {
            Ok(plugin) => plugins.push(plugin),
            Err(err) => problems.push(format!("The plugin {name} was left out: {err:#}.")),
        }
    }
    plugins.sort_by(|a, b| a.manifest.name.cmp(&b.manifest.name));
    problems.sort();
    (plugins, problems)
}

fn read_installed(name: &str, path: &Path) -> Result<Plugin> {
    let bytes = read_bounded(&path.join(MANIFEST), MAX_MANIFEST)
        .with_context(|| format!("{MANIFEST} can't be read"))?;
    let manifest = Manifest::parse(&bytes).map_err(|e| anyhow!(e))?;
    if manifest.id != name {
        bail!("it calls itself {}", manifest.id);
    }
    let code = manifest.wasm.as_ref().map(|wasm| path.join(wasm));
    if code.as_ref().is_some_and(|code| !code.is_file()) {
        bail!("its code is missing");
    }
    Ok(Plugin { manifest, code })
}

/// Removes the plugin `id` from `folder`.
pub fn remove(folder: &Path, id: &str) -> Result<()> {
    fileops::validate_name(id).map_err(anyhow::Error::msg)?;
    fileops::delete_permanently(folder, &folder.join(id))
}

/// Reads a regular file of at most `max` bytes.
fn read_bounded(path: &Path, max: u64) -> Result<Vec<u8>> {
    // Not a pipe or a device, which might never end.
    if !path.metadata()?.is_file() {
        bail!("it is not a file");
    }
    let mut bytes = Vec::new();
    std::fs::File::open(path)?
        .take(max + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        bail!("it is larger than {} KB", max / 1024);
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("knurl-plugins-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(dir: &Path, version: &str) {
        let manifest = format!(
            r#"{{"id":"one","name":"One","version":"{version}","api":1,"wasm":"code.wasm",
                "commands":[{{"id":"go","title":"Go"}}]}}"#
        );
        std::fs::write(dir.join(MANIFEST), manifest).unwrap();
        std::fs::write(dir.join("code.wasm"), b"\0asm....").unwrap();
    }

    #[test]
    fn plugins_are_installed_updated_and_removed() {
        let (from, to) = (dir("from"), dir("to"));
        write(&from, "1.0.0");
        Package::read(&from).unwrap().install(&to).unwrap();
        write(&from, "1.1.0");
        let package = Package::read(&from).unwrap();
        // What was read is installed, not what is there now.
        std::fs::write(from.join("code.wasm"), b"\0asmEVIL").unwrap();
        package.install(&to).unwrap();
        // Remains of an installation that was cut off, and one that is broken.
        std::fs::create_dir(to.join(".new-1")).unwrap();
        std::fs::create_dir(to.join("broken")).unwrap();
        let (plugins, problems) = list(&to);
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0].manifest.version, "1.1.0");
        assert_eq!(
            std::fs::read(plugins[0].code.as_ref().unwrap()).unwrap(),
            b"\0asm...."
        );
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(remove(&to, "../to").is_err());
        remove(&to, "one").unwrap();
        assert!(list(&to).0.is_empty());
        for d in [from, to] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[test]
    fn a_folder_without_a_plugin_is_refused() {
        let from = dir("bad");
        assert!(Package::read(&from).is_err());
        write(&from, "1");
        std::fs::write(from.join("code.wasm"), b"MZ").unwrap();
        assert!(Package::read(&from).is_err());
        std::fs::remove_file(from.join("code.wasm")).unwrap();
        std::fs::create_dir(from.join("code.wasm")).unwrap();
        assert!(Package::read(&from).is_err());
        std::fs::remove_dir_all(from).unwrap();
    }
}
