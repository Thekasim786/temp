//! What a task starts: a program and its arguments, as a list.
//!
//! A "shell" task's line is written for a shell, but most are only a program and plain
//! words (`cargo build`, `npm run build`). Those are started directly: no shell reads
//! them, so nothing in a file name can be taken for a command. Only a line that uses
//! the shell (`a && b`, `> out.txt`, `$HOME`), or names something only the shell knows
//! (`echo`), goes to one, as a single argument.
//!
//! The line itself comes from the project the user trusted. What `${...}` variables
//! put into it does not: a file may be named `x;rm -rf ~`. So a value goes in quoted
//! by us where it is an argument of its own, and where it lands inside the line's own
//! text it may hold only characters no shell gives a meaning. Anything else is refused
//! with a message, not escaped and hoped for.

use std::path::{Path, PathBuf};

use crate::variables::{Piece, Variables, pieces, substitute, substitute_checked};
use crate::{Kind, Task, Word};

/// A shell on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    pub program: PathBuf,
}

/// What to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Start {
    /// A full path.
    pub program: PathBuf,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
}

/// The shells whose rules we know.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flavor {
    Posix,
    PowerShell,
    Cmd,
}

impl Flavor {
    fn of(program: &Path) -> Option<Self> {
        let stem = program.file_stem()?.to_string_lossy().to_lowercase();
        match stem.as_str() {
            "sh" | "bash" | "zsh" | "dash" | "ksh" => Some(Self::Posix),
            "powershell" | "pwsh" => Some(Self::PowerShell),
            "cmd" => Some(Self::Cmd),
            _ => None,
        }
    }

    /// The arguments before the line.
    fn args(self) -> &'static [&'static str] {
        match self {
            Self::Posix => &["-c"],
            Self::PowerShell => &["-NoLogo", "-Command"],
            Self::Cmd => &["/d", "/s", "/c"],
        }
    }

    /// `text` as one word that means only itself.
    fn quote(self, text: &str) -> Result<String, String> {
        match self {
            Self::Posix => Ok(format!("'{}'", text.replace('\'', r"'\''"))),
            Self::PowerShell => {
                // PowerShell ends such text at curly single quotes too.
                let mut out = String::with_capacity(text.len() + 2);
                out.push('\'');
                for c in text.chars() {
                    if matches!(c, '\'' | '\u{2018}'..='\u{201b}') {
                        out.push(c);
                    }
                    out.push(c);
                }
                out.push('\'');
                Ok(out)
            }
            Self::Cmd if text.contains(['"', '%', '\r', '\n']) => Err(format!(
                "{text:?} cannot be passed safely through cmd: quotes, percent signs and line \
                 breaks change meaning there. Use type \"process\"."
            )),
            Self::Cmd => Ok(format!("\"{text}\"")),
        }
    }

    /// Whether a variable's value can stand inside a line's own text, after `before`.
    fn harmless(self, before: &str, value: &str) -> bool {
        let quoted = before.matches('"').count() % 2 == 1
            || (self != Self::Cmd && before.matches('\'').count() % 2 == 1);
        value.chars().all(|c| match c {
            '_' | '-' | '.' | '/' | ':' | '+' => true,
            '\\' => self != Self::Posix,
            '=' | '@' | ',' => self != Self::PowerShell || quoted,
            ' ' => quoted,
            c => c.is_alphanumeric(),
        })
    }
}

/// What `task` starts, or `None` if it only runs others. `find` looks a program up on
/// PATH; `shell` is the user's own. Reads the disk.
pub fn resolve(
    task: &Task,
    vars: &Variables,
    find: &dyn Fn(&str) -> Option<PathBuf>,
    shell: &Shell,
) -> Result<Option<Start>, String> {
    // Never taken for a task that only runs others: it would seem to work and do nothing.
    if let Some(kind) = task.extension_type() {
        return Err(format!(
            "Tasks of type \"{kind}\" come from a VS Code extension, and none that runs \
             here completed this one."
        ));
    }
    // Its extension runs it; starting nothing would seem to work.
    if task.kind == Kind::Custom {
        return Err("Its extension runs this task itself; it starts no program.".into());
    }
    let Some(command) = &task.command else {
        return Ok(None);
    };
    let folder = &vars.workspace_folder;
    let cwd = match &task.cwd {
        // Joining keeps a full path as it is.
        Some(cwd) => folder.join(substitute(cwd, vars)?),
        None => folder.clone(),
    };
    if !cwd.is_dir() {
        return Err(format!(
            "The folder to run it in, {}, does not exist.",
            cwd.display()
        ));
    }
    let env = task
        .env
        .iter()
        .map(|(name, value)| Ok((name.clone(), substitute(value, vars)?)))
        .collect::<Result<Vec<_>, String>>()?;
    let start = |program: PathBuf, args: Vec<String>| {
        Ok(Some(Start {
            program,
            args,
            cwd: cwd.clone(),
            env: env.clone(),
        }))
    };

    let direct = match task.kind {
        Kind::Process => Some(
            std::iter::once(command)
                .chain(&task.args)
                .map(|w| w.text.clone())
                .collect(),
        ),
        Kind::Shell if task.shell.executable.is_some() => None,
        Kind::Shell => plain_words(command, &task.args),
        Kind::Custom => None,
    };
    if let Some(words) = direct {
        let mut words = words
            .iter()
            .map(|w| substitute(w, vars))
            .collect::<Result<Vec<_>, _>>()?;
        let name = words.remove(0);
        match locate(&name, &cwd, find) {
            Some(program) => return start(program, words),
            None if task.kind == Kind::Process => {
                return Err(format!("{name} was not found."));
            }
            // Something the shell has built in, or its own message that it is missing.
            None => {}
        }
    }

    let program = match &task.shell.executable {
        Some(name) => {
            let name = substitute(name, vars)?;
            locate(&name, &cwd, find).ok_or_else(|| format!("The shell {name} was not found."))?
        }
        None if Flavor::of(&shell.program).is_some() => shell.program.clone(),
        // The user's shell has rules of its own; these come with the system.
        None if cfg!(windows) => find("powershell").ok_or("PowerShell was not found.")?,
        None => PathBuf::from("/bin/sh"),
    };
    let flavor = Flavor::of(&program).ok_or_else(|| {
        format!(
            "{} is not a shell Knurl can run tasks in (bash, zsh, sh, PowerShell and cmd are).",
            program.display()
        )
    })?;
    let mut args = match &task.shell.args {
        Some(args) => args
            .iter()
            .map(|a| substitute(a, vars))
            .collect::<Result<Vec<_>, _>>()?,
        None => flavor.args().iter().map(|a| (*a).to_owned()).collect(),
    };
    args.push(line(command, &task.args, vars, flavor)?);
    start(program, args)
}

/// The words of a shell line that a shell would only split at its spaces; `None` if
/// there is anything more in it for a shell to do.
fn plain_words(command: &Word, args: &[Word]) -> Option<Vec<String>> {
    let mut words = if command.literal {
        vec![command.text.clone()]
    } else {
        split_plain(&command.text)?
    };
    if words.first()?.contains('=') {
        // `NAME=value program`
        return None;
    }
    for arg in args {
        if !arg.literal && !arg_is_plain(&arg.text) {
            return None;
        }
        words.push(arg.text.clone());
    }
    Some(words)
}

/// Whether an argument on its own means only itself. One with spaces is quoted, as VS
/// Code does.
fn arg_is_plain(text: &str) -> bool {
    text.contains(char::is_whitespace)
        || pieces(text).all(|piece| match piece {
            Ok(Piece::Text(s)) => !s.contains(special) && !s.contains('"'),
            Ok(Piece::Variable(_)) => true,
            Err(_) => false,
        }) && !text.starts_with(['~', '#'])
}

/// Characters some shell gives a meaning, besides spaces and double quotes.
fn special(c: char) -> bool {
    matches!(
        c,
        '|' | '&' | ';' | '<' | '>' | '(' | ')' | '$' | '`' | '\'' | '%' | '!' | '^' | '{' | '}'
    ) || c.is_control()
        || (!cfg!(windows) && matches!(c, '\\' | '*' | '?' | '[' | ']'))
        || (cfg!(windows) && matches!(c, ',' | '@'))
}

/// Splits a line at its spaces, minding double quotes, if that is all a shell would do.
/// Variables stay whole: what they stand for is never split.
fn split_plain(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut quoted = false;
    let mut last = ' ';
    for piece in pieces(text) {
        match piece.ok()? {
            Piece::Variable(name) => {
                let word = word.get_or_insert_default();
                word.push_str("${");
                word.push_str(name);
                word.push('}');
                last = '}';
            }
            Piece::Text(text) => {
                for c in text.chars() {
                    match c {
                        // `\"` means different things to different programs.
                        '"' if last == '\\' => return None,
                        '"' => {
                            quoted = !quoted;
                            word.get_or_insert_default();
                        }
                        // Inside quotes some of these are plain, but not in every shell.
                        c if special(c) => return None,
                        c if c.is_whitespace() && !quoted => words.extend(word.take()),
                        '~' | '#' if word.is_none() => return None,
                        c => word.get_or_insert_default().push(c),
                    }
                    last = c;
                }
            }
        }
    }
    if quoted {
        return None;
    }
    words.extend(word);
    (!words.is_empty()).then_some(words)
}

/// The line for a shell.
fn line(command: &Word, args: &[Word], vars: &Variables, flavor: Flavor) -> Result<String, String> {
    let raw = |text: &str| {
        substitute_checked(text, vars, |before, name, value| {
            if flavor.harmless(before, value) {
                return Ok(());
            }
            Err(format!(
                "${{{name}}} is {value:?}, which holds characters the shell could take for \
                 commands. Give it as an entry of its own in \"args\", or use type \"process\"."
            ))
        })
    };
    let mut line = if command.literal {
        let word = flavor.quote(&substitute(&command.text, vars)?)?;
        match flavor {
            // Quoted text on its own is only a value there.
            Flavor::PowerShell => format!("& {word}"),
            _ => word,
        }
    } else {
        raw(&command.text)?
    };
    for arg in args {
        line.push(' ');
        if arg.literal || (arg_is_plain(&arg.text) && needs_quotes(&arg.text, vars)?) {
            line.push_str(&flavor.quote(&substitute(&arg.text, vars)?)?);
        } else {
            line.push_str(&raw(&arg.text)?);
        }
    }
    if flavor == Flavor::Cmd && line.contains(['\r', '\n']) {
        return Err("A command for cmd must be a single line.".into());
    }
    Ok(line)
}

/// Whether an argument has to be quoted to stay one word: `-Name` must not be, since
/// PowerShell would no longer see a parameter in it.
fn needs_quotes(text: &str, vars: &Variables) -> Result<bool, String> {
    let value = substitute(text, vars)?;
    let plain =
        |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '=' | '+');
    Ok(value.is_empty() || !value.chars().all(plain))
}

/// The program `name` stands for: on PATH when it is a bare name, relative to `cwd`
/// when it has folders (`./gradlew`, `node_modules/.bin/tsc`). The current folder is
/// never searched for a bare name.
fn locate(name: &str, cwd: &Path, find: &dyn Fn(&str) -> Option<PathBuf>) -> Option<PathBuf> {
    if name.is_empty() {
        return None;
    }
    if !name.contains('/') && !(cfg!(windows) && name.contains(['\\', ':'])) {
        return find(name);
    }
    let path = cwd.join(name);
    if !cfg!(windows) {
        return path.is_file().then_some(path);
    }
    // Without "." and with one kind of slash, as Windows programs expect.
    let path: PathBuf = path.components().collect();
    let runs = |p: &Path| {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
            ["exe", "com", "cmd", "bat"]
                .iter()
                .any(|r| e.eq_ignore_ascii_case(r))
        })
    };
    if runs(&path) {
        return path.is_file().then_some(path);
    }
    // `gradlew` next to `gradlew.bat` is a script for other systems.
    ["exe", "com", "cmd", "bat"].iter().find_map(|extension| {
        let mut with = path.clone().into_os_string();
        with.push(".");
        with.push(extension);
        let with = PathBuf::from(with);
        with.is_file().then_some(with)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) { "C:\\bin" } else { "/bin" }).join(name)
    }

    fn find(name: &str) -> Option<PathBuf> {
        ["cargo", "npm", "bash", "cmd", "pwsh", "powershell"]
            .contains(&name)
            .then(|| tool(name))
    }

    fn vars() -> Variables {
        Variables {
            workspace_folder: std::env::temp_dir(),
            file: Some(std::env::temp_dir().join("my file.c")),
            selected_text: Some("x; rm -rf ~".into()),
            line: Some(3),
            ..Variables::default()
        }
    }

    fn run_in(shell: &str, task: &str) -> Result<Start, String> {
        let file = crate::parse(&format!("{{\"tasks\": [{task}]}}")).unwrap();
        assert!(file.problems.is_empty(), "{:?}", file.problems);
        let shell = Shell {
            program: tool(shell),
        };
        resolve(&file.tasks[0], &vars(), &find, &shell).map(Option::unwrap)
    }

    /// The line the shell gets; panics if none is used.
    fn shell_line(shell: &str, task: &str) -> Result<String, String> {
        let start = run_in(shell, task)?;
        assert_eq!(start.program, tool(shell), "a shell runs it");
        Ok(start.args.last().unwrap().clone())
    }

    #[test]
    fn plain_lines_need_no_shell() {
        let start = run_in("bash", r#"{"command": "cargo  build \"a b\" --x=1"}"#).unwrap();
        assert_eq!(start.program, tool("cargo"));
        assert_eq!(start.args, ["build", "a b", "--x=1"]);
        // A value stays one word, whatever is in it.
        let start = run_in(
            "bash",
            r#"{"command": "cargo run ${selectedText}", "args": ["${file}", "two words"]}"#,
        )
        .unwrap();
        let file = vars().file.unwrap().to_string_lossy().into_owned();
        assert_eq!(start.args, ["run", "x; rm -rf ~", &file, "two words"]);
    }

    #[test]
    fn lines_for_a_shell_go_to_it_whole() {
        for line in [
            "cargo build && cargo test",
            "cargo build > out.txt",
            "A=1 cargo build",
            "echo hello",
            "cargo 'x'",
            "cargo $HOME",
        ] {
            let task = format!("{{\"command\": {}}}", serde_json::json!(line));
            assert_eq!(shell_line("bash", &task).unwrap(), line);
        }
        let start = run_in("cmd", r#"{"command": "echo hi"}"#).unwrap();
        assert_eq!(start.args, ["/d", "/s", "/c", "echo hi"]);
        assert_eq!(
            shell_line(
                "bash",
                r#"{"command": "echo", "args": ["a b", ">", "o.txt", {"value": "$x", "quoting": "strong"}]}"#
            )
            .unwrap(),
            "echo 'a b' > o.txt '$x'"
        );
        assert_eq!(
            shell_line(
                "pwsh",
                r#"{"command": {"value": "do it", "quoting": "strong"}, "args": ["-Name", "a b’s"]}"#
            )
            .unwrap(),
            "& 'do it' -Name 'a b’’s'"
        );
        // A shell the file names is used even for a plain line.
        let start = run_in(
            "pwsh",
            r#"{"command": "cargo build", "options": {"shell": {"executable": "bash", "args": ["-lc"]}}}"#,
        )
        .unwrap();
        assert_eq!(start.program, tool("bash"));
        assert_eq!(start.args, ["-lc", "cargo build"]);
    }

    #[test]
    fn values_cannot_add_commands_to_a_line() {
        for shell in ["bash", "pwsh", "cmd"] {
            for line in ["echo ${selectedText} && x", "echo \"${selectedText}\" && x"] {
                let task = format!("{{\"command\": {}}}", serde_json::json!(line));
                let error = shell_line(shell, &task).unwrap_err();
                assert!(error.contains("shell could take"), "{shell}: {error}");
            }
            // A space splits a word unless it is quoted.
            let line = |quote: &str| {
                format!(
                    "{{\"command\": {}}}",
                    serde_json::json!(format!("echo {quote}${{fileBasename}}{quote} && x"))
                )
            };
            assert!(shell_line(shell, &line("")).is_err());
            assert_eq!(
                shell_line(shell, &line("\"")).unwrap(),
                "echo \"my file.c\" && x"
            );
            assert_eq!(
                shell_line(shell, r#"{"command": "echo ${lineNumber} && x"}"#).unwrap(),
                "echo 3 && x"
            );
        }
        // On its own it is quoted, or refused where that is not enough.
        let own = r#"{"command": "echo", "args": ["${selectedText}"]}"#;
        assert_eq!(shell_line("bash", own).unwrap(), "echo 'x; rm -rf ~'");
        assert_eq!(shell_line("cmd", own).unwrap(), "echo \"x; rm -rf ~\"");
        for bad in ["a\"b", "%PATH%", "a\nb"] {
            assert!(Flavor::Cmd.quote(bad).is_err(), "{bad}");
        }
        assert_eq!(Flavor::Posix.quote("it's").unwrap(), r"'it'\''s'");
    }

    #[test]
    fn processes_get_their_arguments_unchanged() {
        let start = run_in(
            "bash",
            r#"{"type": "process", "command": "npm", "args": ["a && b", "$HOME", "${selectedText}"],
                "options": {"env": {"LINE": "${lineNumber}"}}}"#,
        )
        .unwrap();
        assert_eq!(start.program, tool("npm"));
        assert_eq!(start.args, ["a && b", "$HOME", "x; rm -rf ~"]);
        assert_eq!(start.env, [("LINE".to_owned(), "3".to_owned())]);
        let error = run_in("bash", r#"{"type": "process", "command": "nope"}"#).unwrap_err();
        assert!(error.contains("not found"));
        let error = run_in(
            "bash",
            r#"{"command": "npm", "options": {"cwd": "no/such/folder"}}"#,
        )
        .unwrap_err();
        assert!(error.contains("does not exist"));
        assert!(run_in("bash", r#"{"command": "npm ${nope}"}"#).is_err());
    }

    #[test]
    fn programs_in_the_project_need_their_folder_named() {
        let dir = std::env::temp_dir().join(format!("tasks-locate-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        for name in ["bin/tool", "bin/tool.cmd", "here", "here.exe"] {
            std::fs::write(dir.join(name), "").unwrap();
        }
        let found = locate("bin/tool", &dir, &find).unwrap();
        let expected = if cfg!(windows) { "tool.cmd" } else { "tool" };
        assert_eq!(found.file_name().unwrap(), expected);
        assert!(found.is_absolute());
        assert!(locate("./here", &dir, &find).is_some());
        // A bare name is not looked for in the project.
        assert!(locate("here", &dir, &find).is_none());
        assert!(locate("bin/none", &dir, &find).is_none());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
