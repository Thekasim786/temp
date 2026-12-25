//! Edit with AI (Ctrl+I): opens an inline edit under the selected lines and puts an
//! accepted change into the file, as one undo step.

use editor::Editor;
use gpui::{AppContext, Context, Entity, Focusable, Window};

use super::Workspace;
use crate::actions::EditWithAi;
use crate::inline_edit_view::{Backend, InlineEdit, InlineEditEvent, Target};

impl Workspace {
    pub(super) fn edit_with_ai(
        &mut self,
        _: &EditWithAi,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(editor) = self.active_editor(cx) else {
            return;
        };
        if editor.read(cx).is_read_only(cx) || !editor.read(cx).can_peek() {
            return self.notify_message("This text cannot be edited with AI here.".into(), cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            let backend = cx.background_spawn(async { Backend::find() }).await;
            this.update_in(cx, |this, window, cx| match backend {
                Ok(backend) => this.open_inline_edit(editor, backend, window, cx),
                Err(problem) => {
                    // The panel is where Knurl Agent is set up.
                    if !this.ai_panel_visible {
                        this.toggle_ai_panel_visibility(window, cx);
                    }
                    this.notify_message(format!("Edit with AI uses Knurl Agent. {problem}"), cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn open_inline_edit(
        &mut self,
        editor: Entity<Editor>,
        backend: Backend,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The user may have gone elsewhere meanwhile.
        if self.active_editor(cx).as_ref() != Some(&editor) {
            return;
        }
        let file = self
            .active_tab()
            .path(cx)
            .and_then(|p| Some(p.file_name()?.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "Untitled".into());
        let target = {
            let e = editor.read(cx);
            let s = e.primary();
            let language = e.language_name(cx).to_owned();
            Target::new(e.rope(), (s.anchor, s.head), file, language)
        };
        let (target, last) = match target {
            Ok(target) => target,
            Err(problem) => return self.notify_message(problem, cx),
        };
        let view = cx.new(|cx| InlineEdit::new(target, backend, cx));
        let shown = editor.update(cx, |e, cx| {
            e.show_peek(last, InlineEdit::ROWS, view.clone().into(), cx)
        });
        if !shown {
            return;
        }
        let host = editor.downgrade();
        self._peek_subscription = Some(cx.subscribe_in(
            &view,
            window,
            move |this, view, event: &InlineEditEvent, window, cx| {
                let Some(host) = host.upgrade() else {
                    return;
                };
                match event {
                    InlineEditEvent::Resize(rows) => {
                        host.update(cx, |e, cx| e.resize_peek(*rows, cx));
                        return;
                    }
                    InlineEditEvent::Accept(replacement) => {
                        let done = host.update(cx, |e, cx| {
                            let edits = e.peek_line().and_then(|last| {
                                view.read(cx).target.edits(e.rope(), last, replacement)
                            });
                            let version = e.version();
                            edits.is_some_and(|edits| {
                                e.close_peek(cx);
                                e.apply_edits(&edits, version, window, cx)
                            })
                        });
                        if !done {
                            let reason = "These lines were changed meanwhile, so the answer no longer fits. Close this and start again.";
                            view.update(cx, |v, cx| v.refuse(reason, cx));
                            return;
                        }
                        this.notify_message("Changed. Undo takes it back.".into(), cx);
                    }
                    InlineEditEvent::Close => {
                        host.update(cx, |e, cx| e.close_peek(cx));
                    }
                }
                window.focus(&host.focus_handle(cx), cx);
            },
        ));
        window.focus(&view.focus_handle(cx), cx);
    }
}
