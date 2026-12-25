//! The agent's tool for running a program, in the sandbox only: without one it is not
//! offered at all. The user sees each command in full before it runs.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use agent::Workspace;
use agent::tools::{Access, Registry, Tool, ToolContext, ToolOutput, arguments};
use agent_providers::ToolSpec;
use sandbox::{Command, End, MAX_ARGUMENT_BYTES, MAX_ARGUMENTS, MAX_TIME, Outcome};
use serde::Deserialize;
use serde_json::{Value, json};

pub const NAME: &str = "run_command";

const DEFAULT_SECONDS: u64 = 120;
/// Longest command the user is asked about, in characters as shown. The editor shows that
/// much whole; a longer one is refused, not cut.
const MAX_SHOWN: usize = 8_000;

/// Adds the tool to `registry`, or says why commands can't be run.
pub fn add_to(registry: &mut Registry) -> Result<(), String> {
    sandbox::ready()?;
    registry.add(Box::new(RunCommand::new(sandbox::run)));
    Ok(())
}

type Run = dyn Fn(&Command, &AtomicBool) -> Result<Outcome, String> + Send + Sync;

pub struct RunCommand {
    run: Box<Run>,
    /// The folders of programs that commands may read, asked for each question.
    readable: fn() -> Vec<PathBuf>,
}

impl RunCommand {
    pub fn new(
        run: impl Fn(&Command, &AtomicBool) -> Result<Outcome, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            run: Box::new(run),
            readable: sandbox::readable,
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Arguments {
    argv: Vec<String>,
    #[serde(default = "default_seconds")]
    timeout_seconds: u64,
}

fn default_seconds() -> u64 {
    DEFAULT_SECONDS
}

/// The arguments, if such a command can be shown to the user and run.
fn checked(input: &Value) -> Result<Arguments, ToolOutput> {
    let call: Arguments = arguments(NAME, input)?;
    let refuse = |why: String| Err(ToolOutput::error(why));
    let max = MAX_TIME.as_secs();
    if call.argv.first().is_none_or(|program| program.is_empty()) {
        return refuse("argv must start with the program to run.".into());
    }
    if !(1..=max).contains(&call.timeout_seconds) {
        return refuse(format!("timeout_seconds must be from 1 to {max}."));
    }
    if call.argv.iter().any(|argument| argument.contains('\0')) {
        return refuse("An argument can't contain a NUL character.".into());
    }
    let bytes: usize = call.argv.iter().map(String::len).sum();
    if call.argv.len() > MAX_ARGUMENTS
        || bytes > MAX_ARGUMENT_BYTES
        || shown(&call.argv).chars().count() > MAX_SHOWN
    {
        return refuse(
            "The command is too long for the user to check. Write a script file in the \
             project and run that."
                .into(),
        );
    }
    Ok(call)
}

/// `argv` so that every argument can be told from the next, and nothing in one can hide or
/// look like something else: plain words as they are, all others in double quotes with
/// backslash escapes.
fn shown(argv: &[String]) -> String {
    let mut text = String::new();
    for argument in argv {
        if !text.is_empty() {
            text.push(' ');
        }
        let plain = |c: char| c.is_ascii_alphanumeric() || "-_./\\:=+,@%~".contains(c);
        if !argument.is_empty() && argument.chars().all(plain) {
            text.push_str(argument);
            continue;
        }
        text.push('"');
        for c in argument.chars() {
            match c {
                '"' | '\\' => text.extend(['\\', c]),
                '\n' => text.push_str("\\n"),
                '\r' => text.push_str("\\r"),
                '\t' => text.push_str("\\t"),
                c if is_clear(c) => text.push(c),
                c => {
                    let _ = write!(text, "\\u{{{:x}}}", u32::from(c));
                }
            }
        }
        text.push('"');
    }
    text
}

/// Whether `c` is seen, and stays where it is: scripts written from left to right, without
/// their invisible characters. Others are shown by number.
fn is_clear(c: char) -> bool {
    matches!(c,
        ' '..='~'
        | '\u{c0}'..='\u{24f}'      // Latin with accents
        | '\u{370}'..='\u{52f}'     // Greek, Cyrillic
        | '\u{900}'..='\u{97f}'     // Devanagari
        | '\u{3041}'..='\u{3096}' | '\u{30a1}'..='\u{30fa}' | '\u{30fc}'
        | '\u{4e00}'..='\u{9fff}' | '\u{ac00}'..='\u{d7a3}')
}

/// The folder without the `\\?\` that Windows puts before resolved paths.
fn folder(path: &Path) -> String {
    let path = path.to_string_lossy();
    let path = match path.strip_prefix(r"\\?\") {
        Some(rest) if !rest.starts_with("UNC\\") => rest,
        _ => &path,
    };
    crate::terminal::clean(path).replace(['\n', '\t'], "\u{fffd}")
}

fn answer(outcome: Outcome, limit: Duration) -> ToolOutput {
    let ended = match outcome.end {
        End::Exited(code @ 0..) => format!("Exit code {code}."),
        // Windows' own codes, for example for a crash, are known by their hexadecimal form.
        End::Exited(code) => format!("Exit code {code} ({code:#x})."),
        End::TimedOut => format!(
            "Stopped: it was still running after {} seconds.",
            limit.as_secs()
        ),
        End::Cancelled => "Stopped: the user cancelled it.".into(),
    };
    let mut text = ended;
    for note in &outcome.notes {
        text.push_str("\nSandbox: ");
        text.push_str(note);
    }
    if outcome.output.trim().is_empty() {
        text.push_str("\nIt printed nothing.");
    } else {
        text.push_str("\nOutput:\n");
        text.push_str(&outcome.output);
    }
    match outcome.end {
        End::Exited(0) => ToolOutput::ok(text),
        _ => ToolOutput::error(text),
    }
}

impl Tool for RunCommand {
    fn name(&self) -> &str {
        NAME
    }

    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: NAME.into(),
            description: "Runs a program in the workspace folder and returns its output and exit \
                code. The user sees the command and is asked first. It runs in a sandbox: there \
                is no network, so nothing can be downloaded or installed; only files in the \
                workspace folder can be changed, and not in .git, so commits don't work. \
                Programs installed in the user's own folder can't be read unless the user opened \
                their folder, and Rust's compiler doesn't run there at all. There is no \
                shell: argv is the program and its arguments, and characters like | > && * mean \
                nothing unless you start a shell yourself, for example [\"cmd\", \"/c\", \"...\"] \
                or [\"powershell\", \"-NoProfile\", \"-Command\", \"...\"]. Prefer the plain \
                program. It gets no input, so don't start programs that ask or that never end."
                .into(),
            schema: json!({
                "type": "object",
                "properties": {
                    "argv": {
                        "type": "array",
                        "items": { "type": "string" },
                        "minItems": 1,
                        "maxItems": MAX_ARGUMENTS,
                        "description": "The program and its arguments, such as [\"npm\", \"test\"]."
                    },
                    "timeout_seconds": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": MAX_TIME.as_secs(),
                        "description": format!("It is stopped after this. {DEFAULT_SECONDS} if left out.")
                    }
                },
                "required": ["argv"],
                "additionalProperties": false
            }),
        }
    }

    fn access(&self) -> Access {
        Access::Execute
    }

    fn check(&self, input: &Value) -> Result<(), ToolOutput> {
        checked(input).map(drop)
    }

    fn describe(&self, input: &Value) -> String {
        match checked(input) {
            Ok(call) => format!("Run {}", shown(&call.argv)),
            Err(_) => "Run a command".into(),
        }
    }

    fn question(&self, input: &Value, workspace: &Workspace) -> String {
        let Ok(call) = checked(input) else {
            return "Run a command".into();
        };
        let mut opened = String::new();
        for path in (self.readable)() {
            opened.push_str("\n- ");
            opened.push_str(&folder(&path));
        }
        if !opened.is_empty() {
            opened.insert_str(0, "\n\nYou also opened these folders for commands to read:");
        }
        format!(
            "Run this command in the sandbox?\n\n{command}\n\n\
             Folder: {folder}\n\
             Time limit: {seconds} seconds\n\n\
             It can change files in this folder, except in .git. It can't open internet \
             connections. Two things stay open: it can read files that every account on this PC \
             may read, and other projects where commands ran before; and it can look up \
             internet names, which could carry a little data out.{opened}",
            command = shown(&call.argv),
            folder = folder(workspace.root()),
            seconds = call.timeout_seconds,
        )
    }

    fn run(&self, input: &Value, context: &ToolContext) -> ToolOutput {
        let call = match checked(input) {
            Ok(call) => call,
            Err(problem) => return problem,
        };
        let command = Command {
            argv: call.argv,
            root: context.workspace.root().to_owned(),
            timeout: Duration::from_secs(call.timeout_seconds),
        };
        match (self.run)(&command, context.cancel) {
            Ok(outcome) => answer(outcome, command.timeout),
            Err(problem) => ToolOutput::error(format!("The command was not run. {problem}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;

    fn words(argv: &[&str]) -> Vec<String> {
        argv.iter().map(|a| (*a).to_owned()).collect()
    }

    #[test]
    fn the_question_names_the_folders_that_the_user_opened() {
        let mut tool = RunCommand::new(|_, _| Err(String::new()));
        let input = json!({ "argv": ["cargo", "test"] });
        tool.readable = Vec::new;
        assert!(
            !tool
                .question(&input, &workspace())
                .contains("You also opened")
        );
        tool.readable = || vec![r"C:\Tools\rust".into()];
        let question = tool.question(&input, &workspace());
        assert!(
            question.ends_with("to read:\n- C:\\Tools\\rust"),
            "{question}"
        );
    }

    fn workspace() -> Workspace {
        Workspace::new(&std::env::temp_dir()).unwrap()
    }

    fn call(result: Result<Outcome, String>, input: Value) -> (ToolOutput, Vec<Command>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let kept = seen.clone();
        let tool = RunCommand::new(move |command, _| {
            kept.lock().unwrap().push(command.clone());
            result.clone()
        });
        let workspace = workspace();
        let context = ToolContext {
            workspace: &workspace,
            cancel: &AtomicBool::new(false),
        };
        let output = tool.run(&input, &context);
        let seen = seen.lock().unwrap().clone();
        (output, seen)
    }

    fn outcome(end: End, output: &str, notes: &[&str]) -> Result<Outcome, String> {
        Ok(Outcome {
            end,
            output: output.into(),
            notes: words(notes),
        })
    }

    #[test]
    fn a_command_is_passed_on_as_it_is_with_its_folder_and_limit() {
        let (output, seen) = call(
            outcome(End::Exited(0), "ok\n", &[]),
            json!({ "argv": ["npm", "run", "a b"] }),
        );
        assert_eq!(output, ToolOutput::ok("Exit code 0.\nOutput:\nok\n"));
        assert_eq!(seen[0].argv, ["npm", "run", "a b"]);
        assert_eq!(seen[0].root, workspace().root());
        assert_eq!(seen[0].timeout, Duration::from_secs(120));
    }

    #[test]
    fn every_way_to_end_is_told_to_the_model() {
        let input = json!({ "argv": ["x"], "timeout_seconds": 5 });
        let told = |result| call(result, input.clone()).0;

        let failed = told(outcome(End::Exited(2), "no such test", &["It made .git."]));
        assert_eq!(
            failed,
            ToolOutput::error("Exit code 2.\nSandbox: It made .git.\nOutput:\nno such test")
        );
        let crashed = told(outcome(End::Exited(0xC000_0005_u32 as i32), "", &[]));
        assert!(crashed.is_error && crashed.content.contains("0xc0000005"));
        assert!(crashed.content.contains("printed nothing"));
        let slow = told(outcome(End::TimedOut, "half", &[]));
        assert!(slow.is_error && slow.content.contains("after 5 seconds"));
        assert!(slow.content.ends_with("half"));
        let cancelled = told(outcome(End::Cancelled, "", &[]));
        assert!(cancelled.is_error && cancelled.content.contains("user cancelled"));
        let missing = told(Err("The sandbox is not set up.".into()));
        assert_eq!(
            missing,
            ToolOutput::error("The command was not run. The sandbox is not set up.")
        );
        let long = told(outcome(End::Exited(0), &"x".repeat(1 << 20), &[]));
        assert!(long.content.len() < agent::tools::MAX_OUTPUT_BYTES + 100);
    }

    #[test]
    fn calls_that_cannot_be_run_or_shown_whole_never_start() {
        for input in [
            json!({}),
            json!({ "argv": [] }),
            json!({ "argv": [""] }),
            json!({ "argv": "npm test" }),
            json!({ "argv": ["a\u{0}b"] }),
            json!({ "argv": ["x"], "timeout_seconds": 0 }),
            json!({ "argv": ["x"], "timeout_seconds": 601 }),
            json!({ "argv": ["x"], "cwd": "/" }),
            json!({ "argv": ["x", "y".repeat(MAX_SHOWN)] }),
            // Short, but long once it is escaped.
            json!({ "argv": ["x", "\u{202e}".repeat(MAX_SHOWN / 4)] }),
            json!({ "argv": vec!["x"; MAX_ARGUMENTS + 1] }),
        ] {
            let tool = RunCommand::new(|_, _| unreachable!());
            assert!(tool.check(&input).unwrap_err().is_error, "{input}");
            let (output, seen) = call(outcome(End::Exited(0), "", &[]), input);
            assert!(output.is_error && seen.is_empty());
        }
    }

    #[test]
    fn arguments_cannot_disguise_themselves() {
        let cases: [(&[&str], &str); 8] = [
            (&["npm", "test"], "npm test"),
            (&["npm test"], r#""npm test""#),
            (&["echo", "", "a"], r#"echo "" a"#),
            (&["a", r#"" b ""#], r#"a "\" b \"""#),
            (&["cmd", "/c", "a\nb\\"], r#"cmd /c "a\nb\\""#),
            (&[r"C:\Tools\x.exe"], r"C:\Tools\x.exe"),
            (
                &["\u{202e}txt\u{200b}", "\u{1b}[2J"],
                r#""\u{202e}txt\u{200b}" "\u{1b}[2J""#,
            ),
            (
                &["Straße", "日本", "\u{5d0}\u{3164}"],
                r#""Straße" "日本" "\u{5d0}\u{3164}""#,
            ),
        ];
        for (argv, expected) in cases {
            assert_eq!(shown(&words(argv)), expected);
        }
    }

    #[test]
    fn the_question_shows_the_whole_command_and_what_stays_open() {
        let tool = RunCommand::new(|_, _| unreachable!());
        let long = "y".repeat(MAX_SHOWN - 10);
        let input = json!({ "argv": ["x", long], "timeout_seconds": 300 });
        assert!(tool.check(&input).is_ok());
        let question = tool.question(&input, &workspace());
        assert!(question.contains(&format!("\nx {long}\n")));
        assert!(question.contains("Time limit: 300 seconds"));
        assert!(question.contains("Folder: ") && !question.contains(r"\\?\"));
        assert!(question.contains("every account on this PC"));
        assert!(question.contains("look up internet names"));
        assert_eq!(tool.access(), Access::Execute);
        assert_eq!(tool.spec().schema["additionalProperties"], false);
    }
}
