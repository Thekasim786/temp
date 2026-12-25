//! A task shared by several agents: one splits it, the user looks at the parts and starts
//! them, each is done in a copy of the project of its own and checked by another agent, and
//! the results are put together in one more copy for the user to bring in.
//!
//! - **The user starts it, and the user ends it.** Nothing runs before they have seen the
//!   parts, and nothing gets into their files but by Bring In.
//! - **Bounded:** at most [`split::MAX_PARTS`] parts, [`AT_ONCE`] of them worked on at a
//!   time, and [`FIXES`] round of repairs per part. A part that goes wrong waits for the
//!   user instead of trying again.
//! - **Agents don't talk to each other.** Each is told its own part and what all have to
//!   know. What one finds in another's work goes through here.
//! - **Parts may need earlier parts.** One that does waits until they are done, and its
//!   copy begins with their work: on the branch of the one, or with several merged first.
//!
//! The steps are taken where a chat's turn ends ([`AgentChats::turn_over`]) and where its
//! changes were looked at. Text and answers are in [`super::split`]. The task is kept on
//! disk as it changes, and comes back when the folder is opened again ([`file`]), with
//! each part's conversation where its agent can continue one: Open Its Chat shows it
//! again, and a part started again goes on in it.

pub(super) mod file;

use editor::Editor;
use git::copies::{self, Based, WorkCopy};
use git::{Cancel, GitError};
use gpui::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, Focusable as _, PromptLevel,
    SharedString, Subscription, Window,
};

use super::chats::{AgentChats, Chat, Seat};
use super::checks::Check;
use super::launch::Protocol;
use super::split::{self, Part, Plan, Verdict};
use super::{AgentPanel, Role, Talk, TurnEnd};

/// Parts worked on at the same time: each is a program with a model behind it.
const AT_ONCE: usize = 3;
/// How often a part goes back to its agent with what the check found.
const FIXES: u8 = 1;
/// Longest task, in bytes.
const MAX_GOAL: usize = 32 * 1024;

/// The task, from being written down to being put together.
pub(super) struct Team {
    pub window: AnyWindowHandle,
    pub goal: Entity<Editor>,
    /// The agents to choose from: id and name.
    pub agents: Vec<(SharedString, SharedString)>,
    /// Who does the work, and who checks it: ids.
    pub worker: SharedString,
    pub checker: SharedString,
    /// Each part is checked by another agent.
    pub check: bool,
    /// Agents may change files in their copies without asking.
    pub freely: bool,
    pub stage: Stage,
    pub error: Option<SharedString>,
    /// Dollars that agents whose chats are closed reported.
    pub spent: f64,
    /// The task is kept on disk as it is typed, too.
    pub _goal: Subscription,
}

pub(super) enum Stage {
    Writing,
    /// The chat of the agent that splits the task.
    Planning(u64),
    /// The parts, and which of them the user wants.
    Choosing {
        plan: Plan,
        wanted: Vec<bool>,
    },
    Working(Working),
}

pub(super) struct Working {
    pub goal: String,
    pub plan: Plan,
    /// One for each part.
    pub jobs: Vec<Job>,
    /// A copy is being made.
    making: bool,
    /// The user stopped it: no part is started until they go on.
    pub paused: bool,
    pub together: Together,
    /// About all of it, such as what changed since Knurl was closed.
    pub note: Option<SharedString>,
}

pub(super) struct Job {
    pub state: State,
    pub chat: Option<u64>,
    pub copy: Option<WorkCopy>,
    /// The commit its copy began at, when that has the work of the parts it needs: what
    /// its own agent did is what came after.
    pub start: Option<String>,
    /// Rounds of repairs so far.
    fixes: u8,
    /// What the last check of it found.
    pub verdict: Option<Verdict>,
    /// An agent worked in its copy before and was stopped: the next one is told.
    again: bool,
    pub note: Option<SharedString>,
    /// The agent of its chat and its conversation, as last known: kept while its chat is
    /// open, and after it was closed, so that the conversation can come back.
    pub talk: Option<Talk>,
}

impl Job {
    fn new() -> Self {
        Self {
            state: State::Waiting,
            chat: None,
            copy: None,
            start: None,
            fixes: 0,
            verdict: None,
            again: false,
            note: None,
            talk: None,
        }
    }

    /// The conversation to bring back, when it has no chat: there is a copy for it to be
    /// in, nothing is at work on it, and its agent can continue a conversation.
    pub fn can_come_back(&self) -> Option<&Talk> {
        let talk = self.talk.as_ref()?;
        let free = self.chat.is_none() && self.copy.is_some() && !self.state.is_running();
        (free && talk.id.is_some()).then_some(talk)
    }

    /// Whether what it did is there to build on.
    pub fn is_done(&self) -> bool {
        self.state.is_over() && self.copy.is_some()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum State {
    Waiting,
    Working,
    /// Its changes are being looked at.
    Saving,
    Checking,
    Fixing,
    /// It needs the user: the agent was stopped, or something failed.
    Stuck,
    Ready,
    /// Ready, and there is nothing to bring in.
    Empty,
}

impl State {
    /// Whether an agent, or git, is at it.
    pub fn is_running(self) -> bool {
        matches!(
            self,
            State::Working | State::Saving | State::Checking | State::Fixing
        )
    }

    pub fn is_over(self) -> bool {
        matches!(self, State::Ready | State::Empty)
    }
}

/// The parts in one copy.
pub(super) enum Together {
    No,
    Making,
    Done { left_out: Vec<String> },
}

/// How a part that is started goes on.
#[derive(Debug, PartialEq, Eq)]
enum GoOn {
    /// In its chat, which is open.
    InChat(u64),
    /// In a new chat whose agent continues the part's conversation.
    Resume {
        agent: SharedString,
        conversation: String,
    },
    /// In a new chat, with the agent that does the work: a new conversation.
    Fresh,
}

/// How part `job` goes on. `open`: whether its chat is open. `startable`: the protocol
/// of an agent that can be started now, by its id.
fn going_on(job: &Job, open: bool, startable: impl Fn(&str) -> Option<Protocol>) -> GoOn {
    if let Some(chat) = job.chat.filter(|_| open) {
        return GoOn::InChat(chat);
    }
    match &job.talk {
        // Only in the copy it was had in: the agent knows that one.
        Some(Talk {
            agent,
            protocol,
            id: Some(id),
        }) if job.copy.is_some() && startable(agent) == Some(*protocol) => GoOn::Resume {
            agent: agent.clone(),
            conversation: id.clone(),
        },
        _ => GoOn::Fresh,
    }
}

/// What came of making a copy for a part.
enum Made {
    /// With the commit it began at, if it has the work of others.
    Copy(WorkCopy, Option<String>),
    /// The parts it needs conflict with each other: their titles.
    Conflicts(Vec<String>),
    Failed(GitError),
}

impl Working {
    fn job_of(&mut self, chat: u64) -> Option<(usize, &mut Job)> {
        (self.jobs.iter_mut().enumerate()).find(|(_, job)| job.chat == Some(chat))
    }

    /// The next part to start, if one may be: one that waits, and whose needs are done.
    fn next(&self) -> Option<usize> {
        let running = self.jobs.iter().filter(|j| j.state.is_running()).count();
        if self.paused || self.making || running >= AT_ONCE {
            return None;
        }
        (0..self.jobs.len())
            .find(|&i| self.jobs[i].state == State::Waiting && self.waits_for(i).next().is_none())
    }

    /// The parts that part `index` needs and that are not done.
    pub fn waits_for(&self, index: usize) -> impl Iterator<Item = usize> + '_ {
        let needs = self.plan.parts.get(index).map_or(&[][..], |p| &p.needs);
        (needs.iter().copied()).filter(|&n| !self.jobs.get(n).is_some_and(Job::is_done))
    }

    pub fn is_running(&self) -> bool {
        self.making || self.jobs.iter().any(|j| j.state.is_running())
    }
}

/// What the agent that checks a part is told was to be done.
fn task_of(plan: &Plan, part: &Part) -> String {
    match plan.shared.is_empty() {
        true => part.task.clone(),
        false => format!("{}\n\nWhat all parts rely on:\n{}", part.task, plan.shared),
    }
}

impl AgentChats {
    /// Runs `f` with the window, once what is going on now has ended.
    pub(super) fn in_window(
        &self,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let this = cx.entity().downgrade();
        cx.defer(move |cx| {
            window
                .update(cx, |_, window, cx| {
                    this.update(cx, |this, cx| f(this, window, cx)).ok();
                })
                .ok();
        });
    }

    /// Shows the shared task, or begins to write one down.
    pub(crate) fn share_task(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // It looks for agents, if none has been looked for.
        self.shown(window, cx);
        if self.team.is_none() && self.saved_team.is_some() {
            // It would replace the one from last time, which is not shown yet.
            self.team_note = Some(
                "The shared task from last time comes back once Source Control has found this \
                 project's repository, in a folder you trust."
                    .into(),
            );
            return cx.notify();
        }
        if self.team.is_none() {
            let goal = cx.new(Editor::text_box);
            let _goal = cx.observe(&goal, |this, _, cx| this.keep_team(cx));
            self.team = Some(Team {
                window: window.window_handle(),
                goal,
                agents: Vec::new(),
                worker: SharedString::default(),
                checker: SharedString::default(),
                check: true,
                freely: false,
                stage: Stage::Writing,
                error: None,
                spent: 0.,
                _goal,
            });
        }
        self.offer_agents(cx);
        self.show_team(window, cx);
    }

    /// Lists the agents to choose from, once they are known.
    pub(super) fn offer_agents(&mut self, cx: &mut Context<Self>) {
        if !(self.team.as_ref()).is_some_and(|team| team.agents.is_empty()) {
            return;
        }
        let shown = self.panel().read(cx);
        let agents = shown.startable();
        let own = shown
            .agent()
            .filter(|id| agents.iter().any(|(a, _)| a == id));
        let first = own.or_else(|| agents.first().map(|(id, _)| id.clone()));
        if let (Some(team), Some(first)) = (&mut self.team, first) {
            // Those chosen before Knurl was closed, while they are still there.
            let known = |id: &SharedString| agents.iter().any(|(a, _)| a == id);
            if !known(&team.worker) {
                team.worker = first.clone();
            }
            if !known(&team.checker) {
                team.checker = team.worker.clone();
            }
            team.agents = agents;
            cx.notify();
        }
    }

    pub(super) fn show_team(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_board(true, cx);
        if let Some(team) = &self.team
            && matches!(team.stage, Stage::Writing)
        {
            team.goal.focus_handle(cx).focus(window, cx);
        }
    }

    /// Forgets the shared task. Its chats and copies stay.
    pub(super) fn close_team(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let running = self.team.as_ref().is_some_and(|team| match &team.stage {
            Stage::Planning(_) => true,
            Stage::Working(work) => work.is_running(),
            _ => false,
        });
        if running {
            self.stop_team(cx);
        }
        self.team = None;
        self.set_board(false, cx);
        self.shown(window, cx);
    }

    // ---------------------------------------------------------------- the plan

    /// Asks an agent to split the task.
    pub(super) fn plan_team(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let trusted = self
            .root
            .as_deref()
            .is_some_and(|r| super::is_trusted(r, cx));
        // Without a repository the parts would have no copies to work in.
        let ready = match self.place(cx) {
            Ok(_) if !trusted => Err("Agents work only in folders you trust.".to_owned()),
            Ok(_) => Ok(()),
            Err(why) => Err(why),
        };
        let room = self.has_room(cx);
        let shown = self.panel().clone();
        let Some(team) = self.team.as_mut() else {
            return;
        };
        let goal = team.goal.read(cx).text();
        let goal = goal.trim();
        let error = match ready {
            Err(why) => Some(why),
            _ if goal.is_empty() => Some("Write down what is to be done.".into()),
            _ if goal.len() > MAX_GOAL => Some("The task is too long for one message.".into()),
            _ if team.worker.is_empty() => Some("No agent is set up yet: see a new chat.".into()),
            _ => None,
        };
        team.error = error.map(Into::into);
        if team.error.is_some() || !room {
            return cx.notify();
        }
        let (prompt, agent) = (split::plan_prompt(goal), team.worker.clone());
        let (id, panel) = self.seat(Seat::Open, cx);
        if let Some(team) = &mut self.team {
            team.stage = Stage::Planning(id);
        }
        panel.update(cx, |p, cx| {
            p.take_agents(&shown, cx);
            p.assign(Role::Reads, prompt);
            p.begin_agent(agent, window, cx);
            p.name("Plan".into(), cx);
        });
        cx.notify();
    }

    fn planned(&mut self, id: u64, end: TurnEnd, cx: &mut Context<Self>) {
        let answer = (self.chat(id)).map(|chat| chat.panel.read(cx).answer());
        let plan = match (end, answer) {
            (TurnEnd::Done, Some(answer)) => split::read_plan(&answer),
            _ => Err("The agent did not finish.".into()),
        };
        let done = plan.is_ok();
        self.count_cost(id, cx);
        if let Some(team) = &mut self.team {
            team.stage = match plan {
                Ok(plan) => Stage::Choosing {
                    wanted: vec![true; plan.parts.len()],
                    plan,
                },
                Err(why) => {
                    team.error = Some(format!("{why} Its chat says more.").into());
                    Stage::Writing
                }
            };
        }
        if done {
            self.drop_chat(id, cx);
        }
        cx.notify();
    }

    pub(super) fn want_part(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(Stage::Choosing { plan, wanted }) = self.team.as_mut().map(|t| &mut t.stage)
            && let Some(on) = wanted.get(index).map(|on| !on)
        {
            for (i, wanted) in wanted.iter_mut().enumerate() {
                // What it needs comes along; what needs it stays out with it.
                let tied = match on {
                    true => split::builds_on(plan, index, i),
                    false => split::builds_on(plan, i, index),
                };
                if i == index || tied {
                    *wanted = on;
                }
            }
            cx.notify();
        }
    }

    /// Whether the agent in `chat` works for the shared task now.
    fn is_of_team(&self, chat: &Chat) -> bool {
        match self.team.as_ref().map(|team| &team.stage) {
            Some(Stage::Planning(id)) => chat.id == *id,
            Some(Stage::Working(work)) => {
                let id = Some(chat.checks.unwrap_or(chat.id));
                work.jobs.iter().any(|job| job.chat == id)
            }
            _ => false,
        }
    }

    /// Remembers what the agent in chat `id` cost, before the chat is closed.
    pub(super) fn count_cost(&mut self, id: u64, cx: &mut Context<Self>) {
        let chat = self.chat(id).filter(|chat| self.is_of_team(chat));
        let cost = chat.and_then(|chat| chat.panel.read(cx).dollars());
        if let (Some(team), Some(cost)) = (&mut self.team, cost) {
            team.spent += cost;
        }
    }

    /// What the agents of the task said they cost, in dollars.
    pub(super) fn team_cost(&self, cx: &App) -> f64 {
        let open = self.chats.iter().filter(|chat| self.is_of_team(chat));
        let open: f64 = open.filter_map(|chat| chat.panel.read(cx).dollars()).sum();
        open + self.team.as_ref().map_or(0., |team| team.spent)
    }

    /// The chat that waits for the user's answer for the work in chat `id`: that one, or the
    /// one that checks it.
    pub(super) fn asking(&self, id: u64) -> Option<u64> {
        let by = match &self.chat(id)?.check {
            Some(Check::Running { by, .. }) => *by,
            _ => None,
        };
        let asks = |id: &u64| self.chat(*id).is_some_and(|chat| chat.asks());
        [Some(id), by].into_iter().flatten().find(asks)
    }

    /// The commit chat `id`'s copy began at, if it began with the work of other parts:
    /// its own work is what came after.
    pub(super) fn team_start(&self, id: u64) -> Option<String> {
        let Some(Stage::Working(work)) = self.team.as_ref().map(|t| &t.stage) else {
            return None;
        };
        let job = work.jobs.iter().find(|job| job.chat == Some(id))?;
        job.start.clone()
    }

    /// The copy was deleted.
    pub(super) fn team_copy_gone(&mut self, copy: &WorkCopy) {
        if let Some(work) = self.working() {
            for job in &mut work.jobs {
                if job.copy.as_ref() == Some(copy) {
                    job.copy = None;
                    job.start = None;
                    // Its conversation was about that copy.
                    job.talk = None;
                    // One that waits gets another. Else nothing is left to go on with.
                    if job.state != State::Waiting {
                        job.state = State::Empty;
                        job.note = Some("Its copy was deleted.".into());
                    }
                }
            }
        }
    }

    // ---------------------------------------------------------------- the work

    /// Starts the parts the user wants.
    pub(super) fn start_team(&mut self, cx: &mut Context<Self>) {
        let Some(team) = &mut self.team else {
            return;
        };
        let Stage::Choosing { plan, wanted } = &team.stage else {
            return;
        };
        let plan = match chosen(plan, wanted) {
            Ok(Some(plan)) => plan,
            Ok(None) => return,
            Err(why) => {
                team.error = Some(why.into());
                return cx.notify();
            }
        };
        team.error = None;
        let jobs = plan.parts.iter().map(|_| Job::new()).collect();
        team.stage = Stage::Working(Working {
            goal: team.goal.read(cx).text().trim().to_owned(),
            plan,
            jobs,
            making: false,
            paused: false,
            together: Together::No,
            note: None,
        });
        self.advance_team(cx);
        cx.notify();
    }

    fn working(&mut self) -> Option<&mut Working> {
        match &mut self.team.as_mut()?.stage {
            Stage::Working(work) => Some(work),
            _ => None,
        }
    }

    /// Starts the next part, if there is one and room for it.
    pub(super) fn advance_team(&mut self, cx: &mut Context<Self>) {
        let Some(index) = self.working().and_then(|work| work.next()) else {
            return;
        };
        let room = self.free_chats() > 0;
        let place = self.place(cx);
        let Some(work) = self.working() else {
            return;
        };
        let needed: Vec<(String, WorkCopy)> = (work.plan.parts[index].needs.iter())
            .filter_map(|&n| {
                Some((
                    work.plan.parts.get(n)?.title.clone(),
                    work.jobs.get(n)?.copy.clone()?,
                ))
            })
            .collect();
        let job = &mut work.jobs[index];
        let place = match place {
            Ok(place) if room => place,
            Ok(_) => {
                job.note = Some("It starts when you close another chat.".into());
                return cx.notify();
            }
            Err(why) => {
                job.state = State::Stuck;
                job.note = Some(why.into());
                return cx.notify();
            }
        };
        job.note = None;
        job.state = State::Working;
        if let Some(copy) = job.copy.clone() {
            let made = Made::Copy(copy, job.start.clone());
            return self.seat_worker(index, made, cx);
        }
        // A new copy: a conversation about another one is no help.
        job.talk = None;
        work.making = true;
        cx.spawn(async move |this, cx| {
            let made = cx
                .background_spawn(async move {
                    let (git, root, folder) = (&place.git, &place.root, &place.folder);
                    let cancel = Cancel::default();
                    if needed.is_empty() {
                        return match copies::create(git, root, folder, &cancel) {
                            Ok(copy) => Made::Copy(copy, None),
                            Err(err) => Made::Failed(err),
                        };
                    }
                    match copies::create_on(git, root, folder, &needed, &cancel) {
                        Ok(Based::Made { copy, start }) => Made::Copy(copy, Some(start)),
                        Ok(Based::Conflicts(titles)) => Made::Conflicts(titles),
                        Err(err) => Made::Failed(err),
                    }
                })
                .await;
            this.update(cx, |this, cx| this.seat_worker(index, made, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    /// Puts an agent to work on part `index` in the copy made for it.
    fn seat_worker(&mut self, index: usize, made: Made, cx: &mut Context<Self>) {
        let (copy, start) = match made {
            Made::Copy(copy, start) => (copy, start),
            Made::Conflicts(titles) => {
                if let Some(work) = self.working() {
                    work.making = false;
                    if let Some(job) = work.jobs.get_mut(index) {
                        job.state = State::Stuck;
                        job.note = Some(
                            format!(
                                "The parts it needs conflict with each other ({}), so it has no \
                                 copy to start from. Change one of them in its chat, then Start \
                                 Again.",
                                titles.join(", ")
                            )
                            .into(),
                        );
                    }
                }
                self.advance_team(cx);
                return cx.notify();
            }
            Made::Failed(err) => {
                if let Some(work) = self.working() {
                    work.making = false;
                    // The others would fail the same way.
                    work.paused = true;
                    if let Some(job) = work.jobs.get_mut(index) {
                        job.state = State::Waiting;
                        job.note = Some(format!("No copy was made: {err}").into());
                    }
                }
                return cx.notify();
            }
        };
        let role = Role::Works {
            freely: self.team.as_ref().is_some_and(|t| t.freely),
        };
        let Some(work) = self.working() else {
            // The task was closed meanwhile.
            return self.find_copies(cx);
        };
        work.making = false;
        let again = work.jobs.get(index).is_some_and(|job| job.again);
        let prompt = split::work_prompt(&work.goal, &work.plan, index, again);
        let title = work.plan.parts.get(index).map(|p| p.title.clone());
        let Some(job) = work.jobs.get_mut(index) else {
            return;
        };
        job.copy = Some(copy.clone());
        job.start = start;
        if work.paused {
            // Stopped while the copy was made: it is there when the user goes on.
            job.state = State::Waiting;
            return cx.notify();
        }
        let shown = self.panel().clone();
        let mut go = self.going_on(index, &shown, cx);
        if let GoOn::InChat(id) = go {
            let panel = self.chat(id).map(|chat| chat.panel.clone());
            let given = panel.is_some_and(|panel| {
                panel.update(cx, |p, cx| {
                    p.give(role, split::go_on_prompt(), prompt.clone(), cx)
                })
            });
            if given {
                if let Some(job) = self.working().and_then(|w| w.jobs.get_mut(index)) {
                    job.again = false;
                }
                self.advance_team(cx);
                return cx.notify();
            }
            // Its agent ended there: the chat goes, and the part goes on in another.
            self.count_cost(id, cx);
            if let Some(job) = self.working().and_then(|w| w.jobs.get_mut(index)) {
                job.chat = None;
            }
            self.drop_chat(id, cx);
            go = self.going_on(index, &shown, cx);
        }
        let (id, panel) = self.seat(Seat::Copy(copy), cx);
        if let Some(job) = self.working().and_then(|w| w.jobs.get_mut(index)) {
            job.chat = Some(id);
            job.again = false;
            if go == GoOn::Fresh {
                job.talk = None;
            }
        }
        let Some((window, worker)) = (self.team.as_ref()).map(|t| (t.window, t.worker.clone()))
        else {
            return;
        };
        self.in_window(window, cx, move |this, window, cx| {
            panel.update(cx, |p, cx| {
                p.take_agents(&shown, cx);
                match go {
                    // It knows the part: told only to go on, or all, if it is a new
                    // conversation after all.
                    GoOn::Resume {
                        agent,
                        conversation,
                    } => {
                        p.assign(role, split::go_on_prompt());
                        p.resume_agent(agent, conversation, role, Some(prompt), window, cx);
                    }
                    GoOn::Fresh | GoOn::InChat(_) => {
                        p.assign(role, prompt);
                        p.begin_agent(worker, window, cx);
                    }
                }
                if let Some(title) = title {
                    p.name(title, cx);
                }
            });
            this.advance_team(cx);
        });
        cx.notify();
    }

    /// How part `index` goes on, with the agents `shown` can start.
    fn going_on(&self, index: usize, shown: &Entity<AgentPanel>, cx: &App) -> GoOn {
        let Some(Stage::Working(work)) = self.team.as_ref().map(|t| &t.stage) else {
            return GoOn::Fresh;
        };
        let Some(job) = work.jobs.get(index) else {
            return GoOn::Fresh;
        };
        let open = job.chat.is_some_and(|id| self.chat(id).is_some());
        let shown = shown.read(cx);
        going_on(job, open, |id| shown.startable_protocol(id))
    }

    /// Opens the chat of part `index` again, in its copy, going on with its agent's
    /// conversation. Nothing is sent: the user writes, or goes on with the task.
    pub(super) fn open_part_chat(
        &mut self,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let freely = self.team.as_ref().is_some_and(|t| t.freely);
        let name = |team: &Team, id: &SharedString| {
            (team.agents.iter())
                .find(|(a, _)| a == id)
                .map_or(id.clone(), |(_, name)| name.clone())
        };
        let Some(team) = &self.team else {
            return;
        };
        let Stage::Working(work) = &team.stage else {
            return;
        };
        let Some((job, part)) = work.jobs.get(index).zip(work.plan.parts.get(index)) else {
            return;
        };
        let Some(talk) = job.can_come_back().cloned() else {
            return;
        };
        let (Some(copy), Some(conversation)) = (job.copy.clone(), talk.id.clone()) else {
            return;
        };
        let (title, over) = (part.title.clone(), job.state.is_over());
        let shown = self.panel().clone();
        if shown.read(cx).startable_protocol(&talk.agent) != Some(talk.protocol) {
            let name = name(team, &talk.agent);
            return self.say(
                format!(
                    "{name} can't be started here now, so the chat of this part can't come back."
                ),
                cx,
            );
        }
        if !self.has_room(cx) {
            return;
        }
        let (id, panel) = self.seat(Seat::Copy(copy), cx);
        if let Some(job) = self.working().and_then(|w| w.jobs.get_mut(index)) {
            job.chat = Some(id);
        }
        panel.update(cx, |p, cx| {
            p.take_agents(&shown, cx);
            p.resume_agent(
                talk.agent,
                conversation,
                Role::Works { freely },
                None,
                window,
                cx,
            );
            p.name(title, cx);
        });
        self.show_chat(id, cx);
        self.shown(window, cx);
        // What it did is listed again, to be brought in.
        if over {
            self.review(id, cx);
        }
        cx.notify();
    }

    /// Chat `id`'s agent and conversation, kept for its part as they change.
    pub(super) fn team_talk(
        &mut self,
        id: u64,
        panel: &Entity<AgentPanel>,
        cx: &mut Context<Self>,
    ) {
        let Some((_, job)) = self.working().and_then(|work| work.job_of(id)) else {
            return;
        };
        let panel = panel.read(cx);
        // A chat that has none (yet) leaves the last one.
        if panel.talk_is(job.talk.as_ref()) {
            return;
        }
        if let Some(talk) = panel.talk() {
            job.talk = Some(talk);
            cx.notify();
        }
    }

    /// A chat's turn ended. Returns whether it is one of the shared task's.
    pub(super) fn team_turn_over(&mut self, id: u64, end: TurnEnd, cx: &mut Context<Self>) -> bool {
        if let Some(team) = &self.team
            && matches!(team.stage, Stage::Planning(chat) if chat == id)
        {
            self.planned(id, end, cx);
            return true;
        }
        let Some((_, job)) = self.working().and_then(|work| work.job_of(id)) else {
            return false;
        };
        match (job.state, end) {
            // The user went on with it: what the board says of it is old.
            (State::Ready | State::Empty | State::Checking, _) => {
                job.note = Some("Its agent did more since.".into());
                return false;
            }
            (_, TurnEnd::Done) => {
                job.state = State::Saving;
                job.note = None;
                if !self.review(id, cx) {
                    self.stuck(id, "Its changes could not be looked at.", cx);
                }
            }
            (_, TurnEnd::Stopped) => {
                self.stuck(id, "Stopped. To go on, write to it in its chat.", cx)
            }
            (_, TurnEnd::Failed) => {
                self.stuck(id, "It did not finish: its chat says why.", cx);
            }
        }
        self.advance_team(cx);
        cx.notify();
        true
    }

    fn stuck(&mut self, id: u64, why: &str, cx: &mut Context<Self>) {
        if let Some((_, job)) = self.working().and_then(|work| work.job_of(id)) {
            job.state = State::Stuck;
            job.note = Some(why.to_owned().into());
        }
        cx.notify();
    }

    /// A chat's changes were looked at, or could not be.
    pub(super) fn team_reviewed(&mut self, id: u64, cx: &mut Context<Self>) {
        let changed: Option<Vec<String>> = (self.chat(id))
            .and_then(|chat| chat.review.as_ref())
            .map(|work| work.files.iter().map(|f| f.path.display()).collect());
        let Some(team) = &mut self.team else {
            return;
        };
        let (window, checker, check) = (team.window, team.checker.clone(), team.check);
        let Stage::Working(work) = &mut team.stage else {
            return;
        };
        let plan = work.plan.clone();
        let Some((index, job)) = work.job_of(id).filter(|(_, j)| j.state == State::Saving) else {
            return;
        };
        let part = &plan.parts[index];
        let Some(changed) = changed else {
            return self.stuck(id, "Its changes could not be looked at.", cx);
        };
        let beyond = split::beyond(part, &changed);
        job.note = (!beyond.is_empty()).then(|| {
            let more = beyond.len().saturating_sub(3);
            let more = match more {
                0 => String::new(),
                n => format!(" and {n} more"),
            };
            let named = beyond.iter().take(3).copied().collect::<Vec<_>>();
            format!("It also changed {}{more}.", named.join(", ")).into()
        });
        if changed.is_empty() {
            job.state = State::Empty;
            job.note = Some("It changed no files: its chat says why.".into());
        } else if check {
            job.state = State::Checking;
            if !self.start_check(id, task_of(&plan, part), checker, window, cx) {
                self.team_checked(id, cx);
            }
        } else {
            job.state = State::Ready;
        }
        self.advance_team(cx);
        cx.notify();
    }

    /// The check of a chat's work is over, or did not come about.
    pub(super) fn team_checked(&mut self, id: u64, cx: &mut Context<Self>) {
        let verdict = match self.chat(id).and_then(|chat| chat.check.as_ref()) {
            Some(Check::Done { verdict, .. }) => Some(verdict.clone()),
            _ => None,
        };
        let Some((_, job)) = self.working().and_then(|work| work.job_of(id)) else {
            return;
        };
        if job.state != State::Checking {
            return;
        }
        let kept = job.note.take();
        job.verdict = verdict.clone();
        let (state, note) = match verdict {
            Some(Verdict::Fine) => (State::Ready, "Checked: nothing was found.".to_owned()),
            Some(Verdict::Problems(found)) if job.fixes < FIXES => {
                job.fixes += 1;
                let note = format!("The check found {}.", problems(found.len()));
                (State::Fixing, note)
            }
            Some(Verdict::Problems(found)) => {
                let found = problems(found.len());
                let note = format!("A second check found {found}: read them in its chat.");
                (State::Ready, note)
            }
            Some(Verdict::Unclear) => {
                let note = "The check gave no clear answer: read it in the checker's chat.";
                (State::Ready, note.to_owned())
            }
            None => (State::Ready, "It was not checked.".to_owned()),
        };
        job.state = state;
        job.note = Some(match kept {
            Some(kept) => format!("{note} {kept}").into(),
            None => note.into(),
        });
        if state == State::Fixing && !self.send_findings(id, cx) {
            self.stuck(
                id,
                "Its agent is gone, so what was found is not repaired.",
                cx,
            );
        }
        self.advance_team(cx);
        cx.notify();
    }

    /// A chat was closed.
    pub(super) fn team_lost(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(team) = &mut self.team else {
            return;
        };
        match &mut team.stage {
            Stage::Planning(chat) if *chat == id => {
                team.stage = Stage::Writing;
                team.error = Some("The chat that made the plan was closed.".into());
            }
            Stage::Working(work) => {
                if let Some((_, job)) = work.job_of(id) {
                    job.chat = None;
                    // One that waits (its chat was only opened again) still does.
                    if !job.state.is_over() && job.state != State::Waiting {
                        job.state = State::Stuck;
                        job.note = Some("Its chat was closed.".into());
                    }
                }
                self.advance_team(cx);
            }
            _ => {}
        }
        cx.notify();
    }

    /// Stops all agents of the task. Parts not begun wait.
    pub(super) fn stop_team(&mut self, cx: &mut Context<Self>) {
        let mut chats = Vec::new();
        match self.team.as_mut().map(|team| &mut team.stage) {
            Some(Stage::Planning(id)) => chats.push(*id),
            Some(Stage::Working(work)) => {
                work.paused = true;
                chats.extend(work.jobs.iter().filter_map(|job| job.chat));
            }
            _ => {}
        }
        let checks = (chats.iter()).filter_map(|&id| match &self.chat(id)?.check {
            Some(Check::Running { by, .. }) => *by,
            _ => None,
        });
        let checks: Vec<_> = checks.collect();
        for id in chats.into_iter().chain(checks) {
            if let Some(chat) = self.chat(id) {
                chat.panel.clone().update(cx, |p, cx| p.stop_turn(cx));
            }
        }
        cx.notify();
    }

    /// Starts part `index` again, which needs the user and has no chat.
    pub(super) fn restart_part(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(job) = self.working().and_then(|work| work.jobs.get_mut(index)) else {
            return;
        };
        if job.state != State::Stuck || job.chat.is_some() {
            return;
        }
        job.state = State::Waiting;
        job.again = job.copy.is_some();
        job.note = None;
        self.advance_team(cx);
        cx.notify();
    }

    /// Goes on with the parts that wait.
    pub(super) fn resume_team(&mut self, cx: &mut Context<Self>) {
        if let Some(work) = self.working() {
            work.paused = false;
            work.note = None;
        }
        self.advance_team(cx);
        cx.notify();
    }

    // ---------------------------------------------------------------- the result

    /// The copies of the parts that are done, in the plan's order.
    fn finished(&self) -> Vec<(String, WorkCopy)> {
        let Some(Stage::Working(work)) = self.team.as_ref().map(|t| &t.stage) else {
            return Vec::new();
        };
        (work.jobs.iter().zip(&work.plan.parts))
            .filter(|(job, _)| job.state == State::Ready)
            .filter_map(|(job, part)| Some((part.title.clone(), job.copy.clone()?)))
            .collect()
    }

    /// Merges the finished parts in a new copy, and shows it.
    pub(super) fn put_together(&mut self, cx: &mut Context<Self>) {
        let parts = self.finished();
        if parts.is_empty() || !self.has_room(cx) {
            return;
        }
        let place = match self.place(cx) {
            Ok(place) => place,
            Err(why) => return self.say(why, cx),
        };
        let Some(work) = self.working() else {
            return;
        };
        if matches!(work.together, Together::Making) || work.is_running() {
            return;
        }
        work.together = Together::Making;
        cx.spawn(async move |this, cx| {
            let made = cx
                .background_spawn(async move {
                    let cancel = Cancel::default();
                    let copies::Gathered { copy, left_out } =
                        copies::gather(&place.git, &place.root, &place.folder, &parts, &cancel)?;
                    Ok::<_, GitError>((copy, left_out))
                })
                .await;
            this.update(cx, |this, cx| {
                let together = match &made {
                    Ok((_, left_out)) => Together::Done {
                        left_out: left_out.clone(),
                    },
                    Err(_) => Together::No,
                };
                if let Some(work) = this.working() {
                    work.together = together;
                }
                match made {
                    Ok((copy, _)) => {
                        let shown = this.panel().clone();
                        let (id, panel) = this.seat(Seat::Copy(copy), cx);
                        panel.update(cx, |p, cx| {
                            p.take_agents(&shown, cx);
                            p.name("All parts together".into(), cx);
                        });
                        this.show_chat(id, cx);
                        this.review(id, cx);
                    }
                    Err(err) => this.say(format!("The parts were not put together: {err}"), cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Deletes the copies of all parts, after asking, and closes their chats.
    pub(super) fn delete_parts(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(work) = self.working().filter(|work| !work.is_running()) else {
            return;
        };
        let parts: Vec<_> = (work.jobs.iter())
            .filter_map(|job| Some((job.copy.clone()?, job.chat)))
            .collect();
        if !parts.is_empty() {
            self.remove_copies(parts, "Delete the copies of all parts?".into(), window, cx);
        }
    }

    /// Chooses the agent for the work, or for the checks.
    pub(super) fn choose_agent(&mut self, checks: bool, id: SharedString, cx: &mut Context<Self>) {
        if let Some(team) = &mut self.team {
            match checks {
                true => team.checker = id,
                false => {
                    // Until they are chosen apart, one agent does both.
                    if team.checker == team.worker {
                        team.checker = id.clone();
                    }
                    team.worker = id;
                }
            }
            cx.notify();
        }
    }
}

/// The parts of `plan` that are `wanted`, with what they need counted anew; `None` if no
/// part is.
fn chosen(plan: &Plan, wanted: &[bool]) -> Result<Option<Plan>, String> {
    let mut new = Vec::with_capacity(plan.parts.len());
    let mut count = 0;
    for i in 0..plan.parts.len() {
        let on = wanted.get(i) == Some(&true);
        new.push(on.then_some(count));
        count += usize::from(on);
    }
    let mut parts = Vec::with_capacity(count);
    for (part, _) in plan.parts.iter().zip(&new).filter(|(_, at)| at.is_some()) {
        let mut part = part.clone();
        let mut needs = Vec::with_capacity(part.needs.len());
        for &need in &part.needs {
            match new.get(need).copied().flatten() {
                Some(at) => needs.push(at),
                None => {
                    let other = plan.parts.get(need).map_or("", |p| p.title.as_str());
                    return Err(format!(
                        "“{}” needs “{other}”: choose that one as well.",
                        part.title
                    ));
                }
            }
        }
        part.needs = needs;
        parts.push(part);
    }
    Ok((!parts.is_empty()).then(|| Plan {
        parts,
        shared: plan.shared.clone(),
        reason: plan.reason.clone(),
    }))
}

fn problems(count: usize) -> String {
    match count {
        1 => "1 problem".into(),
        n => format!("{n} problems"),
    }
}

/// The question before copies are deleted.
pub(super) fn delete_words(unique: bool, several: bool) -> (PromptLevel, &'static str) {
    match (unique, several) {
        (true, false) => (
            PromptLevel::Critical,
            "It has changes that are not in your branch. They will be lost: this can't be undone.",
        ),
        (true, true) => (
            PromptLevel::Critical,
            "Some have changes that are not in your branch. They will be lost: this can't be \
             undone. After Bring In, commit first.",
        ),
        (false, _) => (PromptLevel::Info, "Your branch has everything in it."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn working(states: &[State]) -> Working {
        let part = Part {
            title: "A".into(),
            task: "Do A.".into(),
            files: Vec::new(),
            needs: Vec::new(),
        };
        Working {
            goal: "All".into(),
            plan: Plan {
                parts: vec![part; states.len()],
                shared: String::new(),
                reason: String::new(),
            },
            jobs: (states.iter())
                .map(|&state| Job {
                    state,
                    // Those that are over have something to build on.
                    copy: state.is_over().then(|| WorkCopy {
                        root: "/c/copy".into(),
                        branch: "agent/copy".into(),
                    }),
                    ..Job::new()
                })
                .collect(),
            making: false,
            paused: false,
            together: Together::No,
            note: None,
        }
    }

    #[test]
    fn a_part_waits_for_the_parts_it_needs() {
        use State::*;
        let mut work = working(&[Working, Waiting, Waiting, Waiting]);
        work.plan.parts[1].needs = vec![0];
        work.plan.parts[2].needs = vec![0, 1];
        // The one that needs nothing goes first, though it is last.
        assert_eq!(work.next(), Some(3));
        assert_eq!(work.waits_for(2).collect::<Vec<_>>(), [0, 1]);
        work.jobs[3].state = Working;
        assert_eq!(work.next(), None);

        // Needing the user is not being done.
        work.jobs[0].state = Stuck;
        assert_eq!(work.next(), None);
        work.jobs[0].state = Ready;
        work.jobs[0].copy = Some(WorkCopy {
            root: "/c/1".into(),
            branch: "agent/copy-1".into(),
        });
        assert_eq!(work.next(), Some(1));
        work.jobs[1].state = Checking;
        assert_eq!(work.waits_for(2).collect::<Vec<_>>(), [1]);
        assert_eq!(work.next(), None);
        // Done, and nothing to bring in, still counts: its copy is there.
        work.jobs[1].state = Empty;
        work.jobs[1].copy = work.jobs[0].copy.clone();
        assert_eq!(work.next(), Some(2));
        // A copy that was deleted can't be built on.
        work.jobs[1].copy = None;
        assert_eq!(work.next(), None);
        // Three at a time, needs or not.
        let mut work = working(&[Ready, Working, Working, Working, Waiting]);
        work.plan.parts[4].needs = vec![0];
        assert_eq!(work.next(), None);
        work.jobs[3].state = Ready;
        assert_eq!(work.next(), Some(4));
    }

    #[test]
    fn what_a_chosen_part_needs_is_counted_anew() {
        let mut plan = working(&[State::Waiting; 4]).plan;
        for (i, title) in ["A", "B", "C", "D"].iter().enumerate() {
            plan.parts[i].title = (*title).into();
        }
        plan.parts[2].needs = vec![1];
        plan.parts[3].needs = vec![0, 2];
        let chosen_ = chosen(&plan, &[false, true, true, false]).unwrap().unwrap();
        let titles: Vec<_> = chosen_.parts.iter().map(|p| p.title.as_str()).collect();
        assert_eq!(titles, ["B", "C"]);
        assert_eq!(chosen_.parts[1].needs, [0]);
        let all = chosen(&plan, &[true; 4]).unwrap().unwrap();
        assert_eq!(all.parts[3].needs, [0, 2]);
        let error = chosen(&plan, &[false, false, true, false]).unwrap_err();
        assert!(error.contains("“C” needs “B”"), "{error}");
        assert_eq!(chosen(&plan, &[false; 4]), Ok(None));
    }

    #[test]
    fn few_agents_work_at_once() {
        use State::*;
        assert_eq!(working(&[Waiting, Waiting]).next(), Some(0));
        assert_eq!(working(&[Working, Checking, Fixing, Waiting]).next(), None);
        // One that needs the user keeps no other from starting.
        assert_eq!(working(&[Working, Stuck, Fixing, Waiting]).next(), Some(3));
        assert_eq!(working(&[Ready, Empty]).next(), None);
        let mut work = working(&[Waiting]);
        work.paused = true;
        assert_eq!(work.next(), None);
        work.paused = false;
        work.making = true;
        assert_eq!(work.next(), None);
        assert!(work.is_running());
    }

    #[test]
    fn a_part_comes_back_where_its_conversation_can() {
        use State::*;
        let uuid = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
        let claude = Talk {
            agent: "claude-code".into(),
            protocol: Protocol::ClaudeCode,
            id: Some(uuid.into()),
        };
        let mut job = working(&[Ready]).jobs.remove(0);
        job.talk = Some(claude.clone());
        // Finished, or waiting, or needing the user: its chat can be opened again.
        for state in [Ready, Empty, Waiting, Stuck] {
            job.state = state;
            assert_eq!(job.can_come_back(), Some(&claude), "{state:?}");
        }
        // Not while something is at it, nor when its chat is open, nor without its copy.
        for state in [Working, Saving, Checking, Fixing] {
            job.state = state;
            assert_eq!(job.can_come_back(), None, "{state:?}");
        }
        job.state = Ready;
        job.chat = Some(4);
        assert_eq!(job.can_come_back(), None);
        job.chat = None;
        let copy = job.copy.take();
        assert_eq!(job.can_come_back(), None);
        job.copy = copy;
        // An agent that can't continue a conversation.
        job.talk = Some(Talk {
            id: None,
            ..claude.clone()
        });
        assert_eq!(job.can_come_back(), None);
    }

    #[test]
    fn a_part_started_again_goes_on_in_its_conversation() {
        let uuid = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";
        let mut job = working(&[State::Ready]).jobs.remove(0);
        job.state = State::Waiting;
        job.talk = Some(Talk {
            agent: "claude-code".into(),
            protocol: Protocol::ClaudeCode,
            id: Some(uuid.into()),
        });
        let claude = |id: &str| (id == "claude-code").then_some(Protocol::ClaudeCode);
        let resume = GoOn::Resume {
            agent: "claude-code".into(),
            conversation: uuid.into(),
        };
        assert_eq!(going_on(&job, false, claude), resume);
        // Its chat is open: there, whatever was kept.
        job.chat = Some(7);
        assert_eq!(going_on(&job, true, claude), GoOn::InChat(7));
        // A chat it had that is gone is no chat.
        assert_eq!(going_on(&job, false, claude), resume);
        job.chat = None;
        // An agent that is not there, or is another kind of agent now: anew.
        assert_eq!(going_on(&job, false, |_| None), GoOn::Fresh);
        assert_eq!(going_on(&job, false, |_| Some(Protocol::Acp)), GoOn::Fresh);
        // Without its copy, or of an agent that can't continue one: anew, told of the
        // earlier work as before.
        let copy = job.copy.take();
        assert_eq!(going_on(&job, false, claude), GoOn::Fresh);
        job.copy = copy;
        if let Some(talk) = &mut job.talk {
            talk.id = None;
        }
        assert_eq!(going_on(&job, false, claude), GoOn::Fresh);
        job.talk = None;
        assert_eq!(going_on(&job, false, claude), GoOn::Fresh);
    }

    #[test]
    fn a_checker_knows_what_the_parts_agreed_on() {
        let mut work = working(&[State::Ready]);
        assert_eq!(task_of(&work.plan, &work.plan.parts[0]), "Do A.");
        work.plan.shared = "GET /a".into();
        assert!(task_of(&work.plan, &work.plan.parts[0]).ends_with("GET /a"));
    }
}
