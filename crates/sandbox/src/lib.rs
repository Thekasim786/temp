//! The sandbox for commands of AI agents: a Windows account of its own.
//!
//! Ordinary permissions keep that account out of the user's files, and network filters
//! keep it off the network. Creating both needs an administrator, once. After that [`run`]
//! starts commands as the account, with fewer rights still: they can change one project and
//! nothing else. The design, the attacks it withstands and what stays open are in
//! `docs/architecture/AGENT_SECURITY_DESIGN.md`.

use std::fmt;

use sha2::{Digest, Sha256};

mod command;
#[cfg(windows)]
pub mod windows;

pub use command::*;

/// What was being done when something failed. The part that runs as administrator can only
/// hand back a number, so this has to fit in one with the system's error code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Step {
    /// The administrator who agreed is not the user who asked.
    Identity = 1,
    Account,
    Group,
    LogonRights,
    SignInScreen,
    Network,
    Password,
    Enable,
    Profile,
    Elevation,
}

impl Step {
    const ALL: [Step; 10] = [
        Step::Identity,
        Step::Account,
        Step::Group,
        Step::LogonRights,
        Step::SignInScreen,
        Step::Network,
        Step::Password,
        Step::Enable,
        Step::Profile,
        Step::Elevation,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Failure {
    pub step: Step,
    /// The system's error code; of longer ones the lower 16 bits.
    pub code: u32,
}

impl Failure {
    pub fn new(step: Step, code: u32) -> Self {
        Self {
            step,
            code: code & 0xffff,
        }
    }

    /// As an exit code, never 0.
    pub fn to_exit_code(self) -> u32 {
        ((self.step as u32) << 16) | self.code
    }

    /// `None` for a code that is not from here, for example of a crash.
    pub fn from_exit_code(code: u32) -> Option<Self> {
        let step = Step::ALL.into_iter().find(|s| *s as u32 == code >> 16)?;
        Some(Self::new(step, code))
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let what = match self.step {
            Step::Identity => {
                return f.write_str(
                    "another person's administrator account was used. The sandbox belongs to \
                     the user who sets it up, so that user must be an administrator",
                );
            }
            Step::Account => "the account",
            Step::Group => "the account's group",
            Step::LogonRights => "what the account may sign in to",
            Step::SignInScreen => "hiding the account from the sign-in screen",
            Step::Network => "the network filters",
            Step::Password => "keeping the account's password",
            Step::Enable => "turning the account on",
            Step::Profile => "the account's own folder",
            Step::Elevation => "asking for administrator rights",
        };
        write!(f, "{what} failed (error {})", self.code)
    }
}

impl std::error::Error for Failure {}

/// The sandbox account of the user with this security identifier. Every user of a computer
/// has their own: its password is in that user's credential store.
pub fn account_name(user_sid: &str) -> String {
    let digest = Sha256::digest(user_sid.as_bytes());
    let hash: String = digest[..4].iter().map(|b| format!("{b:02x}")).collect();
    // Windows allows 20 characters.
    format!("se-sandbox-{hash}")
}

/// A key for something of ours in the system's network filters, the same every time.
pub fn filter_key(account: &str, what: &str) -> u128 {
    // The editor's old name stays in it: a new salt would lose the filters already set.
    let digest = Sha256::digest(format!("swiftedit-sandbox\0{account}\0{what}").as_bytes());
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&digest[..16]);
    // The marks of a GUID made from a hash of our own (version 8, RFC 9562).
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    u128::from_be_bytes(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failures_survive_the_exit_code() {
        for step in Step::ALL {
            let failure = Failure::new(step, 0x8032_000a);
            assert_ne!(failure.to_exit_code(), 0);
            assert_eq!(
                Failure::from_exit_code(failure.to_exit_code()),
                Some(Failure { step, code: 10 })
            );
        }
        for other in [0, 1, 0xc000_0005, 0xffff_ffff] {
            assert_eq!(Failure::from_exit_code(other), None);
        }
    }

    #[test]
    fn account_names_fit_and_differ_by_user() {
        let one = account_name("S-1-5-21-1-2-3-1001");
        assert_eq!(one, account_name("S-1-5-21-1-2-3-1001"));
        assert_ne!(one, account_name("S-1-5-21-1-2-3-1002"));
        assert!(one.len() <= 20, "{one}");
    }

    #[test]
    fn filter_keys_differ() {
        let key = filter_key("a", "connect");
        assert_eq!(key, filter_key("a", "connect"));
        assert_ne!(key, filter_key("a", "listen"));
        assert_ne!(key, filter_key("b", "connect"));
    }
}
