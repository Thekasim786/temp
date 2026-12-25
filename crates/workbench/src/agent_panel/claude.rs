//! What the panel does for Claude Code beyond a conversation: signing in and out,
//! choosing the model and its effort, and Claude's questions to the user.

use claude_code::auth::{self, Account, Login, Step};
use claude_code::catalog::{Applied, Catalog, Model};
use futures::future::{Either, select};
use gpui::Subscription;

use super::question::Questions;
use super::*;

/// How often the program's complaints are looked at while a sign-in is under way (it
/// reports a mistyped code there and waits for another).
const COMPLAINT_CHECK: Duration = Duration::from_millis(300);

/// What a Claude Code session has that other agents' do not.
#[derive(Default)]
pub(super) struct Claude {
    pub catalog: Catalog,
    pub applied: Applied,
    /// The conversation's id once it has begun, to go on with it after signing in.
    pub conversation: Option<String>,
    pub sign_in: Option<SignIn>,
}

impl Claude {
    /// The model in use, if Claude Code listed it.
    pub fn model(&self) -> Option<&Model> {
        self.catalog.model(self.applied.model.as_deref()?)
    }
}

/// Signing in, while its card is shown.
pub(super) struct SignIn {
    /// The sign-in under way. Dropping it cancels it.
    login: Option<Login>,
    /// The page to sign in on, once known.
    pub page: Option<String>,
    pub code: Entity<Editor>,
    pub error: Option<SharedString>,
    /// Signing in or out: the buttons rest.
    pub busy: bool,
    _task: Option<Task<()>>,
    _watching: Subscription,
}

impl SignIn {
    fn new(cx: &mut Context<AgentPanel>) -> Self {
        // Masked: a code is a secret for the minutes it lasts.
        let code = cx.new(Editor::masked_line);
        let _watching = cx.observe(&code, |_, _, cx| cx.notify());
        Self {
            login: None,
            page: None,
            code,
            error: None,
            busy: false,
            _task: None,
            _watching,
        }
    }
}

impl AgentPanel {
    pub(super) fn is_claude(&self) -> bool {
        self.session
            .as_ref()
            .is_some_and(|s| s.launch.protocol == Protocol::ClaudeCode)
    }

    // ---------------------------------------------------------------- signing in

    /// Shows the sign-in card; the program is stopped, the conversation stays.
    pub(super) fn show_sign_in(
        &mut self,
        session_id: u64,
        message: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) {
        let card = SignIn::new(cx);
        let Some(session) = self.session_mut(session_id) else {
            return;
        };
        session.phase = Phase::SignIn(message.into());
        session.live = None;
        session.turn = None;
        session.setup = None;
        session.stopping = false;
        session.claude.sign_in = Some(card);
        self.model_menu = false;
        self.timeline.cancel_permissions();
        self.sync(cx);
    }

    /// Runs Claude Code's own sign-in: it opens the browser and waits for it.
    pub(super) fn begin_sign_in(
        &mut self,
        account: Account,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = &mut self.session else {
            return;
        };
        let (id, root, env) = (session.id, session.root.clone(), session.launch.env.clone());
        let (Some(program), Some(card)) = (
            session.launch.program.clone(),
            session.claude.sign_in.as_mut(),
        ) else {
            return;
        };
        if card.busy {
            return;
        }
        card.busy = true;
        card.error = None;
        card.page = None;
        card._task = Some(cx.spawn_in(window, async move |this, cx| {
            let started = cx
                .background_spawn({
                    let (program, root, env) = (program.clone(), root.clone(), env.clone());
                    async move { auth::login(&program, account, &root, &env) }
                })
                .await;
            let mut steps = match started {
                Ok((login, steps)) => {
                    let kept = this.update(cx, |this, cx| {
                        if let Some(card) = this.sign_in_card(id) {
                            card.login = Some(login);
                            cx.notify();
                        }
                    });
                    if kept.is_err() {
                        return;
                    }
                    steps
                }
                Err(e) => {
                    let message = format!("Claude Code's sign-in could not be started: {e}");
                    this.update(cx, |this, cx| this.sign_in_failed(id, message, cx))
                        .ok();
                    return;
                }
            };
            loop {
                let timer = cx.background_executor().timer(COMPLAINT_CHECK);
                match select(steps.next(), timer).await {
                    Either::Left((Some(Step::Page(page)), _)) => {
                        this.update(cx, |this, cx| {
                            if let Some(card) = this.sign_in_card(id) {
                                card.page = Some(page);
                                cx.notify();
                            }
                        })
                        .ok();
                    }
                    Either::Left((Some(Step::Ended) | None, _)) => break,
                    Either::Right(_) => {
                        let alive = this.update(cx, |this, cx| this.sign_in_complaint(id, cx));
                        if !alive.unwrap_or(false) {
                            return;
                        }
                    }
                }
            }
            let signed_in = cx
                .background_spawn(async move { auth::signed_in(&program, &root, &env) })
                .await;
            this.update_in(cx, |this, window, cx| {
                if signed_in == Some(true) {
                    this.timeline.notice("Signed in to Claude Code.", false);
                    this.restart_claude(window, cx);
                    return;
                }
                let complaint = this
                    .sign_in_card(id)
                    .and_then(|c| c.login.as_ref()?.complaint());
                let message = complaint.unwrap_or_else(|| "The sign-in did not finish.".into());
                this.sign_in_failed(id, message, cx);
            })
            .ok();
        }));
        cx.notify();
    }

    fn sign_in_card(&mut self, session_id: u64) -> Option<&mut SignIn> {
        self.session_mut(session_id)?.claude.sign_in.as_mut()
    }

    fn sign_in_failed(&mut self, session_id: u64, message: String, cx: &mut Context<Self>) {
        if let Some(card) = self.sign_in_card(session_id) {
            card.login = None;
            card.page = None;
            card.busy = false;
            card.error = Some(clean_title(&message).into());
            cx.notify();
        }
    }

    /// Shows what the program complained about, if that is new. Returns whether the
    /// sign-in is still wanted.
    fn sign_in_complaint(&mut self, session_id: u64, cx: &mut Context<Self>) -> bool {
        let Some(card) = self.sign_in_card(session_id) else {
            return false;
        };
        let Some(login) = &card.login else {
            return false;
        };
        let complaint = login.complaint().map(|c| clean_title(&c).into());
        if complaint.is_some() && card.error != complaint {
            card.error = complaint;
            cx.notify();
        }
        true
    }

    pub(super) fn cancel_sign_in(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        if session.claude.sign_in.is_some() {
            // The program and the code typed go with the old card.
            session.claude.sign_in = Some(SignIn::new(cx));
            cx.notify();
        }
    }

    pub(super) fn send_sign_in_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        let id = session.id;
        let Some(card) = session.claude.sign_in.as_mut() else {
            return;
        };
        let Some(sender) = card.login.as_ref().map(Login::code_sender) else {
            return;
        };
        let code = card.code.read(cx).text();
        if let Err(e) = auth::checked_code(&code) {
            card.error = Some(e.into());
            cx.notify();
            return;
        }
        card.error = None;
        card.code.update(cx, |e, cx| e.set_text("", window, cx));
        let sent = cx.background_spawn(async move { sender.send(&code) });
        cx.spawn(async move |this, cx| {
            if let Err(e) = sent.await {
                this.update(cx, |this, cx| {
                    if let Some(card) = this.sign_in_card(id) {
                        card.error = Some(e.into());
                        cx.notify();
                    }
                })
                .ok();
            }
        })
        .detach();
        cx.notify();
    }

    fn sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(session) = &mut self.session else {
            return;
        };
        let (id, root, env) = (session.id, session.root.clone(), session.launch.env.clone());
        let Some(program) = session.launch.program.clone() else {
            return;
        };
        self.show_sign_in(id, "Signing out…", cx);
        let task = cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { auth::sign_out(&program, &root, &env) })
                .await;
            this.update(cx, |this, cx| {
                let Some(session) = this.session_mut(id) else {
                    return;
                };
                session.phase = Phase::SignIn("You are signed out of Claude Code.".into());
                if let Some(card) = session.claude.sign_in.as_mut() {
                    card.busy = false;
                    if let Err(message) = result {
                        session.phase = Phase::SignIn(SharedString::default());
                        card.error = Some(clean_title(&message).into());
                    }
                }
                cx.notify();
            })
            .ok();
        });
        if let Some(card) = self.sign_in_card(id) {
            card.busy = true;
            card._task = Some(task);
        }
    }

    /// Starts Claude Code again and goes on with the conversation shown.
    pub(super) fn restart_claude(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = &self.session else {
            return;
        };
        let (launch, root) = (session.launch.clone(), session.root.clone());
        let conversation = session.claude.conversation.clone();
        if let Some(program) = launch.program.clone() {
            let resume = conversation.map(|id| Resume { id, shown: true });
            self.begin(program, launch, root, resume, window, cx);
        }
    }

    // ---------------------------------------------------------------- the handshake

    /// Claude Code answered the handshake: shows what it offers, or asks to sign in.
    pub(super) fn claude_ready(
        &mut self,
        session_id: u64,
        client: ClaudeClient,
        catalog: Catalog,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(session) = self.session_mut(session_id) else {
            return;
        };
        session.phase = Phase::Ready {
            session_id: String::new(),
        };
        let current = session
            .modes
            .take()
            .map(|m| m.current_mode_id)
            .unwrap_or_else(|| claude_code::MODES[0].0.into());
        let auto = catalog
            .models
            .iter()
            .any(|m| m.auto_mode)
            .then_some(&claude_code::AUTO_MODE);
        session.modes = Some(SessionModeState {
            current_mode_id: claude_code::MODES[0].0.into(),
            available_modes: claude_code::MODES
                .iter()
                .chain(auto)
                .map(|(id, name)| SessionMode {
                    id: (*id).into(),
                    name: (*name).into(),
                    description: mode_description(id).map(str::to_owned),
                })
                .collect(),
        });
        session.commands = commands::with_local(catalog.commands.clone());
        session.claude.catalog = catalog;
        self.mode_changed(current, cx);
        self.refresh_applied(session_id, client, cx);
        self.focus_input(window, cx);
        self.send_first(cx);
        cx.notify();
    }

    /// Asks which model and effort are in use.
    fn refresh_applied(&mut self, session_id: u64, client: ClaudeClient, cx: &mut Context<Self>) {
        let applied = client.applied();
        cx.spawn(async move |this, cx| {
            // Older versions cannot say: the panel then names no model.
            let Ok(applied) = applied.await else {
                return;
            };
            this.update(cx, |this, cx| {
                if let Some(session) = this.session_mut(session_id) {
                    session.claude.applied = applied;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    // ---------------------------------------------------------------- model and effort

    pub(super) fn set_model(&mut self, model: String, cx: &mut Context<Self>) {
        if let Some((id, client)) = self.claude_client() {
            let request = client.set_model(&model);
            self.change_applied(id, client, request, "model", cx);
        }
    }

    pub(super) fn set_effort(&mut self, level: String, cx: &mut Context<Self>) {
        if let Some((id, client)) = self.claude_client() {
            let request = client.set_effort(&level);
            self.change_applied(id, client, request, "effort", cx);
        }
    }

    fn claude_client(&self) -> Option<(u64, ClaudeClient)> {
        let session = self.session.as_ref()?;
        session.ready_id()?;
        match session.backend()? {
            Backend::Claude(client) => Some((session.id, client.clone())),
            Backend::Acp(_) => None,
        }
    }

    fn change_applied(
        &mut self,
        session_id: u64,
        client: ClaudeClient,
        request: impl Future<Output = Result<Value, RpcError>> + 'static,
        what: &'static str,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let result = request.await;
            this.update(cx, |this, cx| {
                if this.session_mut(session_id).is_none() {
                    return;
                }
                if let Err(e) = result {
                    this.timeline
                        .notice(&format!("The {what} could not be changed: {e}"), true);
                    this.sync(cx);
                }
                this.refresh_applied(session_id, client, cx);
            })
            .ok();
        })
        .detach();
    }

    /// Carries out a command of the panel's own.
    pub(super) fn run_local(
        &mut self,
        command: commands::Local,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match command {
            commands::Local::NewChat => self.new_chat(window, cx),
            commands::Local::Model => {
                self.model_menu = true;
                cx.notify();
            }
            commands::Local::SignIn => {
                if let Some(id) = self.session.as_ref().map(|s| s.id) {
                    self.show_sign_in(id, "Choose the account to use.", cx);
                }
            }
            commands::Local::SignOut => self.sign_out(cx),
        }
    }

    // ---------------------------------------------------------------- questions

    pub(super) fn ask_questions(
        &mut self,
        id: String,
        questions: Vec<claude_code::question::Question>,
        cx: &mut Context<Self>,
    ) {
        self.timeline.push(Entry::Questions(Questions::new(
            Value::String(id),
            questions,
        )));
        self.list.set_follow_mode(gpui::FollowMode::Tail);
        self.sync(cx);
        // The user must see the question to answer it.
        self.workspace
            .update(cx, |w, cx| w.show_agent_panel(cx))
            .ok();
    }

    pub(super) fn choose_answer(
        &mut self,
        index: usize,
        item: usize,
        choice: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(Entry::Questions(q)) = self.timeline.entry_mut(index) else {
            return;
        };
        if q.answer.is_some() {
            return;
        }
        q.choose(item, choice);
        if q.immediate() {
            self.submit_answers(index, cx);
        }
        self.input.focus_handle(cx).focus(window, cx);
        self.sync(cx);
    }

    /// Answers a waiting question in the user's own words. Returns whether one waited.
    pub(super) fn write_answer(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.timeline.waiting_questions() else {
            return false;
        };
        if let Some(Entry::Questions(q)) = self.timeline.entry_mut(index) {
            q.write(text);
            if q.answers().is_some() {
                self.submit_answers(index, cx);
            }
        }
        self.sync(cx);
        true
    }

    pub(super) fn submit_answers(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((_, client)) = self.claude_client() else {
            return;
        };
        let Some(Entry::Questions(q)) = self.timeline.entry_mut(index) else {
            return;
        };
        let (Some(id), Some(answers), None) = (q.id.as_str(), q.answers(), &q.answer) else {
            return;
        };
        if let Err(e) = client.answer_questions(id, &answers) {
            self.timeline
                .notice(&format!("The answer could not be sent: {e}"), true);
        } else {
            q.answer = Some(clean_title(&answers.join("; ")).into());
        }
        self.sync(cx);
    }
}

fn mode_description(id: &str) -> Option<&'static str> {
    Some(match id {
        "default" => "Claude asks before it changes files or runs commands.",
        "acceptEdits" => "Claude changes files without asking, and asks before running commands.",
        "plan" => "Claude reads and plans, and changes nothing until you accept its plan.",
        "auto" => "Claude Code itself judges each action and stops only those it finds risky.",
        _ => return None,
    })
}
