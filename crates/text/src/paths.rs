//! Path helpers.

use std::path::{Path, PathBuf};

/// The absolute, symlink-resolved form of `path`, as people write it.
///
/// On Windows `fs::canonicalize` returns verbatim paths (`\\?\C:\...`), which look
/// alien in the UI and confuse tools we pass them to. For ordinary drive paths the
/// prefix is dropped; UNC and device paths are left verbatim, since removing it
/// could change what they refer to. Falls back to `path` itself if it cannot be
/// resolved (for example, it does not exist yet).
pub fn normalize_path(path: &Path) -> PathBuf {
    let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    strip_verbatim(resolved)
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    let Some(s) = path.to_str() else {
        return path;
    };
    match s.strip_prefix(r"\\?\") {
        // Only `X:\...`: a drive letter, a colon, then a separator or the end.
        Some(rest)
            if rest.len() >= 2
                && rest.as_bytes()[0].is_ascii_alphabetic()
                && rest.as_bytes()[1] == b':'
                && (rest.len() == 2 || rest.as_bytes()[2] == b'\\') =>
        {
            PathBuf::from(rest)
        }
        _ => path,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verbatim_drive_paths_are_made_plain() {
        let plain = |s: &str| strip_verbatim(PathBuf::from(s));
        assert_eq!(plain(r"\\?\C:\work\a.rs"), PathBuf::from(r"C:\work\a.rs"));
        assert_eq!(
            plain(r"\\?\UNC\server\share"),
            PathBuf::from(r"\\?\UNC\server\share")
        );
        assert_eq!(
            plain(r"\\?\GLOBALROOT\x"),
            PathBuf::from(r"\\?\GLOBALROOT\x")
        );
        assert_eq!(plain("/home/a.rs"), PathBuf::from("/home/a.rs"));
    }
}
