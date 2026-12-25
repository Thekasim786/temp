//! Finding Claude Code where an editor keeps it: the Claude Code extension for VS Code
//! carries its own copy of the `claude` program, signed in with the extension's
//! account. Someone who uses only the extension can then use Claude Code here too,
//! without installing or signing in to anything else.
//!
//! Only the user's own home folder is searched, never the project.

use std::path::{Path, PathBuf};

/// Where VS Code (stable and Insiders) keeps extensions, relative to the home folder.
const EXTENSION_FOLDERS: &[&str] = &[".vscode/extensions", ".vscode-insiders/extensions"];
/// The start of the Claude Code extension's folder name; its version follows
/// (`anthropic.claude-code-2.1.353-win32-x64`).
const PREFIX: &str = "anthropic.claude-code-";
/// Entries of one extensions folder looked at, at most.
const MAX_ENTRIES: usize = 4096;

/// The program inside the newest Claude Code extension installed in VS Code, if any.
/// Reads the disk: call it off the UI thread.
pub fn find_in_vscode(home: &Path) -> Option<PathBuf> {
    let program = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let mut newest: Option<(Vec<u32>, PathBuf)> = None;
    for folder in EXTENSION_FOLDERS {
        let Ok(entries) = std::fs::read_dir(home.join(folder)) else {
            continue;
        };
        for entry in entries.take(MAX_ENTRIES).flatten() {
            let name = entry.file_name();
            let Some(version) = name
                .to_str()
                .and_then(|n| n.strip_prefix(PREFIX))
                .and_then(version)
            else {
                continue;
            };
            if newest.as_ref().is_some_and(|(v, _)| *v >= version) {
                continue;
            }
            // Older versions of the extension carried no program of their own.
            let path = entry
                .path()
                .join("resources")
                .join("native-binary")
                .join(program);
            if path.is_file() {
                newest = Some((version, path));
            }
        }
    }
    newest.map(|(_, path)| path)
}

/// The version at the start of `rest` (`2.1.353-win32-x64` gives 2, 1, 353).
fn version(rest: &str) -> Option<Vec<u32>> {
    let text = rest.split('-').next()?;
    let parts = text
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<Vec<u32>>>()?;
    (!parts.is_empty() && parts.len() <= 4).then_some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn extension(home: &Path, folder: &str, name: &str, with_program: bool) {
        let dir = home
            .join(folder)
            .join(name)
            .join("resources")
            .join("native-binary");
        std::fs::create_dir_all(&dir).unwrap();
        if with_program {
            let program = if cfg!(windows) {
                "claude.exe"
            } else {
                "claude"
            };
            std::fs::write(dir.join(program), b"").unwrap();
        }
    }

    #[test]
    fn the_newest_extension_with_a_program_is_found() {
        let home = std::env::temp_dir().join(format!("knurl-vscode-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        assert_eq!(find_in_vscode(&home), None);

        extension(
            &home,
            ".vscode/extensions",
            "anthropic.claude-code-2.1.9-win32-x64",
            true,
        );
        extension(
            &home,
            ".vscode/extensions",
            "anthropic.claude-code-2.1.10-win32-x64",
            true,
        );
        // Newer, but without a program of its own.
        extension(
            &home,
            ".vscode/extensions",
            "anthropic.claude-code-3.0.0-win32-x64",
            false,
        );
        // Not Claude Code, or not a version.
        extension(
            &home,
            ".vscode/extensions",
            "someone.claude-code-9.9.9",
            true,
        );
        extension(
            &home,
            ".vscode/extensions",
            "anthropic.claude-code-latest",
            true,
        );
        let found = find_in_vscode(&home).unwrap();
        assert!(found.to_string_lossy().contains("2.1.10"), "{found:?}");

        // Insiders counts too.
        extension(
            &home,
            ".vscode-insiders/extensions",
            "anthropic.claude-code-2.2.0-linux-x64",
            true,
        );
        let found = find_in_vscode(&home).unwrap();
        assert!(found.to_string_lossy().contains("2.2.0"), "{found:?}");
        std::fs::remove_dir_all(&home).unwrap();
    }

    #[test]
    fn versions_are_read_from_folder_names() {
        assert_eq!(version("2.1.353-win32-x64"), Some(vec![2, 1, 353]));
        assert_eq!(version("2.1.353"), Some(vec![2, 1, 353]));
        assert_eq!(version("x.1"), None);
        assert_eq!(version("1.2.3.4.5"), None);
        assert!(version("2.1.10").unwrap() > version("2.1.9").unwrap());
    }
}
