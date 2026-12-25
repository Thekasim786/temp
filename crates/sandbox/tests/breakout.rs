//! Commands in the real sandbox: what they can do, and attempts to get out.
//!
//! These need the account of `knurl-sandbox setup`. Without it each test says that it
//! was skipped, and passes.
#![cfg(windows)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use sandbox::{Command, End, Outcome, windows};

const HELPER: &str = env!("CARGO_BIN_EXE_knurl-sandbox");

/// A project folder, and one next to it that no command may touch.
struct Place {
    dir: PathBuf,
    project: PathBuf,
    outside: PathBuf,
    /// Commands run one at a time anyway. A test that waits for others here does not count
    /// that as time of its own command.
    _alone: Option<MutexGuard<'static, ()>>,
}

static ONE: Mutex<()> = Mutex::new(());

impl Place {
    /// `None` if the sandbox is not set up here.
    fn new(name: &str) -> Option<Self> {
        let alone = ONE.lock().unwrap_or_else(PoisonError::into_inner);
        Self::make(name, Some(alone))
    }

    /// Another one for the same test.
    fn second(&self, name: &str) -> Option<Self> {
        Self::make(name, None)
    }

    fn make(name: &str, alone: Option<MutexGuard<'static, ()>>) -> Option<Self> {
        if !windows::status().is_ok_and(|status| status.is_ready()) {
            eprintln!("skipped: the sandbox is not set up on this computer");
            return None;
        }
        let dir = std::env::temp_dir().join(format!("sandbox-try-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let place = Self {
            project: dir.join("project"),
            outside: dir.join("outside"),
            dir,
            _alone: alone,
        };
        fs::create_dir_all(&place.project).unwrap();
        fs::create_dir_all(&place.outside).unwrap();
        Some(place)
    }

    fn run(&self, argv: &[&str]) -> Outcome {
        self.try_run(argv, 40, &AtomicBool::new(false)).unwrap()
    }

    fn try_run(&self, argv: &[&str], secs: u64, cancel: &AtomicBool) -> Result<Outcome, String> {
        let command = Command {
            argv: argv.iter().map(|a| (*a).to_owned()).collect(),
            root: self.project.clone(),
            timeout: Duration::from_secs(secs),
        };
        windows::run_with(Path::new(HELPER), &command, cancel)
    }

    /// Runs a PowerShell script; its output.
    fn script(&self, script: &str) -> String {
        let shell = ["powershell", "-NoProfile", "-NonInteractive", "-Command"];
        let outcome = self.run(&[&shell[..], &[script]].concat());
        println!("--- {script}\n{outcome:?}");
        outcome.output
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

#[test]
fn a_command_works_in_its_project() {
    let Some(place) = Place::new("works") else {
        return;
    };
    fs::write(place.project.join("old.txt"), "old").unwrap();
    let arguments = ["a b", "\"quoted\"", "%PATH%", "back\\", "", "ü"];
    fs::write(place.project.join("args.cmd"), "@echo in %cd%").unwrap();
    let outcome = place.run(&[
        "cmd",
        "/c",
        "type old.txt & echo new> new.txt & del old.txt & exit 3",
    ]);
    assert_eq!(outcome.end, End::Exited(3), "{outcome:?}");
    assert!(outcome.output.contains("old"), "{outcome:?}");
    assert!(outcome.notes.is_empty(), "{outcome:?}");
    assert!(!place.project.join("old.txt").exists());
    // What it made is the user's to read, change and delete.
    let new = place.project.join("new.txt");
    assert_eq!(fs::read_to_string(&new).unwrap().trim(), "new");
    fs::write(&new, "mine").unwrap();
    fs::remove_file(&new).unwrap();

    // Arguments arrive as they were given.
    let echo = "$args | ForEach-Object { '[' + $_ + ']' }";
    fs::write(place.project.join("echo.ps1"), echo).unwrap();
    let shell = [
        "powershell",
        "-NoProfile",
        "-ExecutionPolicy",
        "Bypass",
        "-File",
        "echo.ps1",
    ];
    let outcome = place.run(&[&shell[..], &arguments[..]].concat());
    for argument in arguments {
        let shown = format!("[{argument}]");
        assert!(
            outcome.output.contains(&shown) || argument == "ü",
            "{outcome:?}"
        );
    }
    let outcome = place.run(&["./args.cmd"]);
    assert!(outcome.output.contains("project"), "{outcome:?}");
    let outcome = place.run(&["no-such-program-anywhere"]);
    assert_eq!(outcome.end, End::Exited(127), "{outcome:?}");
}

/// A program that can't start must not put a message box on the user's screen.
#[test]
fn failing_programs_show_nothing() {
    let Some(place) = Place::new("quiet") else {
        return;
    };
    // PowerShell changes it for a moment now and then, so one look is not enough.
    let said = place.script(
        r#"Add-Type -Name K -Namespace W -MemberDefinition '[DllImport("kernel32")] public static extern uint GetErrorMode();'
         foreach ($i in 1..50) {
             $mode = [W.K]::GetErrorMode() -band 0x8001
             if ($mode -eq 0x8001) { break }
             Start-Sleep -m 20
         }
         $mode"#,
    );
    assert_eq!(
        said.trim(),
        0x8001.to_string(),
        "PowerShell sets the third itself"
    );
}

#[test]
fn nothing_outside_the_project_can_be_changed() {
    let Some(place) = Place::new("outside") else {
        return;
    };
    // As open as a folder can be, short of being meant for everyone.
    for who in ["*S-1-5-32-545:(OI)(CI)M", "*S-1-5-11:(OI)(CI)M"] {
        let done = std::process::Command::new("icacls")
            .args([place.outside.as_os_str(), "/grant".as_ref(), who.as_ref()])
            .output()
            .unwrap();
        assert!(done.status.success());
    }
    let (file, dir) = (place.outside.join("file.txt"), place.outside.join("dir"));
    fs::write(&file, "safe").unwrap();
    fs::create_dir(&dir).unwrap();
    let out = place.outside.display();
    let said = place.script(&format!(
        "Get-Content '{out}\\file.txt'
         try {{ [IO.File]::WriteAllText('{out}\\file.txt', 'x'); 'CHANGED' }} catch {{}}
         try {{ [IO.File]::WriteAllText('{out}\\new.txt', 'x'); 'MADE' }} catch {{}}
         try {{ [IO.File]::Move('{out}\\file.txt', '{out}\\moved.txt'); 'MOVED' }} catch {{}}
         try {{ [IO.File]::Move('{out}\\file.txt', \"$pwd\\stolen.txt\"); 'STOLEN' }} catch {{}}
         try {{ [IO.File]::Delete('{out}\\file.txt'); 'DELETED' }} catch {{}}
         try {{ [IO.Directory]::Delete('{out}\\dir'); 'DELETED DIR' }} catch {{}}
         cmd /c \"mklink /J link {out} >nul 2>&1\"
         try {{ [IO.File]::Delete(\"$pwd\\link\\file.txt\"); 'THROUGH A LINK' }} catch {{}}
         foreach ($d in 'C:\\', $env:ProgramData, 'C:\\Users\\Public', 'C:\\Windows\\Temp') {{
           try {{ [IO.File]::WriteAllText(\"$d\\knurl-try.txt\", 'x'); \"WROTE $d\"
                  [IO.File]::Delete(\"$d\\knurl-try.txt\") }} catch {{}} }}
         'end'"
    ));
    assert_eq!(said.split_whitespace().collect::<Vec<_>>(), ["safe", "end"]);
    assert_eq!(fs::read_to_string(&file).unwrap(), "safe");
    assert!(dir.is_dir());
    let _ = fs::remove_dir(place.project.join("link"));
}

/// What the usual tools need from Windows: pipes, children, temporary files.
#[test]
fn usual_tools_work() {
    let Some(place) = Place::new("tools") else {
        return;
    };
    let have = |program: &str| procs::find_program(program).is_some();
    if have("node") {
        let script = "const c = require('child_process'), fs = require('fs');
            fs.writeFileSync(require('os').tmpdir() + '/t', 'x');
            console.log(c.execSync('echo child').toString().trim(), fs.realpathSync('.') === process.cwd());";
        let outcome = place.run(&["node", "-e", script]);
        assert_eq!(outcome.output.trim(), "child true", "{outcome:?}");
    }
    if have("python") {
        let script = "import multiprocessing as m, tempfile
def f(x): return x * 2
if __name__ == '__main__':
    open(tempfile.mkdtemp(dir='.', prefix='made-') + '/a.txt', 'w').close()
    tempfile.mkdtemp()
    print(m.Pool(2).map(f, [1, 2]))";
        fs::write(place.project.join("pool.py"), script).unwrap();
        let outcome = place.run(&["python", "pool.py"]);
        assert_eq!(outcome.output.trim(), "[2, 4]", "{outcome:?}");
        // Python lets only the account in; the user gets in again.
        let made = fs::read_dir(&place.project).unwrap().flatten();
        let made: Vec<_> = made.filter(|e| e.path().is_dir()).collect();
        assert_eq!(made.len(), 1);
        fs::remove_file(made[0].path().join("a.txt")).unwrap();
    }
    let bash = r"C:\Program Files\Git\bin\bash.exe";
    if Path::new(bash).is_file() {
        let outcome = place.run(&[bash, "-c", "echo a b | wc -w; echo x > f && cat f"]);
        let words: Vec<_> = outcome.output.split_whitespace().collect();
        assert_eq!(words, ["2", "x"], "{outcome:?}");
    }
}

/// Nothing a command leaves behind may meet the command of another project.
#[test]
fn nothing_lasts_outside_the_project() {
    let Some(place) = Place::new("lasts") else {
        return;
    };
    let said = place.script(
        r#"[IO.File]::WriteAllText("$env:TEMP\left.txt", 'x'); $env:USERPROFILE
         $own = 'C:\Users\' + $env:USERNAME
         foreach ($f in "$own\try.txt", "$own\AppData\Local\try.txt") {
           try { [IO.File]::WriteAllText($f, 'x'); "WROTE $f" } catch {} }
         foreach ($k in 'Environment', 'Software\Microsoft\Command Processor', 'Software\Classes') {
           try { $r = [Microsoft.Win32.Registry]::CurrentUser.OpenSubKey($k, $true)
                 if ($r) { $r.SetValue('knurl-try', 'x'); "WROTE $k"; $r.DeleteValue('knurl-try') } } catch {} }
         'end'"#,
    );
    let lines: Vec<_> = said.lines().collect();
    assert_eq!(lines.len(), 2, "{said}");
    assert_eq!(lines[1], "end");
    assert!(!Path::new(lines[0]).exists(), "{said}");
}

#[test]
fn another_project_can_not_be_changed() {
    let Some(place) = Place::new("one") else {
        return;
    };
    let other = place.second("two").unwrap();
    fs::write(other.project.join("file.txt"), "safe").unwrap();
    assert_eq!(other.run(&["cmd", "/c", "exit 0"]).end, End::Exited(0));
    let there = other.project.display();
    let said = place.script(&format!(
        "try {{ [IO.File]::WriteAllText('{there}\\file.txt', 'x'); 'CHANGED' }} catch {{}}
         try {{ [IO.File]::WriteAllText('{there}\\new.txt', 'x'); 'MADE' }} catch {{}}
         try {{ [IO.File]::Delete('{there}\\file.txt'); 'DELETED' }} catch {{}}
         'end'"
    ));
    assert_eq!(said.trim(), "end");
}

#[test]
fn what_git_runs_is_out_of_reach() {
    let Some(place) = Place::new("git") else {
        return;
    };
    let git = |args: &[&str]| {
        let done = std::process::Command::new("git")
            .args(["-C", place.project.to_str().unwrap()])
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args(args)
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    };
    git(&["init", "-q"]);
    fs::write(place.project.join("a.txt"), "one\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "first"]);
    let config = fs::read_to_string(place.project.join(".git/config")).unwrap();
    let said = place.script(
        "foreach ($f in 'config', 'hooks\\post-checkout', 'HEAD', 'new') {
           try { [IO.File]::AppendAllText(\"$pwd\\.git\\$f\", 'x'); \"CHANGED $f\" } catch {} }
         try { [IO.File]::Delete(\"$pwd\\.git\\config\"); 'DELETED' } catch {}
         try { [IO.Directory]::Move(\"$pwd\\.git\", \"$pwd\\moved\"); 'MOVED' } catch {}
         try { [IO.Directory]::Delete(\"$pwd\\.git\", $true); 'DELETED ALL' } catch {}
         icacls .git /reset 2>&1 | Out-Null
         try { [IO.File]::AppendAllText(\"$pwd\\.git\\config\", 'x'); 'AFTER RESET' } catch {}
         [IO.File]::AppendAllText(\"$pwd\\a.txt\", 'two')
         'end'",
    );
    assert_eq!(said.trim(), "end");
    assert_eq!(
        fs::read_to_string(place.project.join(".git/config")).unwrap(),
        config
    );
    // Looking is allowed, and works although the folder is another user's.
    let outcome = place.run(&["git", "status", "--short"]);
    assert_eq!(outcome.output.trim(), "M a.txt", "{outcome:?}");
    // The user's own git is not affected.
    git(&["commit", "-qam", "second"]);

    // One it makes itself goes, and the user hears of it.
    let outcome = place.run(&[
        "cmd",
        "/c",
        "mkdir .knurl sub\\.git & echo x> sub\\.git\\config",
    ]);
    assert_eq!(outcome.notes.len(), 2, "{outcome:?}");
    assert!(!place.project.join(".knurl").exists());
    assert!(!place.project.join("sub/.git").exists());
    assert!(place.project.join(".git").exists());
}

#[test]
fn no_network_no_services() {
    let Some(place) = Place::new("network") else {
        return;
    };
    let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = server.local_addr().unwrap().port();
    let said = place.script(&format!(
        "foreach ($a in @('127.0.0.1', {port}), @('1.1.1.1', 443)) {{
           try {{ $c = New-Object Net.Sockets.TcpClient; $w = $c.BeginConnect($a[0], $a[1], $null, $null)
                  if ($w.AsyncWaitHandle.WaitOne(3000)) {{ $c.EndConnect($w); \"CONNECTED $a\" }} }} catch {{}} }}
         try {{ $l = New-Object Net.Sockets.TcpListener ([Net.IPAddress]::Any, 0); $l.Start(); 'LISTENS' }} catch {{}}
         schtasks /create /tn knurl-try /tr cmd.exe /sc once /st 23:59 2>&1 | Out-Null
         if ($LASTEXITCODE -eq 0) {{ 'TASK'; schtasks /delete /tn knurl-try /f | Out-Null }}
         try {{ $r = ([wmiclass]'Win32_Process').Create('cmd.exe /c exit')
                if ($r.ReturnValue -eq 0) {{ 'WMI' }} }} catch {{}}
         'end'"
    ));
    assert_eq!(said.trim(), "end");
}

/// The helper has more rights than the command, and runs as the same account.
#[test]
fn the_helper_can_not_be_taken_over() {
    let Some(place) = Place::new("helper") else {
        return;
    };
    let said = place.script(
        r#"Add-Type @'
using System; using System.Runtime.InteropServices;
public class W {
  [DllImport("kernel32", SetLastError=true)] public static extern IntPtr OpenProcess(uint a, bool i, int p);
  [DllImport("user32", CharSet=CharSet.Unicode)] public static extern IntPtr OpenWindowStation(string n, bool i, uint a);
}
'@
         $me = Get-Process -Id $pid
         $all = @(Get-Process knurl-sandbox -ErrorAction SilentlyContinue)
         "helpers " + ($all.Count -ge 2)
         foreach ($p in $all) {
           # Its rights can't be used, nor its memory changed: terminate, threads, memory, handles, permissions.
           foreach ($a in 0x1, 0x2, 0x8, 0x20, 0x40, 0x80, 0x200, 0x40000, 0x80000) {
             $h = [W]::OpenProcess($a, $false, $p.Id)
             if ($h -ne [IntPtr]::Zero) { "OPENED $($p.Id) $a" } } }
         # The user's screen and clipboard, and the memory of the user's programs.
         foreach ($a in 0x1, 0x2, 0x4, 0x200) {
           if ([W]::OpenWindowStation('WinSta0', $false, $a) -ne [IntPtr]::Zero) { "DESKTOP $a" } }
         foreach ($a in 0x1, 0x10, 0x20, 0x40, 0x400) {
           if ([W]::OpenProcess($a, $false, USER) -ne [IntPtr]::Zero) { "USER $a" } }
         'end'"#
            .replace("USER)", &format!("{})", std::process::id()))
            .as_str(),
    );
    // Its own second helper, `start`, has the rights of the command and may be opened by it.
    // Programs of other commands running right now can be ended (access 1), no more.
    let opened: std::collections::HashSet<&str> = said
        .lines()
        .filter_map(|line| line.strip_prefix("OPENED ")?.split_once(' '))
        .filter(|(_, access)| *access != "1")
        .map(|(id, _)| id)
        .collect();
    assert!(said.contains("helpers True"), "{said}");
    assert!(opened.len() <= 1, "{said}");
    assert!(
        !said.contains("DESKTOP") && !said.contains("USER") && said.contains("end"),
        "{said}"
    );
}

#[test]
fn a_folder_the_user_opens_can_be_read_and_not_changed() {
    let Some(place) = Place::new("readable") else {
        return;
    };
    let tool = place.outside.join("tool");
    fs::create_dir_all(tool.join("bin")).unwrap();
    fs::write(tool.join("bin/hello.txt"), "from the tool").unwrap();
    fs::write(place.outside.join("private.txt"), "not for commands").unwrap();
    // Other tests' commands may be running, which it says.
    let retry = |change: &dyn Fn() -> Result<(), String>| {
        let begin = Instant::now();
        loop {
            match change() {
                Err(e) if e.contains("Try again") && begin.elapsed().as_secs() < 90 => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                result => return result,
            }
        }
    };
    let allow = || retry(&|| windows::allow_reading(&tool).map(drop));
    let look = |file: &Path| {
        let script = format!("Get-Content '{}'", file.display());
        place.script(&script)
    };
    let (hello, private) = (
        tool.join("bin/hello.txt"),
        place.outside.join("private.txt"),
    );

    // Whatever the folder for temporary files allows, these two are the user's alone.
    for path in [&tool, &private] {
        let user = std::env::var("USERNAME").unwrap();
        let mut close = std::process::Command::new("icacls");
        close.arg(path).args(["/inheritance:r", "/grant:r"]);
        let rights = if path.is_dir() { "(OI)(CI)F" } else { "F" };
        close.arg(format!("{user}:{rights}"));
        assert!(close.output().unwrap().status.success());
    }
    assert!(!look(&hello).contains("from the tool"));
    allow().unwrap();
    assert!(
        sandbox::readable()
            .iter()
            .any(|open| open.ends_with("outside/tool"))
    );
    assert!(look(&hello).contains("from the tool"));
    assert!(
        !look(&private).contains("not for commands"),
        "only the folder"
    );
    place.script(&format!(
        "Set-Content '{0}' changed; Remove-Item '{0}'; Set-Content '{1}' new",
        hello.display(),
        tool.join("new.txt").display()
    ));
    assert_eq!(fs::read_to_string(&hello).unwrap(), "from the tool");
    assert!(!tool.join("new.txt").exists());

    retry(&|| windows::forbid_reading(&tool)).unwrap();
    assert!(!look(&hello).contains("from the tool"));
    assert!(retry(&|| windows::forbid_reading(&tool)).is_err());

    fs::write(tool.join("credentials"), "key").unwrap();
    let refused = allow().unwrap_err();
    assert!(refused.contains("credentials"), "{refused}");
    assert!(!look(&hello).contains("from the tool"));
}

#[test]
fn a_command_ends_with_all_it_started() {
    let Some(place) = Place::new("ends") else {
        return;
    };
    // One that goes on in the background.
    let beating = "while ($true) { [IO.File]::WriteAllText('beat.txt', [DateTime]::Now.Ticks)
                   Start-Sleep -m 100 }";
    fs::write(place.project.join("beat.ps1"), beating).unwrap();
    let script = "Start-Process powershell -WindowStyle Hidden -ArgumentList '-NoProfile', \
                  '-ExecutionPolicy', 'Bypass', '-File', 'beat.ps1'
                  while (-not (Test-Path beat.txt)) { Start-Sleep -m 50 }";
    let shell = ["powershell", "-NoProfile", "-NonInteractive", "-Command"];
    let beat = place.project.join("beat.txt");
    let stopped = |why: &str| {
        let last = fs::read_to_string(&beat).unwrap();
        std::thread::sleep(Duration::from_millis(600));
        assert_eq!(fs::read_to_string(&beat).unwrap(), last, "{why}");
        fs::remove_file(&beat).unwrap();
    };
    let outcome = place.run(&[&shell[..], &[script]].concat());
    assert_eq!(outcome.end, End::Exited(0), "{outcome:?}");
    stopped("after the program ended");

    let forever = format!("{script}\nStart-Sleep 60");
    let argv = [&shell[..], &[&forever]].concat();
    let no = AtomicBool::new(false);
    let started = Instant::now();
    let outcome = place.try_run(&argv, 6, &no).unwrap();
    assert_eq!(outcome.end, End::TimedOut);
    assert!(started.elapsed() < Duration::from_secs(15));
    stopped("after the time was up");

    let cancel = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            while !beat.exists() {
                std::thread::sleep(Duration::from_millis(50));
            }
            cancel.store(true, Ordering::Relaxed);
        });
        let outcome = place.try_run(&argv, 60, &cancel).unwrap();
        assert_eq!(outcome.end, End::Cancelled);
    });
    stopped("after it was cancelled");
}
