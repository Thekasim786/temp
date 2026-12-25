//! Microsoft's JavaScript debugger (js-debug, MIT licence) is not shipped with the editor.
//! When the user asks for it, one fixed release is downloaded from its GitHub releases and
//! unpacked where the debugger looks for it (see `dap::Places`).
//!
//! - **One release, checked:** the address and the SHA-256 of the package are written
//!   here. A package with any other checksum is refused before a byte of it is unpacked.
//! - **Unpacked by our own strict reader:** only plain files and folders, all inside
//!   `js-debug/`, with plain names; no links, no absolute paths, no `..`, nothing a tar
//!   file can say beyond that. Sizes and counts are bounded.
//! - **In one step:** the files are written to a folder beside the target, which then
//!   replaces the old one by a rename, so a failed download never leaves half a debugger.

use std::io::Read;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};

use crate::open_vsx::http;

/// The release downloaded.
pub const VERSION: &str = "1.151.0";
const URL: &str = "https://github.com/microsoft/vscode-js-debug/releases/download/v1.151.0/js-debug-dap-v1.151.0.tar.gz";
const SHA256: &str = "e106f4b93e28240a6d02587709c9b243b866f0fa4a2db3fc44d6e7f69bef27d4";
/// Its size, to tell the user before they agree.
pub const SIZE_TEXT: &str = "1.3 MB";

/// The folder of the package, inside the folder given to [`install`].
pub const TOP: &str = "js-debug";
/// The script the debugger starts, inside [`TOP`].
const SCRIPT: &str = "src/dapDebugServer.js";

/// Largest package downloaded, and largest unpacked.
const MAX_PACKAGE: u64 = 8 * 1024 * 1024;
const MAX_UNPACKED: u64 = 64 * 1024 * 1024;
const MAX_ENTRIES: usize = 2_000;
const MAX_PATH: usize = 240;
const BLOCK: usize = 512;

/// Downloads the release, checks it and unpacks it into `folder`, replacing an earlier
/// one. Blocks: call it off the UI thread. Gives the debugger's script.
pub fn install(folder: &Path) -> Result<PathBuf> {
    let package = download().context("js-debug could not be downloaded")?;
    check(&package)?;
    let files = unpack(&package).context("the js-debug package can't be unpacked")?;
    put_in_place(folder, &files)
}

/// Whether [`install`] put a debugger in `folder`.
pub fn is_installed(folder: &Path) -> bool {
    folder.join(TOP).join(SCRIPT).is_file()
}

fn download() -> Result<Vec<u8>> {
    let answer = http().get(URL).call().map_err(|err| match err {
        ureq::Error::StatusCode(code) => anyhow::anyhow!("GitHub answered with error {code}"),
        err => anyhow::anyhow!("GitHub can't be reached: {err}"),
    })?;
    let mut bytes = Vec::new();
    answer
        .into_body()
        .into_reader()
        // One byte more than allowed is enough to be refused.
        .take(MAX_PACKAGE + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_PACKAGE,
        "the package is too large"
    );
    Ok(bytes)
}

fn check(package: &[u8]) -> Result<()> {
    let sum: String = Sha256::digest(package)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    ensure!(
        sum == SHA256,
        "the downloaded package is not the expected one (its checksum differs), so it was not used"
    );
    Ok(())
}

/// A file or folder of the package: its path below [`TOP`]'s parent, and the bytes of a file.
#[derive(Debug, PartialEq)]
enum Entry {
    Folder(PathBuf),
    File(PathBuf, Vec<u8>),
}

/// Reads a gzip-compressed tar file of plain files and folders.
fn unpack(package: &[u8]) -> Result<Vec<Entry>> {
    let mut tar = Vec::new();
    GzDecoder::new(package)
        .take(MAX_UNPACKED + 1)
        .read_to_end(&mut tar)?;
    ensure!(tar.len() as u64 <= MAX_UNPACKED, "it is too large unpacked");
    let mut entries = Vec::new();
    let mut at = 0;
    while at + BLOCK <= tar.len() {
        let header = &tar[at..at + BLOCK];
        at += BLOCK;
        // A block of zeros ends the archive.
        if header.iter().all(|&b| b == 0) {
            return Ok(entries);
        }
        ensure!(entries.len() < MAX_ENTRIES, "it has too many files");
        ensure!(sum_is_right(header), "an entry's header is damaged");
        let size = octal(&header[124..136]).context("an entry's size can't be read")?;
        let size = usize::try_from(size).context("an entry is too large")?;
        let path = path(header)?;
        match header[156] {
            b'0' | 0 => {
                let end = at.checked_add(size).filter(|&end| end <= tar.len());
                let end = end.context("an entry is cut off")?;
                entries.push(Entry::File(path, tar[at..end].to_vec()));
                at = end.div_ceil(BLOCK) * BLOCK;
            }
            b'5' => {
                ensure!(size == 0, "a folder entry has contents");
                entries.push(Entry::Folder(path));
            }
            kind => bail!(
                "it has an entry of a kind that is not allowed ({:?})",
                char::from(kind)
            ),
        }
    }
    bail!("it ends before its end mark")
}

/// The checksum of a header: the sum of its bytes, with its own field taken as spaces.
fn sum_is_right(header: &[u8]) -> bool {
    let sum: u64 = (header.iter().enumerate())
        .map(|(i, &b)| u64::from(if (148..156).contains(&i) { b' ' } else { b }))
        .sum();
    octal(&header[148..156]) == Some(sum)
}

/// A number written in octal, ended by a zero or a space. Base-256 numbers are refused.
fn octal(field: &[u8]) -> Option<u64> {
    let digits = field
        .split(|&b| b == 0 || b == b' ')
        .find(|d| !d.is_empty())?;
    let text = std::str::from_utf8(digits).ok()?;
    u64::from_str_radix(text, 8).ok()
}

/// The entry's path, if it is a plain relative path inside [`TOP`].
fn path(header: &[u8]) -> Result<PathBuf> {
    let text = |field: &[u8]| {
        let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
        std::str::from_utf8(&field[..end]).map(str::to_owned)
    };
    let name = text(&header[0..100]).context("an entry's name is not text")?;
    let ustar = &header[257..262] == b"ustar";
    let prefix = if ustar {
        text(&header[345..500]).context("an entry's name is not text")?
    } else {
        String::new()
    };
    let full = match prefix.is_empty() {
        true => name,
        false => format!("{prefix}/{name}"),
    };
    let full = full.trim_end_matches('/');
    let plain = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && !part.ends_with(['.', ' '])
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '@' | '+'))
            && !is_reserved(part)
    };
    let parts: Vec<&str> = full.split('/').collect();
    ensure!(
        full.len() <= MAX_PATH && parts.first() == Some(&TOP) && parts.iter().all(|p| plain(p)),
        "it has an entry whose name is not allowed: {:?}",
        full.chars().take(MAX_PATH).collect::<String>()
    );
    let path = PathBuf::from_iter(&parts);
    // Said again for every system's idea of a path.
    ensure!(
        path.components().all(|c| matches!(c, Component::Normal(_))),
        "it has an entry whose name is not allowed"
    );
    Ok(path)
}

/// Names Windows keeps for devices, also with an extension.
fn is_reserved(part: &str) -> bool {
    let stem = part.split('.').next().unwrap_or(part).to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit())
}

/// Writes the entries to a new folder beside the old one, then swaps them.
fn put_in_place(folder: &Path, entries: &[Entry]) -> Result<PathBuf> {
    ensure!(
        entries
            .iter()
            .any(|e| matches!(e, Entry::File(p, _) if p == &Path::new(TOP).join(SCRIPT))),
        "the package has no {SCRIPT}"
    );
    std::fs::create_dir_all(folder)
        .with_context(|| format!("{} can't be made", folder.display()))?;
    let process = std::process::id();
    let fresh = folder.join(format!(".{TOP}-new-{process}"));
    let old = folder.join(format!(".{TOP}-old-{process}"));
    let _ = std::fs::remove_dir_all(&fresh);
    let written = (|| -> Result<()> {
        for entry in entries {
            match entry {
                Entry::Folder(path) => std::fs::create_dir_all(fresh.join(path))?,
                Entry::File(path, bytes) => {
                    let to = fresh.join(path);
                    if let Some(parent) = to.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(&to, bytes)?;
                }
            }
        }
        Ok(())
    })();
    if let Err(err) = written {
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(err.context(format!("js-debug can't be written in {}", folder.display())));
    }
    let target = folder.join(TOP);
    let had = target.exists();
    if had {
        std::fs::rename(&target, &old).with_context(|| {
            let _ = std::fs::remove_dir_all(&fresh);
            "the js-debug there now is in use; stop debugging and try again"
        })?;
    }
    if let Err(err) = std::fs::rename(fresh.join(TOP), &target) {
        // The old one goes back.
        if had {
            let _ = std::fs::rename(&old, &target);
        }
        let _ = std::fs::remove_dir_all(&fresh);
        return Err(anyhow::Error::new(err).context("js-debug can't be put in place"));
    }
    let _ = std::fs::remove_dir_all(&fresh);
    let _ = std::fs::remove_dir_all(&old);
    Ok(target.join(SCRIPT))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use std::io::Write as _;

    /// A tar header for `name`, of `kind`, with `size` bytes after it.
    fn header(name: &str, kind: u8, size: usize) -> Vec<u8> {
        let mut h = vec![0u8; BLOCK];
        h[..name.len()].copy_from_slice(name.as_bytes());
        h[100..107].copy_from_slice(b"0000644");
        h[124..135].copy_from_slice(format!("{size:011o}").as_bytes());
        h[156] = kind;
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        h
    }

    fn tar(entries: &[(&str, u8, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        for (name, kind, bytes) in entries {
            out.extend(header(name, *kind, bytes.len()));
            out.extend(*bytes);
            out.resize(out.len().div_ceil(BLOCK) * BLOCK, 0);
        }
        out.extend([0u8; BLOCK * 2]);
        let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
        gz.write_all(&out).unwrap();
        gz.finish().unwrap()
    }

    fn good() -> Vec<(&'static str, u8, &'static [u8])> {
        vec![
            ("js-debug", b'5', b""),
            ("js-debug/src", b'5', b""),
            ("js-debug/src/dapDebugServer.js", b'0', b"// server"),
            ("js-debug/README.md", b'0', b"read me"),
        ]
    }

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("knurl-js-debug-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn a_plain_package_is_unpacked_and_replaces_the_old_one() {
        let entries = unpack(&tar(&good())).unwrap();
        assert_eq!(entries.len(), 4);
        assert!(entries.contains(&Entry::File(
            PathBuf::from_iter(["js-debug", "README.md"]),
            b"read me".to_vec()
        )));
        let folder = temp("place");
        std::fs::create_dir_all(folder.join(TOP)).unwrap();
        std::fs::write(folder.join(TOP).join("stale.js"), "old").unwrap();
        let script = put_in_place(&folder, &entries).unwrap();
        assert_eq!(std::fs::read_to_string(script).unwrap(), "// server");
        assert!(is_installed(&folder));
        // Nothing of the old one, and nothing left over beside it.
        assert!(!folder.join(TOP).join("stale.js").exists());
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn anything_but_plain_files_and_folders_inside_js_debug_is_refused() {
        for (name, kind) in [
            ("js-debug/../evil.js", b'0'),
            ("/js-debug/evil.js", b'0'),
            ("js-debug\\..\\evil.js", b'0'),
            ("other/evil.js", b'0'),
            ("js-debug/C:evil.js", b'0'),
            ("js-debug/con.js", b'0'),
            ("js-debug/trailing.", b'0'),
            ("js-debug/link", b'2'),
            ("js-debug/hard", b'1'),
            ("js-debug/pax", b'x'),
            ("js-debug/device", b'3'),
        ] {
            let mut entries = good();
            entries.push((name, kind, b"x"));
            assert!(
                unpack(&tar(&entries)).is_err(),
                "{name:?} {}",
                char::from(kind)
            );
        }
    }

    #[test]
    fn a_damaged_or_cut_package_is_refused_and_never_a_crash() {
        let package = tar(&good());
        let mut plain = Vec::new();
        GzDecoder::new(&package[..])
            .read_to_end(&mut plain)
            .unwrap();
        // A changed byte in a header.
        let mut bad = plain.clone();
        bad[10] ^= 1;
        let gz = |bytes: &[u8]| {
            let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
            gz.write_all(bytes).unwrap();
            gz.finish().unwrap()
        };
        assert!(unpack(&gz(&bad)).is_err());
        // Cut in the middle of a file, or before the end mark.
        for cut in [BLOCK * 3 + 3, BLOCK * 5, plain.len() - BLOCK * 2] {
            assert!(unpack(&gz(&plain[..cut])).is_err(), "cut at {cut}");
        }
        assert!(unpack(b"not gzip").is_err());
        assert!(unpack(&[]).is_err());
    }

    #[test]
    fn only_the_package_with_the_written_checksum_is_used() {
        assert!(check(b"something else").is_err());
        let err = format!("{:#}", check(&tar(&good())).unwrap_err());
        assert!(err.contains("checksum"), "{err}");
    }

    #[test]
    fn a_package_without_the_script_is_not_put_in_place() {
        let entries = unpack(&tar(&good()[..2])).unwrap();
        let folder = temp("empty");
        assert!(put_in_place(&folder, &entries).is_err());
        assert!(!folder.join(TOP).exists());
        let _ = std::fs::remove_dir_all(folder);
    }

    /// Downloads the real release. Run by hand: it uses the network.
    #[test]
    #[ignore]
    fn the_real_release_installs() {
        let folder = temp("real");
        let script = install(&folder).unwrap();
        assert!(script.is_file());
        std::fs::remove_dir_all(folder).unwrap();
    }
}
