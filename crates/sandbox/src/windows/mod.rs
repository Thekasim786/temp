//! Sets the account up, removes it, and runs commands as it.

use std::fmt;
use std::path::{Path, PathBuf};

use secrets::{Secret, Secrets};

pub use run::{run, run_with};

use crate::{Failure, Step, account_name};

mod access;
mod desktop;
mod elevate;
pub mod inside;
mod network;
mod project;
mod run;
mod sys;
mod tools;
mod user;

/// Where the account's password is in the user's credential store.
pub(crate) const PASSWORD: &str = "sandbox:password";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    SetUp,
    Remove,
}

impl Change {
    /// The word that tells the part with administrator rights what to do.
    fn word(self) -> &'static str {
        match self {
            Change::SetUp => "apply-setup",
            Change::Remove => "apply-remove",
        }
    }

    pub fn from_word(word: &str) -> Option<Self> {
        [Change::SetUp, Change::Remove]
            .into_iter()
            .find(|c| c.word() == word)
    }

    /// What the administrator is about to agree to.
    pub fn explain(self, account: &str) -> String {
        match self {
            Change::SetUp => format!(
                "This changes Windows as follows:\n\
                 - It creates the local account \"{account}\", without administrator rights. Its\n  \
                   random password is kept in your Windows Credential Manager.\n\
                 - The account is hidden from the sign-in screen, and can't be used over the\n  \
                   network, by remote desktop, by services or by scheduled tasks.\n\
                 - Six network filters block all connections of that account. They change\n  \
                   nothing for you or for other accounts.\n\
                 \"knurl-sandbox remove\" undoes all of it."
            ),
            Change::Remove => format!(
                "This removes the local account \"{account}\" with its folder, its password and\n\
                 its network filters."
            ),
        }
    }
}

pub struct Status {
    account: String,
    state: user::State,
    password: bool,
}

impl Status {
    pub fn is_ready(&self) -> bool {
        self.state == user::State::Enabled && self.password
    }
}

impl fmt::Display for Status {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let account = &self.account;
        match self.state {
            user::State::Missing => write!(f, "The sandbox is not set up."),
            user::State::Foreign => write!(
                f,
                "An account called \"{account}\" exists that Knurl did not make."
            ),
            user::State::Disabled => write!(f, "The setup of \"{account}\" was not finished."),
            user::State::Enabled if !self.password => {
                write!(
                    f,
                    "The password of \"{account}\" is missing: set it up again."
                )
            }
            user::State::Enabled => write!(f, "The sandbox account \"{account}\" is set up."),
        }
    }
}

/// The name of this user's sandbox account, whether it exists or not.
pub fn account() -> Result<String, Failure> {
    let sid = sys::current_user().map_err(|e| Failure::new(Step::Identity, e))?;
    Ok(account_name(&sid))
}

pub fn status() -> Result<Status, Failure> {
    let account = account()?;
    let state = user::state(&account).map_err(|e| Failure::new(Step::Account, e))?;
    let password = Secrets::open()
        .and_then(|s| s.get(PASSWORD))
        .map_err(|_| Failure::new(Step::Password, 0))?
        .is_some();
    Ok(Status {
        account,
        state,
        password,
    })
}

/// Runs this program again with administrator rights, which Windows asks the user for, and
/// waits until it has made `change`.
pub fn ask_administrator(change: Change) -> Result<(), String> {
    let sid = sys::current_user().map_err(|e| Failure::new(Step::Identity, e).to_string())?;
    if change == Change::Remove
        && let Ok(account) = sys::Sid::of_account(&account_name(&sid))
    {
        // As the user, whose folders they are. If nobody agrees below, the next command
        // opens its project again; folders of programs stay closed.
        project::close_all(&turn()?, &account_name(&sid), &account);
    }
    match elevate::run(&[change.word(), &sid]) {
        Ok(0) => Ok(()),
        Ok(code) => Err(match Failure::from_exit_code(code) {
            Some(failure) => failure.to_string(),
            None => format!("the part with administrator rights ended with {code:#x}"),
        }),
        Err(elevate::Error::Declined) => {
            Err("no administrator agreed, so nothing was changed".into())
        }
        Err(elevate::Error::Failed(code)) => Err(Failure::new(Step::Elevation, code).to_string()),
    }
}

/// Makes `change`. Needs administrator rights. `for_user` is who asked: with the password
/// of another administrator this would run as that person, and keep the password with them.
pub fn apply(change: Change, for_user: &str) -> Result<(), Failure> {
    let sid = sys::current_user().map_err(|e| Failure::new(Step::Identity, e))?;
    if sid != for_user {
        return Err(Failure::new(Step::Identity, 0));
    }
    let account = account_name(&sid);
    let state = user::state(&account).map_err(|e| Failure::new(Step::Account, e))?;
    if state == user::State::Foreign {
        return Err(Failure::new(Step::Account, sys::ALREADY_EXISTS));
    }
    match change {
        Change::SetUp => set_up(&account).inspect_err(|_| {
            // Half a sandbox is none. The first error is the one to report.
            let _ = remove(&account);
        }),
        Change::Remove => remove(&account),
    }
}

fn set_up(account: &str) -> Result<(), Failure> {
    let at = |step| move |code| Failure::new(step, code);
    let password = user::random_password().map_err(at(Step::Password))?;
    // Turned off until everything that confines it is in place.
    user::create_disabled(account, &password).map_err(at(Step::Account))?;
    let sid = sys::Sid::of_account(account).map_err(at(Step::Account))?;
    user::join_users(&sid).map_err(at(Step::Group))?;
    user::limit_logons(&sid).map_err(at(Step::LogonRights))?;
    user::hide(account).map_err(at(Step::SignInScreen))?;
    network::block(account, &sid).map_err(at(Step::Network))?;
    let secret = Secret::new(&password).map_err(|_| Failure::new(Step::Password, 0))?;
    Secrets::open()
        .and_then(|s| s.set(PASSWORD, &secret))
        .map_err(|_| Failure::new(Step::Password, 0))?;
    user::enable(account).map_err(at(Step::Enable))
}

/// Removes as much as it can, also of a setup that broke off, and reports the first problem.
/// The filters go last: the account must not outlive them.
fn remove(account: &str) -> Result<(), Failure> {
    let mut problems = Vec::new();
    let mut note = |step, result: Result<(), u32>| {
        if let Err(code) = result {
            problems.push(Failure::new(step, code));
        }
    };
    let exists = user::state(account) != Ok(user::State::Missing);
    if exists {
        if let Ok(sid) = sys::Sid::of_account(account) {
            note(Step::Profile, user::delete_profile(&sid));
            note(Step::LogonRights, user::forget_logon_rights(&sid));
        }
        note(Step::SignInScreen, user::unhide(account));
        note(Step::Account, user::delete(account));
    }
    if user::state(account) == Ok(user::State::Missing) {
        note(Step::Network, network::unblock(account));
        let forgotten = Secrets::open().and_then(|s| s.delete(PASSWORD));
        note(Step::Password, forgotten.map(drop).map_err(|_| 0));
    }
    problems.first().map_or(Ok(()), |first| Err(*first))
}

/// The right to change what is open, which no command may be using.
fn turn() -> Result<project::Turn, String> {
    project::Turn::take()?
        .ok_or_else(|| "A command is running in the sandbox. Try again when it has ended.".into())
}

fn account_sid() -> Result<sys::Sid, String> {
    let failed = |code| Failure::new(Step::Account, code).to_string();
    sys::Sid::of_account(&account().map_err(|e| e.to_string())?).map_err(failed)
}

/// Lets all commands read the folder of a program that is installed for this user only.
/// Only the user may decide that: what commands read, they can show to the model. Slow for
/// a folder with many files. The folder as it is kept.
pub fn allow_reading(folder: &Path) -> Result<PathBuf, String> {
    is_set_up()?;
    tools::allow(&turn()?, &account_sid()?, folder)
}

/// Takes back [`allow_reading`].
pub fn forbid_reading(folder: &Path) -> Result<(), String> {
    tools::forbid(&turn()?, &account_sid()?, folder)
}

/// The folders that [`allow_reading`] opened.
pub fn readable() -> Vec<PathBuf> {
    project::data().map_or_else(|_| Vec::new(), |dir| tools::listed(&dir))
}

pub fn ready() -> Result<(), String> {
    run::helper()?;
    is_set_up()
}

fn is_set_up() -> Result<(), String> {
    let status = status().map_err(|e| e.to_string())?;
    if status.is_ready() {
        Ok(())
    } else {
        Err(status.to_string())
    }
}
