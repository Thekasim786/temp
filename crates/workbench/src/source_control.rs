//! Source Control: the git state of the open folder, the Source Control view, and the
//! older text the editors' change bars compare against.
//!
//! - Git runs only for a repository the user trusts (it runs the repository's hooks
//!   and configured programs); until then the view says why it is off.
//! - Status is read off the UI thread after changes settle: at most one read runs at
//!   a time, a change during a read asks for one more, and the pause between reads
//!   grows with how long a read takes, so a build writing thousands of files cannot
//!   keep git busy.
//! - One git command that changes things runs at a time (staging, commit, push...), so
//!   they never fight over git's index lock.
//! - Change bars: one `cat-file` call asks for the index version of every open file;
//!   only versions that changed are read, and contents are cached by object id.

use std::collections::{HashMap, HashSet, VecDeque};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use editor::{Buffer, Editor};
use git::refs::Branch;
use git::{Cancel, Git, GitError, Head, Kind, Repo, RepoPath, Status, ops};
use gpui::{
    App, ClickEvent, Context, Entity, EntityId, EventEmitter, FocusHandle, Focusable, PromptLevel,
    SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, div, prelude::*,
    svg, uniform_list,
};
use ui::Row as _;
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use crate::actions::git_cmd as act;
use crate::git_marks::GitMarks;
use crate::language_servers::LanguageServers;

mod copies;
mod history;
mod pick;
pub use git::pick::{Replay, Tag};
pub use history::{BranchUse, GraphSource, StashUse};
pub use pick::TagUse;

/// Changes settle this long before status is read again.
const REFRESH_DELAY: Duration = Duration::from_millis(300);
/// The pause between reads never grows past this.
const MAX_REFRESH_GAP: Duration = Duration::from_secs(5);
/// Index versions kept for the change bars, by total size.
const BLOB_CACHE_BYTES: usize = 64 * 1024 * 1024;
const ROW_HEIGHT: f32 = 22.;
/// Paths listed in a confirmation before "and N more".
const CONFIRM_LIST: usize = 8;

/// A version of the repository's files a diff editor can show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Rev {
    /// Git's index (the staged copy).
    Index,
    /// The last commit.
    Head,
    /// A commit, by its full id.
    Commit(String),
}

impl Rev {
    /// How `git cat-file` names it before ":path" ("" is the index).
    pub fn spec(&self) -> &str {
        match self {
            Rev::Index => "",
            Rev::Head => "HEAD",
            Rev::Commit(oid) => oid,
        }
    }
}

/// A commit id cut to the length people read.
pub fn short_oid(oid: &str) -> &str {
    oid.get(..7).unwrap_or(oid)
}

/// What a diff editor compares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Compare {
    /// The file's own document (unsaved edits included) against git's index copy: the
    /// comparison the change bars show.
    WorkingTree,
    /// Two versions from git: (revision, path in the repository) for each side, `None`
    /// where there is no file.
    Versions {
        old: Option<(Rev, RepoPath)>,
        new: Option<(Rev, RepoPath)>,
    },
}

impl Compare {
    /// What the old and new sides show, and the tab title's note.
    pub fn labels(&self) -> (SharedString, SharedString, SharedString) {
        let fixed =
            |a: &'static str, b: &'static str, c: &'static str| (a.into(), b.into(), c.into());
        match self {
            Compare::WorkingTree => fixed("Index", "Working Tree", "Working Tree"),
            Compare::Versions { old, new } => match (old.as_ref(), new.as_ref()) {
                // One commit's change: its parent beside it.
                (old, Some((Rev::Commit(oid), path))) => {
                    let short: SharedString = short_oid(oid).to_string().into();
                    let old = match old {
                        // A rename names the file it was.
                        Some((Rev::Commit(parent), old)) if old != path => {
                            format!("{} · {}", short_oid(parent), old.display()).into()
                        }
                        Some((Rev::Commit(parent), _)) => short_oid(parent).to_string().into(),
                        _ => "No earlier version".into(),
                    };
                    (old, short.clone(), short)
                }
                (None, Some(_)) => fixed("Not in the last commit", "Index", "Added"),
                (Some((Rev::Head, _)), None) => fixed("HEAD", "Deleted in the index", "Deleted"),
                (Some(_), None) => fixed("Index", "Deleted", "Deleted"),
                _ => fixed("HEAD", "Index", "Index"),
            },
        }
    }
}

/// Both sides of a git-only comparison, read and decoded.
pub struct LoadedVersions {
    /// The object ids read, to skip reading them again when nothing changed.
    pub ids: Vec<Option<String>>,
    pub old: String,
    pub new: String,
    /// Why there is nothing to show (a binary or very large file).
    pub problem: Option<String>,
}

pub enum ScmEvent {
    Message(String),
    /// Open this file in an editor.
    Open(PathBuf),
    /// Show what changed in this file.
    OpenChange(PathBuf, Compare),
    /// Status was read again (open comparisons from git may be out of date).
    Refreshed,
    /// Ask whether to trust this folder (the repository's top folder).
    AskTrust(PathBuf),
    /// Show these branches to switch to.
    PickBranch(Vec<Branch>),
    /// Ask for a new branch name.
    AskBranchName,
    /// Show these branches to merge or delete.
    PickBranchFor(BranchUse, Vec<Branch>),
    /// Ask for the name of a new tag at this commit.
    AskTag(String),
    /// Show these tags to delete or push.
    PickTag(TagUse, Vec<Tag>),
    /// Show these stashes to apply, pop or drop.
    PickStash(StashUse, Vec<git::history::Stash>),
    /// Ask for a stash's message.
    AskStashMessage {
        untracked: bool,
    },
    /// Show every Git command (the view's "More Actions" button).
    MoreActions,
    /// Show the commits that changed a file, to pick one to view.
    PickFileCommit(SharedString, Vec<git::history::FileCommit>),
}

#[derive(Clone, Debug, PartialEq)]
enum State {
    NoFolder,
    Looking,
    /// git is missing or too old.
    NoGit(SharedString),
    NoRepository,
    /// The repository's top folder is not trusted.
    NotTrusted(PathBuf),
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Group {
    Merge,
    Staged,
    Changes,
}

impl Group {
    fn title(self) -> &'static str {
        match self {
            Group::Merge => "Merge Changes",
            Group::Staged => "Staged Changes",
            Group::Changes => "Changes",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Header(Group, usize),
    File(Group, usize),
}

/// Index versions by object id, bounded by total size (oldest dropped first).
#[derive(Default)]
struct BlobCache {
    blobs: HashMap<String, Arc<[u8]>>,
    order: VecDeque<String>,
    bytes: usize,
}

impl BlobCache {
    fn get(&self, oid: &str) -> Option<Arc<[u8]>> {
        self.blobs.get(oid).cloned()
    }

    fn insert(&mut self, oid: String, blob: Arc<[u8]>) {
        if self.blobs.contains_key(&oid) || blob.len() > BLOB_CACHE_BYTES {
            return;
        }
        self.bytes += blob.len();
        self.order.push_back(oid.clone());
        self.blobs.insert(oid, blob);
        while self.bytes > BLOB_CACHE_BYTES {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            if let Some(b) = self.blobs.remove(&old) {
                self.bytes -= b.len();
            }
        }
    }
}

pub struct SourceControl {
    focus_handle: FocusHandle,
    folder: Option<PathBuf>,
    /// Looked up once, the first time a folder is opened.
    git: Option<Result<Git, SharedString>>,
    repo: Option<Repo>,
    state: State,
    status: Option<Status>,
    /// The same status as marks for file lists.
    marks: Option<Arc<GitMarks>>,
    rows: Vec<Row>,
    collapsed: HashSet<Group>,
    selected: Option<usize>,
    message: Entity<Editor>,
    /// The git command that changes things now running, for showing and cancelling.
    busy: Option<SharedString>,
    cancel: Cancel,
    /// Why the last status read failed.
    error: Option<SharedString>,
    /// Text for the message box, set on the next render (which has the window that
    /// needs): empty after a commit, the message of an undone commit, git's message
    /// for a merge.
    set_message: Option<String>,
    /// The message git prepared, as it was put in the box.
    offered: Option<String>,
    /// Cancels the blame running, when another starts.
    blame_cancel: Cancel,
    /// Cancels the file history being read, when another is asked for.
    history_cancel: Cancel,
    refreshing: bool,
    refresh_again: bool,
    last_cost: Duration,
    _refresh: Option<Task<()>>,
    /// Bumped whenever the folder or trust changes, so results for the old one are
    /// dropped.
    generation: u64,
    /// The open documents (registered by [`Self::track_buffer`]; closed ones drop
    /// out). Kept here rather than asked of the workspace, so Source Control never
    /// reads the workspace while the workspace is calling into it.
    tracked: HashMap<EntityId, WeakEntity<Buffer>>,
    /// The index version each open document's change bars compare against.
    bases: HashMap<EntityId, Option<String>>,
    blobs: BlobCache,
    /// Watches git's folder when it is outside the open folder.
    _watch: Option<(fileops::Watcher, Task<()>)>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ScmEvent> for SourceControl {}

impl Focusable for SourceControl {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Drop for SourceControl {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.blame_cancel.cancel();
        self.history_cancel.cancel();
    }
}

/// The remote to publish to: "origin", or the only one.
fn usual_remote(remotes: Vec<String>) -> Option<String> {
    if remotes.iter().any(|r| r == "origin") {
        Some("origin".into())
    } else if remotes.len() == 1 {
        remotes.into_iter().next()
    } else {
        None
    }
}

impl SourceControl {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let message = cx.new(Editor::text_box);
        let mut subscriptions = vec![cx.observe(&message, |_, _, cx| cx.notify())];
        // Trust is granted and revoked in the language servers' manager.
        if let Some(servers) = LanguageServers::global(cx) {
            subscriptions.push(cx.observe(&servers, |this, _, cx| this.check_trust(cx)));
        }
        Self {
            focus_handle: cx.focus_handle(),
            folder: None,
            git: None,
            repo: None,
            state: State::NoFolder,
            status: None,
            marks: None,
            rows: Vec::new(),
            collapsed: HashSet::new(),
            selected: None,
            message,
            busy: None,
            cancel: Cancel::default(),
            error: None,
            set_message: None,
            offered: None,
            blame_cancel: Cancel::default(),
            history_cancel: Cancel::default(),
            refreshing: false,
            refresh_again: false,
            last_cost: Duration::ZERO,
            _refresh: None,
            generation: 0,
            tracked: HashMap::new(),
            bases: HashMap::new(),
            blobs: BlobCache::default(),
            _watch: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    // ------------------------------------------------------------------ state

    /// The branch for the status bar, with commits to pull and push.
    pub fn branch(&self) -> Option<(SharedString, u32, u32, bool)> {
        let status = self
            .status
            .as_ref()
            .filter(|_| self.state == State::Ready)?;
        let label = match (&status.head, &status.rebase_branch) {
            (_, Some(branch)) if status.rebasing => format!("{branch} (rebasing)"),
            (Head::Detached(oid), _) if status.rebasing => format!("{oid} (rebasing)"),
            (Head::Detached(oid), _) => format!("{oid} (detached)"),
            (head, _) => head.label().to_string(),
        };
        Some((
            label.into(),
            status.behind,
            status.ahead,
            status.upstream.is_some(),
        ))
    }

    /// The running git command that changes things, if any.
    pub fn busy(&self) -> Option<SharedString> {
        self.busy.clone()
    }

    /// Changed files, for the activity bar badge.
    pub fn change_count(&self) -> usize {
        self.status
            .as_ref()
            .filter(|_| self.state == State::Ready)
            .map_or(0, |s| s.entries.len() + s.omitted)
    }

    /// What changed, for the Explorer (none until git has said).
    pub fn marks(&self) -> Option<&Arc<GitMarks>> {
        self.marks.as_ref()
    }

    pub fn message_editor(&self) -> &Entity<Editor> {
        &self.message
    }

    /// The open folder changed (or closed).
    pub fn set_folder(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        self.generation += 1;
        self.cancel.cancel();
        self.cancel = Cancel::default();
        self.busy = None;
        self.folder = folder.clone();
        self.repo = None;
        self.status = None;
        self.marks = None;
        self.error = None;
        self.refreshing = false;
        self.refresh_again = false;
        self._refresh = None;
        self._watch = None;
        self.rebuild_rows();
        self.clear_bases(cx);
        let Some(folder) = folder else {
            self.state = State::NoFolder;
            return cx.notify();
        };
        self.state = State::Looking;
        let generation = self.generation;
        let find_git = self.git.is_none();
        let check_dir = folder.clone();
        cx.spawn(async move |this, cx| {
            let (git, repo) = cx
                .background_spawn(async move {
                    let git = find_git.then(|| match Git::find() {
                        None => Err(SharedString::from(
                            "Git is not installed (or not on PATH). Install Git to use \
                             Source Control.",
                        )),
                        Some(git) => match git.check_version(&check_dir) {
                            Ok(_) => Ok(git),
                            Err(err) => Err(err.to_string().into()),
                        },
                    });
                    (git, git::repo::discover(&check_dir))
                })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                if let Some(git) = git {
                    this.git = Some(git);
                }
                this.repo = repo;
                this.check_trust(cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn git(&self) -> Option<&Git> {
        self.git.as_ref()?.as_ref().ok()
    }

    /// Works out whether git may run, and starts or stops accordingly.
    fn check_trust(&mut self, cx: &mut Context<Self>) {
        if matches!(self.state, State::NoFolder) || self.folder.is_none() {
            return;
        }
        let next = match (&self.git, &self.repo) {
            (None, _) => State::Looking,
            (Some(Err(why)), _) => State::NoGit(why.clone()),
            (Some(Ok(_)), None) => State::NoRepository,
            (Some(Ok(_)), Some(repo)) => {
                let trusted = LanguageServers::global(cx)
                    .is_some_and(|s| s.read(cx).trusted_by(&repo.root).is_some());
                if trusted {
                    State::Ready
                } else {
                    State::NotTrusted(repo.root.clone())
                }
            }
        };
        if next == self.state {
            return;
        }
        let was_ready = self.state == State::Ready;
        self.state = next;
        if self.state == State::Ready {
            self.start(cx);
        } else if was_ready {
            // Trust was revoked: stop at once and forget what git said.
            self.generation += 1;
            self.cancel.cancel();
            self.cancel = Cancel::default();
            self.busy = None;
            self.status = None;
            self.marks = None;
            self._refresh = None;
            self.refreshing = false;
            self._watch = None;
            self.rebuild_rows();
            self.clear_bases(cx);
        }
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        let (Some(repo), Some(folder)) = (&self.repo, &self.folder) else {
            return;
        };
        // Git's folder outside the open folder (the folder is part of a bigger
        // repository) is watched on its own; inside, the folder watcher reports it.
        if !repo.git_dir.starts_with(folder) {
            let (tx, mut rx) = futures::channel::mpsc::unbounded();
            if let Ok(watcher) = fileops::Watcher::repository(&repo.git_dir, move |change| {
                let _ = tx.unbounded_send(change);
            }) {
                let task = cx.spawn(async move |this, cx| {
                    use futures::StreamExt;
                    while rx.next().await.is_some() {
                        if this.update(cx, |this, cx| this.refresh_later(cx)).is_err() {
                            break;
                        }
                    }
                });
                self._watch = Some((watcher, task));
            }
        }
        self.request_refresh(Duration::ZERO, cx);
    }

    /// Something changed on disk or in git's folder: read the status again soon.
    pub fn refresh_later(&mut self, cx: &mut Context<Self>) {
        self.request_refresh(REFRESH_DELAY, cx);
    }

    fn request_refresh(&mut self, delay: Duration, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return;
        }
        if self.refreshing {
            self.refresh_again = true;
            return;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        self.refreshing = true;
        let wait = if delay.is_zero() {
            Duration::ZERO
        } else {
            delay.max(self.last_cost * 2).min(MAX_REFRESH_GAP)
        };
        let generation = self.generation;
        self._refresh = Some(cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            let started = Instant::now();
            let root = repo.root.clone();
            let git_dir = repo.git_dir.clone();
            let result = cx
                .background_spawn(async move {
                    ops::status(&git, &root, None).map(|mut status| {
                        status.rebasing = git::repo::rebase_in_progress(&git_dir);
                        if status.rebasing {
                            status.rebase_branch = git::repo::rebase_branch(&git_dir);
                        }
                        let marks = GitMarks::new(&root, &status.entries);
                        (status, marks)
                    })
                })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.refreshing = false;
                this.last_cost = started.elapsed();
                match result {
                    Ok((status, marks)) => {
                        this.error = None;
                        this.set_status(status, marks, cx);
                    }
                    Err(err) => this.error = Some(err.to_string().into()),
                }
                if std::mem::take(&mut this.refresh_again) {
                    this.request_refresh(REFRESH_DELAY, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn set_status(&mut self, status: Status, marks: GitMarks, cx: &mut Context<Self>) {
        let changed = self.status.as_ref() != Some(&status);
        self.status = Some(status);
        if changed {
            self.marks = Some(Arc::new(marks));
            self.rebuild_rows();
        }
        cx.emit(ScmEvent::Refreshed);
        // The index may have changed even when the list did not (staging a file
        // whose working copy also changed), so the bars' bases are checked each time:
        // one quick git call for all open files.
        let buffers = self.open_buffers();
        self.update_bases(buffers, true, cx);
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        let Some(status) = &self.status else {
            self.selected = None;
            return;
        };
        let mut groups: [(Group, Vec<usize>); 3] = [
            (Group::Merge, Vec::new()),
            (Group::Staged, Vec::new()),
            (Group::Changes, Vec::new()),
        ];
        for (i, e) in status.entries.iter().enumerate() {
            if e.conflict.is_some() {
                groups[0].1.push(i);
                continue;
            }
            if e.staged.is_some() {
                groups[1].1.push(i);
            }
            if e.unstaged.is_some() {
                groups[2].1.push(i);
            }
        }
        for (group, mut files) in groups {
            if files.is_empty() {
                continue;
            }
            files.sort_by(|&a, &b| {
                let (a, b) = (&status.entries[a], &status.entries[b]);
                (a.path.file_name(), &a.path).cmp(&(b.path.file_name(), &b.path))
            });
            self.rows.push(Row::Header(group, files.len()));
            if !self.collapsed.contains(&group) {
                self.rows
                    .extend(files.into_iter().map(|i| Row::File(group, i)));
            }
        }
        if self.selected.is_some_and(|s| s >= self.rows.len()) {
            self.selected = None;
        }
    }

    // ------------------------------------------------------------------ change bars

    /// Starts or refreshes the change bars of `buffer` (a document just opened).
    pub fn track_buffer(&mut self, buffer: Entity<Buffer>, cx: &mut Context<Self>) {
        self.tracked.insert(buffer.entity_id(), buffer.downgrade());
        self.update_bases(vec![buffer], false, cx);
    }

    /// Every open document (forgetting closed ones).
    fn open_buffers(&mut self) -> Vec<Entity<Buffer>> {
        let mut open = Vec::with_capacity(self.tracked.len());
        self.tracked.retain(|_, weak| match weak.upgrade() {
            Some(buffer) => {
                open.push(buffer);
                true
            }
            None => false,
        });
        // Documents a file is shown by, in a stable order.
        open.sort_by_key(|b| b.entity_id());
        open
    }

    /// Gives each of `buffers` the index version of its file to compare against. With
    /// `all`, `buffers` is every open document and bases of closed ones are forgotten.
    fn update_bases(&mut self, buffers: Vec<Entity<Buffer>>, all: bool, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        if all {
            let open: HashSet<EntityId> = buffers.iter().map(|b| b.entity_id()).collect();
            self.bases.retain(|id, _| open.contains(id));
        }
        // (buffer, its path in the repository, its encoding) for files in the repo.
        let mut wanted = Vec::new();
        for buffer in buffers {
            let doc = buffer.read(cx).doc();
            let path = doc
                .path
                .as_deref()
                .and_then(|p| RepoPath::from_path(&repo.root, p));
            match path {
                Some(path) => wanted.push((buffer.clone(), path, doc.encoding)),
                None => {
                    if self.bases.remove(&buffer.entity_id()).is_some() {
                        buffer.update(cx, |b, cx| b.set_diff_base(None, cx));
                    }
                }
            }
        }
        if wanted.is_empty() {
            return;
        }
        let paths: Vec<RepoPath> = wanted.iter().map(|(_, p, _)| p.clone()).collect();
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let root = repo.root.clone();
            let found = {
                let git = git.clone();
                cx.background_spawn(async move { ops::index_objects(&git, &root, &paths) })
                    .await
            };
            let Ok(found) = found else {
                return;
            };
            // Which documents need a new base, and which contents are not cached.
            let Ok(plan) = this.update(cx, |this, _| {
                let mut changed = Vec::new();
                let mut missing = Vec::new();
                for (buffer, path, encoding) in wanted {
                    let object = found
                        .get(&path)
                        .filter(|o| o.size as usize <= text::line_diff::MAX_BASE_BYTES);
                    let oid = object.map(|o| o.oid.clone());
                    if this.bases.get(&buffer.entity_id()) == Some(&oid) {
                        continue;
                    }
                    let cached = oid.as_deref().and_then(|o| this.blobs.get(o));
                    if let (Some(oid), None) = (&oid, &cached) {
                        missing.push(oid.clone());
                    }
                    changed.push((buffer, path, encoding, oid, cached));
                }
                missing.sort();
                missing.dedup();
                (changed, missing)
            }) else {
                return;
            };
            let (changed, missing) = plan;
            if changed.is_empty() {
                return;
            }
            let read = if missing.is_empty() {
                HashMap::new()
            } else {
                let root = repo.root.clone();
                cx.background_spawn(async move {
                    let oids: Vec<&String> = missing.iter().collect();
                    ops::read_blobs(&git, &root, &oids).unwrap_or_default()
                })
                .await
            };
            let read: HashMap<String, Arc<[u8]>> =
                read.into_iter().map(|(k, v)| (k, Arc::from(v))).collect();
            // Decoding big files is real work: off the UI thread too.
            let jobs: Vec<_> = changed
                .into_iter()
                .map(|(buffer, path, encoding, oid, cached)| {
                    let bytes = cached.or_else(|| oid.as_ref().and_then(|o| read.get(o).cloned()));
                    (buffer, path, encoding, oid, bytes)
                })
                .collect();
            let decoded = {
                let inputs: Vec<_> = jobs
                    .iter()
                    .map(|(_, _, encoding, _, bytes)| (*encoding, bytes.clone()))
                    .collect();
                cx.background_spawn(async move {
                    inputs
                        .into_iter()
                        .map(|(encoding, bytes)| {
                            bytes
                                .and_then(|b| text::line_diff::decode_base(&b, encoding))
                                .map(Arc::<str>::from)
                        })
                        .collect::<Vec<_>>()
                })
                .await
            };
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                for (oid, bytes) in read {
                    this.blobs.insert(oid, bytes);
                }
                for ((buffer, path, _, oid, _), base) in jobs.into_iter().zip(decoded) {
                    // The document may have moved to another file meanwhile.
                    let still = buffer
                        .read(cx)
                        .doc()
                        .path
                        .as_deref()
                        .and_then(|p| RepoPath::from_path(&repo.root, p))
                        .is_some_and(|p| p == path);
                    if !still {
                        continue;
                    }
                    let oid = if base.is_some() { oid } else { None };
                    this.bases.insert(buffer.entity_id(), oid);
                    buffer.update(cx, |b, cx| b.set_diff_base(base, cx));
                }
            })
            .ok();
        })
        .detach();
    }

    /// Removes every change bar (git is off for this folder now).
    fn clear_bases(&mut self, cx: &mut Context<Self>) {
        if self.bases.is_empty() {
            return;
        }
        self.bases.clear();
        for buffer in self.open_buffers() {
            buffer.update(cx, |b, cx| b.set_diff_base(None, cx));
        }
    }

    // ------------------------------------------------------------------ operations

    /// Runs a git command that changes things, one at a time, then reads the status.
    fn run_op(
        &mut self,
        label: &str,
        cx: &mut Context<Self>,
        op: impl FnOnce(&Git, &Path, &Cancel) -> Result<Option<String>, GitError> + Send + 'static,
    ) -> bool {
        self.run_op_then(label, cx, op, |_, _, _| {})
    }

    /// [`Self::run_op`], then `then` with whether it worked.
    fn run_op_then(
        &mut self,
        label: &str,
        cx: &mut Context<Self>,
        op: impl FnOnce(&Git, &Path, &Cancel) -> Result<Option<String>, GitError> + Send + 'static,
        then: impl FnOnce(&mut Self, bool, &mut Context<Self>) + 'static,
    ) -> bool {
        if self.state != State::Ready {
            self.say(self.unavailable_reason(), cx);
            return false;
        }
        if let Some(busy) = &self.busy {
            self.say(format!("Wait for “{busy}” to finish."), cx);
            return false;
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return false;
        };
        let label: SharedString = label.to_string().into();
        self.busy = Some(label.clone());
        let cancel = self.cancel.clone();
        let generation = self.generation;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { op(&git, &repo.root, &cancel) })
                .await;
            this.update(cx, |this, cx| {
                if this.generation != generation {
                    return;
                }
                this.busy = None;
                then(this, result.is_ok(), cx);
                match result {
                    Ok(Some(done)) => this.say(done, cx),
                    Ok(None) => {}
                    Err(GitError::Cancelled) => this.say(format!("{label}: cancelled"), cx),
                    Err(err) => this.say(format!("{label}: {err}"), cx),
                }
                this.request_refresh(Duration::ZERO, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
        true
    }

    fn say(&self, message: String, cx: &mut Context<Self>) {
        cx.emit(ScmEvent::Message(message));
    }

    fn unavailable_reason(&self) -> String {
        match &self.state {
            State::NoFolder => "Open a folder to use Source Control.".into(),
            State::Looking => "Source Control is still starting.".into(),
            State::NoGit(why) => why.to_string(),
            State::NoRepository => "This folder is not a Git repository.".into(),
            State::NotTrusted(_) => {
                "Trust this folder to use Source Control (Git runs the repository's hooks).".into()
            }
            State::Ready => String::new(),
        }
    }

    /// Cancels the running fetch, pull, push or commit.
    pub fn cancel_running(&mut self, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            self.cancel.cancel();
            self.cancel = Cancel::default();
            cx.notify();
        }
    }

    fn entries_in(&self, group: Group) -> Vec<usize> {
        let Some(status) = &self.status else {
            return Vec::new();
        };
        status
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| match group {
                Group::Merge => e.conflict.is_some(),
                Group::Staged => e.conflict.is_none() && e.staged.is_some(),
                Group::Changes => e.conflict.is_none() && e.unstaged.is_some(),
            })
            .map(|(i, _)| i)
            .collect()
    }

    fn paths_of(&self, entries: &[usize], with_origins: bool) -> Vec<RepoPath> {
        let Some(status) = &self.status else {
            return Vec::new();
        };
        let mut paths = Vec::new();
        for &i in entries {
            let Some(e) = status.entries.get(i) else {
                continue;
            };
            paths.push(e.path.clone());
            if with_origins && let Some(orig) = &e.orig {
                paths.push(orig.clone());
            }
        }
        paths
    }

    fn stage(&mut self, entries: Vec<usize>, cx: &mut Context<Self>) {
        let paths = self.paths_of(&entries, false);
        if paths.is_empty() {
            return;
        }
        self.run_op("Stage", cx, move |git, root, _| {
            ops::stage(git, root, &paths).map(|_| None)
        });
    }

    fn unstage(&mut self, entries: Vec<usize>, cx: &mut Context<Self>) {
        let paths = self.paths_of(&entries, true);
        if paths.is_empty() {
            return;
        }
        let unborn = matches!(self.status.as_ref().map(|s| &s.head), Some(Head::Unborn(_)));
        self.run_op("Unstage", cx, move |git, root, _| {
            ops::unstage(git, root, &paths, unborn).map(|_| None)
        });
    }

    /// Throws away unstaged changes after asking: tracked files go back to the index's
    /// copy, untracked files go to the trash.
    fn discard(&mut self, entries: Vec<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(status), Some(repo)) = (&self.status, &self.repo) else {
            return;
        };
        let mut tracked = Vec::new();
        let mut untracked = Vec::new();
        for &i in &entries {
            let Some(e) = status.entries.get(i) else {
                continue;
            };
            match e.unstaged {
                Some(Kind::Untracked) => {
                    if let Some(path) = e.path.to_path(&repo.root) {
                        untracked.push((e.path.display(), path));
                    }
                }
                Some(_) => tracked.push(e.path.clone()),
                None => {}
            }
        }
        if tracked.is_empty() && untracked.is_empty() {
            return;
        }
        let names: Vec<String> = tracked
            .iter()
            .map(RepoPath::display)
            .chain(untracked.iter().map(|(n, _)| n.clone()))
            .collect();
        let question = if names.len() == 1 {
            format!("Discard the changes in “{}”?", names[0])
        } else {
            format!("Discard the changes in {} files?", names.len())
        };
        let mut detail = list_detail(&names);
        if !tracked.is_empty() {
            detail.push_str("\n\nChanged files go back to their staged or committed version. This cannot be undone.");
        }
        if !untracked.is_empty() {
            detail.push_str(&format!(
                "\n\nNew files are moved to the {}.",
                if cfg!(windows) {
                    "Recycle Bin"
                } else {
                    "Trash"
                }
            ));
        }
        let answer = crate::questions::ask(
            PromptLevel::Warning,
            &question,
            Some(&detail),
            &["Discard", "Cancel"],
            window,
            cx,
        );
        let root = repo.root.clone();
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |this, cx| {
                this.run_op("Discard Changes", cx, move |git, _, _| {
                    ops::discard(git, &root, &tracked)?;
                    let mut failed = Vec::new();
                    for (name, path) in &untracked {
                        if let Err(err) = fileops::trash(&root, path) {
                            failed.push(format!("{name}: {err:#}"));
                        }
                    }
                    if failed.is_empty() {
                        Ok(None)
                    } else {
                        Err(GitError::Failed {
                            code: None,
                            message: format!("not moved to the trash: {}", failed.join("; ")),
                        })
                    }
                });
            })
            .ok();
        })
        .detach();
    }

    /// Commits the staged changes with the typed message. With nothing staged, offers
    /// to stage everything first.
    pub fn commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return self.say(self.unavailable_reason(), cx);
        }
        let Some(status) = &self.status else {
            return self.say("Source Control is still reading the repository.".into(), cx);
        };
        if status.rebasing {
            // The commit being replayed keeps its own message.
            return self.continue_rebase(cx);
        }
        let message = self.message.read(cx).text();
        if message.trim().is_empty() {
            self.say("Type a commit message first.".into(), cx);
            let handle = self.message.focus_handle(cx);
            window.focus(&handle, cx);
            return;
        }
        if status.entries.iter().any(|e| e.conflict.is_some()) {
            return self.say(
                "Resolve the merge conflicts and stage the files before committing.".into(),
                cx,
            );
        }
        let staged = status.entries.iter().any(|e| e.staged.is_some());
        let unstaged = status.entries.iter().any(|e| e.unstaged.is_some());
        let branch = status.head.label().to_string();
        if staged {
            self.start_commit(message, false, branch, cx);
        } else if !unstaged {
            self.say("There are no changes to commit.".into(), cx);
        } else {
            let answer = crate::questions::ask(
                PromptLevel::Info,
                "There are no staged changes. Stage all your changes and commit them?",
                Some("This includes new files that are not tracked yet."),
                &["Stage All and Commit", "Cancel"],
                window,
                cx,
            );
            cx.spawn(async move |this, cx| {
                if answer.await == Ok(0) {
                    this.update(cx, |this, cx| this.start_commit(message, true, branch, cx))
                        .ok();
                }
            })
            .detach();
        }
    }

    fn start_commit(
        &mut self,
        message: String,
        stage_all: bool,
        branch: String,
        cx: &mut Context<Self>,
    ) {
        let committed = message.clone();
        self.run_op_then(
            "Commit",
            cx,
            move |git, root, cancel| {
                if stage_all {
                    ops::stage_all(git, root)?;
                }
                ops::commit(git, root, &message, cancel)?;
                Ok(Some(format!("Committed to “{branch}”.")))
            },
            move |this, ok, cx| {
                // The box empties only once the commit is made, and only if it still
                // holds what was committed.
                if ok && this.message.read(cx).text() == committed {
                    this.set_message = Some(String::new());
                    cx.notify();
                }
            },
        );
    }

    fn pull_push(&mut self, pull: bool, push: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return self.say(self.unavailable_reason(), cx);
        }
        let Some(status) = &self.status else {
            return;
        };
        let branch = match &status.head {
            Head::Branch(name) => name.clone(),
            Head::Unborn(_) => {
                return self.say("There are no commits to push or pull yet.".into(), cx);
            }
            Head::Detached(_) => {
                return self.say("Switch to a branch first (HEAD is detached).".into(), cx);
            }
        };
        if status.upstream.is_some() {
            let label = match (pull, push) {
                (true, true) => "Sync",
                (true, false) => "Pull",
                _ => "Push",
            };
            self.run_op(label, cx, move |git, root, cancel| {
                if pull {
                    ops::pull(git, root, cancel)?;
                }
                if push {
                    ops::push(git, root, None, cancel)?;
                }
                Ok(Some(format!("{label}: done.")))
            });
            return;
        }
        if !push {
            return self.say(
                format!(
                    "“{branch}” has no upstream branch to pull from. Push it first to publish it."
                ),
                cx,
            );
        }
        // No upstream: offer to publish the branch to the repository's remote.
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let remotes = cx.background_spawn(async move { ops::remotes(&git, &repo.root) });
        cx.spawn_in(window, async move |this, cx| {
            let remote = usual_remote(remotes.await.unwrap_or_default());
            this.update_in(cx, |this, window, cx| {
                let Some(remote) = remote else {
                    return this.say(
                        "This repository has no remote to publish to. Add one with “git remote add” in the terminal (publishing to GitHub from here is coming).".into(),
                        cx,
                    );
                };
                let answer = crate::questions::ask(
                    PromptLevel::Info,
                    &format!("Publish “{branch}” to “{remote}”?"),
                    Some("The branch has no upstream branch yet. Publishing pushes it and tracks it from now on."),
                    &["Publish Branch", "Cancel"],
                    window, cx,
                );
                cx.spawn(async move |this, cx| {
                    if answer.await != Ok(0) {
                        return;
                    }
                    this.update(cx, |this, cx| {
                        this.run_op("Publish Branch", cx, move |git, root, cancel| {
                            ops::push(git, root, Some((&remote, &branch)), cancel)?;
                            Ok(Some(format!("Published “{branch}” to “{remote}”.")))
                        });
                    })
                    .ok();
                })
                .detach();
            })
            .ok();
        })
        .detach();
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        self.run_op("Fetch", cx, |git, root, cancel| {
            ops::fetch(git, root, cancel).map(|_| Some("Fetched.".into()))
        });
    }

    /// Lists branches to switch to (shown by the workspace).
    fn checkout(&mut self, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return self.say(self.unavailable_reason(), cx);
        }
        let (Some(git), Some(repo)) = (self.git().cloned(), self.repo.clone()) else {
            return;
        };
        let list = cx.background_spawn(async move { ops::branches(&git, &repo.root) });
        cx.spawn(async move |this, cx| {
            let list = list.await;
            this.update(cx, |this, cx| match list {
                Ok(list) => cx.emit(ScmEvent::PickBranch(list)),
                Err(err) => this.say(format!("Branches could not be listed: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    /// Switches to `branch`, picked from [`ScmEvent::PickBranch`] (`all`). A remote
    /// branch gets a local branch that tracks it, unless one of that name exists:
    /// then that one is used.
    pub fn switch_to(&mut self, branch: &Branch, all: &[Branch], cx: &mut Context<Self>) {
        if branch.current {
            return;
        }
        let (name, remote) = if branch.remote {
            let local = branch
                .name
                .split_once('/')
                .map_or(branch.name.as_str(), |(_, rest)| rest);
            if all.iter().any(|b| !b.remote && b.name == local) {
                (local.to_string(), false)
            } else {
                (branch.name.clone(), true)
            }
        } else {
            (branch.name.clone(), false)
        };
        let shown = if remote {
            name.split_once('/')
                .map_or(name.clone(), |(_, r)| r.to_string())
        } else {
            name.clone()
        };
        self.run_op("Checkout", cx, move |git, root, _| {
            ops::switch(git, root, &name, remote)?;
            Ok(Some(format!("Switched to “{shown}”.")))
        });
    }

    fn create_branch(&mut self, cx: &mut Context<Self>) {
        if self.state != State::Ready {
            return self.say(self.unavailable_reason(), cx);
        }
        cx.emit(ScmEvent::AskBranchName);
    }

    /// Creates branch `name` (typed after [`ScmEvent::AskBranchName`]) and switches to
    /// it.
    pub fn create_branch_named(&mut self, name: String, cx: &mut Context<Self>) {
        let name = name.trim().to_string();
        if name.is_empty() {
            return;
        }
        self.run_op("Create Branch", cx, move |git, root, _| {
            let name = ops::check_branch_name(git, root, &name)?;
            ops::create_branch(git, root, &name)?;
            Ok(Some(format!("Created and switched to “{name}”.")))
        });
    }

    fn init(&mut self, cx: &mut Context<Self>) {
        let (State::NoRepository, Some(folder), Some(git)) =
            (&self.state, self.folder.clone(), self.git().cloned())
        else {
            return self.say(
                match &self.state {
                    State::Ready => "This folder is already in a Git repository.".into(),
                    _ => self.unavailable_reason(),
                },
                cx,
            );
        };
        // Making a repository runs nothing from the folder, so no trust is needed for
        // it; using it afterwards does need trust.
        let task = cx.background_spawn({
            let folder = folder.clone();
            async move { ops::init(&git, &folder) }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| match result {
                Ok(()) => {
                    this.say("Initialized a Git repository.".into(), cx);
                    this.set_folder(Some(folder), cx);
                }
                Err(err) => this.say(format!("Initialize Repository: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    // ------------------------------------------------------------------ actions

    /// The file of the active editor, as entries of the status (for Stage Changes and
    /// friends from the palette).
    fn entries_for_path(&self, path: &Path) -> Vec<usize> {
        let (Some(status), Some(repo)) = (&self.status, &self.repo) else {
            return Vec::new();
        };
        let Some(rel) = RepoPath::from_path(&repo.root, path) else {
            return Vec::new();
        };
        status
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| e.path == rel)
            .map(|(i, _)| i)
            .collect()
    }

    /// What Open Changes compares for `path`: its unstaged changes if it has any,
    /// else its staged ones, else the file against git's copy (no changes).
    pub fn compare_for(&self, path: &Path) -> Result<Compare, String> {
        if self.state != State::Ready {
            return Err(self.unavailable_reason());
        }
        let Some(repo) = &self.repo else {
            return Err(self.unavailable_reason());
        };
        let Some(rel) = RepoPath::from_path(&repo.root, path) else {
            return Err("This file is not in the repository.".into());
        };
        let entry = self
            .status
            .as_ref()
            .and_then(|s| s.entries.iter().find(|e| e.path == rel));
        Ok(match entry {
            None => Compare::WorkingTree,
            Some(e) if e.unstaged == Some(Kind::Untracked) => {
                return Err("This file is new: Git has no copy of it to compare with.".into());
            }
            Some(e) if e.unstaged.is_none() && e.staged.is_some() => Compare::Versions {
                old: (e.staged != Some(Kind::Added))
                    .then(|| (Rev::Head, e.orig.clone().unwrap_or_else(|| rel.clone()))),
                new: (e.staged != Some(Kind::Deleted)).then(|| (Rev::Index, rel.clone())),
            },
            Some(_) => Compare::WorkingTree,
        })
    }

    /// Runs a Source Control command from the palette or a key. `active` is the file
    /// of the active editor, for the commands about one file.
    pub fn run_action(
        &mut self,
        action: &dyn gpui::Action,
        active: Option<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let any = action.as_any();
        let for_active = |this: &Self, group: Group| -> Vec<usize> {
            let wanted: HashSet<usize> = this.entries_in(group).into_iter().collect();
            active
                .as_deref()
                .map(|p| this.entries_for_path(p))
                .unwrap_or_default()
                .into_iter()
                .filter(|i| wanted.contains(i))
                .collect()
        };
        if any.is::<act::Commit>() {
            self.commit(window, cx);
        } else if any.is::<act::StageAll>() {
            let mut all = self.entries_in(Group::Changes);
            all.extend(self.entries_in(Group::Merge));
            self.stage(all, cx);
        } else if any.is::<act::UnstageAll>() {
            let all = self.entries_in(Group::Staged);
            self.unstage(all, cx);
        } else if any.is::<act::StageFile>() {
            let mut files = for_active(self, Group::Changes);
            files.extend(for_active(self, Group::Merge));
            if files.is_empty() {
                return self.say("The active file has no changes to stage.".into(), cx);
            }
            self.stage(files, cx);
        } else if any.is::<act::UnstageFile>() {
            let files = for_active(self, Group::Staged);
            if files.is_empty() {
                return self.say("The active file has no staged changes.".into(), cx);
            }
            self.unstage(files, cx);
        } else if any.is::<act::DiscardFile>() {
            let files = for_active(self, Group::Changes);
            if files.is_empty() {
                return self.say("The active file has no changes to discard.".into(), cx);
            }
            self.discard(files, window, cx);
        } else if any.is::<act::Refresh>() {
            if self.state == State::Ready {
                self.request_refresh(Duration::ZERO, cx);
            } else {
                let folder = self.folder.clone();
                self.set_folder(folder, cx);
            }
        } else if any.is::<act::Checkout>() {
            self.checkout(cx);
        } else if any.is::<act::CreateBranch>() {
            self.create_branch(cx);
        } else if any.is::<act::Pull>() {
            self.pull_push(true, false, window, cx);
        } else if any.is::<act::Push>() {
            self.pull_push(false, true, window, cx);
        } else if any.is::<act::Sync>() {
            self.pull_push(true, true, window, cx);
        } else if any.is::<act::Fetch>() {
            self.fetch(cx);
        } else if any.is::<act::Init>() {
            self.init(cx);
        } else if any.is::<act::Stash>() {
            self.stash(false, window, cx);
        } else if any.is::<act::StashIncludeUntracked>() {
            self.stash(true, window, cx);
        } else if any.is::<act::StashApplyLatest>() {
            self.apply_latest_stash(false, cx);
        } else if any.is::<act::StashPopLatest>() {
            self.apply_latest_stash(true, cx);
        } else if any.is::<act::StashApply>() {
            self.pick_stash(StashUse::Apply, cx);
        } else if any.is::<act::StashPop>() {
            self.pick_stash(StashUse::Pop, cx);
        } else if any.is::<act::StashDrop>() {
            self.pick_stash(StashUse::Drop, cx);
        } else if any.is::<act::Merge>() {
            self.pick_branch_for(BranchUse::Merge, cx);
        } else if any.is::<act::DeleteBranch>() {
            self.pick_branch_for(BranchUse::Delete, cx);
        } else if any.is::<act::UndoCommit>() {
            self.undo_commit(window, cx);
        } else if any.is::<act::AbortMerge>() {
            self.abort_merge(window, cx);
        } else if any.is::<act::Rebase>() {
            self.pick_branch_for(BranchUse::Rebase, cx);
        } else if any.is::<act::ContinueRebase>() {
            self.continue_rebase(cx);
        } else if any.is::<act::AbortRebase>() {
            self.abort_rebase(window, cx);
        } else if any.is::<act::AbortPick>() {
            self.abort_replay(window, cx);
        } else if any.is::<act::CreateTag>() {
            self.tag_head(cx);
        } else if any.is::<act::DeleteTag>() {
            self.pick_tag(TagUse::Delete, cx);
        } else if any.is::<act::PushTag>() {
            self.pick_tag(TagUse::Push, cx);
        } else if any.is::<act::ViewFileHistory>() {
            self.file_history(active, cx);
        }
    }

    /// Opens a row's file (`group` None) or what changed in it there.
    fn open_entry(&mut self, index: usize, group: Option<Group>, cx: &mut Context<Self>) {
        let (Some(status), Some(repo)) = (&self.status, &self.repo) else {
            return;
        };
        let Some(entry) = status.entries.get(index) else {
            return;
        };
        let Some(path) = entry.path.to_path(&repo.root) else {
            return;
        };
        let p = || entry.path.clone();
        let compare = match group {
            None | Some(Group::Merge) => None,
            Some(Group::Staged) => Some(match entry.staged {
                Some(Kind::Added | Kind::Copied) => Compare::Versions {
                    old: None,
                    new: Some((Rev::Index, p())),
                },
                Some(Kind::Deleted) => Compare::Versions {
                    old: Some((Rev::Head, p())),
                    new: None,
                },
                _ => Compare::Versions {
                    old: Some((Rev::Head, entry.orig.clone().unwrap_or_else(p))),
                    new: Some((Rev::Index, p())),
                },
            }),
            Some(Group::Changes) => match entry.unstaged {
                Some(Kind::Deleted) => Some(Compare::Versions {
                    old: Some((Rev::Index, p())),
                    new: None,
                }),
                // New files have nothing to compare with: they open as they are.
                Some(Kind::Untracked | Kind::Added) => None,
                _ => Some(Compare::WorkingTree),
            },
        };
        let deleted = entry.unstaged == Some(Kind::Deleted)
            || (entry.unstaged.is_none() && entry.staged == Some(Kind::Deleted));
        match compare {
            Some(compare) => cx.emit(ScmEvent::OpenChange(path, compare)),
            None if deleted => self.say(format!("“{}” is deleted.", entry.path.display()), cx),
            None => cx.emit(ScmEvent::Open(path)),
        }
    }

    /// Reads both sides of a git-only comparison in the background, unless their
    /// objects are still `known` (then the result is `None`).
    pub fn load_versions(
        &self,
        compare: &Compare,
        known: Vec<Option<String>>,
        cx: &mut Context<Self>,
    ) -> Option<Task<Result<Option<LoadedVersions>, String>>> {
        let Compare::Versions { old, new } = compare.clone() else {
            return None;
        };
        if self.state != State::Ready {
            return None;
        }
        let (git, repo) = (self.git().cloned()?, self.repo.clone()?);
        Some(cx.background_spawn(async move {
            let root = repo.root.as_path();
            let max = text::line_diff::MAX_BASE_BYTES as u64;
            let mut objects = Vec::new();
            for side in [&old, &new] {
                objects.push(match side {
                    Some((rev, path)) => ops::version_objects(&git, root, path, &[rev.spec()])
                        .map_err(|e| e.to_string())?
                        .pop()
                        .flatten(),
                    None => None,
                });
            }
            let ids: Vec<Option<String>> = objects
                .iter()
                .map(|o| o.as_ref().map(|o| o.oid.clone()))
                .collect();
            if ids == known {
                return Ok(None);
            }
            let too_large = objects.iter().flatten().any(|o| o.size > max);
            let contents =
                ops::read_objects(&git, root, &objects, max).map_err(|e| e.to_string())?;
            let mut problem = too_large.then(|| "This file is too large to compare.".to_string());
            let mut text = |bytes: &Option<Vec<u8>>| match bytes {
                Some(bytes) => match text::Document::from_bytes(bytes) {
                    Ok(doc) => doc.rope.to_string(),
                    Err(err) => {
                        problem = Some(format!("Can't compare: {err}."));
                        String::new()
                    }
                },
                None => String::new(),
            };
            let (old, new) = (text(&contents[0]), text(&contents[1]));
            Ok(Some(LoadedVersions {
                ids,
                old,
                new,
                problem,
            }))
        }))
    }

    /// Puts changes made in an editor into git's copy of its file (Stage Change).
    pub fn stage_request(
        &mut self,
        buffer: Entity<Buffer>,
        request: editor::StageRequest,
        cx: &mut Context<Self>,
    ) {
        if self.state != State::Ready {
            return self.say(self.unavailable_reason(), cx);
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let b = buffer.read(cx);
        let doc = b.doc();
        let Some(path) = doc
            .path
            .as_deref()
            .and_then(|p| RepoPath::from_path(&repo.root, p))
        else {
            return self.say("This file is not in the repository.".into(), cx);
        };
        let Some(Some(oid)) = self.bases.get(&buffer.entity_id()).cloned() else {
            return self.say("This file has no copy in Git to stage into.".into(), cx);
        };
        if !b
            .diff_base()
            .is_some_and(|base| Arc::ptr_eq(base, &request.base))
        {
            return self.say(
                "Git's copy of the file changed meanwhile. Try again.".into(),
                cx,
            );
        }
        let encoding = doc.encoding;
        let cached = self.blobs.get(&oid);
        let n = request.changes.len();
        let label = if n == 1 {
            "Stage Change"
        } else {
            "Stage Changes"
        };
        self.run_op(label, cx, move |git, root, _| {
            let raw = match cached {
                Some(raw) => raw.to_vec(),
                None => ops::read_blobs(git, root, &[&oid])?
                    .remove(&oid)
                    .ok_or_else(|| GitError::Parse("the file's index copy".into()))?,
            };
            let bytes =
                staged_bytes(&raw, encoding, &request).map_err(|message| GitError::Failed {
                    code: None,
                    message,
                })?;
            ops::write_index_version(git, root, &path, &oid, &bytes)?;
            Ok(None)
        });
    }
}

impl SourceControl {
    /// Takes changes out of git's copy of `path` (Unstage Selected Ranges in a staged
    /// comparison): `request.base` is that copy's text, which must still be object
    /// `index_oid`, and the changes give the committed text back.
    pub fn unstage_request(
        &mut self,
        path: PathBuf,
        index_oid: String,
        request: editor::StageRequest,
        cx: &mut Context<Self>,
    ) {
        if self.state != State::Ready {
            return self.say(self.unavailable_reason(), cx);
        }
        let Some(repo) = self.repo.clone() else {
            return;
        };
        let Some(rel) = RepoPath::from_path(&repo.root, &path) else {
            return self.say("This file is not in the repository.".into(), cx);
        };
        let label = if request.changes.len() == 1 {
            "Unstage Change"
        } else {
            "Unstage Changes"
        };
        self.run_op(label, cx, move |git, root, _| {
            let raw = ops::read_blobs(git, root, &[&index_oid])?
                .remove(&index_oid)
                .ok_or_else(|| GitError::Parse("the file's index copy".into()))?;
            let failed = |message: String| GitError::Failed {
                code: None,
                message,
            };
            let encoding = text::Document::from_bytes(&raw)
                .map_err(|e| failed(format!("Can't read Git's copy: {e}.")))?
                .encoding;
            let bytes = staged_bytes(&raw, encoding, &request).map_err(failed)?;
            ops::write_index_version(git, root, &rel, &index_oid, &bytes)?;
            Ok(None)
        });
    }
}

/// Git's copy `raw` with `request`'s changes put in, in the same encoding, byte-order
/// mark and line endings as `raw`. Refused when `raw` is not exactly the text the
/// changes were made against, or when rewriting it would change other lines too
/// (mixed line endings, bytes the encoding cannot hold).
fn staged_bytes(
    raw: &[u8],
    encoding: &'static encoding_rs::Encoding,
    request: &editor::StageRequest,
) -> Result<Vec<u8>, String> {
    let (encoding, bom, body) = match encoding_rs::Encoding::for_bom(raw) {
        Some((found, len)) => (found, true, &raw[len..]),
        None => (encoding, false, raw),
    };
    let (text, had_errors) = encoding.decode_without_bom_handling(body);
    if had_errors {
        return Err(format!(
            "Git's copy of this file is not valid {}: stage the whole file instead.",
            encoding.name()
        ));
    }
    let bytes = text.as_bytes();
    let lf = memchr::memchr_iter(b'\n', bytes).count();
    let crlf = memchr::memchr_iter(b'\r', bytes)
        .filter(|&i| bytes.get(i + 1) == Some(&b'\n'))
        .count();
    if crlf > 0 && crlf < lf {
        return Err(
            "Git's copy of this file mixes line endings: stage the whole file instead.".into(),
        );
    }
    let base = if crlf > 0 {
        text.replace("\r\n", "\n")
    } else {
        text.into_owned()
    };
    if base != *request.base {
        return Err("Git's copy of the file changed meanwhile. Try again.".into());
    }
    let new = text::line_diff::replace_many_lines(&base, &request.changes)
        .ok_or_else(|| "The changes overlap.".to_string())?;
    text::encode_text(&new, encoding, bom, crlf > 0).map_err(|e| format!("Can't stage: {e}."))
}

/// Up to [`CONFIRM_LIST`] names, then how many more.
fn list_detail(names: &[String]) -> String {
    let mut detail = names
        .iter()
        .take(CONFIRM_LIST)
        .map(|n| format!("• {n}"))
        .collect::<Vec<_>>()
        .join("\n");
    if names.len() > CONFIRM_LIST {
        detail.push_str(&format!("\n…and {} more", names.len() - CONFIRM_LIST));
    }
    detail
}

// ---------------------------------------------------------------------- view

fn kind_color(kind: Kind) -> gpui::Rgba {
    match kind {
        Kind::Added | Kind::Copied => theme::git_added(),
        Kind::Modified | Kind::TypeChanged => theme::git_modified(),
        Kind::Deleted => theme::git_deleted(),
        Kind::Renamed => theme::git_renamed(),
        Kind::Untracked => theme::git_untracked(),
    }
}

impl SourceControl {
    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let Some(status) = &self.status else {
            return Vec::new();
        };
        range
            .filter_map(|ix| {
                let row = *self.rows.get(ix)?;
                let selected = self.selected == Some(ix);
                let base = div()
                    .id(("scm-row", ix))
                    .group("scm-row")
                    .w_full()
                    .h(scaled(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .list_row(selected);
                Some(
                    match row {
                        Row::Header(group, count) => {
                            let collapsed = self.collapsed.contains(&group);
                            let mut actions = div()
                                .flex_none()
                                .flex()
                                .invisible()
                                .group_hover("scm-row", |d| d.visible());
                            match group {
                                Group::Changes => {
                                    actions = actions
                                        .child(
                                            icon_button(
                                                ("discard-all", ix),
                                                Icon::Discard,
                                                "Discard All Changes",
                                            )
                                            .on_click(
                                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                                    cx.stop_propagation();
                                                    let all = this.entries_in(Group::Changes);
                                                    this.discard(all, window, cx);
                                                }),
                                            ),
                                        )
                                        .child(
                                            icon_button(
                                                ("stage-all", ix),
                                                Icon::Plus,
                                                "Stage All Changes",
                                            )
                                            .on_click(
                                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                                    cx.stop_propagation();
                                                    let all = this.entries_in(Group::Changes);
                                                    this.stage(all, cx);
                                                }),
                                            ),
                                        );
                                }
                                Group::Staged => {
                                    actions = actions.child(
                                        icon_button(
                                            ("unstage-all", ix),
                                            Icon::Minus,
                                            "Unstage All Changes",
                                        )
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                let all = this.entries_in(Group::Staged);
                                                this.unstage(all, cx);
                                            }),
                                        ),
                                    );
                                }
                                Group::Merge => {
                                    actions = actions.child(
                                        icon_button(
                                            ("stage-merge", ix),
                                            Icon::Plus,
                                            "Stage All (mark resolved)",
                                        )
                                        .on_click(
                                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                let all = this.entries_in(Group::Merge);
                                                this.stage(all, cx);
                                            }),
                                        ),
                                    );
                                }
                            }
                            base.section(group.title(), !collapsed)
                                .child(actions)
                                .child(ui::count_badge(count.to_string()))
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    if !this.collapsed.remove(&group) {
                                        this.collapsed.insert(group);
                                    }
                                    this.selected = Some(ix);
                                    this.rebuild_rows();
                                    cx.notify();
                                }))
                        }
                        Row::File(group, i) => {
                            let entry = &status.entries[i];
                            let (letter, color, tip): (SharedString, gpui::Rgba, String) =
                                match (group, entry.conflict) {
                                    (_, Some(conflict)) => (
                                        "!".into(),
                                        theme::git_conflicting(),
                                        format!("Conflict: {}", conflict.describe()),
                                    ),
                                    (Group::Staged, _) => {
                                        let k = entry.staged.unwrap_or(Kind::Modified);
                                        (k.letter().to_string().into(), kind_color(k), describe(k))
                                    }
                                    _ => {
                                        let k = entry.unstaged.unwrap_or(Kind::Modified);
                                        (k.letter().to_string().into(), kind_color(k), describe(k))
                                    }
                                };
                            let deleted = letter.as_ref() == "D";
                            let mut dir = entry.path.parent();
                            if let Some(orig) = &entry.orig {
                                dir = format!("{dir} ← {}", orig.display());
                            }
                            // They lie over the end of the row under the mouse, so that
                            // they take no room from the name and the folder.
                            let mut actions = div()
                                .h_full()
                                .flex()
                                .items_center()
                                .bg(match selected {
                                    true => theme::list_selected(),
                                    false => theme::list_hover(),
                                })
                                .child(
                                    icon_button(("open", ix), Icon::GoToFile, "Open File")
                                        .on_click(cx.listener(
                                            move |this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.open_entry(i, None, cx);
                                            },
                                        )),
                                );
                            match group {
                                Group::Changes => {
                                    actions = actions
                                        .child(
                                            icon_button(
                                                ("discard", ix),
                                                Icon::Discard,
                                                "Discard Changes",
                                            )
                                            .on_click(
                                                cx.listener(
                                                    move |this, _: &ClickEvent, window, cx| {
                                                        cx.stop_propagation();
                                                        this.discard(vec![i], window, cx);
                                                    },
                                                ),
                                            ),
                                        )
                                        .child(
                                            icon_button(("stage", ix), Icon::Plus, "Stage Changes")
                                                .on_click(cx.listener(
                                                    move |this, _: &ClickEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        this.stage(vec![i], cx);
                                                    },
                                                )),
                                        );
                                }
                                Group::Staged => {
                                    actions = actions.child(
                                        icon_button(
                                            ("unstage", ix),
                                            Icon::Minus,
                                            "Unstage Changes",
                                        )
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.unstage(vec![i], cx);
                                            }),
                                        ),
                                    );
                                }
                                Group::Merge => {
                                    actions = actions.child(
                                        icon_button(
                                            ("resolve", ix),
                                            Icon::Plus,
                                            "Stage (mark resolved)",
                                        )
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.stage(vec![i], cx);
                                            }),
                                        ),
                                    );
                                }
                            }
                            let actions = div()
                                .absolute()
                                .top_0()
                                .right(scaled(24.))
                                .h_full()
                                .invisible()
                                .group_hover("scm-row", |d| d.visible())
                                .bg(theme::panel_background())
                                .child(actions);
                            base.relative()
                                .pl(scaled(22.))
                                .child(
                                    div()
                                        .flex_none()
                                        .max_w(gpui::relative(0.7))
                                        .text_ellipsis()
                                        .overflow_hidden()
                                        .text_color(color)
                                        .when(deleted, |d| d.line_through())
                                        .child(entry.path.file_name()),
                                )
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_ellipsis()
                                        .overflow_hidden()
                                        .text_size(scaled(12.))
                                        .text_color(theme::muted_foreground())
                                        .child(dir),
                                )
                                .child(
                                    div()
                                        .id(("letter", ix))
                                        .flex_none()
                                        .w(scaled(14.))
                                        .flex()
                                        .justify_center()
                                        .text_size(scaled(12.))
                                        .text_color(color)
                                        .tooltip(move |_, cx| ui::tooltip(tip.clone(), cx))
                                        .child(letter),
                                )
                                .child(actions)
                                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                    this.selected = Some(ix);
                                    this.open_entry(i, Some(group), cx);
                                    cx.notify();
                                }))
                        }
                    }
                    .into_any_element(),
                )
            })
            .collect()
    }

    fn render_state(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let note = |text: SharedString| div().text_color(theme::muted_foreground()).child(text);
        let body = div().p_4().flex().flex_col().gap_3();
        match &self.state {
            State::NoFolder => body
                .child(note(
                    "Open a folder to use Source Control, or clone a repository.".into(),
                ))
                .child(ui::button("scm-open-folder", "Open Folder", true).on_click(
                    |_: &ClickEvent, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::OpenFolder), cx)
                    },
                ))
                .child(ui::button("scm-clone", "Clone Repository", false).on_click(
                    |_: &ClickEvent, window, cx| window.dispatch_action(Box::new(act::Clone), cx),
                ))
                .into_any_element(),
            State::Looking => body
                .child(note("Looking for a Git repository…".into()))
                .into_any_element(),
            State::NoGit(why) => body.child(note(why.clone())).into_any_element(),
            State::NoRepository => body
                .child(note(
                    "This folder is not a Git repository. Make it one to track its changes.".into(),
                ))
                .child(
                    ui::button("scm-init", "Initialize Repository", true)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.init(cx))),
                )
                .into_any_element(),
            State::NotTrusted(root) => {
                let root = root.clone();
                let name = root.file_name().map_or_else(
                    || root.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                body.child(note(
                    format!(
                        "Source Control is off until you trust “{name}”. Git runs programs \
                         the repository asks for (hooks, filters), so it only runs in folders \
                         you trust.",
                    )
                    .into(),
                ))
                .child(
                    ui::button("scm-trust", "Trust Folder…", true).on_click(cx.listener(
                        move |_, _: &ClickEvent, _, cx| cx.emit(ScmEvent::AskTrust(root.clone())),
                    )),
                )
                .into_any_element()
            }
            State::Ready => div().into_any_element(),
        }
    }
}

fn describe(kind: Kind) -> String {
    match kind {
        Kind::Added => "Added",
        Kind::Modified => "Modified",
        Kind::Deleted => "Deleted",
        Kind::Renamed => "Renamed",
        Kind::Copied => "Copied",
        Kind::TypeChanged => "Type changed",
        Kind::Untracked => "Untracked",
    }
    .to_string()
}

impl Render for SourceControl {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if let Some(text) = self.set_message.take() {
            self.message
                .update(cx, |e, cx| e.set_text(&text, window, cx));
        }
        let root = div()
            .key_context("SourceControl")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col();
        if self.state != State::Ready {
            return root.child(self.render_state(cx));
        }
        let branch = self
            .status
            .as_ref()
            .map(|s| s.head.label().to_string())
            .unwrap_or_default();
        // "main", "main (rebasing)", "1a2b3c4 (detached)".
        let header_label: SharedString = self
            .branch()
            .map_or_else(|| branch.clone().into(), |(label, ..)| label);
        let empty = self.message.read(cx).rope().len_chars() == 0;
        let lines = self.message.read(cx).rope().len_lines().clamp(2, 8) as f32;
        let hint = if self.status.as_ref().is_some_and(|s| s.rebasing) {
            "Not used while rebasing: each commit keeps its message".to_string()
        } else if cfg!(target_os = "macos") {
            format!("Message (⌘Enter to commit on “{branch}”)")
        } else {
            format!("Message (Ctrl+Enter to commit on “{branch}”)")
        };
        let count = self.rows.len();
        let status = self.status.as_ref();
        let no_changes = status.is_some_and(|s| s.entries.is_empty());
        let omitted = status.map_or(0, |s| s.omitted);
        let rebasing = status.is_some_and(|s| s.rebasing);

        let toolbar = div()
            .flex_none()
            .px_2()
            .pb_1()
            .flex()
            .items_center()
            .gap_1()
            .child(
                div()
                    .id("scm-branch")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap_1()
                    .px_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|d| d.bg(theme::list_hover()))
                    .child(
                        svg()
                            .path(Icon::SourceControl.path())
                            .size(scaled(14.))
                            .text_color(theme::foreground()),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .text_ellipsis()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_size(scaled(12.))
                            .child(header_label),
                    )
                    .tooltip(|_, cx| ui::tooltip("Checkout to… (switch branch)", cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.checkout(cx))),
            )
            .child(
                icon_button("scm-refresh", Icon::Refresh, "Refresh").on_click(cx.listener(
                    |this, _: &ClickEvent, _, cx| this.request_refresh(Duration::ZERO, cx),
                )),
            )
            .child(
                icon_button("scm-pull", Icon::ArrowDown, "Pull").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.pull_push(true, false, window, cx),
                )),
            )
            .child(
                icon_button("scm-push", Icon::ArrowUp, "Push").on_click(cx.listener(
                    |this, _: &ClickEvent, window, cx| this.pull_push(false, true, window, cx),
                )),
            )
            .child(
                icon_button("scm-graph", Icon::GitGraph, "Show Commit Graph").on_click(
                    |_, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::git_cmd::ShowGraph), cx)
                    },
                ),
            )
            .child(
                icon_button("scm-branch-new", Icon::Plus, "Create Branch…")
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.create_branch(cx))),
            )
            .child(
                icon_button("scm-more", Icon::Ellipsis, "More Actions…").on_click(
                    cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(ScmEvent::MoreActions)),
                ),
            );

        let input = div()
            .mx_2()
            .relative()
            .h(window.line_height() * lines + scaled(8.).to_pixels(window.rem_size()))
            .py_1()
            .bg(theme::input_background())
            .border_1()
            .border_color(theme::input_border())
            .rounded_sm()
            .key_context("SourceControlInput")
            .on_action(cx.listener(|this, _: &act::Commit, window, cx| this.commit(window, cx)))
            .child(self.message.clone())
            .when(empty, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(scaled(4.))
                        .left(scaled(8.))
                        .text_color(theme::muted_foreground())
                        .child(hint),
                )
            });

        let commit = ui::button_box("scm-commit", true)
            .mx_2()
            .mt_2()
            .when(self.busy.is_some(), |d| d.opacity(0.6))
            .child(
                svg()
                    .path(Icon::Check.path())
                    .size(scaled(14.))
                    .text_color(theme::button_foreground()),
            )
            .child(if rebasing {
                "Continue Rebase"
            } else {
                "Commit"
            })
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.commit(window, cx)));

        let mut notes = div()
            .px_3()
            .pt_2()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(scaled(12.));
        if let Some(busy) = &self.busy {
            notes = notes.child(
                div()
                    .flex()
                    .gap_2()
                    .text_color(theme::muted_foreground())
                    .child(format!("{busy}…"))
                    .child(
                        div()
                            .id("scm-cancel")
                            .cursor_pointer()
                            .underline()
                            .hover(|d| d.text_color(theme::foreground()))
                            .child("Cancel")
                            .on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_running(cx)),
                            ),
                    ),
            );
        }
        if let Some(error) = &self.error {
            notes = notes.child(
                div()
                    .text_color(theme::error_foreground())
                    .child(error.clone()),
            );
        }
        if rebasing {
            notes = notes.child(
                div()
                    .text_color(theme::warning_foreground())
                    .child("Rebasing: resolve and stage the files, then Continue Rebase (each commit keeps its message). Git: Abort Rebase goes back."),
            );
        }
        if no_changes && self.busy.is_none() && !rebasing {
            notes = notes.child(
                div()
                    .text_color(theme::muted_foreground())
                    .child("No changes. Your work is committed."),
            );
        }
        if omitted > 0 {
            notes = notes.child(div().text_color(theme::muted_foreground()).child(format!(
                "{omitted} more changed files are not listed (over {}).",
                git::status::MAX_ENTRIES
            )));
        }

        root.child(toolbar)
            .child(input)
            .child(commit)
            .child(notes)
            .child(
                ui::inset(uniform_list(
                    "scm-rows",
                    count,
                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                ))
                .track_scroll(&self.scroll)
                .mt_1()
                .flex_1(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn comparisons_are_labelled() {
        let p = || RepoPath(b"a.txt".to_vec());
        let (a, b) = ("a".repeat(40), "b".repeat(40));
        assert_eq!((Rev::Index.spec(), Rev::Head.spec()), ("", "HEAD"));
        assert_eq!(Rev::Commit(a.clone()).spec(), a);
        let commit = Compare::Versions {
            old: Some((Rev::Commit(a.clone()), p())),
            new: Some((Rev::Commit(b.clone()), p())),
        };
        let labels = commit.labels();
        assert_eq!(
            (labels.0.as_ref(), labels.1.as_ref()),
            ("aaaaaaa", "bbbbbbb")
        );
        let first = Compare::Versions {
            old: None,
            new: Some((Rev::Commit(b), p())),
        };
        assert_eq!(first.labels().0.as_ref(), "No earlier version");
        let renamed = Compare::Versions {
            old: Some((Rev::Commit(a.clone()), RepoPath(b"old.txt".to_vec()))),
            new: Some((Rev::Commit(a), p())),
        };
        assert_eq!(renamed.labels().0.as_ref(), "aaaaaaa · old.txt");
        let staged = Compare::Versions {
            old: Some((Rev::Head, p())),
            new: Some((Rev::Index, p())),
        };
        assert_eq!(staged.labels().2.as_ref(), "Index");
        let deleted = Compare::Versions {
            old: Some((Rev::Head, p())),
            new: None,
        };
        assert_eq!(deleted.labels().1.as_ref(), "Deleted in the index");
        assert_eq!(short_oid("abc"), "abc");
    }

    fn request(base: &str, changes: &[(std::ops::Range<usize>, &str)]) -> editor::StageRequest {
        editor::StageRequest {
            base: Arc::from(base),
            changes: changes
                .iter()
                .map(|(r, t)| (r.clone(), t.to_string()))
                .collect(),
        }
    }

    #[test]
    fn staging_a_change_keeps_the_index_copys_line_endings_and_bom() {
        let utf8 = encoding_rs::UTF_8;
        let plain = request("a\nb\nc\n", &[(1..2, "B\n")]);
        assert_eq!(
            staged_bytes(b"a\nb\nc\n", utf8, &plain).unwrap(),
            b"a\nB\nc\n"
        );
        let crlf = request("a\nb\nc\n", &[(1..2, "B\nB2\n"), (3..3, "d\n")]);
        assert_eq!(
            staged_bytes(b"\xEF\xBB\xBFa\r\nb\r\nc\r\n", utf8, &crlf).unwrap(),
            b"\xEF\xBB\xBFa\r\nB\r\nB2\r\nc\r\nd\r\n"
        );
        let latin = request("caf\u{e9}\n", &[(0..1, "th\u{e9}\n")]);
        let windows = encoding_rs::WINDOWS_1252;
        assert_eq!(
            staged_bytes(b"caf\xE9\n", windows, &latin).unwrap(),
            b"th\xE9\n"
        );
    }

    #[test]
    fn staging_refuses_what_it_cannot_reproduce_exactly() {
        let utf8 = encoding_rs::UTF_8;
        let change = request("a\nb\n", &[(0..1, "A\n")]);
        // Mixed line endings.
        assert!(staged_bytes(b"a\r\nb\n", utf8, &change).is_err());
        // Bytes that are not valid in the file's encoding.
        assert!(staged_bytes(b"a\n\xFF\n", utf8, &change).is_err());
        // The index moved on since the comparison.
        assert!(staged_bytes(b"a\nc\n", utf8, &change).is_err());
        // Overlapping changes.
        let overlap = request("a\nb\n", &[(0..2, "x\n"), (1..2, "y\n")]);
        assert!(staged_bytes(b"a\nb\n", utf8, &overlap).is_err());
    }

    #[test]
    fn the_blob_cache_stays_within_its_size() {
        let mut cache = BlobCache::default();
        let big = BLOB_CACHE_BYTES / 3 + 1;
        for i in 0..4 {
            cache.insert(format!("oid{i}"), Arc::from(vec![0u8; big]));
        }
        assert!(cache.bytes <= BLOB_CACHE_BYTES);
        // The oldest went first.
        assert!(cache.get("oid0").is_none());
        assert!(cache.get("oid3").is_some());
        // Something bigger than the whole cache is never kept.
        cache.insert("huge".into(), Arc::from(vec![0u8; BLOB_CACHE_BYTES + 1]));
        assert!(cache.get("huge").is_none());
        assert_eq!(cache.order.len(), cache.blobs.len());
    }

    #[test]
    fn confirmations_list_a_few_names_then_a_count() {
        let names: Vec<String> = (0..10).map(|i| format!("f{i}")).collect();
        let detail = list_detail(&names);
        assert_eq!(detail.lines().count(), CONFIRM_LIST + 1);
        assert!(detail.ends_with("…and 2 more"));
        assert_eq!(list_detail(&names[..1]), "• f0");
    }
}
