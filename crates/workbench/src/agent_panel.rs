//! The agent panel on the right: a conversation with a coding agent that runs as its
//! own program: Claude Code, driven natively through its own stream-json interface
//! (the `claude_code` crate), or an agent that speaks the Agent Client Protocol
//! (OpenCode, Gemini CLI, Codex, or one the user adds in settings). Both are shown
//! through the same timeline: Claude Code's messages are translated into ACP updates.
//!
//! How it is kept safe:
//!
//! - **The user starts an agent,** with a click, in a folder they trust (the same
//!   trust language servers need: an agent reads the folder's own configuration and
//!   runs commands in it). Programs come from PATH or the user's own settings, never
//!   from the project.
//! - **The agent's permission prompts come here.** Each one is shown with the agent's
//!   options; nothing is chosen for the user, and stopping a turn answers every
//!   waiting prompt as cancelled, as ACP requires. Claude Code's "allow for this
//!   session" never writes rules into settings files, and changes outside the folder
//!   are pointed out.
//! - **Files go through the editor,** inside the folder only ([`fileops::Confined`]),
//!   never into `.git` or `.knurl`, and never over unsaved changes (see
//!   `workspace/agent_files.rs`). A bounded number of file requests run at once.
//! - **No terminal access is offered:** agents run their own commands, behind their
//!   own prompts. (Claude Code reads and writes files itself, under its own rules and
//!   the prompts shown here.)
//! - **Everything the agent sends is untrusted:** decoded strictly by the `acp`
//!   crate, cleaned of control and bidirectional characters, and bounded
//!   ([`timeline`]).
//!
//! The conversation is a virtualized list: only visible entries are laid out, and an
//! entry is measured again only when it changed.

pub(crate) mod attach;
pub(crate) mod chats;
mod checks;
mod claude;
mod commands;
pub(crate) mod diff;
pub(crate) mod launch;
mod meter;
mod question;
pub(crate) mod render;
mod render_claude;
mod render_team;
mod setup;
mod split;
mod team;
mod timeline;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use acp::types::{
    AuthMethod, ContentBlock, PermissionOption, PermissionOptionKind, PermissionOutcome,
    SessionMode, SessionModeState, SessionUpdate, StopReason, ToolCall, ToolCallContent,
    ToolCallUpdate, ToolKind,
};
use acp::{AgentClient, AgentMessage};
use claude_code::catalog::Command;
use claude_code::{ClaudeClient, Part};
use editor::Editor;
use fileops::Confined;
use futures::StreamExt;
use gpui::{
    App, AppContext, Context, Entity, FocusHandle, Focusable, ListAlignment, ListState,
    SharedString, Task, WeakEntity, Window, actions, px,
};
use jsonrpc::process::ServerProcess;
use jsonrpc::{Error as RpcError, ResponseError};
use serde_json::Value;

use crate::extensions::Extensions;
use crate::language_servers::LanguageServers;
use crate::workspace::Workspace;
use attach::{Attachment, MAX_ATTACHMENTS};
use launch::{Launch, OwnConfig, Protocol};
use timeline::{Entry, Permission, Text, Timeline, clean_title, question_text};

actions!(agent_panel, [Send, Stop, Dismiss]);

/// How long an agent may take to answer the handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest message the user can send.
const MAX_PROMPT: usize = 256 * 1024;
/// File requests from the agent handled at once; more are refused until one ends.
const MAX_FILE_REQUESTS: usize = 16;
/// Options of one permission prompt shown.
const MAX_OPTIONS: usize = 8;

/// The agents to pick from, found on a background thread.
enum Agents {
    NotLooked,
    Looking { _task: Task<()> },
    Found(Vec<Launch>),
}

pub(crate) struct AgentPanel {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    input: Entity<Editor>,
    /// The folder agents work in: the open one, or a copy of it.
    root: Option<PathBuf>,
    /// For a copy, the open folder: the copy is trusted as it is.
    trusted_as: Option<PathBuf>,
    /// This chat is the one shown: only it may take the focus by itself.
    front: bool,
    /// The start of the first message.
    title: Option<SharedString>,
    role: Role,
    /// What to send as soon as the agent is ready.
    first: Option<String>,
    /// What to send instead, if an earlier conversation was to be continued and a new one
    /// was begun: that one does not know what was said.
    first_fresh: Option<String>,
    /// How the last turn ended, until it is asked for.
    turn_end: Option<TurnEnd>,
    agents: Agents,
    session: Option<Session>,
    next_session: u64,
    timeline: Timeline,
    list: ListState,
    /// Diff previews being computed, by tool call id (a newer one replaces an older).
    diff_tasks: std::collections::HashMap<String, Task<()>>,
    /// What a click on a link in an answer does.
    on_link: ui::markdown::OnLink,
    /// What to send with the next message.
    attachments: Vec<Attachment>,
    /// A message written while the agent was busy; it is sent when the turn ends.
    queued: Option<(String, Vec<Attachment>)>,
    /// The command chosen in the list of slash commands, while it is shown.
    command_index: usize,
    /// The list was closed for the text as it is now.
    commands_closed: bool,
    /// The list of models and effort levels is open.
    model_menu: bool,
    /// Resets the list of commands as the text changes.
    _input_changes: gpui::Subscription,
    /// Claude Code conversations saved for this folder, newest first, to resume.
    recent: Vec<RecentChat>,
    show_all_recent: bool,
    _recent_task: Option<Task<()>>,
    /// Knurl Agent's settings, as last read.
    own_config: OwnConfig,
    /// Its setup form, while open.
    own_setup: Option<setup::Setup>,
    /// Asking whether a key is saved, or saving: replaced (and so dropped) by the next.
    _setup_task: Option<Task<()>>,
}

/// What a chat is doing, for its tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    /// It waits for a message, or no agent was started.
    Idle,
    Working,
    /// The agent asks something.
    NeedsYou,
    /// The agent stopped, or could not start.
    Ended,
}

impl Status {
    /// Whether the agent is in the middle of something.
    pub(crate) fn is_working(self) -> bool {
        matches!(self, Status::Working | Status::NeedsYou)
    }
}

/// What a chat was started for.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Role {
    /// The user talks with the agent.
    #[default]
    Talks,
    /// The agent looks: it can't change files with its tools. Commands ask the user.
    Reads,
    /// The agent works in a copy of the project. `freely`: it may change files there
    /// without asking.
    Works { freely: bool },
}

/// What a chat's role says to a request for permission, without asking the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnAnswer {
    Refuse,
    /// If all files it is about are plain ones in the chat's copy.
    AllowInCopy,
}

impl Role {
    /// `None`: the user is asked. So it always is for programs that are run.
    fn answers(self, kind: Option<ToolKind>) -> Option<OwnAnswer> {
        match (self, kind?) {
            (Role::Reads, ToolKind::Edit | ToolKind::Delete | ToolKind::Move) => {
                Some(OwnAnswer::Refuse)
            }
            (Role::Works { freely: true }, ToolKind::Edit) => Some(OwnAnswer::AllowInCopy),
            _ => None,
        }
    }
}

/// How a turn ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TurnEnd {
    Done,
    /// The user stopped it.
    Stopped,
    /// An error, or a limit: the answer is not whole.
    Failed,
}

/// Claude Code's mode in which it changes files of its folder without asking.
const ACCEPT_EDITS: &str = "acceptEdits";
/// Claude Code's tools that change files, for an agent that only reads.
const NO_CHANGES: &str = "--disallowedTools=Edit,Write,MultiEdit,NotebookEdit";

/// Characters of a chat's title.
const MAX_TITLE: usize = 72;

/// A saved Claude Code conversation, as listed.
struct RecentChat {
    /// Its session id (checked to be one).
    id: String,
    /// Cleaned and bounded.
    title: SharedString,
    modified: std::time::SystemTime,
}

/// Saved conversations listed before "Show All".
const RECENT_SHOWN: usize = 5;

struct Session {
    id: u64,
    launch: Launch,
    root: PathBuf,
    phase: Phase,
    live: Option<Live>,
    /// From `initialize`, for signing in.
    auth_methods: Vec<AuthMethod>,
    modes: Option<SessionModeState>,
    /// The last report of context and cost.
    meter: Option<meter::Meter>,
    /// The prompt in flight. Dropping it forgets the request.
    turn: Option<Task<()>>,
    stopping: bool,
    /// Starting, signing in or opening a new chat.
    setup: Option<Task<()>>,
    file_requests: usize,
    /// Whether the agent accepts selections embedded in a message (ACP's
    /// `embeddedContext`); otherwise they are sent as text.
    embedded_context: bool,
    /// Slash commands the agent takes, sorted.
    commands: Vec<Command>,
    /// For Claude Code only.
    claude: claude::Claude,
    /// For ACP agents: the handshake said `loadSession`.
    can_load: bool,
    /// The session to load (`session/load`) in place of a new one.
    loading: Option<String>,
    /// The last session opened or loaded, also after the program ended.
    opened: Option<String>,
    /// It goes on with an earlier conversation, as asked: no new one was begun instead.
    continues: bool,
}

/// A saved conversation to go on with: Claude Code's (`--resume`), or an ACP agent's
/// session to load.
struct Resume {
    id: String,
    /// It is on the screen already.
    shown: bool,
}

/// What brings a chat's conversation back after Knurl was closed: the agent, and
/// the conversation if that agent can continue one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Talk {
    /// The agent's id.
    pub agent: SharedString,
    pub protocol: Protocol,
    /// Claude Code's session id (a UUID), or the session an ACP agent can load
    /// ([`acp::types::is_session_id`]). `None`: the agent can't continue a conversation.
    pub id: Option<String>,
}

/// A running agent. Dropping it closes the connection and ends the process tree.
struct Live {
    backend: Backend,
    _process: ServerProcess,
    rules: Arc<Confined>,
    _reader: Task<()>,
}

impl Drop for Live {
    fn drop(&mut self) {
        self.backend.close();
    }
}

/// How the panel talks to the running agent.
#[derive(Clone)]
enum Backend {
    Acp(AgentClient),
    Claude(ClaudeClient),
}

impl Backend {
    /// Answers permission prompt `id`. Returns the mode the answer switched to, if any.
    fn answer_permission(&self, id: Value, outcome: PermissionOutcome) -> Option<String> {
        match self {
            Backend::Acp(client) => {
                let _ = client.answer_permission(id, outcome);
                None
            }
            Backend::Claude(client) => {
                let id = id.as_str()?;
                client.answer_permission(id, &outcome).ok().flatten()
            }
        }
    }

    fn close(&self) {
        match self {
            Backend::Acp(client) => client.close(),
            Backend::Claude(client) => client.close(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Phase {
    /// Starting the program, the handshake, or opening a conversation.
    Starting(SharedString),
    /// The agent needs the user to sign in.
    SignIn(SharedString),
    Ready {
        session_id: String,
    },
    /// The agent exited or could not start.
    Ended(SharedString),
}

impl Session {
    fn ready_id(&self) -> Option<&str> {
        match &self.phase {
            Phase::Ready { session_id } => Some(session_id),
            _ => None,
        }
    }

    fn backend(&self) -> Option<&Backend> {
        self.live.as_ref().map(|l| &l.backend)
    }

    /// The ACP client, when the agent speaks ACP.
    fn client(&self) -> Option<&AgentClient> {
        match self.backend()? {
            Backend::Acp(client) => Some(client),
            Backend::Claude(_) => None,
        }
    }
}

impl AgentPanel {
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        root: Option<PathBuf>,
        trusted_as: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(Editor::text_box);
        let mut typed = String::new();
        let _input_changes = cx.observe(&input, move |this, input, cx| {
            // Only while a command is typed does the whole text matter; one is short.
            let input = input.read(cx);
            let text = match input.rope().len_chars() <= 200 {
                true => input.text(),
                false => String::new(),
            };
            if text != typed {
                typed = text;
                this.command_index = 0;
                this.commands_closed = false;
            }
            cx.notify();
        });
        let list = ListState::new(0, ListAlignment::Top, px(800.));
        list.set_follow_mode(gpui::FollowMode::Tail);
        let this = cx.entity().downgrade();
        let on_link: ui::markdown::OnLink = std::rc::Rc::new(move |link, window, cx| match link {
            ui::markdown::Link::Web(url) => cx.open_url(url),
            // Messages have no headings to go to: their reader makes no such links.
            ui::markdown::Link::Heading(_) => {}
            ui::markdown::Link::File { path, line } => {
                let path = PathBuf::from(path.as_ref());
                let line = *line;
                this.update(cx, |this, cx| this.open_location(path, line, window, cx))
                    .ok();
            }
        });
        Self {
            workspace,
            focus_handle: cx.focus_handle(),
            input,
            root,
            trusted_as,
            front: true,
            title: None,
            role: Role::default(),
            first: None,
            first_fresh: None,
            turn_end: None,
            agents: Agents::NotLooked,
            session: None,
            next_session: 1,
            timeline: Timeline::default(),
            list,
            diff_tasks: Default::default(),
            on_link,
            attachments: Vec::new(),
            queued: None,
            command_index: 0,
            commands_closed: false,
            model_menu: false,
            _input_changes,
            recent: Vec::new(),
            show_all_recent: false,
            _recent_task: None,
            own_config: OwnConfig::default(),
            own_setup: None,
            _setup_task: None,
        }
    }

    pub(crate) fn root(&self) -> Option<&Path> {
        self.root.as_deref()
    }

    pub(crate) fn has_session(&self) -> bool {
        self.session.is_some()
    }

    /// The start of what the user first wrote in this conversation.
    pub(crate) fn title(&self) -> Option<SharedString> {
        self.title.clone()
    }

    /// What the chat's tab says.
    pub(crate) fn label(&self) -> SharedString {
        (self.title.clone())
            .or_else(|| self.session.as_ref().map(|s| s.launch.name.clone()))
            .unwrap_or_else(|| "New Chat".into())
    }

    pub(crate) fn status(&self) -> Status {
        match &self.session {
            None => Status::Idle,
            Some(session) => match session.phase {
                Phase::Ended(_) => Status::Ended,
                Phase::SignIn(_) => Status::NeedsYou,
                _ if self.timeline.waits_for_answer() => Status::NeedsYou,
                _ if session.turn.is_some() => Status::Working,
                _ => Status::Idle,
            },
        }
    }

    pub(crate) fn set_front(&mut self, front: bool) {
        self.front = front;
    }

    // ---------------------------------------------------------------- work given to it

    /// Gives the chat its role, and what to send once its agent is started and ready.
    pub(crate) fn assign(&mut self, role: Role, message: String) {
        self.role = role;
        self.first = Some(message);
    }

    /// Starts the agent `id`.
    pub(crate) fn begin_agent(
        &mut self,
        id: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.first_fresh = None;
        self.start(id, None, window, cx);
    }

    /// Starts the agent `id` with its conversation `conversation` again, for `role`. What
    /// was [`assign`](Self::assign)ed is sent once it is ready; `fresh` instead, if the
    /// conversation can't be continued and a new one is begun. Without either, nothing is
    /// sent.
    pub(crate) fn resume_agent(
        &mut self,
        id: SharedString,
        conversation: String,
        role: Role,
        fresh: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.first_fresh = fresh;
        self.start_as(id, Some(conversation), Some(role), window, cx);
    }

    /// Gives this chat work for `role`: sent now, or once its agent is ready. `message`
    /// is for a conversation that goes on from an earlier one, `fresh` for one that began
    /// anew. Returns whether it can be sent, which it can't if the agent ended or waits for
    /// a sign-in.
    pub(crate) fn give(
        &mut self,
        role: Role,
        message: String,
        fresh: String,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        let text = match session.continues {
            true => message,
            false => fresh.clone(),
        };
        match &session.phase {
            Phase::Starting(_) => {
                self.assign(role, text);
                self.first_fresh = Some(fresh);
                true
            }
            Phase::Ready { .. } => {
                self.role = role;
                self.tell(&text, cx)
            }
            _ => false,
        }
    }

    /// The agent and conversation of this chat, to bring it back later; `None` before a
    /// conversation began.
    pub(crate) fn talk(&self) -> Option<Talk> {
        let (agent, protocol, id) = self.talk_parts()?;
        Some(Talk {
            agent: agent.clone(),
            protocol,
            id: id.map(str::to_owned),
        })
    }

    /// Whether [`Self::talk`] is `kept`; without making one.
    pub(crate) fn talk_is(&self, kept: Option<&Talk>) -> bool {
        match (self.talk_parts(), kept) {
            (None, None) => true,
            (Some((agent, protocol, id)), Some(kept)) => {
                *agent == kept.agent && protocol == kept.protocol && id == kept.id.as_deref()
            }
            _ => false,
        }
    }

    fn talk_parts(&self) -> Option<(&SharedString, Protocol, Option<&str>)> {
        let session = self.session.as_ref()?;
        let launch = &session.launch;
        let id = match launch.protocol {
            Protocol::ClaudeCode => {
                let id = session.claude.conversation.as_deref()?;
                Some(id).filter(|id| claude_code::history::is_session_id(id))
            }
            Protocol::Acp => {
                let id = session.opened.as_deref()?;
                Some(id).filter(|id| session.can_load && acp::types::is_session_id(id))
            }
        };
        Some((&launch.id, launch.protocol, id))
    }

    /// Names the chat, instead of after its first message.
    pub(crate) fn name(&mut self, name: String, cx: &mut Context<Self>) {
        self.title = short_title(&name);
        cx.notify();
    }

    /// Sends `text`, or lets it wait for the turn to end. Returns whether it could.
    pub(crate) fn tell(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        self.post(text, Vec::new(), cx).is_ok()
    }

    /// How the last turn ended, once per turn.
    pub(crate) fn take_turn_end(&mut self) -> Option<TurnEnd> {
        self.turn_end.take()
    }

    /// What the agent wrote since the user's last message.
    pub(crate) fn answer(&self) -> String {
        self.timeline.answer()
    }

    /// What the user wrote in this conversation.
    pub(crate) fn asked(&self) -> String {
        self.timeline.asked()
    }

    /// The agents that can be started: id and name.
    pub(crate) fn startable(&self) -> Vec<(SharedString, SharedString)> {
        match &self.agents {
            Agents::Found(found) => (found.iter().filter(|a| a.startable()))
                .map(|a| (a.id.clone(), a.name.clone()))
                .collect(),
            _ => Vec::new(),
        }
    }

    /// The protocol of agent `id`, if it can be started.
    pub(crate) fn startable_protocol(&self, id: &str) -> Option<Protocol> {
        match &self.agents {
            Agents::Found(found) => (found.iter())
                .find(|a| a.id == id && a.startable())
                .map(|a| a.protocol),
            _ => None,
        }
    }

    /// The agent it talks to: its id.
    pub(crate) fn agent(&self) -> Option<SharedString> {
        self.session.as_ref().map(|s| s.launch.id.clone())
    }

    /// What the conversation cost so far, if the agent says it in dollars.
    pub(crate) fn dollars(&self) -> Option<f64> {
        self.session.as_ref()?.meter.as_ref()?.dollars
    }

    /// Sends the message it was started with, now that the agent is ready.
    fn send_first(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_ref().filter(|_| self.first.is_some()) else {
            return;
        };
        // Our own agent starts in the mode that changes nothing, whatever it is for.
        let mode = match self.role {
            Role::Talks => None,
            Role::Reads => Some("ask"),
            Role::Works { .. } => Some("agent"),
        };
        let mode = mode.filter(|mode| {
            let offered = |m: &SessionModeState| {
                m.current_mode_id != *mode && m.available_modes.iter().any(|m| m.id == *mode)
            };
            session.launch.id == "knurl" && session.modes.as_ref().is_some_and(offered)
        });
        let request = mode.and_then(|mode| {
            let (client, key) = (session.client()?, session.ready_id()?);
            Some((mode, client.set_mode(key, mode)))
        });
        let Some((mode, request)) = request else {
            return self.post_first(cx);
        };
        let id = session.id;
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                let Some(session) = this.session_mut(id) else {
                    return;
                };
                match result {
                    Ok(_) => {
                        if let Some(modes) = &mut session.modes {
                            modes.current_mode_id = mode.into();
                        }
                        this.post_first(cx);
                    }
                    Err(e) => {
                        this.first = None;
                        this.turn_end = Some(TurnEnd::Failed);
                        this.timeline
                            .notice(&format!("The mode could not be changed: {e}"), true);
                        this.sync(cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    fn post_first(&mut self, cx: &mut Context<Self>) {
        self.first_fresh = None;
        if let Some(text) = self.first.take()
            && !self.tell(&text, cx)
        {
            self.turn_end = Some(TurnEnd::Failed);
            cx.notify();
        }
    }

    /// Moves the focus to the message box, unless another chat is shown.
    fn focus_input(&self, window: &mut Window, cx: &mut Context<Self>) {
        if self.front {
            self.input.focus_handle(cx).focus(window, cx);
        }
    }

    /// Uses the agents `other` found.
    pub(crate) fn take_agents(&mut self, other: &Entity<Self>, cx: &mut Context<Self>) {
        let other = other.read(cx);
        if let Agents::Found(found) = &other.agents {
            self.agents = Agents::Found(found.clone());
            self.own_config = other.own_config.clone();
            self.find_recent(cx);
        }
    }

    /// Starts the agent that `other` talks to, if there is one.
    pub(crate) fn start_like(
        &mut self,
        other: &Entity<Self>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = (other.read(cx).session.as_ref()).map(|s| s.launch.id.clone());
        if let Some(id) = id {
            self.start(id, None, window, cx);
        }
    }

    /// The panel became visible: look for agents the first time.
    pub(crate) fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.agents, Agents::NotLooked) {
            self.find_agents(cx);
        }
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.ready_id().is_some())
        {
            self.input.focus_handle(cx).focus(window, cx);
        }
    }

    /// Looks for the agents again (after installing one, or a settings change).
    fn find_agents(&mut self, cx: &mut Context<Self>) {
        let task = cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let (settings, _) = settings::Settings::load();
                    let home = dirs::home_dir();
                    let exe = std::env::current_exe().ok();
                    let found = launch::resolve(
                        &settings.other,
                        home.as_deref(),
                        exe.as_deref().and_then(Path::parent),
                        jsonrpc::process::find_program,
                    );
                    (found, OwnConfig::read(&settings.other))
                })
                .await;
            this.update(cx, |this, cx| {
                let (found, own_config) = found;
                this.own_config = own_config;
                this.agents = Agents::Found(found);
                this.find_recent(cx);
                cx.notify();
            })
            .ok();
        });
        self.agents = Agents::Looking { _task: task };
        cx.notify();
    }

    /// Opens Knurl Agent's setup form, filled in from its settings.
    fn open_own_setup(&mut self, program: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let form = setup::Setup::new(program, &self.own_config, window, cx);
        let focus = form.model.focus_handle(cx);
        self.own_setup = Some(form);
        self.check_own_key(cx);
        focus.focus(window, cx);
        cx.notify();
    }

    fn close_own_setup(&mut self, cx: &mut Context<Self>) {
        // The form's inputs (the masked key's included) are dropped with it.
        self.own_setup = None;
        self._setup_task = None;
        cx.notify();
    }

    fn choose_own_provider(&mut self, id: &'static str, cx: &mut Context<Self>) {
        let Some(form) = self.own_setup.as_mut().filter(|f| !f.saving) else {
            return;
        };
        if form.provider != id {
            form.provider = id;
            form.error = None;
            self.check_own_key(cx);
            cx.notify();
        }
    }

    /// Asks the agent, in the background, whether a key is saved for the form's
    /// provider (and endpoint).
    fn check_own_key(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.own_setup.as_mut() else {
            return;
        };
        form.key_saved = None;
        let program = form.program.clone();
        let provider = form.provider;
        let base_url = form.base_url_text(cx);
        let task = cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    setup::key_saved(&program, provider, base_url.as_deref())
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(form) = this.own_setup.as_mut().filter(|f| f.provider == provider) {
                    form.key_saved = saved;
                    cx.notify();
                }
            })
            .ok();
        });
        self._setup_task = Some(task);
    }

    /// Checks the form, then saves the key (through the agent) and the settings in
    /// the background, and looks for the agents again.
    fn save_own_setup(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.own_setup.as_mut().filter(|f| !f.saving) else {
            return;
        };
        let choice = match form.checked(cx) {
            Ok(choice) => choice,
            Err(message) => {
                form.error = Some(message.into());
                cx.notify();
                return;
            }
        };
        form.error = None;
        form.saving = true;
        let program = form.program.clone();
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { setup::save(&program, choice) })
                .await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(()) => {
                        this.close_own_setup(cx);
                        this.find_agents(cx);
                    }
                    Err(message) => {
                        if let Some(form) = this.own_setup.as_mut() {
                            form.saving = false;
                            form.error = Some(message.into());
                            // A key that was refused is not kept in the input either.
                            form.forget_key(cx);
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        });
        self._setup_task = Some(task);
        cx.notify();
    }

    /// Lists the Claude Code conversations saved for this folder, off the UI thread.
    fn find_recent(&mut self, cx: &mut Context<Self>) {
        let claude = match &self.agents {
            Agents::Found(agents) => agents
                .iter()
                .find(|a| a.protocol == Protocol::ClaudeCode && a.program.is_some()),
            _ => None,
        };
        let (Some(root), Some(claude)) = (self.root.clone(), claude) else {
            self.recent.clear();
            self._recent_task = None;
            return;
        };
        let env = claude.env.clone();
        self._recent_task = Some(cx.spawn(async move |this, cx| {
            let saved = cx
                .background_spawn(async move {
                    use claude_code::history;
                    let config = history::config_dir(&env, dirs::home_dir().as_deref())?;
                    let folder = history::folder(&config, &root)?;
                    Some(history::list(&folder))
                })
                .await
                .unwrap_or_default();
            this.update(cx, |this, cx| {
                this.recent = saved
                    .into_iter()
                    .map(|s| RecentChat {
                        title: clean_title(&s.title).into(),
                        id: s.id,
                        modified: s.modified,
                    })
                    .collect();
                cx.notify();
            })
            .ok();
        }));
    }

    // ---------------------------------------------------------------- starting

    /// Starts agent `id`; `resume` continues a saved conversation: Claude Code's, or the
    /// session an ACP agent loads.
    fn start(
        &mut self,
        id: SharedString,
        resume: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.start_as(id, resume, None, window, cx);
    }

    /// [`Self::start`], for `role` if given.
    fn start_as(
        &mut self,
        id: SharedString,
        resume: Option<String>,
        role: Option<Role>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root.clone() else {
            return;
        };
        match role {
            Some(role) => self.role = role,
            // Started by hand, not for work given to it: then what it may do is asked again.
            None if self.first.is_none() => self.role = Role::Talks,
            None => {}
        }
        let Agents::Found(agents) = &self.agents else {
            return;
        };
        let Some(mut launch) = agents.iter().find(|a| a.id == id).cloned() else {
            return;
        };
        if self.role == Role::Reads && launch.protocol == Protocol::ClaudeCode {
            launch.args.push(NO_CHANGES.into());
        }
        // Only an agent that is found and fully set up is started.
        let Some(program) = launch.program.clone().filter(|_| launch.startable()) else {
            return;
        };
        let folder = self.trusted_as.clone().unwrap_or_else(|| root.clone());
        if !is_trusted(&folder, cx) {
            let panel = cx.entity().downgrade();
            let asked = folder.clone();
            self.workspace
                .update(cx, |w, cx| {
                    w.ask_trust_then(asked, true, window, cx, move |_, window, cx| {
                        if is_trusted(&folder, cx) {
                            panel
                                .update(cx, |p, cx| p.start_as(id, resume, role, window, cx))
                                .ok();
                        }
                    })
                })
                .ok();
            return;
        }

        self.timeline.clear();
        self.diff_tasks.clear();
        self.title = None;
        let resume = resume.map(|id| Resume { id, shown: false });
        self.begin(program, launch, root, resume, window, cx);
    }

    /// Starts `program` for a new session in `root`.
    fn begin(
        &mut self,
        program: PathBuf,
        launch: Launch,
        root: PathBuf,
        resume: Option<Resume>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let session_id = self.next_session;
        self.next_session += 1;
        self.model_menu = false;
        let protocol = launch.protocol;
        self.session = Some(Session {
            id: session_id,
            launch: launch.clone(),
            root: root.clone(),
            phase: Phase::Starting(format!("Starting {}…", launch.name).into()),
            live: None,
            auth_methods: Vec::new(),
            modes: None,
            meter: None,
            turn: None,
            stopping: false,
            setup: None,
            file_requests: 0,
            embedded_context: false,
            commands: Vec::new(),
            claude: claude::Claude {
                conversation: (resume.as_ref())
                    .filter(|_| protocol == Protocol::ClaudeCode)
                    .map(|r| r.id.clone()),
                ..Default::default()
            },
            can_load: false,
            loading: (resume.as_ref())
                .filter(|_| protocol == Protocol::Acp)
                .map(|r| r.id.clone()),
            opened: None,
            continues: resume.is_some(),
        });
        if protocol == Protocol::ClaudeCode {
            let task = self.start_claude(session_id, program, launch, root, resume, window, cx);
            if let Some(session) = &mut self.session {
                session.setup = Some(task);
            }
            cx.notify();
            return;
        }
        let task = cx.spawn_in(window, async move |this, cx| {
            let started = cx
                .background_spawn({
                    let root = root.clone();
                    async move {
                        let rules = Confined::new(&root)?;
                        let connection = acp::start(&program, &launch.args, &launch.env, &root)
                            .map_err(|e| {
                                format!("{} could not be started: {e}", program.display())
                            })?;
                        Ok::<_, String>((connection, rules))
                    }
                })
                .await;
            let client = this
                .update_in(cx, |this, window, cx| {
                    this.connected(session_id, started, window, cx)
                })
                .ok()
                .flatten();
            let Some(client) = client else {
                return;
            };

            let handshake = {
                let timer = cx.background_executor().timer(HANDSHAKE_TIMEOUT);
                let initialize = Box::pin(client.initialize(env!("CARGO_PKG_VERSION")));
                match futures::future::select(initialize, timer).await {
                    futures::future::Either::Left((result, _)) => result,
                    futures::future::Either::Right(_) => Err(format!(
                        "The agent did not answer within {} seconds. Is it an ACP agent?",
                        HANDSHAKE_TIMEOUT.as_secs()
                    )),
                }
            };
            let opened = this
                .update(cx, |this, cx| {
                    let session = this.session_mut(session_id)?;
                    match handshake {
                        Ok(response) => {
                            session.can_load = response.agent_capabilities.load_session;
                            session.embedded_context = response
                                .agent_capabilities
                                .prompt_capabilities
                                .embedded_context;
                            session.auth_methods = response
                                .auth_methods
                                .into_iter()
                                .take(MAX_OPTIONS)
                                .collect();
                            session.phase = Phase::Starting("Opening a conversation…".into());
                            cx.notify();
                            Some(())
                        }
                        Err(message) => {
                            this.end(session_id, message, cx);
                            None
                        }
                    }
                })
                .ok()
                .flatten();
            if opened.is_some() {
                Self::open_conversation(this, session_id, client, root, cx).await;
            }
        });
        if let Some(session) = &mut self.session {
            session.setup = Some(task);
        }
        cx.notify();
    }

    /// The program started (or not): keeps the connection and starts reading.
    fn connected(
        &mut self,
        session_id: u64,
        started: Result<(acp::Connection, Confined), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AgentClient> {
        self.session_mut(session_id)?;
        let (connection, rules) = match started {
            Ok(started) => started,
            Err(message) => {
                self.end(session_id, message, cx);
                return None;
            }
        };
        let acp::Connection {
            client,
            process,
            mut incoming,
        } = connection;
        let reader_client = client.clone();
        let reader = cx.spawn_in(window, async move |this, cx| {
            while let Some(message) = incoming.next().await {
                let Some(message) = acp::decode(message, &reader_client) else {
                    continue;
                };
                let alive = this
                    .update_in(cx, |this, window, cx| {
                        this.on_message(session_id, message, window, cx)
                    })
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        let session = self.session_mut(session_id)?;
        session.live = Some(Live {
            backend: Backend::Acp(client.clone()),
            _process: process,
            rules: Arc::new(rules),
            _reader: reader,
        });
        Some(client)
    }

    /// Starts Claude Code natively, in the default ("ask") permission mode.
    #[allow(clippy::too_many_arguments)]
    fn start_claude(
        &mut self,
        session_id: u64,
        program: PathBuf,
        launch: Launch,
        root: PathBuf,
        resume: Option<Resume>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        let mode = match self.role {
            Role::Works { freely: true } => ACCEPT_EDITS,
            _ => claude_code::MODES[0].0,
        };
        cx.spawn_in(window, async move |this, cx| {
            // What was said is shown first; Claude Code itself continues from its copy.
            let mut resume = resume;
            if let Some(Resume { id, shown: false }) = &resume {
                let saved = id.clone();
                let (found, history) = cx
                    .background_spawn({
                        let (root, env) = (root.clone(), launch.env.clone());
                        async move {
                            use claude_code::history;
                            let folder = history::config_dir(&env, dirs::home_dir().as_deref())
                                .and_then(|config| history::folder(&config, &root));
                            // Not there: Claude Code would only end, saying so.
                            let found = folder.as_ref().is_some_and(|folder| {
                                history::is_session_id(&saved)
                                    && folder.join(format!("{saved}.jsonl")).is_file()
                            });
                            let history = folder
                                .ok_or_else(|| {
                                    String::from(
                                        "Claude Code's saved conversations were not found.",
                                    )
                                })
                                .and_then(|folder| history::load(&folder, &saved, &root));
                            (found, history)
                        }
                    })
                    .await;
                let alive = this
                    .update(cx, |this, cx| match found {
                        true => this.show_history(session_id, history, cx),
                        false => this.conversation_gone(session_id, cx),
                    })
                    .is_ok_and(|alive| alive);
                if !alive {
                    return;
                }
                if !found {
                    resume = None;
                }
            }
            let resume = resume.map(|r| r.id);
            let env = launch.env.clone();
            let plugins = this
                .update(cx, |this, cx| this.plugins_for_agent(cx))
                .ok()
                .flatten();
            let started = cx
                .background_spawn({
                    let (root, program) = (root.clone(), program.clone());
                    async move {
                        let rules = Confined::new(&root)?;
                        let server = plugins.and_then(|p| crate::plugins::tool_server(&p, &root));
                        let options = claude_code::StartOptions {
                            mode,
                            server: server.as_ref().map(|server| claude_code::ToolServer {
                                name: crate::plugins::TOOL_SERVER,
                                command: &server.command,
                                args: &server.args,
                            }),
                            extra_args: &launch.args,
                            env: &launch.env,
                            resume: resume.as_deref(),
                        };
                        let connection =
                            claude_code::start(&program, &root, options).map_err(|e| {
                                format!("{} could not be started: {e}", program.display())
                            })?;
                        Ok::<_, String>((connection, rules))
                    }
                })
                .await;
            let client = this
                .update_in(cx, |this, window, cx| {
                    this.connected_claude(session_id, started, window, cx)
                })
                .ok()
                .flatten();
            let Some(client) = client else {
                return;
            };
            let handshake = {
                let timer = cx.background_executor().timer(HANDSHAKE_TIMEOUT);
                let initialize = Box::pin(client.initialize());
                match futures::future::select(initialize, timer).await {
                    futures::future::Either::Left((result, _)) => {
                        result.map_err(|e| format!("Claude Code did not start: {e}"))
                    }
                    futures::future::Either::Right(_) => Err(format!(
                        "Claude Code did not answer within {} seconds.",
                        HANDSHAKE_TIMEOUT.as_secs()
                    )),
                }
            };
            // It says nobody is signed in: made sure of, since a key can come from places
            // the handshake does not look at.
            let signed_out = match &handshake {
                Ok(catalog) if catalog.signed_out => {
                    let status = cx.background_spawn(async move {
                        claude_code::auth::signed_in(&program, &root, &env)
                    });
                    status.await == Some(false)
                }
                _ => false,
            };
            this.update_in(cx, |this, window, cx| match handshake {
                Ok(_) if signed_out => this.show_sign_in(
                    session_id,
                    "Use your Claude subscription or a Console account.",
                    cx,
                ),
                Ok(catalog) => this.claude_ready(session_id, client, catalog, window, cx),
                Err(message) => this.end(session_id, message, cx),
            })
            .ok();
        })
    }

    /// Claude Code started (or not): keeps the connection and starts reading.
    fn connected_claude(
        &mut self,
        session_id: u64,
        started: Result<(claude_code::Connection, Confined), String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<ClaudeClient> {
        self.session_mut(session_id)?;
        let (connection, rules) = match started {
            Ok(started) => started,
            Err(message) => {
                self.end(session_id, message, cx);
                return None;
            }
        };
        let claude_code::Connection {
            client,
            process,
            mut events,
        } = connection;
        let reader = cx.spawn_in(window, async move |this, cx| {
            while let Some(event) = events.next().await {
                let alive = this
                    .update(cx, |this, cx| this.on_claude_event(session_id, event, cx))
                    .is_ok();
                if !alive {
                    break;
                }
            }
        });
        let session = self.session_mut(session_id)?;
        session.live = Some(Live {
            backend: Backend::Claude(client.clone()),
            _process: process,
            rules: Arc::new(rules),
            _reader: reader,
        });
        Some(client)
    }

    /// The plugins whose tools the agent of this chat is offered. Our own finds them itself.
    fn plugins_for_agent(&self, cx: &App) -> Option<Arc<[::plugins::Plugin]>> {
        (self.session.as_ref()).filter(|session| session.launch.id != "knurl")?;
        Some(Extensions::global(cx)?.read(cx).plugins())
    }

    /// Opens a conversation (`session/new`), or loads the earlier one asked for
    /// (`session/load`); or asks the user to sign in.
    async fn open_conversation(
        this: WeakEntity<Self>,
        session_id: u64,
        client: AgentClient,
        root: PathBuf,
        cx: &mut gpui::AsyncWindowContext,
    ) {
        let plugins = this
            .update(cx, |this, cx| this.plugins_for_agent(cx))
            .ok()
            .flatten();
        let servers = cx.background_spawn({
            let root = root.clone();
            async move {
                let server = crate::plugins::tool_server(&plugins?, &root)?;
                let name = crate::plugins::TOOL_SERVER;
                Some(acp::types::stdio_server(
                    name,
                    &server.command,
                    &server.args,
                ))
            }
        });
        let servers: Vec<Value> = servers.await.into_iter().collect();
        // The earlier conversation, if one is to be loaded and the agent can.
        let load = this
            .update(cx, |this, cx| this.load_wanted(session_id, cx))
            .ok()
            .flatten();
        if let Some(load) = load {
            let result = client.load_session(&load, &root, servers.clone()).await;
            let loaded = this
                .update_in(cx, |this, window, cx| {
                    this.loaded(session_id, load, result, window, cx)
                })
                .unwrap_or(true);
            if loaded {
                return;
            }
        }
        let result = client.new_session(&root, servers).await;
        this.update_in(cx, |this, window, cx| {
            let Some(session) = this.session_mut(session_id) else {
                return;
            };
            match result {
                Ok(response) => {
                    session.opened = Some(response.session_id.clone());
                    session.phase = Phase::Ready {
                        session_id: response.session_id,
                    };
                    session.meter = None;
                    session.modes = response.modes.map(|mut m| {
                        m.available_modes.truncate(MAX_OPTIONS);
                        m
                    });
                    this.focus_input(window, cx);
                    this.send_first(cx);
                }
                Err(RpcError::Server(e)) if e.code == acp::connection::AUTH_REQUIRED => {
                    session.phase = Phase::SignIn(clean_title(&e.message).into());
                }
                Err(e) => {
                    let message = format!("The agent could not open a conversation: {e}");
                    this.end(session_id, message, cx);
                }
            }
            cx.notify();
        })
        .ok();
    }

    /// The session to load in place of a new one, if the agent can. If it can't, that is
    /// said, and a new one is opened.
    fn load_wanted(&mut self, session_id: u64, cx: &mut Context<Self>) -> Option<String> {
        let session = self.session_mut(session_id)?;
        let load = session.loading.clone()?;
        if session.can_load {
            session.phase = Phase::Starting("Opening the earlier conversation…".into());
            cx.notify();
            return Some(load);
        }
        session.loading = None;
        let name = session.launch.name.clone();
        self.fresh_conversation(
            &format!("{name} can't continue an earlier conversation, so this is a new one."),
            cx,
        );
        None
    }

    /// The earlier session was loaded, or not. Returns whether it is done with: loaded,
    /// gone, or waiting for a sign-in. Else a new one is to be opened.
    fn loaded(
        &mut self,
        session_id: u64,
        load: String,
        result: Result<acp::types::LoadSessionResponse, RpcError>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(session) = self.session_mut(session_id) else {
            return true;
        };
        match result {
            Ok(response) => {
                session.loading = None;
                session.opened = Some(load.clone());
                session.phase = Phase::Ready { session_id: load };
                session.modes = response.modes.map(|mut m| {
                    m.available_modes.truncate(MAX_OPTIONS);
                    m
                });
                self.first_fresh = None;
                self.focus_input(window, cx);
                self.send_first(cx);
                cx.notify();
                true
            }
            // Loaded once signed in.
            Err(RpcError::Server(e)) if e.code == acp::connection::AUTH_REQUIRED => {
                session.phase = Phase::SignIn(clean_title(&e.message).into());
                cx.notify();
                true
            }
            Err(e) => {
                session.loading = None;
                self.fresh_conversation(
                    &format!(
                        "The earlier conversation could not be opened ({e}), so this is a new one."
                    ),
                    cx,
                );
                false
            }
        }
    }

    /// An earlier conversation was to be continued, and a new one begins: says so, and
    /// what was to be sent to it is replaced by what a new one needs.
    fn fresh_conversation(&mut self, why: &str, cx: &mut Context<Self>) {
        if let Some(session) = &mut self.session {
            session.continues = false;
        }
        // What was shown of the earlier one is not this conversation.
        self.timeline.clear();
        self.diff_tasks.clear();
        self.timeline.notice(why, true);
        if self.first.is_some() {
            self.first = self.first_fresh.take();
        }
        self.first_fresh = None;
        self.sync(cx);
    }

    fn sign_in(&mut self, method_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        let (Some(client), id, root) =
            (session.client().cloned(), session.id, session.root.clone())
        else {
            return;
        };
        session.phase = Phase::Starting("Signing in…".into());
        session.setup = Some(cx.spawn_in(window, async move |this, cx| {
            let result = client.authenticate(&method_id).await;
            match result {
                Ok(_) => Self::open_conversation(this, id, client, root, cx).await,
                Err(e) => {
                    this.update(cx, |this, cx| {
                        if let Some(session) = this.session_mut(id) {
                            session.phase =
                                Phase::SignIn(format!("Signing in did not work: {e}").into());
                            cx.notify();
                        }
                    })
                    .ok();
                }
            }
        }));
        cx.notify();
    }

    /// Opens the conversation again (after signing in outside the editor).
    fn retry_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_claude() {
            return self.restart_claude(window, cx);
        }
        let Some(session) = &mut self.session else {
            return;
        };
        let (Some(client), id, root) =
            (session.client().cloned(), session.id, session.root.clone())
        else {
            return;
        };
        session.phase = Phase::Starting("Opening a conversation…".into());
        session.setup = Some(cx.spawn_in(window, async move |this, cx| {
            Self::open_conversation(this, id, client, root, cx).await
        }));
        cx.notify();
    }

    /// A new conversation with the same agent. An ACP agent keeps running and opens
    /// another session; Claude Code is started again.
    fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(session) = &self.session
            && session.launch.protocol == Protocol::ClaudeCode
        {
            let id = session.launch.id.clone();
            self.leave(cx);
            self.start(id, None, window, cx);
            return;
        }
        self.stop_turn(cx);
        if let Some(session) = &mut self.session {
            session.turn = None;
            session.stopping = false;
            // A new one, not the earlier one that waited for a sign-in.
            session.loading = None;
            session.continues = false;
        }
        self.timeline.clear();
        self.title = None;
        self.sync(cx);
        self.retry_open(window, cx);
    }

    /// Back to the list of agents; the agent's program is stopped.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        self.session = None;
        self.title = None;
        self.timeline.clear();
        self.diff_tasks.clear();
        // The conversation just left is now among the saved ones.
        self.find_recent(cx);
        self.sync(cx);
    }

    fn session_mut(&mut self, id: u64) -> Option<&mut Session> {
        self.session.as_mut().filter(|s| s.id == id)
    }

    /// Ends the session with `message`; the program is stopped.
    fn end(&mut self, session_id: u64, message: impl Into<String>, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(session_id) else {
            return;
        };
        let message: String = message.into();
        session.phase = Phase::Ended(clean_title(&message).into());
        session.live = None;
        let working = session.turn.take().is_some();
        session.setup = None;
        session.stopping = false;
        session.file_requests = 0;
        if working {
            self.turn_end = Some(TurnEnd::Failed);
        }
        self.timeline.cancel_permissions();
        self.sync(cx);
    }

    // ---------------------------------------------------------------- the agent's messages

    fn on_message(
        &mut self,
        session_id: u64,
        message: AgentMessage,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_mut(session_id) else {
            return;
        };
        let Some(client) = session.client().cloned() else {
            return;
        };
        let current = session.ready_id().map(str::to_owned);
        let is_current = |id: &str| current.as_deref() == Some(id);
        match message {
            AgentMessage::Update(notification) => {
                // An earlier session being loaded tells its conversation first.
                let loading = session.loading.as_deref() == Some(&notification.session_id)
                    && session.ready_id().is_none();
                if !is_current(&notification.session_id) && !loading {
                    return;
                }
                match notification.update {
                    SessionUpdate::CurrentModeUpdate { current_mode_id } => {
                        if let Some(modes) = &mut session.modes {
                            modes.current_mode_id = current_mode_id;
                        }
                        cx.notify();
                    }
                    SessionUpdate::UsageUpdate { used, size, cost } => {
                        session.meter = meter::Meter::new(used, size, cost.as_ref());
                        cx.notify();
                    }
                    SessionUpdate::AvailableCommandsUpdate { available_commands } => {
                        session.commands =
                            commands::listed(available_commands.into_iter().map(|c| Command {
                                name: c.name,
                                description: c.description,
                                hint: String::new(),
                            }));
                        cx.notify();
                    }
                    update => {
                        self.timeline.apply(update);
                        self.sync(cx);
                    }
                }
            }
            AgentMessage::RequestPermission { id, params } => {
                if !is_current(&params.session_id) || params.options.is_empty() {
                    let _ = client.answer_permission(id, PermissionOutcome::Cancelled);
                    return;
                }
                self.decide_permission(session_id, id, params.tool_call, params.options, cx);
            }
            AgentMessage::ReadTextFile { id, params } => {
                if !is_current(&params.session_id) {
                    let _ = client.answer_read(id, Err(wrong_session()));
                    return;
                }
                let Some(rules) = self.begin_file_request(session_id) else {
                    let _ = client.answer_read(id, Err(busy()));
                    return;
                };
                let read = self.workspace.update(cx, |w, cx| {
                    w.agent_read(rules, params.path, params.line, params.limit, window, cx)
                });
                let Ok(read) = read else {
                    let _ = client.answer_read(id, Err(busy()));
                    return;
                };
                cx.spawn(async move |this, cx| {
                    let result = read.await;
                    let _ = client.answer_read(id, result);
                    this.update(cx, |this, _| this.end_file_request(session_id))
                        .ok();
                })
                .detach();
            }
            AgentMessage::WriteTextFile { id, params } => {
                if !is_current(&params.session_id) {
                    let _ = client.answer_write(id, Err(wrong_session()));
                    return;
                }
                if self.role == Role::Reads {
                    let refused = ResponseError::new(-32603, "this agent may not change files");
                    let _ = client.answer_write(id, Err(refused));
                    return;
                }
                let Some(rules) = self.begin_file_request(session_id) else {
                    let _ = client.answer_write(id, Err(busy()));
                    return;
                };
                let write = self.workspace.update(cx, |w, cx| {
                    w.agent_write(rules, params.path, params.content, window, cx)
                });
                let Ok(write) = write else {
                    let _ = client.answer_write(id, Err(busy()));
                    return;
                };
                cx.spawn(async move |this, cx| {
                    let result = write.await;
                    let _ = client.answer_write(id, result);
                    this.update(cx, |this, _| this.end_file_request(session_id))
                        .ok();
                })
                .detach();
            }
            AgentMessage::Closed { error } => self.closed(session_id, error, cx),
        }
    }

    /// The agent's program exited or its connection broke.
    fn closed(&mut self, session_id: u64, error: Option<String>, cx: &mut Context<Self>) {
        let Some(session) = self.session_mut(session_id) else {
            return;
        };
        let stderr = session
            .live
            .as_ref()
            .and_then(|l| l._process.stderr.last_line());
        let message = match (error, stderr) {
            (Some(e), _) => format!("The agent stopped: {e}"),
            (None, Some(line)) if !line.trim().is_empty() => {
                format!("The agent stopped. Its last message: {line}")
            }
            _ => "The agent stopped.".into(),
        };
        self.end(session_id, message, cx);
    }

    /// Answers a permission prompt where the chat's role already says it; asks the user
    /// otherwise.
    fn decide_permission(
        &mut self,
        session_id: u64,
        id: Value,
        tool_call: ToolCallUpdate,
        options: Vec<PermissionOption>,
        cx: &mut Context<Self>,
    ) {
        let known = self.timeline.tool_call(&tool_call.tool_call_id);
        let kind = tool_call.kind.or(known.map(|call| call.kind));
        let choice = |kind: PermissionOptionKind| {
            (options.iter().find(|o| o.kind == kind)).map(|o| PermissionOutcome::Selected {
                option_id: o.option_id.clone(),
            })
        };
        let Some(session) = self.session.as_ref() else {
            return;
        };
        let (backend, rules) = match &session.live {
            Some(live) => (live.backend.clone(), live.rules.clone()),
            None => return,
        };
        match self.role.answers(kind) {
            Some(OwnAnswer::Refuse) => {
                let refused = choice(PermissionOptionKind::RejectOnce)
                    .unwrap_or(PermissionOutcome::Cancelled);
                backend.answer_permission(id, refused);
                self.timeline
                    .notice("A change was refused: this agent only looks.", false);
                self.sync(cx);
            }
            Some(OwnAnswer::AllowInCopy) => {
                let paths = touched(&tool_call, known);
                let Some(allowed) =
                    choice(PermissionOptionKind::AllowOnce).filter(|_| !paths.is_empty())
                else {
                    return self.ask_permission(id, tool_call, options, cx);
                };
                let own = cx.background_spawn(async move {
                    paths.iter().all(|path| may_edit_freely(&rules, path))
                });
                cx.spawn(async move |this, cx| {
                    let own = own.await;
                    this.update(cx, |this, cx| {
                        // Stopped or ended meanwhile: nobody waits for an answer.
                        let waits = (this.session_mut(session_id))
                            .is_some_and(|s| s.turn.is_some() && !s.stopping);
                        if !waits {
                            backend.answer_permission(id, PermissionOutcome::Cancelled);
                        } else if own {
                            backend.answer_permission(id, allowed);
                            this.timeline.update_tool(tool_call);
                            this.sync(cx);
                        } else {
                            this.ask_permission(id, tool_call, options, cx);
                        }
                    })
                    .ok();
                })
                .detach();
            }
            None => self.ask_permission(id, tool_call, options, cx),
        }
    }

    /// Shows a permission prompt (the tool call it is about is shown open above it).
    fn ask_permission(
        &mut self,
        id: Value,
        tool_call: ToolCallUpdate,
        options: Vec<PermissionOption>,
        cx: &mut Context<Self>,
    ) {
        let tool_id = tool_call.tool_call_id.clone();
        let given = tool_call.title.clone();
        self.timeline.update_tool(tool_call);
        self.timeline.expand_tool(&tool_id);
        let title = given
            .as_deref()
            .or_else(|| self.timeline.tool_title(&tool_id))
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("The agent asks to use a tool.");
        let (title, whole) = question_text(title);
        if !whole {
            self.timeline.notice(
                "The next question is too long to show whole, so it can't be allowed here.",
                true,
            );
        }
        let options = options
            .into_iter()
            .filter(|o| whole || !o.kind.allows())
            .take(MAX_OPTIONS)
            .map(|mut o| {
                o.name = clean_title(&o.name);
                o
            })
            .collect();
        self.timeline.push(Entry::Permission(Permission {
            id,
            title: title.into(),
            options,
            answer: None,
        }));
        self.list.set_follow_mode(gpui::FollowMode::Tail);
        self.sync(cx);
        // The user must see the question to answer it.
        self.workspace
            .update(cx, |w, cx| w.show_agent_panel(cx))
            .ok();
    }

    /// The Claude Code conversation to resume is not there: a new one is begun, and that is
    /// said. Returns whether the session is still the one shown.
    fn conversation_gone(&mut self, session_id: u64, cx: &mut Context<Self>) -> bool {
        let Some(session) = self.session_mut(session_id) else {
            return false;
        };
        session.claude.conversation = None;
        self.fresh_conversation(
            "The earlier conversation was not found among Claude Code's, so this is a new one.",
            cx,
        );
        true
    }

    /// Shows a saved conversation before it is resumed. Returns whether the session
    /// is still the one shown.
    fn show_history(
        &mut self,
        session_id: u64,
        history: Result<claude_code::history::History, String>,
        cx: &mut Context<Self>,
    ) -> bool {
        use claude_code::history::Past;
        if self.session_mut(session_id).is_none() {
            return false;
        }
        match history {
            Ok(history) => {
                if history.cut {
                    self.timeline.notice(
                        "Earlier messages of this conversation are not shown.",
                        false,
                    );
                }
                for item in history.items {
                    match item {
                        Past::User { text, attached } => {
                            let attached = attached
                                .into_iter()
                                .map(|a| attach::Attached {
                                    label: clean_title(&a.label).into(),
                                    selection: a.selection,
                                })
                                .collect();
                            if self.title.is_none() {
                                self.title = short_title(&text);
                            }
                            self.timeline.push(Entry::User(Text::new(&text), attached));
                        }
                        Past::Event(claude_code::Event::Update(update)) => {
                            self.timeline.apply(update)
                        }
                        Past::Event(claude_code::Event::Notice { text, error }) => {
                            self.timeline.notice(&text, error)
                        }
                        Past::Event(_) => {}
                    }
                }
            }
            Err(message) => self.timeline.notice(
                &format!("The earlier messages could not be shown: {message}"),
                true,
            ),
        }
        self.sync(cx);
        true
    }

    fn on_claude_event(
        &mut self,
        session_id: u64,
        event: claude_code::Event,
        cx: &mut Context<Self>,
    ) {
        use claude_code::Event;
        let Some(session) = self.session_mut(session_id) else {
            return;
        };
        match event {
            Event::Started {
                session_id: conversation,
                permission_mode,
                ..
            } => {
                if claude_code::history::is_session_id(&conversation) {
                    session.claude.conversation = Some(conversation);
                }
                if let Some(mode) = permission_mode {
                    self.mode_changed(mode, cx);
                }
            }
            Event::Update(SessionUpdate::UsageUpdate { used, size, cost }) => {
                session.meter = meter::Meter::new(used, size, cost.as_ref());
                cx.notify();
            }
            Event::Update(update) => {
                self.timeline.apply(update);
                self.sync(cx);
            }
            Event::Questions { id, questions } => self.ask_questions(id, questions, cx),
            Event::ModeChanged(mode) => self.mode_changed(mode, cx),
            Event::Permission {
                id,
                tool_call,
                options,
            } => self.ask_permission(Value::String(id), tool_call, options, cx),
            Event::PermissionCancelled(id) => {
                self.timeline.cancel_permission(&Value::String(id));
                self.sync(cx);
            }
            Event::Notice { text, error } => {
                self.timeline.notice(&text, error);
                self.sync(cx);
            }
            Event::TurnEnded(end) => self.claude_turn_ended(session_id, end, cx),
            Event::Closed { error } => self.closed(session_id, error, cx),
        }
    }

    /// The agent switched modes (or reports the one it is in). Before the handshake
    /// ends only the mode is kept; the list is filled in then.
    fn mode_changed(&mut self, mode: String, cx: &mut Context<Self>) {
        let Some(session) = self.session.as_mut() else {
            return;
        };
        let ready = session.ready_id().is_some();
        let modes = session.modes.get_or_insert_with(|| SessionModeState {
            current_mode_id: String::new(),
            available_modes: Vec::new(),
        });
        if ready
            && !modes.available_modes.iter().any(|m| m.id == mode)
            && modes.available_modes.len() < MAX_OPTIONS
        {
            // A mode the user chose in their own settings: shown as it is.
            modes.available_modes.push(SessionMode {
                name: clean_title(claude_code::mode_name(&mode)),
                id: mode.clone(),
                description: None,
            });
        }
        modes.current_mode_id = mode;
        cx.notify();
    }

    fn claude_turn_ended(
        &mut self,
        session_id: u64,
        end: claude_code::TurnEnd,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_mut(session_id) else {
            return;
        };
        let stopped = session.stopping;
        session.turn = None;
        session.stopping = false;
        self.turn_end = Some(match (stopped, &end.error) {
            (true, _) => TurnEnd::Stopped,
            (false, Some(_)) => TurnEnd::Failed,
            (false, None) => how_it_ended(end.stop_reason),
        });
        if stopped {
            self.timeline.notice("Stopped.", false);
        } else if let Some(error) = end.error {
            self.timeline.notice(&format!("Claude Code: {error}"), true);
            if error.contains("/login") {
                return self.show_sign_in(session_id, "Sign in, then send your message again.", cx);
            }
        } else if let Some((text, error)) = stop_notice(end.stop_reason) {
            self.timeline.notice(text, error);
        }
        self.sync(cx);
        self.send_queued(cx);
    }

    fn begin_file_request(&mut self, session_id: u64) -> Option<Arc<Confined>> {
        let session = self.session_mut(session_id)?;
        if session.file_requests >= MAX_FILE_REQUESTS {
            return None;
        }
        let rules = session.live.as_ref()?.rules.clone();
        session.file_requests += 1;
        Some(rules)
    }

    fn end_file_request(&mut self, session_id: u64) {
        if let Some(session) = self.session_mut(session_id) {
            session.file_requests = session.file_requests.saturating_sub(1);
        }
    }

    // ---------------------------------------------------------------- the user's actions

    fn send(&mut self, _: &Send, window: &mut Window, cx: &mut Context<Self>) {
        // In the list of commands, Enter takes the chosen one; one that takes something
        // more waits for it to be typed.
        if let Some(command) = self.chosen_command(cx) {
            let written = format!("/{}", command.name);
            let complete = command.hint.is_empty() || self.input.read(cx).text() == written;
            if !complete {
                return self.complete_command(window, cx);
            }
            self.input
                .update(cx, |e, cx| e.set_text(&written, window, cx));
            self.commands_closed = true;
        }
        let text = self.input.read(cx).text();
        let text = text.trim();
        if self.is_claude()
            && self
                .session
                .as_ref()
                .is_some_and(|s| s.ready_id().is_some())
            && let Some(command) = commands::local(text)
        {
            self.input.update(cx, |e, cx| e.set_text("", window, cx));
            return self.run_local(command, window, cx);
        }
        let attachments = std::mem::take(&mut self.attachments);
        match self.post(text, attachments, cx) {
            Ok(()) => self.input.update(cx, |e, cx| e.set_text("", window, cx)),
            Err(attachments) => self.attachments = attachments,
        }
    }

    /// The slash commands that fit what is typed, while their list is shown.
    fn shown_commands(&self, cx: &App) -> Vec<&Command> {
        let Some(session) = self
            .session
            .as_ref()
            .filter(|s| s.ready_id().is_some() && !self.commands_closed)
        else {
            return Vec::new();
        };
        let input = self.input.read(cx);
        // Most text is not a command: decided from its first character and length.
        if input.rope().len_chars() > 200 || input.rope().get_char(0) != Some('/') {
            return Vec::new();
        }
        commands::matching(&input.text(), &session.commands)
    }

    fn chosen_command(&self, cx: &App) -> Option<Command> {
        let shown = self.shown_commands(cx);
        shown
            .get(self.command_index.min(shown.len().checked_sub(1)?))
            .map(|c| (*c).clone())
    }

    /// Writes the chosen command's name, ready for what follows it. Returns to typing.
    fn complete_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = self.chosen_command(cx) {
            let text = format!("/{} ", command.name);
            self.input.update(cx, |e, cx| e.set_text(&text, window, cx));
        }
    }

    /// Moves through the list of commands, if it is shown.
    fn move_command(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let count = self.shown_commands(cx).len();
        if count == 0 {
            return false;
        }
        let current = self.command_index.min(count - 1);
        self.command_index = match down {
            true => (current + 1) % count,
            false => (current + count - 1) % count,
        };
        cx.notify();
        true
    }

    /// Escape: closes the list that is open, if any.
    fn dismiss(&mut self, _: &Dismiss, _: &mut Window, cx: &mut Context<Self>) {
        if self.model_menu {
            self.model_menu = false;
        } else if !self.shown_commands(cx).is_empty() {
            self.commands_closed = true;
        } else {
            return cx.propagate();
        }
        cx.notify();
    }

    /// Keeps a message for when the turn ends, after any already waiting.
    fn queue(
        &mut self,
        text: &str,
        attachments: Vec<Attachment>,
        cx: &mut Context<Self>,
    ) -> Result<(), Vec<Attachment>> {
        let (waiting, attached) = self.queued.get_or_insert_default();
        let size = waiting.len()
            + text.len()
            + attached
                .iter()
                .chain(&attachments)
                .map(Attachment::size)
                .sum::<usize>();
        if size > MAX_PROMPT || attached.len() + attachments.len() > MAX_ATTACHMENTS {
            self.timeline.notice(
                "Too much is waiting to be sent. Send this when the agent has finished.",
                true,
            );
            self.sync(cx);
            return Err(attachments);
        }
        if !waiting.is_empty() {
            waiting.push_str("\n\n");
        }
        waiting.push_str(text);
        attached.extend(attachments);
        cx.notify();
        Ok(())
    }

    fn send_queued(&mut self, cx: &mut Context<Self>) {
        let Some((text, attachments)) = self.queued.take() else {
            return;
        };
        if let Err(attachments) = self.post(&text, attachments, cx) {
            // The agent ended: it stays there to be taken back.
            self.queued = Some((text, attachments));
        }
        cx.notify();
    }

    /// Takes the waiting message back into the message box.
    fn unqueue(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mut text, attachments)) = self.queued.take() else {
            return;
        };
        let draft = self.input.read(cx).text();
        if !draft.trim().is_empty() {
            text.push_str("\n\n");
            text.push_str(&draft);
        }
        self.input.update(cx, |e, cx| e.set_text(&text, window, cx));
        self.attachments.splice(0..0, attachments);
        self.attachments.truncate(MAX_ATTACHMENTS);
        self.input.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Sends a message. When it cannot be sent, the attachments come back.
    fn post(
        &mut self,
        text: &str,
        attachments: Vec<Attachment>,
        cx: &mut Context<Self>,
    ) -> Result<(), Vec<Attachment>> {
        let Some(session) = &mut self.session else {
            return Err(attachments);
        };
        let (Some(session_key), Some(backend)) = (
            session.ready_id().map(str::to_owned),
            session.backend().cloned(),
        ) else {
            return Err(attachments);
        };
        if text.is_empty() {
            return Err(attachments);
        }
        let takes_images = matches!(backend, Backend::Claude(_));
        if !takes_images && attachments.iter().any(Attachment::is_image) {
            self.timeline
                .notice("This agent does not take images from the editor.", true);
            self.sync(cx);
            return Err(attachments);
        }
        let size = text.len() + attachments.iter().map(Attachment::size).sum::<usize>();
        if size > MAX_PROMPT {
            self.timeline.notice(
                &format!(
                    "The message and what is attached are too long to send ({} KB; at most {} KB).",
                    size / 1024,
                    MAX_PROMPT / 1024
                ),
                true,
            );
            self.sync(cx);
            return Err(attachments);
        }
        if session.turn.is_some() {
            // Claude waits for an answer: this is one, unless something is attached.
            if attachments.is_empty() && self.write_answer(text, cx) {
                return Ok(());
            }
            return self.queue(text, attachments, cx);
        }
        let id = session.id;
        let embedded = session.embedded_context;
        match backend {
            Backend::Acp(client) => {
                let blocks = std::iter::once(ContentBlock::text(text))
                    .chain(attachments.iter().map(|a| a.content_block(embedded)))
                    .collect();
                let request = client.prompt(&session_key, blocks);
                session.turn = Some(cx.spawn(async move |this, cx| {
                    let result = request.await;
                    this.update(cx, |this, cx| this.turn_ended(id, result, cx))
                        .ok();
                }));
            }
            Backend::Claude(client) => {
                // The turn's end arrives as an event, in order with its answer.
                let parts: Vec<Part> = std::iter::once(Part::Text(text.to_owned()))
                    .chain(attachments.iter().map(Attachment::part))
                    .collect();
                if let Err(e) = client.prompt(&parts) {
                    self.timeline
                        .notice(&format!("The message could not be sent: {e}"), true);
                    self.sync(cx);
                    return Err(attachments);
                }
                session.turn = Some(Task::ready(()));
            }
        }
        if self.title.is_none() {
            self.title = short_title(text);
        }
        let attached = attachments.into_iter().map(|a| a.attached()).collect();
        self.timeline.push(Entry::User(Text::new(text), attached));
        self.list.set_follow_mode(gpui::FollowMode::Tail);
        self.sync(cx);
        Ok(())
    }

    /// Whether the agent can say what takes up its context: our own and Claude Code can.
    fn can_inspect_context(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.turn.is_none() && s.commands.iter().any(|c| c.name == "context"))
    }

    /// Asks our agent what takes up its context, leaving the message being written, and
    /// what is attached to it, as they are.
    fn inspect_context(&mut self, cx: &mut Context<Self>) {
        if !self.can_inspect_context() {
            return;
        }
        // It cannot fail for its size, and the session was just checked.
        let _ = self.post("/context", Vec::new(), cx);
    }

    fn turn_ended(
        &mut self,
        session_id: u64,
        result: Result<acp::types::PromptResponse, RpcError>,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_mut(session_id) else {
            return;
        };
        session.turn = None;
        session.stopping = false;
        self.turn_end = Some(match &result {
            Ok(response) => how_it_ended(response.stop_reason),
            Err(_) => TurnEnd::Failed,
        });
        let notice = match result {
            Ok(response) => stop_notice(response.stop_reason),
            // The reader reports a closed connection.
            Err(RpcError::Closed) => None,
            Err(e) => {
                self.timeline
                    .notice(&format!("The agent reported an error: {e}"), true);
                None
            }
        };
        if let Some((text, error)) = notice {
            self.timeline.notice(text, error);
        }
        self.sync(cx);
        self.send_queued(cx);
    }

    fn stop(&mut self, _: &Stop, _: &mut Window, cx: &mut Context<Self>) {
        self.stop_turn(cx);
    }

    /// Asks the agent to stop the turn; waiting permission prompts are answered as
    /// cancelled. The turn ends when the agent answers.
    pub(crate) fn stop_turn(&mut self, cx: &mut Context<Self>) {
        // Not even begun: then it doesn't.
        self.first_fresh = None;
        if self.first.take().is_some() {
            self.turn_end = Some(TurnEnd::Stopped);
            cx.notify();
        }
        let Some(session) = &mut self.session else {
            return;
        };
        let (Some(key), Some(backend)) = (
            session.ready_id().map(str::to_owned),
            session.backend().cloned(),
        ) else {
            return;
        };
        if session.turn.is_none() || session.stopping {
            return;
        }
        session.stopping = true;
        match &backend {
            Backend::Acp(client) => {
                let _ = client.cancel(&key);
            }
            Backend::Claude(client) => {
                // The turn then ends with its usual result; a failure means the
                // program is gone, which the reader reports.
                let interrupt = client.interrupt();
                cx.background_spawn(async move {
                    let _ = interrupt.await;
                })
                .detach();
            }
        }
        for id in self.timeline.cancel_permissions() {
            backend.answer_permission(id, PermissionOutcome::Cancelled);
        }
        self.sync(cx);
    }

    fn answer_permission(
        &mut self,
        index: usize,
        option: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(backend) = self.session.as_ref().and_then(Session::backend).cloned() else {
            return;
        };
        let Some(Entry::Permission(p)) = self.timeline.entry_mut(index) else {
            return;
        };
        if p.answer.is_some() {
            return;
        }
        let Some(chosen) = p.options.get(option) else {
            return;
        };
        p.answer = Some(chosen.name.clone().into());
        let outcome = PermissionOutcome::Selected {
            option_id: chosen.option_id.clone(),
        };
        let switched = backend.answer_permission(p.id.clone(), outcome);
        if let Some(mode) = switched {
            self.mode_changed(mode, cx);
        }
        // Back to writing: the click took the focus.
        self.input.focus_handle(cx).focus(window, cx);
        self.sync(cx);
    }

    fn set_mode(&mut self, mode_id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        let (Some(key), Some(backend)) = (
            session.ready_id().map(str::to_owned),
            session.backend().cloned(),
        ) else {
            return;
        };
        let id = session.id;
        let request: futures::future::BoxFuture<'static, Result<Value, RpcError>> = match backend {
            Backend::Acp(client) => Box::pin(client.set_mode(&key, &mode_id)),
            Backend::Claude(client) => Box::pin(client.set_permission_mode(&mode_id)),
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                match result {
                    Ok(_) => {
                        if let Some(modes) = this.session_mut(id).and_then(|s| s.modes.as_mut()) {
                            modes.current_mode_id = mode_id;
                        }
                    }
                    Err(e) => {
                        this.timeline
                            .notice(&format!("The mode could not be changed: {e}"), true);
                        this.sync(cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn toggle_expanded(&mut self, index: usize, cx: &mut Context<Self>) {
        match self.timeline.entry_mut(index) {
            Some(Entry::Thought { expanded, .. }) => *expanded = !*expanded,
            Some(Entry::Tool(tool)) => tool.expanded = !tool.expanded,
            _ => return,
        }
        self.sync(cx);
    }

    /// Opens a file the agent named, if it is inside the folder. `line` is 1-based.
    fn open_location(
        &mut self,
        path: PathBuf,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &self.session else {
            return;
        };
        // After the agent stopped, its answers' links still open, under the same rules.
        let rules = session.live.as_ref().map(|l| l.rules.clone());
        let root = session.root.clone();
        let workspace = self.workspace.clone();
        cx.spawn_in(window, async move |_, cx| {
            let input = path.to_string_lossy().into_owned();
            let resolved = cx
                .background_spawn(async move {
                    let rules = match rules {
                        Some(rules) => rules,
                        None => Arc::new(Confined::new(&root)?),
                    };
                    rules.resolve(&input)
                })
                .await;
            workspace
                .update_in(cx, |w, window, cx| match resolved {
                    Ok(path) => w.open_path_at(&path, line, window, cx),
                    Err(e) => w.notify_message(e, cx),
                })
                .ok();
        })
        .detach();
    }

    /// Adds a file or selection to the next message. Attaching the same thing again
    /// does nothing; past [`MAX_ATTACHMENTS`] the user is told.
    pub(crate) fn attach(
        &mut self,
        attachment: Attachment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if !self.attachments.iter().any(|a| a.same_as(&attachment)) {
            if self.attachments.len() >= MAX_ATTACHMENTS {
                return Err(format!(
                    "At most {MAX_ATTACHMENTS} files, selections and images can go with one message."
                ));
            }
            self.attachments.push(attachment);
        }
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.ready_id().is_some())
        {
            self.input.focus_handle(cx).focus(window, cx);
        }
        cx.notify();
        Ok(())
    }

    /// Attaches the image on the clipboard, if there is one and no text beside it.
    fn paste_image(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else {
            return false;
        };
        if item.text().is_some_and(|t| !t.is_empty()) {
            return false;
        }
        let image = item.into_entries().find_map(|entry| match entry {
            gpui::ClipboardEntry::Image(image) => Some(image),
            _ => None,
        });
        let Some(image) = image else {
            return false;
        };
        if !self.is_claude() {
            self.timeline
                .notice("This agent does not take images from the editor.", true);
            self.sync(cx);
            return true;
        }
        let prepared = cx.background_spawn(async move { attach::prepare_image(&image) });
        cx.spawn_in(window, async move |this, cx| {
            let prepared = prepared.await;
            this.update_in(cx, |this, window, cx| {
                let result = prepared.and_then(|image| this.attach(image, window, cx));
                if let Err(message) = result {
                    this.timeline.notice(&message, true);
                    this.sync(cx);
                }
            })
            .ok();
        })
        .detach();
        true
    }

    fn remove_attachment(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.attachments.len() {
            self.attachments.remove(index);
            cx.notify();
        }
    }

    fn copy(&self, index: usize, cx: &mut Context<Self>) {
        if let Some(Entry::Agent(text) | Entry::User(text, _)) = self.timeline.entries().get(index)
        {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text.as_str().to_owned()));
        }
    }

    /// Brings the list up to date with the timeline: re-measures what changed,
    /// starts diff previews, and answers permission prompts that were dropped.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let changes = self.timeline.take_changes();
        let len = self.timeline.len();
        match changes.list {
            Some(None) => self.list.reset(len),
            Some(Some(from)) => {
                let old = self.list.item_count();
                let start = from.min(old);
                self.list.splice(start..old, len.saturating_sub(start));
            }
            None => {}
        }
        if !changes.dropped_permissions.is_empty()
            && let Some(backend) = self.session.as_ref().and_then(Session::backend)
        {
            for id in changes.dropped_permissions {
                backend.answer_permission(id, PermissionOutcome::Cancelled);
            }
        }
        for job in changes.diff_jobs {
            let key = job.tool_call_id.clone();
            let task = cx.spawn(async move |this, cx| {
                let inputs = job.inputs;
                let previews: Arc<[diff::DiffPreview]> = cx
                    .background_spawn(async move { inputs.iter().map(diff::preview).collect() })
                    .await;
                this.update(cx, |this, cx| {
                    this.diff_tasks.remove(&job.tool_call_id);
                    this.timeline
                        .set_diffs(&job.tool_call_id, job.generation, previews);
                    this.sync(cx);
                })
                .ok();
            });
            self.diff_tasks.insert(key, task);
        }
        cx.notify();
    }
}

impl Focusable for AgentPanel {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

fn how_it_ended(reason: StopReason) -> TurnEnd {
    match reason {
        StopReason::EndTurn | StopReason::Unknown => TurnEnd::Done,
        StopReason::Cancelled => TurnEnd::Stopped,
        StopReason::MaxTokens | StopReason::MaxTurnRequests | StopReason::Refusal => {
            TurnEnd::Failed
        }
    }
}

/// The files a tool call is about.
fn touched(update: &ToolCallUpdate, known: Option<&ToolCall>) -> Vec<PathBuf> {
    let content = (update.content.iter().flatten())
        .chain(known.iter().flat_map(|call| &call.content))
        .filter_map(|content| match content {
            ToolCallContent::Diff { path, .. } => Some(path),
            _ => None,
        });
    let places = (update.locations.iter().flatten())
        .chain(known.iter().flat_map(|call| &call.locations))
        .map(|location| &location.path);
    let mut paths: Vec<_> = content.chain(places).cloned().collect();
    paths.sort();
    paths.dedup();
    paths
}

/// Whether an agent that may change files in its copy without asking may change this one:
/// in the copy, and not among the hidden files, where programs keep what they run and what
/// is allowed. Touches the disk.
fn may_edit_freely(rules: &Confined, path: &Path) -> bool {
    let Some(resolved) = (path.to_str()).and_then(|path| rules.resolve_for_write(path).ok()) else {
        return false;
    };
    let hidden = |shown: &str| shown.split('/').any(|name| name.starts_with('.'));
    // As named, and where it really leads: `VSCODE~1` (a short name) or a link can be
    // `.vscode` on disk.
    !hidden(&rules.display(&resolved))
        && rules
            .display_real(&resolved)
            .is_some_and(|real| !hidden(&real))
}

/// What to tell the user about how a turn ended, if anything.
fn stop_notice(reason: StopReason) -> Option<(&'static str, bool)> {
    match reason {
        StopReason::EndTurn | StopReason::Unknown => None,
        StopReason::Cancelled => Some(("Stopped.", false)),
        StopReason::MaxTokens => Some((
            "The answer was cut off: the model reached its output limit.",
            true,
        )),
        StopReason::MaxTurnRequests => Some((
            "The agent stopped: it reached its limit of steps for one request.",
            true,
        )),
        StopReason::Refusal => Some(("The model declined to continue.", true)),
    }
}

/// A title made from a message: its first line with text, cut at a word.
fn short_title(message: &str) -> Option<SharedString> {
    let line = message.lines().find(|line| !line.trim().is_empty())?;
    let line = clean_title(line.trim());
    if line.starts_with('/') || line.is_empty() {
        // A command says nothing of what the chat is about.
        return None;
    }
    let Some((end, _)) = line.char_indices().nth(MAX_TITLE) else {
        return Some(line.into());
    };
    let cut = &line[..end];
    let cut = cut
        .rfind(' ')
        .filter(|&at| at > MAX_TITLE / 2)
        .map_or(cut, |at| &cut[..at]);
    Some(format!("{cut}…").into())
}

fn is_trusted(folder: &Path, cx: &App) -> bool {
    LanguageServers::global(cx).is_some_and(|s| s.read(cx).trusted_by(folder).is_some())
}

fn wrong_session() -> ResponseError {
    ResponseError::new(-32602, "unknown session")
}

fn busy() -> ResponseError {
    ResponseError::new(
        -32603,
        "too many file requests at once; try again when one has finished",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_role_answers_for_the_user_when_a_program_is_run() {
        let roles = [
            Role::Talks,
            Role::Reads,
            Role::Works { freely: false },
            Role::Works { freely: true },
        ];
        for role in roles {
            for kind in [None, Some(ToolKind::Execute), Some(ToolKind::Other)] {
                assert_eq!(role.answers(kind), None, "{role:?} {kind:?}");
            }
        }
        assert_eq!(
            Role::Reads.answers(Some(ToolKind::Delete)),
            Some(OwnAnswer::Refuse)
        );
        let freely = Role::Works { freely: true };
        assert_eq!(
            freely.answers(Some(ToolKind::Edit)),
            Some(OwnAnswer::AllowInCopy)
        );
        assert_eq!(freely.answers(Some(ToolKind::Delete)), None);
    }

    #[test]
    fn agents_edit_freely_only_plain_files_of_their_copy() {
        let dir = std::env::temp_dir().join(format!("edit-freely-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("src")).unwrap();
        let rules = Confined::new(&dir).unwrap();
        for (path, may) in [
            ("src/new.rs", true),
            ("src/.env", false),
            (".claude/settings.json", false),
            (".git/config", false),
            ("../other.rs", false),
        ] {
            assert_eq!(may_edit_freely(&rules, &dir.join(path)), may, "{path}");
        }
        std::fs::remove_dir_all(&dir).unwrap();

        let update: ToolCallUpdate = serde_json::from_value(serde_json::json!({
            "toolCallId": "1",
            "content": [{ "type": "diff", "path": "/a", "newText": "" }],
            "locations": [{ "path": "/b" }, { "path": "/a" }],
        }))
        .unwrap();
        assert_eq!(
            touched(&update, None),
            [PathBuf::from("/a"), PathBuf::from("/b")]
        );
    }

    #[test]
    fn titles_are_short_and_say_something() {
        let title = |text: &str| short_title(text).map(|t| t.to_string());
        assert_eq!(
            title("\n  Fix the login\nplease"),
            Some("Fix the login".into())
        );
        assert_eq!(title("/model opus"), None);
        assert_eq!(title(" \n"), None);
        let long = title(&"word ".repeat(40)).unwrap();
        assert!(long.ends_with("word…") && long.chars().count() <= MAX_TITLE + 1);
        let long = title(&"é".repeat(200)).unwrap();
        assert_eq!(long.chars().count(), MAX_TITLE + 1);
    }
}
