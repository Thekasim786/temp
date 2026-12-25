//! How much memory and processor time a program and everything it started use, for
//! the Processes view.
//!
//! - Windows: the program's Job Object totals the processor time of every process
//!   that was ever in it (ended ones included) and lists the live ones, whose working
//!   sets are added up.
//! - Linux: /proc is read once per sample; a process counts when its process group
//!   (language servers) or session (terminal shells, whose jobs get groups of their
//!   own) is the program's.
//! - macOS: the same through `proc_pidinfo`.
//!
//! On Unix the processor time of processes that have ended drops out of the total,
//! so a later sample can be lower; callers clamp rates at zero.

use std::time::Duration;

/// Most processes looked at in one sample (Linux and macOS).
#[cfg(any(target_os = "linux", target_os = "macos"))]
const MAX_PROCESSES: usize = 100_000;

/// What a program and the processes it started use.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    /// Resident memory (working set), in bytes.
    pub memory: u64,
    /// Processor time used so far, all processes and cores together.
    pub cpu: Duration,
    /// Live processes counted.
    pub processes: u32,
}

/// Which processes belong to a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Scope {
    /// Knurl's own process.
    Myself,
    /// Its process group (programs started with [`crate::configure`]).
    Group,
    /// Its session (a terminal's shell, which leads a session).
    Session,
}

/// A program to measure, cheap to clone and send to a background thread.
#[derive(Clone)]
pub struct Meter {
    pid: u32,
    pub(crate) scope: Scope,
    #[cfg(windows)]
    pub(crate) job: Option<std::sync::Arc<std::os::windows::io::OwnedHandle>>,
}

impl Meter {
    /// Knurl itself (this process only).
    pub fn current() -> Self {
        Self {
            pid: std::process::id(),
            scope: Scope::Myself,
            #[cfg(windows)]
            job: None,
        }
    }

    pub(crate) fn new(
        pid: u32,
        scope: Scope,
        #[cfg(windows)] job: Option<std::sync::Arc<std::os::windows::io::OwnedHandle>>,
    ) -> Self {
        Self {
            pid,
            scope,
            #[cfg(windows)]
            job,
        }
    }

    /// The program's own process id.
    pub fn pid(&self) -> u32 {
        self.pid
    }
}

/// What each of `meters` uses now; `None` for a program with no live process (or
/// on a system where this is not measured). Blocking: call it off the UI thread.
pub fn measure(meters: &[Meter]) -> Vec<Option<Usage>> {
    platform::measure(meters)
}

/// The share of all processors used between two samples `elapsed` apart, 0 to 1.
pub fn cpu_share(before: Duration, after: Duration, elapsed: Duration, cores: usize) -> f32 {
    let wall = elapsed.as_secs_f64() * cores.max(1) as f64;
    if wall <= 0.0 {
        return 0.0;
    }
    let used = after.saturating_sub(before).as_secs_f64();
    (used / wall).clamp(0.0, 1.0) as f32
}

#[cfg(windows)]
mod platform {
    use std::os::windows::io::AsRawHandle;
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_BASIC_PROCESS_ID_LIST,
        JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
        QueryInformationJobObject,
    };
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_VM_READ,
    };

    use super::{Meter, Scope, Usage};

    /// Live processes listed per job.
    const MAX_IDS: usize = 1024;

    pub fn measure(meters: &[Meter]) -> Vec<Option<Usage>> {
        meters
            .iter()
            .map(|m| match (&m.job, m.scope) {
                // SAFETY: the pseudo-handle of the current process is always valid.
                (_, Scope::Myself) => process_usage(unsafe { GetCurrentProcess() }),
                (Some(job), _) => job_usage(job.as_raw_handle()),
                // No job (it could not be made): the program's own process only.
                (None, _) => with_process(m.pid(), process_usage),
            })
            .collect()
    }

    fn job_usage(job: HANDLE) -> Option<Usage> {
        // SAFETY: documented calls on a valid job handle, with buffers of the sizes
        // given; the id list is read only up to the count the system wrote, capped by
        // the buffer's length.
        unsafe {
            let mut acct: JOBOBJECT_BASIC_ACCOUNTING_INFORMATION = std::mem::zeroed();
            let ok = QueryInformationJobObject(
                job,
                JobObjectBasicAccountingInformation,
                (&mut acct as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
                size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                std::ptr::null_mut(),
            );
            if ok == 0 {
                return None;
            }
            let cpu = hundred_ns(acct.TotalUserTime) + hundred_ns(acct.TotalKernelTime);
            // Two counts, then the ids; past MAX_IDS the call fails with
            // ERROR_MORE_DATA but still fills what fits.
            const HEADER: usize =
                std::mem::offset_of!(JOBOBJECT_BASIC_PROCESS_ID_LIST, ProcessIdList)
                    / size_of::<usize>();
            let mut buf = vec![0usize; HEADER + MAX_IDS];
            QueryInformationJobObject(
                job,
                JobObjectBasicProcessIdList,
                buf.as_mut_ptr().cast(),
                (buf.len() * size_of::<usize>()) as u32,
                std::ptr::null_mut(),
            );
            let list = buf.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>();
            let count = ((*list).NumberOfProcessIdsInList as usize).min(MAX_IDS);
            let memory = buf[HEADER..HEADER + count]
                .iter()
                .filter_map(|&pid| u32::try_from(pid).ok())
                .filter_map(|pid| with_process(pid, working_set))
                .sum();
            Some(Usage {
                memory,
                cpu,
                processes: acct.ActiveProcesses,
            })
        }
    }

    /// Runs `f` with a handle to process `pid`, if it can be opened.
    fn with_process<T>(pid: u32, f: impl FnOnce(HANDLE) -> Option<T>) -> Option<T> {
        // SAFETY: the handle is checked, used only inside `f` and closed exactly once.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, pid);
            if handle.is_null() {
                return None;
            }
            let result = f(handle);
            CloseHandle(handle);
            result
        }
    }

    fn process_usage(handle: HANDLE) -> Option<Usage> {
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        let (mut created, mut exited, mut kernel, mut user) = (zero, zero, zero, zero);
        // SAFETY: a valid process handle and four writable FILETIMEs.
        let ok =
            unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) };
        if ok == 0 {
            return None;
        }
        Some(Usage {
            memory: working_set(handle).unwrap_or(0),
            cpu: filetime(kernel) + filetime(user),
            processes: 1,
        })
    }

    fn working_set(handle: HANDLE) -> Option<u64> {
        // SAFETY: a valid process handle and a counters struct of the size given.
        unsafe {
            let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
            counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
            let ok = K32GetProcessMemoryInfo(handle, &mut counters, counters.cb);
            (ok != 0).then_some(counters.WorkingSetSize as u64)
        }
    }

    fn hundred_ns(value: i64) -> Duration {
        Duration::from_nanos(u64::try_from(value).unwrap_or(0).saturating_mul(100))
    }

    fn filetime(t: FILETIME) -> Duration {
        let value = (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        Duration::from_nanos(value.saturating_mul(100))
    }
}

/// The fields of a Linux `/proc/<pid>/stat` line that matter here.
#[cfg(any(target_os = "linux", test))]
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Stat {
    pub pgrp: u32,
    pub session: u32,
    /// User and system time, in clock ticks.
    pub ticks: u64,
    pub rss_pages: u64,
}

/// Reads a `/proc/<pid>/stat` line. The program name (in parentheses) may hold
/// spaces and parentheses, so fields are counted from the last ')'.
#[cfg(any(target_os = "linux", test))]
pub(crate) fn parse_stat(text: &str) -> Option<Stat> {
    let rest = &text[text.rfind(')')? + 1..];
    // After the name: state ppid pgrp session tty tpgid flags minflt cminflt majflt
    // cmajflt utime stime cutime cstime priority nice threads itrealvalue starttime
    // vsize rss ...
    let mut fields = rest.split_ascii_whitespace();
    let pgrp = fields.nth(2)?.parse().ok()?;
    let session = fields.next()?.parse().ok()?;
    let utime: u64 = fields.nth(7)?.parse().ok()?;
    let stime: u64 = fields.next()?.parse().ok()?;
    let rss: i64 = fields.nth(8)?.parse().ok()?;
    Some(Stat {
        pgrp,
        session,
        ticks: utime.saturating_add(stime),
        rss_pages: u64::try_from(rss).unwrap_or(0),
    })
}

#[cfg(target_os = "linux")]
mod platform {
    use std::io::Read;
    use std::time::Duration;

    use super::{MAX_PROCESSES, Meter, Scope, Usage, parse_stat};

    pub fn measure(meters: &[Meter]) -> Vec<Option<Usage>> {
        let mut out = vec![None; meters.len()];
        // SAFETY: plain sysconf queries.
        let (page, tick) = unsafe {
            (
                libc::sysconf(libc::_SC_PAGESIZE),
                libc::sysconf(libc::_SC_CLK_TCK),
            )
        };
        let page = u64::try_from(page).ok().filter(|&p| p > 0).unwrap_or(4096);
        let tick = u64::try_from(tick).ok().filter(|&t| t > 0).unwrap_or(100);
        let me = std::process::id();
        let Ok(dir) = std::fs::read_dir("/proc") else {
            return out;
        };
        let mut text = String::new();
        for entry in dir.flatten().take(MAX_PROCESSES) {
            let Some(pid) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            text.clear();
            let read = std::fs::File::open(format!("/proc/{pid}/stat"))
                .and_then(|f| f.take(4096).read_to_string(&mut text));
            let Some(stat) = read.ok().and_then(|_| parse_stat(&text)) else {
                continue;
            };
            for (meter, slot) in meters.iter().zip(out.iter_mut()) {
                let ours = match meter.scope {
                    Scope::Myself => pid == me,
                    Scope::Group => stat.pgrp == meter.pid(),
                    Scope::Session => stat.session == meter.pid(),
                };
                if ours {
                    let usage = slot.get_or_insert_with(Usage::default);
                    usage.memory += stat.rss_pages.saturating_mul(page);
                    usage.cpu +=
                        Duration::from_nanos(stat.ticks.saturating_mul(1_000_000_000) / tick);
                    usage.processes += 1;
                }
            }
        }
        out
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use std::time::Duration;

    use super::{MAX_PROCESSES, Meter, Scope, Usage};

    /// How long a tick of `proc_taskinfo`'s times is: numer / denom nanoseconds.
    #[repr(C)]
    struct Timebase {
        numer: u32,
        denom: u32,
    }

    unsafe extern "C" {
        // In libSystem, which every program links.
        fn mach_timebase_info(info: *mut Timebase) -> libc::c_int;
    }

    pub fn measure(meters: &[Meter]) -> Vec<Option<Usage>> {
        let mut out = vec![None; meters.len()];
        let mut timebase = Timebase { numer: 0, denom: 0 };
        // SAFETY: writes the timebase into the struct given.
        unsafe { mach_timebase_info(&mut timebase) };
        let (numer, denom) = if timebase.denom == 0 {
            (1, 1)
        } else {
            (u64::from(timebase.numer), u64::from(timebase.denom))
        };
        let mut pids: Vec<libc::c_int> = vec![0; MAX_PROCESSES];
        // SAFETY: the buffer holds `pids.len()` ints, its size in bytes is given.
        let count = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                (pids.len() * size_of::<libc::c_int>()) as libc::c_int,
            )
        };
        let Ok(count) = usize::try_from(count) else {
            return out;
        };
        let sessions = meters.iter().any(|m| m.scope == Scope::Session);
        let me = std::process::id();
        for &pid in &pids[..count.min(pids.len())] {
            let Ok(upid) = u32::try_from(pid) else {
                continue;
            };
            if upid == 0 {
                continue;
            }
            // SAFETY: a struct of the size given, for the system to fill.
            let mut bsd: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
            let size = size_of::<libc::proc_bsdinfo>() as libc::c_int;
            let got = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    (&mut bsd as *mut libc::proc_bsdinfo).cast(),
                    size,
                )
            };
            if got != size {
                continue;
            }
            // SAFETY: plain system call.
            let session = if sessions {
                unsafe { libc::getsid(pid) }
            } else {
                -1
            };
            let mut task: Option<libc::proc_taskinfo> = None;
            for (meter, slot) in meters.iter().zip(out.iter_mut()) {
                let ours = match meter.scope {
                    Scope::Myself => upid == me,
                    Scope::Group => bsd.pbi_pgid == meter.pid(),
                    Scope::Session => u32::try_from(session).is_ok_and(|s| s == meter.pid()),
                };
                if !ours {
                    continue;
                }
                if task.is_none() {
                    // SAFETY: a struct of the size given, for the system to fill.
                    let mut info: libc::proc_taskinfo = unsafe { std::mem::zeroed() };
                    let size = size_of::<libc::proc_taskinfo>() as libc::c_int;
                    let got = unsafe {
                        libc::proc_pidinfo(
                            pid,
                            libc::PROC_PIDTASKINFO,
                            0,
                            (&mut info as *mut libc::proc_taskinfo).cast(),
                            size,
                        )
                    };
                    if got != size {
                        break;
                    }
                    task = Some(info);
                }
                let Some(info) = &task else {
                    break;
                };
                let ticks = info.pti_total_user.saturating_add(info.pti_total_system);
                let usage = slot.get_or_insert_with(Usage::default);
                usage.memory += info.pti_resident_size;
                usage.cpu += Duration::from_nanos(ticks.saturating_mul(numer) / denom);
                usage.processes += 1;
            }
        }
        out
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
mod platform {
    use super::{Meter, Usage};

    pub fn measure(meters: &[Meter]) -> Vec<Option<Usage>> {
        vec![None; meters.len()]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stat_lines_are_read() {
        // A name with spaces and parentheses; pgrp 400, session 300, utime 7, stime
        // 5, rss 250 pages.
        let line = "1234 (my (odd) prog) S 1 400 300 34816 400 4194304 100 0 0 0 7 5 0 0 20 0 1 0 999 12345678 250 18446744073709551615 1 1 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0";
        assert_eq!(
            parse_stat(line),
            Some(Stat {
                pgrp: 400,
                session: 300,
                ticks: 12,
                rss_pages: 250,
            })
        );
        assert_eq!(parse_stat("1 (x) S 1"), None);
        assert_eq!(parse_stat("no name here"), None);
    }

    #[test]
    fn cpu_share_is_a_fraction_of_all_cores() {
        let s = Duration::from_secs;
        assert_eq!(cpu_share(s(1), s(2), s(1), 1), 1.0);
        assert_eq!(cpu_share(s(1), s(2), s(1), 4), 0.25);
        // Ended processes drop out on Unix: never below zero.
        assert_eq!(cpu_share(s(5), s(2), s(1), 2), 0.0);
        assert_eq!(cpu_share(s(0), s(9), s(1), 2), 1.0);
        assert_eq!(cpu_share(s(0), s(1), Duration::ZERO, 2), 0.0);
    }

    #[test]
    fn this_process_is_measured() {
        let usage = measure(&[Meter::current()]);
        if cfg!(any(windows, target_os = "linux", target_os = "macos")) {
            let usage = usage[0].expect("measured");
            assert!(usage.memory > 0);
            assert_eq!(usage.processes, 1);
        }
    }
}
