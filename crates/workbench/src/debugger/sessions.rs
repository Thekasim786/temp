//! Debug sessions: starting them, what their adapters say, and ending them.
//!
//! Several run at once: a compound starts a few, and an adapter may ask for more of
//! its own (a worker, a browser tab, a Python subprocess). A session with those it
//! asked for is a *family*, known by its first session's id: it is what the window
//! started, and it is stopped and restarted as one.
//!
//! One session has the focus. The views show it and the commands go to it. Another
//! takes the focus when it stops while the focused one is not paused, or when the user
//! picks it.

use super::*;
use crate::language_servers::AdapterAsk;

/// Sessions at once, those still connecting included.
const MAX_SESSIONS: usize = 32;

pub struct Session {
    pub id: u64,
    /// The first session of its family (itself, unless an adapter asked for it).
    pub family: u64,
    pub parent: Option<u64>,
    pub name: SharedString,
    pub state: SessionState,
    pub no_debug: bool,
    pub(super) attach: bool,
    pub(super) request: StartRequest,
    pub(super) client: Client,
    pub(super) process: Option<jsonrpc::process::ServerProcess>,
    /// Where its adapter listens, for the sessions it asks for.
    pub(super) port: Option<u16>,
    pub capabilities: Capabilities,
    /// Exception filters the adapter offers, with whether each is on.
    pub exception_filters: Vec<(ExceptionBreakpointsFilter, bool)>,
    pub threads: Vec<Thread>,
    pub stopped_thread: Option<i64>,
    pub stop_reason: Option<SharedString>,
    pub frames: Vec<StackFrame>,
    pub selected_frame: usize,
    pub scopes: Vec<Scope>,
    /// Children by variables reference, for this stop.
    pub children: HashMap<i64, Children>,
    pub watch_values: Vec<WatchValue>,
    /// What it was told of each file's breakpoints, and what it said.
    pub(super) placed: HashMap<PathBuf, Placed>,
    /// It takes breakpoints (it said "initialized", or never will).
    pub(super) takes_breakpoints: bool,
    pub(super) initialized: Option<oneshot::Sender<()>>,
    pub(super) stopping: bool,
    /// Its program ended while sessions it asked for go on: it ends after them.
    pub(super) over: bool,
    pub(super) _io: Task<()>,
    pub(super) _start: Option<Task<()>>,
    pub(super) stack_task: Option<Task<()>>,
    /// Code without a file that is open, by the adapter's reference.
    pub(super) sources: HashMap<i64, WeakEntity<Buffer>>,
    pub(super) source_task: Option<Task<()>>,
    pub(super) stop_task: Option<Task<()>>,
    /// What extensions were told of it when it started.
    pub(super) told: Value,
}

/// A session whose adapter is not connected yet; dropping it calls it off.
pub(super) struct Connecting {
    pub(super) id: u64,
    pub(super) family: u64,
    parent: Option<u64>,
    group: Option<u64>,
    name: String,
    _task: Task<()>,
}

/// Where a session's adapter comes from.
enum Adapter {
    New,
    /// The one of the session that asked for this one: its type and port.
    Of(String, Option<u16>),
}

impl Debugger {
    /// The session with the focus.
    pub fn session(&self) -> Option<&Session> {
        self.by_id(self.focus?)
    }

    /// The sessions to choose between, family by family in the order they started. One
    /// that only looks after those it asked for (js-debug's first) is left out.
    pub fn shown_sessions(&self) -> impl Iterator<Item = &Session> {
        let mut shown: Vec<&Session> = (self.sessions.iter())
            .filter(|s| !s.threads.is_empty() || !self.has_children(s.id))
            .collect();
        shown.sort_by_key(|s| (s.family, s.id));
        shown.into_iter()
    }

    pub fn is_debugging(&self) -> bool {
        !self.sessions.is_empty() || !self.connecting.is_empty()
    }

    /// What the focused session does; one that still connects is starting.
    pub fn state(&self) -> Option<SessionState> {
        let connecting = (!self.connecting.is_empty()).then_some(SessionState::Starting);
        self.session().map(|s| s.state).or(connecting)
    }

    /// Whether a session of the configuration `name` runs or is starting.
    pub fn is_running(&self, name: &str) -> bool {
        (self.sessions.iter()).any(|s| s.parent.is_none() && s.name == name)
            || (self.connecting.iter()).any(|c| c.parent.is_none() && c.name == name)
    }

    pub(super) fn by_id(&self, id: u64) -> Option<&Session> {
        self.sessions.iter().find(|s| s.id == id)
    }

    pub(super) fn by_id_mut(&mut self, id: u64) -> Option<&mut Session> {
        self.sessions.iter_mut().find(|s| s.id == id)
    }

    /// A new number for sessions that stop together ([`StartRequest::group`]).
    pub fn new_group(&mut self) -> u64 {
        self.new_id()
    }

    fn new_id(&mut self) -> u64 {
        self.last_id += 1;
        self.last_id
    }

    /// Starts a session. Returns its id if it is starting; `SessionEnded` with that id
    /// then follows, however it goes.
    pub fn start(&mut self, request: StartRequest, cx: &mut Context<Self>) -> Option<u64> {
        let config = &request.config;
        let body = if !self.has_room() {
            Err("Too many debug sessions are running.".into())
        } else if let Some(resolved) = &request.resolved {
            Ok(resolved.clone())
        } else {
            dap::launch::resolve(config, &request.vars)
        };
        let mut body = match body {
            Ok(body) => body,
            Err(err) => {
                cx.emit(DebuggerEvent::Message(format!("{}: {err}", config.name)));
                return None;
            }
        };
        let own = request.extension.is_none();
        if own && dap::misses_js_debug(&config.kind, &body, &adapter_places(&request.vars.settings))
        {
            cx.emit(DebuggerEvent::NeedsJsDebug);
            return None;
        }
        // An extension's adapter gets the configuration as its extension made it.
        if own && !body.contains_key("cwd") && !config.is_attach() {
            let folder = request.vars.workspace_folder.to_string_lossy();
            body.insert("cwd".into(), json!(folder));
        }
        if request.no_debug {
            body.insert("noDebug".into(), json!(true));
        }
        if !self.is_debugging() {
            self.console.clear();
        }
        self.console
            .push_line(&format!("Starting {}…", config.name), ConsoleKind::Info);
        let id = self.connect(request, body, Adapter::New, None, cx);
        cx.emit(DebuggerEvent::SessionStarted);
        self.changed(cx);
        Some(id)
    }

    fn has_room(&self) -> bool {
        self.sessions.len() + self.connecting.len() < MAX_SESSIONS
    }

    /// Connects to an adapter off the UI thread, then begins the session.
    fn connect(
        &mut self,
        request: StartRequest,
        mut body: Map<String, Value>,
        adapter: Adapter,
        parent: Option<(/* id */ u64, /* family */ u64)>,
        cx: &mut Context<Self>,
    ) -> u64 {
        let id = self.new_id();
        let kind = request.config.kind.clone();
        let cwd = request.vars.workspace_folder.clone();
        let places = adapter_places(&request.vars.settings);
        let extension = match adapter {
            Adapter::New => request.extension.as_ref().map(|e| e.extension.clone()),
            Adapter::Of(..) => None,
        };
        let connecting = Connecting {
            id,
            family: parent.map_or(id, |(_, family)| family),
            parent: parent.map(|(id, _)| id),
            group: request.group,
            name: request.config.name.clone(),
            _task: cx.spawn(async move |this, cx| {
                let connected = match extension {
                    Some(extension) => {
                        let ask = AdapterAsk {
                            session: id,
                            kind,
                            extension,
                            configuration: body.clone(),
                            folder: cwd,
                        };
                        let connection = Self::extension_adapter(&this, ask, cx).await;
                        connection.map(|c| (c, body))
                    }
                    None => {
                        cx.background_spawn(async move {
                            let connection = match adapter {
                                Adapter::New => dap::connect(&kind, &mut body, &cwd, &places),
                                Adapter::Of(kind, port) => {
                                    dap::connect_child(&kind, port, &mut body, &cwd, &places)
                                }
                            };
                            connection.map(|c| (c, body))
                        })
                        .await
                    }
                };
                this.update(cx, |this, cx| this.connected(id, request, connected, cx))
                    .ok();
            }),
        };
        self.connecting.push(connecting);
        id
    }

    fn connected(
        &mut self,
        id: u64,
        request: StartRequest,
        connected: Result<(dap::Connection, Map<String, Value>), String>,
        cx: &mut Context<Self>,
    ) {
        let Some(at) = self.connecting.iter().position(|c| c.id == id) else {
            // Called off meanwhile; the connection goes with its adapter.
            return;
        };
        let connecting = self.connecting.remove(at);
        match connected {
            Ok((connection, body)) => self.begin(connecting, request, body, connection, cx),
            Err(err) => {
                self.console.push_line(&err, ConsoleKind::Error);
                cx.emit(DebuggerEvent::Message(err));
                self.ended(id, connecting.parent, cx);
                self.changed(cx);
            }
        }
    }

    /// The adapter is connected: listen to it and run the start-up exchange.
    fn begin(
        &mut self,
        connecting: Connecting,
        request: StartRequest,
        body: Map<String, Value>,
        connection: dap::Connection,
        cx: &mut Context<Self>,
    ) {
        let dap::Connection {
            client,
            mut incoming,
            process,
            adapter_id,
            name,
            port,
        } = connection;
        let id = connecting.id;
        let told = json!({
            "id": id.to_string(),
            "type": request.config.kind,
            "name": request.config.name,
            "configuration": body,
            "parent": connecting.parent.map(|p| p.to_string()),
        });
        let tell = told.clone();
        extension::tell_hosts(cx, move |_, servers| servers.tell_debug_started(&tell));
        let io = cx.spawn(async move |this, cx| {
            while let Some(message) = incoming.next().await {
                let closed = matches!(message, Incoming::Closed { .. });
                if this
                    .update(cx, |this, cx| this.incoming(id, message, cx))
                    .is_err()
                    || closed
                {
                    break;
                }
            }
        });
        let (initialized_tx, initialized_rx) = oneshot::channel();
        let attach = request.config.is_attach();
        let start = {
            let client = client.clone();
            let command = if attach { "attach" } else { "launch" };
            cx.spawn(async move |this, cx| {
                let result = Self::handshake(
                    &this,
                    cx,
                    id,
                    &client,
                    &adapter_id,
                    command,
                    body,
                    initialized_rx,
                )
                .await;
                this.update(cx, |this, cx| {
                    let Some(s) = this.by_id_mut(id) else {
                        return;
                    };
                    match result {
                        Ok(()) => {
                            if s.state == SessionState::Starting {
                                s.state = SessionState::Running;
                            }
                            this.changed(cx);
                        }
                        // It was asked to stop; that is not a failure to start.
                        Err(_) if s.stopping => {}
                        Err(err) => {
                            let err = format!("Could not start the session ({name}): {err}");
                            this.console.push_line(&err, ConsoleKind::Error);
                            cx.emit(DebuggerEvent::Message(err));
                            this.end_session(id, cx);
                        }
                    }
                })
                .ok();
            })
        };
        self.sessions.push(Session {
            id,
            family: connecting.family,
            parent: connecting.parent,
            name: request.config.name.clone().into(),
            state: SessionState::Starting,
            no_debug: request.no_debug,
            attach,
            request,
            client,
            process,
            port,
            capabilities: Capabilities::default(),
            exception_filters: Vec::new(),
            threads: Vec::new(),
            stopped_thread: None,
            stop_reason: None,
            frames: Vec::new(),
            selected_frame: 0,
            scopes: Vec::new(),
            children: HashMap::new(),
            watch_values: Vec::new(),
            placed: HashMap::new(),
            takes_breakpoints: false,
            initialized: Some(initialized_tx),
            stopping: false,
            over: false,
            _io: io,
            _start: Some(start),
            stack_task: None,
            sources: HashMap::new(),
            source_task: None,
            stop_task: None,
            told,
        });
        // What js-debug runs is in the session it asked for, not in its first.
        let behind_parent = self
            .session()
            .is_none_or(|s| connecting.parent == Some(s.id) && s.threads.is_empty());
        if behind_parent {
            self.focus = Some(id);
        }
        self.changed(cx);
    }

    #[allow(clippy::too_many_arguments)]
    async fn handshake(
        this: &WeakEntity<Self>,
        cx: &mut AsyncApp,
        id: u64,
        client: &Client,
        adapter_id: &str,
        command: &str,
        body: Map<String, Value>,
        initialized: oneshot::Receiver<()>,
    ) -> Result<(), String> {
        let init = client.request::<Initialize>(&InitializeArguments::new(adapter_id));
        let timer = cx.background_executor().timer(INITIALIZE_TIMEOUT);
        let caps = match futures::future::select(cx.background_spawn(init), timer).await {
            futures::future::Either::Left((result, _)) => result.map_err(|e| e.to_string())?,
            futures::future::Either::Right(_) => {
                return Err("the debug adapter did not answer".into());
            }
        };
        this.update(cx, |this, cx| {
            // A session another asked for stops on the same exceptions as that one.
            let parent = this.by_id(id).and_then(|s| this.by_id(s.parent?));
            let filters = (caps.exception_breakpoint_filters.iter())
                .map(|f| {
                    let chosen = parent.and_then(|p| {
                        let same = p
                            .exception_filters
                            .iter()
                            .find(|(g, _)| g.filter == f.filter);
                        same.map(|(_, on)| *on)
                    });
                    (f.clone(), chosen.unwrap_or(f.default))
                })
                .collect();
            if let Some(s) = this.by_id_mut(id) {
                s.exception_filters = filters;
                s.capabilities = caps;
            }
            this.changed(cx);
        })
        .map_err(|_| "closed".to_string())?;

        // Some adapters answer `launch` only after `configurationDone`, which needs
        // `initialized` first; others the other way round. Wait for whichever comes.
        let mut launch =
            cx.background_spawn(client.request_raw::<Value>(command, Value::Object(body)));
        let ready = futures::future::select(initialized, &mut launch).await;
        let mut launched = None;
        match ready {
            futures::future::Either::Left(_) => {}
            futures::future::Either::Right((result, initialized)) => {
                result.map_err(|e| e.to_string())?;
                launched = Some(());
                let timer = cx.background_executor().timer(INITIALIZED_TIMEOUT);
                // Started: breakpoints go in once it says it is ready, or after a while
                // for adapters that never say so.
                let _ = futures::future::select(initialized, timer).await;
            }
        }
        // Breakpoints, exception filters, then the go-ahead.
        let (sends, filters, done) = this
            .update(cx, |this, cx| {
                let sends = this.send_all_breakpoints(id, cx);
                let session = this.by_id(id);
                let filters = session.map(Session::exceptions_on);
                let done =
                    session.is_some_and(|s| s.capabilities.supports_configuration_done_request);
                (sends, filters, done)
            })
            .map_err(|_| "closed".to_string())?;
        for send in sends {
            send.await;
        }
        if let Some(filters) = filters {
            let _ = cx
                .background_spawn(client.request::<SetExceptionBreakpoints>(
                    &SetExceptionBreakpointsArguments { filters },
                ))
                .await;
        }
        if done {
            cx.background_spawn(client.request::<ConfigurationDone>(&Empty {}))
                .await
                .map_err(|e| e.to_string())?;
        }
        if launched.is_none() {
            launch.await.map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// A message from session `id`'s adapter.
    fn incoming(&mut self, id: u64, message: Incoming, cx: &mut Context<Self>) {
        if self.by_id(id).is_none() {
            return;
        }
        match message {
            Incoming::Event { event, body } => self.event(id, &event, body, cx),
            Incoming::Request {
                seq,
                command,
                arguments,
            } => {
                let refused = match command.as_str() {
                    "runInTerminal" => {
                        match serde_json::from_value::<RunInTerminalArguments>(arguments) {
                            Ok(args) if !args.args.is_empty() => {
                                return cx.emit(DebuggerEvent::RunInTerminal {
                                    session: id,
                                    seq,
                                    args,
                                });
                            }
                            _ => "bad runInTerminal request".into(),
                        }
                    }
                    "startDebugging" => {
                        let started = serde_json::from_value(arguments)
                            .map_err(|e| format!("bad startDebugging request: {e}"))
                            .and_then(|args| self.start_child(id, args, cx));
                        match started {
                            Ok(()) => return self.respond(id, seq, &command, Ok(json!({}))),
                            Err(err) => err,
                        }
                    }
                    _ => format!("\"{command}\" is not supported by Knurl yet"),
                };
                self.respond(id, seq, &command, Err(refused));
            }
            Incoming::Closed { error } => {
                let Some(s) = self.by_id(id) else {
                    return;
                };
                // One of several sessions of an adapter may just close.
                if !s.stopping && (s.parent.is_none() || error.is_some()) {
                    let log = s.process.as_ref().map(|p| p.stderr.lines());
                    self.adapter_stopped(error, log.unwrap_or_default());
                }
                self.end_session(id, cx);
            }
        }
    }

    /// Says that an adapter stopped by itself, with the end of what it wrote.
    fn adapter_stopped(&mut self, error: Option<String>, log: Vec<String>) {
        let mut text = "The debug adapter stopped".to_string();
        if let Some(error) = error {
            text.push_str(&format!(": {error}"));
        }
        self.console.push_line(&text, ConsoleKind::Error);
        let last = &log[log.len().saturating_sub(10)..];
        for line in last {
            self.console.push_line(line, ConsoleKind::Error);
        }
        if last.iter().any(|l| missing_debugpy(l)) {
            self.console.push_line(
                "debugpy is not installed for this Python. Install it with \
                 `python -m pip install debugpy`, or set \"python\" in \
                 launch.json to an interpreter that has it.",
                ConsoleKind::Info,
            );
        }
    }

    /// Session `id`'s adapter asks for another session, for something the program
    /// started.
    fn start_child(
        &mut self,
        id: u64,
        args: StartDebuggingArguments,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.has_room() {
            return Err("too many debug sessions are running".into());
        }
        let parent = self.by_id(id).ok_or("the session ended")?;
        if parent.stopping {
            return Err("the session is stopping".into());
        }
        if args.request != "launch" && args.request != "attach" {
            return Err(format!("\"{}\" is not a way to start", args.request));
        }
        let mut body = args.configuration;
        // It starts within the adapter, whatever its configuration says.
        let kind = parent.request.config.kind.clone();
        if parent.no_debug {
            body.insert("noDebug".into(), json!(true));
        }
        let name = body.get("name").and_then(Value::as_str).map(cut);
        let extension = parent.request.extension.clone();
        let request = StartRequest {
            config: LaunchConfig {
                name: name.unwrap_or_else(|| parent.name.to_string()),
                kind: kind.clone(),
                request: args.request,
                body: Map::new(),
            },
            vars: parent.request.vars.clone(),
            no_debug: parent.no_debug,
            group: None,
            resolved: None,
            extension,
        };
        let of = Some((id, parent.family));
        // An extension's factory gives the adapter of each of its sessions.
        let adapter = match request.extension {
            Some(_) => Adapter::New,
            None => Adapter::Of(kind, parent.port),
        };
        self.connect(request, body, adapter, of, cx);
        Ok(())
    }

    fn respond(&self, id: u64, seq: i64, command: &str, reply: Result<Value, String>) {
        if let Some(s) = self.by_id(id) {
            let _ = s.client.respond(seq, command, reply);
        }
    }

    /// The workspace started (or failed to start) the program the adapter asked for.
    pub fn answer_run_in_terminal(
        &mut self,
        session: u64,
        seq: i64,
        pid: Result<Option<u32>, String>,
    ) {
        let reply = pid.map(|pid| match pid {
            Some(pid) => json!({ "processId": pid }),
            None => json!({}),
        });
        self.respond(session, seq, "runInTerminal", reply);
    }

    fn event(&mut self, id: u64, event: &str, body: Value, cx: &mut Context<Self>) {
        match event {
            "initialized" => {
                if let Some(tx) = self.by_id_mut(id).and_then(|s| s.initialized.take()) {
                    let _ = tx.send(());
                }
            }
            "stopped" => {
                let stopped: StoppedEvent = serde_json::from_value(body).unwrap_or_default();
                self.stopped(id, stopped, cx);
            }
            "continued" => {
                let continued: ContinuedEvent = serde_json::from_value(body).unwrap_or_default();
                let all = continued.all_threads_continued.unwrap_or(true);
                let ours = self.by_id(id).and_then(|s| s.stopped_thread);
                if all || continued.thread_id == ours {
                    self.running(id, cx);
                }
            }
            "output" => {
                let output: OutputEvent = serde_json::from_value(body).unwrap_or_default();
                let kind = match output.category.as_deref() {
                    Some("stderr") => ConsoleKind::Error,
                    Some("important") => ConsoleKind::Warning,
                    Some("console") => ConsoleKind::Info,
                    Some("telemetry") => return,
                    _ => ConsoleKind::Output,
                };
                self.console.push(&output.output, kind);
                self.changed(cx);
            }
            "exited" => {
                let exited: ExitedEvent = serde_json::from_value(body).unwrap_or_default();
                let which = match self.by_id(id) {
                    Some(s) if self.sessions.len() > 1 => format!("“{}”", s.name),
                    _ => "The program".into(),
                };
                self.console.push_line(
                    &format!("{which} exited with code {}.", exited.exit_code),
                    ConsoleKind::Info,
                );
                self.changed(cx);
            }
            "terminated" => self.terminated(id, cx),
            "thread" => {
                let thread: ThreadEvent = serde_json::from_value(body).unwrap_or_default();
                if let Some(s) = self.by_id_mut(id) {
                    if thread.reason == "exited" {
                        s.threads.retain(|t| t.id != thread.thread_id);
                    } else if thread.reason == "started"
                        && s.threads.len() < MAX_THREADS
                        && !s.threads.iter().any(|t| t.id == thread.thread_id)
                    {
                        s.threads.push(Thread {
                            id: thread.thread_id,
                            name: format!("Thread {}", thread.thread_id),
                        });
                    }
                }
                self.changed(cx);
            }
            "breakpoint" => {
                let changed: BreakpointEvent = serde_json::from_value(body).unwrap_or_default();
                if let Some(bp_id) = changed.breakpoint.id
                    && changed.reason == "changed"
                {
                    self.mark_verified(id, bp_id, changed.breakpoint.verified, cx);
                }
            }
            "capabilities" => {
                if let Some(caps) = body.get("capabilities")
                    && let Ok(caps) = serde_json::from_value::<Capabilities>(caps.clone())
                    && let Some(s) = self.by_id_mut(id)
                {
                    s.capabilities.supports_terminate_request |= caps.supports_terminate_request;
                    s.capabilities.supports_configuration_done_request |=
                        caps.supports_configuration_done_request;
                }
            }
            event if extension::is_custom(event) => {
                let event = event.to_owned();
                extension::tell_hosts(cx, move |_, servers| {
                    servers.tell_debug_event(id, &event, &body)
                });
            }
            _ => {}
        }
    }

    // ---------------------------------------------------------------- focus

    /// Shows session `id`, and sends it the commands from now on.
    pub fn focus_session(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(s) = self.by_id(id) else {
            return;
        };
        let frame =
            (s.state == SessionState::Stopped && !s.frames.is_empty()).then_some(s.selected_frame);
        self.focus = Some(id);
        match frame {
            Some(frame) => self.select_frame(id, frame, cx),
            None => {
                self.set_execution(None, cx);
                self.changed(cx);
            }
        }
    }

    /// Gives the focus to another session: a paused one if there is any, or else the
    /// last that runs something.
    fn focus_another(&mut self, cx: &mut Context<Self>) {
        let paused = (self.sessions.iter()).find(|s| s.state == SessionState::Stopped);
        let next = paused.or_else(|| self.shown_sessions().last());
        match next.map(|s| s.id) {
            Some(id) => self.focus_session(id, cx),
            None => {
                self.focus = None;
                self.set_execution(None, cx);
            }
        }
    }

    // ---------------------------------------------------------------- commands

    /// Continue, Step Over, Step Into, Step Out or Pause on the focused session's
    /// stopped (or first) thread.
    pub fn command(&mut self, command: StepCommand, cx: &mut Context<Self>) {
        let Some(s) = self.session() else {
            return;
        };
        let wanted_state = match command {
            StepCommand::Pause => SessionState::Running,
            _ => SessionState::Stopped,
        };
        if s.state != wanted_state {
            return;
        }
        let id = s.id;
        let client = s.client.clone();
        let Some(thread) = s.stopped_thread.or_else(|| s.threads.first().map(|t| t.id)) else {
            if command == StepCommand::Pause {
                // No thread known yet: ask for the list, then pause the first.
                cx.spawn(async move |_, cx| {
                    if let Ok(t) = cx
                        .background_spawn(client.request::<Threads>(&Empty {}))
                        .await
                        && let Some(first) = t.threads.first()
                    {
                        let _ = cx
                            .background_spawn(client.request::<Pause>(&ThreadArguments {
                                thread_id: first.id,
                            }))
                            .await;
                    }
                })
                .detach();
            }
            return;
        };
        let args = ThreadArguments { thread_id: thread };
        let request = match command {
            StepCommand::Continue => client.request::<Continue>(&args),
            StepCommand::StepOver => client.request::<Next>(&args),
            StepCommand::StepInto => client.request::<StepIn>(&args),
            StepCommand::StepOut => client.request::<StepOut>(&args),
            StepCommand::Pause => client.request::<Pause>(&args),
        };
        if command != StepCommand::Pause {
            // Adapters need not say "continued" after a step: the program runs now.
            self.running(id, cx);
        }
        // A step comes back here; after Continue, another paused one is next.
        if command == StepCommand::Continue
            && (self.sessions.iter()).any(|s| s.state == SessionState::Stopped)
        {
            self.focus_another(cx);
        }
        cx.spawn(async move |this, cx| {
            if let Err(err) = cx.background_spawn(request).await {
                this.update(cx, |this, cx| {
                    this.console.push_line(&err.to_string(), ConsoleKind::Error);
                    this.changed(cx);
                })
                .ok();
            }
        })
        .detach();
    }

    /// The family commands act on: the focused session's, or the last to connect.
    fn focused_family(&self) -> Option<u64> {
        (self.session().map(|s| s.family)).or_else(|| self.connecting.last().map(|c| c.family))
    }

    /// Stops the focused session with its family, and those of its group: asks the
    /// programs to end, then (after a grace period, or on a second Stop) kills the
    /// adapters.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        let Some(family) = self.focused_family() else {
            return;
        };
        let group = (self.by_id(family).map(|s| s.request.group))
            .or_else(|| {
                let waiting = self.connecting.iter().find(|c| c.id == family);
                waiting.map(|c| c.group)
            })
            .flatten();
        match group {
            Some(group) => self.stop_group(group, cx),
            None => self.stop_family(family, cx),
        }
    }

    /// Stops the sessions started with [`StartRequest::group`] `group`.
    pub fn stop_group(&mut self, group: u64, cx: &mut Context<Self>) {
        let started = (self.sessions.iter())
            .filter(|s| s.request.group == Some(group))
            .map(|s| s.id);
        let connecting = (self.connecting.iter())
            .filter(|c| c.group == Some(group))
            .map(|c| c.id);
        let families: Vec<u64> = started.chain(connecting).collect();
        for family in families {
            self.stop_family(family, cx);
        }
    }

    pub(super) fn stop_family(&mut self, family: u64, cx: &mut Context<Self>) {
        // Those not connected yet are called off.
        let mut first = None;
        let mut called_off = Vec::new();
        self.connecting.retain(|c| {
            if c.id == family {
                first = Some(c.parent);
            } else if c.family == family {
                called_off.push(c.id);
            }
            c.family != family
        });
        for gone in called_off {
            extension::tell_ended(cx, gone);
        }
        if let Some(parent) = first {
            self.ended(family, parent, cx);
            return self.changed(cx);
        }
        let Some(s) = self.by_id(family) else {
            return;
        };
        if s.stopping {
            self.console
                .push_line("The debug adapter was stopped.", ConsoleKind::Info);
            return self.end_session(family, cx);
        }
        // What the program started ends with it, unless it only was attached to.
        let kill = !s.attach;
        for child in (self.sessions.iter_mut()).filter(|s| s.family == family && s.id != family) {
            if child.stopping {
                continue;
            }
            child.stopping = true;
            let ask = (child.client).request::<Disconnect>(&DisconnectArguments {
                restart: false,
                terminate_debuggee: kill,
            });
            cx.background_spawn(async move { drop(ask.await) }).detach();
        }
        let Some(s) = self.by_id_mut(family) else {
            return;
        };
        s.stopping = true;
        let client = s.client.clone();
        let terminate =
            s.capabilities.supports_terminate_request && kill && s.state != SessionState::Starting;
        s.stop_task = Some(cx.spawn(async move |this, cx| {
            let ended = if terminate {
                cx.background_spawn(
                    client.request::<Terminate>(&TerminateArguments { restart: false }),
                )
                .await
            } else {
                cx.background_spawn(client.request::<Disconnect>(&DisconnectArguments {
                    restart: false,
                    terminate_debuggee: kill,
                }))
                .await
            };
            if ended.is_ok() {
                cx.background_executor().timer(STOP_GRACE).await;
            }
            // Otherwise the adapter is gone or refused: nothing to wait for.
            this.update(cx, |this, cx| this.end_session(family, cx))
                .ok();
        }));
        self.changed(cx);
    }

    /// Stops the focused session's family; the window that started it then starts it
    /// again, tasks included.
    pub fn restart(&mut self, cx: &mut Context<Self>) {
        if let Some(family) = self.focused_family() {
            self.restart.insert(family);
            self.stop_family(family, cx);
        }
    }

    /// The adapter says the session is over: disconnect, then end.
    fn terminated(&mut self, id: u64, cx: &mut Context<Self>) {
        let has_children = self.has_children(id);
        let Some(s) = self.by_id_mut(id) else {
            return;
        };
        if has_children && !s.stopping {
            // Ending its adapter now would end what still runs in it.
            s.over = true;
            s.threads.clear();
            return self.running(id, cx);
        }
        s.stopping = true;
        let client = s.client.clone();
        let attach = s.attach;
        s.stop_task = Some(cx.spawn(async move |this, cx| {
            let disconnect =
                cx.background_spawn(client.request::<Disconnect>(&DisconnectArguments {
                    restart: false,
                    terminate_debuggee: !attach,
                }));
            let timer = cx.background_executor().timer(Duration::from_secs(1));
            let _ = futures::future::select(disconnect, timer).await;
            this.update(cx, |this, cx| this.end_session(id, cx)).ok();
        }));
    }

    /// Ends session `id`, and those it asked for: they live in its adapter.
    pub(super) fn end_session(&mut self, id: u64, cx: &mut Context<Self>) {
        let called_off: Vec<u64> = (self.connecting.iter())
            .filter(|c| c.parent == Some(id))
            .map(|c| c.id)
            .collect();
        self.connecting.retain(|c| c.parent != Some(id));
        for gone in called_off {
            extension::tell_ended(cx, gone);
        }
        while let Some(child) = self.sessions.iter().find(|s| s.parent == Some(id)) {
            self.end_session(child.id, cx);
        }
        let Some(at) = self.sessions.iter().position(|s| s.id == id) else {
            return;
        };
        let mut session = self.sessions.remove(at);
        session.client.close();
        // Kills the adapter and anything it left running.
        if let Some(mut process) = session.process.take() {
            process.kill();
        }
        // What it said about breakpoints no longer holds.
        for path in session.placed.keys() {
            self.show_verified(path, cx);
        }
        if self.focus == Some(id) {
            self.focus_another(cx);
        }
        self.ended(id, session.parent, cx);
        self.changed(cx);
    }

    /// Whether a session `id` asked for runs or is starting.
    fn has_children(&self, id: u64) -> bool {
        (self.sessions.iter()).any(|s| s.parent == Some(id))
            || (self.connecting.iter()).any(|c| c.parent == Some(id))
    }

    /// Session `id` is gone. Tells the window if it started it; otherwise the session
    /// that asked for it may have waited only for this.
    fn ended(&mut self, id: u64, parent: Option<u64>, cx: &mut Context<Self>) {
        extension::tell_ended(cx, id);
        if let Some(parent) = parent {
            if self.by_id(parent).is_some_and(|p| p.over) && !self.has_children(parent) {
                self.terminated(parent, cx);
            }
            return;
        }
        if !self.is_debugging() {
            self.console
                .push_line("The debug session ended.", ConsoleKind::Info);
        }
        cx.emit(DebuggerEvent::SessionEnded {
            id,
            restart: self.restart.remove(&id),
        });
    }
}

impl Session {
    /// What it does, in words.
    pub fn status(&self) -> SharedString {
        match self.state {
            SessionState::Starting => "Starting…".into(),
            SessionState::Running if self.no_debug => "Running without debugging".into(),
            SessionState::Running => "Running".into(),
            SessionState::Stopped => (self.stop_reason.clone()).unwrap_or_else(|| "Paused".into()),
        }
    }

    /// The exception filters that are on, as the adapter knows them.
    pub(super) fn exceptions_on(&self) -> Vec<String> {
        let on = self.exception_filters.iter().filter(|(_, on)| *on);
        on.map(|(f, _)| f.filter.clone()).collect()
    }
}

/// The folder js-debug is downloaded into.
pub(crate) fn js_debug_folder() -> Option<PathBuf> {
    settings::config_dir().map(|dir| dir.join("debug-adapters"))
}

/// Where the JavaScript debugger may be: where the user's settings say, or in our own
/// configuration folder. Never a folder that comes with a project.
fn adapter_places(settings: &Map<String, Value>) -> dap::Places {
    let set = settings
        .get("debug.javascript.adapter")
        .and_then(Value::as_str)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute());
    let own = js_debug_folder();
    dap::Places {
        js_debug: set.into_iter().chain(own).collect(),
    }
}
