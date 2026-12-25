//! Auto Save (`files.autoSave`): files with unsaved changes are saved after a moment, or
//! when the editor or the window loses the focus. The writing itself is
//! [`Editor::auto_save`]'s, off the UI thread.

use std::collections::HashSet;
use std::sync::PoisonError;
use std::time::Instant;

use editor::Editor;
use gpui::{Context, Entity, Window};
use settings::AutoSave;

use super::Workspace;
use super::session::{RULES, rules};
use crate::actions::ToggleAutoSave;

impl Workspace {
    /// A text changed.
    pub(super) fn text_edited(&mut self, cx: &mut Context<Self>) {
        let now = Instant::now();
        self.session.edited = Some(now);
        let AutoSave::AfterDelay(delay) = rules().auto_save else {
            return;
        };
        self.session.auto_save_at = Some(now + delay);
        if self.session.auto_saving.is_some() {
            return;
        }
        // One timer for any number of changes: it goes on until no change is too new.
        self.session.auto_saving = Some(cx.spawn(async move |this, cx| {
            loop {
                let left = this.update(cx, |this, cx| {
                    let at = this.session.auto_save_at.unwrap_or_else(Instant::now);
                    let left = at.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        this.session.auto_saving = None;
                        // It may have been turned off meanwhile.
                        if matches!(rules().auto_save, AutoSave::AfterDelay(_)) {
                            this.auto_save_all(false, cx);
                        }
                    }
                    left
                });
                match left {
                    Ok(left) if !left.is_zero() => cx.background_executor().timer(left).await,
                    _ => return,
                }
            }
        }));
    }

    /// The window lost the focus.
    pub(super) fn window_left(&mut self, cx: &mut Context<Self>) {
        if matches!(
            rules().auto_save,
            AutoSave::OnFocusChange | AutoSave::OnWindowChange
        ) {
            self.auto_save_all(true, cx);
        }
    }

    /// `editor` lost the focus.
    pub(super) fn editor_left(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        if rules().auto_save == AutoSave::OnFocusChange {
            editor.update(cx, |e, cx| e.auto_save(true, cx));
        }
    }

    fn auto_save_all(&mut self, tidy: bool, cx: &mut Context<Self>) {
        let mut seen = HashSet::new();
        let editors: Vec<Entity<Editor>> = self
            .all_tabs()
            .filter(|t| t.dirty(cx) && t.buffer_id(cx).is_some_and(|b| seen.insert(b)))
            .filter_map(|t| t.doc_editor().cloned())
            .collect();
        for editor in editors {
            editor.update(cx, |e, cx| e.auto_save(tidy, cx));
        }
    }

    pub(super) fn toggle_auto_save(
        &mut self,
        _: &ToggleAutoSave,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let on = rules().auto_save == AutoSave::Off;
        self.save_setting(move |s| s.set_auto_save(on), cx);
        let mut new = rules();
        new.auto_save = match on {
            true => AutoSave::AfterDelay(settings::DEFAULT_AUTO_SAVE_DELAY),
            false => AutoSave::Off,
        };
        *RULES.write().unwrap_or_else(PoisonError::into_inner) = new;
        let message = match on {
            true => "Auto Save is on: files are saved a moment after you stop typing.",
            false => "Auto Save is off.",
        };
        self.show_message(message.into(), cx);
        if on {
            self.auto_save_all(false, cx);
        }
    }
}
