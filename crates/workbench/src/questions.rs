//! The questions the editor asks before it goes on: "Discard changes?", "Trust this
//! folder?". Drawn by us instead of the system, for the look of the theme and for one rule
//! on all systems: the highlighted button is what Enter and Space press.
//!
//! One question is open at a time and has the keyboard and the mouse to itself; others
//! wait their turn.

use std::collections::VecDeque;

use futures::channel::oneshot;
use gpui::{
    App, Context, Entity, FocusHandle, Focusable, FontWeight, Global, KeyDownEvent, PromptButton,
    PromptLevel, Role, SharedString, Window, black, deferred, div, prelude::*, svg,
};
use ui::Icon;
use ui::theme::{self, scaled};

/// Most questions open and waiting. More are answered as if they had been closed.
const MAX_WAITING: usize = 20;

/// Above menus and hovers, which are drawn over the rest too.
pub(crate) const PRIORITY: usize = 100;

struct Question {
    level: PromptLevel,
    title: SharedString,
    detail: Option<SharedString>,
    choice: Choice,
    answer: oneshot::Sender<usize>,
}

/// The buttons of a question and which one is highlighted.
struct Choice {
    buttons: Vec<PromptButton>,
    selected: usize,
}

#[derive(Debug, PartialEq)]
enum Step {
    /// The button with this index was pressed.
    Answer(usize),
    /// The highlight moved.
    Moved,
    Nothing,
}

impl Choice {
    fn key(&mut self, key: &str, shift: bool, held: bool) -> Step {
        let count = self.buttons.len();
        match key {
            // A key still down from before the question is not an answer to it.
            "enter" | "space" | "escape" if held => Step::Nothing,
            "enter" | "space" => Step::Answer(self.selected),
            "escape" => (self.buttons.iter())
                .position(PromptButton::is_cancel)
                .map_or(Step::Nothing, Step::Answer),
            "tab" if shift => self.select((self.selected + count - 1) % count),
            "tab" => self.select((self.selected + 1) % count),
            "left" | "up" => self.select(self.selected.saturating_sub(1)),
            "right" | "down" => self.select((self.selected + 1).min(count - 1)),
            _ => Step::Nothing,
        }
    }

    fn select(&mut self, index: usize) -> Step {
        self.selected = index;
        Step::Moved
    }
}

pub(crate) struct Questions {
    /// The first is on the screen.
    waiting: VecDeque<Question>,
    focus: FocusHandle,
    /// Where the keyboard goes back to.
    before: Option<FocusHandle>,
}

struct GlobalQuestions(Entity<Questions>);
impl Global for GlobalQuestions {}

/// Asks `title`, with the first button highlighted. Gives the index of the button pressed,
/// or an error if there will be no answer. Esc presses the "Cancel" button.
pub(crate) fn ask<T: Clone + Into<PromptButton>>(
    level: PromptLevel,
    title: &str,
    detail: Option<&str>,
    buttons: &[T],
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<usize> {
    let buttons = buttons.iter().cloned().map(Into::into).collect();
    ask_with(level, title, detail, buttons, 0, window, cx)
}

/// [`ask`] with the button at `selected` highlighted.
pub(crate) fn ask_with(
    level: PromptLevel,
    title: &str,
    detail: Option<&str>,
    buttons: Vec<PromptButton>,
    selected: usize,
    window: &mut Window,
    cx: &mut App,
) -> oneshot::Receiver<usize> {
    let (answer, receiver) = oneshot::channel();
    debug_assert!(selected < buttons.len());
    let Some(questions) = cx.try_global::<GlobalQuestions>().map(|q| q.0.clone()) else {
        return receiver;
    };
    let question = Question {
        level,
        title: title.to_owned().into(),
        detail: detail.map(|d| d.to_owned().into()),
        choice: Choice { buttons, selected },
        answer,
    };
    questions.update(cx, |this, cx| this.add(question, window, cx));
    receiver
}

impl Questions {
    /// Call once for the window, and draw it over everything else.
    pub fn init(cx: &mut App) -> Entity<Self> {
        let questions = cx.new(|cx| Self {
            waiting: VecDeque::new(),
            focus: cx.focus_handle(),
            before: None,
        });
        cx.set_global(GlobalQuestions(questions.clone()));
        questions
    }

    pub fn is_open(&self) -> bool {
        !self.waiting.is_empty()
    }

    fn add(&mut self, question: Question, window: &mut Window, cx: &mut Context<Self>) {
        if question.choice.buttons.is_empty() || self.waiting.len() >= MAX_WAITING {
            return;
        }
        if self.waiting.is_empty() {
            self.before = window.focused(cx);
            window.focus(&self.focus, cx);
        }
        self.waiting.push_back(question);
        cx.notify();
    }

    fn answer(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(question) = self.waiting.pop_front() {
            // Fails if whoever asked is gone.
            question.answer.send(index).ok();
        }
        // Nobody waits for these any more.
        self.waiting.retain(|q| !q.answer.is_canceled());
        if self.waiting.is_empty()
            && let Some(before) = self.before.take()
        {
            window.focus(&before, cx);
        }
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let keys = &event.keystroke;
        let held = keys.modifiers;
        if held.control || held.alt || held.platform {
            return;
        }
        let Some(question) = self.waiting.front_mut() else {
            return;
        };
        match (question.choice).key(&keys.key, held.shift, event.is_held) {
            Step::Answer(index) => self.answer(index, window, cx),
            Step::Moved => cx.notify(),
            Step::Nothing => {}
        }
    }
}

impl Focusable for Questions {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Questions {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.waiting.is_empty() {
            return div().into_any_element();
        }
        if !self.focus.is_focused(window) {
            // Something behind the question took the keyboard, for example a file that was
            // just opened. Keys must not go where nobody sees them; it gets them afterwards.
            if let Some(taker) = window.focused(cx) {
                self.before = Some(taker);
            }
            let focus = self.focus.clone();
            window.defer(cx, move |window, cx| window.focus(&focus, cx));
        }
        let question = &self.waiting[0];
        let (icon, color) = match question.level {
            PromptLevel::Info => (Icon::Info, theme::info_foreground()),
            PromptLevel::Warning => (Icon::Warning, theme::warning_foreground()),
            PromptLevel::Critical => (Icon::Error, theme::error_foreground()),
        };
        let selected = question.choice.selected;
        let buttons = question.choice.buttons.iter().enumerate().map(|(i, b)| {
            ui::button(("answer", i), b.label().clone(), i == selected)
                .role(Role::Button)
                .aria_label(b.label().clone())
                .aria_selected(i == selected)
                .on_click(cx.listener(move |this, _, window, cx| this.answer(i, window, cx)))
        });
        let card = div()
            .id("question")
            .role(Role::AlertDialog)
            .aria_label(question.title.clone())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key_down))
            .w(scaled(480.))
            .max_w_full()
            .max_h_full()
            .flex()
            .flex_col()
            .gap(scaled(18.))
            .p(scaled(20.))
            .bg(theme::menu_background())
            .text_color(theme::menu_foreground())
            .border_1()
            .border_color(theme::border())
            .rounded_lg()
            .shadow_lg()
            .child(
                div()
                    .min_h_0()
                    .flex()
                    .gap(scaled(14.))
                    .child(
                        svg()
                            .flex_none()
                            .size(scaled(24.))
                            .path(icon.path())
                            .text_color(color),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(scaled(8.))
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(scaled(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(question.title.clone()),
                            )
                            .children(question.detail.clone().map(|detail| {
                                div()
                                    .id("question-detail")
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .line_height(scaled(19.))
                                    .child(detail)
                            })),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .flex_wrap()
                    .justify_end()
                    .gap_2()
                    .children(buttons),
            );
        deferred(
            div()
                .absolute()
                .inset_0()
                .occlude()
                .p(scaled(24.))
                .flex()
                .items_center()
                .justify_center()
                .bg(black().opacity(0.35))
                .font_family(theme::UI_FONT_FAMILY)
                .text_size(scaled(theme::UI_FONT_SIZE))
                .child(card),
        )
        .with_priority(PRIORITY)
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(buttons: &[&str], selected: usize) -> Choice {
        Choice {
            buttons: buttons.iter().map(|b| PromptButton::from(*b)).collect(),
            selected,
        }
    }

    #[test]
    fn enter_and_space_press_the_highlighted_button() {
        let mut c = choice(&["Delete", "Cancel"], 1);
        assert_eq!(c.key("enter", false, false), Step::Answer(1));
        assert_eq!(c.key("left", false, false), Step::Moved);
        assert_eq!(c.key("space", false, false), Step::Answer(0));
    }

    #[test]
    fn a_key_held_from_before_is_not_an_answer() {
        let mut c = choice(&["Delete", "Cancel"], 0);
        for key in ["enter", "space", "escape"] {
            assert_eq!(c.key(key, false, true), Step::Nothing);
        }
    }

    #[test]
    fn escape_presses_cancel_wherever_it_is_and_nothing_else() {
        assert_eq!(
            choice(&["Move", "Always", "Cancel"], 0).key("escape", false, false),
            Step::Answer(2)
        );
        assert_eq!(
            choice(&["One", "Two"], 0).key("escape", false, false),
            Step::Nothing
        );
    }

    #[test]
    fn tab_goes_round_and_arrows_stop_at_the_ends() {
        let mut c = choice(&["A", "B", "Cancel"], 0);
        c.key("left", false, false);
        assert_eq!(c.selected, 0);
        c.key("tab", true, false);
        assert_eq!(c.selected, 2);
        c.key("right", false, false);
        assert_eq!(c.selected, 2);
        c.key("tab", false, false);
        assert_eq!(c.selected, 0);
    }

    #[test]
    fn letters_answer_nothing() {
        let mut c = choice(&["Trust Folder", "Not Now"], 1);
        assert_eq!(c.key("t", false, false), Step::Nothing);
        assert_eq!(c.selected, 1);
    }
}
