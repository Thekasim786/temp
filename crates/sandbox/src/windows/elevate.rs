//! Starting this program again with administrator rights.

use std::ptr::null;

use windows_sys::Win32::Foundation::{ERROR_CANCELLED, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

use super::sys::{Owned, last_error, wide};

pub enum Error {
    /// The user said no.
    Declined,
    Failed(u32),
}

/// Runs this program with `args` as administrator; gives its exit code. The words are our
/// own and a SID, none with a space or a quote, so joining them can't change their number.
pub fn run(args: &[&str]) -> Result<u32, Error> {
    debug_assert!(args.iter().all(|a| !a.contains([' ', '"', '\t'])));
    let program = std::env::current_exe().map_err(|_| Error::Failed(last_error()))?;
    let program = wide(&program.to_string_lossy());
    let (verb, args) = (wide("runas"), wide(&args.join(" ")));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
        lpVerb: verb.as_ptr(),
        lpFile: program.as_ptr(),
        lpParameters: args.as_ptr(),
        lpDirectory: null(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: the strings end with zeros and outlive the call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(match last_error() {
            ERROR_CANCELLED => Error::Declined,
            code => Error::Failed(code),
        });
    }
    let process = Owned(info.hProcess);
    let mut code = 0;
    // SAFETY: SEE_MASK_NOCLOSEPROCESS gave us the handle.
    unsafe {
        if WaitForSingleObject(process.0, INFINITE) != WAIT_OBJECT_0
            || GetExitCodeProcess(process.0, &mut code) == 0
        {
            return Err(Error::Failed(last_error()));
        }
    }
    Ok(code)
}
