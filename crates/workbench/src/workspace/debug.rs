//! Run and Debug in the window: starting a session (trust, saving, launch.json, the
//! chosen configuration), what the debugger asks for (show where it stopped, run the
//! program in a terminal), the breakpoint menu and prompts, and the session commands.

use ::tasks::variables::Input;
use dap::{Compound, LaunchConfig};
use editor::{Breakpoint, Buffer};
use futures::channel::oneshot;
use gpui::{AsyncWindowContext, Entity, PromptLevel, Subscription, WeakEntity};

use super::extension_debug::{self, Next};
use super::tasks::{self, Outcome};
use super::*;
use crate::consent;
use crate::debug_view::{DebugView, DebugViewEvent};
use crate::debugger::{self, Debugger, DebuggerEvent, SessionState, StartRequest, StepCommand};
use crate::language_servers::LanguageServers;
use crate::panel_tabs::PanelView;
use crate::quick_input::{ListItem, Pick};
use refactor::QuickPurpose;

/// What a breakpoint menu entry does.
#[derive(Clone, Copy, Debug)]
pub(super) enum BreakpointAction {
    Toggle,
    SetEnabled(bool),
    Edit(BreakpointField),
}

/// The text of a breakpoint a prompt edits.
#[derive(Clone, Copy, Debug)]
pub(super) enum BreakpointField {
    Condition,
    HitCount,
    LogMessage,
}

impl BreakpointField {
    fn prompt(self) -> &'static str {
        match self {
            BreakpointField::Condition => {
                "Stop only when this expression is true (empty: always), then Enter"
            }
            BreakpointField::HitCount => {
                "Stop only on these hits, such as \"> 3\" or \"% 2\" (empty: every hit), then Enter"
            }
            BreakpointField::LogMessage => {
                "Log this instead of stopping; {expressions} are filled in (empty: stop), then Enter"
            }
        }
    }

    /// The verb before what was typed.
    fn confirm(self) -> &'static str {
        match self {
            BreakpointField::Condition => "Stop only when",
            BreakpointField::HitCount => "Stop only on hits",
            BreakpointField::LogMessage => "Log",
        }
    }

    fn confirm_empty(self) -> &'static str {
        match self {
            BreakpointField::Condition => "Stop always",
            BreakpointField::HitCount => "Stop on every hit",
            BreakpointField::LogMessage => "Stop instead of logging",
        }
    }

    fn get(self, b: &Breakpoint) -> Option<&String> {
        match self {
            BreakpointField::Condition => b.condition.as_ref(),
            BreakpointField::HitCount => b.hit_condition.as_ref(),
            BreakpointField::LogMessage => b.log_message.as_ref(),
        }
    }

    fn set(self, b: &mut Breakpoint, text: Option<String>) {
        match self {
            BreakpointField::Condition => b.condition = text,
            BreakpointField::HitCount => b.hit_condition = text,
            BreakpointField::LogMessage => b.log_message = text,
        }
    }
}

impl Workspace {
    pub(super) fn watch_debugger(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Subscription> {
        let debugger = Debugger::global(cx)?;
        Some(
            cx.subscribe_in(&debugger, window, |this, _, event, window, cx| {
                this.on_debugger_event(event, window, cx)
            }),
        )
    }

    /// The Run and Debug view, made the first time it is shown.
    pub(super) fn debug_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DebugView> {
        if let Some((view, _)) = &self.debug_view {
            return view.clone();
        }
        let folder = self.root(cx);
        let view = cx.new(|cx| DebugView::new(folder, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                DebugViewEvent::Start => this.start_debugging(false, false, window, cx),
                DebugViewEvent::PickConfig => this.start_debugging(false, true, window, cx),
                DebugViewEvent::OpenLaunchJson => this.open_launch_json(window, cx),
                DebugViewEvent::OpenLocation { path, line } => {
                    this.show_line(path.clone(), *line, window, cx)
                }
                DebugViewEvent::AddWatch => this.prompt_watch(window, cx),
            });
        self.debug_view = Some((view.clone(), subscription));
        view
    }

    /// The open folder changed: launch.json is read from the new one.
    pub(super) fn debug_folder_changed(&mut self, cx: &mut Context<Self>) {
        let folder = self.root(cx);
        if let Some((view, _)) = &self.debug_view {
            view.update(cx, |v, cx| v.set_folder(folder, cx));
        }
    }

    /// launch.json was saved in the editor.
    pub(super) fn launch_json_saved(&mut self, path: &Path, cx: &mut Context<Self>) {
        let is_launch = self
            .root(cx)
            .is_some_and(|root| dap::launch::launch_json_path(&root) == path);
        if is_launch && let Some((view, _)) = &self.debug_view {
            view.update(cx, |v, cx| v.reload_launch(cx));
        }
    }

    /// Hands an editor's document to the debugger (breakpoints, the stopped line).
    pub(super) fn attach_debugger(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let Some(debugger) = Debugger::global(cx) else {
            return;
        };
        let buffer = editor.read(cx).buffer().clone();
        if buffer.read(cx).is_read_only() || buffer.read(cx).doc().path.is_none() {
            return;
        }
        debugger.update(cx, |d, cx| d.register(&buffer, cx));
    }

    fn on_debugger_event(
        &mut self,
        event: &DebuggerEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            DebuggerEvent::ShowLocation { path, line } => {
                self.show_line(path.clone(), *line, window, cx)
            }
            DebuggerEvent::ShowSource { source, line } => {
                self.show_source(source, *line, window, cx)
            }
            DebuggerEvent::RunInTerminal { session, seq, args } => {
                self.run_in_terminal(*session, *seq, args.clone(), window, cx)
            }
            DebuggerEvent::Message(message) => self.show_message(message.clone(), cx),
            DebuggerEvent::NeedsJsDebug => self.offer_js_debug(window, cx),
            DebuggerEvent::SessionStarted => {
                // Whatever led here ("trust it first") is done with.
                self.message = None;
                self.show_debug_console(false, window, cx);
                self.debug_view(window, cx);
                self.sidebar_view = SidebarView::Debug;
                self.sidebar_visible = true;
                cx.notify();
            }
            DebuggerEvent::SessionEnded { id, restart } => {
                if let Some(request) = self.debugging.remove(id) {
                    self.debugging_ended(request, *restart, window, cx);
                }
                cx.notify();
            }
        }
    }

    /// A JavaScript session needs js-debug, which is not there: asks before downloading
    /// it. Downloading code is the user's call, so "Not Now" is what Enter presses.
    fn offer_js_debug(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let detail = format!(
            "JavaScript and TypeScript are debugged with Microsoft's js-debug {} ({}, MIT \
            licence), downloaded from github.com/microsoft/vscode-js-debug, checked against a \
            fixed checksum and kept in Knurl's debug-adapters folder. It runs with Node.js \
            when you debug.",
            extensions::js_debug::VERSION,
            extensions::js_debug::SIZE_TEXT,
        );
        let answer = consent::ask(
            PromptLevel::Info,
            "Download the JavaScript debugger?",
            &detail,
            "Download",
            "Not Now",
            window,
            cx,
        );
        cx.spawn_in(window, async move |_, cx| {
            if !answer.await {
                return;
            }
            cx.update(|_, cx| Self::download_js_debug(cx)).ok();
        })
        .detach();
    }

    /// Downloads js-debug, if the debugger runs.
    fn download_js_debug(cx: &mut App) {
        if let Some(debugger) = Debugger::global(cx) {
            debugger.update(cx, |d, cx| d.download_js_debug(cx));
        }
    }

    /// Opens `path` with the cursor on `line` (0-based) and focuses it.
    fn show_line(
        &mut self,
        path: PathBuf,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let target = text::normalize_path(&path);
        self.open_path_then(&path, window, cx, move |this, window, cx| {
            if this.active_tab().path(cx).as_deref() != Some(target.as_path()) {
                return;
            }
            if let Some(editor) = this.active_editor(cx) {
                editor.update(cx, |e, cx| e.go_to_line(line + 1, None, window, cx));
                this.focus_active(window, cx);
            }
        });
    }

    /// Shows `line` (0-based) of code that has no file, in the tab that has it or a new
    /// one.
    fn show_source(
        &mut self,
        source: &Entity<Buffer>,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .all_tabs()
            .find(|t| t.editor().is_some() && t.buffer_id(cx) == Some(source.entity_id()))
            .map(|t| t.id);
        match open {
            Some(id) => self.activate_tab(id, window, cx),
            None => {
                let editor = cx.new(|cx| Editor::for_buffer(source.clone(), cx));
                let group = self.active_group;
                self.add_editor_view(group, editor, window, cx);
            }
        }
        if let Some(editor) = self.active_editor(cx) {
            editor.update(cx, |e, cx| e.go_to_line(line + 1, None, window, cx));
            self.focus_active(window, cx);
        }
    }

    /// The adapter asks to start the program in a terminal, where it can read input.
    fn run_in_terminal(
        &mut self,
        session: u64,
        seq: i64,
        args: dap::types::RunInTerminalArguments,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(debugger) = Debugger::global(cx) else {
            return;
        };
        let program = Path::new(&args.args[0]);
        let found = if program.is_absolute() {
            program.is_file().then(|| program.to_path_buf())
        } else {
            procs::find_program(&args.args[0])
        };
        let Some(program) = found else {
            let message = format!("{} was not found.", args.args[0]);
            debugger.update(cx, |d, _| {
                d.answer_run_in_terminal(session, seq, Err(message))
            });
            return;
        };
        let shell = ::terminal::Shell {
            name: args.title.clone().unwrap_or_else(|| "Debug".into()),
            program,
            args: args.args[1..].to_vec(),
        };
        // Variables set to null would be removed; the terminal can only add, so those
        // are left as they are.
        let env: Vec<(String, String)> = args
            .env
            .iter()
            .flatten()
            .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_string())))
            .collect();
        let cwd = Some(PathBuf::from(&args.cwd)).filter(|p| !args.cwd.is_empty() && p.is_dir());
        let panel = self.terminal_panel(window, cx);
        self.panel_visible = true;
        self.panel_view = PanelView::Terminal;
        let weak = debugger.downgrade();
        panel.update(cx, |panel, cx| {
            panel.run_program(shell, cwd, env, window, cx, move |pid, cx| {
                if let Some(debugger) = weak.upgrade() {
                    debugger.update(cx, |d, _| d.answer_run_in_terminal(session, seq, pid));
                }
            });
        });
        cx.notify();
    }

    // ---------------------------------------------------------------- starting

    /// F5 continues a paused session, or starts the chosen configuration if nothing is
    /// debugged. Ctrl+F5 (`no_debug`) and `pick`, which asks for the configuration
    /// first, start one beside those that run.
    pub(super) fn start_debugging(
        &mut self,
        no_debug: bool,
        pick: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(debugger) = Debugger::global(cx) else {
            return;
        };
        if !no_debug
            && !pick
            && let Some(state) = debugger.read(cx).state()
        {
            if state == SessionState::Stopped {
                debugger.update(cx, |d, cx| d.command(StepCommand::Continue, cx));
            }
            return;
        }
        if self.launch_queue.try_lock().is_none() {
            return self.show_message("A debug session is already being started.".into(), cx);
        }
        let Some(mut vars) = self.launch_variables(cx) else {
            return self.show_message("Open a folder or a file to debug.".into(), cx);
        };
        let language = self
            .active_editor(cx)
            .map(|e| e.read(cx).buffer().read(cx).language_name());
        // Without launch.json: the editor's own debugger for the file, or else what an
        // extension makes of an empty configuration.
        let own = language.and_then(debugger::current_file_config);
        let fallback = own.or_else(|| {
            let kind = extension_debug_type(language?, cx)?;
            Some(LaunchConfig {
                name: kind.clone(),
                kind,
                request: "launch".into(),
                body: serde_json::Map::new(),
            })
        });
        let folder = vars.workspace_folder.clone();
        if !self.trusted_or_ask(
            &folder,
            "Debugging runs programs from this folder: trust it first.",
            window,
            cx,
            move |this, window, cx| this.start_debugging(no_debug, pick, window, cx),
        ) {
            return;
        }
        // As VS Code does by default: what is debugged is what is on disk.
        self.save_group_before_debugging(cx);
        let chosen = debugger.read(cx).selected_config.clone();
        cx.spawn_in(window, async move |this, cx| {
            let (read, settings) = cx
                .background_spawn(async move {
                    (debugger::read_launch(&folder), Settings::load().0.other)
                })
                .await;
            vars.settings = settings;
            let (mut choices, inputs) = match read {
                Ok(file) => file.map(choices).unwrap_or_default(),
                Err(err) => {
                    this.update(cx, |this, cx| this.show_message(err, cx)).ok();
                    return;
                }
            };
            let fallback = fallback.map(Choice::One);
            // The one chosen last was renamed or removed: the user picks again rather than
            // a different configuration starting by surprise.
            let at = (chosen.as_deref()).map(|name| choices.iter().position(|c| c.name() == name));
            let stale = matches!(at, Some(None)) && !choices.is_empty();
            let choice = if pick || stale {
                if let Some(f) = fallback.filter(|f| !choices.iter().any(|c| c.name() == f.name()))
                {
                    choices.push(f);
                }
                let asked = this.update_in(cx, |this, window, cx| {
                    this.pick_debug_config(&choices, window, cx)
                });
                let Ok(Some(picked)) = asked else { return };
                let Some(index) = picked.await.ok().filter(|&i| i < choices.len()) else {
                    return;
                };
                let choice = choices.swap_remove(index);
                let name = choice.name().to_owned();
                debugger.update(cx, |d, cx| {
                    d.selected_config = Some(name);
                    cx.notify();
                });
                choice
            } else {
                let choice = if choices.is_empty() {
                    fallback
                } else {
                    Some(choices.swap_remove(at.flatten().unwrap_or(0)))
                };
                let Some(choice) = choice else {
                    this.update_in(cx, |this, window, cx| {
                        this.show_message(
                            "Nothing to debug here: add a configuration with the gear in Run and \
                             Debug (Open 'launch.json')."
                                .into(),
                            cx,
                        );
                        this.show_debug(window, cx);
                    })
                    .ok();
                    return;
                };
                choice
            };
            if !start_again(&this, &debugger, &choice, cx).await {
                return;
            }
            let (before, configs, group) = match choice {
                Choice::One(config) => (None, vec![config], None),
                Choice::All(compound) => {
                    let group =
                        (compound.stop_all).then(|| debugger.update(cx, |d, _| d.new_group()));
                    (compound.pre_launch_task, compound.configurations, group)
                }
            };
            let requests = (configs.into_iter())
                .map(|config| StartRequest {
                    config,
                    vars: vars.clone(),
                    no_debug,
                    group,
                    extension: None,
                    resolved: None,
                })
                .collect();
            launch(&this, before.as_deref(), requests, &inputs, cx).await;
        })
        .detach();
    }

    /// A session this window started is over: runs its `postDebugTask`, then starts
    /// it again if that was asked for.
    fn debugging_ended(
        &mut self,
        request: StartRequest,
        restart: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            if let Some(task) = request.config.post_debug_task()
                && let Outcome::Failed(problem) =
                    tasks::run_named(&this, task, request.vars.clone(), cx).await
            {
                this.update(cx, |this, cx| {
                    this.show_message(format!("postDebugTask: {problem}"), cx)
                })
                .ok();
            }
            if restart {
                // Its questions were answered the first time; the process it was
                // attached to may be gone, and its number another's.
                let mut request = request;
                request.vars.process = None;
                launch(&this, None, vec![request], &[], cx).await;
            }
        })
        .detach();
    }

    /// Saves the active group's changed files, so the program runs what is shown.
    fn save_group_before_debugging(&mut self, cx: &mut Context<Self>) {
        let editors: Vec<Entity<Editor>> = self
            .group()
            .tabs
            .iter()
            .filter_map(|t| t.doc_editor().cloned())
            .collect();
        for editor in editors {
            if editor.read(cx).doc(cx).path.is_some() {
                editor.update(cx, |e, cx| e.save_if_dirty(cx));
            }
        }
    }

    fn pick_debug_config(
        &mut self,
        choices: &[Choice],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<oneshot::Receiver<usize>> {
        if choices.is_empty() {
            self.show_message(
                "There are no configurations: open launch.json with the gear in Run and Debug."
                    .into(),
                cx,
            );
            return None;
        }
        let items = choices
            .iter()
            .map(|c| (c.name().to_owned(), c.detail()))
            .collect();
        Some(self.choose(items, "Choose what to debug".into(), window, cx))
    }

    /// Opens the folder's launch.json, making one for the active file's language first
    /// if there is none (never replacing one).
    pub(super) fn open_launch_json(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(folder) = self.root(cx) else {
            self.show_message(
                "Open a folder first: launch.json lives in its .vscode folder.".into(),
                cx,
            );
            return;
        };
        let path = dap::launch::launch_json_path(&folder);
        if !path.exists() {
            let language = self.active_editor(cx).map_or("Plain Text", |e| {
                e.read(cx).buffer().read(cx).language_name()
            });
            // A language the editor's own debugger does not know, but an extension's does.
            if debugger::current_file_config(language).is_none()
                && let Some(kind) = extension_debug_type(language, cx)
            {
                return self.launch_json_of_extension(path, kind, window, cx);
            }
            let made = write_new_launch(&path, dap::launch::template(language));
            if let Err(err) = made
                && err.kind() != std::io::ErrorKind::AlreadyExists
            {
                self.show_message(format!("Could not create launch.json: {err}"), cx);
                return;
            }
            if let Some((view, _)) = &self.debug_view {
                view.update(cx, |v, cx| v.reload_launch(cx));
            }
        }
        self.open_path(&path, window, cx);
    }

    /// Makes launch.json with the configurations an extension's debugger offers (its
    /// providers', or else those its manifest names), then opens it.
    fn launch_json_of_extension(
        &mut self,
        path: PathBuf,
        kind: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let provided = servers.update(cx, |s, cx| s.debug_provided(&kind, cx));
        cx.spawn_in(window, async move |this, cx| {
            let mut configurations = provided.await;
            if configurations.is_empty() {
                configurations = servers.read_with(cx, |s, cx| s.debug_initial_written(&kind, cx));
            }
            let text = launch_text(&configurations);
            let at = path.clone();
            let made = cx
                .background_spawn(async move { write_new_launch(&at, &text) })
                .await;
            this.update_in(cx, |this, window, cx| {
                if let Err(err) = made
                    && err.kind() != std::io::ErrorKind::AlreadyExists
                {
                    return this.show_message(format!("Could not create launch.json: {err}"), cx);
                }
                if let Some((view, _)) = &this.debug_view {
                    view.update(cx, |v, cx| v.reload_launch(cx));
                }
                this.open_path(&path, window, cx);
            })
            .ok();
        })
        .detach();
    }

    fn show_debug(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.debug_view(window, cx);
        self.sidebar_view = SidebarView::Debug;
        self.sidebar_visible = true;
        cx.notify();
    }

    // ---------------------------------------------------------------- session commands

    pub(super) fn debug_command(&mut self, command: StepCommand, cx: &mut Context<Self>) {
        if let Some(debugger) = Debugger::global(cx) {
            debugger.update(cx, |d, cx| d.command(command, cx));
        }
    }

    pub(super) fn stop_debugging(&mut self, cx: &mut Context<Self>) {
        if let Some(debugger) = Debugger::global(cx) {
            debugger.update(cx, |d, cx| d.stop(cx));
        }
    }

    pub(super) fn restart_debugging(&mut self, cx: &mut Context<Self>) {
        if let Some(debugger) = Debugger::global(cx) {
            debugger.update(cx, |d, cx| d.restart(cx));
        }
    }

    pub(super) fn debugging_state(&self, cx: &App) -> Option<SessionState> {
        Debugger::global(cx).and_then(|d| d.read(cx).state())
    }

    /// Asks which of the running sessions to look at.
    fn select_debug_session(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(debugger) = Debugger::global(cx) else {
            return;
        };
        let (ids, items): (Vec<u64>, Vec<(String, String)>) = (debugger.read(cx))
            .shown_sessions()
            .map(|s| (s.id, (s.name.to_string(), s.status().to_string())))
            .unzip();
        if ids.is_empty() {
            return self.show_message("No debug session is running.".into(), cx);
        }
        let picked = self.choose(items, "Choose the debug session to show".into(), window, cx);
        cx.spawn_in(window, async move |_, cx| {
            if let Some(&id) = picked.await.ok().and_then(|at| ids.get(at)) {
                debugger.update(cx, |d, cx| d.focus_session(id, cx));
            }
        })
        .detach();
    }

    pub(super) fn register_debug_actions(d: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        d.on_action(
            cx.listener(|this, _: &StartDebugging, w, cx| {
                this.start_debugging(false, false, w, cx)
            }),
        )
        .on_action(cx.listener(|this, _: &RunWithoutDebugging, w, cx| {
            this.start_debugging(true, false, w, cx)
        }))
        .on_action(cx.listener(|this, _: &SelectAndStartDebugging, w, cx| {
            this.start_debugging(false, true, w, cx)
        }))
        .on_action(
            cx.listener(|_, _: &DownloadJavaScriptDebugger, _, cx| Self::download_js_debug(cx)),
        )
        .on_action(
            cx.listener(|this, _: &SelectDebugSession, w, cx| this.select_debug_session(w, cx)),
        )
        .on_action(cx.listener(|this, _: &ContinueDebugging, _, cx| {
            this.debug_command(StepCommand::Continue, cx)
        }))
        .on_action(
            cx.listener(|this, _: &PauseDebugging, _, cx| {
                this.debug_command(StepCommand::Pause, cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &StepOver, _, cx| this.debug_command(StepCommand::StepOver, cx)),
        )
        .on_action(
            cx.listener(|this, _: &StepInto, _, cx| this.debug_command(StepCommand::StepInto, cx)),
        )
        .on_action(
            cx.listener(|this, _: &StepOut, _, cx| this.debug_command(StepCommand::StepOut, cx)),
        )
        .on_action(cx.listener(|this, _: &StopDebugging, _, cx| this.stop_debugging(cx)))
        .on_action(cx.listener(|this, _: &RestartDebugging, _, cx| this.restart_debugging(cx)))
        .on_action(cx.listener(|this, _: &OpenLaunchJson, w, cx| this.open_launch_json(w, cx)))
        .on_action(cx.listener(|this, _: &AddConditionalBreakpoint, w, cx| {
            this.add_breakpoint_with(BreakpointField::Condition, w, cx)
        }))
        .on_action(cx.listener(|this, _: &AddLogPoint, w, cx| {
            this.add_breakpoint_with(BreakpointField::LogMessage, w, cx)
        }))
        .on_action(cx.listener(|this, _: &EditBreakpoint, w, cx| this.edit_breakpoint(w, cx)))
        .on_action(cx.listener(|this, _: &RemoveAllBreakpoints, _, cx| {
            this.all_breakpoints(AllBreakpoints::Remove, cx)
        }))
        .on_action(cx.listener(|this, _: &EnableAllBreakpoints, _, cx| {
            this.all_breakpoints(AllBreakpoints::Enable, cx)
        }))
        .on_action(cx.listener(|this, _: &DisableAllBreakpoints, _, cx| {
            this.all_breakpoints(AllBreakpoints::Disable, cx)
        }))
        .on_action(cx.listener(|this, _: &AddToWatch, w, cx| this.add_selection_to_watch(w, cx)))
        .on_action(cx.listener(|this, _: &AddWatchExpression, w, cx| this.prompt_watch(w, cx)))
    }

    // ---------------------------------------------------------------- breakpoints

    /// The active editor's document and cursor line, for breakpoint commands.
    fn breakpoint_target(&mut self, cx: &mut Context<Self>) -> Option<(Entity<Buffer>, usize)> {
        let editor = self.active_editor(cx)?;
        let e = editor.read(cx);
        let buffer = e.buffer().clone();
        if buffer.read(cx).doc().path.is_none() || buffer.read(cx).is_read_only() {
            self.show_message("Breakpoints need a saved file.".into(), cx);
            return None;
        }
        Some((buffer, e.cursor_line()))
    }

    /// Right-click on a line's breakpoint spot: what can be done there.
    pub(super) fn breakpoint_menu(
        &mut self,
        editor: &Entity<Editor>,
        line: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buffer = editor.read(cx).buffer().clone();
        if buffer.read(cx).doc().path.is_none() {
            return self.show_message("Breakpoints need a saved file.".into(), cx);
        }
        let existing = buffer
            .read(cx)
            .breakpoints()
            .iter()
            .find(|b| b.line == line)
            .cloned();
        let mut entries: Vec<(&str, BreakpointAction)> = Vec::new();
        match &existing {
            Some(b) => {
                entries.push(("Remove Breakpoint", BreakpointAction::Toggle));
                entries.push(if b.enabled {
                    ("Disable Breakpoint", BreakpointAction::SetEnabled(false))
                } else {
                    ("Enable Breakpoint", BreakpointAction::SetEnabled(true))
                });
                entries.push((
                    "Edit Condition…",
                    BreakpointAction::Edit(BreakpointField::Condition),
                ));
                entries.push((
                    "Edit Hit Count…",
                    BreakpointAction::Edit(BreakpointField::HitCount),
                ));
                entries.push((
                    "Edit Log Message…",
                    BreakpointAction::Edit(BreakpointField::LogMessage),
                ));
            }
            None => {
                entries.push(("Add Breakpoint", BreakpointAction::Toggle));
                entries.push((
                    "Add Conditional Breakpoint…",
                    BreakpointAction::Edit(BreakpointField::Condition),
                ));
                entries.push((
                    "Add Hit Count Breakpoint…",
                    BreakpointAction::Edit(BreakpointField::HitCount),
                ));
                entries.push((
                    "Add Logpoint…",
                    BreakpointAction::Edit(BreakpointField::LogMessage),
                ));
            }
        }
        let items = entries
            .iter()
            .enumerate()
            .map(|(i, (label, _))| ListItem {
                label: (*label).into(),
                detail: format!("line {}", line + 1).into(),
                tag: None,
                pick: Pick::Item(i),
            })
            .collect();
        self.open_quick_list(
            items,
            format!("Breakpoint on line {}", line + 1),
            window,
            cx,
        );
        self.quick_purpose = Some(QuickPurpose::BreakpointMenu {
            buffer,
            line,
            actions: entries.into_iter().map(|(_, a)| a).collect(),
        });
    }

    pub(super) fn breakpoint_action(
        &mut self,
        buffer: Entity<Buffer>,
        line: usize,
        action: BreakpointAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            BreakpointAction::Toggle => {
                buffer.update(cx, |b, cx| b.toggle_breakpoints(&[line], cx))
            }
            BreakpointAction::SetEnabled(enabled) => {
                let existing = buffer
                    .read(cx)
                    .breakpoints()
                    .iter()
                    .find(|b| b.line == line)
                    .cloned();
                if let Some(mut b) = existing {
                    b.enabled = enabled;
                    buffer.update(cx, |buf, cx| buf.put_breakpoint(b, cx));
                }
            }
            BreakpointAction::Edit(field) => {
                self.prompt_breakpoint(buffer, line, field, window, cx)
            }
        }
    }

    fn prompt_breakpoint(
        &mut self,
        buffer: Entity<Buffer>,
        line: usize,
        field: BreakpointField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let initial = buffer
            .read(cx)
            .breakpoints()
            .iter()
            .find(|b| b.line == line)
            .and_then(|b| field.get(b).cloned());
        self.ask_text(
            Asking {
                prompt: Some(field.prompt().into()),
                initial,
                confirm: field.confirm(),
                confirm_empty: Some(field.confirm_empty()),
                ..Asking::default()
            },
            window,
            cx,
        );
        self.quick_purpose = Some(QuickPurpose::BreakpointText {
            buffer,
            line,
            field,
        });
    }

    pub(super) fn breakpoint_text(
        &mut self,
        buffer: Entity<Buffer>,
        line: usize,
        field: BreakpointField,
        text: String,
        cx: &mut Context<Self>,
    ) {
        let text = Some(text.trim().to_string()).filter(|t| !t.is_empty());
        let mut b = buffer
            .read(cx)
            .breakpoints()
            .iter()
            .find(|b| b.line == line)
            .cloned()
            .unwrap_or_else(|| Breakpoint::new(line));
        field.set(&mut b, text);
        b.enabled = true;
        buffer.update(cx, |buf, cx| buf.put_breakpoint(b, cx));
    }

    pub(super) fn add_breakpoint_with(
        &mut self,
        field: BreakpointField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some((buffer, line)) = self.breakpoint_target(cx) {
            self.prompt_breakpoint(buffer, line, field, window, cx);
        }
    }

    pub(super) fn edit_breakpoint(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let line = editor.read(cx).cursor_line();
        self.breakpoint_menu(&editor, line, window, cx);
    }

    pub(super) fn all_breakpoints(&mut self, change: AllBreakpoints, cx: &mut Context<Self>) {
        let Some(debugger) = Debugger::global(cx) else {
            return;
        };
        let folder = self.root(cx);
        let folder = folder.as_deref();
        debugger.update(cx, |d, cx| match change {
            AllBreakpoints::Remove => d.remove_all(folder, cx),
            AllBreakpoints::Enable => d.enable_all(folder, true, cx),
            AllBreakpoints::Disable => d.enable_all(folder, false, cx),
        });
    }

    // ---------------------------------------------------------------- watch

    pub(super) fn prompt_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ask_text(
            Asking {
                prompt: Some("Expression to watch, then Enter".into()),
                confirm: "Watch",
                ..Asking::default()
            },
            window,
            cx,
        );
        self.quick_purpose = Some(QuickPurpose::WatchExpression);
    }

    pub(super) fn add_watch(
        &mut self,
        expression: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(debugger) = Debugger::global(cx) {
            debugger.update(cx, |d, cx| d.add_watch(expression, cx));
        }
        self.show_debug(window, cx);
    }

    /// Add to Watch: the selection, or the word at the cursor.
    pub(super) fn add_selection_to_watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        let text = {
            let e = editor.read(cx);
            selected_text(e).or_else(|| word_at_cursor(e))
        };
        match text.filter(|t| !t.trim().is_empty()) {
            Some(text) => self.add_watch(text, window, cx),
            None => self.prompt_watch(window, cx),
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum AllBreakpoints {
    Remove,
    Enable,
    Disable,
}

/// The debug type an extension that runs here defines for `language` (as the editor names
/// languages), if any.
fn extension_debug_type(language: &str, cx: &App) -> Option<String> {
    let id = lsp::registry::language_id(language)?;
    let servers = LanguageServers::global(cx)?;
    let types = servers.read(cx).debug_types_for(id, cx);
    types.into_iter().next()
}

/// launch.json with `configurations`, as an extension's debugger offers them.
fn launch_text(configurations: &[serde_json::Value]) -> String {
    let file = serde_json::json!({ "version": "0.2.0", "configurations": configurations });
    let body = serde_json::to_string_pretty(&file).unwrap_or_default();
    format!(
        "// Debug configurations, in VS Code's format, as the extension's debugger offers \
         them. Start one with F5.\n{body}\n"
    )
}

/// Writes a new launch.json, never over one there is. Disk I/O.
fn write_new_launch(path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .and_then(|mut f| f.write_all(text.as_bytes()))
}

/// Longest selection used as ${selectedText} or a watch expression.
const MAX_SELECTION_CHARS: usize = 1000;

/// The primary selection's text, if it is on one line and not too long.
pub(super) fn selected_text(editor: &Editor) -> Option<String> {
    let range = editor.primary().range();
    if range.is_empty() || range.len() > MAX_SELECTION_CHARS {
        return None;
    }
    let text = editor.rope().slice(range).to_string();
    (!text.contains('\n')).then_some(text)
}

/// What can be started from launch.json: one configuration, or several together.
pub(super) enum Choice {
    One(LaunchConfig),
    All(Compound),
}

impl Choice {
    pub(super) fn name(&self) -> &str {
        match self {
            Choice::One(config) => &config.name,
            Choice::All(compound) => &compound.name,
        }
    }

    fn detail(&self) -> String {
        match self {
            Choice::One(config) => format!("{} · {}", config.kind, config.request),
            Choice::All(compound) => {
                let names: Vec<_> = (compound.configurations.iter())
                    .map(|c| c.name.as_str())
                    .collect();
                format!("starts {}", names.join(", "))
            }
        }
    }
}

pub(super) fn choices(file: dap::LaunchFile) -> (Vec<Choice>, Vec<Input>) {
    let one = file.configurations.into_iter().map(Choice::One);
    let all = file.compounds.into_iter().map(Choice::All);
    (one.chain(all).collect(), file.inputs)
}

/// Asks before something that already runs is started once more.
async fn start_again(
    this: &WeakEntity<Workspace>,
    debugger: &Entity<Debugger>,
    choice: &Choice,
    cx: &mut AsyncWindowContext,
) -> bool {
    let configs = match choice {
        Choice::One(config) => std::slice::from_ref(config),
        Choice::All(compound) => &compound.configurations,
    };
    let running = debugger.read_with(cx, |d, _| {
        let running = configs.iter().find(|c| d.is_running(&c.name));
        running.map(|c| c.name.clone())
    });
    let Some(name) = running else {
        return true;
    };
    let answer = this.update_in(cx, |_, window, cx| {
        crate::questions::ask(
            PromptLevel::Info,
            &format!("“{name}” is already running. Start another one?"),
            None,
            &["Start Another", "Cancel"],
            window,
            cx,
        )
    });
    match answer {
        Ok(answer) => answer.await == Ok(0),
        Err(_) => false,
    }
}

/// Starts debug sessions one after another: the task `before` them all, then for each
/// its questions, its `preLaunchTask` and the debugger. The first that does not start
/// ends it. Only one launch is under way at a time in a window; others wait. Whether all
/// started.
pub(super) async fn launch(
    this: &WeakEntity<Workspace>,
    before: Option<&str>,
    requests: Vec<StartRequest>,
    inputs: &[Input],
    cx: &mut AsyncWindowContext,
) -> bool {
    let Ok(queue) = this.update(cx, |this, _| this.launch_queue.clone()) else {
        return false;
    };
    let _turn = queue.lock().await;
    if let (Some(task), Some(first)) = (before, requests.first())
        && !run_before(this, task, first.vars.clone(), cx).await
    {
        return false;
    }
    // A question several of them ask is asked once.
    let mut answers = std::collections::BTreeMap::new();
    for mut request in requests {
        request.vars.inputs.append(&mut answers);
        let ready = prepare(this, &mut request, inputs, cx).await;
        answers = request.vars.inputs.clone();
        let group = request.group;
        let started = this.update(cx, |this, cx| {
            match ready {
                Ok(true) => {
                    let debugger = Debugger::global(cx)?;
                    let id = debugger.update(cx, |d, cx| d.start(request.clone(), cx))?;
                    this.debugging.insert(id, request);
                    return Some(());
                }
                Ok(false) => {}
                Err(problem) => {
                    this.show_message(format!("{}: {problem}", request.config.name), cx)
                }
            }
            None
        });
        if !matches!(started, Ok(Some(()))) {
            if let Some(group) = group {
                this.update(cx, |_, cx| {
                    if let Some(debugger) = Debugger::global(cx) {
                        debugger.update(cx, |d, cx| d.stop_group(group, cx));
                    }
                })
                .ok();
            }
            return false;
        }
    }
    true
}

/// Everything before the debugger starts: extensions complete the configuration, its
/// questions are asked and its variables substituted, then its `preLaunchTask` runs.
/// `Ok(false)` if the user (or an extension) called it off.
async fn prepare(
    this: &WeakEntity<Workspace>,
    request: &mut StartRequest,
    inputs: &[Input],
    cx: &mut AsyncWindowContext,
) -> Result<bool, String> {
    let mut by_limited = false;
    if let Next::Stop = extension_debug::complete_before(this, request, &mut by_limited, cx).await?
    {
        return Ok(false);
    }
    let needed = request.config.needed_inputs();
    if tasks::answer_questions(this, inputs, &needed, &mut request.vars, cx)
        .await?
        .is_none()
    {
        return Ok(false);
    }
    if request.config.needs_process() && request.vars.process.is_none() {
        request.vars.process = pick_process(this, &request.config.name, cx).await;
        if request.vars.process.is_none() {
            return Ok(false);
        }
    }
    if let Next::Stop = extension_debug::substitute(this, request, by_limited, cx).await? {
        return Ok(false);
    }
    Ok(match request.config.pre_launch_task() {
        Some(task) => run_before(this, task, request.vars.clone(), cx).await,
        None => true,
    })
}

/// Arguments with each path as its last part, so the script a program runs is seen
/// (and found) at a glance.
fn without_folders(arguments: &str) -> String {
    let words = arguments.split_whitespace().map(|word| {
        let word = word.trim_matches('"');
        let last = word
            .trim_end_matches(['/', '\\'])
            .rsplit(['/', '\\'])
            .next();
        last.filter(|l| !l.is_empty()).unwrap_or(word)
    });
    words.collect::<Vec<_>>().join(" ")
}

/// Asks which running program to attach to.
async fn pick_process(
    this: &WeakEntity<Workspace>,
    config: &str,
    cx: &mut AsyncWindowContext,
) -> Option<u32> {
    let found = cx.background_spawn(async { procs::list() }).await;
    let items = (found.iter())
        .map(|p| {
            let one_line =
                |text: &str| crate::untrusted_text::clean(text).replace(['\n', '\t'], " ");
            let label = format!("{} · {} {}", p.name, p.pid, without_folders(&p.arguments));
            (one_line(label.trim_end()), one_line(&p.arguments))
        })
        .collect();
    let picked = this
        .update_in(cx, |this, window, cx| {
            let prompt = format!("{config}: choose the program to attach to");
            this.choose(items, prompt, window, cx)
        })
        .ok()?;
    Some(found.get(picked.await.ok()?)?.pid)
}

/// Runs a `preLaunchTask`. Whether to go on: it worked, or the user says so anyway.
async fn run_before(
    this: &WeakEntity<Workspace>,
    task: &str,
    vars: ::tasks::Variables,
    cx: &mut AsyncWindowContext,
) -> bool {
    let problem = match tasks::run_named(this, task, vars, cx).await {
        Outcome::Succeeded => return true,
        Outcome::Cancelled => return false,
        Outcome::Failed(problem) => problem,
    };
    let answer = this.update_in(cx, |_, window, cx| {
        crate::questions::ask(
            PromptLevel::Warning,
            "The task to run before debugging failed.",
            Some(&problem),
            &["Debug Anyway", "Cancel"],
            window,
            cx,
        )
    });
    match answer {
        Ok(answer) => answer.await == Ok(0),
        Err(_) => false,
    }
}

/// The identifier at the cursor, if the cursor is on one.
fn word_at_cursor(editor: &Editor) -> Option<String> {
    let rope = editor.rope();
    let range = text::word_range(rope, editor.primary().head);
    if range.is_empty() || range.len() > MAX_SELECTION_CHARS {
        return None;
    }
    let word = rope.slice(range).to_string();
    word.chars()
        .all(|c| c.is_alphanumeric() || c == '_')
        .then_some(word)
}

#[cfg(test)]
mod tests {
    use super::without_folders;

    #[test]
    fn arguments_show_what_runs() {
        let shown = without_folders(r#""C:\a b\app.py" --port 80 /srv/www/ -"#);
        assert_eq!(shown, "a app.py --port 80 www -");
        assert_eq!(without_folders("/ x"), "/ x");
        assert_eq!(without_folders(""), "");
    }
}
