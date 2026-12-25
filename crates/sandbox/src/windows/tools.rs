//! Folders of installed programs that the user lets commands read: programs installed for one
//! user only are otherwise closed to the sandbox account.
//!
//! Rust's compiler does not run even so. It makes a named semaphore, and the place for names
//! is that of the user's session, which stays closed: a command could take the name that a
//! program of the user looks for.

use std::fs;
use std::path::{Path, PathBuf};

use super::access::{self, Right};
use super::project::{Turn, digest, pass, plain, walk};
use super::sys::Sid;

/// Most folders that can be open for reading.
const MAX: usize = 32;

/// Files and folders that programs keep keys and passwords in. A folder with one of them is
/// not opened: a command shows the model what it reads.
const SECRET: [&str; 17] = [
    ".ssh",
    ".aws",
    ".azure",
    ".gnupg",
    ".kube",
    ".docker",
    ".env",
    ".netrc",
    "_netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "credentials",
    "credentials.toml",
    "credentials.json",
    "id_rsa",
    "id_ed25519",
];

/// What of Cargo's folder is opened. The rest holds the sign-in to registries, and settings
/// that may have one.
const CARGO: [&str; 3] = ["bin", "registry", "git"];

fn is_cargo_home(folder: &Path) -> bool {
    folder.join("bin").join("rustup.exe").is_file()
        || (folder.join("bin").join("cargo.exe").is_file() && folder.join("registry").is_dir())
}

fn is_rustup_home(folder: &Path) -> bool {
    folder.join("toolchains").is_dir() && folder.join("settings.toml").is_file()
}

/// The folders to open when the user chooses `folder`.
fn parts(folder: &Path) -> Vec<PathBuf> {
    if !is_cargo_home(folder) {
        return vec![folder.to_owned()];
    }
    let parts = CARGO.iter().map(|part| folder.join(part));
    parts.filter(|part| part.is_dir()).collect()
}

/// The first thing in `folder` that looks like a secret, the nearest to the top first.
fn secret(folder: &Path) -> Option<PathBuf> {
    let mut found = None;
    walk(folder, &mut |entry| {
        let name = entry.file_name();
        if found.is_none() && SECRET.iter().any(|s| name.eq_ignore_ascii_case(s)) {
            found = Some(entry.path());
        }
        found.is_none()
    });
    found
}

/// A note for each folder: its name is the digest of the path, its text the path.
fn notes(turn: &Turn) -> PathBuf {
    turn.dir().join("readable")
}

/// The folders the user chose, with the files that say so.
fn chosen(dir: &Path) -> Vec<(PathBuf, PathBuf)> {
    let files = fs::read_dir(dir).into_iter().flatten().flatten();
    let mut all: Vec<_> = files
        .filter_map(|file| {
            let folder = PathBuf::from(fs::read_to_string(file.path()).ok()?);
            // Only what `allow` can have written.
            (file.file_name() == *digest(&folder)).then(|| (folder, file.path()))
        })
        .collect();
    all.sort();
    all
}

fn is_open(folder: &Path, account: &Sid) -> bool {
    let parts = parts(folder);
    !parts.is_empty()
        && (parts.iter()).all(|part| access::has(part, account, Right::Read) == Ok(true))
}

/// Lets `account` read `folder` and all that is in it. Takes a moment for each file.
pub fn allow(turn: &Turn, account: &Sid, folder: &Path) -> Result<PathBuf, String> {
    let folder = plain(folder)?;
    let shown = folder.display();
    let parts = parts(&folder);
    // Its own data has the folders of runs in it, and says what is open.
    if turn.dir().starts_with(&folder) || folder.starts_with(turn.dir()) {
        return Err(format!("{shown} belongs to the sandbox itself."));
    }
    // Cargo's packages are published ones, some with an example `.env`.
    let secret = (parts == [folder.as_path()])
        .then(|| secret(&folder))
        .flatten();
    if let Some(secret) = secret {
        return Err(format!(
            "{shown} was not opened: {} may hold keys or passwords. Choose the folder of the \
             programs alone.",
            secret.display()
        ));
    }
    let dir = notes(turn);
    let note = dir.join(digest(&folder));
    if !note.exists() && chosen(&dir).len() >= MAX {
        return Err(format!(
            "{MAX} folders are open already. Close some of them first."
        ));
    }
    // First, so that it can be taken back also if this is interrupted.
    fs::create_dir_all(&dir)
        .and_then(|()| fs::write(&note, folder.to_string_lossy().as_bytes()))
        .map_err(|e| format!("The sandbox could not keep a note of {shown}: {e}."))?;
    for part in &parts {
        pass(part, account);
        if let Err(code) = access::set(part, &[(account, Right::Read)]) {
            let _ = forbid(turn, account, &folder);
            return Err(match code {
                access::NOT_SUPPORTED => {
                    format!("{shown} could not be opened: its drive has no file permissions.")
                }
                code => format!("{shown} could not be opened to the sandbox (error {code})."),
            });
        }
    }
    Ok(folder)
}

/// Takes back [`allow`]. Works for a folder that is gone too.
pub fn forbid(turn: &Turn, account: &Sid, folder: &Path) -> Result<(), String> {
    let folder = plain(folder).unwrap_or_else(|_| folder.to_owned());
    let same = |other: &Path| digest(other) == digest(&folder);
    let Some((folder, note)) = chosen(&notes(turn)).into_iter().find(|(f, _)| same(f)) else {
        return Err(format!("{} is not open to commands.", folder.display()));
    };
    // Not `parts`: what is in the folder may have changed since.
    let subfolders = CARGO.iter().map(|part| folder.join(part));
    for part in subfolders.chain([folder.clone()]) {
        if !part.is_dir() {
            continue;
        }
        access::forget(&part, &[account]).map_err(|code| {
            format!(
                "{} could not be closed to the sandbox (error {code}).",
                part.display()
            )
        })?;
    }
    // Projects that need one of these get it again with their next command.
    for above in folder.ancestors() {
        let _ = access::forget_pass(above, account);
    }
    fs::remove_file(&note).map_err(|e| format!("{} could not be deleted: {e}.", note.display()))
}

/// The folders that are open now. The way to each is opened again, since closing another
/// folder may have closed it.
pub fn open(turn: &Turn, account: &Sid) -> Vec<PathBuf> {
    let chosen = chosen(&notes(turn)).into_iter().map(|(folder, _)| folder);
    let open: Vec<_> = chosen.filter(|folder| is_open(folder, account)).collect();
    for folder in &open {
        for part in parts(folder) {
            pass(&part, account);
        }
    }
    open
}

/// The folders that the user chose, for showing them. `dir` is where the sandbox keeps its data.
pub fn listed(dir: &Path) -> Vec<PathBuf> {
    let chosen = chosen(&dir.join("readable")).into_iter();
    chosen.map(|(folder, _)| folder).collect()
}

/// What programs in `open` have to be told: they would look in the command's own home.
pub fn variables(open: &[PathBuf]) -> Vec<(String, String)> {
    let mut variables = Vec::new();
    let mut set = |name: &str, value: String| variables.push((name.to_owned(), value));
    if let Some(cargo) = open.iter().find(|folder| is_cargo_home(folder)) {
        set("CARGO_HOME", cargo.to_string_lossy().into_owned());
        // It says so at once, and does not wait for a network that is not there.
        set("CARGO_NET_OFFLINE", "true".into());
    }
    if let Some(rustup) = open.iter().find(|folder| is_rustup_home(folder)) {
        set("RUSTUP_HOME", rustup.to_string_lossy().into_owned());
    }
    variables
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn of_cargos_folder_only_the_programs_and_packages_are_opened() {
        let dir = std::env::temp_dir().join(format!("sandbox-tools-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (cargo, rustup, other) = (dir.join("cargo"), dir.join("rustup"), dir.join("other"));
        fs::create_dir_all(cargo.join("bin")).unwrap();
        fs::create_dir_all(cargo.join("registry/src")).unwrap();
        fs::write(cargo.join("bin/cargo.exe"), "").unwrap();
        fs::write(cargo.join("credentials.toml"), "token").unwrap();
        fs::create_dir_all(rustup.join("toolchains")).unwrap();
        fs::write(rustup.join("settings.toml"), "").unwrap();
        fs::create_dir_all(other.join("a/.SSH")).unwrap();

        assert_eq!(parts(&cargo), [cargo.join("bin"), cargo.join("registry")]);
        assert_eq!(parts(&other), [other.as_path()]);
        assert_eq!(secret(&other), Some(other.join("a/.SSH")));

        let names = |open: &[PathBuf]| -> Vec<String> {
            variables(open).into_iter().map(|(name, _)| name).collect()
        };
        assert!(names(std::slice::from_ref(&other)).is_empty());
        assert_eq!(
            names(&[other, rustup, cargo]),
            ["CARGO_HOME", "CARGO_NET_OFFLINE", "RUSTUP_HOME"]
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_note_that_was_not_written_here_opens_nothing() {
        let dir = std::env::temp_dir().join(format!("sandbox-notes-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let folder = Path::new(r"C:\Tools");
        fs::write(dir.join(digest(folder)), r"C:\Tools").unwrap();
        fs::write(dir.join("0123"), r"C:\Other").unwrap();
        let found: Vec<_> = chosen(&dir).into_iter().map(|(folder, _)| folder).collect();
        assert_eq!(found, [folder]);
        fs::remove_dir_all(&dir).unwrap();
    }
}
