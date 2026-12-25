//! The Keyboard Shortcuts editor (Ctrl+K Ctrl+S): every command with its shortcuts,
//! searchable, with recording of new shortcuts, removal and reset.
//!
//! Changes are written to the user's `keybindings.json` on a background thread (the file
//! keeps its comments), then the keymap is reloaded. The view rebuilds its rows only when
//! the active keymap changes.

use std::ops::Range;
use std::sync::Arc;

use gpui::{
    App, ClickEvent, Context, Entity, FocusHandle, Focusable, KeystrokeEvent, ScrollStrategy,
    SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*, px, uniform_list,
};

use crate::actions::OpenKeybindingsFile;
use crate::actions::picker::{Cancel, Confirm, PageDown, PageUp, SelectNext, SelectPrevious};
use crate::fuzzy::{self, Query};
use editor::{Editor, EditorEvent};
use keymap::{AnyCommand, COMMANDS, KeySequence, Keymap, Os, Source, context_label, user};
use ui::Row as _;
use ui::theme;

const ROW_HEIGHT: f32 = 26.;
const PAGE: usize = 10;
/// Longest chord that can be recorded, as in VS Code.
const MAX_RECORDED_STROKES: usize = 2;

struct Row {
    command: usize,
    id: SharedString,
    title: SharedString,
    keys: Option<KeySequence>,
    keys_label: SharedString,
    source: Option<Source>,
    /// Where it applies: the user's condition, or the command's usual place.
    when: SharedString,
    /// `when` is the user's own.
    own_when: bool,
    /// The command's shortcuts differ from the defaults.
    customized: bool,
}

/// A shortcut being recorded for `row`.
struct Recording {
    row: usize,
    keys: KeySequence,
    _intercept: Subscription,
}

pub struct KeybindingsEditor {
    search: Entity<Editor>,
    keymap: Arc<Keymap>,
    rows: Vec<Row>,
    /// Indices into `rows` matching the search, in display order.
    visible: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
    recording: Option<Recording>,
    /// A change is being written.
    busy: bool,
    message: Option<SharedString>,
    _subscription: Subscription,
}

impl Focusable for KeybindingsEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle.clone()
    }
}

impl KeybindingsEditor {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(Editor::single_line);
        let subscription = cx.subscribe_in(&search, window, |this, _, event, _, cx| {
            if *event == EditorEvent::Edited {
                this.filter(cx);
                this.selected = 0;
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        });
        let mut this = Self {
            search,
            keymap: Arc::default(),
            rows: Vec::new(),
            visible: Vec::new(),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            recording: None,
            busy: false,
            message: None,
            _subscription: subscription,
        };
        this.sync_keymap(cx);
        this
    }

    /// Rebuilds the rows if the active keymap changed since the last build.
    fn sync_keymap(&mut self, cx: &App) {
        let current = keymap::current(cx);
        if Arc::ptr_eq(&current, &self.keymap) && !self.rows.is_empty() {
            return;
        }
        self.keymap = current;
        self.rows = build_rows(&self.keymap);
        self.filter(cx);
        self.selected = self.selected.min(self.visible.len().saturating_sub(1));
    }

    fn filter(&mut self, cx: &App) {
        let text = self.search.read(cx).text();
        let text = text.trim();
        if text.is_empty() {
            self.visible = (0..self.rows.len()).collect();
            return;
        }
        let q = Query::new(text);
        let lower = text.to_lowercase();
        self.visible = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                fuzzy::score(&q, &r.title).is_some()
                    || r.id.to_lowercase().contains(&lower)
                    || r.keys_label.to_lowercase().contains(&lower)
                    || r.when.to_lowercase().contains(&lower)
            })
            .map(|(i, _)| i)
            .collect();
    }

    // ---------------------------------------------------------------- navigation

    fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if self.visible.is_empty() {
            return;
        }
        self.selected = index.min(self.visible.len() - 1);
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected + 1, cx);
    }

    fn select_previous(&mut self, _: &SelectPrevious, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.saturating_sub(1), cx);
    }

    fn page_down(&mut self, _: &PageDown, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected + PAGE, cx);
    }

    fn page_up(&mut self, _: &PageUp, _: &mut Window, cx: &mut Context<Self>) {
        self.select(self.selected.saturating_sub(PAGE), cx);
    }

    /// Enter on a row: record a new shortcut for it.
    fn confirm(&mut self, _: &Confirm, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(&row) = self.visible.get(self.selected) {
            self.start_recording(row, window, cx);
        }
    }

    /// Escape clears the search.
    fn cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        self.search.update(cx, |s, cx| s.set_text("", window, cx));
    }

    // ---------------------------------------------------------------- recording

    fn start_recording(&mut self, row: usize, _: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let this = cx.entity().downgrade();
        // Interceptors run before key bindings, so even Ctrl+W or Alt+F4-like shortcuts
        // are captured here instead of acting on the window.
        let intercept = cx.intercept_keystrokes(move |event: &KeystrokeEvent, window, cx| {
            let keystroke = event.keystroke.clone();
            if this
                .update(cx, |this, cx| this.record(&keystroke, window, cx))
                .is_ok()
            {
                cx.stop_propagation();
            }
        });
        self.recording = Some(Recording {
            row,
            keys: KeySequence(Vec::new()),
            _intercept: intercept,
        });
        self.message = None;
        cx.notify();
    }

    fn record(&mut self, keystroke: &gpui::Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = &mut self.recording else {
            return;
        };
        let m = &keystroke.modifiers;
        let plain = !(m.control || m.alt || m.shift || m.platform || m.function);
        match keystroke.key.as_str() {
            "enter" if plain => return self.finish_recording(window, cx),
            "escape" if plain => {
                self.recording = None;
                cx.notify();
                return;
            }
            _ => {}
        }
        if recording.keys.0.len() >= MAX_RECORDED_STROKES {
            recording.keys.0.clear();
        }
        recording.keys.push_gpui(keystroke);
        cx.notify();
    }

    fn finish_recording(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let Some(recording) = self.recording.take() else {
            return;
        };
        cx.notify();
        if recording.keys.is_empty() {
            return;
        }
        let Some(row) = self.rows.get(recording.row) else {
            return;
        };
        let id = row.id.clone();
        let new_keys = recording.keys;
        if row.keys.as_ref() == Some(&new_keys) {
            return;
        }
        let old = row.keys.clone().zip(row.source);
        let when = row.own_when.then(|| row.when.clone());
        let os = Os::current();
        self.write(cx, move || {
            if let Some((old_keys, source)) = old {
                let is_default = source != Source::User;
                user::remove_binding(&id, &old_keys, when.as_deref(), is_default, os)?;
            }
            user::add_binding(&id, &new_keys, when.as_deref(), os)
        });
    }

    // ---------------------------------------------------------------- changes

    fn remove(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(r) = self.rows.get(row) else {
            return;
        };
        let (Some(keys), Some(source)) = (r.keys.clone(), r.source) else {
            return;
        };
        let id = r.id.clone();
        let when = r.own_when.then(|| r.when.clone());
        let os = Os::current();
        self.write(cx, move || {
            user::remove_binding(&id, &keys, when.as_deref(), source != Source::User, os)
        });
    }

    fn reset(&mut self, row: usize, cx: &mut Context<Self>) {
        let Some(r) = self.rows.get(row) else {
            return;
        };
        let id = r.id.clone();
        self.write(cx, move || user::reset_command(&id));
    }

    /// Runs a file change on a background thread, then reloads the keymap.
    fn write(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce() -> anyhow::Result<()> + Send + 'static,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_spawn(async move { change().map(|()| keymap::read_user()) })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match result {
                    Ok(user) => {
                        let problems = keymap::apply(user, cx);
                        this.message = problems.first().map(|p| p.clone().into());
                        this.sync_keymap(cx);
                    }
                    Err(err) => {
                        this.message = Some(format!("Shortcut not changed: {err:#}").into());
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    // ---------------------------------------------------------------- rendering

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        range
            .filter_map(|ix| {
                let row_index = *self.visible.get(ix)?;
                let row = &self.rows[row_index];
                let id = row.id.clone();
                let selected = ix == self.selected;
                let source = match row.source {
                    Some(Source::User) => "User",
                    Some(Source::Default) => "Default",
                    Some(Source::Plugin) => "Plugin",
                    None => "",
                };
                let when = row.when.clone();
                let keys: SharedString = if row.keys.is_some() {
                    row.keys_label.clone()
                } else {
                    SharedString::default()
                };
                let has_keys = row.keys.is_some();
                let customized = row.customized;
                Some(
                    div()
                        .id(("keybinding-row", ix))
                        .group("keybinding-row")
                        .w_full()
                        .h(theme::scaled(ROW_HEIGHT))
                        .px_3()
                        .flex()
                        .items_center()
                        .gap_3()
                        .list_row(selected)
                        .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                            this.selected = ix;
                            if event.click_count() >= 2 {
                                this.start_recording(row_index, window, cx);
                            }
                            cx.notify();
                        }))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .gap_2()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .child(div().flex_none().child(row.title.clone()))
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_ellipsis()
                                        .text_size(theme::scaled(11.))
                                        .text_color(theme::muted_foreground())
                                        .child(id),
                                ),
                        )
                        .child(div().w(theme::scaled(190.)).flex_none().child(keys))
                        .child(
                            div()
                                .w(theme::scaled(150.))
                                .flex_none()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .text_ellipsis()
                                .text_color(theme::muted_foreground())
                                .child(when),
                        )
                        .child(
                            div()
                                .w(theme::scaled(110.))
                                .flex_none()
                                .text_color(theme::muted_foreground())
                                .child(source),
                        )
                        .child(
                            div()
                                .w(theme::scaled(112.))
                                .flex_none()
                                .flex()
                                .gap_1()
                                .invisible()
                                .group_hover("keybinding-row", |d| d.visible())
                                .when(selected, |d| d.visible())
                                .child(small_button(("edit-key", ix), "Change").on_click(
                                    cx.listener(move |this, _: &ClickEvent, window, cx| {
                                        cx.stop_propagation();
                                        this.start_recording(row_index, window, cx);
                                    }),
                                ))
                                .when(has_keys, |d| {
                                    d.child(
                                        ui::icon_button(
                                            ("remove-key", ix),
                                            ui::Icon::Close,
                                            "Remove Keybinding",
                                        )
                                        .on_click(
                                            cx.listener(move |this, _: &ClickEvent, _, cx| {
                                                cx.stop_propagation();
                                                this.remove(row_index, cx);
                                            }),
                                        ),
                                    )
                                })
                                .when(customized, |d| {
                                    d.child(small_button(("reset-key", ix), "↺").on_click(
                                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                                            cx.stop_propagation();
                                            this.reset(row_index, cx);
                                        }),
                                    ))
                                }),
                        )
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn render_recording(&self, recording: &Recording) -> impl IntoElement {
        let os = Os::current();
        let row = &self.rows[recording.row];
        let label = if recording.keys.is_empty() {
            "…".to_string()
        } else {
            recording.keys.label(os)
        };
        let conflicts = if recording.keys.is_empty() {
            String::new()
        } else {
            let others = self.keymap.conflicts(&recording.keys, row.command);
            match others.len() {
                0 => String::new(),
                1 => {
                    let other = self.keymap.command(others[0]).map(|c| c.title());
                    format!("Also used by: {}", other.unwrap_or_default())
                }
                n => format!("Also used by {n} other commands"),
            }
        };
        div()
            .absolute()
            .inset_0()
            .flex()
            .justify_center()
            .pt(px(80.))
            .bg(gpui::rgba(0x00000040))
            .occlude()
            .child(
                div()
                    .w(theme::scaled(460.))
                    .h_auto()
                    .p_4()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .bg(theme::quick_input_background())
                    .border_1()
                    .border_color(theme::border())
                    .rounded_md()
                    .shadow_lg()
                    .child(format!(
                        "Press the shortcut for “{}”, then Enter.",
                        row.title
                    ))
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .bg(theme::input_background())
                            .border_1()
                            .border_color(theme::focus_border())
                            .rounded_sm()
                            .text_size(theme::scaled(16.))
                            .child(label),
                    )
                    .when(!conflicts.is_empty(), |d| {
                        d.child(div().text_color(theme::muted_foreground()).child(conflicts))
                    })
                    .child(
                        div()
                            .text_size(theme::scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child("Esc cancels. Up to two keystrokes make a chord."),
                    ),
            )
    }
}

fn small_button(id: impl Into<gpui::ElementId>, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_1()
        .rounded_sm()
        .cursor_pointer()
        .hover(|d| d.bg(theme::list_hover()))
        .child(label)
}

/// One row per binding; commands without a shortcut get a single empty row.
fn build_rows(keymap: &Keymap) -> Vec<Row> {
    let os = Os::current();
    let mut rows = Vec::with_capacity(COMMANDS.len() + keymap.bindings.len());
    let own = (COMMANDS.iter().enumerate()).map(|(i, c)| (i, AnyCommand::Own(c)));
    let added = keymap.added().map(|(i, c)| (i, AnyCommand::Added(c)));
    for (index, command) in own.chain(added) {
        let id: SharedString = command.id().to_owned().into();
        let title: SharedString = command.title().into();
        let default_count = match command {
            AnyCommand::Own(command) => {
                let keys = command.default_keys(os).split('|');
                keys.filter(|k| !k.is_empty()).count()
            }
            AnyCommand::Added(_) => usize::from(keymap.is_removed(index)),
        };
        let mut defaults = 0;
        let mut user = false;
        for b in keymap.bindings_for(index) {
            match b.source {
                Source::Default => defaults += 1,
                Source::Plugin => {}
                Source::User => user = true,
            }
        }
        let customized = user || defaults != default_count;
        let start = rows.len();
        for b in keymap.bindings_for(index) {
            rows.push(Row {
                command: index,
                id: id.clone(),
                title: title.clone(),
                keys: Some(b.keys.clone()),
                keys_label: b.label.clone(),
                source: Some(b.source),
                when: match &b.when {
                    Some(when) => when.text.clone(),
                    None => context_label(command.context()).into(),
                },
                own_when: b.when.is_some(),
                customized,
            });
        }
        if rows.len() == start {
            rows.push(Row {
                command: index,
                id,
                title,
                keys: None,
                keys_label: SharedString::default(),
                source: None,
                when: SharedString::default(),
                own_when: false,
                customized,
            });
        }
    }
    rows
}

impl Render for KeybindingsEditor {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_keymap(cx);
        let count = self.visible.len();
        let notes: Vec<SharedString> = self
            .keymap
            .errors
            .iter()
            .chain(self.keymap.notes.iter())
            .map(|n| SharedString::from(n.clone()))
            .collect();
        let header = |label: &'static str, width: Option<f32>| {
            div()
                .when_some(width, |d, w| d.w(theme::scaled(w)).flex_none())
                .when(width.is_none(), |d| d.flex_1())
                .child(label)
        };

        div()
            .key_context("QuickInput")
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::confirm))
            .on_action(cx.listener(Self::cancel))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::background())
            .child(
                div()
                    .flex_none()
                    .p_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .h(theme::scaled(26.))
                            .px_1()
                            .relative()
                            .child(self.search.clone()),
                    )
                    .child(div().text_color(theme::muted_foreground()).child(format!(
                        "{count} result{}",
                        if count == 1 { "" } else { "s" }
                    )))
                    .child(
                        ui::button("open-keybindings-json", "Open keybindings.json", false)
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(OpenKeybindingsFile), cx)
                            }),
                    ),
            )
            .when_some(self.message.clone(), |d, m| {
                d.child(div().px_3().pb_2().text_color(theme::foreground()).child(m))
            })
            .children(notes.into_iter().map(|n| {
                div()
                    .px_3()
                    .pb_1()
                    .text_size(theme::scaled(12.))
                    .text_color(theme::muted_foreground())
                    .child(n)
            }))
            .child(
                div()
                    .flex_none()
                    .h(theme::scaled(ROW_HEIGHT))
                    // Above the words of the rows, which are inset.
                    .px(theme::scaled(12. + ui::LIST_INSET))
                    .flex()
                    .items_center()
                    .gap_3()
                    .border_b_1()
                    .border_color(theme::border())
                    .text_size(theme::scaled(12.))
                    .text_color(theme::muted_foreground())
                    .child(header("Command", None))
                    .child(header("Keybinding", Some(190.)))
                    .child(header("When", Some(150.)))
                    .child(header("Source", Some(110.)))
                    .child(header("", Some(112.))),
            )
            .child(
                ui::inset(uniform_list(
                    "keybinding-rows",
                    count,
                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                ))
                .track_scroll(&self.scroll)
                .flex_1(),
            )
            .when_some(self.recording.as_ref(), |d, r| {
                d.child(self.render_recording(r))
            })
    }
}
