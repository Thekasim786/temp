//! Attaching a file or the editor's selection to the agent panel's next message.
//!
//! A file is picked with the Go to File list and must be inside the open folder
//! (checked off the UI thread, links resolved). A selection is taken as the editor
//! shows it, unsaved changes included, within [`MAX_SELECTION`].

use std::path::PathBuf;

use fileops::Confined;
use gpui::{AppContext, Context, Window};

use super::Workspace;
use super::refactor::QuickPurpose;
use crate::SidebarView;
use crate::actions::{
    AttachFileToAgent, AttachSelectionToAgent, NewAgentChat, NewAgentChatInCopy, ShareAgentTask,
};
use crate::agent_panel::attach::{Attachment, MAX_SELECTION, selected_lines};
use crate::quick_input::Mode;

impl Workspace {
    pub(super) fn attach_selection_to_agent(
        &mut self,
        _: &AttachSelectionToAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.active_editor(cx) else {
            self.show_message("Select text in an editor to attach it.".into(), cx);
            return;
        };
        let title = self.active_tab().title(cx);
        let root = self.root(cx);
        let e = editor.read(cx);
        let range = e.primary().range();
        if range.is_empty() {
            self.show_message("Select text in the editor to attach it.".into(), cx);
            return;
        }
        let rope = e.rope();
        let bytes = rope.char_to_byte(range.end) - rope.char_to_byte(range.start);
        if bytes > MAX_SELECTION {
            self.show_message(
                format!(
                    "The selection is too large to attach ({} KB; at most {} KB).",
                    bytes / 1024,
                    MAX_SELECTION / 1024
                ),
                cx,
            );
            return;
        }
        let attachment = Attachment::selection(
            e.doc(cx).path.clone(),
            &title,
            root.as_deref(),
            selected_lines(rope, range.start, range.end),
            e.language_name(cx),
            rope.slice(range).to_string(),
        );
        if let Some(attachment) = attachment {
            self.attach_to_agent(attachment, window, cx);
        }
    }

    pub(super) fn attach_file_to_agent(
        &mut self,
        _: &AttachFileToAgent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.root(cx).is_none() {
            self.show_message("Open a folder to attach its files.".into(), cx);
            return;
        }
        self.open_quick_input(Mode::Files, window, cx);
        // Set after opening: opening clears the purpose of the last list.
        self.quick_purpose = Some(QuickPurpose::AttachFile);
    }

    /// A file picked to attach: attached if it is a file inside the folder.
    pub(super) fn attach_picked_file(
        &mut self,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(root) = self.root(cx) else {
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let checked = cx
                .background_spawn({
                    let root = root.clone();
                    async move {
                        let resolved = Confined::new(&root)?.resolve(&path.to_string_lossy())?;
                        if !resolved.is_file() {
                            return Err(format!("{} is not a file.", path.display()));
                        }
                        Ok(path)
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| match checked {
                Ok(path) => this.attach_to_agent(Attachment::file(path, &root), window, cx),
                Err(e) => this.show_message(e, cx),
            })
            .ok();
        })
        .detach();
    }

    fn show_agent_chats(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.ai_panel_visible {
            self.toggle_ai_panel_visibility(window, cx);
        }
    }

    pub(super) fn new_agent_chat(
        &mut self,
        _: &NewAgentChat,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_agent_chats(window, cx);
        // Later: starting an agent may ask the workspace whether the folder is trusted.
        cx.defer_in(window, |this, window, cx| {
            (this.agent_panel.clone()).update(cx, |p, cx| p.new_chat(window, cx))
        });
    }

    pub(super) fn new_agent_chat_in_copy(
        &mut self,
        _: &NewAgentChatInCopy,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_agent_chats(window, cx);
        cx.defer_in(window, |this, window, cx| {
            (this.agent_panel.clone()).update(cx, |p, cx| p.new_chat_in_copy(window, cx))
        });
    }

    pub(super) fn share_agent_task(
        &mut self,
        _: &ShareAgentTask,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_agent_chats(window, cx);
        cx.defer_in(window, |this, window, cx| {
            (this.agent_panel.clone()).update(cx, |p, cx| p.share_task(window, cx))
        });
    }

    /// Shows Source Control (an agent's changes were brought in).
    pub(crate) fn show_source_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.show_view(SidebarView::SourceControl, window, cx);
    }

    /// Shows the agent panel and adds `attachment` to its next message.
    fn attach_to_agent(
        &mut self,
        attachment: Attachment,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.ai_panel_visible {
            self.ai_panel_visible = true;
            self.agent_panel.update(cx, |p, cx| p.shown(window, cx));
        }
        let added = self
            .agent_panel
            .update(cx, |p, cx| p.attach(attachment, window, cx));
        if let Err(message) = added {
            self.show_message(message, cx);
        }
        cx.notify();
    }
}
