//! `knurl-run`: runs Run Code's steps, or a task, one after another in one terminal.
//!
//! The editor starts this program in a terminal with every step already resolved:
//!
//! ```text
//! knurl-run 4 /usr/bin/gcc main.c -o /home/me/.cache/knurl/run/main 1 /home/me/.cache/knurl/run/main
//! ```
//!
//! `--shown-as TEXT` before the steps prints TEXT for what runs instead of the words
//! themselves, for a command that holds a password.
//!
//! Each step is its word count followed by that many words: an absolute program path,
//! then its arguments. Steps are started with an argument list, never through a shell,
//! so nothing in a file name is ever interpreted. They share this terminal, so a
//! compiler's messages and the program's own output stay on one screen, and the last
//! step can read what is typed. A step that fails ends the run.
//!
//! Ctrl+C reaches the running step (it shares the console) but not this program,
//! which then says how the step ended.

use std::ffi::{OsStr, OsString};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::time::Instant;

/// Followed by the text to show instead of the words of what runs.
const SHOWN_AS: &str = "--shown-as";

/// Most steps in one run (compile, link, run...).
const MAX_STEPS: usize = 8;
/// Most words in one step.
const MAX_WORDS: usize = 256;

/// Exit code when the arguments are wrong or a step could not be started.
const EXIT_USAGE: i32 = 125;
const EXIT_NOT_STARTED: i32 = 127;

#[derive(Debug, PartialEq, Eq)]
struct Step {
    program: PathBuf,
    args: Vec<OsString>,
}

fn main() {
    let mut args = std::env::args_os().skip(1).peekable();
    let shown_as = args
        .next_if(|a| a == SHOWN_AS)
        .map(|_| args.next().unwrap_or_default());
    let steps = match parse(args) {
        Ok(steps) => steps,
        Err(err) => {
            eprintln!("knurl-run: {err}");
            eprintln!(
                "usage: knurl-run [--shown-as TEXT] COUNT PROGRAM [ARG...] [COUNT PROGRAM [ARG...]]..."
            );
            std::process::exit(EXIT_USAGE);
        }
    };
    // A handler (not "ignore", which programs would inherit) keeps this program
    // alive while Ctrl+C stops the step.
    let _ = ctrlc::set_handler(|| {});
    let colors = enable_colors();
    std::process::exit(run(&steps, shown_as.as_deref(), colors));
}

/// Runs `steps` in order and returns the exit code to end with: the first failing
/// step's, or the last step's.
fn run(steps: &[Step], shown_as: Option<&OsStr>, colors: bool) -> i32 {
    let started = Instant::now();
    for step in steps {
        let shown = shown_as.map_or_else(|| describe(step), display);
        note(Tone::Info, &format!("[Running] {shown}"), colors);
        let status = command(step).status();
        let seconds = started.elapsed().as_secs_f64();
        match status {
            Err(err) => {
                let message = format!(
                    "[Error] could not start {}: {err}",
                    display(step.program.as_os_str())
                );
                note(Tone::Failure, &message, colors);
                return EXIT_NOT_STARTED;
            }
            Ok(status) if !status.success() => {
                let how = match status.code() {
                    Some(code) => format!("exited with code={code}"),
                    None => "was stopped by a signal".to_string(),
                };
                note(
                    Tone::Failure,
                    &format!("[Done] {how} in {seconds:.3} seconds"),
                    colors,
                );
                return status.code().unwrap_or(1);
            }
            Ok(_) => {}
        }
    }
    let seconds = started.elapsed().as_secs_f64();
    note(
        Tone::Success,
        &format!("[Done] exited with code=0 in {seconds:.3} seconds"),
        colors,
    );
    0
}

/// The step as a command. Arguments are passed as a list, except the line after cmd's
/// `/c`: cmd does not read quotes the way other programs do, so escaping them as for
/// those would change the line. It gets the line as it is, in the pair of quotes it
/// takes off itself.
fn command(step: &Step) -> Command {
    let mut command = Command::new(&step.program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let is_cmd = (step.program.file_stem()).is_some_and(|s| s.eq_ignore_ascii_case("cmd"));
        if is_cmd
            && let [before @ .., slash_c, line] = &step.args[..]
            && slash_c.eq_ignore_ascii_case("/c")
        {
            let mut quoted = OsString::from("\"");
            quoted.push(line);
            quoted.push("\"");
            command.args(before).arg(slash_c).raw_arg(quoted);
            return command;
        }
    }
    command.args(&step.args);
    command
}

/// Reads the steps: each is a word count, then that many words.
fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Vec<Step>, String> {
    let mut steps = Vec::new();
    while let Some(count) = args.next() {
        if steps.len() == MAX_STEPS {
            return Err(format!("at most {MAX_STEPS} steps can be run"));
        }
        let count = count
            .to_str()
            .filter(|c| !c.is_empty() && c.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|c| c.parse::<usize>().ok())
            .filter(|c| (1..=MAX_WORDS).contains(c))
            .ok_or_else(|| format!("a step must start with its word count (1 to {MAX_WORDS})"))?;
        let mut words: Vec<OsString> = args.by_ref().take(count).collect();
        if words.len() != count {
            return Err("the last step has fewer words than its count says".into());
        }
        let program = PathBuf::from(words.remove(0));
        // A relative name could be looked up in the current folder, which belongs to
        // the project being run: the editor always gives the full path.
        if !program.is_absolute() {
            return Err(format!(
                "{} is not a full path",
                display(program.as_os_str())
            ));
        }
        steps.push(Step {
            program,
            args: words,
        });
    }
    if steps.is_empty() {
        return Err("nothing to run".into());
    }
    Ok(steps)
}

/// A step as it is shown: the program's file name and its arguments, quoted where they
/// hold spaces. Only for reading; it is never run.
fn describe(step: &Step) -> String {
    let name = step
        .program
        .file_name()
        .map_or_else(|| step.program.as_os_str(), |n| n);
    let mut text = quoted(name);
    for arg in &step.args {
        text.push(' ');
        text.push_str(&quoted(arg));
    }
    text
}

fn quoted(word: &OsStr) -> String {
    let word = display(word);
    if word.is_empty() || word.contains(char::is_whitespace) {
        format!("\"{word}\"")
    } else {
        word
    }
}

/// `text` without control characters, so a file name cannot send escape sequences to
/// the terminal.
fn display(text: &OsStr) -> String {
    text.to_string_lossy()
        .chars()
        .filter(|c| !c.is_control())
        .collect()
}

#[derive(Clone, Copy)]
enum Tone {
    Info,
    Success,
    Failure,
}

/// Prints one line of our own on a line of its own, dimmed, green or red.
fn note(tone: Tone, text: &str, colors: bool) {
    let mut out = std::io::stdout().lock();
    let line = if colors {
        let sgr = match tone {
            Tone::Info => "\x1b[2m",
            Tone::Success => "\x1b[32m",
            Tone::Failure => "\x1b[31m",
        };
        format!("{sgr}{text}\x1b[0m\n")
    } else {
        format!("{text}\n")
    };
    // Steps write to the same terminal: ours must be out before the next one starts.
    let _ = out.write_all(line.as_bytes());
    let _ = out.flush();
}

/// Turns on escape sequences for the console on Windows (they always work in a Unix
/// terminal). Returns whether colors can be used.
#[cfg(windows)]
fn enable_colors() -> bool {
    use windows_sys::Win32::System::Console::{
        ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_OUTPUT_HANDLE,
        SetConsoleMode,
    };
    // SAFETY: documented console calls on this process's own output handle; the mode
    // is read into a local before it is changed.
    unsafe {
        let handle = GetStdHandle(STD_OUTPUT_HANDLE);
        let mut mode = 0;
        if handle.is_null() || GetConsoleMode(handle, &mut mode) == 0 {
            return false;
        }
        mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0
            || SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0
    }
}

#[cfg(not(windows))]
fn enable_colors() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(list: &[&str]) -> impl Iterator<Item = OsString> {
        list.iter()
            .map(OsString::from)
            .collect::<Vec<_>>()
            .into_iter()
    }

    fn abs(name: &str) -> String {
        if cfg!(windows) {
            format!("C:\\tools\\{name}")
        } else {
            format!("/usr/bin/{name}")
        }
    }

    #[test]
    fn steps_are_read_by_their_counts() {
        let gcc = abs("gcc");
        let out = abs("main");
        let steps = parse(words(&["4", &gcc, "a b.c", "-o", &out, "1", &out])).unwrap();
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].program, PathBuf::from(&gcc));
        // Words are passed through exactly, spaces and all.
        assert_eq!(steps[0].args, ["a b.c", "-o", out.as_str()]);
        assert!(steps[1].args.is_empty());
        assert_eq!(
            describe(&steps[0]).split_once(' ').unwrap().1,
            format!("\"a b.c\" -o {out}")
        );
    }

    #[test]
    fn bad_arguments_are_refused() {
        let node = abs("node");
        assert!(parse(words(&[])).is_err());
        // Counts must be plain numbers in range.
        for count in ["0", "-1", "+1", "x", "", "257", "99999999999999999999"] {
            assert!(parse(words(&[count, &node])).is_err(), "{count}");
        }
        // Fewer words than counted.
        assert!(parse(words(&["3", &node, "a.js"])).is_err());
        // A bare name could be found in the project's folder.
        assert!(parse(words(&["2", "node", "a.js"])).is_err());
        assert!(parse(words(&["2", "./node", "a.js"])).is_err());
        let many: Vec<String> = (0..=MAX_STEPS)
            .flat_map(|_| ["1".into(), node.clone()])
            .collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert!(parse(words(&many)).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn cmd_gets_its_line_with_its_quotes() {
        let step = Step {
            program: std::env::var_os("ComSpec").unwrap().into(),
            args: ["/d", "/s", "/c", r#"echo "a  b"& echo "c""#]
                .map(OsString::from)
                .into(),
        };
        let out = command(&step).output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(text.lines().collect::<Vec<_>>(), ["\"a  b\"", "\"c\""]);
    }

    #[test]
    fn names_cannot_send_escape_sequences() {
        assert_eq!(display(OsStr::new("a\x1b[2Jb\nc")), "a[2Jbc");
    }

    #[test]
    fn a_failing_step_ends_the_run_with_its_code() {
        #[cfg(windows)]
        let (shell, fail, ok): (String, &[&str], &[&str]) = (
            std::env::var("ComSpec").unwrap_or_else(|_| "C:\\Windows\\System32\\cmd.exe".into()),
            &["/d", "/c", "exit /b 7"],
            &["/d", "/c", "exit /b 0"],
        );
        #[cfg(unix)]
        let (shell, fail, ok): (String, &[&str], &[&str]) =
            ("/bin/sh".into(), &["-c", "exit 7"], &["-c", "exit 0"]);
        let step = |args: &[&str]| Step {
            program: shell.clone().into(),
            args: args.iter().map(OsString::from).collect(),
        };
        assert_eq!(run(&[step(ok), step(ok)], None, false), 0);
        assert_eq!(run(&[step(fail), step(ok)], None, false), 7);
        let missing = Step {
            program: PathBuf::from(abs("no-such-program-knurl")),
            args: Vec::new(),
        };
        assert_eq!(run(&[missing], None, false), EXIT_NOT_STARTED);
    }
}
