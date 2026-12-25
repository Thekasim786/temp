//! Tabs and unsaved text that outlive the window.
//!
//! What should be on disk is worked out from what is open, a moment after anything
//! changed, and only the difference is written, on a background thread. Nothing has to
//! remember to report a saved, renamed or closed document, so none can be missed.
//!
//! Restored tabs are not read from disk until they are shown: a window with fifty tabs
//! starts as fast as one with a single tab.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use ::session::{self as storage, BackupId, Child, MAX_BACKUP_BYTES, MAX_BACKUPS, Opening};
use ::session::{Restored, Session, Store, View};
use editor::{Buffer, Editor};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EntityId, FocusHandle, InteractiveElement as _,
    IntoElement as _, ParentElement as _, Styled as _, Task, Window, div,
};
use settings::AutoSave;
use text::{DiskState, Document};
use ui::theme;

use super::groups::MAX_GROUPS;
use super::web_pages::AsleepPage;
use super::{Group, Tab, TabKind, Workspace};
use crate::layout::{Axis, Layout, Node};

/// Unsaved text is written this long after the last change to it, ...
const IDLE: Duration = Duration::from_secs(1);
/// ... or, while the changes go on, this long after the first one not written yet.
const AT_LATEST: Duration = Duration::from_secs(5);
/// A text over this size is written less often: each time takes the whole text.
const LARGE: usize = 1024 * 1024;
/// With no change but the cursors' places, the tabs are written this often at most.
const PLACES_EVERY: Duration = Duration::from_secs(15);
/// Folders named in the message about unsaved text.
const NAMED: usize = 3;

/// What settings.json says about all this.
#[derive(Clone, Copy)]
pub(super) struct Rules {
    pub(super) auto_save: AutoSave,
    hot_exit: bool,
    restore_tabs: bool,
}

pub(super) static RULES: RwLock<Rules> = RwLock::new(Rules {
    auto_save: AutoSave::Off,
    hot_exit: true,
    restore_tabs: true,
});

pub(super) fn rules() -> Rules {
    *RULES.read().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn apply_settings(settings: &settings::Settings) {
    *RULES.write().unwrap_or_else(PoisonError::into_inner) = Rules {
        auto_save: settings.auto_save(),
        hot_exit: settings.hot_exit(),
        restore_tabs: settings.restore_tabs(),
    };
}

/// A tab from the last session whose file was not needed yet.
pub(super) struct Unloaded {
    pub(super) path: PathBuf,
    language: Option<String>,
    view: View,
    /// It was open in an editor of an extension.
    custom: Option<storage::CustomEditor>,
    pub(super) focus_handle: FocusHandle,
}

/// The place on disk, with the number of the last work done there: work that was
/// prepared earlier but comes later must not undo it.
struct Place {
    store: Store,
    done: u64,
}

/// What a backup holds, to know whether it is up to date.
#[derive(Clone, PartialEq)]
struct Stamp {
    version: u64,
    path: Option<PathBuf>,
    format: text::Format,
    disk: Option<DiskState>,
}

impl Stamp {
    fn of(buffer: &Buffer) -> Self {
        let doc = buffer.doc();
        Self {
            version: buffer.version(),
            path: doc.path.clone(),
            format: doc.format(),
            disk: doc.disk_state,
        }
    }
}

struct Kept {
    id: BackupId,
    /// What was written. `None` until something was.
    stamp: Option<Stamp>,
}

/// What has to be written, forgotten and saved.
struct Work {
    number: u64,
    write: Vec<(EntityId, BackupId, Stamp, Document)>,
    forget: Vec<BackupId>,
    session: Option<Session>,
    /// Places this window had before. They are given up once everything is in the new one.
    left: Vec<Arc<Mutex<Place>>>,
}

#[derive(Default)]
struct Done {
    written: Vec<(EntityId, Stamp)>,
    session: Option<Session>,
    problem: Option<String>,
}

#[derive(Default)]
pub(super) struct SessionState {
    /// `None` until it is open, and when it can't be.
    place: Option<Arc<Mutex<Place>>>,
    left: Vec<Arc<Mutex<Place>>>,
    opening: Option<Task<()>>,
    /// The folder the place is for (also while it is being opened).
    folder: Option<PathBuf>,
    /// Unsaved tabs of another folder that came along. They are not this folder's.
    visiting: HashSet<u64>,
    /// The backups of the unsaved documents.
    kept: HashMap<EntityId, Kept>,
    /// The tabs as last written.
    saved: Option<(Session, Instant)>,
    number: u64,
    /// The last change to a text.
    pub(super) edited: Option<Instant>,
    /// Something changed since the work was prepared.
    stale: bool,
    writing: Option<Task<()>>,
    /// The last problem said, to say it once.
    problem: Option<String>,
    /// The Welcome page is wanted if no tabs come back.
    welcome: bool,
    pub(super) auto_save_at: Option<Instant>,
    pub(super) auto_saving: Option<Task<()>>,
}

impl Work {
    fn run(self, place: &Mutex<Place>) -> Done {
        let mut place = place.lock().unwrap_or_else(PoisonError::into_inner);
        let mut done = Done::default();
        if self.number <= place.done {
            return done;
        }
        place.done = self.number;
        for (document, id, stamp, doc) in self.write {
            match place.store.back_up(&id, &doc) {
                Ok(()) => done.written.push((document, stamp)),
                Err(err) => {
                    let name = doc.file_name();
                    done.problem = Some(format!(
                        "The unsaved changes to {name} can't be kept for the next start: {err:#}"
                    ));
                }
            }
        }
        if let Some(session) = self.session {
            match place.store.save_session(&session) {
                Ok(()) => done.session = Some(session),
                Err(err) => {
                    done.problem
                        .get_or_insert(format!("The open tabs can't be remembered: {err:#}"));
                }
            }
        }
        // Only now: until here the text was in both places, never in none.
        if done.problem.is_none() {
            for left in &self.left {
                let left = left.lock().unwrap_or_else(PoisonError::into_inner);
                if let Err(err) = left.store.forget_all() {
                    done.problem = Some(format!("Old copies of unsaved text are left: {err:#}"));
                }
            }
        }
        for id in self.forget {
            if let Err(err) = place.store.forget(&id) {
                done.problem = Some(format!("An old copy of unsaved text is left: {err:#}"));
            }
        }
        done
    }
}

fn base() -> Option<PathBuf> {
    Some(settings::config_dir()?.join("sessions"))
}

/// Whether closing would lose something: an empty text without a file is nothing.
fn is_unsaved(buffer: &Buffer) -> bool {
    let doc = buffer.doc();
    doc.dirty && !buffer.is_read_only() && (doc.path.is_some() || doc.rope.len_bytes() > 0)
}

impl Workspace {
    // ---------------------------------------------------------------- opening

    /// Starts a window without a folder: with its tabs of the last time, or empty.
    pub fn start_session(&mut self, restore: bool, window: &mut Window, cx: &mut Context<Self>) {
        let opening = match restore {
            true => Opening::Restore,
            false => Opening::Fresh,
        };
        self.open_session(None, opening, window, cx);
    }

    /// Shows the Welcome page, unless tabs come back from the last session.
    pub fn welcome_unless_restored(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.session.opening {
            Some(_) => self.session.welcome = true,
            None => self.show_welcome(window, cx),
        }
    }

    /// Goes on in the place of `folder`. The tabs of the folder before stay with that
    /// folder and close here, except unsaved ones: those come along, since text nobody
    /// saved should never go out of sight by itself.
    pub(super) fn open_session(
        &mut self,
        folder: Option<PathBuf>,
        opening: Opening,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let started = self.session.place.is_some() || self.session.opening.is_some();
        if started && self.session.folder == folder {
            return;
        }
        let Some(base) = base() else {
            return self.show_message(
                "There is no folder for unsaved text on this system: it is lost when the window closes."
                    .into(),
                cx,
            );
        };
        let before = self.session.place.take().map(|place| {
            // Tabs opened without a folder come along as well.
            let session = match self.session.folder {
                Some(_) => self.session_without(&self.session.visiting, cx),
                None => Session::default(),
            };
            self.session.number += 1;
            let work = Work {
                number: self.session.number,
                write: Vec::new(),
                forget: Vec::new(),
                session: Some(session),
                left: Vec::new(),
            };
            self.session.left.push(place.clone());
            (place, work)
        });
        if self.session.folder.is_some() {
            self.close_saved_everywhere(window, cx);
            self.session.visiting = self.all_tabs().map(|t| t.id).collect();
        }
        // Work for the old place that is still running may not touch the new one.
        self.session.writing = None;
        self.session.kept.clear();
        self.session.saved = None;
        self.session.folder = folder.clone();
        let number = self.session.number;
        self.session.opening = Some(cx.spawn_in(window, async move |this, cx| {
            let opened = cx.background_spawn(async move {
                if let Some((place, work)) = before {
                    work.run(&place);
                }
                let (store, restored) = Store::open(&base, folder.as_deref(), opening)?;
                let waiting = match opening {
                    Opening::Restore => storage::waiting(&base),
                    Opening::Fresh => Vec::new(),
                };
                storage::prune(&base);
                let place = Place {
                    store,
                    done: number,
                };
                anyhow::Ok((place, restored, waiting))
            });
            let opened = opened.await;
            this.update_in(cx, |this, window, cx| {
                this.session.opening = None;
                match opened {
                    Ok((place, restored, waiting)) => {
                        this.session.place = Some(Arc::new(Mutex::new(place)));
                        this.restore(restored, waiting, window, cx);
                    }
                    Err(err) => this.show_message(
                        format!("Unsaved text will not be kept for the next start: {err:#}"),
                        cx,
                    ),
                }
                if std::mem::take(&mut this.session.welcome) {
                    let blank = |t: &Tab| t.editor().is_some_and(|e| e.read(cx).is_blank(cx));
                    if this.all_tabs().all(blank) {
                        this.show_welcome(window, cx);
                    }
                }
                this.session_changed(cx);
            })
            .ok();
        }));
    }

    fn close_saved_everywhere(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        for id in self.layout.groups() {
            let Some(group) = self.group_index(id) else {
                continue;
            };
            let saved: Vec<usize> = (self.groups[group].tabs.iter().enumerate())
                .filter(|(_, tab)| !tab.dirty(cx))
                .map(|(index, _)| index)
                .collect();
            if !saved.is_empty() {
                self.remove_tabs_in(group, &saved, window, cx);
            }
        }
    }

    // ---------------------------------------------------------------- restoring

    fn restore(
        &mut self,
        restored: Restored,
        waiting: Vec<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut session = restored.session;
        if !rules().restore_tabs {
            session = Session::default();
        }
        self.restore_sizes(session.sizes);
        let unsaved = restored.documents.len();
        let mut documents: HashMap<String, (BackupId, Document)> = HashMap::new();
        // In the order they were made, for those no tab names.
        let mut order = Vec::new();
        for (id, doc) in restored.documents {
            order.push(id.as_str().to_string());
            documents.insert(id.as_str().to_string(), (id, doc));
        }
        if !session.is_empty() || !documents.is_empty() {
            let shown = self.active_group;
            self.drop_blank_untitled(cx);
            let groups = self.groups_for(&session);
            let mut buffers: HashMap<String, Entity<Buffer>> = HashMap::new();
            let mut show = Vec::new();
            let visitors = self.visitors(&session, cx);
            for (saved, &group) in session.groups.iter().zip(&groups) {
                for (index, tab) in saved.tabs.iter().enumerate() {
                    let backup = tab.backup.as_ref();
                    let document = backup.and_then(|id| documents.remove(id));
                    if let (Some(name), Some((id, doc))) = (backup, document) {
                        let buffer = self.restored_buffer(id, doc, tab.language.as_deref(), cx);
                        buffers.insert(name.clone(), buffer);
                    }
                    if let Some(page) = &tab.page {
                        let asleep = AsleepPage::new(page.clone(), cx);
                        let id = self.place_tab(group, (TabKind::Asleep(asleep), None));
                        if index == saved.active {
                            show.push((group, id));
                        }
                        continue;
                    }
                    let home = tab.path.as_ref().and_then(|path| visitors.get(path));
                    let open = backup.and_then(|id| buffers.get(id)).or(home);
                    let kind = match (open, &tab.path) {
                        (Some(buffer), _) => {
                            let editor = cx.new(|cx| Editor::for_buffer(buffer.clone(), cx));
                            let place = (tab.view.anchor, tab.view.head);
                            editor.update(cx, |e, cx| {
                                e.restore_place(place, tab.view.top, window, cx)
                            });
                            self.editor_tab(editor, window, cx)
                        }
                        (None, Some(path)) => (
                            TabKind::Unloaded(Unloaded {
                                path: path.clone(),
                                language: tab.language.clone(),
                                view: tab.view,
                                custom: tab.custom.clone(),
                                focus_handle: cx.focus_handle(),
                            }),
                            None,
                        ),
                        // Its text is gone: the message says why.
                        (None, None) => continue,
                    };
                    let id = self.place_tab(group, kind);
                    if index == saved.active {
                        show.push((group, id));
                    }
                }
            }
            self.close_visitors(&visitors, cx);
            let last = groups.last().copied().unwrap_or(shown);
            for id in order {
                if let Some((id, doc)) = documents.remove(&id) {
                    let buffer = self.restored_buffer(id, doc, None, cx);
                    let editor = cx.new(|cx| Editor::for_buffer(buffer, cx));
                    let kind = self.editor_tab(editor, window, cx);
                    self.place_tab(last, kind);
                }
            }
            for (group, id) in show {
                let group = &mut self.groups[group];
                group.active = (group.tabs.iter().position(|t| t.id == id)).unwrap_or(0);
                group.mru.retain(|&t| t != id);
                group.mru.insert(0, id);
            }
            self.remove_empty_groups();
            if self.groups[0].tabs.is_empty() {
                let editor = cx.new(|cx| Editor::new(Document::empty(), cx));
                let kind = self.editor_tab(editor, window, cx);
                self.place_tab(0, kind);
            }
            let wanted = groups.get(session.active_group).copied().unwrap_or(shown);
            let group = wanted.min(self.groups.len() - 1);
            let index = self.groups[group].active;
            // Where the window started is not a place to go back to.
            let was_navigating = std::mem::replace(&mut self.navigating, true);
            self.activate_in(group, index, window, cx);
            self.navigating = was_navigating;
            self.load_shown_tabs(window, cx);
        }
        let mut say = restored.problems;
        if unsaved > 0 {
            let files = if unsaved == 1 { "file" } else { "files" };
            say.push(format!(
                "{unsaved} {files} with unsaved changes came back from last time."
            ));
        }
        if !waiting.is_empty() {
            let mut named = waiting[..waiting.len().min(NAMED)].join(", ");
            if waiting.len() > NAMED {
                named.push_str(&format!(" and {} more", waiting.len() - NAMED));
            }
            say.push(format!(
                "Unsaved text is waiting in {named}: open the folder to get it back."
            ));
        }
        if !say.is_empty() {
            self.show_message(say.join(" "), cx);
        }
        cx.notify();
    }

    /// The documents that came along from another folder and have a tab in `session`:
    /// they are home again.
    fn visitors(&self, session: &Session, cx: &gpui::App) -> HashMap<PathBuf, Entity<Buffer>> {
        let named: HashSet<&PathBuf> = (session.groups.iter())
            .flat_map(|g| g.tabs.iter().filter_map(|t| t.path.as_ref()))
            .collect();
        (self.all_tabs())
            .filter(|t| self.session.visiting.contains(&t.id))
            .filter_map(|t| {
                let buffer = t.editor()?.read(cx).buffer();
                let path = buffer.read(cx).doc().path.clone()?;
                named.contains(&path).then(|| (path, buffer.clone()))
            })
            .collect()
    }

    /// Closes the tabs `visitors` came along in: they have their old ones again. Groups
    /// left empty are removed later.
    fn close_visitors(&mut self, visitors: &HashMap<PathBuf, Entity<Buffer>>, cx: &gpui::App) {
        let visiting = &self.session.visiting;
        let home = |t: &Tab| {
            visiting.contains(&t.id)
                && (t.editor()).is_some_and(|e| visitors.values().any(|b| b == e.read(cx).buffer()))
        };
        for group in &mut self.groups {
            let shown = group.tabs.get(group.active).map(|t| t.id);
            group.tabs.retain(|t| !home(t));
            let ids: HashSet<u64> = group.tabs.iter().map(|t| t.id).collect();
            group.mru.retain(|id| ids.contains(id));
            let active = group.tabs.iter().position(|t| Some(t.id) == shown);
            group.active = active.unwrap_or(0);
        }
    }

    /// Makes the groups `session` had, if this window has just one, and gives the index
    /// for each of them. More than fit share the last one.
    fn groups_for(&mut self, session: &Session) -> Vec<usize> {
        let count = session.groups.len();
        if self.groups.len() > 1 || count < 2 {
            return vec![self.active_group; count];
        }
        let made = count.min(MAX_GROUPS);
        for _ in 1..made {
            let id = self.next_group_id;
            self.next_group_id += 1;
            self.groups.push(Group::new(id));
            self.group_mru.push(id);
        }
        let ids: Vec<u64> = self.groups.iter().map(|g| g.id).collect();
        let saved = session.layout.as_ref().filter(|_| made == count);
        let root = match saved {
            Some(layout) => restored_node(layout, &ids),
            None => Some(row(&ids)),
        };
        self.layout = Layout::from_root(root.unwrap_or_else(|| row(&ids)));
        (0..count).map(|index| index.min(made - 1)).collect()
    }

    /// Groups whose tabs could not come back.
    fn remove_empty_groups(&mut self) {
        let empty: Vec<u64> = (self.groups.iter())
            .filter(|g| g.tabs.is_empty())
            .map(|g| g.id)
            .collect();
        for id in empty {
            if self.layout.remove(id) {
                self.groups.retain(|g| g.id != id);
                self.group_mru.retain(|&g| g != id);
            }
        }
        self.active_group = self.active_group.min(self.groups.len() - 1);
    }

    fn restored_buffer(
        &mut self,
        id: BackupId,
        mut doc: Document,
        language: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Entity<Buffer> {
        // Two windows had unsaved changes to one file: both texts are kept.
        let open_already = doc.path.is_some()
            && self
                .all_tabs()
                .filter_map(Tab::doc_editor)
                .any(|e| e.read(cx).doc(cx).path == doc.path);
        if open_already {
            doc.display_name = Some(format!("{} (another unsaved version)", doc.file_name()));
            doc.path = None;
            doc.disk_state = None;
        }
        let buffer = cx.new(|cx| {
            let mut buffer = Buffer::new(doc, false);
            pick_language(&mut buffer, language, cx);
            buffer
        });
        self.session
            .kept
            .insert(buffer.entity_id(), Kept { id, stamp: None });
        buffer
    }

    /// Reads the files of the tabs that are showing and were not needed until now.
    pub(super) fn load_shown_tabs(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let shown: Vec<u64> = (self.groups.iter())
            .filter_map(|g| g.tabs.get(g.active))
            .filter(|t| t.unloaded().is_some())
            .map(|t| t.id)
            .collect();
        for id in shown {
            self.load_tab(id, window, cx, |_, _, _| {});
        }
        let asleep: Vec<u64> = (self.groups.iter())
            .filter_map(|g| g.tabs.get(g.active))
            .filter(|t| matches!(t.kind, TabKind::Asleep(_)))
            .map(|t| t.id)
            .collect();
        for id in asleep {
            self.wake_page(id, cx);
        }
    }

    /// Reads the file of tab `id`, if that was not done yet, then does `then`.
    pub(super) fn load_tab(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let unloaded = self
            .find_tab(id)
            .and_then(|(group, tab)| self.groups[group].tabs[tab].unloaded());
        let Some(path) = unloaded.map(|u| u.path.clone()) else {
            return then(self, window, cx);
        };
        // In the extension's editor again, if it still has it; else as Knurl opens it.
        let custom = unloaded.and_then(|u| u.custom.clone());
        if let Some(custom) = custom
            && self.load_custom_tab(id, path.clone(), &custom, window, cx)
        {
            return then(self, window, cx);
        }
        if crate::image_view::is_image(&path) {
            self.load_image_tab(id, path, window, cx);
            return then(self, window, cx);
        }
        self.load_editor(path, window, cx, move |this, editor, window, cx| {
            // The tab may be gone, or loaded, if the file was large.
            let Some((group, index)) = this.find_tab(id) else {
                return;
            };
            let Some(unloaded) = this.groups[group].tabs[index].unloaded() else {
                return then(this, window, cx);
            };
            let had_focus = unloaded.focus_handle.is_focused(window);
            let (view, language) = (unloaded.view, unloaded.language.clone());
            editor.update(cx, |e, cx| {
                e.buffer()
                    .clone()
                    .update(cx, |b, cx| pick_language(b, language.as_deref(), cx));
                e.restore_place((view.anchor, view.head), view.top, window, cx);
            });
            let (kind, subscription) = this.editor_tab(editor, window, cx);
            let tab = &mut this.groups[group].tabs[index];
            tab.kind = kind;
            tab._subscription = subscription;
            if had_focus {
                let handle = tab.focus_handle(cx);
                window.focus(&handle, cx);
            }
            if group == this.active_group && this.find.visible {
                this.update_matches(false, window, cx);
            }
            then(this, window, cx);
            // The same large file may be showing in another group.
            this.load_shown_tabs(window, cx);
            cx.notify();
        });
    }

    // ---------------------------------------------------------------- keeping

    /// The tabs as they are now.
    fn session_now(&self, cx: &gpui::App) -> Session {
        self.session_without(&HashSet::new(), cx)
    }

    fn session_without(&self, skip: &HashSet<u64>, cx: &gpui::App) -> Session {
        let ids = self.layout.groups();
        let mut active_group = 0;
        let groups: Vec<storage::Group> = ids
            .iter()
            .enumerate()
            .filter_map(|(position, &id)| {
                let index = self.group_index(id)?;
                if index == self.active_group {
                    active_group = position;
                }
                let group = &self.groups[index];
                let mut active = 0;
                let mut tabs = Vec::new();
                for (index, tab) in group.tabs.iter().enumerate() {
                    if skip.contains(&tab.id) {
                        continue;
                    }
                    if let Some(tab) = self.saved_tab(tab, cx) {
                        if index <= group.active {
                            active = tabs.len();
                        }
                        tabs.push(tab);
                    }
                }
                Some(storage::Group { tabs, active })
            })
            .collect();
        Session {
            layout: (groups.len() > 1).then(|| saved_node(self.layout.root(), &ids)),
            groups,
            active_group,
            sizes: self.sizes(),
        }
    }

    /// `None` for tabs that don't come back: they show something that is made anew.
    fn saved_tab(&self, tab: &Tab, cx: &gpui::App) -> Option<storage::Tab> {
        if let TabKind::Unloaded(unloaded) = &tab.kind {
            return Some(storage::Tab {
                path: Some(unloaded.path.clone()),
                language: unloaded.language.clone(),
                view: unloaded.view,
                custom: unloaded.custom.clone(),
                ..storage::Tab::default()
            });
        }
        // Unsaved text is kept as text, with its backup: it comes back as a plain file.
        if let TabKind::Custom(custom) = &tab.kind
            && !custom
                .text
                .as_ref()
                .is_some_and(|text| is_unsaved(text.read(cx).buffer().read(cx)))
        {
            return Some(storage::Tab {
                path: Some(custom.path.clone()),
                custom: Some(custom.saved()),
                ..storage::Tab::default()
            });
        }
        if let TabKind::Image(image) = &tab.kind {
            return Some(storage::Tab {
                path: Some(image.read(cx).path().to_path_buf()),
                ..storage::Tab::default()
            });
        }
        if let Some(page) = self.saved_page(tab, cx) {
            return Some(storage::Tab {
                page: Some(page),
                ..storage::Tab::default()
            });
        }
        let editor = match &tab.kind {
            TabKind::Custom(custom) => custom.text.as_ref()?,
            _ => tab.editor()?,
        };
        let editor = editor.read(cx);
        let buffer = editor.buffer().read(cx);
        if buffer.is_read_only() {
            return None;
        }
        let kept = self.session.kept.get(&editor.buffer().entity_id());
        let path = buffer.doc().path.clone();
        let backup = kept.map(|kept| kept.id.as_str().to_string());
        if path.is_none() && backup.is_none() {
            return None;
        }
        let state = editor.view_state();
        Some(storage::Tab {
            path,
            backup,
            language: buffer.chosen_language().map(Into::into),
            view: View {
                anchor: state.anchor(),
                head: state.head(),
                top: editor.top_row(),
            },
            page: None,
            custom: None,
        })
    }

    /// The documents with unsaved changes, each once.
    fn unsaved_documents(&self, cx: &gpui::App) -> Vec<Entity<Buffer>> {
        let mut seen = HashSet::new();
        self.all_tabs()
            .filter_map(Tab::doc_editor)
            .map(|e| e.read(cx).buffer())
            .filter(|b| is_unsaved(b.read(cx)) && seen.insert(b.entity_id()))
            .cloned()
            .collect()
    }

    /// Something in the window changed: brings the disk up to date in a moment. Called
    /// for every redraw, so it does next to nothing itself.
    pub(super) fn session_changed(&mut self, cx: &mut Context<Self>) {
        self.session.stale = true;
        if self.session.writing.is_some() || self.session.place.is_none() {
            return;
        }
        let started = Instant::now();
        self.session.writing = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(IDLE).await;
                let wait = this.update(cx, |this, cx| {
                    let largest = (this.unsaved_documents(cx).iter())
                        .map(|b| b.read(cx).doc().rope.len_bytes())
                        .max();
                    let slower = (largest.unwrap_or(0) / LARGE).min(8) as u32 + 1;
                    let typing = |at: Instant| at.elapsed() < IDLE * slower;
                    this.session.edited.is_some_and(typing)
                        && started.elapsed() < AT_LATEST * slower
                });
                match wait {
                    Ok(true) => {}
                    Ok(false) => break,
                    Err(_) => return,
                }
            }
            let work = this.update(cx, |this, cx| {
                this.session.stale = false;
                let work = this.session_work(false, cx);
                work.zip(this.session.place.clone())
            });
            if let Ok(Some((work, place))) = work {
                let done = cx.background_spawn(async move { work.run(&place) }).await;
                this.update(cx, |this, cx| this.session_written(done, cx))
                    .ok();
            }
            this.update(cx, |this, cx| {
                this.session.writing = None;
                if this.session.stale {
                    this.session_changed(cx);
                }
            })
            .ok();
        }));
    }

    /// What differs between the disk and what is open. `None` for nothing. `now` also
    /// writes what could wait, because the window closes.
    fn session_work(&mut self, now: bool, cx: &mut Context<Self>) -> Option<Work> {
        let mut write = Vec::new();
        let mut unsaved = HashSet::new();
        let documents = self.unsaved_documents(cx);
        // Those kept already stay kept; the limit is on new ones.
        let known = |document| self.session.kept.contains_key(&document);
        let kept_now = (documents.iter()).filter(|b| known(b.entity_id())).count();
        let mut room = MAX_BACKUPS.saturating_sub(kept_now);
        for buffer in documents {
            let document = buffer.entity_id();
            let buffer = buffer.read(cx);
            let is_known = self.session.kept.contains_key(&document);
            if buffer.doc().rope.len_bytes() > MAX_BACKUP_BYTES {
                // Grown too large to keep: the last copy that fit stays for a crash, older
                // but more than the disk has. Closing still warns that it is not current.
                if is_known {
                    unsaved.insert(document);
                }
                continue;
            }
            if !is_known {
                if room == 0 {
                    continue;
                }
                room -= 1;
            }
            unsaved.insert(document);
            let kept = self.session.kept.entry(document).or_insert_with(|| Kept {
                id: BackupId::unique(),
                stamp: None,
            });
            let stamp = Stamp::of(buffer);
            if kept.stamp.as_ref() != Some(&stamp) {
                write.push((document, kept.id.clone(), stamp, buffer.doc().clone()));
            }
        }
        let mut forget = Vec::new();
        self.session.kept.retain(|document, kept| {
            let keep = unsaved.contains(document);
            if !keep {
                forget.push(kept.id.clone());
            }
            keep
        });
        let session = self.session_now(cx);
        let changed = match &self.session.saved {
            None => true,
            Some((saved, _)) if *saved == session => false,
            Some((saved, at)) => now || at.elapsed() >= PLACES_EVERY || !saved.same_tabs(&session),
        };
        if write.is_empty() && forget.is_empty() && !changed && self.session.left.is_empty() {
            return None;
        }
        self.session.number += 1;
        Some(Work {
            number: self.session.number,
            write,
            forget,
            session: changed.then_some(session),
            left: self.session.left.clone(),
        })
    }

    fn session_written(&mut self, done: Done, cx: &mut Context<Self>) {
        for (document, stamp) in done.written {
            if let Some(kept) = self.session.kept.get_mut(&document) {
                kept.stamp = Some(stamp);
            }
        }
        if let Some(session) = done.session {
            self.session.saved = Some((session, Instant::now()));
        }
        match done.problem {
            None => {
                self.session.left.clear();
                self.session.problem = None;
            }
            Some(problem) if self.session.problem.as_ref() != Some(&problem) => {
                self.session.problem = Some(problem.clone());
                self.show_message(problem, cx);
            }
            Some(_) => {}
        }
    }

    /// Writes everything now, waiting for it.
    fn session_flush(&mut self, cx: &mut Context<Self>) {
        let work = self.session_work(true, cx);
        if let Some((work, place)) = work.zip(self.session.place.clone()) {
            let done = work.run(&place);
            self.session_written(done, cx);
        }
    }

    /// Called when the window is about to close. Returns whether it may close: when the
    /// unsaved text is safe on disk, or the user agreed to lose it.
    pub fn should_close(&mut self, cx: &mut Context<Self>) -> bool {
        // The shared task of the agents, whose last change may still wait for its timer.
        (self.agent_panel).update(cx, |chats, cx| chats.keep_team_now(cx));
        let unsaved = self.unsaved_documents(cx);
        let keep = rules().hot_exit && self.session.place.is_some();
        if keep || unsaved.is_empty() {
            self.session_flush(cx);
        }
        let lost = unsaved.iter().filter(|b| {
            let kept = self.session.kept.get(&b.entity_id());
            let stamp = kept.and_then(|k| k.stamp.as_ref());
            !keep || stamp != Some(&Stamp::of(b.read(cx)))
        });
        // An extension's unsaved document can't be kept for the next start.
        let lost = lost.count() + self.unsaved_custom_documents();
        if lost == 0 {
            return true;
        }
        if self.close_armed {
            if !keep {
                self.discard_unsaved(cx);
            }
            return true;
        }
        self.close_armed = true;
        let why = match keep {
            true => " that can't be kept for the next start",
            false => "",
        };
        self.show_message(
            format!("{lost} file(s) have unsaved changes{why}. Close again to discard them."),
            cx,
        );
        false
    }

    /// The user closes without the unsaved changes: they must not come back.
    fn discard_unsaved(&mut self, cx: &mut Context<Self>) {
        let mut session = self.session_now(cx);
        for group in &mut session.groups {
            let active = group.active;
            let (mut index, mut before) = (0, 0);
            group.tabs.retain_mut(|tab| {
                tab.backup = None;
                let keep = tab.path.is_some();
                before += usize::from(keep && index < active);
                index += 1;
                keep
            });
            group.active = before.min(group.tabs.len().saturating_sub(1));
        }
        self.session.number += 1;
        let work = Work {
            number: self.session.number,
            write: Vec::new(),
            forget: (self.session.kept.drain().map(|(_, kept)| kept.id)).collect(),
            session: Some(session),
            left: std::mem::take(&mut self.session.left),
        };
        if let Some(place) = &self.session.place {
            work.run(place);
        }
    }

    // ---------------------------------------------------------------- tabs not read yet

    /// Shown while a file is read, or when it could not be.
    pub(super) fn render_unloaded(&self, tab: &Unloaded) -> AnyElement {
        let name = tab.path.display();
        let says = match self.loading.contains(&tab.path) {
            true => format!("Opening {name}\u{2026}"),
            false => format!("{name} could not be opened."),
        };
        div()
            .size_full()
            .p_8()
            .bg(theme::background())
            .text_color(theme::muted_foreground())
            .track_focus(&tab.focus_handle)
            .child(says)
            .into_any_element()
    }

    /// Follows a renamed file or folder in the tabs that were not loaded yet.
    pub(super) fn rename_unloaded(&mut self, moved: impl Fn(&Path) -> Option<PathBuf>) {
        for tab in self.groups.iter_mut().flat_map(|g| &mut g.tabs) {
            if let TabKind::Unloaded(unloaded) = &mut tab.kind
                && let Some(path) = moved(&unloaded.path)
            {
                unloaded.path = path;
            }
        }
    }
}

fn pick_language(buffer: &mut Buffer, name: Option<&str>, cx: &mut Context<Buffer>) {
    // Nothing for a language a plugin brought that is gone.
    let name = match name {
        Some("Plain Text") => Some("Plain Text"),
        name => name.and_then(syntax::language_by_name).map(|l| l.name),
    };
    if name.is_some() {
        buffer.set_language(name, cx);
    }
}

fn row(ids: &[u64]) -> Node {
    match ids {
        [id] => Node::Group(*id),
        ids => Node::Split(crate::layout::Split {
            id: 0,
            axis: Axis::Row,
            children: ids.iter().map(|&id| Node::Group(id)).collect(),
            weights: vec![1.; ids.len()],
        }),
    }
}

/// (`Session::clean` made sure that it makes sense.)
fn restored_node(node: &storage::Node, ids: &[u64]) -> Option<Node> {
    let split = |axis, children: &[Child]| {
        let nodes: Option<Vec<Node>> = (children.iter())
            .map(|c| restored_node(&c.node, ids))
            .collect();
        Some(Node::Split(crate::layout::Split {
            id: 0,
            axis,
            children: nodes?,
            weights: children.iter().map(|c| c.weight).collect(),
        }))
    };
    match node {
        storage::Node::Group(index) => ids.get(*index).copied().map(Node::Group),
        storage::Node::Row(children) => split(Axis::Row, children),
        storage::Node::Column(children) => split(Axis::Column, children),
    }
}

/// Groups by their position in `ids`.
fn saved_node(node: &Node, ids: &[u64]) -> storage::Node {
    match node {
        Node::Group(id) => {
            storage::Node::Group(ids.iter().position(|i| i == id).unwrap_or_default())
        }
        Node::Split(split) => {
            let children = (split.children.iter().zip(&split.weights))
                .map(|(node, &weight)| Child {
                    weight,
                    node: saved_node(node, ids),
                })
                .collect();
            match split.axis {
                Axis::Row => storage::Node::Row(children),
                Axis::Column => storage::Node::Column(children),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_layout_comes_back_as_it_was() {
        let mut layout = Layout::new(7);
        layout.split(7, 3, crate::layout::Direction::Right);
        layout.split(3, 9, crate::layout::Direction::Down);
        let ids = layout.groups();
        let saved = saved_node(layout.root(), &ids);
        // Under other ids, as in a new window.
        let restored = Layout::from_root(restored_node(&saved, &[0, 1, 2]).unwrap());
        assert_eq!(restored.groups(), [0, 1, 2]);
        let shapes = |l: &Layout| l.rects().into_iter().map(|(_, r)| r).collect::<Vec<_>>();
        assert_eq!(shapes(&restored), shapes(&layout));
        assert_eq!(saved_node(restored.root(), &[0, 1, 2]), saved);
    }

    #[test]
    fn a_layout_naming_an_unknown_group_is_refused() {
        assert_eq!(restored_node(&storage::Node::Group(3), &[0, 1]), None);
    }
}
