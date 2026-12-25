//! Debuggers of extensions, on the editor's side (ADR-045).
//!
//! The editor's own debugger runs every session. The hosts are asked to complete a
//! configuration, what `${command:...}` stands for, the configurations of a new launch.json,
//! and which adapter serves a session of an extension's type. They hear of the sessions
//! and of the breakpoints.
//!
//! - **An adapter needs full access.** It is a program started, or a port spoken to (which
//!   can start programs). An extension with limits only completes configurations, and the
//!   workspace asks the user before it starts one such an extension changed.
//! - **What they say is untrusted**: configurations are objects of a bounded size, programs
//!   are found as they will start (absolute, or on PATH), servers are on this computer
//!   only, messages of adapters that run in a host are bounded.
//! - **Hosts that run are told; none is started to be told.** One is started to complete a
//!   configuration only if one of its extensions waits for that or defines the type.

use dap::relay::Relay;
use extensions::programs::{DEBUG, DEBUG_INITIAL, DEBUG_RESOLVE, ProgramDebugger, kept_at};

use super::*;
use crate::debugger::Debugger;

/// Largest configuration an extension may give back, as JSON.
const MAX_CONFIGURATION_BYTES: usize = 1024 * 1024;
/// Most configurations from extensions for a new launch.json.
const MAX_CONFIGURATIONS: usize = 50;
/// What an adapter program of an extension may be given.
const MAX_ARGS: usize = 1000;
const MAX_ARG: usize = 32 * 1024;
const MAX_ENV: usize = 500;
const MAX_PATH: usize = 4096;
/// Largest custom event told to the hosts, and text an extension writes to the console.
const MAX_EVENT_BYTES: usize = 1024 * 1024;
const MAX_CONSOLE_TEXT: usize = 64 * 1024;
const MAX_BREAKPOINTS_TOLD: usize = 2000;
/// How long the hosts may take: their providers and factories have 10 s each there, but
/// starting the extensions does not; a command for a variable may ask the user.
const RESOLVE_PATIENCE: Duration = Duration::from_secs(30);
const ADAPTER_PATIENCE: Duration = Duration::from_secs(30);
const VARIABLE_PATIENCE: Duration = Duration::from_secs(150);
const PROVIDE_PATIENCE: Duration = Duration::from_secs(20);

/// The extension whose debugger defines a type.
#[derive(Clone, Debug, PartialEq)]
pub struct ExtensionDebugger {
    pub extension: String,
    pub name: SharedString,
    pub access: Access,
}

/// When a configuration is completed: before its variables are substituted, or after.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Before,
    After,
}

/// What the providers of extensions made of a configuration.
#[derive(Debug, PartialEq)]
pub enum Completed {
    Config {
        body: Map<String, Value>,
        /// An extension with limits changed it: the user is asked before it starts.
        by_limited: bool,
    },
    /// A provider called it off.
    Cancelled,
    /// A provider wants launch.json opened instead.
    OpenLaunch,
}

/// What `${command:...}` stands for.
#[derive(Debug, PartialEq)]
pub enum Answered {
    Value { text: String, by_limited: bool },
    Cancelled,
    Nobody,
}

/// What a session of an extension's type needs to know of its adapter.
pub struct AdapterAsk {
    pub session: u64,
    pub kind: String,
    pub extension: String,
    pub configuration: Map<String, Value>,
    /// Where it starts unless the extension says otherwise.
    pub folder: PathBuf,
}

/// An extension's adapter, checked.
pub enum ExtensionAdapter {
    /// A program found as it will start.
    Program {
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        env: Vec<(String, String)>,
    },
    /// An adapter that listens on this computer.
    Server { host: Option<String>, port: u16 },
    /// One that runs in a host, its messages passed on.
    Connected(dap::Connection),
}

/// A configuration an extension gave, if it is an object of a bounded size.
fn configuration(value: &Value) -> Option<Map<String, Value>> {
    let fits = serde_json::to_vec(value).is_ok_and(|b| b.len() <= MAX_CONFIGURATION_BYTES);
    value.as_object().filter(|_| fits).cloned()
}

/// The adapter program a host names, found as it will start: an absolute path to a file,
/// or a name on PATH. Disk I/O.
fn find_adapter_program(command: &str) -> Result<PathBuf, String> {
    if command.is_empty() || command.len() > MAX_PATH || command.contains(char::is_control) {
        return Err("its debug adapter's program is not a path".into());
    }
    let path = Path::new(command);
    // Not looked for on another computer: looking alone offers the user's sign-in there.
    if fileops::is_other_computer(path, None) {
        return Err("its debug adapter's program is on another computer".into());
    }
    if path.is_absolute() {
        return (path.is_file())
            .then(|| path.to_path_buf())
            .ok_or_else(|| format!("{} was not found", one_line(command, 200)));
    }
    if command.contains(['/', '\\']) {
        return Err("its debug adapter's program must be a full path or a name on PATH".into());
    }
    procs::find_program(command)
        .ok_or_else(|| format!("{} was not found on PATH", one_line(command, 200)))
}

/// An executable a host describes, checked. Disk I/O.
fn read_executable(answer: &Value, folder: &Path) -> Result<ExtensionAdapter, String> {
    let program = find_adapter_program(answer["command"].as_str().unwrap_or_default())?;
    let args = answer["args"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if args.len() > MAX_ARGS {
        return Err("its debug adapter has too many arguments".into());
    }
    let args = (args.iter())
        .map(|a| a.as_str().filter(|a| a.len() <= MAX_ARG).map(str::to_owned))
        .collect::<Option<Vec<_>>>()
        .ok_or("an argument of its debug adapter is too long or not text")?;
    let cwd = (answer["cwd"].as_str())
        .map(PathBuf::from)
        .filter(|cwd| cwd.is_absolute() && cwd.is_dir())
        .unwrap_or_else(|| folder.to_path_buf());
    let env = answer["env"].as_object().into_iter().flatten();
    let env = env.filter_map(|(name, value)| {
        let plain = !name.is_empty() && name.len() <= 1000 && !name.contains(['=', '\0']);
        let value = value
            .as_str()
            .filter(|v| plain && v.len() <= MAX_ARG && !v.contains('\0'));
        Some((name.clone(), value?.to_owned()))
    });
    Ok(ExtensionAdapter::Program {
        program,
        args,
        cwd,
        env: env.take(MAX_ENV).collect(),
    })
}

/// `work`, or `late` if it takes longer than `patience`.
fn in_time<T: 'static>(
    work: Task<Result<T, String>>,
    patience: Duration,
    late: &'static str,
    cx: &mut Context<LanguageServers>,
) -> Task<Result<T, String>> {
    let timer = cx.background_executor().timer(patience);
    cx.spawn(
        async move |_, _| match select(Box::pin(work), timer).await {
            Either::Left((done, _)) => done,
            Either::Right(_) => Err(late.into()),
        },
    )
}

impl LanguageServers {
    /// The extension that defines debug type `kind`, among those that run here.
    pub fn debugger_of(&self, kind: &str, cx: &gpui::App) -> Option<ExtensionDebugger> {
        let defines = |d: &ProgramDebugger| d.kind == kind && d.defines();
        let found = self
            .planned(cx)
            .find(|p| p.program.debuggers.iter().any(defines))?;
        Some(ExtensionDebugger {
            extension: found.id.clone(),
            name: found.name.clone(),
            access: found.access,
        })
    }

    /// The types extensions here define for language `id`.
    pub fn debug_types_for(&self, id: &str, cx: &gpui::App) -> Vec<String> {
        let all = self.planned(cx).flat_map(|p| p.program.debuggers.iter());
        let fits = all.filter(|d| d.defines() && d.languages.iter().any(|l| l == id));
        fits.map(|d| d.kind.clone()).take(20).collect()
    }

    /// The `initialConfigurations` of the debugger that defines `kind`.
    pub fn debug_initial_written(&self, kind: &str, cx: &gpui::App) -> Vec<Value> {
        let mut all = self.planned(cx).flat_map(|p| p.program.debuggers.iter());
        let found = all.find(|d| d.kind == kind && d.defines());
        found.map(|d| d.initial.clone()).unwrap_or_default()
    }

    /// The hosts to ask: those that run, and those with an extension that waits for one of
    /// `events` or defines `kind` (started now).
    fn debug_hosts(&mut self, kind: &str, events: &[String], cx: &mut Context<Self>) -> Vec<u64> {
        let mut hosts = Vec::new();
        for program in self.hosts.plan.clone() {
            let running = (self.host_with(program.access))
                .and_then(|id| self.server(id))
                .is_some_and(|server| matches!(server.state, ServerState::Running { .. }));
            let wanted = !events.is_empty()
                && self.planned(cx).filter(|p| program.has(&p.id)).any(|p| {
                    events.iter().any(|event| p.program.waits_for(event))
                        || (p.program.debuggers.iter()).any(|d| d.kind == kind && d.defines())
                });
            if (running || wanted)
                && let Ok(id) = self.host_for(program, cx)
            {
                hosts.push(id);
            }
        }
        hosts
    }

    /// Has the providers of extensions complete a configuration of `kind`, one host after
    /// the other. Without any, it stays what it was.
    pub fn complete_debug_config(
        &mut self,
        stage: Stage,
        kind: &str,
        body: Map<String, Value>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Completed, String>> {
        let (events, stage_name) = match stage {
            Stage::Before => (
                vec![DEBUG.to_owned(), format!("{DEBUG_RESOLVE}{kind}")],
                "before",
            ),
            // Only those that run: they completed it before.
            Stage::After => (Vec::new(), "after"),
        };
        let hosts = self.debug_hosts(kind, &events, cx);
        if hosts.is_empty() {
            let unchanged = Completed::Config {
                body,
                by_limited: false,
            };
            return Task::ready(Ok(unchanged));
        }
        let kind = kind.to_owned();
        let work = cx.spawn(async move |this, cx| {
            let mut body = body;
            let mut by_limited = false;
            for id in hosts {
                let params = json!({ "stage": stage_name, "kind": kind, "config": body });
                let (asked, limited) = this
                    .update(cx, |this, cx| {
                        let limited = this.host_access(id) == Some(Access::Limited);
                        (
                            this.ask_host(id, "knurl/debugResolve", params, true, cx),
                            limited,
                        )
                    })
                    .map_err(|_| "the editor is closing".to_owned())?;
                let answer = asked.await?;
                if answer["cancel"] == true {
                    return Ok(Completed::Cancelled);
                }
                if answer["open"] == true {
                    return Ok(Completed::OpenLaunch);
                }
                body = configuration(&answer["config"])
                    .ok_or("an extension gave a debug configuration that is not one")?;
                let touched = answer["touched"].as_array().is_some_and(|t| !t.is_empty());
                by_limited |= limited && touched;
            }
            Ok(Completed::Config { body, by_limited })
        });
        let late = "extensions took too long to complete the debug configuration";
        in_time(work, RESOLVE_PATIENCE, late, cx)
    }

    /// What `${command:name}` stands for in a configuration of `kind`, from the first host
    /// whose extension answers.
    pub fn debug_variable(
        &mut self,
        kind: &str,
        name: &str,
        body: &Map<String, Value>,
        cx: &mut Context<Self>,
    ) -> Task<Result<Answered, String>> {
        let command = (self.planned(cx).flat_map(|p| p.program.debuggers.iter()))
            .filter(|d| d.kind == kind)
            .find_map(|d| d.variable(name))
            .unwrap_or(name)
            .to_owned();
        let hosts = self.debug_hosts(kind, &[format!("onCommand:{command}")], cx);
        let params = json!({ "kind": kind, "name": name, "config": body });
        let work = cx.spawn(async move |this, cx| {
            for id in hosts {
                let (asked, limited) = this
                    .update(cx, |this, cx| {
                        let limited = this.host_access(id) == Some(Access::Limited);
                        let params = params.clone();
                        (
                            this.ask_host(id, "knurl/debugVariable", params, true, cx),
                            limited,
                        )
                    })
                    .map_err(|_| "the editor is closing".to_owned())?;
                let answer = asked.await?;
                if answer["cancel"] == true {
                    return Ok(Answered::Cancelled);
                }
                if let Some(text) = answer["value"].as_str() {
                    let text = text.to_owned();
                    return Ok(Answered::Value {
                        text,
                        by_limited: limited,
                    });
                }
            }
            Ok(Answered::Nobody)
        });
        in_time(work, VARIABLE_PATIENCE, "the command took too long", cx)
    }

    /// The configurations extensions offer for a new launch.json for `kind`.
    pub fn debug_provided(&mut self, kind: &str, cx: &mut Context<Self>) -> Task<Vec<Value>> {
        let events = [DEBUG_INITIAL.to_owned(), format!("{DEBUG_RESOLVE}{kind}")];
        let hosts = self.debug_hosts(kind, &events, cx);
        let asked: Vec<_> = (hosts.into_iter())
            .map(|id| self.ask_host(id, "knurl/debugProvide", json!({ "kind": kind }), true, cx))
            .collect();
        let timer = cx.background_executor().timer(PROVIDE_PATIENCE);
        cx.spawn(async move |_, _| {
            let all = futures::future::join_all(asked);
            let answers = match select(Box::pin(all), timer).await {
                Either::Left((answers, _)) => answers,
                Either::Right(_) => Vec::new(),
            };
            let each = answers.iter().flatten();
            let configurations = each.flat_map(|answer| {
                (answer["configurations"].as_array().into_iter()).flat_map(|all| all.iter())
            });
            let fit = configurations
                .filter(|c| configuration(c).is_some())
                .cloned();
            fit.take(MAX_CONFIGURATIONS).collect()
        })
    }

    /// The adapter of a session of an extension's type: what its factory makes, or the
    /// program its manifest names. Only for an extension with full access.
    pub fn debug_adapter(
        &mut self,
        ask: AdapterAsk,
        cx: &mut Context<Self>,
    ) -> Task<Result<ExtensionAdapter, String>> {
        let found = Extensions::global(cx).and_then(|store| {
            let programs = store.read(cx).programs();
            let program = programs.running(&ask.extension)?;
            let debugger = (program.program.debuggers.iter())
                .find(|d| d.kind == ask.kind && d.defines())?
                .clone();
            let node = programs.node.as_ref().map(|(node, _)| node.clone());
            Some((program.access, program.name.clone(), debugger, node))
        });
        let Some((access, name, debugger, node)) = found else {
            return Task::ready(Err("the extension of this debugger does not run".into()));
        };
        if access != Access::Full {
            return Task::ready(Err(denied_adapter(&name)));
        }
        let host = match self.host_of(&ask.extension, cx) {
            Ok(id) => id,
            Err(why) => return Task::ready(Err(why.into())),
        };
        let extension = ask.extension.clone();
        let work = cx.spawn(async move |this, cx| {
            // What the manifest names, found as it would start.
            let contributed = cx
                .background_spawn(async move {
                    let folder = extensions::folder().and_then(|f| kept_at(&f, &extension));
                    let folder = folder.ok_or("the extension is not installed")?;
                    debugger.command(&folder, node.as_deref(), procs::find_program)
                })
                .await;
            let executable = match &contributed {
                Ok((program, args)) => json!({ "command": program, "args": args }),
                Err(_) => Value::Null,
            };
            let params = json!({
                "session": ask.session.to_string(),
                "kind": ask.kind,
                "configuration": ask.configuration,
                "executable": executable,
            });
            let asked = this
                .update(cx, |this, cx| match this.host_access(host) {
                    // Still the host with full access: the user may have changed that.
                    Some(Access::Full) => {
                        Ok(this.ask_host(host, "knurl/debugAdapter", params, true, cx))
                    }
                    _ => Err("extensions stopped".to_owned()),
                })
                .map_err(|_| "the editor is closing".to_owned())??;
            let answer = asked.await?;
            let folder = ask.folder;
            match answer["use"].as_str() {
                Some("contributed") => {
                    let (program, args) = contributed?;
                    Ok(ExtensionAdapter::Program {
                        program,
                        args,
                        cwd: folder,
                        env: Vec::new(),
                    })
                }
                Some("executable") => {
                    (cx.background_spawn(async move { read_executable(&answer, &folder) })).await
                }
                Some("server") => {
                    let port = (answer["port"].as_u64())
                        .and_then(|p| u16::try_from(p).ok())
                        .filter(|p| *p != 0)
                        .ok_or("its debug adapter server has no port")?;
                    let address = answer["host"].as_str().map(|h| one_line(h, 100));
                    if dap::local_addresses(address.as_deref(), port).is_none() {
                        return Err("its debug adapter is on another computer: Knurl reaches \
                                    debug adapters on this computer only"
                            .into());
                    }
                    Ok(ExtensionAdapter::Server {
                        host: address,
                        port,
                    })
                }
                Some("inline") => this
                    .update(cx, |this, _| this.relay(host, ask.session, &ask.kind))
                    .map_err(|_| "the editor is closing".to_owned())?
                    .map(ExtensionAdapter::Connected),
                _ => Err("the extension gave no debug adapter".into()),
            }
        });
        let late = "the extension took too long to give its debug adapter";
        in_time(work, ADAPTER_PATIENCE, late, cx)
    }

    /// A connection to an adapter that runs in host `host`, for session `session`.
    fn relay(&mut self, host: u64, session: u64, kind: &str) -> Result<dap::Connection, String> {
        let client = self.host_client(host).ok_or("extensions stopped")?;
        if self.host_access(host) != Some(Access::Full) {
            return Err("only extensions with full access bring debug adapters".into());
        }
        let key = session.to_string();
        let told = key.clone();
        let (connection, relay) = dap::relay::relay(kind, kind, move |message| {
            let params = json!({ "session": told, "message": message });
            client.notify_raw("knurl/debugSend", params).is_ok()
        })?;
        self.hosts.relays.insert(key, (host, relay));
        Ok(connection)
    }

    // ------------------------------------------------------------------- telling them

    /// The hosts that run, with their access.
    fn running_hosts(&self) -> Vec<(Access, Client)> {
        (self.servers.iter())
            .filter_map(|server| match (&server.program, &server.state) {
                (Program::Host(program), ServerState::Running { client, .. }) => {
                    Some((program.access, client.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// The open folder, if hosts run there to hear of breakpoints.
    pub fn debug_listeners(&self) -> Option<&Path> {
        let running = (self.servers.iter()).any(|server| {
            matches!(
                (&server.program, &server.state),
                (Program::Host(_), ServerState::Running { .. })
            )
        });
        self.hosts.folder.as_deref().filter(|_| running)
    }

    /// Tells the hosts that a session started (`told_session`).
    pub fn tell_debug_started(&self, session: &Value) {
        for (access, client) in self.running_hosts() {
            let _ = client.notify_raw("knurl/debugStarted", told_session(session, access));
        }
    }

    /// Tells the hosts that session `id` ended; an adapter of theirs for it is let go.
    pub fn tell_debug_ended(&mut self, id: u64) {
        let key = id.to_string();
        self.hosts.relays.remove(&key);
        for (_, client) in self.running_hosts() {
            let _ = client.notify_raw("knurl/debugEnded", json!({ "id": key }));
        }
    }

    pub fn tell_debug_focus(&self, id: Option<u64>) {
        let id = id.map(|id| id.to_string());
        for (_, client) in self.running_hosts() {
            let _ = client.notify_raw("knurl/debugActive", json!({ "id": id }));
        }
    }

    /// An event of session `id` the editor does not know: extensions may.
    pub fn tell_debug_event(&self, id: u64, event: &str, body: &Value) {
        let hosts = self.running_hosts();
        let fits = || {
            event.len() <= 200 && serde_json::to_vec(body).is_ok_and(|b| b.len() <= MAX_EVENT_BYTES)
        };
        if hosts.is_empty() || !fits() {
            return;
        }
        let params = json!({ "id": id.to_string(), "event": event, "body": body });
        for (_, client) in hosts {
            let _ = client.notify_raw("knurl/debugEvent", params.clone());
        }
    }

    /// Tells the hosts every breakpoint of the open folder ([`told_breakpoints`]).
    pub fn tell_breakpoints(&self, breakpoints: &Value) {
        let params = json!({ "breakpoints": breakpoints });
        for (_, client) in self.running_hosts() {
            let _ = client.notify_raw("knurl/debugBreakpoints", params.clone());
        }
    }

    /// A host that just started hears of the sessions there are and of the breakpoints.
    pub(super) fn tell_debug_state(&self, id: u64, cx: &gpui::App) {
        let (Some(debugger), Some(client), Some(access)) = (
            Debugger::global(cx),
            self.host_client(id),
            self.host_access(id),
        ) else {
            return;
        };
        let debugger = debugger.read(cx);
        let (sessions, focus) = debugger.told_sessions();
        for session in &sessions {
            let _ = client.notify_raw("knurl/debugStarted", told_session(session, access));
        }
        if let Some(focus) = focus {
            let _ = client.notify_raw("knurl/debugActive", json!({ "id": focus.to_string() }));
        }
        if let Some(folder) = self.hosts.folder.as_deref() {
            let breakpoints = told_breakpoints(&debugger.all_breakpoints(Some(folder)), folder);
            if breakpoints.as_array().is_some_and(|all| !all.is_empty()) {
                let params = json!({ "breakpoints": breakpoints });
                let _ = client.notify_raw("knurl/debugBreakpoints", params);
            }
        }
    }

    /// What host `id` says of debugging.
    pub(super) fn debug_said(
        &mut self,
        id: u64,
        what: &str,
        params: &Value,
        cx: &mut Context<Self>,
    ) {
        match what {
            "debugMessage" => {
                let Some(session) = params["session"].as_str() else {
                    return;
                };
                let fed = match self.hosts.relays.get(session) {
                    Some((host, relay)) if *host == id => relay.feed(&params["message"]),
                    _ => return,
                };
                if !fed {
                    // Too much at once, or too large: the session ends, as with a hung
                    // adapter.
                    self.hosts.relays.remove(session);
                }
            }
            "debugConsole" => {
                let Some(text) = params["text"].as_str() else {
                    return;
                };
                let text: String = text.chars().take(MAX_CONSOLE_TEXT).collect();
                if let Some(debugger) = Debugger::global(cx) {
                    debugger.update(cx, |d, cx| d.extension_output(&text, cx));
                }
            }
            _ => {}
        }
    }

    /// Lets go of the adapters that ran in host `id`: their sessions end.
    pub(super) fn debug_host_gone(&mut self, id: u64) {
        self.hosts.relays.retain(|_, (host, _)| *host != id);
    }
}

/// The adapters that run in hosts, by session (as hosts name it): the host, and where its
/// messages go.
pub(super) type Relays = HashMap<String, (u64, Relay)>;

/// Why an extension with limits does not start its debugger.
pub(crate) fn denied_adapter(name: &str) -> String {
    format!(
        "{} needs full access to start its debugger (Extensions view)",
        one_line(name, 100)
    )
}

/// A session as a host with `access` is told of it. Those with limits don't hear how it
/// is configured: its variables are substituted, and may hold what they should not see.
fn told_session(session: &Value, access: Access) -> Value {
    let mut told = session.clone();
    if access == Access::Limited
        && let Some(config) = told.get_mut("configuration")
    {
        let keep = ["type", "name", "request"];
        let kept = (config.as_object().into_iter().flatten())
            .filter(|(key, _)| keep.contains(&key.as_str()))
            .map(|(k, v)| (k.clone(), v.clone()));
        *config = Value::Object(kept.collect());
    }
    told
}

/// The breakpoints in `folder` as hosts are told of them, at most
/// [`MAX_BREAKPOINTS_TOLD`].
pub(crate) fn told_breakpoints(all: &[(PathBuf, Vec<editor::Breakpoint>)], folder: &Path) -> Value {
    let inside = all.iter().filter(|(path, _)| path.starts_with(folder));
    let each = inside.flat_map(|(path, list)| list.iter().map(move |b| (path, b)));
    let told = each.take(MAX_BREAKPOINTS_TOLD).map(|(path, b)| {
        json!({
            "path": path,
            "line": b.line,
            "enabled": b.enabled,
            "condition": b.condition,
            "hitCondition": b.hit_condition,
            "logMessage": b.log_message,
        })
    });
    Value::Array(told.collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_with_limits_do_not_hear_how_a_session_is_configured() {
        let session = json!({"id": "1", "configuration":
            {"type": "mock", "name": "n", "request": "launch", "env": {"TOKEN": "secret"}}});
        let limited = told_session(&session, Access::Limited);
        assert_eq!(
            limited["configuration"],
            json!({"type": "mock", "name": "n", "request": "launch"})
        );
        assert_eq!(told_session(&session, Access::Full), session);
    }

    #[test]
    fn what_extensions_give_is_checked() {
        assert!(configuration(&json!({"type": "x"})).is_some());
        assert!(configuration(&json!(["x"])).is_none());
        let large = json!({"x": "a".repeat(MAX_CONFIGURATION_BYTES)});
        assert!(configuration(&large).is_none());

        let folder = std::env::temp_dir();
        let read = |answer: Value| read_executable(&answer, &folder);
        for (bad, why) in [
            (json!({"command": ""}), "not a path"),
            (json!({"command": "./adapter"}), "full path or a name"),
            (json!({"command": "no-such-adapter-here"}), "not found"),
            (json!({"command": folder.join("no-such.exe")}), "not found"),
        ] {
            let Err(error) = read(bad.clone()) else {
                panic!("{bad}")
            };
            assert!(error.contains(why), "{bad}: {error}");
        }
        let me = std::env::current_exe().unwrap();
        let many = vec!["a"; MAX_ARGS + 1];
        assert!(read(json!({"command": me, "args": many})).is_err());
        assert!(read(json!({"command": me, "args": [1]})).is_err());
        let answer = json!({"command": me, "args": ["--x"], "cwd": "relative",
            "env": {"A": "1", "B": 2, "C=D": "x", "": "y"}});
        let Ok(ExtensionAdapter::Program {
            program,
            args,
            cwd,
            env,
        }) = read(answer)
        else {
            panic!("refused")
        };
        assert_eq!((program, args, cwd), (me, vec!["--x".to_owned()], folder));
        assert_eq!(env, [("A".to_owned(), "1".to_owned())]);
    }

    #[test]
    fn breakpoints_are_told_of_the_folder_only_and_bounded() {
        let folder = std::env::temp_dir().join("told");
        let mut b = editor::Breakpoint::new(3);
        b.condition = Some("x > 1".into());
        let many = vec![b; MAX_BREAKPOINTS_TOLD + 5];
        let elsewhere = std::env::temp_dir().join("other.py");
        let all = [(elsewhere, many.clone()), (folder.join("a.py"), many)];
        let told = told_breakpoints(&all, &folder);
        let told = told.as_array().unwrap();
        assert_eq!(told.len(), MAX_BREAKPOINTS_TOLD);
        assert_eq!(told[0]["line"], 3);
        assert_eq!(told[0]["condition"], "x > 1");
        assert_eq!(told[0]["path"], json!(folder.join("a.py")));
    }
}
