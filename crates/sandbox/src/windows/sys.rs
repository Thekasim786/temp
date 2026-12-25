//! Small safe wrappers for what the other modules need from Windows.

use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr::{null, null_mut};

use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, LocalFree,
};
use windows_sys::Win32::Security::Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW};
use windows_sys::Win32::Security::Cryptography::{
    BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom,
};
use windows_sys::Win32::Security::{
    CreateWellKnownSid, GetLengthSid, GetTokenInformation, LookupAccountNameW, PSID, TOKEN_GROUPS,
    TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_USER, TokenLogonSid, TokenUser,
    WELL_KNOWN_SID_TYPE,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::GetUserProfileDirectoryW;

pub const ALREADY_EXISTS: u32 = ERROR_ALREADY_EXISTS;

/// `text` as Windows takes it: UTF-16 with a zero at the end.
pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn last_error() -> u32 {
    // SAFETY: no requirements.
    match unsafe { GetLastError() } {
        0 => ERROR_ACCESS_DENIED,
        code => code,
    }
}

pub fn check(code: u32) -> Result<(), u32> {
    if code == 0 { Ok(()) } else { Err(code) }
}

/// A security identifier. In 32-bit units, which is how it has to be aligned.
pub struct Sid(Vec<u32>);

impl Sid {
    /// Of a local account.
    pub fn of_account(name: &str) -> Result<Self, u32> {
        let name = wide(name);
        // The largest a SID can be is 68 bytes, the longest domain name 255 characters.
        let mut sid = vec![0u32; 17];
        let mut domain = [0u16; 256];
        let (mut sid_len, mut domain_len, mut kind) = (68, 256, 0);
        // SAFETY: the lengths are those of the buffers, and `name` ends with a zero.
        let ok = unsafe {
            LookupAccountNameW(
                null(),
                name.as_ptr(),
                sid.as_mut_ptr().cast(),
                &mut sid_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        Ok(Self(sid))
    }

    /// The mark "not for project number `slot`", made up for `account`: no user or group has
    /// it. Commands of every other project carry it, and that project's folder refuses it.
    pub fn not_for(account: &str, slot: u8) -> Self {
        // The editor's old name stays in it: folders already refuse marks made with it.
        let digest = Sha256::digest(format!("swiftedit-not-for\0{account}\0{slot}").as_bytes());
        let mut sid = vec![
            // Revision 1, five parts, authority 5: S-1-5-21-a-b-c-d.
            u32::from_le_bytes([1, 5, 0, 0]),
            u32::from_le_bytes([0, 0, 0, 5]),
            21,
        ];
        let (parts, _) = digest[..16].as_chunks::<4>();
        sid.extend(parts.iter().map(|part| u32::from_le_bytes(*part)));
        Self(sid)
    }

    /// Reads what [`Self::text`] wrote.
    pub fn parse(text: &str) -> Result<Self, u32> {
        let text = wide(text);
        let mut sid = null_mut();
        // SAFETY: `text` ends with a zero; on success `sid` is a valid SID to free.
        unsafe {
            if ConvertStringSidToSidW(text.as_ptr(), &mut sid) == 0 {
                return Err(last_error());
            }
            let copy = Self::copy(sid);
            LocalFree(sid);
            Ok(copy)
        }
    }

    pub fn well_known(kind: WELL_KNOWN_SID_TYPE) -> Result<Self, u32> {
        let mut sid = vec![0u32; 17];
        let mut len = 68;
        // SAFETY: the length is that of the buffer.
        match unsafe { CreateWellKnownSid(kind, null_mut(), sid.as_mut_ptr().cast(), &mut len) } {
            0 => Err(last_error()),
            _ => Ok(Self(sid)),
        }
    }

    /// # Safety
    /// `sid` must point to a valid SID.
    pub unsafe fn copy(sid: PSID) -> Self {
        let mut copy = vec![0u32; 17];
        // SAFETY: no SID is longer than 68 bytes, the size of `copy`.
        unsafe {
            let len = (GetLengthSid(sid) as usize).min(68);
            std::ptr::copy_nonoverlapping(sid.cast::<u8>(), copy.as_mut_ptr().cast(), len);
        }
        Self(copy)
    }

    pub fn as_ptr(&self) -> PSID {
        self.0.as_ptr() as PSID
    }

    /// Such as `S-1-5-21-…`.
    pub fn text(&self) -> Result<String, u32> {
        // SAFETY: a valid SID by construction.
        unsafe { sid_text(self.as_ptr()) }
    }
}

/// # Safety
/// `sid` must point to a valid SID.
unsafe fn sid_text(sid: PSID) -> Result<String, u32> {
    let mut text = null_mut();
    // SAFETY: `sid` is valid; on success `text` is a zero-terminated string to free.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(last_error());
        }
        let len = (0..).take_while(|&i| *text.add(i) != 0).count();
        let copy = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(copy)
    }
}

/// Fills `bytes` with random ones that nobody can guess.
pub fn random(bytes: &mut [u8]) -> Result<(), u32> {
    // SAFETY: the length is that of the buffer.
    let status = unsafe {
        BCryptGenRandom(
            null_mut(),
            bytes.as_mut_ptr(),
            bytes.len() as u32,
            BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        )
    };
    check(status as u32)
}

/// A handle that is closed when dropped.
pub struct Owned(pub HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: owned by this value, so closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// The security identifier of the user this process runs as.
pub fn current_user() -> Result<String, u32> {
    // SAFETY: the class says that a TOKEN_USER comes, whose pointer leads to a valid SID.
    unsafe {
        own_token(TokenUser, |info| {
            sid_text((*info.cast::<TOKEN_USER>()).User.Sid)
        })?
    }
}

/// The identity of the session this process was started in.
pub fn current_logon() -> Result<Sid, u32> {
    // SAFETY: the class says that TOKEN_GROUPS come, with one valid SID.
    unsafe {
        own_token(TokenLogonSid, |info| {
            Sid::copy((*info.cast::<TOKEN_GROUPS>()).Groups[0].Sid)
        })
    }
}

/// The folder in `C:\Users` of the user this process runs as, if Windows made one.
pub fn own_profile() -> Option<PathBuf> {
    let mut token = null_mut();
    // SAFETY: the pseudo handle of this process is always valid.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = Owned(token);
    let mut path = vec![0u16; 1024];
    let mut len = path.len() as u32;
    // SAFETY: the length is that of the buffer.
    if unsafe { GetUserProfileDirectoryW(token.0, path.as_mut_ptr(), &mut len) } == 0 {
        return None;
    }
    let end = path.iter().position(|c| *c == 0)?;
    Some(PathBuf::from(String::from_utf16(&path[..end]).ok()?))
}

/// Hands `read` what Windows says about the token of this process.
fn own_token<T>(
    class: TOKEN_INFORMATION_CLASS,
    read: impl FnOnce(*const c_void) -> T,
) -> Result<T, u32> {
    let mut token = null_mut();
    // SAFETY: the pseudo handle of this process is always valid.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(last_error());
    }
    let token = Owned(token);
    // The structure and the SID it points to; 8-byte units for its alignment.
    let mut buffer = [0u64; 32];
    let mut len = 0;
    // SAFETY: the length is that of the buffer.
    let ok = unsafe {
        GetTokenInformation(
            token.0,
            class,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut len,
        )
    };
    match ok {
        0 => Err(last_error()),
        _ => Ok(read(buffer.as_ptr().cast())),
    }
}
