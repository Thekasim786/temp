//! Debuggers of VS Code extensions in the window (ADR-045): their part in starting a
//! session, and what they ask of the debugger.
//!
//! - **Starting.** Before its variables are substituted, the providers of extensions may
//!   complete a configuration; after, once more. `${command:...}` is what an extension's
//!   command answers. If an extension with limits changed what starts, the user is asked
//!   first, with the configuration as it will start. An extension's adapter starts only
//!   for an extension with full access (the debugger asks it then).
//! - **What they ask.** Starting a session is asked about unless the user waits for an
//!   extension with full access; stopping one needs full access or the user waiting.
//!   Requests to a session need full access. An extension with limits adds plain
//!   breakpoints in the open folder only: a condition or a log message runs code in the
//!   program.

use std::rc::Rc;

use extensions::Access;
use extensions::programs::one_line;
use gpui::{AsyncWindowContext, PromptLevel, WeakEntity};
use serde_json::{Map, Value, json};

use super::*;
use crate::consent;
use crate::debugger::{Debugger, StartRequest};
use crate::language_servers::{
    Answered, Ask, Completed, HostReply, LanguageServers, Stage, ToldBreakpoint, denied_adapter,
};
use crate::untrusted_text;

/// Most `${command:...}` in one configuration.
const MAX_COMMANDS: usize = 20;
/// Longest configuration shown in a question, in characters: a longer one is not started.
const MAX_SHOWN: usize = 4000;
/// Longest condition, hit count or log message of a breakpoint an extension adds, and the
/// last line.
const MAX_BREAKPOINT_TEXT: usize = 4000;
const MAX_LINE: usize = 10_000_000;

/// What comes of a step of starting.
pub(super) enum Next {
    Go,
    /// Called off; nothing more is said.
    Stop,
}

/// The language servers, for an update in an async context.
fn servers(
    this: &WeakEntity<Workspace>,
    cx: &mut AsyncWindowContext,
) -> Option<gpui::Entity<LanguageServers>> {
    this.update(cx, |_, cx| LanguageServers::global(cx))
        .ok()
        .flatten()
}

/// Opens launch.json in place of starting: a provider said so, or there is no
/// configuration to start.
fn open_launch(this: &WeakEntity<Workspace>, cx: &mut AsyncWindowContext) {
    this.update_in(cx, |this, window, cx| this.open_launch_json(window, cx))
        .ok();
}

/// A configuration as the user is shown it.
fn shown(body: &Map<String, Value>) -> String {
    let text = serde_json::to_string_pretty(body).unwrap_or_default();
    untrusted_text::clean(&text).into_owned()
}

/// Lets the providers of extensions complete `request` before its variables are
/// substituted, and finds the extension whose adapter serves it. `by_limited`: an
/// extension with limits changed it.
pub(super) async fn complete_before(
    this: &WeakEntity<Workspace>,
    request: &mut StartRequest,
    by_limited: &mut bool,
    cx: &mut AsyncWindowContext,
) -> Result<Next, String> {
    // From F5 without launch.json: what to start is up to the extension.
    let blank = request.config.body.is_empty();
    request.resolved = None;
    let Some(servers) = servers(this, cx) else {
        return Ok(Next::Go);
    };
    let kind = request.config.kind.clone();
    let body = request.config.body.clone();
    let done = servers.update(cx, |s, cx| {
        s.complete_debug_config(Stage::Before, &kind, body, cx)
    });
    match done.await? {
        Completed::Cancelled => return Ok(Next::Stop),
        Completed::OpenLaunch => {
            open_launch(this, cx);
            return Ok(Next::Stop);
        }
        Completed::Config {
            body,
            by_limited: limited,
        } => {
            match dap::launch::config(&Value::Object(body)) {
                Ok(config) => request.config = config,
                // Nothing made of it: as VS Code, a launch.json to fill in.
                Err(_) if blank => {
                    open_launch(this, cx);
                    return Ok(Next::Stop);
                }
                Err(why) => {
                    return Err(format!(
                        "an extension made it a configuration that can't start: {why}"
                    ));
                }
            }
            *by_limited |= limited;
        }
    }
    let kind = request.config.kind.clone();
    request.extension = servers.update(cx, |s, cx| s.debugger_of(&kind, cx));
    match &request.extension {
        Some(extension) if extension.access != Access::Full => Err(denied_adapter(&extension.name)),
        _ => Ok(Next::Go),
    }
}

/// Substitutes the variables of `request` (`${command:...}` answered by extensions), lets
/// extensions complete it once more, and asks the user if an extension with limits
/// changed it. Sets [`StartRequest::resolved`].
pub(super) async fn substitute(
    this: &WeakEntity<Workspace>,
    request: &mut StartRequest,
    mut by_limited: bool,
    cx: &mut AsyncWindowContext,
) -> Result<Next, String> {
    let servers = servers(this, cx);
    let kind = request.config.kind.clone();
    let mut names = Vec::new();
    ::tasks::variables::needed_commands_in(
        &Value::Object(request.config.body.clone()),
        &mut names,
        MAX_COMMANDS,
    );
    names.retain(|name| !request.vars.commands.contains_key(name));
    for name in names {
        let Some(servers) = &servers else { break };
        let body = &request.config.body;
        let asked = servers.update(cx, |s, cx| s.debug_variable(&kind, &name, body, cx));
        match asked.await? {
            Answered::Value {
                text,
                by_limited: limited,
            } => {
                by_limited |= limited;
                request.vars.commands.insert(name, text);
            }
            Answered::Cancelled => return Ok(Next::Stop),
            // Substituting says that nobody answers it.
            Answered::Nobody => {}
        }
    }
    let mut body = dap::launch::resolve(&request.config, &request.vars)?;
    if let Some(servers) = &servers {
        let done = servers.update(cx, |s, cx| {
            s.complete_debug_config(Stage::After, &kind, body, cx)
        });
        match done.await? {
            Completed::Cancelled => return Ok(Next::Stop),
            Completed::OpenLaunch => {
                open_launch(this, cx);
                return Ok(Next::Stop);
            }
            Completed::Config {
                body: completed,
                by_limited: limited,
            } => {
                by_limited |= limited;
                body = completed;
            }
        }
    }
    if by_limited {
        let text = shown(&body);
        if text.chars().count() > MAX_SHOWN {
            return Err(
                "an extension with limits changed it, and it is too long to be shown, so it \
                        does not start"
                    .into(),
            );
        }
        let name = one_line(&request.config.name, 200);
        let detail =
            format!("An extension without full access changed “{name}”. It starts as:\n\n{text}");
        let asked = this.update_in(cx, |_, window, cx| {
            consent::ask(
                PromptLevel::Warning,
                "Start this debug session?",
                &detail,
                "Start",
                "Cancel",
                window,
                cx,
            )
        });
        let Ok(asked) = asked else {
            return Ok(Next::Stop);
        };
        if !asked.await {
            return Ok(Next::Stop);
        }
    }
    request.resolved = Some(body);
    Ok(Next::Go)
}

impl Workspace {
    /// What an extension asks of the debugger.
    pub(super) fn extension_debug_asks(
        &mut self,
        ask: Ask,
        access: Access,
        acting: bool,
        reply: Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let full = access == Access::Full;
        let Some(debugger) = Debugger::global(cx) else {
            return reply.refuse("the debugger does not run");
        };
        match ask {
            Ask::StartDebugging { .. } if full && acting => {
                self.start_for_extension(ask, reply, window, cx)
            }
            Ask::StartDebugging { .. } => {
                let question = super::extension_host::Question::Host {
                    ask: Box::new(ask),
                    reply,
                };
                self.extension_question(question, acting, window, cx);
            }
            Ask::StopDebugging { .. } if !full && !acting => {
                reply.refuse("it may stop debugging only while it runs a command of yours")
            }
            Ask::StopDebugging { session } => {
                let id = session.as_deref().map(str::parse::<u64>);
                debugger.update(cx, |d, cx| match id {
                    Some(Ok(id)) => d.stop_session(id, cx),
                    Some(Err(_)) => {}
                    None => d.stop_all(cx),
                });
                reply.answer(Value::Null);
            }
            Ask::DebugRequest { .. } if !full => {
                reply.refuse("talking to debug sessions needs full access")
            }
            Ask::DebugRequest {
                session,
                command,
                arguments,
            } => {
                let Ok(id) = session.parse::<u64>() else {
                    return reply.refuse("there is no such debug session");
                };
                let answer =
                    debugger.update(cx, |d, cx| d.custom_request(id, &command, arguments, cx));
                cx.spawn(async move |_, _| match answer.await {
                    Ok(value) => reply.answer(value),
                    Err(why) => reply.refuse(&why),
                })
                .detach();
            }
            Ask::ChangeBreakpoints {
                add, breakpoints, ..
            } => {
                let root = self.root(cx);
                let refused = breakpoints
                    .iter()
                    .find_map(|b| breakpoint_refused(b, full, root.as_deref()));
                if let Some(why) = refused {
                    return reply.refuse(why);
                }
                debugger.update(cx, |d, cx| change_breakpoints(d, add, breakpoints, cx));
                reply.answer(Value::Null);
            }
            _ => {}
        }
    }

    /// Asks whether to start what an extension wants to debug, then starts it.
    pub(super) fn ask_to_start_debugging(
        &mut self,
        ask: Ask,
        reply: Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ask::StartDebugging {
            extension,
            name,
            configuration,
            ..
        } = &ask
        else {
            return;
        };
        let extension = Extensions::global(cx)
            .and_then(|store| Some(store.read(cx).programs().get(extension)?.name.clone()))
            .unwrap_or_else(|| extension.clone().into());
        let detail = match (name, configuration) {
            (Some(name), _) => format!("“{}” of launch.json", one_line(name, 200)),
            (None, Some(configuration)) => shown(configuration),
            (None, None) => return reply.refuse("this is not a debug configuration"),
        };
        if detail.chars().count() > MAX_SHOWN {
            return reply.refuse("its configuration is too long to be shown, so it does not start");
        }
        // Said by whom, so that no extension can speak for the editor.
        let title = format!("Start debugging for {}?", one_line(&extension, 100));
        let detail = format!("It starts:\n\n{detail}");
        let answer = consent::ask(
            PromptLevel::Warning,
            &title,
            &detail,
            "Start",
            "Cancel",
            window,
            cx,
        );
        self.when_answered(window, cx, async move |this, cx| {
            if !answer.await {
                return reply.refuse("the user did not start it");
            }
            this.update_in(cx, |this, window, cx| {
                this.start_for_extension(ask, reply, window, cx)
            })
            .ok();
        });
    }

    /// Starts what an extension wants to debug, as F5 would; tells it whether it started.
    fn start_for_extension(
        &mut self,
        ask: Ask,
        reply: Rc<HostReply>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Ask::StartDebugging {
            name,
            configuration,
            no_debug,
            ..
        } = ask
        else {
            return;
        };
        let Some(mut vars) = self.launch_variables(cx) else {
            return reply.refuse("open a folder first: debugging runs in folders you trust");
        };
        let folder = vars.workspace_folder.clone();
        let trusted =
            LanguageServers::global(cx).is_some_and(|s| s.read(cx).trusted_by(&folder).is_some());
        if !trusted {
            return reply
                .refuse("debugging runs only in folders you trust (Manage Workspace Trust)");
        }
        cx.spawn_in(window, async move |this, cx| {
            let (read, settings) = cx
                .background_spawn(async move {
                    (
                        crate::debugger::read_launch(&folder),
                        Settings::load().0.other,
                    )
                })
                .await;
            vars.settings = settings;
            let file = match read {
                Ok(file) => file,
                Err(why) => return reply.refuse(&why),
            };
            let inputs = file.as_ref().map(|f| f.inputs.clone()).unwrap_or_default();
            let (configs, before, group) = match (name, configuration) {
                (Some(name), _) => {
                    let found = file.map(super::debug::choices).map(|(all, _)| all);
                    let found = found.into_iter().flatten().find(|c| c.name() == name);
                    match found {
                        Some(super::debug::Choice::One(config)) => (vec![config], None, None),
                        Some(super::debug::Choice::All(compound)) => {
                            let group = compound.stop_all.then(|| {
                                this.update(cx, |_, cx| {
                                    Debugger::global(cx).map(|d| d.update(cx, |d, _| d.new_group()))
                                })
                                .ok()
                                .flatten()
                            });
                            (
                                compound.configurations,
                                compound.pre_launch_task,
                                group.flatten(),
                            )
                        }
                        None => {
                            return reply.refuse("launch.json has no configuration of that name");
                        }
                    }
                }
                (None, Some(configuration)) => {
                    match dap::launch::config(&Value::Object(configuration)) {
                        Ok(config) => (vec![config], None, None),
                        Err(why) => {
                            return reply
                                .refuse(&format!("this is not a debug configuration: {why}"));
                        }
                    }
                }
                (None, None) => return reply.refuse("this is not a debug configuration"),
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
            let started =
                super::debug::launch(&this, before.as_deref(), requests, &inputs, cx).await;
            reply.answer(json!(started));
        })
        .detach();
    }
}

/// Why a breakpoint an extension adds or removes is refused, if it is.
fn breakpoint_refused(b: &ToldBreakpoint, full: bool, root: Option<&Path>) -> Option<&'static str> {
    let texts = [&b.condition, &b.hit_condition, &b.log_message];
    if !b.path.is_absolute() || b.line > MAX_LINE {
        return Some("this is not a place for a breakpoint");
    }
    if texts
        .iter()
        .any(|t| t.as_ref().is_some_and(|t| t.len() > MAX_BREAKPOINT_TEXT))
    {
        return Some("its condition or message is too long");
    }
    if full {
        return None;
    }
    let plain = !(b.path.components()).any(|c| c == std::path::Component::ParentDir);
    let inside = plain && root.is_some_and(|root| text::normalize_path(&b.path).starts_with(root));
    if !inside {
        return Some("an extension with limits adds breakpoints in the open folder only");
    }
    texts.iter().any(|t| t.is_some()).then_some(
        "an extension with limits adds plain breakpoints only: a condition or a log message runs \
         code in the program",
    )
}

/// Adds or removes the breakpoints an extension gave, file by file.
fn change_breakpoints(
    d: &mut Debugger,
    add: bool,
    told: Vec<ToldBreakpoint>,
    cx: &mut gpui::Context<Debugger>,
) {
    let mut by_file: Vec<(PathBuf, Vec<ToldBreakpoint>)> = Vec::new();
    for b in told {
        let path = text::normalize_path(&b.path);
        match by_file.iter_mut().find(|(p, _)| *p == path) {
            Some((_, list)) => list.push(b),
            None => by_file.push((path, vec![b])),
        }
    }
    for (path, told) in by_file {
        let mut list = d.file_breakpoints(&path);
        for b in told {
            list.retain(|known| known.line != b.line);
            if add {
                let mut made = editor::Breakpoint::new(b.line);
                made.enabled = b.enabled;
                made.condition = b.condition;
                made.hit_condition = b.hit_condition;
                made.log_message = b.log_message;
                list.push(made);
            }
        }
        list.sort_by_key(|b| b.line);
        d.set_file_breakpoints(&path, list, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn told(path: &Path, condition: Option<&str>) -> ToldBreakpoint {
        ToldBreakpoint {
            path: path.to_path_buf(),
            line: 3,
            enabled: true,
            condition: condition.map(str::to_owned),
            hit_condition: None,
            log_message: None,
        }
    }

    #[test]
    fn extensions_with_limits_add_plain_breakpoints_in_the_folder() {
        let root = std::env::temp_dir().join("bp-root");
        let inside = root.join("a.py");
        let outside = std::env::temp_dir().join("elsewhere.py");
        let refused = |b: &ToldBreakpoint, full| breakpoint_refused(b, full, Some(&root));
        assert_eq!(refused(&told(&inside, None), false), None);
        assert!(
            refused(&told(&inside, Some("x")), false)
                .unwrap()
                .contains("plain")
        );
        assert!(
            refused(&told(&outside, None), false)
                .unwrap()
                .contains("open folder")
        );
        assert!(refused(&told(&root.join("../elsewhere.py"), None), false).is_some());
        assert_eq!(refused(&told(&outside, Some("x")), true), None);
        assert!(refused(&told(Path::new("a.py"), None), true).is_some());
        let long = "x".repeat(MAX_BREAKPOINT_TEXT + 1);
        assert!(refused(&told(&inside, Some(&long)), true).is_some());
    }
}
