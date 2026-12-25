//! The user's running programs, to pick one to debug.

/// Most programs listed, and the longest arguments kept of one, in characters.
const MAX_LISTED: usize = 4096;
const MAX_ARGUMENTS: usize = 500;

/// A running program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    /// Its program's file name.
    pub name: String,
    /// What it was started with, after the program; empty where that is not known.
    pub arguments: String,
}

/// The programs this user could debug, Knurl itself left out, by name and with the
/// newest process id first. Blocks for a moment: call it off the UI thread.
pub fn list() -> Vec<Process> {
    let me = std::process::id();
    let mut found = platform::list();
    found.retain(|p| p.pid != me);
    found.sort_by(|a, b| {
        let name = |p: &Process| p.name.to_lowercase();
        name(a).cmp(&name(b)).then(b.pid.cmp(&a.pid))
    });
    for p in &mut found {
        if let Some((end, _)) = p.arguments.char_indices().nth(MAX_ARGUMENTS) {
            p.arguments.truncate(end);
        }
    }
    found
}

/// A Windows command line without the program it starts with.
#[cfg(any(windows, test))]
fn after_program(line: &str) -> &str {
    let line = line.trim_start();
    let rest = match line.strip_prefix('"') {
        Some(quoted) => quoted.split_once('"').map(|(_, rest)| rest),
        None => line.split_once(char::is_whitespace).map(|(_, rest)| rest),
    };
    rest.unwrap_or_default().trim()
}

#[cfg(windows)]
mod platform {
    use windows_sys::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessCommandLineInformation,
    };
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, INVALID_HANDLE_VALUE, UNICODE_STRING,
    };
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows_sys::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    use super::{MAX_LISTED, Process, after_program};

    pub fn list() -> Vec<Process> {
        let mut found = Vec::new();
        // SAFETY: documented calls: the snapshot handle is checked and closed once, and
        // the entry has its size set before the system fills it.
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
            if snapshot == INVALID_HANDLE_VALUE {
                return found;
            }
            let mut entry: PROCESSENTRY32W = std::mem::zeroed();
            entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
            let mut more = Process32FirstW(snapshot, &mut entry);
            while more != 0 && found.len() < MAX_LISTED {
                let pid = entry.th32ProcessID;
                // The system's and other users' programs cannot be opened, nor debugged.
                let handle =
                    OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
                if !handle.is_null() {
                    let line = command_line(handle).unwrap_or_default();
                    CloseHandle(handle);
                    let end = entry.szExeFile.iter().position(|&c| c == 0);
                    let name = &entry.szExeFile[..end.unwrap_or(entry.szExeFile.len())];
                    found.push(Process {
                        pid,
                        name: String::from_utf16_lossy(name),
                        arguments: after_program(&line).to_owned(),
                    });
                }
                more = Process32NextW(snapshot, &mut entry);
            }
            CloseHandle(snapshot);
        }
        found
    }

    /// The command line of an open process.
    fn command_line(process: HANDLE) -> Option<String> {
        const HEADER: usize = size_of::<UNICODE_STRING>();
        // A UNICODE_STRING, then the text it points to: at most 64 KiB, which its
        // length field cannot exceed. Words of 8 bytes keep it aligned.
        let mut buffer = vec![0u64; (HEADER + 64 * 1024) / 8 + 1];
        let size = buffer.len() * 8;
        // SAFETY: a valid handle and a writable, aligned buffer of the size given.
        let status = unsafe {
            NtQueryInformationProcess(
                process,
                ProcessCommandLineInformation,
                buffer.as_mut_ptr().cast(),
                size as u32,
                std::ptr::null_mut(),
            )
        };
        if status < 0 {
            return None;
        }
        // SAFETY: the call wrote a UNICODE_STRING at the start of the aligned buffer.
        let text = unsafe { buffer.as_ptr().cast::<UNICODE_STRING>().read() };
        let bytes = usize::from(text.Length);
        let start = (text.Buffer as usize).checked_sub(buffer.as_ptr() as usize)?;
        // Read from our own buffer only, wherever it says the text is.
        if start < HEADER || start % 2 != 0 || start.checked_add(bytes)? > size {
            return None;
        }
        // SAFETY: checked just above to lie in the buffer, which is initialized.
        let units = unsafe {
            std::slice::from_raw_parts(buffer.as_ptr().cast::<u16>().add(start / 2), bytes / 2)
        };
        Some(String::from_utf16_lossy(units))
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io::Read;
    use std::os::unix::fs::MetadataExt;

    use super::{MAX_LISTED, Process};

    /// Most read of a command line.
    const MAX_BYTES: u64 = 16 * 1024;

    pub fn list() -> Vec<Process> {
        // SAFETY: a plain query.
        let me = unsafe { libc::geteuid() };
        let entries = std::fs::read_dir("/proc").into_iter().flatten().flatten();
        entries
            .filter_map(|entry| {
                let pid = entry.file_name().to_str()?.parse().ok()?;
                let owner = entry.metadata().ok()?.uid();
                if me != 0 && owner != me {
                    return None;
                }
                let mut line = Vec::new();
                std::fs::File::open(entry.path().join("cmdline"))
                    .ok()?
                    .take(MAX_BYTES)
                    .read_to_end(&mut line)
                    .ok()?;
                let line = String::from_utf8_lossy(&line);
                let mut words = line.trim_end_matches('\0').split('\0');
                // The kernel's own threads have none.
                let program = words.next().filter(|p| !p.is_empty())?;
                let name = program.rsplit('/').next().unwrap_or(program);
                Some(Process {
                    pid,
                    name: name.to_owned(),
                    arguments: words.collect::<Vec<_>>().join(" "),
                })
            })
            .take(MAX_LISTED)
            .collect()
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::{MAX_LISTED, Process};

    pub fn list() -> Vec<Process> {
        // SAFETY: a plain query.
        let me = unsafe { libc::geteuid() };
        let mut pids: Vec<libc::c_int> = vec![0; MAX_LISTED];
        // SAFETY: the buffer holds `pids.len()` ints, its size in bytes is given.
        let count = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                (pids.len() * size_of::<libc::c_int>()) as libc::c_int,
            )
        };
        let count = usize::try_from(count).unwrap_or(0).min(pids.len());
        (pids[..count].iter())
            .filter_map(|&pid| {
                // SAFETY: a struct of the size given, for the system to fill.
                let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
                let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
                let got = unsafe {
                    libc::proc_pidinfo(
                        pid,
                        libc::PROC_PIDTBSDINFO,
                        0,
                        (&mut info as *mut libc::proc_bsdinfo).cast(),
                        size,
                    )
                };
                if got != size || (me != 0 && info.pbi_uid != me) {
                    return None;
                }
                let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
                // SAFETY: a buffer of the size given.
                let length =
                    unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) };
                let length = usize::try_from(length).ok().filter(|l| *l > 0)?;
                let path = String::from_utf8_lossy(path.get(..length)?).into_owned();
                Some(Process {
                    pid: u32::try_from(pid).ok()?,
                    name: path.rsplit('/').next().unwrap_or(&path).to_owned(),
                    // Reading these needs more than this system gives plainly.
                    arguments: String::new(),
                })
            })
            .collect()
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    pub fn list() -> Vec<super::Process> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_program_is_taken_off_a_command_line() {
        assert_eq!(
            after_program(r#""C:\a b\x.exe"  one "t w o""#),
            r#"one "t w o""#
        );
        assert_eq!(after_program(r"C:\x.exe one"), "one");
        assert_eq!(after_program("x.exe"), "");
        assert_eq!(after_program(r#""never closed"#), "");
        assert_eq!(after_program(""), "");
    }

    #[test]
    #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
    fn a_started_program_is_listed() {
        let mut command = if cfg!(windows) {
            let mut c = std::process::Command::new("ping");
            c.args(["-n", "30", "127.0.0.1"]);
            c
        } else {
            let mut c = std::process::Command::new("sleep");
            c.arg("30");
            c
        };
        crate::configure(&mut command);
        let mut child = command.stdout(std::process::Stdio::null()).spawn().unwrap();
        let listed = list();
        child.kill().unwrap();
        child.wait().unwrap();
        let found = listed.iter().find(|p| p.pid == child.id()).expect("listed");
        if cfg!(windows) {
            assert_eq!(found.name.to_lowercase(), "ping.exe");
            assert_eq!(found.arguments, "-n 30 127.0.0.1");
        } else {
            assert_eq!(found.name, "sleep");
        }
        assert!(listed.iter().all(|p| p.pid != std::process::id()));
    }
}
