//! Cloning a repository from an address the user typed or pasted.
//!
//! The address is outside input: git also understands ones that run a program
//! (`ext::sh -c ...`) or start with a dash (an option). Only https and ssh addresses
//! are accepted, taken apart here first, and git is told to refuse any other
//! transport, also when the server redirects.

use std::path::{Path, PathBuf};
use std::time::Duration;

use url::Url;

use crate::command::{Cancel, Git, GitError, Request};

/// Large repositories on slow lines take long; the user can cancel at any time.
const CLONE_TIMEOUT: Duration = Duration::from_secs(4 * 60 * 60);
const MAX_ADDRESS_LEN: usize = 2_000;
/// Longest name of a phase shown ("Receiving objects").
const MAX_PHASE_LEN: usize = 40;

/// Where to clone from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    address: String,
    /// The folder the repository gets by default, valid as a name on every system.
    pub name: String,
}

impl Source {
    /// Reads what the user typed: an https or ssh address, `git@host:path`, or
    /// `owner/name` for GitHub. Errors are worded for the user.
    pub fn parse(text: &str) -> Result<Self, String> {
        const WANTED: &str = "Type an https or ssh address, or owner/name for GitHub.";
        // People paste the whole command.
        let text = text.trim();
        let text = text.strip_prefix("git clone ").unwrap_or(text).trim();
        if text.is_empty() {
            return Err(WANTED.into());
        }
        if text.len() > MAX_ADDRESS_LEN
            || text.starts_with('-')
            || text.contains(|c: char| c.is_control() || c.is_whitespace())
        {
            return Err(format!("That is not a repository address. {WANTED}"));
        }
        if let Some((scheme, _)) = text.split_once("://") {
            let url = Url::parse(text).map_err(|e| format!("That address is not valid: {e}."))?;
            match url.scheme() {
                "https" | "ssh" => {}
                "http" | "git" => {
                    return Err(format!(
                        "{scheme} addresses are not encrypted, so what arrives could have been changed on the way. Use the https or ssh one."
                    ));
                }
                _ => return Err(format!("{scheme} addresses are not supported. {WANTED}")),
            }
            if url.password().is_some() {
                return Err(
                    "Leave the password or token out of the address: git would save it unprotected in the repository. Git asks for it, or uses its credential helper."
                        .into(),
                );
            }
            if !url.host_str().is_some_and(valid_host) || !valid_user(url.username()) {
                return Err(format!("That address has no usable server name. {WANTED}"));
            }
            return Self::new(url.as_str(), url.path());
        }
        if let Some((server, path)) = text.split_once(':') {
            // git@host:path, the short form of ssh.
            let (user, host) = server.split_once('@').unwrap_or(("", server));
            // One letter is a Windows drive; "::" names a helper program.
            if host.len() < 2 || path.starts_with(':') || !valid_host(host) || !valid_user(user) {
                return Err(format!("That is not a repository address. {WANTED}"));
            }
            return Self::new(text, path);
        }
        let mut parts = text.split('/');
        match (parts.next(), parts.next(), parts.next()) {
            (Some(owner), Some(name), None) if github_name(owner) && github_name(name) => {
                Self::new(&format!("https://github.com/{owner}/{name}"), name)
            }
            _ => Err(format!("That is not a repository address. {WANTED}")),
        }
    }

    fn new(address: &str, path: &str) -> Result<Self, String> {
        let name = path.trim_end_matches('/').rsplit('/').next().unwrap_or("");
        let name = name.strip_suffix(".git").unwrap_or(name);
        fileops::validate_name(name)
            .map_err(|e| format!("The address does not end in a usable repository name: {e}"))?;
        Ok(Self {
            address: address.to_owned(),
            name: name.to_owned(),
        })
    }
}

/// Letters, digits, dots and dashes, not starting with a dash (ssh would take that
/// for an option).
fn valid_host(host: &str) -> bool {
    let address = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    if let Some(v6) = address {
        return v6
            .chars()
            .all(|c| c.is_ascii_hexdigit() || c == ':' || c == '.');
    }
    !host.is_empty()
        && !host.starts_with('-')
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

fn valid_user(user: &str) -> bool {
    !user.starts_with('-')
        && user
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+'))
}

fn github_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with(['-', '.'])
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Clones `source` into a new folder in `parent`, and returns that folder. `progress`
/// is told what git is doing ("Receiving objects 45%").
///
/// The repository appears under its name only when it is complete; until then it has a
/// name that says so. Submodules are not cloned: their addresses are the repository's
/// choice, not the user's.
pub fn clone(
    git: &Git,
    source: &Source,
    parent: &Path,
    cancel: &Cancel,
    progress: &dyn Fn(&str),
) -> Result<PathBuf, GitError> {
    let failed = |message: String| GitError::Failed {
        code: None,
        message,
    };
    let target = parent.join(&source.name);
    let taken = || failed(format!("{} already exists.", target.display()));
    if target.symlink_metadata().is_ok() {
        return Err(taken());
    }
    let partial = parent.join(format!("{}.cloning-{}", source.name, std::process::id()));
    // Made here, so what is removed after a failure is certainly ours.
    std::fs::create_dir(&partial).map_err(|e| {
        failed(format!(
            "A folder cannot be made in {}: {e}",
            parent.display()
        ))
    })?;

    let mut req = Request::new(
        parent,
        &[
            "-c",
            "protocol.allow=never",
            "-c",
            "protocol.https.allow=always",
            "-c",
            "protocol.ssh.allow=always",
            "clone",
            "--progress",
            "--no-recurse-submodules",
            "--end-of-options",
        ],
    );
    req.args.push(source.address.as_str().into());
    req.args.push(partial.as_os_str().into());
    req.timeout = CLONE_TIMEOUT;
    req.cancel = Some(cancel);
    req.dies_with_us = true;
    let report = |line: &str| {
        if let Some(text) = phase(line) {
            progress(&text);
        }
    };
    req.progress = Some(&report);
    let result = git.run(req).map(drop).and_then(|()| {
        if target.symlink_metadata().is_ok() {
            return Err(taken());
        }
        rename(&partial, &target)
            .map_err(|e| failed(format!("The clone could not be put in place: {e}")))
    });
    match result {
        Ok(()) => Ok(target),
        Err(error) => {
            let _ = std::fs::remove_dir_all(&partial);
            Err(error)
        }
    }
}

/// Renames a folder that was just written: virus scanners hold new files open for a
/// moment, which stops that on Windows.
fn rename(from: &Path, to: &Path) -> std::io::Result<()> {
    let mut tries = 0;
    loop {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied && tries < 20 => {
                tries += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
            result => return result,
        }
    }
}

/// "Receiving objects:  45% (450/1000), 1.2 MiB" → "Receiving objects 45%". Lines the
/// server sent ("remote: ...") are not shown.
fn phase(line: &str) -> Option<String> {
    let (name, rest) = line.split_once(':')?;
    let name = name.trim();
    let percent: u8 = rest.trim_start().split_once('%')?.0.parse().ok()?;
    if name == "remote" || name.chars().count() > MAX_PHASE_LEN || percent > 100 {
        return None;
    }
    name.chars()
        .all(|c| c.is_alphabetic() || c == ' ')
        .then(|| format!("{name} {percent}%"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_read_and_named() {
        for (text, address, name) in [
            (
                "rust-lang/rust",
                "https://github.com/rust-lang/rust",
                "rust",
            ),
            (
                "  https://github.com/a/b.git ",
                "https://github.com/a/b.git",
                "b",
            ),
            (
                "git clone https://github.com/a/b/",
                "https://github.com/a/b/",
                "b",
            ),
            (
                "https://git.example.com:8443/x/y/z",
                "https://git.example.com:8443/x/y/z",
                "z",
            ),
            ("git@github.com:a/b.git", "git@github.com:a/b.git", "b"),
            ("ssh://git@host:2222/a/b", "ssh://git@host:2222/a/b", "b"),
        ] {
            let source = Source::parse(text).unwrap();
            assert_eq!(
                (source.address.as_str(), source.name.as_str()),
                (address, name)
            );
        }
    }

    #[test]
    fn dangerous_and_useless_addresses_are_refused() {
        for bad in [
            "",
            "rust",
            "a/b/c",
            "../b",
            "--upload-pack=calc/x",
            "-oProxyCommand=calc:x/y",
            "git@-oProxyCommand=calc:x/y",
            "ssh://-oProxyCommand=calc/x",
            "ssh://-l@host/x",
            "ext::sh -c calc",
            "ext::calc",
            "file:///C:/repo",
            r"C:\repo",
            "C:/repo",
            "http://example.com/a/b",
            "git://example.com/a/b",
            "https://user:token@github.com/a/b",
            "https://github.com/",
            "https://github.com/a/..",
            "https://github.com/a/con",
            "https://github.com/a/b\nfoo",
            "git@github.com:a/b:stream.git",
        ] {
            assert!(Source::parse(bad).is_err(), "{bad}");
        }
        let error = Source::parse("https://me:secret@github.com/a/b").unwrap_err();
        assert!(!error.contains("secret"));
    }

    #[test]
    fn progress_is_read_from_git_not_the_server() {
        assert_eq!(
            phase("Receiving objects:  45% (450/1000), 1.2 MiB | 3 MiB/s").as_deref(),
            Some("Receiving objects 45%")
        );
        assert_eq!(
            phase("Updating files: 100% (3/3), done.").as_deref(),
            Some("Updating files 100%")
        );
        for other in [
            "remote: Counting objects: 5% (1/20)",
            "remote: 50% off",
            "Cloning into 'x'...",
            "a<b: 5%",
            "x: 900%",
        ] {
            assert_eq!(phase(other), None, "{other}");
        }
    }

    #[test]
    fn a_failed_clone_leaves_nothing() {
        let Some(git) = Git::find() else {
            return;
        };
        let dir = std::env::temp_dir().join(format!("git-clone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("taken")).unwrap();
        let cancel = Cancel::default();
        // No such server: a reserved name, so nothing is asked over the network.
        let source = Source::parse("https://repo.invalid/a/b").unwrap();
        assert!(clone(&git, &source, &dir, &cancel, &|_| {}).is_err());
        // git itself refuses transports, however an address got past the check.
        let local = Source {
            address: dir.join("taken").display().to_string(),
            name: "copy".into(),
        };
        let Err(GitError::Failed { message, .. }) = clone(&git, &local, &dir, &cancel, &|_| {})
        else {
            panic!("a local clone was allowed");
        };
        assert!(message.contains("not allowed"), "{message}");
        let taken = Source {
            address: "https://repo.invalid/a/taken".into(),
            name: "taken".into(),
        };
        assert!(clone(&git, &taken, &dir, &cancel, &|_| {}).is_err());
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().collect();
        assert_eq!(left.len(), 1, "only the folder that was there: {left:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// `cargo test -p git -- --ignored`: clones a small public repository.
    #[test]
    #[ignore = "uses the network"]
    fn a_public_repository_is_cloned() {
        let git = Git::find().unwrap();
        let dir = std::env::temp_dir().join(format!("git-clone-net-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let seen = std::cell::RefCell::new(Vec::new());
        let source = Source::parse("octocat/Hello-World").unwrap();
        let folder = clone(&git, &source, &dir, &Cancel::default(), &|p| {
            seen.borrow_mut().push(p.to_owned())
        })
        .unwrap();
        assert!(folder.join("README").is_file());
        println!("progress: {:?}", seen.borrow());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
