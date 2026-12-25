//! Tasks VS Code extensions ask to run (`tasks.executeTask`, ADR-032). A program of an
//! extension never starts one: it says what the task runs, and the editor runs it as one of
//! tasks.json, through the same steps, in a terminal of its own.
//!
//! - **Trusted folders only**, as for tasks.json.
//! - **The user decides.** It runs at once only for an extension with full access while the
//!   user waits for one of its commands. Any other time the user is asked first, with the
//!   command as it will start, its folder and the variables it sets; out of the blue the
//!   question waits in the status bar. A command too long to be shown is not run.
//! - **Limits stay limits**: an extension with limits is always asked for, and its tasks run
//!   in the open folder only.
//! - **A task the extension runs itself** (`CustomExecution`, ADR-046) starts no program:
//!   its terminal shows what the extension writes. It is not asked about, and nothing is
//!   saved before it, since nothing of the user's runs.
//!
//! The extension hears when its tasks start and end, also those it made that the user chose
//! in "Run Task".

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::rc::Rc;
use std::sync::atomic::Ordering;

use ::tasks::{Kind, Start, Task, Variables, provided};
use extensions::Access;
use extensions::programs::one_line;
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Context, PromptLevel, SharedString, Window};
use serde_json::{Value, json};

use super::Workspace;
use super::extension_host::Question;
use super::tasks::{Known, Origin, Outcome, read_settings, run_with, told_settings_map};
use crate::extensions::Extensions;
use crate::language_servers::{HostReply, LanguageServers};
use crate::terminal_panel::TaskEnd;
use crate::untrusted_text;

/// Most tasks of extensions followed at once.
const MAX_RUNS: usize = 200;
/// Longest name a host gives a run.
const MAX_EXECUTION: usize = 40;
/// Longest command shown in a question, in characters: a longer one is not run.
const MAX_SHOWN: usize = 4000;

#[derive(Default)]
pub(super) struct ExtensionRuns {
    last: u64,
    /// By host and the host's name for the run: the task's label.
    runs: HashMap<(u64, String), String>,
    /// Runs the extension stopped while the user was still asked about them; the oldest go
    /// first when there are too many.
    stopped: VecDeque<(u64, String)>,
}

/// Who asks to run a task.
pub(super) struct Asked {
    pub host: u64,
    pub access: Access,
    /// The user waits for one of its commands.
    pub acting: bool,
    pub extension: String,
    /// The host's name for the run.
    pub execution: String,
}

/// A task an extension asks to run, ready to start once the user agrees.
pub(super) struct Approval {
    extension: SharedString,
    label: String,
    /// The command as it will start, its folder and its variables.
    shown: String,
    known: Known,
    vars: Variables,
    origin: Origin,
    reply: Rc<HostReply>,
}

/// Whether the user is asked before a task of an extension runs.
fn must_ask(access: Access, acting: bool) -> bool {
    access == Access::Limited || !acting
}

/// Why a request to run a task is refused before anything else, if it is.
fn refused(execution: &str, trusted: Option<bool>, running: usize) -> Option<&'static str> {
    let named = !execution.is_empty()
        && execution.len() <= MAX_EXECUTION
        && execution.chars().all(|c| c.is_ascii_alphanumeric());
    match trusted {
        _ if !named => Some("this is not a name for a run"),
        None => Some("open a folder first: tasks run in folders you trust"),
        Some(false) => Some("tasks run only in folders you trust (Manage Workspace Trust)"),
        Some(true) if running >= MAX_RUNS => Some("too many tasks of extensions run already"),
        Some(true) => None,
    }
}

/// A word as it is shown: quoted if it would not read as one.
fn shown_word(word: &str) -> String {
    let plain = !word.is_empty() && !word.contains(|c: char| c.is_whitespace() || c == '"');
    match plain {
        true => word.to_owned(),
        false => format!("\"{}\"", word.replace('"', "\\\"")),
    }
}

/// What `start` runs, in words for the user: the program as it is found, its arguments, its
/// folder and the variables the task sets (they can change what a program does).
fn shown(start: &Start) -> String {
    let program = start.program.to_string_lossy();
    let words = std::iter::once(program.as_ref()).chain(start.args.iter().map(String::as_str));
    let mut text = words.map(shown_word).collect::<Vec<_>>().join(" ");
    text.push_str(&format!("\n\nin {}", start.cwd.display()));
    for (name, value) in &start.env {
        text.push_str(&format!("\nwith {name}={}", shown_word(value)));
    }
    text
}

/// Whether `cwd` is in `root`, links followed. Disk I/O.
pub(super) fn runs_inside(cwd: &Path, root: &Path) -> bool {
    // One on another computer is not looked at (that alone offers the user's sign-in).
    if fileops::is_other_computer(cwd, Some(root)) {
        return false;
    }
    match (std::fs::canonicalize(cwd), std::fs::canonicalize(root)) {
        (Ok(cwd), Ok(root)) => cwd.starts_with(root),
        _ => false,
    }
}

impl Workspace {
    /// An extension asks to run a task: checked, then run or asked about.
    pub(super) fn execute_extension_task(
        &mut self,
        asked: Asked,
        task: &Value,
        reply: Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let root = self.root(cx);
        let trusted = root.as_deref().map(|root| {
            LanguageServers::global(cx).is_some_and(|s| s.read(cx).trusted_by(root).is_some())
        });
        let running = self.extension_runs.runs.len();
        if let Some(why) = refused(&asked.execution, trusted, running) {
            return reply.refuse(why);
        }
        let (Some(root), Some(mut vars)) = (root, self.launch_variables(cx)) else {
            return reply.refuse("open a folder first: tasks run in folders you trust");
        };
        let name = Extensions::global(cx).and_then(|store| {
            let programs = store.read(cx).programs();
            Some(programs.running(&asked.extension)?.name.clone())
        });
        let Some(name) = name else {
            return reply.refuse("there is no such extension");
        };
        let task = match provided::read(task) {
            Ok(made) => made.task,
            Err(why) => return reply.refuse(&why),
        };
        vars.workspace_folder = root.clone();
        if task.kind == Kind::Custom {
            return self.run_own_extension_task(asked, name, task, vars, reply, window, cx);
        }
        let limited = asked.access == Access::Limited;
        cx.spawn_in(window, async move |this, cx| {
            // Found as it will start: the program on PATH, the shell, the folder.
            let checked = cx
                .background_spawn(async move {
                    let mut known = read_settings();
                    known.settings = told_settings_map(&known.settings);
                    vars.settings = known.settings.clone();
                    let find = &procs::find_program;
                    let start = ::tasks::command::resolve(&task, &vars, find, &known.shell)?
                        .ok_or_else(|| "the task runs nothing".to_owned())?;
                    if limited && !runs_inside(&start.cwd, &root) {
                        return Err(
                            "an extension with limits runs tasks in the open folder only"
                                .to_owned(),
                        );
                    }
                    let shown = shown(&start);
                    if shown.chars().count() > MAX_SHOWN {
                        return Err("its command is too long to be shown, so it is not run".into());
                    }
                    known.tasks.push(task);
                    Ok::<_, String>((known, vars, shown))
                })
                .await;
            let (mut known, vars, shown) = match checked {
                Ok(checked) => checked,
                Err(why) => return reply.refuse(&why),
            };
            let label = known.tasks[0].label.clone();
            let origin = Origin {
                host: asked.host,
                execution: Some(asked.execution),
                ..Origin::default()
            };
            known.origins.insert(label.clone(), origin.clone());
            let approval = Approval {
                extension: name,
                label,
                shown,
                known,
                vars,
                origin,
                reply,
            };
            this.update_in(cx, |this, window, cx| {
                if must_ask(asked.access, asked.acting) {
                    let question = Question::Task(Box::new(approval));
                    this.extension_question(question, asked.acting, window, cx);
                } else {
                    this.run_extension_task(approval, window, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Runs a task an extension runs itself: nothing starts, so nobody is asked.
    #[allow(clippy::too_many_arguments)]
    fn run_own_extension_task(
        &mut self,
        asked: Asked,
        extension: SharedString,
        task: Task,
        vars: Variables,
        reply: Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let mut known = cx
                .background_spawn(async move {
                    let mut known = read_settings();
                    known.settings = told_settings_map(&known.settings);
                    known
                })
                .await;
            known.save_first = false;
            let label = task.label.clone();
            known.tasks.push(task);
            let origin = Origin {
                host: asked.host,
                execution: Some(asked.execution),
                ..Origin::default()
            };
            known.origins.insert(label.clone(), origin.clone());
            let approval = Approval {
                extension,
                label,
                shown: String::new(),
                known,
                vars,
                origin,
                reply,
            };
            this.update_in(cx, |this, window, cx| {
                this.run_extension_task(approval, window, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Asks whether to run a task an extension wants, showing what it runs.
    pub(super) fn ask_to_run_task(
        &mut self,
        approval: Approval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Said by whom, so that no extension can speak for the editor.
        let title = format!("Run a task for {}?", one_line(&approval.extension, 100));
        let label = one_line(&approval.label, 300);
        let detail = format!("“{label}” runs:\n\n{}", approval.shown);
        let detail = untrusted_text::clean(&detail).into_owned();
        let buttons = ["Run", "Cancel"];
        let answer = crate::questions::ask(
            PromptLevel::Warning,
            &title,
            Some(&detail),
            &buttons,
            window,
            cx,
        );
        self.when_answered(window, cx, async move |this, cx| {
            if answer.await != Ok(0) {
                return approval.reply.refuse("the user did not run it");
            }
            this.update_in(cx, |this, window, cx| {
                this.run_extension_task(approval, window, cx)
            })
            .ok();
        });
    }

    fn run_extension_task(
        &mut self,
        approval: Approval,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Approval {
            extension,
            label,
            known,
            vars,
            origin,
            reply,
            ..
        } = approval;
        // Stopped by its extension while the user was asked: it is not run after all.
        let stopped = &mut self.extension_runs.stopped;
        if let Some(execution) = &origin.execution
            && let Some(at) =
                (stopped.iter()).position(|(h, e)| *h == origin.host && e == execution)
        {
            stopped.remove(at);
            return reply.refuse("the task was stopped before it ran");
        }
        reply.answer(json!(true));
        cx.spawn_in(window, async move |this, cx| {
            let outcome = run_with(&this, &known, &label, vars, false, cx).await;
            this.update(cx, |this, cx| {
                // It ended before it started: the extension waits all the same.
                if !origin.followed.load(Ordering::Relaxed)
                    && let Some(execution) = &origin.execution
                {
                    tell_ended(origin.host, execution, None, cx);
                }
                if let Outcome::Failed(problem) = outcome {
                    this.show_message(format!("{extension}: {problem}"), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Tells the extension behind `origin` that its task started, and when it ends. Gives
    /// what to wait on in place of `ended`, and the host's name for the run (`None` if the
    /// host is not told).
    pub(super) fn follow_extension_task(
        &mut self,
        origin: &Origin,
        label: &str,
        started: oneshot::Receiver<Option<u32>>,
        ended: oneshot::Receiver<TaskEnd>,
        cx: &mut Context<Self>,
    ) -> (oneshot::Receiver<TaskEnd>, Option<String>) {
        let client = LanguageServers::global(cx).and_then(|s| s.read(cx).host_client(origin.host));
        let runs = &mut self.extension_runs;
        let (Some(client), true) = (client, runs.runs.len() < MAX_RUNS) else {
            return (ended, None);
        };
        let execution = origin.execution.clone().unwrap_or_else(|| {
            runs.last += 1;
            format!("r{}", runs.last)
        });
        let host = origin.host;
        runs.runs
            .insert((host, execution.clone()), label.to_owned());
        origin.followed.store(true, Ordering::Relaxed);
        let key = origin.key.clone();
        let (tell, told) = oneshot::channel();
        let named = execution.clone();
        cx.spawn(async move |this, cx| {
            let pid = started.await.ok().flatten();
            let about = json!({ "execution": execution, "key": key, "pid": pid });
            let _ = client.notify_raw("knurl/taskStarted", about);
            let end = ended.await;
            let code = match &end {
                Ok(Ok(code)) => *code,
                _ => None,
            };
            let about = json!({ "execution": execution, "code": code });
            let _ = client.notify_raw("knurl/taskEnded", about);
            this.update(cx, |this, _| {
                this.extension_runs.runs.remove(&(host, execution));
            })
            .ok();
            if let Ok(end) = end {
                let _ = tell.send(end);
            }
        })
        .detach();
        (told, Some(named))
    }

    /// An extension stops a task it ran or chose: only one of its own host.
    pub(super) fn terminate_extension_task(
        &mut self,
        host: u64,
        execution: &str,
        cx: &mut Context<Self>,
    ) {
        let key = (host, execution.to_owned());
        let Some(label) = self.extension_runs.runs.get(&key) else {
            // Not started yet: the user may still be asked. Kept so that it never starts.
            let stopped = &mut self.extension_runs.stopped;
            if stopped.len() == MAX_RUNS {
                stopped.pop_front();
            }
            stopped.push_back(key);
            return;
        };
        let Some((panel, _)) = &self.terminal_panel else {
            return;
        };
        let (label, panel) = (label.clone(), panel.clone());
        panel.update(cx, |panel, cx| panel.stop_task(&label, cx));
    }
}

fn tell_ended(host: u64, execution: &str, code: Option<i32>, cx: &App) {
    let client = LanguageServers::global(cx).and_then(|s| s.read(cx).host_client(host));
    if let Some(client) = client {
        let about = json!({ "execution": execution, "code": code });
        let _ = client.notify_raw("knurl/taskEnded", about);
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn the_user_is_asked_unless_waiting_for_an_extension_with_full_access() {
        assert!(!must_ask(Access::Full, true));
        assert!(must_ask(Access::Full, false));
        assert!(must_ask(Access::Limited, true));
        assert!(must_ask(Access::Limited, false));
    }

    #[test]
    fn tasks_run_in_trusted_folders_only_and_are_bounded() {
        assert_eq!(refused("x1", Some(true), 0), None);
        assert!(refused("x1", Some(false), 0).unwrap().contains("trust"));
        assert!(refused("x1", None, 0).unwrap().contains("open a folder"));
        assert!(refused("x1", Some(true), MAX_RUNS).is_some());
        for wrong in ["", "x 1", "x/1", &"x".repeat(MAX_EXECUTION + 1)] {
            assert!(refused(wrong, Some(true), 0).is_some(), "{wrong}");
        }
    }

    #[test]
    fn what_runs_is_shown_as_it_starts() {
        let start = Start {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "echo \"hi\"; rm x".into(), String::new()],
            cwd: PathBuf::from("/p"),
            env: vec![("NODE_OPTIONS".into(), "--require evil.js".into())],
        };
        let text = shown(&start);
        assert!(
            text.starts_with(r#"/bin/sh -c "echo \"hi\"; rm x" """#),
            "{text}"
        );
        assert!(text.contains("in /p"), "{text}");
        assert!(
            text.contains("with NODE_OPTIONS=\"--require evil.js\""),
            "{text}"
        );
    }

    #[test]
    fn a_folder_outside_the_project_is_not_inside() {
        let root = std::env::temp_dir().join(format!("ext-task-{}", std::process::id()));
        let inner = root.join("a");
        std::fs::create_dir_all(&inner).unwrap();
        assert!(runs_inside(&inner, &root));
        assert!(runs_inside(&root, &root));
        assert!(!runs_inside(&inner.join(".."), &inner));
        assert!(!runs_inside(&root.join("missing"), &root));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
