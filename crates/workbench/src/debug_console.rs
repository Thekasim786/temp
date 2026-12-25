//! The DEBUG CONSOLE panel view: the debugged program's output and the debugger's
//! messages, and a line to evaluate expressions in the paused program.

use std::collections::VecDeque;

use editor::{Editor, EditorEvent};
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, FollowMode,
    ListAlignment, ListState, Pixels, Subscription, Window, actions, div, list, prelude::*, px,
};
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use crate::debugger::{ConsoleKind, ConsoleShown, Debugger};
use crate::panel_tabs::{PanelView, SwitchView, view_tabs};

actions!(debug_console, [Evaluate, HistoryPrevious, HistoryNext]);

const ROW_HEIGHT: f32 = 18.0;
/// Expressions remembered for Up and Down.
const MAX_HISTORY: usize = 100;

pub enum DebugConsoleEvent {
    Hide,
}

pub struct DebugConsole {
    input: Entity<Editor>,
    /// The lines, wrapped: only those in sight are laid out. Follows new output unless
    /// scrolled up.
    list: ListState,
    focus_handle: FocusHandle,
    /// What `list` has of the console, and the zoom (as the size of a rem) it was
    /// measured at.
    shown: ConsoleShown,
    zoom: Pixels,
    history: VecDeque<String>,
    /// Where Up/Down is in `history` (None: the line being typed).
    history_at: Option<usize>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<DebugConsoleEvent> for DebugConsole {}
impl EventEmitter<SwitchView> for DebugConsole {}

impl Focusable for DebugConsole {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle.clone()
    }
}

impl DebugConsole {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let input = cx.new(Editor::single_line);
        let mut subscriptions = vec![cx.subscribe(&input, |this, _, event: &EditorEvent, _| {
            if *event == EditorEvent::Edited {
                this.history_at = None;
            }
        })];
        if let Some(d) = Debugger::global(cx) {
            subscriptions.push(cx.observe(&d, |_, _, cx| cx.notify()));
        }
        let list = ListState::new(0, ListAlignment::Top, px(200.));
        list.set_follow_mode(FollowMode::Tail);
        Self {
            input,
            list,
            focus_handle: cx.focus_handle(),
            shown: ConsoleShown::default(),
            zoom: px(0.),
            history: VecDeque::new(),
            history_at: None,
            _subscriptions: subscriptions,
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.input
            .read(cx)
            .focus_handle
            .contains_focused(window, cx)
            || self.focus_handle.contains_focused(window, cx)
    }

    fn evaluate(&mut self, _: &Evaluate, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).text();
        if text.trim().is_empty() {
            return;
        }
        if self.history.back() != Some(&text) {
            if self.history.len() == MAX_HISTORY {
                self.history.pop_front();
            }
            self.history.push_back(text.clone());
        }
        self.history_at = None;
        self.input.update(cx, |e, cx| e.set_text("", window, cx));
        // Its answer is wanted in sight.
        self.list.set_follow_mode(FollowMode::Tail);
        if let Some(d) = Debugger::global(cx) {
            d.update(cx, |d, cx| d.evaluate(text, cx));
        }
    }

    fn history_step(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.is_empty() {
            return;
        }
        let last = self.history.len() - 1;
        self.history_at = match (self.history_at, back) {
            (None, true) => Some(last),
            (None, false) => return,
            (Some(0), true) => Some(0),
            (Some(i), true) => Some(i - 1),
            (Some(i), false) if i >= last => None,
            (Some(i), false) => Some(i + 1),
        };
        let text = self
            .history_at
            .and_then(|i| self.history.get(i).cloned())
            .unwrap_or_default();
        self.input.update(cx, |e, cx| e.set_text(&text, window, cx));
    }

    fn render_line(ix: usize, cx: &App) -> gpui::AnyElement {
        let line = Debugger::global(cx).and_then(|d| d.read(cx).console.line(ix));
        let Some(line) = line else {
            return gpui::Empty.into_any_element();
        };
        let color = match line.kind {
            ConsoleKind::Output => theme::foreground(),
            ConsoleKind::Error => theme::console_error(),
            ConsoleKind::Warning => theme::console_warning(),
            ConsoleKind::Info => theme::console_info(),
            ConsoleKind::Input => theme::muted_foreground(),
            ConsoleKind::Result => theme::foreground(),
        };
        div()
            .w_full()
            .min_h(scaled(ROW_HEIGHT))
            .line_height(scaled(ROW_HEIGHT))
            .px_2()
            .text_color(color)
            .child(line.text)
            .into_any_element()
    }

    /// Brings the list up to date with the console; returns how many lines there are and
    /// whether a program is being debugged.
    fn sync(&mut self, window: &Window, cx: &App) -> (usize, bool) {
        if self.zoom != window.rem_size() {
            self.zoom = window.rem_size();
            self.list.remeasure();
        }
        let Some(d) = Debugger::global(cx) else {
            return (0, false);
        };
        let d = d.read(cx);
        if let Some(change) = d.console.changes(&mut self.shown) {
            self.list.splice(0..change.gone, 0);
            self.list.splice(change.old, change.new);
        }
        (d.console.len(), d.is_debugging())
    }
}

impl Render for DebugConsole {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (count, debugging) = self.sync(window, cx);
        div()
            .key_context("DebugConsole")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel_background())
            .font_family(theme::UI_FONT_FAMILY)
            .child(
                div()
                    .flex_none()
                    .h(scaled(35.))
                    .pl_4()
                    .pr_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(view_tabs(PanelView::DebugConsole, cx))
                    .child(div().flex_1())
                    .child(
                        icon_button("console-clear", Icon::Trash, "Clear Console").on_click(
                            cx.listener(|_, _: &ClickEvent, _, cx| {
                                if let Some(d) = Debugger::global(cx) {
                                    d.update(cx, |d, cx| {
                                        d.console.clear();
                                        cx.notify();
                                    });
                                }
                            }),
                        ),
                    )
                    .child(
                        icon_button("console-hide", Icon::Close, "Hide Panel").on_click(
                            cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(DebugConsoleEvent::Hide)
                            }),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .font_family(theme::FONT_FAMILY)
                    .text_size(scaled(13.))
                    .child(if count == 0 {
                        div()
                            .px_2()
                            .text_color(theme::muted_foreground())
                            .font_family(theme::UI_FONT_FAMILY)
                            .text_size(scaled(12.))
                            .child("Output of debug sessions shows here. Start one with F5.")
                            .into_any_element()
                    } else {
                        list(self.list.clone(), |ix, _, cx| Self::render_line(ix, cx))
                            .size_full()
                            .into_any_element()
                    }),
            )
            .child(
                div()
                    .key_context("DebugConsoleInput")
                    .on_action(cx.listener(Self::evaluate))
                    .on_action(cx.listener(|this, _: &HistoryPrevious, window, cx| {
                        this.history_step(true, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &HistoryNext, window, cx| {
                        this.history_step(false, window, cx)
                    }))
                    .flex_none()
                    .h(scaled(26.))
                    .mx_2()
                    .mb_1()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        div()
                            .flex_none()
                            .pl_1()
                            .text_color(theme::console_info())
                            .child("›"),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .h_full()
                            .when(!debugging, |d| d.opacity(0.6))
                            .child(self.input.clone()),
                    ),
            )
    }
}
