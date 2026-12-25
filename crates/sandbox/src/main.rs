//! `knurl-sandbox`: the account that commands of AI agents run as. `setup` and `remove`
//! say what they change, then Windows asks for an administrator. `allow` and `forbid` open
//! and close folders of installed programs for reading. `run` tries a command there.

use std::process::ExitCode;

const USAGE: &str = "usage: knurl-sandbox setup | remove | status | allow FOLDER... | forbid FOLDER... | \
     forbid-all | run FOLDER PROGRAM [ARGUMENT...]";

#[cfg(windows)]
fn main() -> ExitCode {
    use sandbox::windows::{self, Change};

    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let (change, done) = match args[..] {
        ["setup"] => (Change::SetUp, "The sandbox is set up."),
        ["remove"] => (Change::Remove, "The sandbox is removed."),
        ["status"] => {
            return match windows::status() {
                Ok(status) => {
                    let open = sandbox::readable();
                    let open = open.iter().map(|folder| folder.to_string_lossy());
                    match open.collect::<Vec<_>>().join(", ") {
                        open if open.is_empty() => println!("{status}"),
                        // On one line: the editor shows the last.
                        open => println!("{status} Commands may also read {open}."),
                    }
                    ExitCode::SUCCESS
                }
                Err(e) => failed(&e.to_string()),
            };
        }
        ["run", folder, ref argv @ ..] if !argv.is_empty() => return run(folder, argv),
        ["allow", ref folders @ ..] if !folders.is_empty() => return allow(folders),
        ["forbid", ref folders @ ..] if !folders.is_empty() => {
            return forbid(folders.iter().map(Into::into));
        }
        ["forbid-all"] => return forbid(sandbox::readable().into_iter()),
        // The two halves of the helper that `sandbox::run` starts.
        ["inside"] => return windows::inside::main(),
        ["start"] => return windows::inside::start_command(),
        // The part with administrator rights. It has no console anyone sees.
        [word, sid] => {
            return match Change::from_word(word) {
                Some(change) => match windows::apply(change, sid) {
                    Ok(()) => ExitCode::SUCCESS,
                    // `ExitCode` has room for 8 bits only.
                    Err(e) => std::process::exit(e.to_exit_code() as i32),
                },
                None => failed(USAGE),
            };
        }
        _ => return failed(USAGE),
    };
    match windows::account() {
        Ok(account) => println!("{}\n", change.explain(&account)),
        Err(e) => return failed(&e.to_string()),
    }
    match windows::ask_administrator(change) {
        Ok(()) => {
            println!("{done}");
            ExitCode::SUCCESS
        }
        Err(e) => failed(&e),
    }
}

#[cfg(windows)]
fn allow(folders: &[&str]) -> ExitCode {
    for folder in folders {
        match sandbox::windows::allow_reading(folder.as_ref()) {
            Ok(folder) => println!("Commands in the sandbox may read {}.", folder.display()),
            Err(e) => return failed(&e),
        }
    }
    ExitCode::SUCCESS
}

#[cfg(windows)]
fn forbid(folders: impl Iterator<Item = std::path::PathBuf>) -> ExitCode {
    // All of them, also when one can't be closed.
    let mut first = None;
    for folder in folders {
        match sandbox::windows::forbid_reading(&folder) {
            Ok(()) => println!("{} is closed to commands.", folder.display()),
            Err(e) => first = first.or(Some(e)),
        }
    }
    first.map_or(ExitCode::SUCCESS, |e| failed(&e))
}

/// Runs a command as an agent would, to see what it can do there.
#[cfg(windows)]
fn run(folder: &str, argv: &[&str]) -> ExitCode {
    let command = sandbox::Command {
        argv: argv.iter().map(|argument| (*argument).to_owned()).collect(),
        root: folder.into(),
        timeout: sandbox::MAX_TIME,
    };
    // Ctrl+C ends this process, and with it the command.
    match sandbox::run(&command, &std::sync::atomic::AtomicBool::new(false)) {
        Ok(outcome) => {
            print!("{}", outcome.output);
            for note in outcome.notes {
                eprintln!("knurl-sandbox: {note}");
            }
            match outcome.end {
                sandbox::End::Exited(code) => std::process::exit(code),
                end => failed(&format!("the command did not finish: {end:?}")),
            }
        }
        Err(e) => failed(&e),
    }
}

#[cfg(not(windows))]
fn main() -> ExitCode {
    let _ = USAGE;
    failed("there is a sandbox for commands only on Windows so far")
}

fn failed(why: &str) -> ExitCode {
    eprintln!("knurl-sandbox: {why}");
    ExitCode::FAILURE
}
