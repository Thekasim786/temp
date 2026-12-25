//! The address of an extension's pages, and which files it leads to.
//!
//! Every extension has an address of its own, so a page has nothing in common with those of
//! others. The names end in `.invalid`, which never belongs to anyone (RFC 6761): what is not
//! answered here leads nowhere.

use std::path::{Component, Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// Before the path of a file in an address.
pub const FILES: &str = "/file/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    host: String,
}

/// What an address stands for.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Target {
    /// The page itself: with this number, so that new content is a new address.
    Document(u32),
    File(PathBuf),
    /// Nothing on this site.
    Nothing,
    Elsewhere,
}

impl Site {
    /// The one of `extension`. Those with full access and those with limits have different
    /// ones, as they have different folders.
    pub fn new(extension: &str, full: bool) -> Self {
        let digest = Sha256::digest(format!("{extension}\0{full}"));
        let name: String = digest[..10].iter().map(|b| format!("{b:02x}")).collect();
        Self {
            host: format!("page-{name}.knurl.invalid"),
        }
    }

    /// What content security policies call it.
    pub fn origin(&self) -> String {
        format!("https://{}", self.host)
    }

    pub(crate) fn document(&self, number: u32) -> String {
        format!("https://{}/{number}", self.host)
    }

    pub(crate) fn target(&self, address: &str) -> Target {
        let Some(rest) = address.strip_prefix("https://") else {
            return Target::Elsewhere;
        };
        let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let (host, rest) = rest.split_at(end);
        if !host.eq_ignore_ascii_case(&self.host) {
            return Target::Elsewhere;
        }
        let path = rest.split(['?', '#']).next().unwrap_or_default();
        if let Some(file) = path.strip_prefix(FILES) {
            return match decode(file) {
                Some(file) if !file.is_empty() => Target::File(PathBuf::from(file)),
                _ => Target::Nothing,
            };
        }
        match path.strip_prefix('/').map(str::parse) {
            Some(Ok(number)) => Target::Document(number),
            _ => Target::Nothing,
        }
    }
}

/// `%41` as `A`.
fn decode(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.bytes();
    while let Some(byte) = rest.next() {
        bytes.push(match byte {
            b'%' => {
                let mut digit = || char::from(rest.next()?).to_digit(16);
                (digit()? * 16 + digit()?) as u8
            }
            other => other,
        });
    }
    String::from_utf8(bytes).ok()
}

/// The folders whose files a page may show.
#[derive(Clone, Debug, Default)]
pub(crate) struct Roots {
    /// As they were named, and as they are on the disk.
    folders: Vec<(PathBuf, PathBuf)>,
    /// Named ones that were not on the disk: they may be soon.
    missing: Vec<PathBuf>,
}

impl Roots {
    /// Those of `folders` that are inside `within`. Disk I/O.
    pub fn new(folders: &[PathBuf], within: &[PathBuf]) -> Self {
        let real: Vec<_> = within
            .iter()
            .filter_map(|w| w.canonicalize().ok())
            .collect();
        // By name first: one outside is not even looked at, as in `find`.
        let named = |folder: &&PathBuf| {
            is_plain(folder) && within.iter().any(|within| starts_with(folder, within))
        };
        let mut missing = Vec::new();
        let folders = folders.iter().filter(named).filter_map(|folder| {
            let Ok(there) = folder.canonicalize() else {
                missing.push(folder.clone());
                return None;
            };
            let inside = real.iter().any(|within| there.starts_with(within));
            inside.then(|| (folder.clone(), there))
        });
        Self {
            folders: folders.collect(),
            missing,
        }
    }

    /// Whether `path` is in a folder that was not there when these were looked at, so that
    /// looking again may find it.
    pub fn may_have_come(&self, path: &Path) -> bool {
        (self.missing.iter()).any(|folder| starts_with(path, folder))
    }

    /// Whether `real`, a path with every link followed, is inside the folders.
    pub fn holds(&self, real: &Path) -> bool {
        (self.folders.iter()).any(|(_, folder)| real.starts_with(folder))
    }

    /// Where the file at `path` really is, if that is inside the folders. A path outside is
    /// not even looked at: on Windows that alone can send the user's name to another
    /// computer (`\\host\share`). Disk I/O.
    pub fn find(&self, path: &Path) -> Option<PathBuf> {
        if !is_plain(path) || !(self.folders.iter()).any(|(named, _)| starts_with(path, named)) {
            return None;
        }
        // Links followed.
        let real = path.canonicalize().ok()?;
        (self.holds(&real) && real.is_file()).then_some(real)
    }
}

/// Whether a path is what it says: no way up in it.
fn is_plain(path: &Path) -> bool {
    path.is_absolute()
        && path.components().all(|part| match part {
            Component::ParentDir | Component::CurDir => false,
            // `file.txt:hidden`: another part of the file, or a device.
            Component::Normal(name) => !name.to_string_lossy().contains([':', '\0']),
            _ => true,
        })
}

fn starts_with(path: &Path, folder: &Path) -> bool {
    if !cfg!(windows) {
        return path.starts_with(folder);
    }
    // "C:" and "c:" are one disk, and so are names in other cases.
    let mut parts = path.components();
    folder.components().all(|part| {
        parts.next().is_some_and(|own| {
            let lower = |c: Component| c.as_os_str().to_string_lossy().to_lowercase();
            lower(own) == lower(part)
        })
    })
}

/// What a file is, by its name. Never guessed from its content.
pub(crate) fn kind_of(path: &Path) -> &'static str {
    let end = path.extension().unwrap_or_default().to_string_lossy();
    match end.to_ascii_lowercase().as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json; charset=utf-8",
        "txt" | "md" => "text/plain; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "bmp" => "image/bmp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_extension_has_an_address_of_its_own() {
        let site = Site::new("a.b", false);
        assert_eq!(site, Site::new("a.b", false));
        assert_ne!(site, Site::new("a.c", false));
        assert_ne!(site, Site::new("a.b", true));
        assert!(site.origin().ends_with(".knurl.invalid"));
    }

    #[test]
    fn addresses_are_read() {
        let site = Site::new("a.b", false);
        let at = |rest: &str| site.target(&format!("{}{rest}", site.origin()));
        assert_eq!(at("/7"), Target::Document(7));
        assert_eq!(at("/7?a#b"), Target::Document(7));
        assert_eq!(
            at("/file/c%3A/a%20b/%C3%A9.js?v=1"),
            Target::File("c:/a b/\u{e9}.js".into())
        );
        for nothing in [
            "",
            "/",
            "/favicon.ico",
            "/file/",
            "/file/%zz",
            "/file/%ff",
            "/-1",
        ] {
            assert_eq!(at(nothing), Target::Nothing, "{nothing}");
        }
        assert_eq!(at(".evil.com/7"), Target::Elsewhere);
        assert_eq!(at(":81/7"), Target::Elsewhere);
        for elsewhere in ["https://a.b/7", "file:///c:/a", "http://x", "data:,x"] {
            assert_eq!(site.target(elsewhere), Target::Elsewhere, "{elsewhere}");
        }
        let other = Site::new("a.c", false);
        assert_eq!(site.target(&other.document(1)), Target::Elsewhere);
    }

    #[test]
    fn only_files_inside_the_folders_are_found() {
        let dir = std::env::temp_dir().join(format!("knurl-pages-{}", std::process::id()));
        std::fs::remove_dir_all(&dir).ok();
        for file in ["in/a.js", "in/sub/b.css", "inside/c.js", "out.txt"] {
            let file = dir.join(file);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "x").unwrap();
        }
        let roots = Roots::new(
            &[dir.join("in"), "relative".into(), dir.join("gone")],
            std::slice::from_ref(&dir),
        );
        // A page gets no folder beyond what it may have at most.
        let all = |within: PathBuf| Roots::new(std::slice::from_ref(&dir), &[within]);
        assert!(all(dir.join("in")).folders.is_empty());
        assert_eq!(all(dir.clone()).folders.len(), 1);
        let found = |path: &str| roots.find(&dir.join(path)).is_some();
        assert!(found("in/a.js") && found("in/sub/b.css"));
        for bad in [
            "in",
            "in/none.js",
            "in/../out.txt",
            "in/sub/../../out.txt",
            "inside/c.js",
            "out.txt",
            "in/a.js:stream",
        ] {
            assert!(!found(bad), "{bad}");
        }
        assert!(roots.find(Path::new("in/a.js")).is_none());
        assert!(roots.find(Path::new(r"\\127.0.0.1\share\a.js")).is_none());
        // A folder made later is found when looked at again; one outside never is.
        let late = dir.join("gone/late.js");
        assert!(roots.may_have_come(&late) && !roots.may_have_come(&dir.join("in/none.js")));
        assert!(!roots.may_have_come(Path::new("relative/a.js")));
        std::fs::create_dir_all(dir.join("gone")).unwrap();
        std::fs::write(&late, "x").unwrap();
        let again = Roots::new(
            &[dir.join("in"), "relative".into(), dir.join("gone")],
            std::slice::from_ref(&dir),
        );
        assert!(again.find(&late).is_some() && !again.may_have_come(&late));
        #[cfg(windows)]
        {
            let upper = dir.join("in/a.js").to_string_lossy().to_uppercase();
            assert!(roots.find(Path::new(&upper)).is_some());
            // A folder that leads out: junctions need no rights.
            let link = dir.join("in").join("link");
            let made = std::process::Command::new("cmd")
                .args(["/c", "mklink", "/J"])
                .args([&link, &dir.join("inside")])
                .output()
                .unwrap();
            assert!(made.status.success());
            assert!(link.join("c.js").is_file() && !found("in/link/c.js"));
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("out.txt"), dir.join("in/link.js")).unwrap();
            assert!(!found("in/link.js"));
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn kinds_go_by_the_name() {
        assert_eq!(
            kind_of(Path::new("a/B.JS")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(kind_of(Path::new("a")), "application/octet-stream");
    }
}
