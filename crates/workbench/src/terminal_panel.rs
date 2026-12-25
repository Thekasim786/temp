//! The bottom panel with the integrated terminals, as in VS Code.

use std::path::PathBuf;

use futures::channel::{mpsc, oneshot};
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString,
    Subscription, Window, div, prelude::*, svg,
};
use settings::Settings;
use terminal::{DEFAULT_SCROLLBACK, MAX_SCROLLBACK, Terminal};
use ui::Icon;
use ui::Row as _;
use ui::theme::{self, scaled};

use crate::panel_tabs::{PanelView, SwitchView, view_tabs};
use crate::task_problems::{self, Watch, Watching};
use crate::terminal_view::{TerminalEvent, TerminalView};

/// Most terminals open at once; each is a shell process.
const MAX_TERMINALS: usize = 32;

pub enum PanelEvent {
    /// Hide the panel (its close button, or the last terminal closed).
    Hide,
    Message(String),
    /// Run Code's program started or ended (its button changes).
    CodeRunChanged,
}

/// What a new terminal runs.
struct Launch {
    /// The user's shell when `None` (and not a pseudoterminal).
    program: Option<terminal::shell::Shell>,
    /// A pseudoterminal of this name instead: an extension writes what it shows.
    pseudo: Option<String>,
    cwd: Option<PathBuf>,
    env: Vec<(String, String)>,
    role: Role,
}

/// What a terminal is for.
enum Role {
    /// A shell, or a debugged program.
    Plain,
    RunCode,
    Task(TaskRole),
    /// An extension's: its name, and who gets it.
    Extension(SharedString, oneshot::Sender<Entity<TerminalView>>),
}

struct TaskRole {
    label: String,
    ended: oneshot::Sender<TaskEnd>,
    /// What to look for in its output, and who waits for it to be ready.
    watch: Watch,
    ready: oneshot::Sender<()>,
    /// Who gets its terminal (one an extension writes to).
    opened: Option<oneshot::Sender<Entity<TerminalView>>>,
}

/// What running a task tells. Both are dropped when its terminal is closed.
pub struct TaskRun {
    pub ended: oneshot::Receiver<TaskEnd>,
    /// A background task finished its first round of work.
    pub ready: oneshot::Receiver<()>,
    /// Its program was started (its process id) or not (`None`).
    pub started: oneshot::Receiver<Option<u32>>,
}

/// How a task's program ended: its exit code (`None` if it has none), or why it did not
/// start.
pub type TaskEnd = Result<Option<i32>, String>;

struct Tab {
    view: Entity<TerminalView>,
    number: usize,
    /// The label of the task it runs or ran, and who waits for its end.
    task: Option<(String, Option<oneshot::Sender<TaskEnd>>)>,
    _watching: Option<Watching>,
    _subscription: Subscription,
}

pub struct TerminalPanel {
    tabs: Vec<Tab>,
    active: usize,
    strip: crate::tab_strip::TabStrip,
    next_number: usize,
    /// Terminals being started (the shell launches on a background thread).
    starting: usize,
    /// Where new terminals start: the open folder.
    pub cwd: Option<PathBuf>,
    /// The terminal Run Code uses; the next run replaces it.
    run_tab: Option<gpui::EntityId>,
    focus_handle: FocusHandle,
}

impl EventEmitter<PanelEvent> for TerminalPanel {}
impl EventEmitter<SwitchView> for TerminalPanel {}

impl Focusable for TerminalPanel {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        match self.tabs.get(self.active) {
            Some(tab) => tab.view.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }
}

impl TerminalPanel {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            tabs: Vec::new(),
            active: 0,
            strip: Default::default(),
            next_number: 1,
            starting: 0,
            cwd: None,
            run_tab: None,
            focus_handle: cx.focus_handle(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty() && self.starting == 0
    }

    /// Starts a new terminal in `cwd` and focuses it once the shell is running.
    pub fn new_terminal(
        &mut self,
        cwd: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let launch = Launch {
            program: None,
            pseudo: None,
            cwd,
            env: Vec::new(),
            role: Role::Plain,
        };
        self.start(launch, window, cx, |_, _| {});
    }

    /// Runs `program` in a new terminal (a debugger's `runInTerminal`): it gets the
    /// terminal as its console. `started` gets its process id, or why it could not
    /// start.
    pub fn run_program(
        &mut self,
        program: terminal::shell::Shell,
        cwd: Option<PathBuf>,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
        started: impl FnOnce(Result<Option<u32>, String>, &mut App) + 'static,
    ) {
        let launch = Launch {
            program: Some(program),
            pseudo: None,
            cwd,
            env,
            role: Role::Plain,
        };
        self.start(launch, window, cx, started);
    }

    /// Opens a terminal for an extension: `program`, or the user's shell. It does not take
    /// the focus. Nothing comes back when it can't be started; the user is told why.
    pub fn open_for_extension(
        &mut self,
        name: SharedString,
        program: Option<terminal::shell::Shell>,
        cwd: Option<PathBuf>,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Entity<TerminalView>> {
        let (opened, on_open) = oneshot::channel();
        let launch = Launch {
            program,
            pseudo: None,
            cwd,
            env,
            role: Role::Extension(name, opened),
        };
        self.start(launch, window, cx, |_, _| {});
        on_open
    }

    /// Opens a pseudoterminal for an extension: it runs nothing, and shows what the
    /// extension writes. It does not take the focus; it closes when the extension ends it
    /// with no exit code or 0, and stays with the code shown otherwise.
    pub fn open_pseudo(
        &mut self,
        name: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> oneshot::Receiver<Entity<TerminalView>> {
        let (opened, on_open) = oneshot::channel();
        let launch = Launch {
            program: None,
            pseudo: Some(name.to_string()),
            cwd: None,
            env: Vec::new(),
            role: Role::Extension(name, opened),
        };
        self.start(launch, window, cx, |_, _| {});
        on_open
    }

    /// Shows a task an extension runs itself (`CustomExecution`) in a pseudoterminal of
    /// its own, replacing its previous run (which is stopped first if it still runs). As
    /// [`run_task`](Self::run_task), and the terminal comes back once it is open.
    pub fn run_pseudo_task(
        &mut self,
        watch: Watch,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (TaskRun, oneshot::Receiver<Entity<TerminalView>>) {
        let label = watch.label.clone();
        let previous = self.task_tab(&label).map(|t| t.view.clone());
        if let Some(view) = &previous {
            view.read(cx).stop();
        }
        let (ended, on_end) = oneshot::channel();
        let (ready, on_ready) = oneshot::channel();
        let (opened, on_open) = oneshot::channel();
        let launch = Launch {
            program: None,
            pseudo: Some(format!("Task: {label}")),
            cwd: None,
            env: Vec::new(),
            role: Role::Task(TaskRole {
                label,
                ended,
                watch,
                ready,
                opened: Some(opened),
            }),
        };
        let (started, on_start) = oneshot::channel();
        self.start(launch, window, cx, move |pid, _| {
            let _ = started.send(pid.ok().flatten());
        });
        if let Some(view) = previous {
            self.close(view.entity_id(), window, cx);
        }
        let run = TaskRun {
            ended: on_end,
            ready: on_ready,
            started: on_start,
        };
        (run, on_open)
    }

    /// Brings `view` to the front.
    pub fn show(
        &mut self,
        view: &Entity<TerminalView>,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(index) = self.tabs.iter().position(|tab| tab.view == *view) {
            self.active = index;
            if focus {
                self.focus_active(window, cx);
            }
            cx.notify();
        }
    }

    /// Runs Run Code's helper in the Run terminal, replacing the previous run (which is
    /// stopped first if it still runs).
    pub fn run_code(
        &mut self,
        program: terminal::shell::Shell,
        cwd: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let previous = self.run_tab.take();
        if let Some(tab) =
            previous.and_then(|id| self.tabs.iter().find(|t| t.view.entity_id() == id))
        {
            tab.view.read(cx).stop();
        }
        let launch = Launch {
            program: Some(program),
            pseudo: None,
            cwd: Some(cwd),
            env: Vec::new(),
            role: Role::RunCode,
        };
        // Started before the old tab closes, so the panel never looks empty and hides.
        self.start(launch, window, cx, |_, _| {});
        if let Some(id) = previous {
            self.close(id, window, cx);
        }
    }

    /// Runs a task's helper in the terminal of the task `label`, replacing its previous
    /// run (which is stopped first if it still runs). It does not take the focus.
    pub fn run_task(
        &mut self,
        watch: Watch,
        program: terminal::shell::Shell,
        cwd: PathBuf,
        env: Vec<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> TaskRun {
        let label = watch.label.clone();
        let previous = self.task_tab(&label).map(|t| t.view.clone());
        if let Some(view) = &previous {
            view.read(cx).stop();
        }
        let (ended, on_end) = oneshot::channel();
        let (ready, on_ready) = oneshot::channel();
        let launch = Launch {
            program: Some(program),
            pseudo: None,
            cwd: Some(cwd),
            env,
            role: Role::Task(TaskRole {
                label,
                ended,
                watch,
                ready,
                opened: None,
            }),
        };
        let (started, on_start) = oneshot::channel();
        self.start(launch, window, cx, move |pid, _| {
            let _ = started.send(pid.ok().flatten());
        });
        if let Some(view) = previous {
            self.close(view.entity_id(), window, cx);
        }
        TaskRun {
            ended: on_end,
            ready: on_ready,
            started: on_start,
        }
    }

    fn task_tab(&self, label: &str) -> Option<&Tab> {
        self.tabs
            .iter()
            .find(|t| t.task.as_ref().is_some_and(|(l, _)| l == label))
    }

    /// The labels of the tasks that run now.
    pub fn running_tasks(&self, cx: &App) -> Vec<String> {
        self.tabs
            .iter()
            .filter(|t| t.view.read(cx).exit_code().is_none())
            .filter_map(|t| t.task.as_ref().map(|(label, _)| label.clone()))
            .collect()
    }

    /// Stops a task because the user asked to: whoever waits for it learns that it was
    /// called off, not that it failed.
    pub fn stop_task(&mut self, label: &str, cx: &App) {
        for tab in &mut self.tabs {
            if let Some((_, waiting)) = tab.task.as_mut().filter(|(l, _)| l == label) {
                *waiting = None;
                tab.view.read(cx).stop();
            }
        }
    }

    /// Brings a task's terminal to the front, without focusing it.
    pub fn show_task(&mut self, label: &str, cx: &mut Context<Self>) {
        let index =
            (self.tabs.iter()).position(|t| t.task.as_ref().is_some_and(|(l, _)| l == label));
        if let Some(index) = index {
            self.active = index;
            cx.notify();
        }
    }

    /// Stops the program Run Code started. Returns whether one was running.
    pub fn stop_code(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(view) = self.run_view() else {
            return false;
        };
        let running = view.read(cx).exit_code().is_none();
        if running {
            view.read(cx).stop();
        }
        running
    }

    /// Whether a program Run Code started is still running.
    pub fn code_running(&self, cx: &App) -> bool {
        self.run_view()
            .is_some_and(|v| v.read(cx).exit_code().is_none())
    }

    fn run_view(&self) -> Option<&Entity<TerminalView>> {
        let id = self.run_tab?;
        self.tabs
            .iter()
            .find(|t| t.view.entity_id() == id)
            .map(|t| &t.view)
    }

    /// Starts what `launch` says in a new terminal.
    fn start(
        &mut self,
        launch: Launch,
        window: &mut Window,
        cx: &mut Context<Self>,
        started: impl FnOnce(Result<Option<u32>, String>, &mut App) + 'static,
    ) {
        if self.tabs.len() + self.starting >= MAX_TERMINALS {
            let message =
                format!("At most {MAX_TERMINALS} terminals can be open. Close one first.");
            cx.emit(PanelEvent::Message(message.clone()));
            if let Role::Task(task) = launch.role {
                let _ = task.ended.send(Err(message.clone()));
            }
            started(Err(message), cx);
            return;
        }
        self.starting += 1;
        cx.notify();
        // A first size; the view resizes the terminal as soon as it is laid out.
        let (cols, rows) = self
            .tabs
            .get(self.active)
            .map(|t| t.view.read(cx).grid_size())
            .unwrap_or((120, 20));
        // A program (not a shell) keeps its terminal after it ends, so its output can
        // still be read; so does a task.
        let Launch {
            program,
            pseudo,
            cwd,
            env,
            role,
        } = launch;
        let keep_on_exit = program.is_some() || matches!(role, Role::Task(_));
        cx.spawn_in(window, async move |this, cx| {
            let (tx, rx) = mpsc::unbounded();
            // Reading settings and starting the shell touch the disk and create a
            // process: off the UI thread.
            let spawned = cx
                .background_spawn(async move {
                    let (settings, settings_problem) = Settings::load();
                    let scrollback = settings
                        .other
                        .get("terminal.integrated.scrollback")
                        .and_then(|v| v.as_u64())
                        .map_or(DEFAULT_SCROLLBACK, |n| (n as usize).min(MAX_SCROLLBACK));
                    let wake = move || {
                        // Fails only once the view is gone.
                        let _ = tx.unbounded_send(());
                    };
                    if let Some(name) = pseudo {
                        let options = terminal::PseudoOptions {
                            name,
                            scrollback,
                            cols,
                            rows,
                            cell_width: 8,
                            cell_height: 16,
                        };
                        return (Terminal::pseudo(options, wake), settings_problem);
                    }
                    let (shell, shell_problem) = match program {
                        Some(program) => (program, None),
                        None => terminal::shell::resolve(&settings.other),
                    };
                    let terminal = Terminal::spawn(
                        terminal::Options {
                            shell,
                            cwd: cwd.or_else(home_dir),
                            scrollback,
                            cols,
                            rows,
                            cell_width: 8,
                            cell_height: 16,
                            env,
                        },
                        wake,
                    );
                    (terminal, shell_problem.or(settings_problem))
                })
                .await;
            let mut started = Some(started);
            this.update_in(cx, |this, window, cx| {
                this.starting -= 1;
                let (terminal, problem) = spawned;
                if let Some(problem) = problem {
                    cx.emit(PanelEvent::Message(problem));
                }
                match terminal {
                    Ok(terminal) => {
                        let pid = terminal.pid();
                        this.add(terminal, rx, keep_on_exit, role, window, cx);
                        if let Some(started) = started.take() {
                            started(Ok(pid), cx);
                        }
                    }
                    Err(err) => {
                        let message = format!("Could not start the terminal: {err:#}");
                        cx.emit(PanelEvent::Message(message.clone()));
                        if let Role::Task(task) = role {
                            let _ = task.ended.send(Err(message.clone()));
                        }
                        if this.is_empty() {
                            cx.emit(PanelEvent::Hide);
                        }
                        if let Some(started) = started.take() {
                            started(Err(message), cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
            // The panel is gone: whoever waits still gets an answer.
            if let Some(started) = started.take() {
                cx.update(|_, cx| started(Err("The terminal panel was closed.".into()), cx))
                    .ok();
            }
        })
        .detach();
    }

    fn add(
        &mut self,
        terminal: Terminal,
        wakes: mpsc::UnboundedReceiver<()>,
        keep_on_exit: bool,
        role: Role,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = cx.new(|cx| TerminalView::new(terminal, wakes, window, cx));
        let subscription = cx.subscribe_in(&view, window, move |this, view, event, window, cx| {
            match event {
                TerminalEvent::TitleChanged => cx.notify(),
                // A shell that ended normally closes its terminal, as `exit` does in
                // VS Code; one that failed stays so its last output can be read, and
                // so does a program's (Press any key closes it).
                TerminalEvent::Exited => {
                    if this.run_tab == Some(view.entity_id()) {
                        cx.emit(PanelEvent::CodeRunChanged);
                    }
                    let code = view.read(cx).exit_code().flatten();
                    let tab = this.tabs.iter_mut().find(|t| t.view == *view);
                    if let Some((_, waiting)) = tab.and_then(|t| t.task.as_mut())
                        && let Some(ended) = waiting.take()
                    {
                        // Fails only if nothing waits any more.
                        let _ = ended.send(Ok(code));
                    }
                    if !keep_on_exit
                        && matches!(view.read(cx).exit_code(), Some(Some(0)) | Some(None))
                    {
                        this.close(view.entity_id(), window, cx);
                    }
                    cx.notify();
                }
                TerminalEvent::CloseRequested => this.close(view.entity_id(), window, cx),
                // For the extension that writes to it.
                TerminalEvent::Input(_) | TerminalEvent::Resized { .. } => {}
            }
        });
        let mut focus = true;
        let mut watching = None;
        let task = match role {
            Role::Plain => None,
            Role::RunCode => {
                view.update(cx, |v, _| v.set_run_code());
                self.run_tab = Some(view.entity_id());
                cx.emit(PanelEvent::CodeRunChanged);
                None
            }
            Role::Task(task) => {
                view.update(cx, |v, _| v.set_run_code());
                focus = false;
                watching = Some(task_problems::watch(&view, task.watch, task.ready, cx));
                if let Some(opened) = task.opened {
                    // Fails only if nothing waits any more.
                    let _ = opened.send(view.clone());
                }
                Some((task.label, Some(task.ended)))
            }
            Role::Extension(name, opened) => {
                view.update(cx, |v, _| v.set_name(name));
                focus = false;
                // Fails only if nothing waits any more.
                let _ = opened.send(view.clone());
                None
            }
        };
        self.tabs.push(Tab {
            view,
            number: self.next_number,
            task,
            _watching: watching,
            _subscription: subscription,
        });
        self.next_number += 1;
        self.active = self.tabs.len() - 1;
        if focus {
            self.focus_active(window, cx);
        }
    }

    pub fn focus_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active) {
            window.focus(&tab.view.focus_handle(cx), cx);
        }
        cx.notify();
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.tabs
            .iter()
            .any(|t| t.view.focus_handle(cx).contains_focused(window, cx))
    }

    /// The terminals, for the Processes view: id, "1: pwsh", and a meter while the
    /// shell runs.
    pub fn terminals(&self, cx: &App) -> Vec<(gpui::EntityId, SharedString, Option<procs::Meter>)> {
        self.tabs
            .iter()
            .map(|t| {
                let view = t.view.read(cx);
                (
                    t.view.entity_id(),
                    format!("{}: {}", t.number, view.title()).into(),
                    view.meter(),
                )
            })
            .collect()
    }

    /// Ends terminal `id`'s shell and removes it (from the Processes view).
    pub fn kill(&mut self, id: gpui::EntityId, window: &mut Window, cx: &mut Context<Self>) {
        self.close(id, window, cx);
    }

    /// Ends the active terminal's shell and removes it.
    pub fn kill_active(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.tabs.get(self.active) {
            let id = tab.view.entity_id();
            self.close(id, window, cx);
        }
    }

    fn close(&mut self, id: gpui::EntityId, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.tabs.iter().position(|t| t.view.entity_id() == id) else {
            return;
        };
        let had_focus = self.tabs[index]
            .view
            .focus_handle(cx)
            .contains_focused(window, cx);
        // Dropping the view drops the terminal, which ends the shell.
        self.tabs.remove(index);
        if self.run_tab == Some(id) {
            self.run_tab = None;
            cx.emit(PanelEvent::CodeRunChanged);
        }
        if self.active >= self.tabs.len() {
            self.active = self.tabs.len().saturating_sub(1);
        } else if index < self.active {
            self.active -= 1;
        }
        if self.is_empty() {
            cx.emit(PanelEvent::Hide);
        } else if had_focus {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    pub fn activate(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index < self.tabs.len() {
            self.active = index;
            self.focus_active(window, cx);
        }
    }

    /// Moves to the next (or previous) terminal.
    pub fn cycle(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let n = self.tabs.len();
        if n > 1 {
            let next = if forward {
                (self.active + 1) % n
            } else {
                (self.active + n - 1) % n
            };
            self.activate(next, window, cx);
        }
    }

    fn icon_button(
        id: &'static str,
        icon: Icon,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> impl IntoElement {
        div()
            .id(id)
            .p(scaled(3.))
            .rounded_sm()
            .cursor_pointer()
            .hover(|d| d.bg(theme::list_hover()))
            .on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| on_click(this, window, cx)),
            )
            .child(
                svg()
                    .path(icon.path())
                    .size(scaled(16.))
                    .text_color(theme::foreground()),
            )
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .map(PathBuf::from)
        .filter(|p| p.is_dir())
}

impl Render for TerminalPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs: Vec<(usize, SharedString, bool)> = self
            .tabs
            .iter()
            .enumerate()
            .map(|(i, t)| {
                (
                    i,
                    format!("{}: {}", t.number, t.view.read(cx).title()).into(),
                    i == self.active,
                )
            })
            .collect();
        if let Some(tab) = self.tabs.get(self.active) {
            self.strip
                .follow(tab.view.entity_id().as_u64(), self.active);
        }
        let starting = self.starting > 0;
        div()
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel_background())
            .child(
                div()
                    .flex_none()
                    .h(scaled(35.))
                    .pl_4()
                    .pr_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(view_tabs(PanelView::Terminal, cx))
                    .child(
                        div()
                            .id("terminal-tabs")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .gap_1()
                            .overflow_x_scroll()
                            .track_scroll(&self.strip.scroll)
                            .children(tabs.into_iter().map(|(i, title, active)| {
                                div()
                                    .id(("terminal-tab", i))
                                    .flex_none()
                                    .max_w(scaled(220.))
                                    .px_2()
                                    .py(scaled(2.))
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_ellipsis()
                                    .text_size(scaled(12.))
                                    .text_color(if active {
                                        theme::foreground()
                                    } else {
                                        theme::muted_foreground()
                                    })
                                    .list_row(active)
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.activate(i, window, cx)
                                        },
                                    ))
                                    .child(title)
                            }))
                            .when(starting, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .px_2()
                                        .text_size(scaled(12.))
                                        .text_color(theme::muted_foreground())
                                        .child("Starting…"),
                                )
                            }),
                    )
                    .child(Self::icon_button(
                        "terminal-new",
                        Icon::Plus,
                        cx,
                        |this, window, cx| {
                            let cwd = this.cwd.clone();
                            this.new_terminal(cwd, window, cx)
                        },
                    ))
                    .child(Self::icon_button(
                        "terminal-kill",
                        Icon::Trash,
                        cx,
                        |this, window, cx| this.kill_active(window, cx),
                    ))
                    .child(Self::icon_button(
                        "terminal-hide",
                        Icon::Close,
                        cx,
                        |_, _, cx| cx.emit(PanelEvent::Hide),
                    )),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .map(|d| match self.tabs.get(self.active) {
                        Some(tab) => d.child(tab.view.clone()),
                        None => d.child(div().p_4().text_color(theme::muted_foreground()).child(
                            if starting {
                                "Starting the shell…"
                            } else {
                                ""
                            },
                        )),
                    }),
            )
    }
}
