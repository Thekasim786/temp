//! Moving files to the system trash, so a delete can be undone from the file manager.

use std::path::Path;

use anyhow::{Result, bail};

/// Moves `path` (a file or a folder) to the trash. Fails rather than deleting for good
/// when the trash cannot take it, except on Windows, where the system asks first.
pub fn move_to_trash(path: &Path) -> Result<()> {
    if path.symlink_metadata().is_err() {
        bail!("{} does not exist", path.display());
    }
    imp(path)
}

#[cfg(windows)]
fn imp(path: &Path) -> Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{
        FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
        FOF_WANTNUKEWARNING, SHFILEOPSTRUCTW, SHFileOperationW,
    };

    if !path.is_absolute() {
        bail!("{} is not an absolute path", path.display());
    }
    // A list of paths, each ended by a NUL, the list ended by another NUL.
    let mut from: Vec<u16> = path.as_os_str().encode_wide().collect();
    if from.contains(&0) {
        bail!("invalid path");
    }
    from.extend([0, 0]);
    // ALLOWUNDO sends it to the Recycle Bin. Where that is impossible (some network
    // drives, too-large items) WANTNUKEWARNING makes Windows ask before deleting for
    // good, instead of doing it silently.
    let flags =
        FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_WANTNUKEWARNING | FOF_SILENT | FOF_NOERRORUI;
    let mut op = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        fFlags: flags as u16,
        ..Default::default()
    };
    // SAFETY: `op` is fully initialized, and `from` (double-NUL-terminated) outlives
    // the call.
    let code = unsafe { SHFileOperationW(&mut op) };
    if op.fAnyOperationsAborted != 0 {
        bail!("cancelled");
    }
    if code != 0 {
        bail!("Windows could not move it to the Recycle Bin (error {code:#x})");
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn imp(path: &Path) -> Result<()> {
    use std::process::Command;
    // The path goes in as an argument, never into the script text, so no name can
    // change what the script does.
    let output = Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "tell application \"Finder\" to delete (POSIX file (item 1 of argv) as alias)",
            "-e",
            "end run",
        ])
        .arg(path)
        .output()?;
    if !output.status.success() {
        bail!(
            "Finder could not move it to the Trash: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn imp(path: &Path) -> Result<()> {
    use std::process::Command;
    // `gio` (GLib) implements the freedesktop.org trash, including other drives.
    let output = match Command::new("gio")
        .arg("trash")
        .arg("--")
        .arg(path)
        .output()
    {
        Ok(output) => output,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            bail!("no trash is available (the gio command was not found)")
        }
        Err(err) => return Err(err.into()),
    };
    if !output.status.success() {
        bail!(
            "could not move it to the trash: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

#[cfg(not(any(windows, unix)))]
fn imp(_: &Path) -> Result<()> {
    bail!("no trash is available on this system")
}
