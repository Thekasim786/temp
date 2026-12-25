//! API keys and access tokens in the operating system's credential store: Windows
//! Credential Manager, the macOS login keychain, or the Secret Service (GNOME Keyring,
//! KWallet) on Linux and the BSDs.
//!
//! There is deliberately no fallback to a file. Where no store is available,
//! [`Secrets::open`] fails and callers fall back to asking for the secret, or to the
//! environment, without saving it.
//!
//! Every call may block, for example while the system asks the user to unlock the
//! keychain. Call this from a background thread, never the UI thread.

use std::fmt;
use std::sync::Arc;

use keyring_core::{CredentialStore, Entry, Error as StoreError};

/// The service name every secret is filed under. Renaming the application orphans
/// what was saved under the old name, so this changes only together with a migration.
const SERVICE: &str = "knurl";
/// The service of the editor's name before: a secret found only there is moved over the
/// first time it is read (old name).
const OLD_SERVICE: &str = "swiftedit"; // (old name)

/// Longest account name, in bytes.
pub const MAX_ACCOUNT_LEN: usize = 128;

/// Longest secret, in bytes. Windows keeps secrets as UTF-16 in a blob of at most
/// 2,560 bytes; API keys and OAuth tokens are far shorter than this.
pub const MAX_SECRET_LEN: usize = 1024;

/// Longest platform error message passed on, in characters.
const MAX_MESSAGE_LEN: usize = 300;

/// A secret value. It is never printed: `Debug` shows a placeholder and there is no
/// `Display`. Read it with [`Secret::expose`] at the point of use.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Checks and wraps a secret. Surrounding whitespace, a common paste accident, is
    /// removed; what is left must be visible ASCII, which every API key and access
    /// token is, and at most [`MAX_SECRET_LEN`] bytes.
    pub fn new(value: &str) -> Result<Self, Error> {
        let value = value.trim();
        if value.is_empty() {
            return Err(Error::InvalidSecret("it is empty"));
        }
        if value.len() > MAX_SECRET_LEN {
            return Err(Error::InvalidSecret("it is too long"));
        }
        if !value.bytes().all(|b| b.is_ascii_graphic()) {
            return Err(Error::InvalidSecret(
                "it may only contain visible ASCII characters",
            ));
        }
        Ok(Self(value.to_owned()))
    }

    /// The secret itself.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(hidden)")
    }
}

/// Why a secret could not be read, saved or removed. Never contains the secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// This system has no credential store, or it refused access (locked, or the
    /// user declined the prompt).
    Unavailable(String),
    /// The account name is not one this crate accepts.
    InvalidAccount,
    /// The secret is not acceptable; the reason never includes the value.
    InvalidSecret(&'static str),
    /// What is stored under this account is not a valid secret. Saving a new one, or
    /// removing it, fixes this.
    Corrupt,
    /// The credential store reported an error.
    Platform(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Unavailable(reason) => {
                write!(f, "the credential store is unavailable: {reason}")
            }
            Error::InvalidAccount => f.write_str("invalid credential account name"),
            Error::InvalidSecret(reason) => write!(f, "the secret was not accepted: {reason}"),
            Error::Corrupt => f.write_str("the saved secret is not valid; save it again"),
            Error::Platform(reason) => write!(f, "the credential store failed: {reason}"),
        }
    }
}

impl std::error::Error for Error {}

/// Converts a store error without carrying any secret bytes along: two variants
/// hold the raw stored value, and both are reported only as [`Error::Corrupt`].
fn store_error(error: StoreError) -> Error {
    match error {
        StoreError::NoStorageAccess(e) => Error::Unavailable(bounded(e.to_string())),
        StoreError::NoDefaultStore => Error::Unavailable("no credential store".to_owned()),
        StoreError::BadEncoding(_) | StoreError::BadDataFormat(..) => Error::Corrupt,
        StoreError::PlatformFailure(e) => Error::Platform(bounded(e.to_string())),
        // `NoEntry` is handled by each caller; the rest (invalid or too-long names,
        // ambiguous matches, unsupported operations) carry only names and reasons.
        other => Error::Platform(bounded(other.to_string())),
    }
}

fn bounded(message: String) -> String {
    match message.char_indices().nth(MAX_MESSAGE_LEN) {
        Some((cut, _)) => format!("{}…", &message[..cut]),
        None => message,
    }
}

/// Accepts names such as `provider:openrouter` or `github:github.com`: ASCII letters,
/// digits and `. _ - : @`, which every store can hold without escaping.
fn check_account(account: &str) -> Result<(), Error> {
    let valid = !account.is_empty()
        && account.len() <= MAX_ACCOUNT_LEN
        && account
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'@'));
    if valid {
        Ok(())
    } else {
        Err(Error::InvalidAccount)
    }
}

/// The operating system's credential store. Cheap to clone.
#[derive(Clone)]
pub struct Secrets {
    store: Arc<CredentialStore>,
}

impl fmt::Debug for Secrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Secrets").finish_non_exhaustive()
    }
}

impl Secrets {
    /// Connects to this system's credential store.
    pub fn open() -> Result<Self, Error> {
        platform_store().map(|store| Self { store })
    }

    /// The secret saved for `account`, or `None` if there is none.
    pub fn get(&self, account: &str) -> Result<Option<Secret>, Error> {
        if let Some(secret) = read(&self.entry(account)?)? {
            return Ok(Some(secret));
        }
        let old = self.entry_in(OLD_SERVICE, account)?;
        let Some(secret) = read(&old)? else {
            return Ok(None);
        };
        // Moved: the old copy goes only once the new one is saved.
        if self.set_new(account, &secret).is_ok() {
            let _ = old.delete_credential();
        }
        Ok(Some(secret))
    }

    /// Saves `secret` for `account`, replacing any earlier one.
    pub fn set(&self, account: &str, secret: &Secret) -> Result<(), Error> {
        self.set_new(account, secret)?;
        // An older one under the old name would come back if this one were deleted.
        let _ = self.entry_in(OLD_SERVICE, account)?.delete_credential();
        Ok(())
    }

    /// Removes the secret saved for `account`, also one under the old name. Returns
    /// whether there was one.
    pub fn delete(&self, account: &str) -> Result<bool, Error> {
        let mut was = false;
        for service in [SERVICE, OLD_SERVICE] {
            match self.entry_in(service, account)?.delete_credential() {
                Ok(()) => was = true,
                Err(StoreError::NoEntry) => {}
                Err(e) => return Err(store_error(e)),
            }
        }
        Ok(was)
    }

    fn set_new(&self, account: &str, secret: &Secret) -> Result<(), Error> {
        self.entry(account)?
            .set_password(secret.expose())
            .map_err(store_error)
    }

    fn entry(&self, account: &str) -> Result<Entry, Error> {
        self.entry_in(SERVICE, account)
    }

    fn entry_in(&self, service: &str, account: &str) -> Result<Entry, Error> {
        check_account(account)?;
        Entry::new_in_store(&self.store, service, account).map_err(store_error)
    }
}

#[cfg(windows)]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    let store = windows_native_keyring_store::Store::new().map_err(store_error)?;
    Ok(store)
}

#[cfg(target_os = "macos")]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    let store = apple_native_keyring_store::keychain::Store::new().map_err(store_error)?;
    Ok(store)
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    // Fails when no Secret Service is running (no D-Bus session, or no keyring
    // daemon): reported as unavailable, never replaced by something weaker.
    let store = zbus_secret_service_keyring_store::Store::new().map_err(|e| match e {
        StoreError::PlatformFailure(e) | StoreError::NoStorageAccess(e) => {
            Error::Unavailable(bounded(e.to_string()))
        }
        other => store_error(other),
    })?;
    Ok(store)
}

#[cfg(not(any(
    windows,
    target_os = "macos",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    )
)))]
fn platform_store() -> Result<Arc<CredentialStore>, Error> {
    Err(Error::Unavailable(
        "this system has no supported credential store".to_owned(),
    ))
}

/// The secret in `entry`, if there is one.
fn read(entry: &Entry) -> Result<Option<Secret>, Error> {
    match entry.get_password() {
        Ok(value) => Secret::new(&value).map(Some).map_err(|_| Error::Corrupt),
        Err(StoreError::NoEntry) => Ok(None),
        Err(e) => Err(store_error(e)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mock() -> Secrets {
        let store: Arc<CredentialStore> =
            keyring_core::mock::Store::new().expect("the mock store always opens");
        Secrets { store }
    }

    #[test]
    fn round_trip() {
        let secrets = mock();
        assert_eq!(secrets.get("provider:openrouter"), Ok(None));
        let key = Secret::new("sk-or-v1-abc").unwrap();
        secrets.set("provider:openrouter", &key).unwrap();
        assert_eq!(secrets.get("provider:openrouter"), Ok(Some(key)));

        let replaced = Secret::new("sk-or-v1-def").unwrap();
        secrets.set("provider:openrouter", &replaced).unwrap();
        assert_eq!(secrets.get("provider:openrouter"), Ok(Some(replaced)));

        assert_eq!(secrets.delete("provider:openrouter"), Ok(true));
        assert_eq!(secrets.get("provider:openrouter"), Ok(None));
        assert_eq!(secrets.delete("provider:openrouter"), Ok(false));
    }

    #[test]
    fn a_secret_under_the_old_name_is_moved_when_read() {
        let secrets = mock();
        let key = Secret::new("sk-old").unwrap();
        let old = secrets.entry_in(OLD_SERVICE, "provider:a").unwrap();
        old.set_password(key.expose()).unwrap();
        assert_eq!(secrets.get("provider:a"), Ok(Some(key.clone())));
        // Now under the new name only.
        assert_eq!(read(&secrets.entry("provider:a").unwrap()), Ok(Some(key)));
        assert_eq!(read(&old), Ok(None));
        // Deleting takes one left under the old name too, so it can't come back.
        old.set_password("sk-stale").unwrap();
        assert_eq!(secrets.delete("provider:a"), Ok(true));
        assert_eq!(secrets.get("provider:a"), Ok(None));
    }

    #[test]
    fn accounts_are_separate() {
        let secrets = mock();
        let a = Secret::new("a-key").unwrap();
        secrets.set("provider:a", &a).unwrap();
        assert_eq!(secrets.get("provider:b"), Ok(None));
        assert_eq!(secrets.get("provider:a"), Ok(Some(a)));
    }

    #[test]
    fn secrets_are_checked() {
        assert_eq!(Secret::new("  sk-1\n").unwrap().expose(), "sk-1");
        assert!(matches!(Secret::new(" \t"), Err(Error::InvalidSecret(_))));
        assert!(matches!(Secret::new("sk 1"), Err(Error::InvalidSecret(_))));
        assert!(matches!(Secret::new("sk-é"), Err(Error::InvalidSecret(_))));
        assert!(Secret::new(&"k".repeat(MAX_SECRET_LEN)).is_ok());
        assert!(matches!(
            Secret::new(&"k".repeat(MAX_SECRET_LEN + 1)),
            Err(Error::InvalidSecret(_))
        ));
    }

    #[test]
    fn accounts_are_checked() {
        let secrets = mock();
        for bad in [
            "",
            "a b",
            "a/b",
            "a\\b",
            "ä",
            &"a".repeat(MAX_ACCOUNT_LEN + 1),
        ] {
            assert_eq!(secrets.get(bad), Err(Error::InvalidAccount), "{bad:?}");
        }
        for good in ["provider:openrouter", "github:github.com", "a_b-c@d.e"] {
            assert_eq!(secrets.get(good), Ok(None), "{good:?}");
        }
    }

    #[test]
    fn secrets_are_never_printed() {
        let key = Secret::new("sk-very-secret").unwrap();
        assert!(!format!("{key:?}").contains("very"));
        let error = store_error(StoreError::BadEncoding(b"sk-very-secret\xff".to_vec()));
        assert_eq!(error, Error::Corrupt);
        assert!(!format!("{error:?} {error}").contains("very"));
    }

    #[test]
    fn messages_are_bounded() {
        let long = "x".repeat(MAX_MESSAGE_LEN * 2);
        assert_eq!(bounded(long).chars().count(), MAX_MESSAGE_LEN + 1);
        assert_eq!(bounded("short".to_owned()), "short");
    }

    /// Uses the real credential store of the machine running the tests. Run with
    /// `cargo test -p secrets -- --ignored`.
    #[test]
    #[ignore = "uses the system credential store"]
    fn system_store_round_trip() {
        let secrets = Secrets::open().expect("a credential store");
        let account = "test:secrets-crate";
        let key = Secret::new("test-value-123").unwrap();
        secrets.set(account, &key).unwrap();
        let read = secrets.get(account);
        let deleted = secrets.delete(account);
        assert_eq!(read, Ok(Some(key)));
        assert_eq!(deleted, Ok(true));
        assert_eq!(secrets.get(account), Ok(None));
    }
}
