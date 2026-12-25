//! Starting helper programs (language servers, git) safely.
//!
//! - [`find_program`] looks a program up on PATH ourselves, using only absolute PATH
//!   entries, so a relative entry ("." or "node_modules/.bin") can never pick a
//!   program out of the folder being edited.
//! - [`configure`] makes a command start without a console window on Windows and in
//!   its own process group on Unix.
//! - [`ProcessTree`] kills a program together with everything it started: a Job
//!   Object on Windows (which, for long-running programs, also kills the tree if
//!   Knurl itself crashes), the process group on Unix.
//! - [`list()`] names the user's running programs, to attach a debugger to one.
//! - [`usage`] measures the memory and processor time of such a tree.
//!
//! Programs are always started with an argument list, never through a shell string.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};

mod list;
pub mod usage;

pub use list::{Process, list};
use usage::Scope;
pub use usage::{Meter, Usage, cpu_share, measure};

/// Makes `command` start without a console window (Windows) and in its own process
/// group (Unix), so [`ProcessTree`] can kill everything it starts.
pub fn configure(command: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
}

/// A started program and everything it starts, for killing them all at once and
/// measuring what they use.
pub struct ProcessTree {
    #[cfg(windows)]
    job: Option<std::sync::Arc<std::os::windows::io::OwnedHandle>>,
    /// How its processes are found on Unix.
    scope: Scope,
}

impl ProcessTree {
    /// Takes in `child`, which was started with a command passed to [`configure`].
    /// With `kill_on_drop` (servers), the whole tree also dies when this is dropped or
    /// Knurl exits; without it (git), only [`Self::kill`] stops anything, so
    /// helpers a command leaves running on purpose (git's file system monitor) live on.
    pub fn attach(child: &Child, kill_on_drop: bool) -> Self {
        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            Self {
                job: job_for(child.as_raw_handle(), kill_on_drop).map(std::sync::Arc::new),
                scope: Scope::Group,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (child, kill_on_drop);
            Self {
                scope: Scope::Group,
            }
        }
    }

    /// Takes in a terminal's shell, started elsewhere (in a pseudo-terminal), only to
    /// measure it: nothing is killed when this is dropped. On Windows the shell goes
    /// into a new job, so the programs it starts from now on are counted with it; on
    /// Unix its session is counted (the shell leads one, and its jobs get process
    /// groups of their own). `pid` must be a live child of ours, so its id cannot have
    /// been reused.
    pub fn adopt(pid: u32) -> Self {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
            };
            // SAFETY: the handle is checked, used for the call and closed once.
            let job = unsafe {
                let handle = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid);
                if handle.is_null() {
                    None
                } else {
                    let job = job_for(handle, false);
                    CloseHandle(handle);
                    job
                }
            };
            Self {
                job: job.map(std::sync::Arc::new),
                scope: Scope::Session,
            }
        }
        #[cfg(not(windows))]
        {
            let _ = pid;
            Self {
                scope: Scope::Session,
            }
        }
    }

    /// A meter for the tree whose first process is `pid`.
    pub fn meter(&self, pid: u32) -> Meter {
        Meter::new(
            pid,
            self.scope,
            #[cfg(windows)]
            self.job.clone(),
        )
    }

    /// Kills the tree whose first process is `pid`, a program started elsewhere (in a
    /// pseudo-terminal) and taken in with [`Self::adopt`]: the job on Windows, the
    /// process group `pid` leads on Unix. Does not wait. `pid` must be a child of ours
    /// that has not been waited for, so its id cannot have been reused.
    pub fn terminate(&self, pid: u32) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::Threading::{
                OpenProcess, PROCESS_TERMINATE, TerminateProcess,
            };
            if let Some(job) = &self.job {
                use std::os::windows::io::AsRawHandle;
                // SAFETY: the handle is a valid job object owned by `self`.
                unsafe {
                    windows_sys::Win32::System::JobObjects::TerminateJobObject(
                        job.as_raw_handle(),
                        1,
                    );
                }
            } else {
                // No job (it could not be made): at least the program itself.
                // SAFETY: the handle is checked, used for the call and closed once.
                unsafe {
                    let handle = OpenProcess(PROCESS_TERMINATE, 0, pid);
                    if !handle.is_null() {
                        TerminateProcess(handle, 1);
                        CloseHandle(handle);
                    }
                }
            }
        }
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(pid)
            && pid > 0
        {
            // SAFETY: plain system call. A program in a pseudo-terminal leads its own
            // session and process group, whose id is its own.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }

    /// Kills `child` and everything it started. Does not wait for it.
    pub fn kill(&self, child: &mut Child) {
        #[cfg(windows)]
        if let Some(job) = &self.job {
            use std::os::windows::io::AsRawHandle;
            // SAFETY: the handle is a valid job object owned by `self`.
            unsafe {
                windows_sys::Win32::System::JobObjects::TerminateJobObject(job.as_raw_handle(), 1);
            }
        }
        #[cfg(unix)]
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: plain system call; the group was created for this child by
            // `configure`.
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
        let _ = child.kill();
    }
}

#[cfg(windows)]
fn job_for(
    process: std::os::windows::io::RawHandle,
    kill_on_close: bool,
) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject,
    };
    // SAFETY: documented Win32 calls with valid arguments; the job handle is owned by
    // the returned OwnedHandle (closed exactly once), the process handle outlives the
    // call.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let job = OwnedHandle::from_raw_handle(job);
        if kill_on_close {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            let set = SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
            if set == 0 {
                return None;
            }
        }
        if AssignProcessToJobObject(job.as_raw_handle(), process) == 0 {
            return None;
        }
        Some(job)
    }
}

/// Finds `program` on PATH: an absolute path is used as is (if it exists); a bare
/// name is looked up in absolute PATH entries only. On Windows a name without an
/// extension also matches `.exe`, `.cmd` and `.bat`.
pub fn find_program(program: &str) -> Option<PathBuf> {
    find_program_in(program, std::env::var_os("PATH").as_deref())
}

fn find_program_in(program: &str, path_var: Option<&OsStr>) -> Option<PathBuf> {
    let given = Path::new(program);
    if given.is_absolute() {
        return given.is_file().then(|| given.to_path_buf());
    }
    // "dir/name" relative to some unknown current folder is never accepted.
    if given.components().count() != 1 {
        return None;
    }
    let candidates: Vec<String> = if cfg!(windows) && given.extension().is_none() {
        [".exe", ".cmd", ".bat"]
            .iter()
            .map(|ext| format!("{program}{ext}"))
            .collect()
    } else {
        vec![program.to_string()]
    };
    for dir in std::env::split_paths(path_var?) {
        if !dir.is_absolute() {
            continue;
        }
        for name in &candidates {
            let path = dir.join(name);
            if is_executable(&path) {
                return Some(path);
            }
        }
    }
    None
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_path_entries_are_never_searched() {
        let dir = std::env::temp_dir().join(format!("procs-which-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let name = if cfg!(windows) {
            "fake-ls.exe"
        } else {
            "fake-ls"
        };
        std::fs::write(dir.join(name), b"").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join(name), std::fs::Permissions::from_mode(0o755))
                .unwrap();
        }
        let joined = std::env::join_paths([Path::new("relative/dir"), dir.as_path()]).unwrap();
        assert_eq!(
            find_program_in("fake-ls", Some(&joined)),
            Some(dir.join(name))
        );
        // Only relative entries: never searched (they would resolve against whatever
        // folder the process is in).
        let rel = std::env::join_paths([Path::new("."), Path::new("relative/dir")]).unwrap();
        assert_eq!(find_program_in("fake-ls", Some(&rel)), None);
        // Paths with folders are not looked up.
        assert_eq!(find_program_in("sub/fake-ls", Some(&joined)), None);
        std::fs::remove_dir_all(&dir).ok();
    }
}
