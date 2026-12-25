//! A shared task outlives Knurl: it is kept in a small file of the project folder's
//! own, beside its tabs (`sessions/<hash of the folder>/agent-task.json`, see
//! [`session::FolderFile`]), and shown again when the folder is opened.
//!
//! - **Compared, not logged:** a moment after anything about the panel changed, the task as
//!   it is now is written down and compared with what was written last; only a difference
//!   is written, off the UI thread, in one step. Ending the task deletes the file.
//! - **What comes back:** the task, the plan, the agents chosen, each part with its copy,
//!   what its check found, and what was spent. Parts that were being done wait for the
//!   user, who starts them again; nothing starts by itself. A copy that is gone is said,
//!   and its part waits to be done again.
//! - **Chats come back as far as their agents can:** each part keeps the agent of its chat
//!   and that agent's conversation (Claude Code's session, or the session of an ACP agent
//!   that can load one). Open Its Chat shows it again in its copy, and a part started again
//!   goes on in it. Of an agent that can't, the part says so.
//! - **The file is untrusted:** it is bounded, read by the same strict rules as an agent's
//!   plan, and a copy in it counts only if git lists it among this repository's copies. A
//!   damaged file, or one of a newer Knurl, is left alone and reported.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use editor::Editor;
use git::copies::{self, WorkCopy};
use git::history::is_oid;
use gpui::{AppContext as _, Context, SharedString, Task};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use session::{FolderFile, Found};

use super::super::Talk;
use super::super::chats::AgentChats;
use super::super::launch::Protocol;
use super::super::split;
use super::{FIXES, Job, MAX_GOAL, Stage, State, Team, Together, Working};
use crate::untrusted_text::clean;

/// The version of the file written. One with a higher number is left alone.
const VERSION: u32 = 1;
/// The file's name, beside the folder's tabs.
const NAME: &str = "agent-task";
/// Largest file read or written. What is in it is bounded far below this.
const MAX_BYTES: u64 = 2 * 1024 * 1024;
/// Of agent ids, notes and paths, in bytes.
const MAX_ID: usize = 256;
/// Of the agent of a part's chat, as the settings allow them.
const MAX_AGENT: usize = 64;
const MAX_NOTE: usize = 2 * 1024;
const MAX_PATH: usize = 4 * 1024;
/// Dollars beyond this are no sum an agent reported.
const MAX_SPENT: f64 = 1e7;
/// How long after a change the task is compared with the file.
const KEEP_AFTER: Duration = Duration::from_millis(300);

// -------------------------------------------------------------------- the file

#[derive(Serialize, Deserialize)]
struct Head {
    version: u32,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    version: u32,
    goal: String,
    worker: String,
    checker: String,
    check: bool,
    freely: bool,
    spent: f64,
    /// Said under the task while it is written down.
    error: Option<String>,
    stage: SavedStage,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SavedStage {
    Writing,
    /// `plan` in the form the splitting agent answers with.
    Choosing {
        plan: Value,
        wanted: Vec<bool>,
    },
    Working {
        goal: String,
        plan: Value,
        jobs: Vec<SavedJob>,
        paused: bool,
        /// The parts were put together in a copy.
        together: bool,
        /// What the last start found. Written for those who read the file; not read back,
        /// since each start says what it finds itself.
        note: Option<String>,
    },
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct SavedJob {
    state: SavedState,
    copy: Option<SavedCopy>,
    start: Option<String>,
    fixes: u8,
    /// In the form the checking agent answers with.
    verdict: Option<Value>,
    again: bool,
    note: Option<String>,
    /// Not in files written before chats came back: those load without it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    talk: Option<SavedTalk>,
}

/// The agent of a part's chat, and its conversation if it can continue one.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct SavedTalk {
    agent: String,
    protocol: SavedProtocol,
    conversation: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SavedProtocol {
    Acp,
    ClaudeCode,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct SavedCopy {
    root: PathBuf,
    branch: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum SavedState {
    Waiting,
    Working,
    Saving,
    Checking,
    Fixing,
    Stuck,
    Ready,
    Empty,
}

impl From<State> for SavedState {
    fn from(state: State) -> Self {
        match state {
            State::Waiting => Self::Waiting,
            State::Working => Self::Working,
            State::Saving => Self::Saving,
            State::Checking => Self::Checking,
            State::Fixing => Self::Fixing,
            State::Stuck => Self::Stuck,
            State::Ready => Self::Ready,
            State::Empty => Self::Empty,
        }
    }
}

impl From<SavedState> for State {
    fn from(state: SavedState) -> Self {
        match state {
            SavedState::Waiting => Self::Waiting,
            SavedState::Working => Self::Working,
            SavedState::Saving => Self::Saving,
            SavedState::Checking => Self::Checking,
            SavedState::Fixing => Self::Fixing,
            SavedState::Stuck => Self::Stuck,
            SavedState::Ready => Self::Ready,
            SavedState::Empty => Self::Empty,
        }
    }
}

/// The task as it is now, for the file; `None` when there is nothing worth keeping.
fn snapshot(team: &Team, goal: &str, spent: f64) -> Option<Saved> {
    let note = |note: &Option<SharedString>| note.as_ref().map(|n| n.to_string());
    let (stage, error) = match &team.stage {
        Stage::Writing if goal.trim().is_empty() => return None,
        Stage::Writing => (SavedStage::Writing, note(&team.error)),
        // Its chat does not come back: the task is split again.
        Stage::Planning(_) => (
            SavedStage::Writing,
            Some("It was being split when Knurl closed: split it again.".into()),
        ),
        Stage::Choosing { plan, wanted } => (
            SavedStage::Choosing {
                plan: split::plan_value(plan),
                wanted: wanted.clone(),
            },
            None,
        ),
        Stage::Working(work) => (
            SavedStage::Working {
                goal: work.goal.clone(),
                plan: split::plan_value(&work.plan),
                jobs: work.jobs.iter().map(saved_job).collect(),
                paused: work.paused,
                together: !matches!(work.together, Together::No),
                note: note(&work.note),
            },
            None,
        ),
    };
    Some(Saved {
        version: VERSION,
        goal: goal.to_owned(),
        worker: team.worker.to_string(),
        checker: team.checker.to_string(),
        check: team.check,
        freely: team.freely,
        spent,
        error,
        stage,
    })
}

fn saved_job(job: &Job) -> SavedJob {
    SavedJob {
        state: job.state.into(),
        copy: (job.copy.as_ref()).map(|copy| SavedCopy {
            root: copy.root.clone(),
            branch: copy.branch.clone(),
        }),
        start: job.start.clone(),
        fixes: job.fixes,
        verdict: job.verdict.as_ref().map(split::verdict_value),
        // A part being done now is one that was begun, when it comes back.
        again: job.again || (job.state.is_running() && job.copy.is_some()),
        note: job.note.as_ref().map(|n| n.to_string()),
        talk: job.talk.as_ref().map(|talk| SavedTalk {
            agent: talk.agent.to_string(),
            protocol: match talk.protocol {
                Protocol::Acp => SavedProtocol::Acp,
                Protocol::ClaudeCode => SavedProtocol::ClaudeCode,
            },
            conversation: talk.id.clone(),
        }),
    }
}

/// A task read from the file and checked, before its copies are.
pub(in crate::agent_panel) struct Restored {
    goal: String,
    worker: SharedString,
    checker: SharedString,
    check: bool,
    freely: bool,
    spent: f64,
    error: Option<SharedString>,
    stage: Stage,
}

impl Restored {
    /// Whether it has copies that git has to vouch for first.
    fn has_copies(&self) -> bool {
        matches!(&self.stage, Stage::Working(work) if work.jobs.iter().any(|j| j.copy.is_some()))
    }
}

fn short(text: &str, most: usize) -> String {
    split::text(&Value::String(text.to_owned()), most)
}

fn id(text: &str) -> SharedString {
    let text: String = clean(text.trim())
        .chars()
        .filter(|c| !c.is_control())
        .collect();
    match text.len() <= MAX_ID {
        true => text.into(),
        false => SharedString::default(),
    }
}

/// Reads the file, or says why it can't be shown.
fn parse(bytes: &[u8]) -> Result<Restored, String> {
    let head: Head =
        serde_json::from_slice(bytes).map_err(|_| "Its file is damaged.".to_owned())?;
    if head.version > VERSION {
        return Err("It was written by a newer version of Knurl.".into());
    }
    if head.version != VERSION {
        return Err("Its file is damaged.".into());
    }
    let saved: Saved =
        serde_json::from_slice(bytes).map_err(|_| "Its file is damaged.".to_owned())?;
    check(saved)
}

/// Everything in `saved` read by the rules that hold for what an agent answers.
fn check(saved: Saved) -> Result<Restored, String> {
    let goal = clean(saved.goal.trim()).into_owned();
    if goal.len() > MAX_GOAL {
        return Err("Its task is too long.".into());
    }
    let plan = |value: &Value| {
        split::plan_from(value).map_err(|why| format!("Its plan can't be read: {why}"))
    };
    let stage = match saved.stage {
        SavedStage::Writing => Stage::Writing,
        SavedStage::Choosing {
            plan: value,
            wanted,
        } => {
            let plan = plan(&value)?;
            if wanted.len() != plan.parts.len() {
                return Err("Its file is damaged.".into());
            }
            Stage::Choosing { plan, wanted }
        }
        SavedStage::Working {
            goal: work_goal,
            plan: value,
            jobs,
            paused,
            together,
            note: _,
        } => {
            let plan = plan(&value)?;
            let work_goal = clean(work_goal.trim()).into_owned();
            if jobs.len() != plan.parts.len() || work_goal.len() > MAX_GOAL {
                return Err("Its file is damaged.".into());
            }
            let jobs = jobs.into_iter().map(job).collect::<Result<Vec<_>, _>>()?;
            let mut note = None;
            if together {
                note = Some(
                    "Before Knurl closed, the finished parts were put together in a copy. A \
                     new chat lists it with the other copies; Put Together makes another."
                        .into(),
                );
            }
            Stage::Working(Working {
                goal: work_goal,
                plan,
                jobs,
                making: false,
                paused,
                together: Together::No,
                note,
            })
        }
    };
    let spent = match saved.spent {
        spent if spent.is_finite() && (0.0..=MAX_SPENT).contains(&spent) => spent,
        _ => 0.,
    };
    Ok(Restored {
        goal,
        worker: id(&saved.worker),
        checker: id(&saved.checker),
        check: saved.check,
        freely: saved.freely,
        spent,
        error: saved.error.map(|e| short(&e, MAX_NOTE).into()),
        stage,
    })
}

fn job(saved: SavedJob) -> Result<Job, String> {
    let copy = match saved.copy {
        // Only a name to compare with git's list of copies, later.
        Some(copy)
            if copy.root.is_absolute()
                && copy.root.as_os_str().len() <= MAX_PATH
                && copy.branch.starts_with("agent/")
                && copy.branch.len() <= MAX_ID =>
        {
            Some(WorkCopy {
                root: copy.root,
                branch: copy.branch,
            })
        }
        Some(_) => return Err("Its file is damaged.".into()),
        None => None,
    };
    let start = match saved.start {
        Some(start) if is_oid(&start) => Some(start),
        Some(_) => return Err("Its file is damaged.".into()),
        None => None,
    };
    let talk = match saved.talk {
        Some(talk) => Some(talk_from(talk).ok_or("Its file is damaged.")?),
        None => None,
    };
    Ok(Job {
        state: saved.state.into(),
        chat: None,
        copy,
        start,
        fixes: saved.fixes.min(FIXES),
        verdict: saved.verdict.as_ref().map(split::verdict_from),
        again: saved.again,
        note: saved.note.map(|n| short(&n, MAX_NOTE).into()),
        talk,
    })
}

/// A part's agent and conversation, if both look like what they are: an agent id as the
/// settings allow them, and a conversation as its kind of agent writes them. It is passed
/// back to that agent later, so nothing else is taken.
fn talk_from(saved: SavedTalk) -> Option<Talk> {
    let agent = saved.agent;
    let agent_id = !agent.is_empty()
        && agent.len() <= MAX_AGENT
        && (agent.bytes()).all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    if !agent_id {
        return None;
    }
    let protocol = match saved.protocol {
        SavedProtocol::Acp => Protocol::Acp,
        SavedProtocol::ClaudeCode => Protocol::ClaudeCode,
    };
    let fits = |id: &str| match protocol {
        Protocol::ClaudeCode => claude_code::history::is_session_id(id),
        Protocol::Acp => acp::types::is_session_id(id),
    };
    let id = match saved.conversation {
        Some(id) if fits(&id) => Some(id),
        Some(_) => return None,
        None => None,
    };
    Some(Talk {
        agent: agent.into(),
        protocol,
        id,
    })
}

/// Settles what was going on when Knurl closed. `there`: the copies git lists for this
/// repository, whose folders are there.
fn settle(restored: &mut Restored, there: &[WorkCopy]) {
    let Stage::Working(work) = &mut restored.stage else {
        return;
    };
    let (mut stopped, mut gone) = (0, 0);
    for job in &mut work.jobs {
        // A finished part without a copy (a damaged file) is done again as well: nothing of
        // it could be brought in, and the parts after it would wait for it forever.
        let gone_copy = match &job.copy {
            Some(copy) => !there.contains(copy),
            None => job.state.is_over(),
        };
        if gone_copy {
            gone += 1;
            *job = Job {
                note: Some("Its copy is gone, so it is done again from the beginning.".into()),
                ..Job::new()
            };
            continue;
        }
        if job.state.is_running() || job.state == State::Stuck {
            stopped += 1;
            let was = match job.state {
                State::Stuck => "It needed you when Knurl closed",
                State::Working => "It was being done when Knurl closed",
                State::Fixing => "It was being repaired when Knurl closed",
                _ => "It was being checked when Knurl closed",
            };
            job.state = State::Waiting;
            job.again = job.copy.is_some();
            job.note = Some(format!("{was}. It starts again when you go on.").into());
        }
    }
    let mut said = Vec::new();
    if stopped > 0 {
        // Never by itself.
        work.paused = true;
        said.push(match stopped {
            1 => "One part stopped when Knurl closed.".to_owned(),
            n => format!("{n} parts stopped when Knurl closed."),
        });
    }
    if gone > 0 {
        work.paused = true;
        said.push(match gone {
            1 => "The copy of one part is gone.".to_owned(),
            n => format!("The copies of {n} parts are gone."),
        });
    }
    if !said.is_empty() {
        said.push("Nothing starts until you go on.".into());
        let before = work
            .note
            .take()
            .map(|n| format!(" {n}"))
            .unwrap_or_default();
        work.note = Some(format!("{}{before}", said.join(" ")).into());
    }
    // Nothing runs after a start, so a part that waits waits for the user: "Go On" is
    // shown only for a paused task. Else a file saved just before a part began, or a
    // damaged one, would leave it with no way to start.
    if work.jobs.iter().any(|job| job.state == State::Waiting) {
        work.paused = true;
    }
}

// -------------------------------------------------------------------- keeping it

/// The file of the open folder, and what this window knows of it.
pub(in crate::agent_panel) struct Keeping {
    file: Shared,
    /// The number of the last write asked for: writes run off the UI thread, and one that
    /// was asked for earlier never replaces one asked for later.
    asked: u64,
    /// What this window wrote last; `None` when it wrote nothing, or deleted it. A file it
    /// could not read is not its own until it writes another.
    written: Option<Vec<u8>>,
    /// Until the file was read, nothing is written.
    read: bool,
    saving: Option<Task<()>>,
    _reading: Option<Task<()>>,
    /// The copies of a task that came back are being looked for.
    looking: Option<Task<()>>,
    /// The last problem with writing it, said once.
    problem: Option<String>,
}

/// The file, for the UI thread and the threads that write it.
type Shared = Arc<Mutex<Ordered>>;

/// The file, and the number of the newest write that reached it.
struct Ordered {
    file: FolderFile,
    newest: u64,
}

/// One write: what to put in the file (`None`: delete it), and its number.
struct Write {
    file: Shared,
    number: u64,
    bytes: Option<Vec<u8>>,
}

impl Write {
    /// Writes it, unless a later one got there first.
    fn run(&self) -> anyhow::Result<()> {
        let mut ordered = lock(&self.file);
        if self.number <= ordered.newest {
            return Ok(());
        }
        // Counted also when it fails: an earlier one must not put older text back.
        ordered.newest = self.number;
        match self.bytes.as_deref() {
            Some(bytes) if bytes.len() as u64 > MAX_BYTES => anyhow::bail!("it is too large"),
            Some(bytes) => ordered.file.write(bytes),
            None => ordered.file.remove(),
        }
    }
}

fn base() -> Option<PathBuf> {
    Some(settings::config_dir()?.join("sessions"))
}

fn lock(file: &Mutex<Ordered>) -> std::sync::MutexGuard<'_, Ordered> {
    file.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AgentChats {
    /// Reads the task kept for the open folder, and keeps it from now on.
    pub(in crate::agent_panel) fn load_team(&mut self, cx: &mut Context<Self>) {
        self.saved_team = None;
        let (Some(root), Some(base)) = (self.root.clone(), base()) else {
            return;
        };
        let file = Arc::new(Mutex::new(Ordered {
            file: FolderFile::new(&base, &root, NAME),
            newest: 0,
        }));
        let reading = cx.spawn({
            let file = file.clone();
            async move |this, cx| {
                let found = cx
                    .background_spawn(async move { lock(&file).file.read(MAX_BYTES) })
                    .await;
                this.update(cx, |this, cx| this.team_read(found, cx)).ok();
            }
        });
        self.kept = Some(Keeping {
            file,
            asked: 0,
            written: None,
            read: false,
            saving: None,
            _reading: Some(reading),
            looking: None,
            problem: None,
        });
    }

    fn team_read(&mut self, found: anyhow::Result<Found>, cx: &mut Context<Self>) {
        let Some(kept) = &mut self.kept else {
            return;
        };
        kept.read = true;
        let why = match found {
            Ok(Found::Nothing) => return,
            // That one shows it.
            Ok(Found::Elsewhere) => return,
            Ok(Found::Bytes(bytes)) => match parse(&bytes) {
                Ok(restored) => {
                    self.saved_team = Some(restored);
                    return self.restore_team(cx);
                }
                Err(why) => why,
            },
            Err(err) => format!("Its file can't be read: {err:#}."),
        };
        self.team_note = Some(
            format!(
                "The shared task from last time is not shown. {why} It is replaced when you \
                 share another task here."
            )
            .into(),
        );
        cx.notify();
    }

    /// Shows the task that was read, once its copies are known.
    pub(in crate::agent_panel) fn restore_team(&mut self, cx: &mut Context<Self>) {
        if self.saved_team.is_none() || self.kept.as_ref().is_none_or(|k| k.looking.is_some()) {
            return;
        }
        if self.team.is_some() {
            // Another was begun meanwhile, and replaces it.
            self.saved_team = None;
            return;
        }
        if !self.saved_team.as_ref().is_some_and(Restored::has_copies) {
            if let Some(mut restored) = self.saved_team.take() {
                settle(&mut restored, &[]);
                self.install_team(restored, cx);
            }
            return;
        }
        // Until Source Control knows the repository: it calls again then.
        let Ok(place) = self.place(cx) else {
            return;
        };
        let looking = cx.spawn(async move |this, cx| {
            let there = cx
                .background_spawn(async move {
                    let listed = copies::list(&place.git, &place.root, &place.folder);
                    let mut listed = listed.map_err(|err| err.to_string())?;
                    listed.retain(|copy| copy.root.is_dir());
                    Ok::<_, String>(listed)
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(kept) = &mut this.kept {
                    kept.looking = None;
                }
                let Some(mut restored) = this.saved_team.take() else {
                    return;
                };
                match there {
                    Ok(there) => {
                        settle(&mut restored, &there);
                        this.install_team(restored, cx);
                    }
                    Err(err) => {
                        // Not shown without its copies, and not forgotten either.
                        this.saved_team = Some(restored);
                        this.team_note = Some(
                            format!(
                                "The shared task from last time can't be shown, since its \
                                 copies could not be listed: {err}. Open the folder again to \
                                 try once more."
                            )
                            .into(),
                        );
                        cx.notify();
                    }
                }
            })
            .ok();
        });
        if let Some(kept) = &mut self.kept {
            kept.looking = Some(looking);
        }
    }

    fn install_team(&mut self, restored: Restored, cx: &mut Context<Self>) {
        if self.team.is_some() {
            return;
        }
        let goal = cx.new(|cx| Editor::text_box_with(&restored.goal, cx));
        let _goal = cx.observe(&goal, |this, _, cx| this.keep_team(cx));
        self.team = Some(Team {
            window: self.window,
            goal,
            agents: Vec::new(),
            worker: restored.worker,
            checker: restored.checker,
            check: restored.check,
            freely: restored.freely,
            stage: restored.stage,
            error: restored.error,
            spent: restored.spent,
            _goal,
        });
        self.offer_agents(cx);
        self.set_board(true, cx);
        cx.notify();
    }

    /// Forgets the task from last time that waits for its repository.
    pub(in crate::agent_panel) fn forget_saved_team(&mut self, cx: &mut Context<Self>) {
        self.saved_team = None;
        self.team_note = None;
        if let Some(kept) = &mut self.kept {
            kept.looking = None;
            // Something is on disk, so that the next look deletes it.
            kept.written = Some(Vec::new());
        }
        self.keep_team(cx);
        cx.notify();
    }

    /// Something changed: a moment later the task is compared with the file.
    pub(in crate::agent_panel) fn keep_team(&mut self, cx: &mut Context<Self>) {
        let waits = self.saved_team.is_some();
        let Some(kept) = &mut self.kept else {
            return;
        };
        if !kept.read || waits || kept.saving.is_some() {
            return;
        }
        kept.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEEP_AFTER).await;
            let work = this.update(cx, |this, cx| this.team_to_write(cx));
            let Ok(work) = work else {
                return;
            };
            let Some(work) = work else {
                this.update(cx, |this, _| {
                    if let Some(kept) = &mut this.kept {
                        kept.saving = None;
                    }
                })
                .ok();
                return;
            };
            let (written, work) = cx.background_spawn(async move { (work.run(), work) }).await;
            let bytes = work.bytes;
            this.update(cx, |this, cx| {
                let Some(kept) = &mut this.kept else {
                    return;
                };
                kept.saving = None;
                // Also when it failed: tried again when something changes, not before.
                kept.written = bytes;
                let problem = written.err().map(|err| format!("{err:#}"));
                if problem.is_some() && problem != kept.problem {
                    this.team_note = (problem.as_ref()).map(|why| {
                        format!("The shared task is not kept for the next start: {why}.").into()
                    });
                    cx.notify();
                }
                if let Some(kept) = &mut this.kept {
                    kept.problem = problem;
                }
                // What changed while it was written.
                this.keep_team(cx);
            })
            .ok();
        }));
    }

    /// The file and what to put in it (`None`: delete it), if that differs from what was
    /// written last.
    fn team_to_write(&mut self, cx: &mut Context<Self>) -> Option<Write> {
        let bytes = self.team_bytes(cx);
        let kept = self.kept.as_mut()?;
        if bytes == kept.written {
            return None;
        }
        kept.asked += 1;
        Some(Write {
            file: kept.file.clone(),
            number: kept.asked,
            bytes,
        })
    }

    fn team_bytes(&self, cx: &mut Context<Self>) -> Option<Vec<u8>> {
        let team = self.team.as_ref()?;
        let goal = team.goal.read(cx).text();
        let saved = snapshot(team, &goal, self.team_cost(cx))?;
        serde_json::to_vec(&saved).ok()
    }

    /// Writes the task of the folder that is being left, if it changed since, and lets go
    /// of its file.
    pub(in crate::agent_panel) fn keep_last_team(&mut self, cx: &mut Context<Self>) {
        let Some(kept) = &self.kept else {
            return;
        };
        if !kept.read || self.saved_team.is_some() {
            self.kept = None;
            return;
        }
        let work = self.team_to_write(cx);
        self.kept = None;
        if let Some(work) = work {
            cx.background_spawn(async move {
                let _ = work.run();
            })
            .detach();
        }
    }

    /// The window is closing (or Knurl quitting): what changed since the last write is
    /// written now, not a moment later, since the panel goes with the window. On the UI
    /// thread, like the window's tabs at that moment: the file is small and bounded.
    pub(crate) fn keep_team_now(&mut self, cx: &mut Context<Self>) {
        let ready = self.kept.as_ref().is_some_and(|kept| kept.read) && self.saved_team.is_none();
        if let Some(work) = ready.then(|| self.team_to_write(cx)).flatten() {
            let written = work.run();
            if let Some(kept) = &mut self.kept {
                kept.written = work.bytes;
                kept.problem = written.err().map(|err| format!("{err:#}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_panel::split::{Finding, Part, Plan, Verdict};
    use std::path::Path;

    fn tests_copy(n: usize) -> WorkCopy {
        let root = std::env::temp_dir()
            .join("copies")
            .join(format!("copy-{n}"));
        WorkCopy {
            root,
            branch: format!("agent/copy-{n}"),
        }
    }

    fn work() -> Working {
        let part = |title: &str, needs: Vec<usize>| Part {
            title: title.into(),
            task: format!("Do {title}."),
            files: vec!["src/".into()],
            needs,
        };
        let job = |state: State, copy: Option<WorkCopy>| Job {
            state,
            copy,
            ..Job::new()
        };
        let mut jobs = vec![
            job(State::Ready, Some(tests_copy(1))),
            job(State::Working, Some(tests_copy(2))),
            job(State::Ready, Some(tests_copy(3))),
            job(State::Waiting, None),
            job(State::Stuck, None),
        ];
        jobs[0].verdict = Some(Verdict::Problems(vec![Finding {
            place: "a.rs:1".into(),
            problem: "Panics.".into(),
        }]));
        jobs[0].fixes = 1;
        jobs[0].note = Some("Checked.".into());
        jobs[1].start = Some("a".repeat(40));
        jobs[2].verdict = Some(Verdict::Unclear);
        Working {
            goal: "All of it".into(),
            plan: Plan {
                parts: vec![
                    part("A", vec![]),
                    part("B", vec![0]),
                    part("C", vec![]),
                    part("D", vec![1, 2]),
                    part("E", vec![]),
                ],
                shared: "GET /a".into(),
                reason: "Because.".into(),
            },
            jobs,
            making: true,
            paused: false,
            together: Together::No,
            note: None,
        }
    }

    fn saved(stage: Stage) -> Saved {
        let saved = Saved {
            version: VERSION,
            goal: "All of it".into(),
            worker: "claude".into(),
            checker: "gemini".into(),
            check: true,
            freely: false,
            spent: 1.25,
            error: None,
            stage: SavedStage::Writing,
        };
        let stage = match stage {
            Stage::Working(work) => SavedStage::Working {
                goal: work.goal.clone(),
                plan: split::plan_value(&work.plan),
                jobs: work.jobs.iter().map(saved_job).collect(),
                paused: work.paused,
                together: false,
                note: None,
            },
            _ => SavedStage::Writing,
        };
        Saved { stage, ..saved }
    }

    fn bytes(saved: &Saved) -> Vec<u8> {
        serde_json::to_vec(saved).unwrap()
    }

    #[test]
    fn a_part_that_waits_can_always_be_started_after_a_start() {
        let mut work = work();
        work.jobs.truncate(1);
        work.jobs.push(Job::new());
        work.plan.parts.truncate(2);
        work.plan.parts[1].needs.clear();
        assert!(!work.paused);
        let mut restored = parse(&bytes(&saved(Stage::Working(work)))).unwrap();
        settle(&mut restored, &[tests_copy(1)]);
        let Stage::Working(back) = &restored.stage else {
            panic!("working expected");
        };
        assert_eq!(back.jobs[1].state, State::Waiting);
        assert!(back.paused);

        // All done: nothing to go on with, so it is not paused.
        let mut done = self::work();
        done.jobs.truncate(1);
        done.plan.parts.truncate(1);
        let mut restored = parse(&bytes(&saved(Stage::Working(done)))).unwrap();
        settle(&mut restored, &[tests_copy(1)]);
        let Stage::Working(back) = &restored.stage else {
            panic!("working expected");
        };
        assert!(!back.paused);
    }

    #[test]
    fn a_task_comes_back_as_it_was() {
        let file = saved(Stage::Working(work()));
        let mut restored = parse(&bytes(&file)).unwrap();
        assert_eq!(
            (restored.worker.as_ref(), restored.checker.as_ref()),
            ("claude", "gemini")
        );
        assert_eq!(
            (restored.check, restored.freely, restored.spent),
            (true, false, 1.25)
        );
        assert!(restored.has_copies());
        settle(
            &mut restored,
            &[tests_copy(1), tests_copy(2), tests_copy(3)],
        );
        let Stage::Working(back) = &restored.stage else {
            panic!("working expected");
        };
        let before = work();
        assert_eq!(back.plan, before.plan);
        assert_eq!(back.goal, before.goal);
        assert!(!back.making);
        // Finished parts stay finished, with what was found.
        assert_eq!(back.jobs[0].state, State::Ready);
        assert_eq!(back.jobs[0].verdict, before.jobs[0].verdict);
        assert_eq!(back.jobs[0].fixes, 1);
        assert_eq!(back.jobs[0].copy, Some(tests_copy(1)));
        assert_eq!(back.jobs[2].verdict, Some(Verdict::Unclear));
        // One that was being done waits, and its agent will be told.
        assert_eq!(back.jobs[1].state, State::Waiting);
        assert!(back.jobs[1].again);
        assert_eq!(back.jobs[1].start, before.jobs[1].start);
        assert!(
            back.jobs[1]
                .note
                .as_ref()
                .unwrap()
                .contains("being done when Knurl closed")
        );
        // Needing the user, it waits too; one that waited is as it was.
        assert_eq!(back.jobs[4].state, State::Waiting);
        assert!(!back.jobs[4].again);
        assert_eq!(back.jobs[3].note, None);
        // Nothing starts by itself.
        assert!(back.paused);
        assert!(back.note.as_ref().unwrap().contains("2 parts stopped"));
        assert_eq!(back.next(), None);

        // Written again, the same.
        let again = saved(Stage::Working(match restored.stage {
            Stage::Working(work) => work,
            _ => unreachable!(),
        }));
        let mut twice = parse(&bytes(&again)).unwrap();
        settle(&mut twice, &[tests_copy(1), tests_copy(2), tests_copy(3)]);
        let Stage::Working(twice) = twice.stage else {
            panic!("working expected");
        };
        assert_eq!(twice.jobs[1].start, before.jobs[1].start);
        assert!(twice.jobs[1].again);
        // What the last start found is not said again: nothing stopped this time.
        assert_eq!(twice.note, None);
        assert!(twice.paused);
    }

    #[test]
    fn a_copy_that_is_gone_is_said_and_its_part_waits() {
        let mut restored = parse(&bytes(&saved(Stage::Working(work())))).unwrap();
        // Copy 1 is gone; copy 3 is there under another branch: no copy of this part.
        let mut other = tests_copy(3);
        other.branch = "agent/copy-9".into();
        settle(&mut restored, &[tests_copy(2), other]);
        let Stage::Working(back) = &restored.stage else {
            panic!("working expected");
        };
        for gone in [0, 2] {
            let job = &back.jobs[gone];
            assert_eq!(
                (job.state, &job.copy, &job.verdict),
                (State::Waiting, &None, &None)
            );
            assert!(job.note.as_ref().unwrap().contains("copy is gone"));
        }
        assert!(back.paused);
        assert!(
            back.note
                .as_ref()
                .unwrap()
                .contains("copies of 2 parts are gone")
        );
        // What needed them waits for them again.
        assert_eq!(back.waits_for(3).collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn a_finished_part_without_a_copy_is_done_again() {
        let mut file = saved(Stage::Working(work()));
        if let SavedStage::Working { jobs, .. } = &mut file.stage {
            jobs[0].copy = None;
        }
        let mut restored = parse(&bytes(&file)).unwrap();
        settle(&mut restored, &[tests_copy(2), tests_copy(3)]);
        let Stage::Working(back) = &restored.stage else {
            panic!("working expected");
        };
        assert_eq!(back.jobs[0].state, State::Waiting);
        assert!(back.jobs[0].note.as_ref().unwrap().contains("copy is gone"));
        assert_eq!(back.jobs[2].state, State::Ready);
    }

    #[test]
    fn a_damaged_file_is_refused_and_never_a_crash() {
        let good = bytes(&saved(Stage::Working(work())));
        let text = String::from_utf8(good.clone()).unwrap();
        let newer = text.replacen("\"version\":1", "\"version\":2", 1);
        assert!(
            parse(newer.as_bytes())
                .err()
                .unwrap()
                .contains("newer version")
        );
        for (bad, why) in [
            (b"".to_vec(), "damaged"),
            (b"null".to_vec(), "damaged"),
            (b"{\"version\": 0}".to_vec(), "damaged"),
            (b"{\"version\": 1}".to_vec(), "damaged"),
            (good[..good.len() / 2].to_vec(), "damaged"),
            (good.iter().map(|b| b ^ 0x5a).collect(), "damaged"),
            (
                text.replacen("\"needs\":[]", "\"needs\":[5]", 1)
                    .into_bytes(),
                "comes after it",
            ),
            (
                text.replacen("\"needs\":[1]", "\"needs\":[2]", 1)
                    .into_bytes(),
                "itself",
            ),
            (
                text.replacen("\"branch\":\"agent/copy-1\"", "\"branch\":\"main\"", 1)
                    .into_bytes(),
                "damaged",
            ),
            (
                text.replacen(&format!("\"{}\"", "a".repeat(40)), "\"HEAD\"", 1)
                    .into_bytes(),
                "damaged",
            ),
            (
                text.replacen("\"state\":\"ready\"", "\"state\":\"won\"", 1)
                    .into_bytes(),
                "damaged",
            ),
        ] {
            assert_ne!(bad, good);
            let error = parse(&bad).err().unwrap();
            assert!(error.contains(why), "{error}");
        }
        // Parts and their jobs must match.
        let mut short = saved(Stage::Working(work()));
        if let SavedStage::Working { jobs, .. } = &mut short.stage {
            jobs.pop();
        }
        assert!(parse(&bytes(&short)).is_err());
    }

    #[test]
    fn what_is_read_is_bounded_and_cleaned() {
        let mut file = saved(Stage::Working(work()));
        file.spent = f64::MAX;
        file.worker = "x".repeat(MAX_ID + 1);
        file.goal = "a\u{202e}b".into();
        if let SavedStage::Working { jobs, .. } = &mut file.stage {
            jobs[0].fixes = 200;
            jobs[0].note = Some("n".repeat(MAX_NOTE * 4));
            jobs[1].copy = Some(SavedCopy {
                root: "relative/copy".into(),
                branch: "agent/copy-2".into(),
            });
        }
        assert!(parse(&bytes(&file)).is_err());
        if let SavedStage::Working { jobs, .. } = &mut file.stage {
            jobs[1].copy = None;
        }
        let restored = parse(&bytes(&file)).unwrap();
        assert_eq!(restored.spent, 0.);
        assert_eq!(restored.worker, "");
        assert!(!restored.goal.contains('\u{202e}'));
        let Stage::Working(back) = restored.stage else {
            panic!("working expected");
        };
        assert_eq!(back.jobs[0].fixes, FIXES);
        assert!(back.jobs[0].note.as_ref().unwrap().len() <= MAX_NOTE + 3);
        let long = format!(
            "{{\"version\": 1, \"goal\": \"{}\"}}",
            "g".repeat(MAX_GOAL + 1)
        );
        assert!(parse(long.as_bytes()).is_err());
    }

    const UUID: &str = "0a1b2c3d-4e5f-4a6b-8c7d-9e0f1a2b3c4d";

    fn talk(agent: &str, protocol: Protocol, id: Option<&str>) -> Talk {
        Talk {
            agent: agent.to_owned().into(),
            protocol,
            id: id.map(str::to_owned),
        }
    }

    /// Parts 1 to 3 with the conversations of their chats: Claude Code's, one an ACP agent
    /// can load, and one of an agent that can't continue any.
    fn talking() -> Working {
        let mut work = work();
        work.jobs[0].talk = Some(talk("claude-code", Protocol::ClaudeCode, Some(UUID)));
        work.jobs[1].talk = Some(talk("gemini-acp", Protocol::Acp, Some("sess_1:a")));
        work.jobs[2].talk = Some(talk("opencode", Protocol::Acp, None));
        work
    }

    #[test]
    fn the_conversations_of_the_parts_come_back() {
        let file = saved(Stage::Working(talking()));
        let text = String::from_utf8(bytes(&file)).unwrap();
        assert!(text.contains("\"protocol\":\"claude_code\""), "{text}");
        let mut restored = parse(text.as_bytes()).unwrap();
        settle(
            &mut restored,
            &[tests_copy(1), tests_copy(2), tests_copy(3)],
        );
        let Stage::Working(back) = &restored.stage else {
            panic!("working expected");
        };
        let before = talking();
        for i in 0..3 {
            assert_eq!(back.jobs[i].talk, before.jobs[i].talk, "part {i}");
            assert_eq!(back.jobs[i].chat, None);
        }
        assert_eq!(back.jobs[3].talk, None);
        // Finished, and the one that was stopped: both can be opened again.
        assert!(back.jobs[0].can_come_back().is_some());
        assert_eq!(back.jobs[1].state, State::Waiting);
        assert!(back.jobs[1].can_come_back().is_some());
        // Of an agent that can't continue one, it is known but can't come back.
        assert!(back.jobs[2].talk.is_some());
        assert!(back.jobs[2].can_come_back().is_none());

        // Its copy gone, its conversation goes too: the work it was about is gone.
        let mut restored = parse(text.as_bytes()).unwrap();
        settle(&mut restored, &[tests_copy(2)]);
        let Stage::Working(back) = &restored.stage else {
            panic!("working expected");
        };
        assert_eq!(back.jobs[0].talk, None);
        assert!(back.jobs[0].can_come_back().is_none());
        assert!(back.jobs[1].can_come_back().is_some());
    }

    #[test]
    fn a_file_from_before_chats_came_back_still_loads() {
        let text = String::from_utf8(bytes(&saved(Stage::Working(work())))).unwrap();
        // As files were written before: no conversation anywhere.
        assert!(!text.contains("talk"), "{text}");
        let restored = parse(text.as_bytes()).unwrap();
        let Stage::Working(back) = restored.stage else {
            panic!("working expected");
        };
        assert!(back.jobs.iter().all(|job| job.talk.is_none()));
        // And one with an explicit `null`.
        let null = text.replacen("\"again\":", "\"talk\":null,\"again\":", 1);
        assert_ne!(null, text);
        assert!(parse(null.as_bytes()).is_ok());
    }

    #[test]
    fn a_conversation_that_does_not_look_like_one_is_refused() {
        let good = String::from_utf8(bytes(&saved(Stage::Working(talking())))).unwrap();
        assert!(parse(good.as_bytes()).is_ok());
        let long = "s".repeat(acp::types::MAX_SESSION_ID + 1);
        for (from, to) in [
            // Claude Code's are UUIDs, and nothing else is passed to `--resume`.
            (UUID.to_owned(), "--dangerously-skip-permissions".to_owned()),
            (UUID.to_owned(), UUID.replace('a', "g")),
            (UUID.to_owned(), format!("{UUID}/../x")),
            // An ACP session id is plain.
            ("sess_1:a".to_owned(), "sess 1".to_owned()),
            ("sess_1:a".to_owned(), "sess\\n1".to_owned()),
            ("sess_1:a".to_owned(), String::new()),
            ("sess_1:a".to_owned(), long),
            // Agents are named as in the settings.
            ("\"gemini-acp\"".to_owned(), "\"../gemini\"".to_owned()),
            ("\"gemini-acp\"".to_owned(), "\"\"".to_owned()),
            (
                "\"gemini-acp\"".to_owned(),
                format!("\"{}\"", "g".repeat(MAX_AGENT + 1)),
            ),
            // And of a kind that is known.
            ("\"claude_code\"".to_owned(), "\"telepathy\"".to_owned()),
        ] {
            let bad = good.replacen(&from, &to, 1);
            assert_ne!(bad, good, "{from} is in the file");
            let error = parse(bad.as_bytes()).err().unwrap_or_default();
            assert!(error.contains("damaged"), "{to}: {error}");
        }
    }

    #[test]
    fn a_task_being_split_comes_back_written_down() {
        let restored = check(Saved {
            error: Some("It was being split when Knurl closed: split it again.".into()),
            ..saved(Stage::Writing)
        })
        .unwrap();
        assert!(matches!(restored.stage, Stage::Writing));
        assert!(restored.error.as_ref().unwrap().contains("split it again"));
        assert!(!restored.has_copies());
    }

    #[test]
    fn an_earlier_write_never_replaces_a_later_one() {
        let base = std::env::temp_dir().join(format!("knurl-keep-{}", std::process::id()));
        let file: Shared = Arc::new(Mutex::new(Ordered {
            file: FolderFile::new(&base, Path::new("/some/folder"), NAME),
            newest: 0,
        }));
        let write = |number, text: &str| Write {
            file: file.clone(),
            number,
            bytes: Some(text.as_bytes().to_vec()),
        };
        let read = || match lock(&file).file.read(MAX_BYTES).unwrap() {
            Found::Bytes(bytes) => String::from_utf8(bytes).unwrap(),
            _ => panic!("nothing was written"),
        };
        // The one asked for later (on quitting) gets there first.
        write(2, "later").run().unwrap();
        write(1, "earlier").run().unwrap();
        assert_eq!(read(), "later");
        write(3, "latest").run().unwrap();
        assert_eq!(read(), "latest");
        // Not even a deletion asked for earlier.
        Write {
            file: file.clone(),
            number: 3,
            bytes: None,
        }
        .run()
        .unwrap();
        assert_eq!(read(), "latest");
        Write {
            file: file.clone(),
            number: 4,
            bytes: None,
        }
        .run()
        .unwrap();
        assert!(matches!(
            lock(&file).file.read(MAX_BYTES).unwrap(),
            Found::Nothing
        ));
        drop(file);
        let _ = std::fs::remove_dir_all(base);
    }
}
