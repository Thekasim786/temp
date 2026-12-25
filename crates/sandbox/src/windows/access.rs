//! Who may do what with files and folders: entries for the sandbox account, and for the marks
//! that its commands carry ([`Sid::not_for`]).
//!
//! Windows checks a command twice when it wants to change something: once as the account, and
//! once as the identities in a short list, the marks among them. An entry that refuses a mark
//! stops a command that carries it, whatever the account may do.

use std::ffi::c_void;
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::LocalFree;
use windows_sys::Win32::Security::Authorization::{
    DENY_ACCESS, EXPLICIT_ACCESS_W, GRANT_ACCESS, GetEffectiveRightsFromAclW,
    GetNamedSecurityInfoW, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, SE_KERNEL_OBJECT, SetEntriesInAclW,
    SetNamedSecurityInfoW, SetSecurityInfo, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
};
use windows_sys::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACL, DACL_SECURITY_INFORMATION, DeleteAce, EqualSid, GetAce,
    GetSecurityDescriptorControl, INHERITED_ACE, InitializeSecurityDescriptor, NO_INHERITANCE,
    OWNER_SECURITY_INFORMATION, PSID, SE_DACL_AUTO_INHERIT_REQ, SE_DACL_AUTO_INHERITED,
    SE_DACL_PROTECTED, SECURITY_DESCRIPTOR, SUB_CONTAINERS_AND_OBJECTS_INHERIT, SetFileSecurityW,
    SetSecurityDescriptorControl, SetSecurityDescriptorDacl, UNPROTECTED_DACL_SECURITY_INFORMATION,
    WinCreatorOwnerRightsSid, WinLocalSystemSid,
};

use windows_sys::Win32::System::Threading::GetCurrentProcess;

use super::sys::{Sid, check, last_error, wide};

/// Read, run, write and delete, but neither "delete anything in this folder", which would
/// go around the entries of what is in it, nor changing permissions or the owner.
const CHANGE: u32 = 0x0013_01bf;
/// Read and run.
const READ: u32 = 0x0012_00a9;
/// Every way to change a file or folder, for a "no".
const ANY_CHANGE: u32 = 0x000d_0156;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Right {
    Read,
    Change,
    /// No change, whatever the folder around it allows.
    Locked,
}

impl Right {
    fn mask(self) -> u32 {
        match self {
            Right::Read => READ,
            Right::Change => CHANGE,
            Right::Locked => ANY_CHANGE,
        }
    }
}

/// Entries that say what each of `who` may do, for [`SetEntriesInAclW`].
pub fn entries(who: &[&Sid], mask: u32, right: Right, inherit: bool) -> Vec<EXPLICIT_ACCESS_W> {
    let entry = |sid: &&Sid| EXPLICIT_ACCESS_W {
        grfAccessPermissions: mask,
        grfAccessMode: match right {
            Right::Read | Right::Change => GRANT_ACCESS,
            Right::Locked => DENY_ACCESS,
        },
        grfInheritance: match inherit {
            true => SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            false => NO_INHERITANCE,
        },
        Trustee: TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: sid.as_ptr().cast(),
        },
    };
    who.iter().map(entry).collect()
}

/// A list of entries that Windows allocated.
pub struct List(*mut ACL);

impl List {
    /// `old` (may be null: nobody) changed by `entries`.
    ///
    /// # Safety
    /// `old` must be null or a valid list, and the SIDs in `entries` still exist.
    pub unsafe fn new(old: *const ACL, entries: &[EXPLICIT_ACCESS_W]) -> Result<Self, u32> {
        let mut list = null_mut();
        // SAFETY: as the caller promises; `list` receives an allocation owned from here on.
        unsafe {
            check(SetEntriesInAclW(
                entries.len() as u32,
                entries.as_ptr(),
                old,
                &mut list,
            ))?;
        }
        Ok(Self(list))
    }

    pub fn as_ptr(&self) -> *mut ACL {
        self.0
    }
}

impl Drop for List {
    fn drop(&mut self) {
        // SAFETY: allocated by SetEntriesInAclW, freed once.
        unsafe { LocalFree(self.0.cast()) };
    }
}

/// The security information of a file or folder.
struct Info {
    memory: *mut c_void,
    owner: PSID,
    list: *mut ACL,
}

impl Info {
    fn of(path: &Path) -> Result<Self, u32> {
        let path = wide(path.to_str().ok_or(INVALID_NAME)?);
        let (mut memory, mut owner, mut list) = (null_mut(), null_mut(), null_mut());
        // SAFETY: `path` ends with a zero; the pointers lead into `memory`, freed on drop.
        check(unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | OWNER_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut list,
                null_mut(),
                &mut memory,
            )
        })?;
        Ok(Self {
            memory,
            owner,
            list,
        })
    }
}

impl Drop for Info {
    fn drop(&mut self) {
        // SAFETY: allocated by GetNamedSecurityInfoW, freed once.
        unsafe { LocalFree(self.memory) };
    }
}

/// ERROR_INVALID_NAME, for a path that is not Unicode.
const INVALID_NAME: u32 = 123;

/// Gives each of `who` the right beside it to `path`; with a folder also to all that is in it, which
/// takes a moment for each file.
pub fn set(path: &Path, who: &[(&Sid, Right)]) -> Result<(), u32> {
    let info = Info::of(path)?;
    // A file system without permissions, or a list that lets everyone do everything.
    if info.list.is_null() {
        return Err(NOT_SUPPORTED);
    }
    let inherit = path.is_dir();
    let entries: Vec<_> = (who.iter())
        .flat_map(|(sid, right)| entries(&[sid], right.mask(), *right, inherit))
        .collect();
    // SAFETY: `info` and the SIDs live until the end.
    let list = unsafe { List::new(info.list, &entries)? };
    replace(path, list.as_ptr())
}

fn replace(path: &Path, list: *const ACL) -> Result<(), u32> {
    let name = wide(path.to_str().ok_or(INVALID_NAME)?);
    // SAFETY: `name` ends with a zero, and callers pass a valid list.
    check(unsafe {
        SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            list,
            null(),
        )
    })
}

/// See that it is there and go through it, but not what is in it.
const PASS: u32 = 0x0012_00a0;

/// Lets `who` see that the folder `path` exists, and nothing more: programs look at every
/// folder above the one they work in. Changes that folder alone.
pub fn let_pass(path: &Path, who: &Sid) -> Result<(), u32> {
    let info = Info::of(path)?;
    if info.list.is_null() {
        return Ok(());
    }
    let mut rights = 0;
    let trustee = entries(&[who], PASS, Right::Read, false);
    // SAFETY: `info` and the SID live until the end.
    unsafe {
        // Counts the groups of the account too, such as "Users".
        if GetEffectiveRightsFromAclW(info.list, &trustee[0].Trustee, &mut rights) == 0
            && rights & PASS == PASS
        {
            return Ok(());
        }
        let list = List::new(info.list, &trustee)?;
        replace_here(path, &info, list.as_ptr())
    }
}

/// Takes back what [`let_pass`] gave.
pub fn forget_pass(path: &Path, who: &Sid) -> Result<(), u32> {
    let info = Info::of(path)?;
    if info.list.is_null() || !delete_entries(info.list, &[who])? {
        return Ok(());
    }
    // SAFETY: the list lives in `info`.
    unsafe { replace_here(path, &info, info.list) }
}

/// Like [`replace`], but without a walk through all that is in the folder, which for the
/// folder of a user would be long: `list` differs from the old one only in entries that are
/// not passed on.
///
/// # Safety
/// `list` must be valid.
unsafe fn replace_here(path: &Path, info: &Info, list: *const ACL) -> Result<(), u32> {
    let name = wide(path.to_str().ok_or(INVALID_NAME)?);
    // SAFETY: the descriptor is plain data that the first call fills in, and is used only
    // here; `info.memory` is the valid descriptor that Windows gave.
    unsafe {
        let (mut control, mut revision) = (0, 0);
        let mut descriptor: SECURITY_DESCRIPTOR = std::mem::zeroed();
        let descriptor = (&raw mut descriptor).cast();
        if GetSecurityDescriptorControl(info.memory, &mut control, &mut revision) == 0
            || InitializeSecurityDescriptor(descriptor, 1) == 0
            || SetSecurityDescriptorDacl(descriptor, 1, list, 0) == 0
        {
            return Err(last_error());
        }
        // Whether the folder takes entries from the one around it must stay as it is.
        let mut keep = control & (SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED);
        if keep & SE_DACL_AUTO_INHERITED != 0 {
            keep |= SE_DACL_AUTO_INHERIT_REQ;
        }
        let mask = SE_DACL_PROTECTED | SE_DACL_AUTO_INHERITED | SE_DACL_AUTO_INHERIT_REQ;
        if SetSecurityDescriptorControl(descriptor, mask, keep) == 0
            || SetFileSecurityW(name.as_ptr(), DACL_SECURITY_INFORMATION, descriptor) == 0
        {
            return Err(last_error());
        }
    }
    Ok(())
}

/// To read who may do what.
const READ_CONTROL: u32 = 0x0002_0000;

/// Leaves this process to Windows and to whoever started it, before a command runs that is
/// the same account to Windows. The account owns the process, and an owner may change who
/// may do what, unless there is an entry for "the owner" that says less.
pub fn close_this_process() -> Result<(), u32> {
    let system = Sid::well_known(WinLocalSystemSid)?;
    let owner = Sid::well_known(WinCreatorOwnerRightsSid)?;
    let mut who = entries(&[&system], 0x1000_0000, Right::Change, false);
    who.extend(entries(&[&owner], READ_CONTROL, Right::Change, false));
    // SAFETY: the SID outlives the call, and the pseudo handle is always valid.
    unsafe {
        let list = List::new(null(), &who)?;
        check(SetSecurityInfo(
            GetCurrentProcess(),
            SE_KERNEL_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            list.as_ptr(),
            null(),
        ))
    }
}

/// Takes back every right [`set`] gave `who` on `path`, and on what is in it.
pub fn forget(path: &Path, who: &[&Sid]) -> Result<(), u32> {
    let info = Info::of(path)?;
    if info.list.is_null() {
        return Ok(());
    }
    match delete_entries(info.list, who)? {
        true => replace(path, info.list),
        false => Ok(()),
    }
}

/// Deletes the entries for `who` that `list` has itself; whether there were any. `list` must
/// be a valid one of ours.
fn delete_entries(list: *mut ACL, who: &[&Sid]) -> Result<bool, u32> {
    let mut changed = false;
    // SAFETY: as the callers promise; see `has` for the entries.
    unsafe {
        for i in (0..u32::from((*list).AceCount)).rev() {
            let mut entry = null_mut();
            if GetAce(list, i, &mut entry) == 0 {
                return Err(last_error());
            }
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            // Allowed or denied, and not from the folder around it.
            let own = (*entry).Header.AceType <= 1
                && u32::from((*entry).Header.AceFlags) & INHERITED_ACE == 0;
            let sid = (&raw const (*entry).SidStart) as PSID;
            if own && who.iter().any(|who| EqualSid(sid, who.as_ptr()) != 0) {
                if DeleteAce(list, i) == 0 {
                    return Err(last_error());
                }
                changed = true;
            }
        }
    }
    Ok(changed)
}

/// ERROR_NOT_SUPPORTED.
pub const NOT_SUPPORTED: u32 = 50;

/// Whether `path` has an entry of `right`'s kind for `sid`.
pub fn has(path: &Path, sid: &Sid, right: Right) -> Result<bool, u32> {
    // ACCESS_ALLOWED_ACE_TYPE and ACCESS_DENIED_ACE_TYPE.
    let (kind, mask) = (u8::from(right == Right::Locked), right.mask());
    let info = Info::of(path)?;
    if info.list.is_null() {
        return Ok(false);
    }
    // SAFETY: the list is valid while `info` lives. Entries of these two kinds have the same
    // layout: header, mask, SID.
    unsafe {
        for i in 0..u32::from((*info.list).AceCount) {
            let mut entry = null_mut();
            if GetAce(info.list, i, &mut entry) == 0 {
                return Err(last_error());
            }
            let entry = entry.cast::<ACCESS_ALLOWED_ACE>();
            if (*entry).Header.AceType == kind
                && (*entry).Mask & mask == mask
                && EqualSid((&raw const (*entry).SidStart) as PSID, sid.as_ptr()) != 0
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Whether `path` does not take entries from the folder around it.
pub fn is_private(path: &Path) -> Result<bool, u32> {
    let info = Info::of(path)?;
    let (mut control, mut revision) = (0, 0);
    // SAFETY: `info.memory` is the valid descriptor that Windows gave.
    if unsafe { GetSecurityDescriptorControl(info.memory, &mut control, &mut revision) } == 0 {
        return Err(last_error());
    }
    Ok(control & SE_DACL_PROTECTED != 0)
}

/// Makes the entries of `path`, and of what is in it, those of the folder around it.
pub fn inherit(path: &Path) -> Result<(), u32> {
    let name = wide(path.to_str().ok_or(INVALID_NAME)?);
    // SAFETY: a list without entries; without entries nothing can point anywhere.
    unsafe {
        let none = List::new(null(), &[])?;
        check(SetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            none.as_ptr(),
            null(),
        ))
    }
}

/// Whether `path` was made by `sid`.
pub fn is_owner(path: &Path, sid: &Sid) -> Result<bool, u32> {
    let info = Info::of(path)?;
    // SAFETY: both are valid SIDs; the owner lives in `info`.
    Ok(!info.owner.is_null() && unsafe { EqualSid(info.owner, sid.as_ptr()) } != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;

    struct Temp(PathBuf);
    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("sandbox-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn a_right_reaches_what_is_inside_but_not_what_links_lead_to() {
        let dir = Temp::new("links");
        let (project, outside) = (dir.0.join("project"), dir.0.join("outside"));
        fs::create_dir_all(project.join("sub")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(project.join("sub/a.txt"), "").unwrap();
        fs::write(outside.join("b.txt"), "").unwrap();
        let link = project.join("link");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &outside])
            .output()
            .unwrap();
        assert!(made.status.success());

        let sid = Sid::not_for("account", 1);
        set(&project, &[(&sid, Right::Change)]).unwrap();
        assert!(has(&project.join("sub/a.txt"), &sid, Right::Change).unwrap());
        assert!(!has(&outside, &sid, Right::Change).unwrap(), "the folder");
        assert!(!has(&outside.join("b.txt"), &sid, Right::Change).unwrap());

        set(&project.join("sub"), &[(&sid, Right::Locked)]).unwrap();
        assert!(has(&project.join("sub/a.txt"), &sid, Right::Locked).unwrap());
        forget(&project.join("sub"), &[&sid]).unwrap();
        forget(&project, &[&sid]).unwrap();
        for path in [project.clone(), project.join("sub/a.txt")] {
            assert!(!has(&path, &sid, Right::Change).unwrap(), "{path:?}");
            assert!(!has(&path, &sid, Right::Locked).unwrap(), "{path:?}");
        }
        fs::remove_dir(&link).unwrap();
    }

    #[test]
    fn passing_through_a_folder_changes_nothing_else() {
        let dir = Temp::new("pass");
        fs::write(dir.0.join("a.txt"), "").unwrap();
        let shown = |path: &Path| {
            let done = std::process::Command::new("icacls").arg(path).output();
            String::from_utf8_lossy(&done.unwrap().stdout).into_owned()
        };
        let before = (shown(&dir.0), shown(&dir.0.join("a.txt")));
        // The entries as text do not say whether the folder takes those from above.
        let taken = |path: &Path| {
            let (info, mut control, mut revision) = (Info::of(path).unwrap(), 0, 0);
            // SAFETY: a valid descriptor.
            unsafe { GetSecurityDescriptorControl(info.memory, &mut control, &mut revision) };
            control
        };
        let control = taken(&dir.0);
        let sid = Sid::not_for("account", 2);
        let_pass(&dir.0, &sid).unwrap();
        assert_ne!(shown(&dir.0), before.0);
        assert_eq!(shown(&dir.0.join("a.txt")), before.1);
        assert_eq!(taken(&dir.0), control);
        let_pass(&dir.0, &sid).unwrap();
        forget_pass(&dir.0, &sid).unwrap();
        assert_eq!((shown(&dir.0), shown(&dir.0.join("a.txt"))), before);
        assert_eq!(taken(&dir.0), control);
    }
}
