//! Debuggers of extensions (ADR-045): adapters they bring, and what they hear of the
//! sessions. The sessions are the debugger's own, whoever's adapter serves them.
//!
//! Extensions are told through [`LanguageServers`] once nothing is being updated (see
//! [`tell_hosts`]): the debugger may change while the hosts are being changed, as when one
//! writes to the Debug Console.

use extensions::programs::one_line;
use futures::future::{Either, select};

use super::*;
use crate::language_servers::{AdapterAsk, ExtensionAdapter, LanguageServers, told_breakpoints};

/// How long a request of an extension to a session may take, and its largest arguments.
const REQUEST_PATIENCE: Duration = Duration::from_secs(30);
const MAX_REQUEST_BYTES: usize = 1024 * 1024;
const MAX_COMMAND: usize = 200;

/// Events of the protocol: those the editor follows or leaves aside. Any other is an
/// adapter's own, for its extension.
const PROTOCOL_EVENTS: [&str; 17] = [
    "initialized",
    "stopped",
    "continued",
    "exited",
    "terminated",
    "thread",
    "output",
    "breakpoint",
    "module",
    "loadedSource",
    "process",
    "capabilities",
    "progressStart",
    "progressUpdate",
    "progressEnd",
    "invalidated",
    "memory",
];

/// Gives the adapters of extensions in tests, in place of their hosts.
#[cfg(test)]
pub(super) type StandIn = std::rc::Rc<dyn Fn(AdapterAsk) -> Result<ExtensionAdapter, String>>;

/// Tells the hosts of extensions something, at the end of this update.
pub(super) fn tell_hosts(
    cx: &mut Context<Debugger>,
    tell: impl FnOnce(&Debugger, &LanguageServers) + 'static,
) {
    let this = cx.weak_entity();
    cx.defer(move |cx| {
        let (Some(this), Some(servers)) = (this.upgrade(), LanguageServers::global(cx)) else {
            return;
        };
        tell(this.read(cx), servers.read(cx));
    });
}

/// Tells the hosts that session `id` ended, at the end of this update.
pub(super) fn tell_ended(cx: &mut Context<Debugger>, id: u64) {
    cx.defer(move |cx| {
        if let Some(servers) = LanguageServers::global(cx) {
            servers.update(cx, |servers, _| servers.tell_debug_ended(id));
        }
    });
}

/// Whether extensions hear of an event: it is not one of the protocol's.
pub(super) fn is_custom(event: &str) -> bool {
    !PROTOCOL_EVENTS.contains(&event)
}

impl Debugger {
    /// The adapter an extension gives for a session, connected. Off the UI thread but for
    /// asking the host.
    pub(super) async fn extension_adapter(
        #[cfg_attr(not(test), allow(unused_variables))] this: &WeakEntity<Self>,
        ask: AdapterAsk,
        cx: &mut AsyncApp,
    ) -> Result<dap::Connection, String> {
        let kind = ask.kind.clone();
        let asked = cx.update(|cx| {
            #[cfg(test)]
            if let Some(stand_in) = this.upgrade().and_then(|d| d.read(cx).stand_in.clone()) {
                return Some(Task::ready(stand_in(ask)));
            }
            let servers = LanguageServers::global(cx)?;
            Some(servers.update(cx, |servers, cx| servers.debug_adapter(ask, cx)))
        });
        let adapter = asked.ok_or("extensions don't run here")?.await?;
        match adapter {
            ExtensionAdapter::Connected(connection) => Ok(connection),
            ExtensionAdapter::Program {
                program,
                args,
                cwd,
                env,
            } => {
                let start =
                    async move { dap::start_program(&program, &args, &cwd, &env, &kind, &kind) };
                cx.background_spawn(start).await
            }
            ExtensionAdapter::Server { host, port } => {
                let connect =
                    async move { dap::connect_server(host.as_deref(), port, &kind, &kind) };
                cx.background_spawn(connect).await
            }
        }
    }

    /// The sessions as extensions are told of them, and the focused one.
    pub fn told_sessions(&self) -> (Vec<Value>, Option<u64>) {
        let told = self.sessions.iter().map(|s| s.told.clone()).collect();
        (told, self.focus)
    }

    /// What an extension writes to the Debug Console.
    pub fn extension_output(&mut self, text: &str, cx: &mut Context<Self>) {
        self.console.push(text, ConsoleKind::Output);
        self.changed(cx);
    }

    /// A request of an extension to session `id` (`DebugSession.customRequest`): the
    /// adapter's answer, bounded in time.
    pub fn custom_request(
        &self,
        id: u64,
        command: &str,
        arguments: Value,
        cx: &mut Context<Self>,
    ) -> Task<Result<Value, String>> {
        let Some(s) = self.by_id(id).filter(|s| !s.stopping) else {
            return Task::ready(Err("the debug session ended".into()));
        };
        if command.is_empty() || command.len() > MAX_COMMAND {
            return Task::ready(Err("this is not a request".into()));
        }
        if !serde_json::to_vec(&arguments).is_ok_and(|b| b.len() <= MAX_REQUEST_BYTES) {
            return Task::ready(Err("the request is too large".into()));
        }
        let request = Box::pin(s.client.request_raw::<Value>(command, arguments));
        let timer = cx.background_executor().timer(REQUEST_PATIENCE);
        let command = command.to_owned();
        cx.background_spawn(async move {
            match select(request, timer).await {
                Either::Left((answer, _)) => answer.map_err(|e| e.to_string()),
                Either::Right(_) => Err(format!(
                    "the debugger did not answer '{}' in {} s",
                    one_line(&command, 100),
                    REQUEST_PATIENCE.as_secs()
                )),
            }
        })
    }

    /// Stops session `id` with its family (`debug.stopDebugging`).
    pub fn stop_session(&mut self, id: u64, cx: &mut Context<Self>) {
        let family = (self.by_id(id).map(|s| s.family)).or_else(|| {
            self.connecting
                .iter()
                .find(|c| c.id == id)
                .map(|c| c.family)
        });
        if let Some(family) = family {
            self.stop_family(family, cx);
        }
    }

    /// Stops every session.
    pub fn stop_all(&mut self, cx: &mut Context<Self>) {
        let started = self.sessions.iter().map(|s| s.family);
        let mut families: Vec<u64> = started
            .chain(self.connecting.iter().map(|c| c.family))
            .collect();
        families.sort_unstable();
        families.dedup();
        for family in families {
            self.stop_family(family, cx);
        }
    }

    /// Tells extensions of the breakpoints a moment after the last change.
    pub(super) fn schedule_tell(&mut self, cx: &mut Context<Self>) {
        self.tell_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SEND_DELAY).await;
            this.update(cx, |_, cx| {
                tell_hosts(cx, |d, servers| {
                    if let Some(folder) = servers.debug_listeners().map(Path::to_path_buf) {
                        let all = d.all_breakpoints(Some(&folder));
                        servers.tell_breakpoints(&told_breakpoints(&all, &folder));
                    }
                })
            })
            .ok();
        }));
    }
}
