//! Peek Definition, Peek Implementation, Peek Type Definition and Peek References:
//! the places a language server finds, shown in a peek under the cursor's line
//! instead of leaving the file. Go to Definition and the like also peek when there
//! are several places.

use std::collections::{HashMap, HashSet};

use editor::{
    Editor, GoToReferences, PEEK_ROWS, PeekDefinition, PeekImplementation, PeekReferences,
    PeekTypeDefinition,
};
use gpui::{AppContext, Context, Entity, Focusable, Window};

use super::Workspace;
use crate::language_servers::{LocationKind, Target};
use crate::peek_view::{PeekEvent, PeekView, peek_files};

#[derive(Clone, Copy)]
pub(super) enum PeekKind {
    Locations(LocationKind),
    References,
}

impl PeekKind {
    /// Lowercase plural ("No references found.").
    pub(super) fn noun(self) -> &'static str {
        match self {
            PeekKind::Locations(kind) => kind.noun(),
            PeekKind::References => "references",
        }
    }

    /// Singular and plural, for counting ("1 reference", "4 references").
    fn nouns(self) -> [&'static str; 2] {
        match self {
            PeekKind::Locations(kind) => [kind.noun_one(), kind.noun()],
            PeekKind::References => ["reference", "references"],
        }
    }
}

impl Workspace {
    pub(super) fn peek_definition(
        &mut self,
        _: &PeekDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.peek(PeekKind::Locations(LocationKind::Definition), window, cx);
    }

    pub(super) fn peek_implementation(
        &mut self,
        _: &PeekImplementation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.peek(
            PeekKind::Locations(LocationKind::Implementation),
            window,
            cx,
        );
    }

    pub(super) fn peek_type_definition(
        &mut self,
        _: &PeekTypeDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.peek(
            PeekKind::Locations(LocationKind::TypeDefinition),
            window,
            cx,
        );
    }

    pub(super) fn peek_references(
        &mut self,
        _: &PeekReferences,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.peek(PeekKind::References, window, cx);
    }

    /// Asks the server for the places, then peeks at them. Where an editor cannot
    /// host a peek (a diff), the places are listed or opened as without peeking.
    fn peek(&mut self, kind: PeekKind, window: &mut Window, cx: &mut Context<Self>) {
        let Some((servers, editor)) = self.language_target(cx) else {
            return;
        };
        if !editor.read(cx).can_peek() {
            return match kind {
                PeekKind::Locations(kind) => self.go_to_locations(kind, window, cx),
                PeekKind::References => self.go_to_references(&GoToReferences, window, cx),
            };
        }
        let (buffer, head) = {
            let e = editor.read(cx);
            (e.buffer().clone(), e.primary().head)
        };
        let task = servers.update(cx, |s, cx| match kind {
            PeekKind::Locations(kind) => s.locations(&buffer, head, kind, cx),
            PeekKind::References => s.references(&buffer, head, cx),
        });
        let Some(task) = task else {
            return self.notify_message(
                format!("No language server can find {} in this file.", kind.noun()),
                cx,
            );
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| match result {
                Err(err) => this.notify_message(format!("Peek: {err}"), cx),
                Ok(targets) if targets.is_empty() => {
                    this.notify_message(format!("No {} found.", kind.noun()), cx)
                }
                Ok(targets) => this.show_peek(editor, kind, targets, None, window, cx),
            })
            .ok();
        })
        .detach();
    }

    /// Opens a peek at `targets` under `line` (the cursor's without one) in `editor`, if
    /// that is still the editor in front (the answer may come after the user moved on).
    pub(super) fn show_peek(
        &mut self,
        editor: Entity<Editor>,
        kind: PeekKind,
        targets: Vec<Target>,
        line: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_editor(cx).as_ref() != Some(&editor) {
            return;
        }
        // Open files are shown as they are in their tabs, unsaved changes included.
        let mut open = HashMap::new();
        let mut buffers = HashMap::new();
        let mut seen = HashSet::new();
        for t in &targets {
            if seen.insert(t.path.as_path())
                && let Some(e) = self.editor_for_path(&t.path, cx)
            {
                let e = e.read(cx);
                open.insert(t.path.clone(), e.rope().clone());
                buffers.insert(t.path.clone(), e.buffer().downgrade());
            }
        }
        let root = self.root(cx);
        cx.spawn_in(window, async move |this, cx| {
            let files = cx
                .background_spawn(async move { peek_files(targets, open, root.as_deref()) })
                .await;
            this.update_in(cx, |this, window, cx| {
                if this.active_editor(cx).as_ref() != Some(&editor) {
                    return;
                }
                let path = this.active_tab().path(cx).unwrap_or_default();
                let line = {
                    let e = editor.read(cx);
                    let last = e.rope().len_lines() - 1;
                    line.map_or_else(
                        || text::line_col(e.rope(), e.primary().head).0,
                        |line| line.min(last),
                    )
                };
                let view = cx.new(|cx| {
                    PeekView::new(kind.nouns(), files, buffers, (&path, line), window, cx)
                });
                if !editor.update(cx, |e, cx| {
                    e.show_peek(line, PEEK_ROWS, view.clone().into(), cx)
                }) {
                    return;
                }
                let host = editor.downgrade();
                this._peek_subscription = Some(cx.subscribe_in(
                    &view,
                    window,
                    move |this, _, event: &PeekEvent, window, cx| {
                        let Some(host) = host.upgrade() else {
                            return;
                        };
                        host.update(cx, |e, cx| e.close_peek(cx));
                        match event {
                            PeekEvent::Open(target) => this.open_target(target.clone(), window, cx),
                            PeekEvent::Close => window.focus(&host.focus_handle(cx), cx),
                        }
                    },
                ));
                window.focus(&view.focus_handle(cx), cx);
            })
            .ok();
        })
        .detach();
    }
}
