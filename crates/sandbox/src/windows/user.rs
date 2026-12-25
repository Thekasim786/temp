//! The account itself: creating it, what it may sign in to, and deleting it.

use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_MEMBER_IN_ALIAS};
use windows_sys::Win32::NetworkManagement::NetManagement::*;
use windows_sys::Win32::Security::Authentication::Identity::{
    LSA_HANDLE, LSA_OBJECT_ATTRIBUTES, LSA_UNICODE_STRING, LsaAddAccountRights, LsaClose,
    LsaNtStatusToWinError, LsaOpenPolicy, LsaRemoveAccountRights, POLICY_CREATE_ACCOUNT,
    POLICY_LOOKUP_NAMES,
};
use windows_sys::Win32::Security::{CreateWellKnownSid, LookupAccountSidW, WinBuiltinUsersSid};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegSetValueExW,
};
use windows_sys::Win32::UI::Shell::DeleteProfileW;

use super::sys::{Sid, check, last_error, wide};

/// Marks an account as ours: one without it is never changed or deleted.
const COMMENT: &str = "Knurl: runs commands of AI agents without access to your files";
/// What accounts made before the editor was renamed say: they are ours too (old name).
const OLD_COMMENT: &str = "swiftedit: runs commands of AI agents without access to your files"; // (old name)
const FLAGS: u32 = UF_SCRIPT | UF_DONT_EXPIRE_PASSWD | UF_PASSWD_CANT_CHANGE;
/// Windows' list of accounts that the sign-in screen leaves out.
const HIDDEN: &str =
    r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon\SpecialAccounts\UserList";
/// Everything but starting a program with the password, which is what we do.
const DENIED: [&str; 4] = [
    "SeDenyNetworkLogonRight",
    "SeDenyRemoteInteractiveLogonRight",
    "SeDenyBatchLogonRight",
    "SeDenyServiceLogonRight",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Missing,
    /// It has our name but we did not make it.
    Foreign,
    Disabled,
    Enabled,
}

pub fn state(account: &str) -> Result<State, u32> {
    let account = wide(account);
    let mut info = null_mut();
    // SAFETY: `account` ends with a zero. On success `info` is a USER_INFO_1 whose strings
    // end with zeros, to be freed with NetApiBufferFree.
    unsafe {
        match NetUserGetInfo(null(), account.as_ptr(), 1, &mut info) {
            code if code == NERR_UserNotFound => return Ok(State::Missing),
            code => check(code)?,
        }
        let user = &*info.cast::<USER_INFO_1>();
        let is = |text: &str| {
            let ours = wide(text);
            !user.usri1_comment.is_null()
                && (ours.iter().enumerate()).all(|(i, c)| *user.usri1_comment.add(i) == *c)
        };
        let same = is(COMMENT) || is(OLD_COMMENT);
        let state = match (same, user.usri1_flags & UF_ACCOUNTDISABLE != 0) {
            (false, _) => State::Foreign,
            (true, true) => State::Disabled,
            (true, false) => State::Enabled,
        };
        NetApiBufferFree(info.cast());
        Ok(state)
    }
}

/// 40 letters and digits, about 238 bits, and one of each kind for password rules.
pub fn random_password() -> Result<String, u32> {
    const LETTERS: &[u8; 62] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";
    let mut password = String::from("aA1-");
    while password.len() < 44 {
        let mut bytes = [0u8; 64];
        super::sys::random(&mut bytes)?;
        // Larger ones would make some letters likelier than others.
        let fair = bytes.iter().filter(|b| **b < 248);
        password.extend(fair.map(|b| char::from(LETTERS[usize::from(b % 62)])));
    }
    password.truncate(44);
    Ok(password)
}

/// Creates the account turned off, or turns off the one there is and gives it `password`.
pub fn create_disabled(account: &str, password: &str) -> Result<(), u32> {
    let exists = state(account)? != State::Missing;
    let mut name = wide(account);
    let mut password = wide(password);
    if exists {
        set_flags(account, FLAGS | UF_ACCOUNTDISABLE)?;
        let info = USER_INFO_1003 {
            usri1003_password: password.as_mut_ptr(),
        };
        // SAFETY: the structure is the one for level 1003; its string ends with a zero.
        return check(unsafe {
            NetUserSetInfo(
                null(),
                name.as_ptr(),
                1003,
                (&raw const info).cast(),
                null_mut(),
            )
        });
    }
    let mut comment = wide(COMMENT);
    let info = USER_INFO_1 {
        usri1_name: name.as_mut_ptr(),
        usri1_password: password.as_mut_ptr(),
        usri1_password_age: 0,
        usri1_priv: USER_PRIV_USER,
        usri1_home_dir: null_mut(),
        usri1_comment: comment.as_mut_ptr(),
        usri1_flags: FLAGS | UF_ACCOUNTDISABLE,
        usri1_script_path: null_mut(),
    };
    // SAFETY: the structure is the one for level 1; its strings end with zeros.
    check(unsafe { NetUserAdd(null(), 1, (&raw const info).cast(), null_mut()) })
}

pub fn enable(account: &str) -> Result<(), u32> {
    set_flags(account, FLAGS)
}

fn set_flags(account: &str, flags: u32) -> Result<(), u32> {
    let account = wide(account);
    let info = USER_INFO_1008 {
        usri1008_flags: flags,
    };
    // SAFETY: the structure is the one for level 1008.
    check(unsafe {
        NetUserSetInfo(
            null(),
            account.as_ptr(),
            1008,
            (&raw const info).cast(),
            null_mut(),
        )
    })
}

pub fn delete(account: &str) -> Result<(), u32> {
    let account = wide(account);
    // SAFETY: `account` ends with a zero.
    check(unsafe { NetUserDel(null(), account.as_ptr()) })
}

/// Puts the account into the group of ordinary users, whose name depends on the language.
pub fn join_users(sid: &Sid) -> Result<(), u32> {
    let mut group = [0u32; 17];
    let mut group_len = 68;
    let (mut name, mut domain) = ([0u16; 256], [0u16; 256]);
    let (mut name_len, mut domain_len, mut kind) = (256, 256, 0);
    let member = LOCALGROUP_MEMBERS_INFO_0 {
        lgrmi0_sid: sid.as_ptr(),
    };
    // SAFETY: every length is that of its buffer, and `member` is the structure for level 0.
    unsafe {
        let group = group.as_mut_ptr().cast();
        if CreateWellKnownSid(WinBuiltinUsersSid, null_mut(), group, &mut group_len) == 0
            || LookupAccountSidW(
                null(),
                group,
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            ) == 0
        {
            return Err(last_error());
        }
        match NetLocalGroupAddMembers(null(), name.as_ptr(), 0, (&raw const member).cast(), 1) {
            ERROR_MEMBER_IN_ALIAS => Ok(()),
            code => check(code),
        }
    }
}

struct Policy(LSA_HANDLE);

impl Policy {
    fn open() -> Result<Self, u32> {
        let mut policy = 0;
        let access = (POLICY_CREATE_ACCOUNT | POLICY_LOOKUP_NAMES) as u32;
        // SAFETY: the attributes must be zero; `policy` receives the handle.
        let status = unsafe {
            let attributes: LSA_OBJECT_ATTRIBUTES = std::mem::zeroed();
            LsaOpenPolicy(null(), &attributes, access, &mut policy)
        };
        lsa(status)?;
        Ok(Self(policy))
    }
}

impl Drop for Policy {
    fn drop(&mut self) {
        // SAFETY: opened by `open`, closed once.
        unsafe { LsaClose(self.0) };
    }
}

fn lsa(status: i32) -> Result<(), u32> {
    // SAFETY: no requirements.
    check(unsafe { LsaNtStatusToWinError(status) })
}

pub fn limit_logons(sid: &Sid) -> Result<(), u32> {
    let mut texts = DENIED.map(wide);
    let rights = texts.each_mut().map(|text| {
        let bytes = ((text.len() - 1) * 2) as u16;
        LSA_UNICODE_STRING {
            Length: bytes,
            MaximumLength: bytes + 2,
            Buffer: text.as_mut_ptr(),
        }
    });
    let policy = Policy::open()?;
    // SAFETY: the strings outlive the call and have the lengths given.
    lsa(unsafe {
        LsaAddAccountRights(policy.0, sid.as_ptr(), rights.as_ptr(), rights.len() as u32)
    })
}

pub fn forget_logon_rights(sid: &Sid) -> Result<(), u32> {
    let policy = Policy::open()?;
    // SAFETY: with "all rights" the list is not read.
    match lsa(unsafe { LsaRemoveAccountRights(policy.0, sid.as_ptr(), true, null(), 0) }) {
        // It had none.
        Err(ERROR_FILE_NOT_FOUND) => Ok(()),
        other => other,
    }
}

fn hidden_accounts<T>(with: impl FnOnce(HKEY) -> Result<T, u32>) -> Result<T, u32> {
    let path = wide(HIDDEN);
    let mut key = null_mut();
    // SAFETY: `path` ends with a zero; `key` receives the handle, closed below.
    unsafe {
        check(RegCreateKeyExW(
            HKEY_LOCAL_MACHINE,
            path.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        ))?;
        let result = with(key);
        RegCloseKey(key);
        result
    }
}

pub fn hide(account: &str) -> Result<(), u32> {
    let (account, no) = (wide(account), 0u32.to_le_bytes());
    // SAFETY: the value is 4 bytes, as REG_DWORD says.
    hidden_accounts(|key| {
        check(unsafe { RegSetValueExW(key, account.as_ptr(), 0, REG_DWORD, no.as_ptr(), 4) })
    })
}

pub fn unhide(account: &str) -> Result<(), u32> {
    let account = wide(account);
    // SAFETY: `account` ends with a zero.
    hidden_accounts(
        |key| match unsafe { RegDeleteValueW(key, account.as_ptr()) } {
            ERROR_FILE_NOT_FOUND => Ok(()),
            code => check(code),
        },
    )
}

/// Deletes the folder in `C:\Users` that Windows makes when the account is first used.
pub fn delete_profile(sid: &Sid) -> Result<(), u32> {
    let sid = wide(&sid.text()?);
    // SAFETY: `sid` ends with a zero.
    if unsafe { DeleteProfileW(sid.as_ptr(), null(), null()) } != 0 {
        return Ok(());
    }
    match last_error() {
        // It was never used.
        ERROR_FILE_NOT_FOUND => Ok(()),
        code => Err(code),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passwords_are_long_and_different() {
        let (a, b) = (random_password().unwrap(), random_password().unwrap());
        assert_eq!(a.len(), 44);
        assert_ne!(a, b);
        assert!(secrets::Secret::new(&a).is_ok());
    }

    #[test]
    fn an_account_nobody_made_is_missing_and_others_are_foreign() {
        assert_eq!(state("se-sandbox-none"), Ok(State::Missing));
        let me = std::env::var("USERNAME").unwrap();
        // Accounts of a domain are not local ones.
        assert!(matches!(state(&me), Ok(State::Foreign | State::Missing)));
    }
}
