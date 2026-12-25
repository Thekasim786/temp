//! Starting a command: this side runs as the user, and starts the helper as the account.

use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use secrets::Secrets;
use windows_sys::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::Threading::{
    CREATE_NO_WINDOW, CreateProcessWithLogonW, PROCESS_INFORMATION, STARTF_USESTDHANDLES,
    STARTUPINFOW, TerminateProcess, WaitForSingleObject,
};

use super::access::{self, Right};
use super::inside::{Report, Request};
use super::project::{self, NO_PROJECT, Project, SLOTS, Turn};
use super::sys::{Owned, Sid, last_error, wide};
use super::tools;
use crate::{Command, End, MAX_TIME, Outcome};

/// The start and the end of the output that are kept.
const KEEP: usize = 128 * 1024;
/// Most that the helper says about itself.
const MAX_REPORT: u64 = 64 * 1024;
const LOOK: u32 = 25;
/// How often to look whether the command before has ended.
const WAIT: Duration = Duration::from_millis(100);
/// How long the output may take to end once every program has.
const LAST_OUTPUT: Duration = Duration::from_secs(5);

/// `knurl-sandbox`, which is installed next to the editor's programs.
pub fn helper() -> Result<PathBuf, String> {
    let name = "knurl-sandbox.exe";
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(name)))
        .filter(|path| path.is_file())
        .ok_or_else(|| format!("{name} was not found next to Knurl; it comes with the editor."))
}

pub fn run(command: &Command, cancel: &AtomicBool) -> Result<Outcome, String> {
    run_with(&helper()?, command, cancel)
}

/// [`run`] with the helper at `helper`.
pub fn run_with(helper: &Path, command: &Command, cancel: &AtomicBool) -> Result<Outcome, String> {
    let name = super::account().map_err(|e| e.to_string())?;
    let failed = |what: &str, code: u32| format!("The sandbox can't run: {what} (error {code}).");
    let account = Sid::of_account(&name).map_err(|e| failed("its account was not found", e))?;
    let turn = loop {
        match Turn::take()? {
            Some(turn) => break turn,
            None if cancel.load(Ordering::Relaxed) => {
                return Ok(Outcome {
                    end: End::Cancelled,
                    output: String::new(),
                    notes: vec!["It did not start: another command was running.".into()],
                });
            }
            None => std::thread::sleep(WAIT),
        }
    };
    let project = Project::open(&turn, &name, &account, &command.root)?;
    // Installed for one user, only that user can read it.
    if access::has(helper, &account, Right::Read) != Ok(true) {
        // Installed for everyone it is not ours to change, and readable anyway.
        let _ = access::set(helper, &[(&account, Right::Read)]);
    }
    // The marks for all other projects, and the one that every command has.
    let marks = (NO_PROJECT..=SLOTS)
        .filter(|slot| *slot != project.slot)
        .map(|slot| Sid::not_for(&name, slot).text());
    let marks = marks.collect::<Result<_, u32>>();
    let request = Request {
        argv: command.argv.clone(),
        root: project.root.clone(),
        home: turn.home(&account)?,
        marks: marks.map_err(|e| failed("its marks", e))?,
        path: std::env::var("PATH").unwrap_or_default(),
        variables: tools::variables(&tools::open(&turn, &account)),
    };
    let mut request = serde_json::to_vec(&request).map_err(|e| e.to_string())?;
    request.push(b'\n');

    let deadline = Instant::now() + command.timeout.min(MAX_TIME);
    let mut started = start(&name, helper)?;
    // The helper ends when this pipe does, also if this process is ended.
    if let Err(e) = started.input.write_all(&request) {
        // SAFETY: the handle is open while `started` lives.
        unsafe { TerminateProcess(started.process.0, 1) };
        return Err(format!("The sandbox's helper did not listen: {e}."));
    }
    let end = loop {
        // SAFETY: the handle is open while `started` lives.
        match unsafe { WaitForSingleObject(started.process.0, LOOK) } {
            WAIT_OBJECT_0 => break None,
            WAIT_TIMEOUT if cancel.load(Ordering::Relaxed) => break Some(End::Cancelled),
            WAIT_TIMEOUT if Instant::now() >= deadline => break Some(End::TimedOut),
            WAIT_TIMEOUT => {}
            _ => break Some(End::Cancelled),
        }
    };
    if end.is_some() {
        // Its job goes with it, and with the job all the command started.
        // SAFETY: as above.
        unsafe {
            TerminateProcess(started.process.0, 1);
            WaitForSingleObject(started.process.0, 5000);
        }
    }
    let output = started.output.recv_timeout(LAST_OUTPUT);
    let report = started.report.recv_timeout(LAST_OUTPUT).unwrap_or_default();
    let mut notes = project.clean(&account);
    if project.too_large {
        notes.push(format!(
            "The project has more than {} folders: .git, .hg, .svn and .knurl folders were \
             looked for in the {0} nearest to the top and closed to commands; any deeper \
             down are not.",
            project::MAX_FOLDERS
        ));
    }
    drop(turn);
    if output.is_err() {
        notes.push("The end of the output was not received.".into());
    }
    let end = match (end, serde_json::from_slice::<Report>(&report)) {
        (Some(end), _) => end,
        (None, Ok(Report::Exited(code))) => End::Exited(code),
        (None, Ok(Report::Failed(why))) => return Err(format!("The sandbox can't run: {why}.")),
        (None, Err(_)) => return Err("The sandbox's helper ended without an answer.".into()),
    };
    Ok(Outcome {
        end,
        output: output.unwrap_or_default(),
        notes,
    })
}

struct Started {
    process: Owned,
    input: std::io::PipeWriter,
    output: mpsc::Receiver<String>,
    report: mpsc::Receiver<Vec<u8>>,
}

fn start(account: &str, helper: &Path) -> Result<Started, String> {
    let pipe = || std::io::pipe().map_err(|e| format!("The sandbox can't run: {e}."));
    let ((their_input, input), (mut output, their_output), (report, their_report)) =
        (pipe()?, pipe()?, pipe()?);
    let password = Secrets::open()
        .and_then(|secrets| secrets.get(super::PASSWORD))
        .map_err(|e| e.to_string())?
        .ok_or("The password of the sandbox account is missing: set it up again.")?;
    let helper = helper.to_str().ok_or("The helper's path is not Unicode.")?;
    let program = wide(helper);
    // A path has no quotes, so these are enough.
    let mut line = wide(&format!("\"{helper}\" inside"));
    let folder = wide(&std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
    // SAFETY: plain data for which zero is valid.
    let mut info: STARTUPINFOW = unsafe { std::mem::zeroed() };
    info.cb = size_of::<STARTUPINFOW>() as u32;
    info.dwFlags = STARTF_USESTDHANDLES;
    info.hStdInput = their_input.as_raw_handle();
    info.hStdOutput = their_output.as_raw_handle();
    info.hStdError = their_report.as_raw_handle();
    // SAFETY: as above.
    let mut process: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: every string ends with a zero and outlives the call, `line` can be written to,
    // and the handles are open. Windows copies the three standard handles, and no others.
    let ok = unsafe {
        CreateProcessWithLogonW(
            wide(account).as_ptr(),
            wide(".").as_ptr(),
            wide(password.expose()).as_ptr(),
            // Not with its profile: what a command changed there would meet the next one.
            0,
            program.as_ptr(),
            line.as_mut_ptr(),
            CREATE_NO_WINDOW,
            null(),
            folder.as_ptr(),
            &info,
            &mut process,
        )
    };
    if ok == 0 {
        let code = last_error();
        return Err(format!(
            "The sandbox can't run: its helper did not start (error {code})."
        ));
    }
    drop(Owned(process.hThread));
    let process = Owned(process.hProcess);
    let (send_output, output_end) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = send_output.send(read_ends(&mut output));
    });
    let (send_report, report_end) = mpsc::channel();
    std::thread::spawn(move || {
        let mut text = Vec::new();
        let _ = report.take(MAX_REPORT).read_to_end(&mut text);
        let _ = send_report.send(text);
    });
    Ok(Started {
        process,
        input,
        output: output_end,
        report: report_end,
    })
}

/// All of `from` as text if it is short, else its first and last [`KEEP`] bytes. Reads on to
/// the end either way: a program whose output nobody takes would stand still.
fn read_ends(from: &mut impl Read) -> String {
    let mut first = Vec::new();
    let mut last = std::collections::VecDeque::new();
    let mut left_out = 0u64;
    let mut buffer = [0; 16 * 1024];
    while let Ok(len @ 1..) = from.read(&mut buffer) {
        let room = (KEEP - first.len()).min(len);
        first.extend_from_slice(&buffer[..room]);
        last.extend(&buffer[room..len]);
        let over = last.len().saturating_sub(KEEP);
        last.drain(..over);
        left_out += over as u64;
    }
    let last = Vec::from(last);
    if left_out == 0 {
        first.extend(last);
        return String::from_utf8_lossy(&first).into_owned();
    }
    format!(
        "{}\n… [{left_out} bytes left out] …\n{}",
        String::from_utf8_lossy(&first),
        String::from_utf8_lossy(&last)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_keeps_its_start_and_end() {
        let short = "a".repeat(KEEP + 10);
        assert_eq!(read_ends(&mut short.as_bytes()), short);
        let long = format!("START{}END", "é".repeat(KEEP * 2));
        let kept = read_ends(&mut long.as_bytes());
        assert!(kept.starts_with("START") && kept.ends_with("END"));
        assert!(kept.len() < 2 * KEEP + 100 && kept.contains("bytes left out"));
    }
}
