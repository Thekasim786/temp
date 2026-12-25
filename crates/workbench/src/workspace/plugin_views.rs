//! Views of plugins: what they are made of, and what a click on their rows does. They are
//! drawn with those of extensions (`extension_views`).
//!
//! A view runs its plugin only while it is on the screen: when it is opened, when the
//! document has rested after a change (a view of the document), or when files of the
//! folder have changed (a view of the folder).

use std::path::PathBuf;
use std::time::Duration;

use ::plugins::{Click, ViewOf};
use fileops::Confined;
use gpui::{Context, EntityId, Task, Window, prelude::*};

use super::Workspace;
use super::plugins::CHANNEL;
use crate::debugger::console::Kind;
use crate::extension_views::{PluginRows, PluginViewId};
use crate::extensions::Extensions;
use crate::output::Output;
use crate::plugins::{self, PluginCommand};

/// How long the document must rest.
const DOCUMENT_RESTS: Duration = Duration::from_millis(400);
/// Changes of files come in crowds, and reading a folder is more work.
const FOLDER_RESTS: Duration = Duration::from_millis(1000);
/// Larger documents are not given to views: each time copies the text.
const MAX_BYTES: usize = 1024 * 1024;

/// What the views on the screen were made of.
#[derive(Default)]
pub(super) struct PluginViews {
    document: Option<Document>,
    folder: Option<Folder>,
    /// Waits for the document to rest, and for the folder.
    waits: [Option<Task<()>>; 2],
}

/// The folder's files (their generation), and the folder if the user trusts it.
type Folder = (u64, Option<PathBuf>);

#[derive(Clone, Copy, PartialEq)]
struct Document {
    buffer: Option<EntityId>,
    version: u64,
    language: &'static str,
}

impl Workspace {
    /// Follows the document and the folder while views are on the screen (called on every
    /// render: cheap when nothing changed).
    pub(super) fn sync_plugin_views(&mut self, cx: &mut Context<Self>) {
        let views = self.extension_views.0.clone();
        if !views.read(cx).on_screen() {
            return;
        }
        let document = match self.active_editor(cx) {
            Some(editor) => {
                let e = editor.read(cx);
                Document {
                    buffer: Some(e.buffer().entity_id()),
                    version: e.version(),
                    language: e.language_name(cx),
                }
            }
            None => Document {
                buffer: None,
                version: 0,
                language: "",
            },
        };
        // The first time, the views are asked because they are new.
        let before = self.plugin_views.document.replace(document);
        if let Some(before) = before.filter(|before| *before != document) {
            if before.buffer != document.buffer {
                // Rows of another document would lead to wrong places.
                views.update(cx, |views, cx| views.forget_document(cx));
            }
            self.refresh_plugin_views(ViewOf::Document, DOCUMENT_RESTS, cx);
        }
        let folder = (self.fs_generation, self.trusted_root(cx));
        let before = self.plugin_views.folder.as_ref();
        if before == Some(&folder) {
            return;
        }
        if let Some(before) = before {
            if folder.1.is_some() && before.1 != folder.1 {
                views.update(cx, |views, cx| views.trusted(cx));
            }
            self.refresh_plugin_views(ViewOf::Folder, FOLDER_RESTS, cx);
        }
        self.plugin_views.folder = Some(folder);
    }

    /// Asks for them again after a moment; planning it again replaces the plan.
    fn refresh_plugin_views(&mut self, of: ViewOf, after: Duration, cx: &mut Context<Self>) {
        let views = self.extension_views.0.downgrade();
        self.plugin_views.waits[of as usize] = Some(cx.spawn(async move |_, cx| {
            cx.background_executor().timer(after).await;
            views.update(cx, |views, cx| views.refresh(of, cx)).ok();
        }));
    }

    /// A view wants its rows.
    pub(super) fn make_plugin_view(&mut self, id: &PluginViewId, cx: &mut Context<Self>) {
        let views = self.extension_views.0.clone();
        let nothing = |words: &str, cx: &mut Context<Self>| {
            let rows = PluginRows::Nothing(words.to_owned().into());
            views.update(cx, |views, cx| views.rows_came(id, Ok(rows), cx));
        };
        let plugin = Extensions::global(cx).and_then(|s| s.read(cx).plugin(&id.plugin).cloned());
        let Some(plugin) = plugin else {
            return nothing("The plugin is not installed any more.", cx);
        };
        let trusted = self.trusted_root(cx);
        let input = match id.of {
            ViewOf::Folder => {
                if self.root(cx).is_none() {
                    return nothing("Open a folder to see what is in it.", cx);
                }
                if trusted.is_none() {
                    return nothing("This view reads the folder, which you don't trust.", cx);
                }
                None
            }
            ViewOf::Document => {
                let Some(editor) = self.active_editor(cx) else {
                    return nothing("Open a file to see what is in it.", cx);
                };
                let editor = editor.read(cx);
                let small = editor.buffer().read(cx).doc().rope.len_bytes() <= MAX_BYTES;
                let path = self.active_tab().path(cx);
                let file = path.map(|p| plugins::file_name(&p, self.root(cx).as_deref()));
                match plugins::input(editor, file, cx).filter(|_| small) {
                    Some(input) => Some(input),
                    None => return nothing("This file is too large for plugins.", cx),
                }
            }
        };
        let name = plugin.manifest.name.clone();
        let made = plugins::view_rows(plugin, id.view.to_string(), trusted, input);
        let made = cx.background_spawn(made);
        let id = id.clone();
        cx.spawn(async move |this, cx| {
            let made = made.await;
            this.update(cx, |_, cx| {
                let rows = made.map(|(rows, more, log)| {
                    for line in log {
                        Output::write(CHANNEL, &format!("[{name}] {line}"), Kind::Info, cx);
                    }
                    PluginRows::Rows { rows, more }
                });
                views.update(cx, |views, cx| views.rows_came(&id, rows, cx));
            })
            .ok();
        })
        .detach();
    }

    /// The user clicked a row of a view.
    pub(super) fn follow_plugin_click(
        &mut self,
        id: &PluginViewId,
        click: &Click,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match click {
            Click::Run(command) => {
                let run = PluginCommand {
                    plugin: id.plugin.clone(),
                    command: command.clone().into(),
                };
                self.run_plugin(&run, window, cx);
            }
            Click::Open { file: None, line } => {
                if let Some(editor) = self.active_editor(cx) {
                    let line = (*line).max(1) as usize;
                    editor.update(cx, |e, cx| e.go_to_line(line, None, window, cx));
                    self.focus_active(window, cx);
                }
            }
            Click::Open {
                file: Some(file),
                line,
            } => {
                let Some(root) = self.root(cx) else { return };
                let (file, line) = (file.clone(), *line);
                // The path is the plugin's word: it has to be in the folder, links followed.
                let found = cx.background_spawn(async move {
                    let path = Confined::new(&root)?.resolve(&file)?;
                    match path.is_file() {
                        true => Ok(path),
                        false => Err(format!("{} is not a file", plugins::one_line(&file))),
                    }
                });
                cx.spawn_in(window, async move |this, cx| {
                    let found = found.await;
                    this.update_in(cx, |this, window, cx| match found {
                        Ok(path) => this.open_path_at(&path, Some(line), window, cx),
                        Err(why) => this.notify_message(plugins::one_line(&why), cx),
                    })
                    .ok();
                })
                .detach();
            }
        }
    }
}
