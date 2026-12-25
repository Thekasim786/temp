//! The Outline under the Explorer's files: which editor it follows, opening and closing.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Context, Entity, Window};

use super::*;
use crate::outline_view::{OutlineEvent, OutlineView};

/// Whether the Outline is open; remembered in the settings.
const OPEN: &str = "outline.expanded";

static IS_OPEN: AtomicBool = AtomicBool::new(false);

pub(super) fn is_open() -> bool {
    IS_OPEN.load(Ordering::Relaxed)
}

pub(crate) fn apply_settings(settings: &settings::Settings) {
    let open = settings.other.get(OPEN).and_then(|v| v.as_bool());
    IS_OPEN.store(open.unwrap_or(false), Ordering::Relaxed);
}

pub(super) struct Outline {
    pub view: Entity<OutlineView>,
    _subscription: Subscription,
}

impl Outline {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let view = cx.new(|_| OutlineView::new());
        let _subscription = cx.subscribe_in(&view, window, Workspace::on_outline_event);
        Self {
            view,
            _subscription,
        }
    }
}

impl Workspace {
    /// Something in the window changed.
    pub(super) fn outline_follows(&mut self, cx: &mut Context<Self>) {
        let open = is_open();
        let shown = open
            && self.sidebar_visible
            && self.sidebar_view == SidebarView::Explorer
            && self.file_tree.is_some();
        // Another tab, such as a picture, has none.
        let editor = shown.then(|| self.active_editor(cx)).flatten();
        let view = self.outline.view.clone();
        view.update(cx, |view, cx| view.follow(editor, open, cx));
    }

    fn on_outline_event(
        &mut self,
        _: &Entity<OutlineView>,
        event: &OutlineEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            OutlineEvent::Toggle => self.toggle_outline(cx),
            OutlineEvent::GoTo { editor, offset } => {
                let offset = *offset;
                editor.update(cx, |e, cx| {
                    e.center_cursor = true;
                    e.select_range(offset..offset, window, cx);
                });
                let handle = editor.read(cx).focus_handle.clone();
                window.focus(&handle, cx);
            }
        }
    }

    fn toggle_outline(&mut self, cx: &mut Context<Self>) {
        let open = !is_open();
        IS_OPEN.store(open, Ordering::Relaxed);
        self.save_setting(
            move |s| {
                s.other.insert(OPEN.into(), open.into());
            },
            cx,
        );
        cx.notify();
    }

    /// Focus on Outline View: shows it, opened.
    pub(super) fn show_outline(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.file_tree.is_none() {
            return self.show_message("Open a folder first.".into(), cx);
        }
        self.show_view(SidebarView::Explorer, window, cx);
        if !is_open() {
            self.toggle_outline(cx);
        }
    }
}
