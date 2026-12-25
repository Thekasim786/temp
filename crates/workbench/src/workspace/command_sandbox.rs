//! Setting up, removing and looking at the sandbox that Knurl Agent runs commands in.
//! The work is done by `knurl-sandbox`, which has Windows ask for an administrator.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::{Context, PathPromptOptions, PromptLevel, Window};

use crate::actions::{
    CloseFoldersToCommands, CommandSandboxStatus, LetCommandsReadFolders, RemoveCommandSandbox,
    SetUpCommandSandbox,
};
use crate::child_process::{Finished, Unfinished, beside_editor, run_to_end};
use crate::consent;
use crate::untrusted_text::clean;

use super::Workspace;

const MAX_OUTPUT: u64 = 16 * 1024;
const MAX_ANSWER: usize = 400;
/// Most folders opened at once, so that the question shows all of them.
const MAX_FOLDERS: usize = 8;
/// Windows' question may stay open for a while.
const LIMIT: Duration = Duration::from_secs(10 * 60);

/// Whether `knurl-sandbox` is at work, in any window.
static BUSY: AtomicBool = AtomicBool::new(false);

struct Busy;

impl Busy {
    fn start() -> Option<Self> {
        (!BUSY.swap(true, Ordering::Relaxed)).then_some(Self)
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        BUSY.store(false, Ordering::Relaxed);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Job {
    SetUp,
    Remove,
    /// Open folders of installed programs for reading.
    Allow,
    ForbidAll,
    Status,
}

struct Question {
    level: PromptLevel,
    title: &'static str,
    detail: &'static str,
    yes: &'static str,
}

impl Job {
    /// The argument of `knurl-sandbox`.
    fn word(self) -> &'static str {
        match self {
            Job::SetUp => "setup",
            Job::Remove => "remove",
            Job::Allow => "allow",
            Job::ForbidAll => "forbid-all",
            Job::Status => "status",
        }
    }

    fn question(self) -> Option<Question> {
        match self {
            Job::SetUp => Some(Question {
                level: PromptLevel::Info,
                title: "Set up the sandbox for commands of Knurl Agent?",
                detail: "Knurl Agent can then run programs such as your tests, and asks you \
                    before each one. This changes Windows as follows, and Windows will ask for an \
                    administrator:\n\n\
                    \u{2022} A new local account without administrator rights. Its random \
                    password is kept in your Windows Credential Manager. The account is hidden \
                    from the sign-in screen.\n\
                    \u{2022} Six network filters that block all connections of that account. They \
                    change nothing for you or for other accounts.\n\n\
                    \u{201c}Agent: Remove Command Sandbox\u{201d} undoes it. Do that before you \
                    uninstall Knurl: the uninstaller leaves the account in place.",
                yes: "Set Up",
            }),
            Job::Remove => Some(Question {
                level: PromptLevel::Warning,
                title: "Remove the sandbox for commands of Knurl Agent?",
                detail: "This deletes the sandbox's Windows account with its folder, its password \
                    and its network filters. Windows will ask for an administrator. Knurl \
                    Agent can't run programs afterwards; your projects stay as they are.",
                yes: "Remove",
            }),
            Job::Allow => Some(Question {
                level: PromptLevel::Warning,
                title: "Let commands of Knurl Agent read these folders?",
                detail: "Every command can then read all files in them, but not change them. \
                    What a command reads can reach the AI model, so choose folders of installed \
                    programs only, never ones with private files.\n\n\
                    Of Rust's .cargo folder only the programs and the downloaded packages are \
                    opened; your sign-in to registries stays closed. Rust's compiler still can't \
                    run in the sandbox.\n\n\
                    \u{201c}Agent: Close Folders to Commands\u{201d} undoes it.",
                yes: "Let Them Read",
            }),
            Job::ForbidAll | Job::Status => None,
        }
    }
}

/// `detail` of a question, with the folders it is about before it.
fn with_folders(detail: &str, folders: &[PathBuf]) -> String {
    let mut text = String::new();
    for folder in folders {
        text.push_str(&clean(&folder.to_string_lossy()).replace(['\n', '\t'], "\u{fffd}"));
        text.push('\n');
    }
    if !folders.is_empty() {
        text.push('\n');
    }
    text + detail
}

/// What to tell the user once `knurl-sandbox` ended.
fn told(job: Job, result: Result<Finished, Unfinished>) -> String {
    let done = match result {
        Ok(done) => done,
        Err(Unfinished::TooSlow) => {
            return "The command sandbox took too long to answer. \u{201c}Agent: Command Sandbox \
                    Status\u{201d} shows where it stands."
                .into();
        }
        Err(Unfinished::Failed(e)) => return format!("knurl-sandbox could not be used: {e}"),
    };
    let text = |bytes: &[u8]| {
        // The program explains itself first; the last line is the result.
        let text = String::from_utf8_lossy(bytes);
        let line = text.lines().rev().find(|l| !l.trim().is_empty());
        let line: String = line.unwrap_or_default().chars().take(MAX_ANSWER).collect();
        clean(line.trim()).into_owned()
    };
    if !done.status.success() {
        let why = text(&done.errors);
        let why = why.strip_prefix("knurl-sandbox: ").unwrap_or(&why);
        return match why.is_empty() {
            true => "The command sandbox failed without a reason.".into(),
            false => format!("Command sandbox: {why}"),
        };
    }
    let answer = text(&done.output);
    match job {
        Job::SetUp => format!("{answer} New chats of Knurl Agent can run commands."),
        Job::Allow => "Commands of Knurl Agent can now read the folders you chose.".into(),
        Job::ForbidAll if answer.is_empty() => "No folders were open to commands.".into(),
        Job::ForbidAll => "Commands can no longer read the folders you had opened.".into(),
        Job::Remove | Job::Status => answer,
    }
}

impl Workspace {
    pub(super) fn set_up_command_sandbox(
        &mut self,
        _: &SetUpCommandSandbox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command_sandbox(Job::SetUp, Vec::new(), window, cx);
    }

    pub(super) fn remove_command_sandbox(
        &mut self,
        _: &RemoveCommandSandbox,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command_sandbox(Job::Remove, Vec::new(), window, cx);
    }

    pub(super) fn command_sandbox_status(
        &mut self,
        _: &CommandSandboxStatus,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command_sandbox(Job::Status, Vec::new(), window, cx);
    }

    pub(super) fn let_commands_read_folders(
        &mut self,
        _: &LetCommandsReadFolders,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: true,
            prompt: Some("Let Commands Read".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(folders))) = chosen.await else {
                return;
            };
            this.update_in(cx, |this, window, cx| match folders.len() {
                0 => {}
                1..=MAX_FOLDERS => this.command_sandbox(Job::Allow, folders, window, cx),
                _ => this
                    .notify_message(format!("Choose at most {MAX_FOLDERS} folders at once."), cx),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn close_folders_to_commands(
        &mut self,
        _: &CloseFoldersToCommands,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.command_sandbox(Job::ForbidAll, Vec::new(), window, cx);
    }

    /// Does `job`, with `folders` as what it is about.
    fn command_sandbox(
        &mut self,
        job: Job,
        folders: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !cfg!(windows) {
            self.notify_message(
                "The command sandbox exists only on Windows so far. Knurl Agent runs no \
                 commands on this system."
                    .into(),
                cx,
            );
            return;
        }
        let program = match beside_editor("knurl-sandbox", "sandbox") {
            Ok(program) => program,
            Err(e) => return self.notify_message(e, cx),
        };
        let Some(busy) = Busy::start() else {
            self.notify_message("The command sandbox is being changed already.".into(), cx);
            return;
        };
        let agreed = job.question().map(|q| {
            let detail = with_folders(q.detail, &folders);
            consent::ask(q.level, q.title, &detail, q.yes, "Cancel", window, cx)
        });
        let executor = cx.background_executor().clone();
        cx.spawn_in(window, async move |this, cx| {
            let _busy = busy;
            if let Some(agreed) = agreed
                && !agreed.await
            {
                return;
            }
            let mut command = Command::new(program);
            command.arg(job.word()).args(&folders);
            if matches!(job, Job::Allow | Job::ForbidAll) {
                let message = "Changing what commands can read. Large folders take a few minutes.";
                this.update(cx, |this, cx| this.notify_message(message.into(), cx))
                    .ok();
            }
            let result = run_to_end(executor, command, Vec::new(), MAX_OUTPUT, LIMIT).await;
            let message = told(job, result);
            this.update(cx, |this, cx| this.notify_message(message, cx))
                .ok();
        })
        .detach();
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::os::windows::process::ExitStatusExt;
    use std::process::ExitStatus;

    use super::*;

    fn ended(code: u32, output: &str, errors: &str) -> Result<Finished, Unfinished> {
        Ok(Finished {
            status: ExitStatus::from_raw(code),
            output: output.into(),
            overflow: false,
            errors: errors.into(),
        })
    }

    #[test]
    fn the_result_is_told_without_the_explanation_before_it() {
        let done = told(
            Job::SetUp,
            ended(0, "It changes\n- x\n\nThe sandbox is set up.\n", ""),
        );
        assert!(
            done.starts_with("The sandbox is set up. New chats"),
            "{done}"
        );
        assert_eq!(
            told(Job::Status, ended(0, "The sandbox is not set up.\r\n", "")),
            "The sandbox is not set up."
        );
        let refused = ended(
            1,
            "It changes\n",
            "knurl-sandbox: no administrator agreed\n",
        );
        assert_eq!(
            told(Job::Remove, refused),
            "Command sandbox: no administrator agreed"
        );
        assert!(told(Job::Remove, ended(1, "", "")).contains("without a reason"));
        assert!(told(Job::SetUp, Err(Unfinished::TooSlow)).contains("too long"));
    }

    #[test]
    fn the_question_names_each_folder_on_a_line_of_its_own() {
        let folders = [PathBuf::from(r"C:\a"), PathBuf::from("C:\\b\nC:\\c")];
        let text = with_folders("Why.", &folders);
        assert_eq!(text, "C:\\a\nC:\\b\u{fffd}C:\\c\n\nWhy.");
        assert_eq!(with_folders("Why.", &[]), "Why.");
        let none = told(Job::ForbidAll, ended(0, "", ""));
        assert_eq!(none, "No folders were open to commands.");
    }

    #[test]
    fn only_looking_is_done_without_a_question() {
        assert!(Job::SetUp.question().is_some() && Job::Remove.question().is_some());
        assert!(Job::Allow.question().is_some());
        assert!(Job::Status.question().is_none() && Job::ForbidAll.question().is_none());
        let first = Busy::start();
        assert!(first.is_some() && Busy::start().is_none());
        drop(first);
        assert!(Busy::start().is_some());
    }
}
