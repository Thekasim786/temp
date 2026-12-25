//! The helper: runs as the sandbox account, takes most of the account's rights away, and
//! starts the command with what is left.
//!
//! It is two programs. The first keeps the account's own rights, so that it can end
//! everything the command started. It never touches the command's files. The second already
//! has only the command's rights, and does all that needs looking at the command: finding
//! the program and quoting its arguments.

use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::ptr::{null, null_mut};
use std::time::SystemTime;

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
    DUPLICATE_SAME_ACCESS, DuplicateHandle, HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::{
    CreateRestrictedToken, DISABLE_MAX_PRIVILEGE, LUA_TOKEN, SID_AND_ATTRIBUTES,
    SetTokenInformation, TOKEN_ALL_ACCESS, TOKEN_DEFAULT_DACL, TokenDefaultDacl, WRITE_RESTRICTED,
    WinAuthenticatedUserSid, WinLocalSystemSid, WinWorldSid,
};
use windows_sys::Win32::System::Diagnostics::Debug::{
    SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX, SEM_NOOPENFILEERRORBOX, SetErrorMode,
};
use windows_sys::Win32::System::JobObjects::{
    CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_DESKTOP,
    JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
    JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES, JOB_OBJECT_UILIMIT_READCLIPBOARD,
    JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
    JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation, SetInformationJobObject,
    TerminateJobObject,
};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
    DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
    GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList, OpenProcessToken,
    PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_JOB_LIST, PROCESS_INFORMATION,
    STARTF_USESTDHANDLES, STARTUPINFOEXW, UpdateProcThreadAttribute, WaitForSingleObject,
};

use super::access::{self, List, Right};
use super::desktop::Desktop;
use super::project::{clear_homes, reopen};
use super::sys::{Owned, Sid, current_logon, current_user, last_error, own_profile, wide};

/// What the editor's side asks for: one line of JSON on standard input. The command ends
/// when that input does.
#[derive(Serialize, Deserialize)]
pub struct Request {
    pub argv: Vec<String>,
    pub root: PathBuf,
    /// A folder for temporary files and for what programs keep for a user.
    pub home: PathBuf,
    /// The [`Sid::not_for`] of every project but this one, as text; the first is the one
    /// that every command has.
    pub marks: Vec<String>,
    /// The user's `PATH`.
    pub path: String,
    /// What else programs need to know, see [`super::tools::variables`].
    pub variables: Vec<(String, String)>,
}

/// The answer, on standard error. The command itself never has that pipe.
#[derive(Serialize, Deserialize)]
pub enum Report {
    Exited(i32),
    Failed(String),
}

const MAX_REQUEST: u64 = 512 * 1024;
/// Most programs a command may have at once.
const MAX_PROCESSES: u32 = 256;
const GENERIC_ALL: u32 = 0x1000_0000;

/// `knurl-sandbox inside`.
pub fn main() -> ExitCode {
    let report = match serve() {
        Ok(code) => Report::Exited(code),
        Err(why) => Report::Failed(why),
    };
    let text = serde_json::to_vec(&report).unwrap_or_default();
    match io::stderr().write_all(&text) {
        Ok(()) => ExitCode::SUCCESS,
        Err(_) => ExitCode::FAILURE,
    }
}

fn serve() -> Result<i32, String> {
    access::close_this_process().map_err(|e| format!("closing the helper (error {e})"))?;
    // Programs started from here inherit this. Without it Windows would show the user a
    // message box when one can't start, and the command would wait until it is closed.
    // SAFETY: no requirements.
    unsafe {
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX | SEM_NOOPENFILEERRORBOX)
    };
    let mut line = String::new();
    let mut input = io::stdin().lock().take(MAX_REQUEST);
    input.read_line(&mut line).map_err(|e| e.to_string())?;
    drop(input);
    let request: Request = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    let error = |what: &'static str| move |code: u32| format!("{what} (error {code})");
    let marks = request.marks.iter().map(|mark| Sid::parse(mark));
    let marks: Vec<Sid> = (marks.collect::<Result<_, u32>>()).map_err(error("the marks"))?;
    let every = marks.first().ok_or("there are no marks")?;
    let account = current_user().and_then(|sid| Sid::parse(&sid));
    let account = account.map_err(error("the account's identity"))?;
    close_profile(every).map_err(error("closing the account's own folder"))?;
    let token = token(&account, &marks).map_err(error("limiting the account's rights"))?;
    let homes = request
        .home
        .parent()
        .ok_or("the folder for temporary files")?;
    clear_homes(homes, Some(&request.home));
    let begin = SystemTime::now();
    let job = job().map_err(error("limiting the command"))?;
    // Whoever asked is gone, or wants the command to end: its job ends, and the folders it
    // made are opened again and its home deleted below, as after any command.
    let own_job = duplicate(&job).map_err(error("limiting the command"))?;
    // Moved to the thread as a number (a handle can't be sent), owned there again.
    let own_job = std::mem::ManuallyDrop::new(own_job).0 as usize;
    std::thread::spawn(move || {
        let job = Owned(own_job as HANDLE);
        let _ = io::copy(&mut io::stdin(), &mut io::sink());
        // SAFETY: the handle is this thread's own, open until `job` is dropped.
        unsafe { TerminateJobObject(job.0, 1) };
        // The command ended, so the clean-up below is under way; should it hang, this
        // process ends anyway.
        std::thread::sleep(std::time::Duration::from_secs(30));
        std::process::exit(1);
    });
    let desktop = Desktop::new().map_err(error("a desktop for the command"))?;
    let code = start(&request, &token, &job, &desktop).map_err(error("starting the command"));
    // Also what the program left running.
    // SAFETY: the job is open.
    unsafe { TerminateJobObject(job.0, 1) };
    reopen(&request.root, begin);
    clear_homes(homes, None);
    code
}

/// Windows makes a folder for the account in `C:\Users` when it signs in with its profile.
/// We never do that, but if there is one, commands must not leave anything in it for the
/// next, such as a start script of PowerShell.
fn close_profile(every: &Sid) -> Result<(), u32> {
    let Some(profile) = own_profile() else {
        return Ok(());
    };
    if profile.is_dir() && !access::has(&profile, every, Right::Locked)? {
        access::set(&profile, &[(every, Right::Locked)])?;
    }
    Ok(())
}

/// The rights of the command. It reads as the account, and may write where the account may
/// if nothing refuses one of its `marks`.
///
/// Two of the account's groups do not count for it. "Authenticated Users": Windows lets them
/// change folders at the top of a drive. And the session: Windows gives a program started
/// with a password the *user's* session, which opens the user's screen and the memory of the
/// user's programs.
fn token(account: &Sid, marks: &[Sid]) -> Result<Owned, u32> {
    let everyone = Sid::well_known(WinWorldSid)?;
    let authenticated = Sid::well_known(WinAuthenticatedUserSid)?;
    let session = current_logon()?;
    let system = Sid::well_known(WinLocalSystemSid)?;
    let sid = |sid: &Sid| SID_AND_ATTRIBUTES {
        Sid: sid.as_ptr(),
        Attributes: 0,
    };
    let off = [sid(&authenticated), sid(&session)];
    let mut only = vec![sid(account), sid(&everyone)];
    only.extend(marks.iter().map(sid));
    let (mut mine, mut limited) = (null_mut(), null_mut());
    // SAFETY: the counts are those of the arrays, whose SIDs outlive the calls. Both tokens
    // are owned from here on.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_ALL_ACCESS, &mut mine) == 0 {
            return Err(last_error());
        }
        let mine = Owned(mine);
        let flags = DISABLE_MAX_PRIVILEGE | WRITE_RESTRICTED | LUA_TOKEN;
        let made = CreateRestrictedToken(
            mine.0,
            flags,
            off.len() as u32,
            off.as_ptr(),
            0,
            null(),
            only.len() as u32,
            only.as_ptr(),
            &mut limited,
        );
        if made == 0 {
            return Err(last_error());
        }
        let limited = Owned(limited);
        // Without the session, what the command makes is for itself alone.
        let who = access::entries(&[account, &system], GENERIC_ALL, Right::Change, false);
        let list = List::new(null(), &who)?;
        let default = TOKEN_DEFAULT_DACL {
            DefaultDacl: list.as_ptr(),
        };
        let size = size_of::<TOKEN_DEFAULT_DACL>() as u32;
        let set = SetTokenInformation(
            limited.0,
            TokenDefaultDacl,
            (&raw const default).cast(),
            size,
        );
        if set == 0 {
            return Err(last_error());
        }
        Ok(limited)
    }
}

/// What ends with this process, and has limits.
/// Another handle of this process to the same `job`, with the same rights.
fn duplicate(job: &Owned) -> Result<Owned, u32> {
    let mut copy: HANDLE = null_mut();
    // SAFETY: both handles are of this process; `copy` receives a new one, owned below.
    let done = unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            job.0,
            GetCurrentProcess(),
            &mut copy,
            0,
            0,
            DUPLICATE_SAME_ACCESS,
        )
    };
    if done == 0 {
        return Err(last_error());
    }
    Ok(Owned(copy))
}

fn job() -> Result<Owned, u32> {
    // SAFETY: the structures are the ones for their classes, and zero is valid for the rest
    // of their fields. No other process can open the job: it has no name.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(last_error());
        }
        let job = Owned(job);
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
            | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
        limits.BasicLimitInformation.ActiveProcessLimit = MAX_PROCESSES;
        let screen = JOBOBJECT_BASIC_UI_RESTRICTIONS {
            UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                | JOB_OBJECT_UILIMIT_EXITWINDOWS
                | JOB_OBJECT_UILIMIT_GLOBALATOMS
                | JOB_OBJECT_UILIMIT_HANDLES
                | JOB_OBJECT_UILIMIT_READCLIPBOARD
                | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
        };
        let ok = SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of_val(&limits) as u32,
        ) != 0
            && SetInformationJobObject(
                job.0,
                JobObjectBasicUIRestrictions,
                (&raw const screen).cast(),
                size_of_val(&screen) as u32,
            ) != 0;
        if ok { Ok(job) } else { Err(last_error()) }
    }
}

/// Runs this program again as `start`, with the rights of `token`, in `job`, and waits.
fn start(request: &Request, token: &Owned, job: &Owned, desktop: &Desktop) -> Result<i32, u32> {
    let io_error = |e: io::Error| e.raw_os_error().unwrap_or(0) as u32;
    let program = std::env::current_exe().map_err(io_error)?;
    let program = program.to_str().ok_or(0u32)?;
    // The command goes through the environment: a command line would need quoting here.
    let argv = serde_json::to_string(&request.argv).map_err(|_| 0u32)?;
    let mut environment = environment(request);
    environment.push((ARGV.into(), argv));
    // Windows wants them sorted, without regard to upper and lower case.
    environment.sort_by_key(|(name, _)| name.to_uppercase());
    let mut block: Vec<u16> = Vec::new();
    for (name, value) in environment {
        block.extend(wide(&format!("{name}={value}")));
    }
    block.push(0);

    let nothing = fs::File::open("NUL").map_err(io_error)?;
    let output = io::stdout();
    let (nothing, output) = (nothing.as_raw_handle(), output.as_raw_handle());
    let mut line = wide(&format!("\"{program}\" start"));
    let mut desktop = wide(&desktop.name()?);
    let (program, root) = (wide(program), wide(request.root.to_str().ok_or(0u32)?));
    let inherited: [HANDLE; 2] = [nothing, output];
    let jobs: [HANDLE; 1] = [job.0];
    // SAFETY: every pointer is to something that outlives the calls, strings end with zeros,
    // and the sizes are those of the arrays. The list of attributes has the size Windows
    // asked for, aligned to 8 bytes.
    unsafe {
        for handle in inherited {
            if SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
                return Err(last_error());
            }
        }
        let mut size = 0;
        InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
        let mut memory = vec![0u64; size.div_ceil(8)];
        let attributes = memory.as_mut_ptr().cast();
        if InitializeProcThreadAttributeList(attributes, 2, 0, &mut size) == 0 {
            return Err(last_error());
        }
        let set = |attribute: u32, value: &[HANDLE]| {
            UpdateProcThreadAttribute(
                attributes,
                0,
                attribute as usize,
                value.as_ptr().cast(),
                size_of_val(value),
                null_mut(),
                null(),
            ) != 0
        };
        // Only these two handles, so not the pipe for the report; and in the job from the
        // first moment.
        let mut result = Err(0);
        if set(PROC_THREAD_ATTRIBUTE_HANDLE_LIST, &inherited)
            && set(PROC_THREAD_ATTRIBUTE_JOB_LIST, &jobs)
        {
            let mut info: STARTUPINFOEXW = std::mem::zeroed();
            info.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            info.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            info.StartupInfo.hStdInput = nothing;
            info.StartupInfo.hStdOutput = output;
            info.StartupInfo.hStdError = output;
            info.StartupInfo.lpDesktop = desktop.as_mut_ptr();
            info.lpAttributeList = attributes;
            let mut process: PROCESS_INFORMATION = std::mem::zeroed();
            let made = CreateProcessAsUserW(
                token.0,
                program.as_ptr(),
                line.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT | EXTENDED_STARTUPINFO_PRESENT,
                block.as_ptr().cast(),
                root.as_ptr(),
                (&raw const info.StartupInfo).cast(),
                &mut process,
            );
            result = if made == 0 {
                Err(last_error())
            } else {
                drop(Owned(process.hThread));
                Ok(Owned(process.hProcess))
            };
        }
        DeleteProcThreadAttributeList(attributes);
        let process = result?;
        let mut code = 0;
        if WaitForSingleObject(process.0, INFINITE) != WAIT_OBJECT_0
            || GetExitCodeProcess(process.0, &mut code) == 0
        {
            return Err(last_error());
        }
        Ok(code as i32)
    }
}

/// The variable that carries the command to the second program.
const ARGV: &str = "KNURL_SANDBOX_COMMAND";

/// The account's own environment, with the user's `PATH` and the request's `home` for everything that a
/// program may want to keep. Nothing else of the user's comes along: it may hold secrets.
fn environment(request: &Request) -> Vec<(String, String)> {
    let mut set: Vec<(&str, String)> = vec![
        ("PATH", request.path.clone()),
        // `git status` writes to `.git` when it can; the folder belongs to the user, which
        // git would refuse.
        ("GIT_OPTIONAL_LOCKS", "0".into()),
        ("GIT_CONFIG_COUNT", "1".into()),
        ("GIT_CONFIG_KEY_0", "safe.directory".into()),
        (
            "GIT_CONFIG_VALUE_0",
            request.root.to_string_lossy().replace('\\', "/"),
        ),
        ("NO_COLOR", "1".into()),
        ("PYTHONUTF8", "1".into()),
    ];
    let home = &request.home;
    let folder = |name: &str| home.join(name).to_string_lossy().into_owned();
    for name in ["USERPROFILE", "HOME"] {
        set.push((name, home.to_string_lossy().into_owned()));
    }
    for (name, dir) in [
        ("APPDATA", "Roaming"),
        ("LOCALAPPDATA", "Local"),
        ("TEMP", "Temp"),
        ("TMP", "Temp"),
    ] {
        set.push((name, folder(dir)));
    }
    for (name, value) in &request.variables {
        set.push((name, value.clone()));
    }
    let own = std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
        .filter(|(name, _)| !set.iter().any(|(s, _)| s.eq_ignore_ascii_case(name)))
        // `HOMEDRIVE` and `HOMEPATH` would lead to the account's folder; "=C:" is Windows' own.
        .filter(|(name, _)| !name.starts_with("HOME") && !name.starts_with('='))
        .collect::<Vec<_>>();
    let set = set
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value));
    own.into_iter().chain(set).collect()
}

/// `knurl-sandbox start`: runs the command in [`ARGV`], with the command's rights.
pub fn start_command() -> ExitCode {
    let argv: Option<Vec<String>> = std::env::var(ARGV)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
    let Some((program, arguments)) = argv.as_deref().and_then(<[String]>::split_first) else {
        println!("knurl-sandbox: there is no command");
        return ExitCode::FAILURE;
    };
    let found = match program.contains(['/', '\\']) {
        // Of the project, unless it is a whole path.
        true => std::env::current_dir().ok().map(|dir| dir.join(program)),
        false => procs::find_program(program),
    };
    let Some(path) = found else {
        println!(
            "knurl-sandbox: {program} was not found on PATH in a folder that the sandbox may \
             read. For a program that is installed for one user only, that user can open its \
             folder with \"Agent: Let Commands Read Folders\" in Knurl's command palette."
        );
        // As shells do.
        return ExitCode::from(127);
    };
    let status = std::process::Command::new(path)
        .args(arguments)
        .env_remove(ARGV)
        .stdin(Stdio::null())
        .status();
    match status.map(|status| status.code().unwrap_or(1)) {
        // `ExitCode` has room for 8 bits only.
        Ok(code) => std::process::exit(code),
        Err(e) => {
            println!("knurl-sandbox: {program} could not be started: {e}");
            ExitCode::from(126)
        }
    }
}
