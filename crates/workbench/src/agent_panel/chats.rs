//! Several chats with agents side by side, and the copies of the project they can work in.
//!
//! A chat is an [`AgentPanel`]: it has its own agent process and conversation. All go on
//! working while another one is shown; its tab says when one needs an answer or is done.
//!
//! Agents that change files at the same time get in each other's way, so a chat can have
//! its own copy of the project ([`git::copies`]): a folder on a branch of its own, made
//! from the last commit. What it did there is looked at here and brought into the user's
//! files as a merge they commit themselves.
//!
//! Such a copy can be checked by another agent ([`super::checks`]), and several agents can
//! share one task ([`super::team`]).
//!
//! Every git command runs off the UI thread. The answer is for a chat by its number, so one
//! that comes after the chat was closed is dropped.

use std::path::{Path, PathBuf};
use std::time::Duration;

use git::copies::{self, BroughtIn, Work, WorkCopy};
use git::{Cancel, Git, GitError};
use gpui::{
    AnyElement, AnyWindowHandle, App, ClickEvent, Context, Entity, FontWeight, Hsla, IntoElement,
    ParentElement, PromptLevel, Render, ScrollHandle, SharedString, Styled, Subscription, Task,
    WeakEntity, Window, div, prelude::*,
};
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use super::attach::Attachment;
use super::checks::Check;
use super::render::{button, icon, muted};
use super::split::Verdict;
use super::team::file::{Keeping, Restored};
use super::team::{Team, delete_words};
use super::{AgentPanel, Status, TurnEnd};
use crate::source_control::SourceControl;
use crate::workspace::Workspace;

/// Chats open at once: each is a program that can take hundreds of megabytes. Those that
/// check another's work come and go beside them.
const MAX_CHATS: usize = 8;
/// Changed files listed.
const MAX_FILES_SHOWN: usize = 200;
/// Tries at deleting a copy, while its agent's programs end, and the time between them.
const REMOVE_TRIES: usize = 8;
const REMOVE_WAIT: Duration = Duration::from_millis(400);

pub(super) struct Chat {
    pub id: u64,
    pub panel: Entity<AgentPanel>,
    /// The copy it works in; `None` for the open folder itself.
    pub copy: Option<WorkCopy>,
    status: Status,
    /// It finished something, or stopped, while another chat was shown.
    unseen: bool,
    /// What the copy's agent changed, as last looked at.
    pub review: Option<Work>,
    /// What another agent says of that.
    pub check: Option<Check>,
    /// It is there to check this chat's work, in its copy.
    pub checks: Option<u64>,
    /// What is being done with the copy.
    busy: Option<SharedString>,
    _changes: Subscription,
}

impl Chat {
    /// Whether its agent waits for an answer of the user.
    pub fn asks(&self) -> bool {
        self.status == Status::NeedsYou
    }

    /// Whether its agent is at work.
    pub fn works(&self) -> bool {
        self.status.is_working()
    }
}

/// Where a new chat works.
pub(super) enum Seat {
    /// In the open folder.
    Open,
    Copy(WorkCopy),
    /// In the copy of chat `of`, to look at what is in it.
    Look {
        copy: WorkCopy,
        of: u64,
    },
}

/// A copy being made. Dropping it stops that, and git takes back what it wrote.
struct Making {
    cancel: Cancel,
    _task: Task<()>,
}

impl Drop for Making {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Where a repository's copies are, and what is needed to work with them.
#[derive(Clone)]
pub(super) struct Place {
    pub git: Git,
    /// The repository's top folder.
    pub root: PathBuf,
    pub folder: PathBuf,
}

pub(crate) struct AgentChats {
    workspace: WeakEntity<Workspace>,
    /// The window it is in.
    pub(super) window: AnyWindowHandle,
    scm: Entity<SourceControl>,
    pub(super) root: Option<PathBuf>,
    /// The task several agents share.
    pub(super) team: Option<Team>,
    /// Its file, for the open folder ([`super::team::file`]).
    pub(super) kept: Option<Keeping>,
    /// The task from last time, until its copies are known.
    pub(super) saved_team: Option<Restored>,
    /// Said above the chats about the shared task, until it is closed.
    pub(super) team_note: Option<SharedString>,
    /// It is shown in place of a chat.
    board: bool,
    /// Never empty.
    pub(super) chats: Vec<Chat>,
    active: usize,
    tabs: ScrollHandle,
    next_id: u64,
    /// The copies no open chat works in.
    copies: Vec<WorkCopy>,
    making: Option<Making>,
    _list: Option<Task<()>>,
    _scm: Subscription,
    /// The repository `copies` was read for.
    listed: Option<PathBuf>,
    _keep: Subscription,
}

/// The folder all copies are in: with the user's other local data, not in the project.
fn copies_dir() -> Option<PathBuf> {
    match settings::chosen_config_dir() {
        Some(dir) => Some(dir.join("copies")),
        None => Some(dirs::data_local_dir()?.join("knurl").join("copies")),
    }
}

/// `path` of the project in the copy at `copy`, for a repository at `root`.
fn in_copy(path: &Path, root: &Path, copy: &Path) -> Option<PathBuf> {
    let rest = path.strip_prefix(root).ok()?;
    // Joining an empty path would add a separator.
    Some(match rest.as_os_str().is_empty() {
        true => copy.to_path_buf(),
        false => copy.join(rest),
    })
}

impl AgentChats {
    pub(crate) fn new(
        workspace: WeakEntity<Workspace>,
        window: AnyWindowHandle,
        scm: Entity<SourceControl>,
        cx: &mut Context<Self>,
    ) -> Self {
        // The copies are read once the repository is known.
        let _scm = cx.observe(&scm, |this: &mut Self, _, cx| {
            let root = this.scm.read(cx).copies_repo().map(|(_, root)| root);
            if root != this.listed {
                this.listed = root;
                this.find_copies(cx);
                this.restore_team(cx);
            }
        });
        // The shared task is compared with its file whenever something changed.
        let _keep = cx.observe_self(|this, cx| this.keep_team(cx));
        let mut this = Self {
            workspace,
            window,
            scm,
            root: None,
            team: None,
            kept: None,
            saved_team: None,
            team_note: None,
            tabs: ScrollHandle::new(),
            board: false,
            chats: Vec::new(),
            active: 0,
            next_id: 1,
            copies: Vec::new(),
            making: None,
            _list: None,
            _scm,
            listed: None,
            _keep,
        };
        this.add(None, cx);
        this
    }

    // ---------------------------------------------------------------- the workspace's calls

    /// The panel became visible.
    pub(crate) fn shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.panel().update(cx, |p, cx| p.shown(window, cx));
    }

    /// The open folder changed: the chats belong to it, so they end. Copies stay on disk.
    pub(crate) fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.root == root {
            return;
        }
        // What the task of the folder before is like now is written first.
        self.load_team_of(root, cx);
        self.making = None;
        self.team = None;
        self.team_note = None;
        self.copies.clear();
        self._list = None;
        self.listed = None;
        let agents = self.panel().clone();
        self.chats.clear();
        self.active = 0;
        let panel = self.add(None, cx);
        panel.update(cx, |p, cx| p.take_agents(&agents, cx));
        cx.notify();
    }

    /// Goes on with the folder `root`: writes the task of the one before as it is, and
    /// reads the one of `root`.
    fn load_team_of(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        self.keep_last_team(cx);
        self.root = root;
        self.team = None;
        self.load_team(cx);
    }

    /// Adds something to the shown chat's next message.
    pub(crate) fn attach(
        &mut self,
        attachment: Attachment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let chat = &self.chats[self.active];
        let attachment = match (&attachment, &chat.copy) {
            (Attachment::File { path, .. }, Some(copy)) => {
                let repo = self.scm.read(cx).copies_repo().map(|(_, root)| root);
                let own = repo.and_then(|root| in_copy(path, &root, &copy.root));
                // One look at the disk, on a click.
                let own = own.filter(|path| path.is_file()).ok_or(
                    "This file is not in the copy the chat works in: a copy is made from the \
                     last commit.",
                )?;
                match chat.panel.read(cx).root() {
                    Some(root) => Attachment::file(own, root),
                    None => return Ok(()),
                }
            }
            _ => attachment,
        };
        (chat.panel.clone()).update(cx, |p, cx| p.attach(attachment, window, cx))
    }

    // ---------------------------------------------------------------- chats

    pub(super) fn panel(&self) -> &Entity<AgentPanel> {
        &self.chats[self.active].panel
    }

    pub(super) fn chat(&self, id: u64) -> Option<&Chat> {
        self.chats.iter().find(|c| c.id == id)
    }

    pub(super) fn chat_mut(&mut self, id: u64) -> Option<&mut Chat> {
        self.chats.iter_mut().find(|c| c.id == id)
    }

    /// Adds a chat and shows it.
    fn add(&mut self, copy: Option<WorkCopy>, cx: &mut Context<Self>) -> Entity<AgentPanel> {
        let (_, panel) = self.seat(copy.map_or(Seat::Open, Seat::Copy), cx);
        self.show(self.chats.len() - 1, cx);
        panel
    }

    /// Adds a chat behind the others.
    pub(super) fn seat(&mut self, seat: Seat, cx: &mut Context<Self>) -> (u64, Entity<AgentPanel>) {
        let (copy, own, checks) = match seat {
            Seat::Open => (None, true, None),
            Seat::Copy(copy) => (Some(copy), true, None),
            Seat::Look { copy, of } => (Some(copy), false, Some(of)),
        };
        let id = self.next_id;
        self.next_id += 1;
        let workspace = self.workspace.clone();
        // The open folder, or the same one in the copy.
        let root = match (&copy, &self.root) {
            (Some(copy), Some(open)) => {
                let repo = self.scm.read(cx).copies_repo().map(|(_, root)| root);
                Some(
                    repo.and_then(|repo| in_copy(open, &repo, &copy.root))
                        .unwrap_or_else(|| copy.root.clone()),
                )
            }
            (_, open) => open.clone(),
        };
        let trust = copy.as_ref().and(self.root.clone());
        let panel = cx.new(|cx| AgentPanel::new(workspace, root, trust, cx));
        let _changes = cx.observe(&panel, move |this: &mut Self, panel, cx| {
            this.panel_changed(id, &panel, cx)
        });
        self.chats.push(Chat {
            id,
            panel: panel.clone(),
            copy: copy.filter(|_| own),
            status: Status::Idle,
            unseen: false,
            review: None,
            check: None,
            checks,
            busy: None,
            _changes,
        });
        panel.update(cx, |p, _| p.set_front(false));
        if let Some(copy) = self.chats.last().and_then(|chat| chat.copy.as_ref()) {
            // Listed as a chat now, not as a copy without one.
            let copy = copy.clone();
            self.copies.retain(|c| c != &copy);
        }
        cx.notify();
        (id, panel)
    }

    fn show(&mut self, index: usize, cx: &mut Context<Self>) {
        self.active = index.min(self.chats.len() - 1);
        self.set_board(false, cx);
    }

    /// Shows the shared task in place of the chat, or the chat again.
    pub(super) fn set_board(&mut self, board: bool, cx: &mut Context<Self>) {
        self.board = board;
        // Many tabs scroll: the one in front has to be in sight.
        self.tabs.scroll_to_item(self.active);
        for (i, chat) in self.chats.iter_mut().enumerate() {
            let front = i == self.active && !board;
            chat.unseen &= !front;
            chat.panel.update(cx, |p, _| p.set_front(front));
        }
        cx.notify();
    }

    pub(super) fn show_chat(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(index) = self.chats.iter().position(|c| c.id == id) {
            self.show(index, cx);
        }
    }

    /// Shows a chat and moves the focus to it.
    fn go_to(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.show(index, cx);
        self.shown(window, cx);
    }

    /// A chat changed: its tab may have to say something else.
    fn panel_changed(&mut self, id: u64, panel: &Entity<AgentPanel>, cx: &mut Context<Self>) {
        self.offer_agents(cx);
        let (status, end) = panel.update(cx, |p, _| (p.status(), p.take_turn_end()));
        self.team_talk(id, panel, cx);
        let front = self.chats[self.active].id == id && !self.board;
        let Some(chat) = self.chat_mut(id) else {
            return;
        };
        let before = std::mem::replace(&mut chat.status, status);
        if before != status {
            let ended = matches!(status, Status::Idle | Status::Ended) && before.is_working();
            chat.unseen |= ended && !front;
            cx.notify();
        }
        // An agent that could not start had no turn.
        let gone = status == Status::Ended && before != Status::Ended;
        let end = end.or(gone.then_some(TurnEnd::Failed));
        // A message that waited has already begun the next one.
        if let Some(end) = end.filter(|_| !status.is_working()) {
            self.turn_over(id, end, cx);
        }
    }

    /// The agent in chat `id` finished, or stopped.
    fn turn_over(&mut self, id: u64, end: TurnEnd, cx: &mut Context<Self>) {
        let Some(chat) = self.chat(id) else {
            return;
        };
        if let Some(of) = chat.checks {
            return self.check_over(id, of, end, cx);
        }
        // What is listed is out of date once the agent did more.
        let listed = chat.review.is_some();
        if !self.team_turn_over(id, end, cx) && listed {
            self.review(id, cx);
        }
    }

    /// Another chat in the open folder, with the agent of the shown one.
    pub(crate) fn new_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.root.is_none() {
            return self.say("Open a folder first: agents work in the open folder.", cx);
        }
        if self.has_room(cx) {
            self.add_like_shown(None, window, cx);
        }
    }

    pub(super) fn free_chats(&self) -> usize {
        let taken = self.chats.iter().filter(|c| c.checks.is_none()).count();
        MAX_CHATS.saturating_sub(taken)
    }

    pub(super) fn has_room(&mut self, cx: &mut Context<Self>) -> bool {
        let room = self.free_chats() > 0;
        if !room {
            self.say(
                format!("{MAX_CHATS} chats are open, the most there can be. Close one first."),
                cx,
            );
        }
        room
    }

    fn add_like_shown(
        &mut self,
        copy: Option<WorkCopy>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let shown = self.panel().clone();
        let panel = self.add(copy, cx);
        panel.update(cx, |p, cx| {
            p.take_agents(&shown, cx);
            p.shown(window, cx);
            p.start_like(&shown, window, cx);
        });
    }

    /// Closes a chat; its agent ends. A copy stays, and is listed for later.
    fn close(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = self.chat_mut(id) else {
            return;
        };
        if !chat.status.is_working() {
            return self.close_now(id, window, cx);
        }
        let answer = crate::questions::ask(
            PromptLevel::Warning,
            "The agent is still working. Stop it and close the chat?",
            None,
            &["Stop and Close", "Cancel"],
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.close_now(id, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    fn close_now(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        self.drop_chat(id, cx);
        self.shown(window, cx);
    }

    /// Closes a chat, and the one that checks its work.
    pub(super) fn drop_chat(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(index) = self.chats.iter().position(|c| c.id == id) else {
            return;
        };
        self.count_cost(id, cx);
        let chat = self.chats.remove(index);
        if self.chats.is_empty() {
            let (_, panel) = self.seat(Seat::Open, cx);
            panel.update(cx, |p, cx| p.take_agents(&chat.panel, cx));
        }
        self.active = match index < self.active {
            true => self.active - 1,
            false => self.active.min(self.chats.len() - 1),
        };
        self.set_board(self.board, cx);
        if chat.copy.is_some() {
            self.find_copies(cx);
        }
        if let Some(of) = chat.checks {
            let waits = |c: &Chat| c.check.as_ref().is_some_and(Check::is_running);
            if self.chat(of).is_some_and(waits) {
                self.check_failed(of, cx);
            }
        }
        if let Some(Check::Running { by: Some(by), .. }) = chat.check {
            self.drop_chat(by, cx);
        }
        self.team_lost(id, cx);
    }

    pub(super) fn say(&self, message: impl Into<String>, cx: &mut Context<Self>) {
        let (workspace, message) = (self.workspace.clone(), message.into());
        // The workspace may be the one calling.
        cx.defer(move |cx| {
            workspace
                .update(cx, |w, cx| w.notify_message(message, cx))
                .ok();
        });
    }

    // ---------------------------------------------------------------- copies

    pub(super) fn place(&self, cx: &App) -> Result<Place, String> {
        let (git, root) = (self.scm.read(cx).copies_repo()).ok_or(
            "A copy of the project needs a Git repository in a folder you trust. Source Control \
             says what is missing.",
        )?;
        let base = copies_dir().ok_or("This system has no folder for local data.")?;
        let folder = copies::folder(&base, &root);
        Ok(Place { git, root, folder })
    }

    /// Lists the copies that are on disk and in no open chat.
    pub(super) fn find_copies(&mut self, cx: &mut Context<Self>) {
        let Ok(place) = self.place(cx) else {
            self.copies.clear();
            self._list = None;
            return cx.notify();
        };
        self._list = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(
                    async move { copies::list(&place.git, &place.root, &place.folder) },
                )
                .await;
            this.update(cx, |this, cx| {
                // An error here is one of git's; what is done next with a copy says it.
                let mut found = found.unwrap_or_default();
                found.retain(|copy| !this.chats.iter().any(|c| c.copy.as_ref() == Some(copy)));
                this.copies = found;
                cx.notify();
            })
            .ok();
        }));
    }

    /// Makes a copy of the project and starts a chat in it.
    pub(crate) fn new_chat_in_copy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.making.is_some() || !self.has_room(cx) {
            return;
        }
        let place = match self.place(cx) {
            Ok(place) => place,
            Err(why) => return self.say(why, cx),
        };
        let cancel = Cancel::default();
        let task = cx.spawn_in(window, {
            let cancel = cancel.clone();
            async move |this, cx| {
                let made = cx
                    .background_spawn(async move {
                        copies::create(&place.git, &place.root, &place.folder, &cancel)
                    })
                    .await;
                this.update_in(cx, |this, window, cx| {
                    this.making = None;
                    match made {
                        Ok(copy) => this.add_like_shown(Some(copy), window, cx),
                        Err(GitError::Cancelled) => {}
                        Err(err) => this.say(format!("No copy was made: {err}"), cx),
                    }
                    cx.notify();
                })
                .ok();
            }
        });
        self.making = Some(Making {
            cancel,
            _task: task,
        });
        cx.notify();
    }

    /// Opens a chat in a copy that is there from before.
    fn open_copy(&mut self, copy: WorkCopy, window: &mut Window, cx: &mut Context<Self>) {
        if !self.has_room(cx) {
            return;
        }
        let shown = self.panel().clone();
        let panel = self.add(Some(copy), cx);
        panel.update(cx, |p, cx| {
            p.take_agents(&shown, cx);
            p.shown(window, cx);
        });
    }

    /// The chat's copy, when something can be done with it now.
    fn begin(
        &mut self,
        id: u64,
        doing: &'static str,
        cx: &mut Context<Self>,
    ) -> Option<(Place, WorkCopy, String)> {
        let place = self.place(cx);
        let chat = self.chat_mut(id)?;
        let copy = chat.copy.clone()?;
        if chat.busy.is_some() {
            return None;
        }
        if chat.status.is_working() {
            self.say("Wait until the agent has finished, or stop it.", cx);
            return None;
        }
        let place = match place {
            Ok(place) => place,
            Err(why) => {
                self.say(why, cx);
                return None;
            }
        };
        chat.busy = Some(doing.into());
        let title = chat.panel.read(cx).title();
        let message = title.map_or("Work by an agent".into(), |t| t.to_string());
        cx.notify();
        Some((place, copy, message))
    }

    /// Commits what the agent did in its copy, and lists it. Returns whether that began.
    pub(super) fn review(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some((place, copy, message)) = self.begin(id, "Looking at the changes…", cx) else {
            return false;
        };
        // A part that began with the work of others is looked at for its own.
        let since = self.team_start(id);
        cx.spawn(async move |this, cx| {
            let work = cx
                .background_spawn(async move {
                    let cancel = Cancel::default();
                    let Place { git, root, .. } = &place;
                    copies::save(git, root, &copy, &message, &cancel)?;
                    copies::work(git, root, &copy, since.as_deref(), &cancel)
                })
                .await;
            this.update(cx, |this, cx| {
                let Some(chat) = this.chat_mut(id) else {
                    return;
                };
                chat.busy = None;
                match work {
                    Ok(work) => chat.review = Some(work),
                    Err(err) => {
                        chat.review = None;
                        this.say(format!("The changes can't be shown: {err}"), cx)
                    }
                }
                this.team_reviewed(id, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        true
    }

    /// Shows what changed in file `index` of the review.
    fn open_change(&mut self, id: u64, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(work) = self.chat_mut(id).and_then(|c| c.review.clone()) else {
            return;
        };
        let Some(file) = work.files.get(index) else {
            return;
        };
        let before = (file.status != 'A').then(|| {
            let path = file.old_path.as_ref().unwrap_or(&file.path);
            (work.base.as_str(), path)
        });
        match (self.scm.read(cx)).commit_change(&work.tip, before, &file.path) {
            Some((path, compare)) => {
                self.workspace
                    .update(cx, |w, cx| w.open_change(path, compare, window, cx))
                    .ok();
            }
            None => self.say("This file's name can't be shown here.", cx),
        }
    }

    /// Merges the copy's work into the user's files, to be looked at and committed.
    fn bring_in(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((place, copy, message)) = self.begin(id, "Bringing the changes in…", cx) else {
            return;
        };
        let this = cx.entity().downgrade();
        let window = window.window_handle();
        let started = self.scm.update(cx, |scm, cx| {
            scm.bring_in(copy, message, place.root, cx, move |result, cx| {
                this.update(cx, |this, cx| {
                    if let Some(chat) = this.chat_mut(id) {
                        chat.busy = None;
                    }
                    cx.notify();
                })
                .ok();
                if !matches!(result, Some(BroughtIn::Ready | BroughtIn::Conflicts)) {
                    return;
                }
                // To see what came in.
                let workspace = this.read_with(cx, |this, _| this.workspace.clone());
                if let Ok(workspace) = workspace {
                    cx.defer(move |cx| {
                        window
                            .update(cx, |_, window, cx| {
                                workspace
                                    .update(cx, |w, cx| w.show_source_control(window, cx))
                                    .ok();
                            })
                            .ok();
                    });
                }
            })
        });
        if !started && let Some(chat) = self.chat_mut(id) {
            chat.busy = None;
            cx.notify();
        }
    }

    /// Deletes a copy, after asking if something would be lost. `id`: the chat in it.
    fn remove_copy(
        &mut self,
        copy: WorkCopy,
        id: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let question = format!("Delete the copy “{}”?", copy.name());
        self.remove_copies(vec![(copy, id)], question, window, cx);
    }

    /// Deletes copies, after asking once for all, and closes the chats in them.
    pub(super) fn remove_copies(
        &mut self,
        list: Vec<(WorkCopy, Option<u64>)>,
        question: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let place = match self.place(cx) {
            Ok(place) => place,
            Err(why) => return self.say(why, cx),
        };
        let ids: Vec<_> = list.iter().filter_map(|(_, id)| *id).collect();
        let checked = |c: &Chat| c.check.as_ref().is_some_and(Check::is_running);
        if ids.iter().any(|&id| self.chat(id).is_some_and(checked)) {
            return self.say("Wait until the check is over, or close its chat.", cx);
        }
        // All or none.
        let mut begun = Vec::new();
        for &id in &ids {
            if self.begin(id, "Looking for changes…", cx).is_none() {
                return self.not_busy(&begun, cx);
            }
            begun.push(id);
        }
        cx.spawn_in(window, async move |this, cx| {
            let unique = cx
                .background_spawn({
                    let (place, list) = (place.clone(), list.clone());
                    async move {
                        // If git can't tell, there may be.
                        list.iter().any(|(copy, _)| {
                            copies::has_unique_work(&place.git, &place.root, copy).unwrap_or(true)
                        })
                    }
                })
                .await;
            let (level, detail) = delete_words(unique, list.len() > 1);
            let answer = this.update_in(cx, |_, window, cx| {
                crate::questions::ask(
                    level,
                    &question,
                    Some(detail),
                    &["Delete", "Cancel"],
                    window,
                    cx,
                )
            });
            let Ok(answer) = answer else {
                return;
            };
            let sure = answer.await == Ok(0);
            let go_on = this.update(cx, |this, cx| {
                this.not_busy(&ids, cx);
                // An agent started again meanwhile: then not now.
                let working = |id: &u64| this.chat(*id).is_some_and(|c| c.status.is_working());
                if !sure || ids.iter().any(working) {
                    return false;
                }
                for &id in &ids {
                    if let Some(chat) = this.chat_mut(id) {
                        chat.busy = Some("Deleting the copy…".into());
                        // Its program works in the folder, which can't be deleted then.
                        chat.panel.clone().update(cx, |p, cx| p.leave(cx));
                    }
                }
                true
            });
            if !go_on.unwrap_or(false) {
                return;
            }
            for (copy, id) in list {
                let removed = Self::remove_patiently(&place, &copy, cx).await;
                let alive = this.update(cx, |this, cx| {
                    match removed {
                        Ok(()) => {
                            if let Some(id) = id {
                                this.drop_chat(id, cx);
                            }
                            this.team_copy_gone(&copy);
                        }
                        Err(err) => {
                            this.not_busy(id.as_slice(), cx);
                            this.say(
                                format!(
                                    "{err}. Is a terminal or another program using its folder?"
                                ),
                                cx,
                            );
                        }
                    }
                    this.find_copies(cx);
                });
                if alive.is_err() {
                    return;
                }
            }
        })
        .detach();
    }

    fn not_busy(&mut self, ids: &[u64], cx: &mut Context<Self>) {
        for &id in ids {
            if let Some(chat) = self.chat_mut(id) {
                chat.busy = None;
            }
        }
        cx.notify();
    }

    /// Deletes a copy, trying again while the programs that worked in it end.
    async fn remove_patiently(
        place: &Place,
        copy: &WorkCopy,
        cx: &mut gpui::AsyncApp,
    ) -> Result<(), GitError> {
        let mut attempt = 1;
        loop {
            let (place, copy) = (place.clone(), copy.clone());
            let removed = cx
                .background_spawn(async move {
                    copies::remove(&place.git, &place.root, &place.folder, &copy)
                })
                .await;
            if removed.is_ok() || attempt == REMOVE_TRIES {
                return removed;
            }
            attempt += 1;
            cx.background_executor().timer(REMOVE_WAIT).await;
        }
    }

    // ---------------------------------------------------------------- drawing

    fn render_tabs(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut tabs = div()
            .id("agent-chat-tabs")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .overflow_x_scroll()
            .track_scroll(&self.tabs);
        let team =
            (self.team.is_some()).then(|| self.render_team_tab(self.board, cx).into_any_element());
        for (i, chat) in self.chats.iter().enumerate() {
            let id = chat.id;
            let front = i == self.active && !self.board;
            let (mark, says): (Option<Hsla>, _) = match chat.status {
                Status::NeedsYou => (
                    Some(theme::warning_foreground().into()),
                    "asks you something",
                ),
                Status::Working => (Some(theme::info_foreground().into()), "is working"),
                _ if chat.unseen => (Some(theme::git_added().into()), "is done"),
                Status::Ended => (Some(theme::error_foreground().into()), "stopped"),
                Status::Idle => (None, "waits for a message"),
            };
            let mut label = chat.panel.read(cx).label();
            let place = match (&chat.copy, chat.checks) {
                (Some(copy), _) => format!("in its own copy, {}", copy.branch),
                (None, Some(_)) => "in the copy it checks".into(),
                (None, None) => "in the open folder".into(),
            };
            if chat.checks.is_some() {
                label = "Check".into();
            }
            let hint: SharedString = format!("{label}: {says} ({place})").into();
            tabs = tabs.child(
                div()
                    .id(("agent-chat", id as usize))
                    .flex_1()
                    .min_w(scaled(match front {
                        true => 130.,
                        false => 80.,
                    }))
                    .max_w(scaled(170.))
                    .h_full()
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_1()
                    .cursor_pointer()
                    .border_b_2()
                    .border_color(match front {
                        true => theme::tab_active_border(),
                        false => gpui::transparent_black().into(),
                    })
                    .when(!front, |d| {
                        d.text_color(theme::muted_foreground())
                            .hover(|d| d.bg(theme::list_hover()))
                    })
                    .when_some(mark, |d, color| {
                        d.child(div().flex_none().size(scaled(7.)).rounded_full().bg(color))
                    })
                    .when(chat.copy.is_some(), |d| {
                        d.child(icon(Icon::SourceControl, theme::muted_foreground()))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(label),
                    )
                    .when(front && self.chats.len() > 1, |d| {
                        d.child(
                            icon_button("agent-chat-close", Icon::Close, "Close This Chat")
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    this.close(id, window, cx)
                                })),
                        )
                    })
                    .tooltip(move |_, cx| ui::tooltip(hint.clone(), cx))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        if let Some(i) = this.chats.iter().position(|c| c.id == id) {
                            this.go_to(i, window, cx);
                        }
                    })),
            );
        }
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(scaled(32.))
            .pr_2()
            .gap_1()
            .border_b_1()
            .border_color(theme::border())
            .children(team)
            .child(tabs)
            .child(
                icon_button("agent-chat-add", Icon::Plus, "New Chat Beside This One").on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.new_chat(window, cx)),
                ),
            )
            .child(
                icon_button(
                    "agent-chat-copy",
                    Icon::SourceControl,
                    "New Chat in Its Own Copy of the Project",
                )
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.new_chat_in_copy(window, cx)
                    }),
                ),
            )
            .child(
                icon_button(
                    "agent-chat-team",
                    Icon::Split,
                    "Share a Task Between Agents",
                )
                .on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.share_task(window, cx)),
                ),
            )
    }

    /// A line with something to press, below the tabs.
    pub(super) fn bar() -> gpui::Div {
        div()
            .flex_none()
            .px_3()
            .py_2()
            .flex()
            .flex_col()
            .gap_2()
            .border_b_1()
            .border_color(theme::border())
    }

    /// What can be done with the shown chat's copy.
    fn render_copy(&self, chat: &Chat, copy: &WorkCopy, cx: &mut Context<Self>) -> AnyElement {
        let id = chat.id;
        let idle = chat.busy.is_none() && !chat.status.is_working();
        let mut bar = Self::bar().child(
            div()
                .flex()
                .items_center()
                .gap_1()
                .child(icon(Icon::SourceControl, theme::foreground()))
                .child(div().font_weight(FontWeight::SEMIBOLD).child("Own copy"))
                .child(muted(copy.branch.clone())),
        );
        bar = match (&chat.busy, &chat.review) {
            (Some(doing), _) => bar.child(muted(doing.clone())),
            (None, None) => bar.child(
                muted(
                    "Made from your last commit: your uncommitted changes, and files Git ignores \
                     (such as installed packages), are not in it. Your own files stay as they \
                     are until you bring the changes in.",
                )
                .text_size(scaled(12.)),
            ),
            (None, Some(work)) => (bar.child(self.render_work(id, work, cx)))
                .children(self.render_check(id, chat.check.as_ref(), work, cx))
                .children((self.built_on_note(id)).map(|note| muted(note).text_size(scaled(12.)))),
        };
        let can_check = (chat.review.as_ref()).is_some_and(|work| !work.files.is_empty())
            && !chat.check.as_ref().is_some_and(Check::is_running)
            && chat.panel.read(cx).agent().is_some();
        let remove = copy.clone();
        bar.child(
            div()
                .flex()
                .flex_wrap()
                .gap_2()
                .when(!idle, |d| d.opacity(0.5))
                .child(
                    button("agent-copy-review", "Review Changes", chat.review.is_none()).on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.review(id, cx);
                        }),
                    ),
                )
                .child(
                    button("agent-copy-bring", "Bring In", chat.review.is_some())
                        .tooltip(|_, cx| {
                            ui::tooltip(
                                "Merge the changes into your files. You look at them in Source \
                                 Control and commit, or abort the merge.",
                                cx,
                            )
                        })
                        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.bring_in(id, window, cx)
                        })),
                )
                .when(can_check, |d| {
                    d.child(
                        button("agent-copy-check", "Have It Checked", false)
                            .tooltip(|_, cx| {
                                ui::tooltip(
                                    "Another agent, which has not seen this chat, looks for \
                                     mistakes in the changes. It can't change files.",
                                    cx,
                                )
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.check_chat(id, window, cx)
                            })),
                    )
                })
                .child(
                    button("agent-copy-remove", "Delete Copy…", false).on_click(cx.listener(
                        move |this, _: &ClickEvent, window, cx| {
                            this.remove_copy(remove.clone(), Some(id), window, cx)
                        },
                    )),
                ),
        )
        .into_any_element()
    }

    /// Has the work of a chat's agent checked by another like it.
    fn check_chat(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some((agent, asked)) = (self.chat(id)).and_then(|chat| {
            let panel = chat.panel.read(cx);
            Some((panel.agent()?, panel.asked()))
        }) else {
            return;
        };
        self.start_check(id, asked, agent, window.window_handle(), cx);
    }

    /// What another agent says of the changes.
    fn render_check(
        &self,
        id: u64,
        check: Option<&Check>,
        work: &Work,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (verdict, tip) = match check? {
            Check::Running { .. } => {
                return Some(muted("Another agent is checking them…").into_any_element());
            }
            Check::Done { verdict, tip } => (verdict, tip),
        };
        let old = (tip != &work.tip).then_some(" (before the last changes)");
        let old = old.unwrap_or_default();
        let part = div().flex().flex_col().gap_1();
        Some(
            match verdict {
                Verdict::Fine => part.child(format!("Checked: nothing was found{old}.")),
                Verdict::Unclear => part.child(format!(
                    "The check gave no clear answer{old}: read it in the tab “Check”."
                )),
                Verdict::Problems(found) => {
                    let mut list = div()
                        .id("agent-copy-found")
                        .max_h(scaled(180.))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_2();
                    for finding in found {
                        let place = Some(&finding.place).filter(|place| !place.is_empty());
                        list = list.child(
                            div()
                                .flex_none()
                                .child(finding.problem.clone())
                                .children(place.map(|p| muted(p.clone()).text_size(scaled(12.)))),
                        );
                    }
                    part.child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("The check found{old}:")),
                    )
                    .child(list)
                    .child(div().flex().child(
                        button("agent-copy-send-found", "Send to the Agent", false).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.send_findings(id, cx);
                            }),
                        ),
                    ))
                }
            }
            .into_any_element(),
        )
    }

    fn render_work(&self, id: u64, work: &Work, cx: &mut Context<Self>) -> AnyElement {
        if work.files.is_empty() {
            return muted("Nothing in it differs from your branch.").into_any_element();
        }
        let count = work.files.len();
        let title = match (count, work.cut) {
            (1, false) => "1 file changed".to_owned(),
            (n, false) => format!("{n} files changed"),
            (n, true) => format!("More than {n} files changed"),
        };
        let mut list = div()
            .id("agent-copy-files")
            .max_h(scaled(200.))
            .overflow_y_scroll()
            .flex()
            .flex_col();
        for (i, file) in work.files.iter().take(MAX_FILES_SHOWN).enumerate() {
            let color: Hsla = match file.status {
                'A' | 'C' => theme::git_added().into(),
                'D' => theme::git_deleted().into(),
                _ => theme::git_modified().into(),
            };
            let folder = file.path.parent();
            list = list.child(
                div()
                    .id(("agent-copy-file", i))
                    .flex_none()
                    .h(scaled(22.))
                    .px_1()
                    .flex()
                    .items_center()
                    .gap_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|d| d.bg(theme::list_hover()))
                    .child(
                        div()
                            .flex_none()
                            .w(scaled(12.))
                            .text_color(color)
                            .child(file.status.to_string()),
                    )
                    .child(div().flex_none().child(file.path.file_name()))
                    .child(
                        muted(folder)
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(scaled(12.)),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.open_change(id, i, window, cx)
                    })),
            );
        }
        if count > MAX_FILES_SHOWN {
            list = list.child(muted(format!("and {} more", count - MAX_FILES_SHOWN)));
        }
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(title)
            .child(list)
            .into_any_element()
    }

    /// The copies from before, while an agent is being chosen.
    fn render_copies(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut bar = Self::bar().child(muted("Copies of this project from earlier chats:"));
        for (i, copy) in self.copies.iter().enumerate() {
            let (open, remove) = (copy.clone(), copy.clone());
            bar = bar.child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(icon(Icon::SourceControl, theme::muted_foreground()))
                    .child(div().flex_1().min_w_0().child(copy.name().to_owned()))
                    .child(
                        button(("agent-copy-open", i), "Open", false).on_click(cx.listener(
                            move |this, _: &ClickEvent, window, cx| {
                                this.open_copy(open.clone(), window, cx)
                            },
                        )),
                    )
                    .child(button(("agent-copy-delete", i), "Delete…", false).on_click(
                        cx.listener(move |this, _: &ClickEvent, window, cx| {
                            this.remove_copy(remove.clone(), None, window, cx)
                        }),
                    )),
            );
        }
        bar.into_any_element()
    }
}

impl Render for AgentChats {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let chat = &self.chats[self.active];
        let board = self.board;
        let choosing = !chat.panel.read(cx).has_session();
        div()
            .size_full()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(theme::border())
            .bg(theme::panel_background())
            .font_family(theme::UI_FONT_FAMILY)
            .text_size(scaled(theme::UI_FONT_SIZE))
            .text_color(theme::foreground())
            .when(self.root.is_some(), |d| d.child(self.render_tabs(cx)))
            .children(self.render_team_note(cx))
            .when(self.board, |d| d.children(self.render_team(window, cx)))
            .when(self.making.is_some(), |d| {
                d.child(
                    Self::bar().child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(muted("Copying the project…").flex_1())
                            .child(button("agent-copy-cancel", "Cancel", false).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.making = None;
                                    cx.notify();
                                }),
                            )),
                    ),
                )
            })
            .when_some(chat.copy.as_ref().filter(|_| !board), |d, copy| {
                d.child(self.render_copy(chat, copy, cx))
            })
            .when(
                choosing && !board && chat.copy.is_none() && !self.copies.is_empty(),
                |d| d.child(self.render_copies(cx)),
            )
            .when(!board, |d| {
                d.child(div().flex_1().min_h_0().child(chat.panel.clone()))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_of_the_project_has_its_place_in_the_copy() {
        let (root, copy) = (Path::new("/p/app"), Path::new("/c/copy-1"));
        let at = |path: &str| in_copy(Path::new(path), root, copy);
        assert_eq!(at("/p/app"), Some(copy.to_path_buf()));
        assert_eq!(at("/p/app/web/src"), Some(copy.join("web").join("src")));
        assert_eq!(at("/p/application"), None);
    }
}
