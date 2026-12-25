//! What extensions keep in the operating system's credential store.
//!
//! An extension can reach only what it stored itself: the name a secret is filed under is
//! made from the extension's id, its access and its key. Which keys there are is written
//! down beside the extensions, where programs with limits can't write, so uninstalling one
//! can take its secrets along. All of this waits for the disk and the store: call it off
//! the UI thread.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use extensions::Access;
use secrets::{Secret, Secrets};
use sha2::{Digest as _, Sha256};

/// Most secrets of one extension.
const MAX_KEYS: usize = 100;
const MAX_KEY: usize = 500;
/// The store holds little under one name, so a longer value (such as a token with a
/// signature) is cut into parts.
const PART: usize = 1000;
const MAX_PARTS: usize = 16;

/// By extension, the keys it stored something under: with access before them, and how many
/// parts there are.
type Kept = BTreeMap<String, BTreeMap<String, usize>>;

/// One change at a time: the list and the store have to agree.
static CHANGING: Mutex<()> = Mutex::new(());

fn list_file(folder: &Path) -> PathBuf {
    folder.join("secrets.json")
}

fn parse_list(text: &str) -> Result<Kept> {
    if text.is_empty() {
        return Ok(Kept::new());
    }
    serde_json::from_str(text).context("the list of secrets is damaged")
}

fn read_list(folder: &Path) -> Result<Kept> {
    parse_list(&settings::read_config_file(&list_file(folder))?)
}

/// Changes the list; another window that does so waits meanwhile.
fn change_list(folder: &Path, change: impl FnOnce(&mut Kept)) -> Result<()> {
    settings::edit_config_file(&list_file(folder), |text| {
        let mut list = parse_list(text)?;
        change(&mut list);
        list.retain(|_, keys| !keys.is_empty());
        Ok(serde_json::to_string_pretty(&list)?)
    })
}

/// The key as the list has it.
fn listed(access: Access, key: &str) -> String {
    let access = match access {
        Access::Limited => "limited",
        Access::Full => "full",
    };
    format!("{access}:{key}")
}

/// The name part `part` of a secret is filed under. A hash, since keys can hold anything;
/// the lengths keep `a.b` + `c` and `a` + `b.c` apart.
fn account(id: &str, listed: &str, part: usize) -> String {
    let mut hash = Sha256::new();
    for text in [id, listed] {
        hash.update((text.len() as u64).to_le_bytes());
        hash.update(text);
    }
    let hash: String = (hash.finalize().iter().take(20))
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("extension:{hash}.{part}")
}

fn parts(value: &str) -> Result<Vec<Secret>> {
    let text = BASE64.encode(value);
    // An empty value is one, too, and the store refuses it.
    let text = if text.is_empty() { "=" } else { &text };
    ensure!(
        text.len() <= PART * MAX_PARTS,
        "the secret is too long to be stored"
    );
    (text.as_bytes().chunks(PART))
        .map(|part| Ok(Secret::new(std::str::from_utf8(part)?)?))
        .collect()
}

fn joined(parts: &[Secret]) -> Result<String> {
    let text: String = parts.iter().map(Secret::expose).collect();
    if text == "=" {
        return Ok(String::new());
    }
    let bytes = BASE64.decode(text).ok().context("the secret is damaged")?;
    String::from_utf8(bytes)
        .ok()
        .context("the secret is damaged")
}

pub(crate) fn get(folder: &Path, id: &str, access: Access, key: &str) -> Result<Option<String>> {
    let listed = listed(access, key);
    let list = read_list(folder)?;
    let Some(count) = list.get(id).and_then(|keys| keys.get(&listed)) else {
        return Ok(None);
    };
    let store = Secrets::open()?;
    let mut found = Vec::new();
    for part in 0..(*count).min(MAX_PARTS) {
        match store.get(&account(id, &listed, part))? {
            Some(secret) => found.push(secret),
            None => return Ok(None),
        }
    }
    joined(&found).map(Some)
}

/// Stores `value`, or removes what is there for `None`.
pub(crate) fn set(
    folder: &Path,
    id: &str,
    access: Access,
    key: &str,
    value: Option<&str>,
) -> Result<()> {
    ensure!(key.len() <= MAX_KEY, "the key of a secret is too long");
    let listed = listed(access, key);
    let new = value.map(parts).transpose()?.unwrap_or_default();
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let list = read_list(folder)?;
    let keys = list.get(id);
    let before = keys.and_then(|keys| keys.get(&listed)).copied();
    if value.is_some() && before.is_none() && keys.is_some_and(|keys| keys.len() >= MAX_KEYS) {
        bail!("the extension stores too many secrets");
    }
    let before = before.unwrap_or(0).min(MAX_PARTS);
    // Written down first with the most there can be: whatever happens on the way, nothing
    // is in the store that the list does not know.
    let most = before.max(new.len());
    let write = |count: usize| {
        change_list(folder, |list| {
            let keys = list.entry(id.to_owned()).or_default();
            match count {
                0 => keys.remove(&listed),
                _ => keys.insert(listed.clone(), count),
            };
        })
    };
    if most == 0 {
        return Ok(());
    }
    if most != before {
        write(most)?;
    }
    let store = Secrets::open()?;
    for (part, secret) in new.iter().enumerate() {
        store.set(&account(id, &listed, part), secret)?;
    }
    for part in new.len()..most {
        store.delete(&account(id, &listed, part))?;
    }
    if most != new.len() {
        write(new.len())?;
    }
    Ok(())
}

/// Removes everything extension `id` stored.
pub(crate) fn forget(folder: &Path, id: &str) -> Result<()> {
    let _changing = CHANGING.lock().unwrap_or_else(|e| e.into_inner());
    let list = read_list(folder)?;
    let Some(keys) = list.get(id) else {
        return Ok(());
    };
    let store = Secrets::open()?;
    for (listed, count) in keys {
        for part in 0..(*count).min(MAX_PARTS) {
            store.delete(&account(id, listed, part))?;
        }
    }
    change_list(folder, |list| {
        list.remove(id);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets_of_any_text_fit_the_store() {
        let long = "ü".repeat(3000);
        for value in ["", "plain", "with\nlines and \u{1f511}", &long] {
            let parts = parts(value).unwrap();
            assert_eq!(joined(&parts).unwrap(), value);
        }
        assert!(parts(&"x".repeat(20_000)).is_err());
    }

    #[test]
    fn every_extension_has_names_of_its_own() {
        let names = [
            account("a.b", &listed(Access::Limited, "c"), 0),
            account("a.b", &listed(Access::Limited, "c"), 1),
            account("a.b", &listed(Access::Full, "c"), 0),
            account("a", &listed(Access::Limited, "b.c"), 0),
            account("a.bl", "imited:c", 0),
        ];
        let different: std::collections::HashSet<_> = names.iter().collect();
        assert_eq!(different.len(), names.len());
        assert!(names.iter().all(|n| n.len() <= secrets::MAX_ACCOUNT_LEN));
    }

    #[test]
    fn a_damaged_list_is_an_error_and_not_forgotten() {
        let folder = tempfile_folder();
        assert!(read_list(&folder).unwrap().is_empty());
        std::fs::write(list_file(&folder), "{").unwrap();
        assert!(set(&folder, "a.b", Access::Limited, "k", Some("v")).is_err());
        assert_eq!(std::fs::read_to_string(list_file(&folder)).unwrap(), "{");
        std::fs::remove_dir_all(&folder).unwrap();
    }

    fn tempfile_folder() -> PathBuf {
        let folder = std::env::temp_dir().join(format!("knurl-secrets-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    /// Uses the real credential store. Run with `cargo test -p workbench -- --ignored`.
    #[test]
    #[ignore = "uses the credential store of this computer"]
    fn secrets_are_stored_and_forgotten() {
        let folder = tempfile_folder().join("real");
        std::fs::create_dir_all(&folder).unwrap();
        let id = "knurl-test.secrets";
        let long = "x".repeat(2500);
        for value in ["one", &long, "short"] {
            set(&folder, id, Access::Limited, "k", Some(value)).unwrap();
            let got = get(&folder, id, Access::Limited, "k").unwrap();
            assert_eq!(got.as_deref(), Some(value));
            assert_eq!(get(&folder, id, Access::Full, "k").unwrap(), None);
        }
        set(&folder, id, Access::Full, "k", Some("other")).unwrap();
        forget(&folder, id).unwrap();
        assert_eq!(get(&folder, id, Access::Full, "k").unwrap(), None);
        let store = Secrets::open().unwrap();
        let name = account(id, &listed(Access::Limited, "k"), 0);
        assert!(store.get(&name).unwrap().is_none());
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
