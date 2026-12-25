//! What the window tells the `when` conditions of the user's shortcuts.

use gpui::{App, KeyContext};

use super::{TabKind, Workspace};
use crate::activity_bar::SidebarView;
use crate::debugger::SessionState;
use crate::panel_tabs::PanelView;

impl Workspace {
    /// The window's key context. Facts are worked out only for the conditions in use:
    /// with none, this is the window's name and whether it is debugging.
    pub(super) fn key_context(&self, debugging: Option<SessionState>, cx: &App) -> KeyContext {
        let mut context = KeyContext::default();
        context.add("Workspace");
        if debugging.is_some() {
            context.add("debugging");
        }
        let keymap = keymap::current(cx);
        let facts = &keymap.conditions;
        if facts.is_empty() {
            return context;
        }
        let to = &mut context;

        facts.set_flag(to, "sideBarVisible", || self.sidebar_visible);
        facts.set_flag(to, "panelVisible", || self.panel_visible);
        facts.set_flag(to, "auxiliaryBarVisible", || self.ai_panel_visible);
        facts.set_flag(to, "findWidgetVisible", || self.find.visible);
        facts.set_flag(to, "inZenMode", || self.zen.is_some());
        facts.set_flag(to, "multipleEditorGroups", || self.groups.len() > 1);
        facts.set_flag(to, "terminalIsOpen", || self.terminal_panel.is_some());
        facts.set(to, "activeViewlet", || {
            self.sidebar_visible.then_some(match self.sidebar_view {
                SidebarView::Explorer => "workbench.view.explorer",
                SidebarView::Search => "workbench.view.search",
                SidebarView::SourceControl => "workbench.view.scm",
                SidebarView::Debug => "workbench.view.debug",
                SidebarView::Extensions => "workbench.view.extensions",
                SidebarView::ExtensionViews => "workbench.view.extension",
            })
        });
        facts.set(to, "activePanel", || {
            self.panel_visible.then_some(match self.panel_view {
                PanelView::Problems => "workbench.panel.markers",
                PanelView::Output => "workbench.panel.output",
                PanelView::DebugConsole => "workbench.panel.repl",
                PanelView::Terminal => "terminal",
                PanelView::Processes => "workbench.panel.processes",
            })
        });
        facts.set(to, "debugState", || {
            Some(match debugging {
                None => "inactive",
                Some(SessionState::Starting) => "initializing",
                Some(SessionState::Running) => "running",
                Some(SessionState::Stopped) => "stopped",
            })
        });
        let has_folder = self.file_tree.is_some();
        facts.set(to, "workbenchState", || {
            Some(if has_folder { "folder" } else { "empty" })
        });
        facts.set(to, "workspaceFolderCount", || {
            Some(if has_folder { "1" } else { "0" })
        });

        let tab = self.active_tab();
        facts.set_flag(to, "editorIsOpen", || {
            !matches!(tab.kind, TabKind::Welcome(_))
        });
        facts.set_flag(to, "activeEditorIsDirty", || tab.dirty(cx));
        // The file, by its parts.
        facts.set(to, "resourcePath", || {
            Some(tab.path(cx)?.to_string_lossy().into_owned())
        });
        facts.set(to, "resourceDirname", || {
            Some(tab.path(cx)?.parent()?.to_string_lossy().into_owned())
        });
        facts.set(to, "resourceFilename", || {
            Some(tab.path(cx)?.file_name()?.to_string_lossy().into_owned())
        });
        facts.set(to, "resourceExtname", || {
            let path = tab.path(cx)?;
            Some(format!(".{}", path.extension()?.to_string_lossy()))
        });

        let editor = self.active_editor(cx);
        let Some(editor) = editor.as_ref().map(|e| e.read(cx)) else {
            return context;
        };
        facts.set(to, "resourceScheme", || {
            let saved = tab.path(cx).is_some();
            Some(if saved { "file" } else { "untitled" })
        });
        for key in ["resourceLangId", "editorLangId"] {
            facts.set(to, key, || {
                let language = editor.buffer().read(cx).language_name();
                Some(lsp::registry::language_id(language).unwrap_or("plaintext"))
            });
        }
        facts.set_flag(to, "editorHasSelection", || !editor.primary().is_empty());
        facts.set_flag(to, "editorReadonly", || editor.is_read_only(cx));
        facts.set_flag(to, "suggestWidgetVisible", || editor.shows_suggestions());
        facts.set_flag(to, "parameterHintsVisible", || {
            editor.shows_parameter_hints()
        });
        context
    }
}
