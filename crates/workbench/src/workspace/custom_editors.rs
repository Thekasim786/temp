//! Editors of their own that extensions bring for some files (VS Code's custom editors).
//!
//! A file opens in one when an extension makes it the editor for files of that name and the
//! user has not said otherwise (`workbench.editorAssociations`), or when the user picks it
//! with Reopen Editor With. The tab is the editor's; what is in it is the extension's web
//! page. Of a text file the document stays the editor's own: it is kept in a text editor
//! nobody sees, which the extension sees as any open file, and it is saved, undone and kept
//! with the session as one. Of other files the document is the extension's: it says when it
//! has unsaved changes, and saves and undoes it when the user asks. A file that can't open
//! in it opens as Knurl opens it, with a word on why (ADR-041).

use std::sync::{PoisonError, RwLock};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use extensions::programs::fits_file;
use gpui::AnyElement;
use serde_json::Value;

use super::*;
use crate::actions::ReopenWith;
use crate::extensions::Extensions;
use crate::language_servers::{CustomDo, CustomKind, HostReply, LanguageServers};
use crate::web_page::{FileDo, PageView};

/// Most entries of `workbench.editorAssociations` read, and longest pattern or kind.
const MAX_ASSOCIATIONS: usize = 200;
const MAX_ASSOCIATION: usize = 300;
/// Most editors of extensions offered for one file.
const MAX_OFFERED: usize = 20;
/// The setting with the user's choices.
const ASSOCIATIONS_KEY: &str = "workbench.editorAssociations";
/// What the user writes there for Knurl's own editor.
const OWN: &str = "default";
/// Largest file written for an extension that saves its document (64 MB), as base64; the
/// host checks the same before it asks.
const MAX_SAVED_BASE64: usize = (64 * 1024 * 1024usize).div_ceil(3) * 4;

/// The user's choices: patterns of files, and the kind of editor for them.
static ASSOCIATIONS: RwLock<Vec<(String, String)>> = RwLock::new(Vec::new());

pub(crate) fn apply_settings(settings: &settings::Settings) {
    let read = read_associations(settings.other.get(ASSOCIATIONS_KEY));
    *ASSOCIATIONS.write().unwrap_or_else(PoisonError::into_inner) = read;
}

/// `workbench.editorAssociations`: an object of patterns and kinds, or the older list of
/// `{ "filenamePattern", "viewType" }`. What is not that is left out.
fn read_associations(value: Option<&Value>) -> Vec<(String, String)> {
    let pairs: Vec<(Option<&str>, Option<&str>)> = match value {
        Some(Value::Object(map)) => map
            .iter()
            .map(|(p, v)| (Some(p.as_str()), v.as_str()))
            .collect(),
        Some(Value::Array(list)) => (list.iter())
            .map(|e| (e["filenamePattern"].as_str(), e["viewType"].as_str()))
            .collect(),
        _ => Vec::new(),
    };
    let fits =
        |s: &str| !s.is_empty() && s.len() <= MAX_ASSOCIATION && !s.contains(char::is_control);
    (pairs.into_iter())
        .filter_map(|(pattern, kind)| Some((pattern?, kind?)))
        .filter(|(pattern, kind)| fits(pattern) && fits(kind))
        .map(|(pattern, kind)| (pattern.to_owned(), kind.to_owned()))
        .take(MAX_ASSOCIATIONS)
        .collect()
}

/// What the user chose for the file at `path`: `Some(None)` for Knurl's own editor,
/// `Some(Some(kind))` for an extension's, `None` if nothing was said.
fn associated(path: &Path) -> Option<Option<String>> {
    let shown = path.to_string_lossy();
    let associations = ASSOCIATIONS.read().unwrap_or_else(PoisonError::into_inner);
    let (_, kind) = associations
        .iter()
        .find(|(pattern, _)| fits_file(pattern, &shown))?;
    Some((kind != OWN).then(|| kind.clone()))
}

/// An extension's editor for a file.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Chosen {
    /// The extension's id.
    pub(super) extension: String,
    pub(super) view_type: String,
    /// The editor's name, and the extension's.
    pub(super) name: SharedString,
    pub(super) from: SharedString,
    /// The extension makes it the editor for these files.
    pub(super) default: bool,
}

/// Where opening has got to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Opening {
    Asked,
    Open,
}

/// A file in an extension's editor.
pub(super) struct CustomTab {
    pub(super) path: PathBuf,
    pub(super) chosen: Chosen,
    pub(super) focus_handle: FocusHandle,
    /// Of text: the editor that keeps the file, never shown.
    pub(super) text: Option<Entity<Editor>>,
    pub(super) page: Option<Entity<PageView>>,
    opening: Opening,
    /// Of a document of the extension: whether it has unsaved changes, as it says.
    dirty: bool,
    /// The user was told that closing it loses its changes.
    discard_armed: bool,
    /// Saves of the user's under way: while there are, the editor writes its file for the
    /// extension.
    saving: u32,
}

impl CustomTab {
    fn new(path: PathBuf, chosen: Chosen, text: Option<Entity<Editor>>, cx: &mut App) -> Self {
        Self {
            path,
            chosen,
            focus_handle: cx.focus_handle(),
            text,
            page: None,
            opening: Opening::Asked,
            dirty: false,
            discard_armed: false,
            saving: 0,
        }
    }

    /// Whether it has changes that are not saved.
    pub(super) fn is_dirty(&self, cx: &App) -> bool {
        match &self.text {
            Some(text) => text.read(cx).doc(cx).dirty,
            None => self.dirty,
        }
    }

    /// Of a document of the extension, with unsaved changes: they can't be kept anywhere.
    pub(super) fn unsaved_document(&self) -> bool {
        self.text.is_none() && self.dirty
    }

    pub(super) fn focus(&self, cx: &App) -> FocusHandle {
        match &self.page {
            Some(page) => page.focus_handle(cx),
            None => self.focus_handle.clone(),
        }
    }

    /// As it is kept with the session.
    pub(super) fn saved(&self) -> ::session::CustomEditor {
        ::session::CustomEditor {
            extension: self.chosen.extension.clone(),
            view_type: self.chosen.view_type.clone(),
        }
    }
}

impl Workspace {
    /// The editors of extensions there are for the file at `path`, as they are installed;
    /// none if extensions can't show web pages here.
    fn editors_for(&self, path: &Path, cx: &App) -> Vec<Chosen> {
        let Some(store) = Extensions::global(cx) else {
            return Vec::new();
        };
        let programs = store.read(cx).programs();
        if !programs.on() || programs.no_pages().is_some() {
            return Vec::new();
        }
        let editors = (programs.list.iter())
            .flat_map(|p| p.program.editors.iter().map(move |editor| (p, editor)));
        editors
            .filter(|(_, editor)| editor.fits(path))
            .map(|(p, editor)| Chosen {
                extension: p.id.clone(),
                view_type: editor.view_type.clone(),
                name: editor.name.clone().into(),
                from: p.name.clone(),
                default: editor.default,
            })
            .take(MAX_OFFERED)
            .collect()
    }

    /// The editor of an extension the file at `path` opens in: the one the user chose for
    /// files of its name, or else one an extension makes their editor. Only one that can
    /// run now: if not, the file opens in Knurl's own.
    pub(super) fn custom_editor_for(&self, path: &Path, cx: &App) -> Option<Chosen> {
        let editors = self.editors_for(path, cx);
        if editors.is_empty() {
            return None;
        }
        let servers = LanguageServers::global(cx)?;
        let runs = |chosen: &Chosen| servers.read(cx).runs(&chosen.extension);
        match associated(path) {
            Some(Some(kind)) => editors.into_iter().find(|c| c.view_type == kind && runs(c)),
            Some(None) => None,
            None => editors.into_iter().find(|c| c.default && runs(c)),
        }
    }

    /// The editor of `editor` for the file at `path`, if the extension still has it.
    fn chosen_again(
        &self,
        path: &Path,
        editor: &::session::CustomEditor,
        cx: &App,
    ) -> Option<Chosen> {
        let found = self.editors_for(path, cx).into_iter();
        let mut found = found.filter(|c| c.extension == editor.extension);
        found.find(|c| c.view_type == editor.view_type)
    }

    /// Opens the file at `path` in `chosen` in the active group, or shows the tab that has
    /// it there already.
    pub(super) fn open_custom(
        &mut self,
        path: PathBuf,
        chosen: Chosen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // One for each file and kind in the window: two would be two documents of one file.
        let open = self.all_tabs().find(|tab| {
            matches!(&tab.kind, TabKind::Custom(c)
                if c.path == path && c.chosen.view_type == chosen.view_type)
        });
        if let Some((group, index)) = open.map(|tab| tab.id).and_then(|id| self.find_tab(id)) {
            return self.activate_in(group, index, window, cx);
        }
        self.remember(&path, false, cx);
        let custom = CustomTab::new(path, chosen, None, cx);
        let group = self.active_group;
        let id = self.place_tab(group, (TabKind::Custom(custom), None));
        let index = self.groups[group].tabs.len() - 1;
        self.activate_in(group, index, window, cx);
        self.start_custom(id, window, cx);
    }

    pub(super) fn custom_tab(&mut self, id: u64) -> Option<&mut CustomTab> {
        let (group, index) = self.find_tab(id)?;
        match &mut self.groups[group].tabs[index].kind {
            TabKind::Custom(custom) => Some(custom),
            _ => None,
        }
    }

    /// Asks the extension of tab `id` what its editor shows, then for the editor.
    fn start_custom(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        let (extension, view_type) = (
            custom.chosen.extension.clone(),
            custom.chosen.view_type.clone(),
        );
        let Some(servers) = LanguageServers::global(cx) else {
            return self.custom_failed(id, "extensions are not available here".into(), window, cx);
        };
        let kind = servers.update(cx, |s, cx| s.custom_editor_kind(&extension, &view_type, cx));
        cx.spawn_in(window, async move |this, cx| {
            let kind = kind.await;
            this.update_in(cx, |this, window, cx| match kind {
                Ok(Some(CustomKind::Text)) => this.custom_text(id, window, cx),
                Ok(Some(CustomKind::Document)) => this.custom_document(id, window, cx),
                Ok(None) => this.custom_failed(id, "it has no such editor now".into(), window, cx),
                Err(why) => this.custom_failed(id, why, window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// An editor of text: the file is opened as text first, so that the extension sees it.
    fn custom_text(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let root = self.root(cx);
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        // The extensions see the open files of the open folder only.
        if !root.is_some_and(|root| custom.path.starts_with(root)) {
            let why = "it edits files of the open folder only".into();
            return self.custom_failed(id, why, window, cx);
        }
        if let Some(text) = custom.text.clone() {
            return self.keep_custom_text(id, text, window, cx);
        }
        let path = custom.path.clone();
        self.load_editor(path, window, cx, move |this, editor, window, cx| {
            this.keep_custom_text(id, editor, window, cx);
        });
    }

    /// Keeps `editor` as the text of tab `id`, followed as any open file, then asks for the
    /// extension's editor.
    fn keep_custom_text(
        &mut self,
        id: u64,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The tab may have been closed while a large file was read.
        if self.custom_tab(id).is_none() {
            return;
        }
        let (kind, subscription) = self.editor_tab(editor, window, cx);
        let TabKind::Editor(editor) = kind else {
            return;
        };
        let Some((group, index)) = self.find_tab(id) else {
            return;
        };
        let tab = &mut self.groups[group].tabs[index];
        tab._subscription = subscription;
        if let TabKind::Custom(custom) = &mut tab.kind {
            custom.text = Some(editor);
        }
        self.ask_custom(id, window, cx);
    }

    /// An editor of a document of the extension's own: it reads the file itself, so text with
    /// unsaved changes can't go into it.
    fn custom_document(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        let unsaved = custom
            .text
            .as_ref()
            .is_some_and(|text| text.read(cx).doc(cx).dirty);
        if unsaved {
            let why = "save it first: it reads the file from the disk".into();
            return self.custom_failed(id, why, window, cx);
        }
        // Not kept: the extension's document is the only one.
        custom.text = None;
        self.ask_custom(id, window, cx);
    }

    fn ask_custom(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        let (extension, view_type) = (
            custom.chosen.extension.clone(),
            custom.chosen.view_type.clone(),
        );
        let path = custom.path.clone();
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let opened = servers.update(cx, |servers, cx| {
            servers.open_custom_editor(&extension, &view_type, &path, id, cx)
        });
        cx.spawn_in(window, async move |this, cx| {
            let opened = opened.await;
            this.update_in(cx, |this, window, cx| {
                let Some(custom) = this.custom_tab(id) else {
                    return;
                };
                match opened {
                    Ok(_) if custom.page.is_none() => {
                        this.custom_failed(id, "it showed nothing".into(), window, cx)
                    }
                    Ok(_) => {
                        custom.opening = Opening::Open;
                        cx.notify();
                    }
                    Err(why) => this.custom_failed(id, why, window, cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// The page of the extension's editor for tab `tab` came: whether it was taken. Only
    /// while the tab waits for it, and from that extension.
    pub(super) fn take_custom_page(
        &mut self,
        tab: u64,
        extension: &str,
        view_type: Option<&str>,
        page: &Entity<PageView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(custom) = self.custom_tab(tab) else {
            return false;
        };
        let fits = custom.opening == Opening::Asked
            && custom.page.is_none()
            && custom.chosen.extension == extension
            && Some(custom.chosen.view_type.as_str()) == view_type;
        if !fits {
            return false;
        }
        let focused = custom.focus_handle.is_focused(window);
        custom.page = Some(page.clone());
        if focused {
            window.focus(&page.focus_handle(cx), cx);
        }
        cx.notify();
        true
    }

    /// The extension closed the page of tab `id`: while it opens, the tab stays for what
    /// opens instead; once open, the tab goes with it.
    pub(super) fn custom_page_closed(
        &mut self,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        if custom.opening == Opening::Asked {
            custom.page = None;
            return cx.notify();
        }
        if let Some((group, index)) = self.find_tab(id) {
            self.remove_tabs_in(group, &[index], window, cx);
        }
    }

    /// Tab `id` can't show its file in the extension's editor: it shows it as Knurl would,
    /// with the same document if there is one.
    fn custom_failed(&mut self, id: u64, why: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        let (path, text) = (custom.path.clone(), custom.text.take());
        let name = custom.chosen.name.clone();
        let focused = custom.focus(cx).is_focused(window);
        self.show_message(
            format!("{name} could not open {}: {why}.", file_name(&path)),
            cx,
        );
        if let Some(editor) = text {
            let tab = self.editor_tab(editor, window, cx);
            return self.replace_tab(id, tab, focused, window, cx);
        }
        if crate::image_view::is_image(&path) {
            let image = cx.new(|cx| ImageView::new(path, cx));
            return self.replace_tab(id, (TabKind::Image(image), None), focused, window, cx);
        }
        self.load_editor(path, window, cx, move |this, editor, window, cx| {
            let tab = this.editor_tab(editor, window, cx);
            this.replace_tab(id, tab, focused, window, cx);
        });
    }

    /// Puts `tab` in the place of tab `id`, keeping its id.
    fn replace_tab(
        &mut self,
        id: u64,
        (kind, subscription): (TabKind, Option<Subscription>),
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((group, index)) = self.find_tab(id) else {
            return;
        };
        let tab = &mut self.groups[group].tabs[index];
        tab.kind = kind;
        tab._subscription = subscription;
        if focus {
            let handle = tab.focus_handle(cx);
            window.focus(&handle, cx);
        }
        self.session_changed(cx);
        cx.notify();
    }

    /// Tab `id` came back from the last session in an extension's editor and is shown for
    /// the first time: it opens there again, if the extension still has the editor.
    pub(super) fn load_custom_tab(
        &mut self,
        id: u64,
        path: PathBuf,
        editor: &::session::CustomEditor,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let runs = LanguageServers::global(cx).is_some_and(|s| s.read(cx).runs(&editor.extension));
        let Some(chosen) = self.chosen_again(&path, editor, cx).filter(|_| runs) else {
            return false;
        };
        let custom = CustomTab::new(path, chosen, None, cx);
        let Some((group, index)) = self.find_tab(id) else {
            return false;
        };
        let tab = &mut self.groups[group].tabs[index];
        let focused = tab.focus_handle(cx).is_focused(window);
        tab.kind = TabKind::Custom(custom);
        tab._subscription = None;
        if focused {
            let handle = tab.focus_handle(cx);
            window.focus(&handle, cx);
        }
        self.start_custom(id, window, cx);
        true
    }

    /// What the user does in the page of an extension's editor.
    pub(super) fn custom_file_do(
        &mut self,
        page: &Entity<PageView>,
        what: FileDo,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.all_tabs().find_map(|tab| match &tab.kind {
            TabKind::Custom(custom) if custom.page.as_ref() == Some(page) => Some(tab.id),
            _ => None,
        });
        let Some(id) = id else {
            return;
        };
        match what {
            FileDo::Save => self.save_custom(id, cx),
            FileDo::Undo => self.undo_custom(id, false, window, cx),
            FileDo::Redo => self.undo_custom(id, true, window, cx),
        }
    }

    /// Saves the file of tab `id`: its text, or the extension's document.
    pub(super) fn save_custom(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        if let Some(text) = custom.text.clone() {
            let said = text.update(cx, |text, cx| {
                text.save_if_dirty(cx);
                text.message.take()
            });
            if let Some(said) = said {
                self.show_message(said.to_string(), cx);
            }
            return;
        }
        if !custom.dirty {
            return;
        }
        self.custom_do(id, CustomDo::Save, cx);
    }

    fn undo_custom(&mut self, id: u64, redo: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        match custom.text.clone() {
            Some(text) => text.update(cx, |text, cx| text.undo_step(redo, window, cx)),
            None if custom.opening == Opening::Open => {
                let what = if redo { CustomDo::Redo } else { CustomDo::Undo };
                self.custom_do(id, what, cx);
            }
            None => {}
        }
    }

    /// Has the extension of tab `id` do `what` with its document; says what went wrong.
    fn custom_do(&mut self, id: u64, what: CustomDo, cx: &mut Context<Self>) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        let extension = custom.chosen.extension.clone();
        let (name, file) = (custom.chosen.from.clone(), file_name(&custom.path));
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let done = servers.update(cx, |servers, cx| {
            servers.custom_do(&extension, id, what, cx)
        });
        let saving = what == CustomDo::Save;
        if saving {
            custom.saving += 1;
        }
        cx.spawn(async move |this, cx| {
            let done = done.await;
            if saving {
                this.update(cx, |this, _| {
                    if let Some(custom) = this.custom_tab(id) {
                        custom.saving = custom.saving.saturating_sub(1);
                    }
                })
                .ok();
            }
            let Err(why) = done else {
                return;
            };
            let what = match what {
                CustomDo::Save => "save",
                CustomDo::Undo => "undo the last change of",
                CustomDo::Redo => "redo the last change of",
            };
            this.update(cx, |this, cx| {
                this.show_message(format!("{name} could not {what} {file}: {why}."), cx)
            })
            .ok();
        })
        .detach();
    }

    /// Writes the file of tab `tab` for the extension saving it, which may not write files
    /// itself: only while the user saves it, only for the host of its extension, and only
    /// inside the open folder.
    pub(super) fn save_custom_for(
        &mut self,
        host: u64,
        tab: u64,
        data: String,
        reply: Rc<HostReply>,
        cx: &mut Context<Self>,
    ) {
        let root = self.root(cx);
        let servers = LanguageServers::global(cx);
        let Some(custom) = self.custom_tab(tab) else {
            return reply.refuse("there is no such editor");
        };
        let theirs = servers.is_some_and(|servers| {
            (servers.read(cx)).hosts_extension(host, &custom.chosen.extension)
        });
        if !theirs || custom.text.is_some() || custom.saving == 0 {
            return reply.refuse("it may write the file only while the user saves it");
        }
        if data.len() > MAX_SAVED_BASE64 {
            return reply.refuse("the file is too large to save this way");
        }
        let Some(root) = root else {
            return reply.refuse("it saves files of the open folder only");
        };
        let path = custom.path.clone();
        let written = cx.background_spawn(async move {
            // Inside the folder, and not in `.git` or `.knurl` (also through a link).
            let rules = fileops::Confined::new(&text::normalize_path(&root))?;
            let named =
                (path.to_str()).ok_or_else(|| "the file's name is not valid Unicode".to_owned())?;
            rules.resolve_for_write(named).map_err(|_| {
                "it saves files of the open folder only, outside .git and .knurl".to_owned()
            })?;
            let bytes = BASE64
                .decode(data)
                .map_err(|_| "the content is not base64".to_owned())?;
            text::write_atomically(&path, &bytes).map_err(|err| format!("{err:#}"))
        });
        cx.spawn(async move |_, _| match written.await {
            Ok(()) => reply.answer(Value::Bool(true)),
            Err(why) => reply.refuse(&why),
        })
        .detach();
    }

    /// Host `server` says whether the document of tab `tab` has unsaved changes. Only the
    /// host of that tab's extension is heard.
    pub(super) fn custom_dirty(
        &mut self,
        server: u64,
        tab: u64,
        dirty: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let Some(custom) = self.custom_tab(tab) else {
            return;
        };
        if custom.text.is_some()
            || !servers
                .read(cx)
                .hosts_extension(server, &custom.chosen.extension)
        {
            return;
        }
        custom.dirty = dirty;
        custom.discard_armed &= dirty;
        self.close_armed = false;
        self.session_changed(cx);
        cx.notify();
    }

    /// Before closing tab `id`: whether that may lose the extension's unsaved changes now
    /// (once the user was told, it may).
    pub(super) fn custom_may_close(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(custom) = self.custom_tab(id) else {
            return true;
        };
        if !custom.unsaved_document() || custom.discard_armed {
            return true;
        }
        custom.discard_armed = true;
        let file = file_name(&custom.path);
        self.show_message(
            format!("{file} has unsaved changes. Save with Ctrl+S, or close the tab again to discard them."),
            cx,
        );
        false
    }

    /// Documents of extensions with unsaved changes, which can't be kept for the next start.
    pub(super) fn unsaved_custom_documents(&self) -> usize {
        self.all_tabs()
            .filter(|tab| matches!(&tab.kind, TabKind::Custom(c) if c.unsaved_document()))
            .count()
    }

    /// Saves the extensions' documents that have unsaved changes (Save All).
    pub(super) fn save_custom_documents(&mut self, cx: &mut Context<Self>) {
        let ids: Vec<u64> = (self.all_tabs())
            .filter(|tab| matches!(&tab.kind, TabKind::Custom(c) if c.unsaved_document()))
            .map(|tab| tab.id)
            .collect();
        for id in ids {
            self.custom_do(id, CustomDo::Save, cx);
        }
    }

    /// Reopen Editor With: the active file in another editor, of Knurl or of an extension.
    pub(super) fn reopen_with(
        &mut self,
        _: &ReopenWith,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let tab = self.active_tab();
        let id = tab.id;
        let Some(path) = tab.file_path(cx) else {
            return self.show_message("Open a file to reopen it in another editor.".into(), cx);
        };
        let now = match &tab.kind {
            TabKind::Custom(custom) => Some(custom.chosen.view_type.clone()),
            _ => None,
        };
        let editors = self.editors_for(&path, cx);
        if editors.is_empty() {
            let file = file_name(&path);
            return self.show_message(format!("No extension has an editor for {file}."), cx);
        }
        let own = match crate::image_view::is_image(&path) {
            true => "Image Preview",
            false => "Text Editor",
        };
        let mark = |active: bool, default: bool| match (active, default) {
            (true, _) => " (open now)",
            (false, true) => " (the extension's choice)",
            _ => "",
        };
        let mut items = vec![(
            format!("{own}{}", mark(now.is_none(), false)),
            "Knurl".to_owned(),
        )];
        for chosen in &editors {
            let active = now.as_deref() == Some(chosen.view_type.as_str());
            let label = format!("{}{}", chosen.name, mark(active, chosen.default));
            items.push((label, chosen.from.to_string()));
        }
        let prompt = format!("Reopen {} with", file_name(&path));
        let answer = self.choose(items, prompt, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(picked) = answer.await else {
                return;
            };
            let chosen = picked.checked_sub(1).and_then(|n| editors.get(n).cloned());
            this.update_in(cx, |this, window, cx| {
                this.reopen_tab_with(id, chosen, window, cx)
            })
            .ok();
        })
        .detach();
    }

    /// Shows tab `id`'s file in `chosen`, or in Knurl's own editor. Unsaved text goes along;
    /// an extension's unsaved document stays until it is saved or closed.
    fn reopen_tab_with(
        &mut self,
        id: u64,
        chosen: Option<Chosen>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((group, index)) = self.find_tab(id) else {
            return;
        };
        let tab = &self.groups[group].tabs[index];
        let Some(path) = tab.file_path(cx) else {
            return;
        };
        let focused = tab.focus_handle(cx).is_focused(window);
        let (text, now) = match &tab.kind {
            TabKind::Editor(editor) => (Some(editor.clone()), None),
            TabKind::Custom(custom) if custom.unsaved_document() => {
                let file = file_name(&path);
                let message = format!("Save {file} first, or close it to discard its changes.");
                return self.show_message(message, cx);
            }
            TabKind::Custom(custom) => (custom.text.clone(), Some(custom.chosen.view_type.clone())),
            _ => (None, None),
        };
        if now.as_ref() == chosen.as_ref().map(|c| &c.view_type) {
            return;
        }
        let Some(chosen) = chosen else {
            if let Some(editor) = text {
                let tab = self.editor_tab(editor, window, cx);
                return self.replace_tab(id, tab, focused, window, cx);
            }
            if crate::image_view::is_image(&path) {
                let image = cx.new(|cx| ImageView::new(path, cx));
                return self.replace_tab(id, (TabKind::Image(image), None), focused, window, cx);
            }
            return self.load_editor(path, window, cx, move |this, editor, window, cx| {
                let tab = this.editor_tab(editor, window, cx);
                this.replace_tab(id, tab, focused, window, cx);
            });
        };
        let runs = LanguageServers::global(cx).is_some_and(|s| s.read(cx).runs(&chosen.extension));
        if !runs {
            let why = "trust this folder first (Manage Workspace Trust), and let extensions run";
            return self.show_message(format!("{} can't open files now: {why}.", chosen.name), cx);
        }
        let custom = CustomTab::new(path, chosen, text, cx);
        self.replace_tab(id, (TabKind::Custom(custom), None), focused, window, cx);
        self.start_custom(id, window, cx);
    }

    /// Shown until the page of the extension's editor comes.
    pub(super) fn render_custom(
        &self,
        id: u64,
        custom: &CustomTab,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The file's commands work in the tab as in a text editor: from the menus, the
        // command palette and shortcuts the page did not take.
        let commands = div()
            .size_full()
            .on_action(cx.listener(move |this, _: &editor::Save, _, cx| this.save_custom(id, cx)))
            .on_action(cx.listener(move |this, _: &editor::Undo, window, cx| {
                this.undo_custom(id, false, window, cx)
            }))
            .on_action(cx.listener(move |this, _: &editor::Redo, window, cx| {
                this.undo_custom(id, true, window, cx)
            }))
            .on_action(
                cx.listener(move |this, _: &editor::SaveAs, _, cx| this.save_custom_as(id, cx)),
            );
        if let Some(page) = &custom.page {
            return commands.child(page.clone()).into_any_element();
        }
        let says = format!(
            "Opening {} in {}\u{2026}",
            file_name(&custom.path),
            custom.chosen.name
        );
        commands
            .p_8()
            .bg(theme::background())
            .text_color(theme::muted_foreground())
            .track_focus(&custom.focus_handle)
            .child(says)
            .into_any_element()
    }

    /// Save As is the text editor's: says how to get there rather than doing nothing.
    fn save_custom_as(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(custom) = self.custom_tab(id) else {
            return;
        };
        let said = format!(
            "Save As is not available in {}; use Reopen Editor With... and choose Text Editor.",
            custom.chosen.name
        );
        self.show_message(said, cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_users_choices_of_editors_are_read_as_written() {
        let object = json!({ "*.drawio": "hediet.drawio", "*.svg": "default", "": "x", "*.y": 5 });
        let read = read_associations(Some(&object));
        assert_eq!(
            read,
            [
                ("*.drawio".to_owned(), "hediet.drawio".to_owned()),
                ("*.svg".to_owned(), OWN.to_owned())
            ]
        );
        // The older list.
        let list =
            json!([{ "filenamePattern": "*.hex", "viewType": "hexEditor" }, { "viewType": "x" }]);
        assert_eq!(
            read_associations(Some(&list)),
            [("*.hex".to_owned(), "hexEditor".to_owned())]
        );
        let many: serde_json::Map<String, Value> = (0..MAX_ASSOCIATIONS + 5)
            .map(|n| (format!("*.{n}"), json!("k")))
            .collect();
        assert_eq!(
            read_associations(Some(&Value::Object(many))).len(),
            MAX_ASSOCIATIONS
        );
        assert!(read_associations(Some(&json!("x"))).is_empty());
        assert!(read_associations(None).is_empty());
    }
}
