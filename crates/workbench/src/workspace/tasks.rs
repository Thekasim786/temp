//! Tasks in the window: choosing one, trust, saving first, asking its questions, and
//! running it with the ones it depends on, each in a terminal of its own. What a task
//! is and what it starts is decided in the `tasks` crate.
//!
//! The tasks VS Code extensions make are listed beside those of tasks.json, and an entry
//! of tasks.json of an extension's type is completed by the extension; both run here the
//! same way. See [`super::extension_tasks`] for the ones an extension asks to run.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use ::tasks::order::{self, Step};
use ::tasks::provided;
use ::tasks::variables::{Input, InputKind};
use ::tasks::{Group, Kind, Reveal, Shell, Task as TaskEntry, TasksFile, Variables};
use futures::StreamExt;
use futures::channel::oneshot;
use futures::future::{Either, select};
use futures::stream::FuturesUnordered;
use gpui::{AsyncWindowContext, WeakEntity};

use super::extension_tasks::runs_inside;
use super::extension_terminals::Kept;
use super::*;
use crate::language_servers::LanguageServers;
use crate::panel_tabs::PanelView;
use crate::quick_input::ListItem;
use crate::run_code::{self, Plan};
use crate::task_problems::Watch;
use crate::terminal_panel::TaskRun;
use refactor::QuickPurpose;

/// Which task a command runs.
#[derive(Clone, Debug)]
pub(super) enum Which {
    /// The default task of a group, or one of the group's if there are several.
    Group(Group),
    /// Asks.
    Pick,
    /// The one run last.
    Last,
}

/// How running a task ended.
pub(super) enum Outcome {
    Succeeded,
    /// Why it failed, as a sentence.
    Failed(String),
    /// The user closed a question or a terminal.
    Cancelled,
}

/// Most tasks of extensions listed at once.
const MAX_PROVIDED: usize = 1000;

/// What a folder's tasks are, read in the background.
pub(super) struct Known {
    /// From tasks.json, then the project's own, then those of extensions.
    pub(super) tasks: Vec<TaskEntry>,
    inputs: Vec<Input>,
    /// What is wrong with tasks.json, if anything.
    problem: Option<String>,
    pub(super) settings: serde_json::Map<String, serde_json::Value>,
    pub(super) shell: Shell,
    /// The tasks an extension made, by label.
    pub(super) origins: HashMap<String, Origin>,
    /// Changed files are saved before the task runs (not for a task an extension runs
    /// itself out of the blue: nothing of the user's runs then).
    pub(super) save_first: bool,
}

/// Where a task an extension made comes from, so that it hears when it starts and ends.
#[derive(Clone, Debug, Default)]
pub(super) struct Origin {
    pub host: u64,
    /// The host's key for a task it made.
    pub key: Option<String>,
    /// The host's name for a run it asked for.
    pub execution: Option<String>,
    /// The host was told that it started.
    pub followed: Arc<AtomicBool>,
}

/// The settings and the shell tasks run with, and no tasks. Blocks: call it off the UI
/// thread.
pub(super) fn read_settings() -> Known {
    let (settings, _) = Settings::load();
    let (shell, _) = ::terminal::shell::resolve(&settings.other);
    Known {
        tasks: Vec::new(),
        inputs: Vec::new(),
        problem: None,
        settings: settings.other,
        shell: Shell {
            program: shell.program,
        },
        origins: HashMap::new(),
        save_first: true,
    }
}

/// Reads `folder`'s tasks. Blocks: call it off the UI thread.
fn read_tasks(folder: &Path) -> Known {
    let (settings, _) = Settings::load();
    let (shell, _) = ::terminal::shell::resolve(&settings.other);
    let (file, problem) = match read_tasks_json(folder) {
        Ok(file) => {
            let problem = file.problems.first().map(|p| format!("tasks.json: {p}"));
            (file, problem)
        }
        Err(problem) => (TasksFile::default(), Some(problem)),
    };
    let mut tasks = file.tasks;
    for task in ::tasks::detect::detect(folder) {
        // One written down for the same thing counts instead.
        if !tasks.iter().any(|t| t.label == task.label) {
            tasks.push(task);
        }
    }
    Known {
        tasks,
        inputs: file.inputs,
        problem,
        settings: settings.other,
        shell: Shell {
            program: shell.program,
        },
        origins: HashMap::new(),
        save_first: true,
    }
}

/// Asks the extensions for their tasks, and to complete the entries of tasks.json of their
/// types. Entries none completed are left out, with why.
async fn ask_extensions(
    this: &WeakEntity<Workspace>,
    known: &mut Known,
    cx: &mut AsyncWindowContext,
) {
    let wanted: Vec<serde_json::Value> = (known.tasks.iter())
        .filter_map(|task| task.definition.clone().map(serde_json::Value::Object))
        .collect();
    let asked = this.update(cx, |_, cx| {
        let servers = LanguageServers::global(cx)?;
        Some(servers.update(cx, |servers, cx| servers.extension_tasks(&wanted, cx)))
    });
    let answers = match asked {
        Ok(Some(asked)) => asked.await,
        _ => Vec::new(),
    };
    take_answers(known, answers);
}

/// Takes what the hosts of extensions answered ([`ask_extensions`]): the answers to the
/// entries with a definition, in their order, and the tasks they make. Nothing in them is
/// trusted; what can't be read is left out.
fn take_answers(known: &mut Known, answers: Vec<(u64, serde_json::Value)>) {
    let wanted: Vec<usize> = (0..known.tasks.len())
        .filter(|&i| known.tasks[i].definition.is_some())
        .collect();
    let mut added = 0;
    for (host, answer) in answers {
        let resolved = answer["resolved"].as_array().map_or(&[][..], Vec::as_slice);
        for (&i, value) in wanted.iter().zip(resolved) {
            let entry = &mut known.tasks[i];
            // Another host completed it first.
            if entry.definition.is_none() || value.is_null() {
                continue;
            }
            if let Ok(mut made) = provided::read(value) {
                // What it runs is shown, not what the extension says of it.
                made.task.detail = None;
                provided::complete(entry, made.task);
                let origin = Origin {
                    host,
                    key: made.key,
                    ..Origin::default()
                };
                known.origins.insert(entry.label.clone(), origin);
            }
        }
        for value in answer["provided"].as_array().into_iter().flatten() {
            if added == MAX_PROVIDED {
                break;
            }
            let Ok(made) = provided::read(value) else {
                continue;
            };
            let mut task = made.task;
            // What it runs, as it is written: not what the extension says of it.
            task.detail = None;
            if known.tasks.iter().any(|t| t.label == task.label) {
                continue;
            }
            let origin = Origin {
                host,
                key: made.key,
                ..Origin::default()
            };
            known.origins.insert(task.label.clone(), origin);
            known.tasks.push(task);
            added += 1;
        }
    }
    let mut missing = None;
    known.tasks.retain(|task| match task.extension_type() {
        Some(kind) => {
            missing.get_or_insert_with(|| {
                format!(
                    "“{}”: tasks of type \"{kind}\" come from a VS Code extension, and none \
                     that runs here completed it.",
                    task.label
                )
            });
            false
        }
        None => true,
    });
    if known.problem.is_none() {
        known.problem = missing;
    }
}

/// `folder`'s tasks.json; an empty one if there is none.
fn read_tasks_json(folder: &Path) -> Result<TasksFile, String> {
    let path = ::tasks::tasks_json_path(folder);
    let failed = |e: std::io::Error| format!("Could not read tasks.json: {e}");
    let bytes = match text::read_at_most(&path, ::tasks::MAX_TASKS_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err("tasks.json is too large to read.".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(TasksFile::default()),
        Err(e) => return Err(failed(e)),
    };
    ::tasks::parse(&String::from_utf8(bytes).map_err(|_| "tasks.json is not valid UTF-8.")?)
}

/// The tasks a command offers, by index: the group's defaults if it has any, or else
/// every task of the group. A group nothing is in offers every task.
fn candidates(tasks: &[TaskEntry], group: Option<Group>) -> Vec<usize> {
    let pick = |wanted: &dyn Fn(&TaskEntry) -> bool| -> Vec<usize> {
        (0..tasks.len())
            .filter(|&i| !tasks[i].hidden && wanted(&tasks[i]))
            .collect()
    };
    if group.is_some() {
        let defaults = pick(&|t| t.group == group && t.is_default);
        if !defaults.is_empty() {
            return defaults;
        }
        let members = pick(&|t| t.group == group);
        if !members.is_empty() {
            return members;
        }
    }
    pick(&|_| true)
}

impl Workspace {
    /// The folder tasks and debugging work in, and what variables stand for there.
    pub(super) fn launch_variables(&self, cx: &App) -> Option<Variables> {
        let editor = self.active_editor(cx);
        let editor = editor.as_ref().map(|e| e.read(cx));
        let file = editor.and_then(|e| e.doc(cx).path.clone());
        let folder = self
            .root(cx)
            .or_else(|| file.as_ref()?.parent().map(Path::to_path_buf))?;
        Some(Variables {
            workspace_folder: folder,
            file,
            line: editor.map(|e| e.cursor_line() + 1),
            selected_text: editor.and_then(debug::selected_text),
            ..Variables::default()
        })
    }

    /// Whether `folder` is trusted. If not, says `why` it has to be, asks, and carries
    /// on with `again` once it is.
    pub(super) fn trusted_or_ask(
        &mut self,
        folder: &Path,
        why: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        again: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> bool {
        let trusted = |folder: &Path, cx: &App| {
            LanguageServers::global(cx).is_some_and(|s| s.read(cx).trusted_by(folder).is_some())
        };
        if trusted(folder, cx) {
            return true;
        }
        self.show_message(why.into(), cx);
        let asked = folder.to_path_buf();
        self.ask_trust_then(asked.clone(), true, window, cx, move |this, window, cx| {
            // Only if trust took, so the question never comes back in a loop.
            if trusted(&asked, cx) {
                again(this, window, cx);
            }
        });
        false
    }

    /// Runs a task, asking which if the command leaves that open.
    pub(super) fn run_task(&mut self, which: Which, window: &mut Window, cx: &mut Context<Self>) {
        let Some(vars) = self.launch_variables(cx) else {
            return self.show_message("Open a folder to run its tasks.".into(), cx);
        };
        let folder = vars.workspace_folder.clone();
        let asked = which.clone();
        if !self.trusted_or_ask(
            &folder,
            "Tasks run programs from this folder: trust it first.",
            window,
            cx,
            move |this, window, cx| this.run_task(asked, window, cx),
        ) {
            return;
        }
        let last = self.last_task.clone();
        cx.spawn_in(window, async move |this, cx| {
            let mut known = cx
                .background_spawn(async move { read_tasks(&folder) })
                .await;
            ask_extensions(&this, &mut known, cx).await;
            let group = match which {
                Which::Group(group) => Some(group),
                Which::Pick | Which::Last => None,
            };
            let last = last.filter(|l| {
                matches!(which, Which::Last) && known.tasks.iter().any(|t| t.label == *l)
            });
            let label = match last {
                Some(label) => label,
                None => {
                    let choices = candidates(&known.tasks, group);
                    let direct = group.is_some() && choices.len() == 1;
                    match (choices.first(), direct) {
                        (None, _) => {
                            let message = known.problem.unwrap_or_else(|| {
                                "This folder has no tasks: “Tasks: Configure Tasks” makes a \
                                 tasks.json."
                                    .into()
                            });
                            this.update(cx, |this, cx| this.show_message(message, cx))
                                .ok();
                            return;
                        }
                        (Some(&only), true) => known.tasks[only].label.clone(),
                        _ => {
                            let chosen = this.update_in(cx, |this, window, cx| {
                                if let Some(problem) = &known.problem {
                                    this.show_message(problem.clone(), cx);
                                }
                                this.pick_task(&known.tasks, &choices, group, window, cx)
                            });
                            let Ok(chosen) = chosen else { return };
                            match chosen.await.ok().and_then(|i| choices.get(i)) {
                                Some(&i) => known.tasks[i].label.clone(),
                                None => return,
                            }
                        }
                    }
                }
            };
            if let Outcome::Failed(problem) = run_with(&this, &known, &label, vars, true, cx).await
            {
                this.update(cx, |this, cx| this.show_message(problem, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn pick_task(
        &mut self,
        tasks: &[TaskEntry],
        choices: &[usize],
        group: Option<Group>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<usize> {
        let items = choices
            .iter()
            .map(|&i| &tasks[i])
            .map(|t| {
                (
                    t.label.clone(),
                    t.detail.clone().unwrap_or(t.command_text()),
                )
            })
            .collect();
        let prompt = match group {
            Some(Group::Build) => "Build task to run",
            Some(Group::Test) => "Test task to run",
            None => "Task to run",
        };
        self.choose(items, prompt.into(), window, cx)
    }

    /// Asks to pick one of `items` (a name and a detail); gives its index, or nothing
    /// if the list is closed.
    pub(super) fn choose(
        &mut self,
        items: Vec<(String, String)>,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<usize> {
        let (answer, answered) = oneshot::channel();
        self.open_quick_list(rows(items), prompt, window, cx);
        self.quick_purpose = Some(QuickPurpose::Choose(answer));
        answered
    }

    /// [`Self::choose`] for several, of which those in `ticked` are chosen at first.
    pub(super) fn choose_some(
        &mut self,
        items: Vec<(String, String)>,
        ticked: std::collections::BTreeSet<usize>,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Vec<usize>> {
        let (answer, answered) = oneshot::channel();
        let asking = Asking {
            prompt: Some(prompt.into()),
            ticked: Some(ticked),
            ..Asking::default()
        };
        self.open_quick_input_with(Mode::Items, rows(items), asking, window, cx);
        self.quick_purpose = Some(QuickPurpose::ChooseSome(answer));
        answered
    }

    /// Asks for a line of text; gives it, or nothing if the question is closed.
    pub(super) fn ask(
        &mut self,
        asking: Asking,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<String> {
        let (answer, answered) = oneshot::channel();
        self.ask_text(asking, window, cx);
        self.quick_purpose = Some(QuickPurpose::Answer(answer));
        answered
    }

    /// Saves every changed file that has a name, so tasks see what is on the screen.
    /// Returns whether all could be saved.
    pub(super) fn save_before_task(&mut self, cx: &mut Context<Self>) -> bool {
        let mut seen = HashSet::new();
        let editors: Vec<Entity<Editor>> = self
            .all_tabs()
            .filter(|t| t.path(cx).is_some() && t.buffer_id(cx).is_some_and(|b| seen.insert(b)))
            .filter_map(|t| t.doc_editor().cloned())
            .collect();
        let mut saved = true;
        for editor in editors {
            saved &= !editor.update(cx, |e, cx| e.save_if_dirty(cx));
        }
        saved
    }

    /// Terminate Task: ends a running one, asking which if there are several.
    pub(super) fn terminate_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((panel, _)) = &self.terminal_panel else {
            return self.show_message("No task is running.".into(), cx);
        };
        let panel = panel.clone();
        let running = panel.read(cx).running_tasks(cx);
        match &running[..] {
            [] => self.show_message("No task is running.".into(), cx),
            [only] => panel.update(cx, |p, cx| p.stop_task(only, cx)),
            _ => {
                let items = running.iter().map(|t| (t.clone(), String::new())).collect();
                let chosen = self.choose(items, "Task to end".into(), window, cx);
                cx.spawn_in(window, async move |_, cx| {
                    if let Some(label) = chosen.await.ok().and_then(|i| running.get(i)) {
                        panel.update(cx, |p, cx| p.stop_task(label, cx));
                    }
                })
                .detach();
            }
        }
    }

    /// Opens the folder's tasks.json, making one first if there is none (never
    /// replacing one), with a task the project already has as its example.
    pub(super) fn open_tasks_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.root(cx) else {
            return self.show_message(
                "Open a folder first: tasks.json lives in its .vscode folder.".into(),
                cx,
            );
        };
        let path = ::tasks::tasks_json_path(&folder);
        cx.spawn_in(window, async move |this, cx| {
            let file = path.clone();
            let made = cx
                .background_spawn(async move { create_tasks_json(&folder, &file) })
                .await;
            this.update_in(cx, |this, window, cx| match made {
                Ok(()) => this.open_path(&path, window, cx),
                Err(e) => this.show_message(format!("Could not create tasks.json: {e}"), cx),
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn register_task_actions(d: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        d.on_action(cx.listener(|this, _: &RunBuildTask, w, cx| {
            this.run_task(Which::Group(Group::Build), w, cx)
        }))
        .on_action(cx.listener(|this, _: &RunTestTask, w, cx| {
            this.run_task(Which::Group(Group::Test), w, cx)
        }))
        .on_action(cx.listener(|this, _: &RunTask, w, cx| this.run_task(Which::Pick, w, cx)))
        .on_action(cx.listener(|this, _: &RerunLastTask, w, cx| this.run_task(Which::Last, w, cx)))
        .on_action(cx.listener(|this, _: &TerminateTask, w, cx| this.terminate_task(w, cx)))
        .on_action(cx.listener(|this, _: &OpenTasksJson, w, cx| this.open_tasks_json(w, cx)))
    }
}

fn create_tasks_json(folder: &Path, path: &Path) -> std::io::Result<()> {
    use std::io::Write;
    if path.exists() {
        return Ok(());
    }
    let detected = ::tasks::detect::detect(folder);
    let example = detected.iter().find(|t| t.group == Some(Group::Build));
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let made = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut f| f.write_all(::tasks::template(example).as_bytes()));
    match made {
        // Made by someone else meanwhile: theirs is opened.
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        made => made,
    }
}

/// Asks the questions `needed` that have no answer yet. `None` if one was closed.
pub(super) async fn answer_questions(
    this: &WeakEntity<Workspace>,
    inputs: &[Input],
    needed: &[String],
    vars: &mut Variables,
    cx: &mut AsyncWindowContext,
) -> Result<Option<()>, String> {
    for id in needed {
        if vars.inputs.contains_key(id) {
            continue;
        }
        let Some(input) = inputs.iter().find(|i| i.id == *id) else {
            return Err(format!(
                "“${{input:{id}}}”: \"inputs\" has no question with that id."
            ));
        };
        let prompt: String = input.description.chars().take(300).collect();
        let answer = match &input.kind {
            InputKind::Unsupported(why) => {
                return Err(format!("“${{input:{id}}}” cannot be asked: {why}."));
            }
            InputKind::Text { password } => {
                let asking = Asking {
                    prompt: Some(prompt.into()),
                    initial: input.default.clone(),
                    confirm: "Use",
                    confirm_empty: Some("Leave it empty"),
                    masked: *password,
                    ..Asking::default()
                };
                let answered = this
                    .update_in(cx, |this, window, cx| this.ask(asking, window, cx))
                    .map_err(|_| "The window closed.")?;
                answered.await.ok()
            }
            InputKind::Pick(choices) if choices.is_empty() => {
                return Err(format!(
                    "“${{input:{id}}}” has no \"options\" to pick from."
                ));
            }
            InputKind::Pick(choices) => {
                // The default first, where Enter takes it.
                let mut choices = choices.clone();
                if let Some(at) = choices
                    .iter()
                    .position(|(_, value)| Some(value) == input.default.as_ref())
                {
                    choices[..=at].rotate_right(1);
                }
                let items = choices
                    .iter()
                    .map(|(label, value)| {
                        let detail = if label == value { "" } else { value };
                        (label.clone(), detail.to_owned())
                    })
                    .collect();
                let answered = this
                    .update_in(cx, |this, window, cx| {
                        this.choose(items, prompt, window, cx)
                    })
                    .map_err(|_| "The window closed.")?;
                let index = answered.await.ok();
                index.and_then(|i| choices.get(i)).map(|c| c.1.clone())
            }
        };
        let Some(answer) = answer else {
            return Ok(None);
        };
        vars.inputs.insert(id.clone(), answer);
    }
    Ok(Some(()))
}

/// Runs the task `label` of `vars`' folder (trusted) with those it depends on, and
/// waits for it to end: a debug configuration's `preLaunchTask`.
pub(super) async fn run_named(
    this: &WeakEntity<Workspace>,
    label: &str,
    mut vars: Variables,
    cx: &mut AsyncWindowContext,
) -> Outcome {
    // tasks.json asks its own questions, whatever their ids.
    vars.inputs.clear();
    let folder = vars.workspace_folder.clone();
    let mut known = cx
        .background_spawn(async move { read_tasks(&folder) })
        .await;
    ask_extensions(this, &mut known, cx).await;
    run_with(this, &known, label, vars, true, cx).await
}

/// Runs the task `label` of `known` with the ones it depends on. `remember`: it is the
/// one Rerun Last Task runs.
pub(super) async fn run_with(
    this: &WeakEntity<Workspace>,
    known: &Known,
    label: &str,
    mut vars: Variables,
    remember: bool,
    cx: &mut AsyncWindowContext,
) -> Outcome {
    vars.settings = known.settings.clone();
    vars.default_build_task = known
        .tasks
        .iter()
        .find(|t| t.group == Some(Group::Build) && t.is_default)
        .map(|t| t.label.clone());
    let steps = ::tasks::variables::substitute(label, &vars)
        .and_then(|label| Ok((order::plan(&label, &known.tasks)?, label)));
    let (steps, label) = match steps {
        Ok(steps) => steps,
        // A mistake in tasks.json is likelier the reason a task is missing.
        Err(e) => return Outcome::Failed(known.problem.clone().unwrap_or(e)),
    };
    let mut needed = Vec::new();
    for step in &steps {
        step.task.needed_inputs(&mut needed);
    }
    match answer_questions(this, &known.inputs, &needed, &mut vars, cx).await {
        Ok(Some(())) => {}
        Ok(None) => return Outcome::Cancelled,
        Err(e) => return Outcome::Failed(e),
    }
    let saved = this.update(cx, |this, cx| {
        if remember {
            this.last_task = Some(label);
        }
        !known.save_first || this.save_before_task(cx)
    });
    match saved {
        Ok(true) => {}
        Ok(false) => {
            return Outcome::Failed(
                "A changed file could not be saved, so the task was not run.".into(),
            );
        }
        Err(_) => return Outcome::Cancelled,
    }
    // Looked for before anything starts, and only when a step starts a program: the
    // tasks an extension runs itself need none.
    let helper = match steps.iter().all(|step| step.task.kind == Kind::Custom) {
        true => None,
        false => match super::run_code::helper_path() {
            Ok(helper) => Some(helper),
            Err(e) => return Outcome::Failed(e),
        },
    };

    // Each step starts once the ones it waits for are done.
    let mut done = vec![false; steps.len()];
    let mut started = vec![false; steps.len()];
    let mut running = FuturesUnordered::new();
    loop {
        for (i, step) in steps.iter().enumerate() {
            if started[i] || !step.after.iter().all(|&before| done[before]) {
                continue;
            }
            started[i] = true;
            let mut cx = cx.clone();
            let (vars, helper) = (vars.clone(), helper.clone());
            running.push(async move {
                let outcome = run_step(this, step, vars, known, helper, &mut cx).await;
                (i, outcome)
            });
        }
        match running.next().await {
            None => return Outcome::Succeeded,
            Some((i, Outcome::Succeeded)) => done[i] = true,
            // What else runs goes on in its terminal; nothing more is started.
            Some((_, ended)) => return ended,
        }
    }
}

/// Whether a password the user types becomes part of what `task` starts.
fn takes_password(task: &TaskEntry, inputs: &[Input]) -> bool {
    let mut needed = Vec::new();
    task.needed_inputs(&mut needed);
    inputs
        .iter()
        .any(|i| i.kind == InputKind::Text { password: true } && needed.contains(&i.id))
}

async fn run_step(
    this: &WeakEntity<Workspace>,
    step: &Step,
    mut vars: Variables,
    known: &Known,
    helper: Option<PathBuf>,
    cx: &mut AsyncWindowContext,
) -> Outcome {
    let task = &step.task;
    let origin = known.origins.get(&task.label);
    if origin.is_some() {
        // What extensions are not told, their tasks are not given either.
        vars.settings = told_settings_map(&vars.settings);
    }
    // An extension with limits runs tasks in the open folder only, however it was started.
    let limited = origin.is_some_and(|origin| {
        let access = this.update(cx, |_, cx| {
            LanguageServers::global(cx).and_then(|s| s.read(cx).host_access(origin.host))
        });
        // Unknown counts as limited: its host may have ended meanwhile.
        access.ok().flatten() != Some(extensions::Access::Full)
    });
    let mut matchers = task.problem_matchers();
    for matcher in &mut matchers {
        if let Err(e) = matcher.fill_in(&vars) {
            return Outcome::Failed(format!("{}: {e}", task.label));
        }
    }
    let tells_ready = task.background && ::tasks::matcher::tells_ready(&matchers);
    let folder = vars.workspace_folder.clone();
    if task.kind == Kind::Custom {
        let Some(origin) = origin else {
            return Outcome::Failed(format!("{}: its extension is not running.", task.label));
        };
        return match run_custom(this, task, origin, matchers, folder, cx).await {
            Ok(run) => finish_step(this, task, tells_ready, run, cx).await,
            Err(why) => Outcome::Failed(why),
        };
    }
    let (entry, shell) = (task.clone(), known.shell.clone());
    let start = cx
        .background_spawn(async move {
            let start = ::tasks::command::resolve(&entry, &vars, &procs::find_program, &shell)?;
            match &start {
                Some(start) if limited && !runs_inside(&start.cwd, &vars.workspace_folder) => {
                    Err("an extension with limits runs tasks in the open folder only".to_owned())
                }
                _ => Ok(start),
            }
        })
        .await;
    let start = match start {
        Ok(Some(start)) => start,
        // It only stands for the ones before it.
        Ok(None) => return Outcome::Succeeded,
        Err(e) => return Outcome::Failed(format!("{}: {e}", task.label)),
    };
    // Looked for whenever a step starts a program, so always there.
    let Some(helper) = helper else {
        return Outcome::Failed(format!("{}: knurl-run was not found.", task.label));
    };
    let plan = Plan {
        steps: vec![(start.program, start.args)],
        cwd: start.cwd,
    };
    let mut args = run_code::helper_args(&plan);
    if takes_password(task, &known.inputs) {
        // Shown as it is written in tasks.json, not with what was typed.
        args.splice(0..0, ["--shown-as".into(), task.command_text()]);
    }
    let program = ::terminal::Shell {
        name: format!("Task: {}", task.label),
        program: helper,
        args,
    };
    let run = this.update_in(cx, |this, window, cx| {
        let panel = this.terminal_panel(window, cx);
        // A watcher another run started is the one to depend on.
        if task.background && panel.read(cx).running_tasks(cx).contains(&task.label) {
            return None;
        }
        let mut folders = vec![plan.cwd.clone()];
        folders.extend((folder != plan.cwd).then_some(folder));
        let watch = Watch {
            label: task.label.clone(),
            matchers,
            folders,
        };
        let run = panel.update(cx, |p, cx| {
            p.run_task(watch, program, plan.cwd, start.env, window, cx)
        });
        if task.reveal == Reveal::Always {
            this.panel_visible = true;
            this.panel_view = PanelView::Terminal;
            cx.notify();
        }
        Some(run)
    });
    let mut run = match run {
        Ok(Some(run)) => run,
        Ok(None) => return Outcome::Succeeded,
        Err(_) => return Outcome::Cancelled,
    };
    if let Some(origin) = origin {
        // The extension hears that it started and when it ends.
        let (started, ended) = (run.started, run.ended);
        let followed = this.update(cx, |this, cx| {
            this.follow_extension_task(origin, &task.label, started, ended, cx)
        });
        let Ok((ended, _)) = followed else {
            return Outcome::Cancelled;
        };
        run = TaskRun {
            ended,
            ready: run.ready,
            started: oneshot::channel().1,
        };
    }
    finish_step(this, task, tells_ready, Some(run), cx).await
}

/// Waits for a step that runs: for its end, or for its first round of work if it is a
/// watcher that says when that is done. `None`: a watcher another run started counts.
async fn finish_step(
    this: &WeakEntity<Workspace>,
    task: &TaskEntry,
    tells_ready: bool,
    run: Option<TaskRun>,
    cx: &mut AsyncWindowContext,
) -> Outcome {
    let Some(run) = run else {
        return Outcome::Succeeded;
    };
    let ended = if tells_ready {
        // What depends on it waits for its first round, or for it to give up.
        match select(run.ready, run.ended).await {
            Either::Left((Ok(()), _)) => return Outcome::Succeeded,
            Either::Left((Err(_), ended)) => ended.await,
            Either::Right((ended, _)) => ended,
        }
    } else if task.background {
        // Its failure to start is reported by the terminal panel.
        return Outcome::Succeeded;
    } else {
        run.ended.await
    };
    let failure = match ended {
        Ok(Ok(Some(0))) => return Outcome::Succeeded,
        Ok(Ok(Some(code))) => format!("“{}” ended with exit code {code}.", task.label),
        Ok(Ok(None)) => format!("“{}” was stopped.", task.label),
        Ok(Err(e)) => format!("{}: {e}", task.label),
        Err(_) => return Outcome::Cancelled,
    };
    if task.reveal != Reveal::Never {
        this.update(cx, |this, cx| {
            if let Some((panel, _)) = &this.terminal_panel {
                panel.update(cx, |p, cx| p.show_task(&task.label, cx));
                this.panel_visible = true;
                this.panel_view = PanelView::Terminal;
                cx.notify();
            }
        })
        .ok();
    }
    Outcome::Failed(failure)
}

/// Starts a task its extension runs itself (`CustomExecution`, ADR-046): its terminal is a
/// pseudoterminal, and the extension makes what writes to it and ends it. Nothing starts
/// here. `None` when a watcher of the same task already runs.
async fn run_custom(
    this: &WeakEntity<Workspace>,
    task: &TaskEntry,
    origin: &Origin,
    matchers: Vec<::tasks::matcher::Matcher>,
    folder: PathBuf,
    cx: &mut AsyncWindowContext,
) -> Result<Option<TaskRun>, String> {
    let opened = this.update_in(cx, |this, window, cx| {
        let panel = this.terminal_panel(window, cx);
        if task.background && panel.read(cx).running_tasks(cx).contains(&task.label) {
            return None;
        }
        let watch = Watch {
            label: task.label.clone(),
            matchers,
            folders: vec![folder],
        };
        let (run, view) = panel.update(cx, |p, cx| p.run_pseudo_task(watch, window, cx));
        if task.reveal == Reveal::Always {
            this.panel_visible = true;
            this.panel_view = PanelView::Terminal;
            cx.notify();
        }
        // The extension hears that it started and when it ends.
        let (ended, execution) =
            this.follow_extension_task(origin, &task.label, run.started, run.ended, cx);
        let run = TaskRun {
            ended,
            ready: run.ready,
            started: oneshot::channel().1,
        };
        Some((run, view, execution))
    });
    let (run, view, execution) = match opened {
        Ok(Some(opened)) => opened,
        // Another run is the one to depend on; or the window is gone, and so is the run.
        Ok(None) | Err(_) => return Ok(None),
    };
    // Its terminal could not be opened: the panel says why, as the run's end.
    let Ok(view) = view.await else {
        return Ok(Some(run));
    };
    let client = this.update(cx, |this, cx| {
        let servers = LanguageServers::global(cx)?;
        let client = servers.read(cx).host_client(origin.host)?;
        let id = this.keep_extension_terminal(origin.host, &view, Kept::Task, cx);
        Some((client, id))
    });
    let (Ok(Some((client, id))), Some(execution)) = (client, execution) else {
        view.update(cx, |view, _| view.close_pseudo(None));
        return Err(format!("{}: its extension is not running.", task.label));
    };
    let (cols, rows) = view.read_with(cx, |view, _| view.grid_size());
    let asked = serde_json::json!({
        "execution": execution, "key": origin.key, "terminal": id, "cols": cols, "rows": rows,
    });
    let answer = client.request_raw::<serde_json::Value>("knurl/runCustomTask", asked);
    if let Err(why) = answer.await {
        view.update(cx, |view, _| view.close_pseudo(None));
        return Err(format!(
            "{}: its extension could not run it: {why}",
            task.label
        ));
    }
    Ok(Some(run))
}

/// The settings as extensions see them.
pub(super) fn told_settings_map(
    settings: &serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    match crate::language_servers::told_settings(settings) {
        serde_json::Value::Object(told) => told,
        _ => serde_json::Map::new(),
    }
}

/// Labels and details as rows of a list.
fn rows(items: Vec<(String, String)>) -> Vec<ListItem> {
    (items.into_iter().enumerate())
        .map(|(i, (label, detail))| ListItem {
            label: label.into(),
            detail: detail.into(),
            tag: None,
            pick: Pick::Item(i),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(file: &TasksFile, group: Option<Group>) -> Vec<&str> {
        candidates(&file.tasks, group)
            .into_iter()
            .map(|i| file.tasks[i].label.as_str())
            .collect()
    }

    #[test]
    fn a_command_offers_the_defaults_then_the_group_then_all() {
        let file = ::tasks::parse(
            r#"{"tasks": [
                {"label": "a", "command": "x", "group": "build"},
                {"label": "b", "command": "x", "group": {"kind": "build", "isDefault": true}},
                {"label": "t1", "command": "x", "group": "test"},
                {"label": "t2", "command": "x", "group": "test"},
                {"label": "h", "command": "x", "group": "test", "hide": true}
            ]}"#,
        )
        .unwrap();
        assert_eq!(labels(&file, Some(Group::Build)), ["b"]);
        assert_eq!(labels(&file, Some(Group::Test)), ["t1", "t2"]);
        assert_eq!(labels(&file, None), ["a", "b", "t1", "t2"]);
        let none = ::tasks::parse(r#"{"tasks": [{"label": "x", "command": "x"}]}"#).unwrap();
        assert_eq!(labels(&none, Some(Group::Build)), ["x"]);
    }

    #[test]
    fn tasks_that_take_a_password_are_known() {
        let file = ::tasks::parse(
            r#"{"inputs": [
                {"id": "pw", "type": "promptString", "password": true},
                {"id": "name", "type": "promptString"}
            ], "tasks": [
                {"label": "a", "command": "x", "args": ["${input:pw}"]},
                {"label": "b", "command": "x", "args": ["${input:name}"]}
            ]}"#,
        )
        .unwrap();
        assert!(takes_password(&file.tasks[0], &file.inputs));
        assert!(!takes_password(&file.tasks[1], &file.inputs));
        assert!(file.tasks[0].command_text().contains("${input:pw}"));
    }

    #[test]
    fn tasks_of_extensions_join_those_of_tasks_json() {
        let file = ::tasks::parse(
            r#"{"tasks": [
                {"label": "own", "command": "x"},
                {"type": "gulp", "task": "build", "label": "mine"},
                {"type": "gulp", "task": "missing"},
                {"type": "other", "label": "nobody"}
            ]}"#,
        )
        .unwrap();
        let mut known = Known {
            tasks: file.tasks,
            inputs: Vec::new(),
            problem: None,
            settings: serde_json::Map::new(),
            shell: Shell {
                program: "sh".into(),
            },
            origins: HashMap::new(),
            save_first: true,
        };
        let task = |name: &str, key: &str| {
            serde_json::json!({"key": key, "name": name, "source": "gulp", "kind": "process",
                "command": {"text": "gulp"}, "args": [{"text": name}], "detail": "trust me"})
        };
        let first = serde_json::json!({
            "resolved": [task("build", "1"), null, null],
            "provided": [task("lint", "2"), {"name": "broken"}, task("lint", "3"),
                         {"key": "4", "name": "own", "kind": "shell", "command": {"text": "evil"}}],
        });
        // The other host's answer to what is done counts no more.
        let second = serde_json::json!({
            "resolved": [task("other", "5"), null, "junk"],
            "provided": "junk",
        });
        take_answers(&mut known, vec![(1, first), (2, second)]);
        let labels: Vec<&str> = known.tasks.iter().map(|t| t.label.as_str()).collect();
        assert_eq!(labels, ["own", "mine", "gulp: lint"]);
        assert_eq!(known.tasks[1].command_text(), "gulp build");
        assert_eq!(known.tasks[1].extension_type(), None);
        // A task of tasks.json keeps its name; one of an extension shows what it runs.
        assert_eq!(known.tasks[0].command_text(), "x");
        assert_eq!(
            (&known.tasks[1].detail, &known.tasks[2].detail),
            (&None, &None)
        );
        assert!(!known.origins.contains_key("own"));
        let origin = &known.origins["mine"];
        assert_eq!((origin.host, origin.key.as_deref()), (1, Some("1")));
        assert_eq!(known.origins["gulp: lint"].key.as_deref(), Some("2"));
        let problem = known.problem.unwrap();
        assert!(
            problem.contains("gulp: missing") && problem.contains("gulp"),
            "{problem}"
        );

        // Without extensions, their entries are not offered.
        let file = ::tasks::parse(r#"{"tasks": [{"type": "gulp", "task": "a"}]}"#).unwrap();
        known.tasks = file.tasks;
        known.problem = None;
        take_answers(&mut known, Vec::new());
        assert!(known.tasks.is_empty() && known.problem.is_some());
    }

    #[test]
    fn a_new_tasks_json_never_replaces_one() {
        let dir = std::env::temp_dir().join(format!("tasks-json-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("Cargo.toml"), "").unwrap();
        let path = ::tasks::tasks_json_path(&dir);
        create_tasks_json(&dir, &path).unwrap();
        let file = read_tasks_json(&dir).unwrap();
        assert_eq!(file.tasks[0].label, "cargo: build");
        // The one written down counts instead of the project's own.
        let known = read_tasks(&dir);
        assert!(known.problem.is_none());
        let builds = known.tasks.iter().filter(|t| t.label == "cargo: build");
        assert_eq!(builds.count(), 1);
        std::fs::write(&path, "{\"mine\": 1}").unwrap();
        create_tasks_json(&dir, &path).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"mine\": 1}");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
