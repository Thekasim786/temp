//! The find bar: floats over the top right of the editor, so opening it moves no text.
//! Replace is folded away until asked for.

use gpui::{ClickEvent, Context, Entity, div, prelude::*, relative};
use ui::theme::{self, scaled};
use ui::{Icon, chevron, icon_button, plain_icon_button};

use super::*;
use crate::command_tooltip;

/// Clear of the scrollbar.
const RIGHT: f32 = 18.;

impl Workspace {
    pub(super) fn render_find_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let total = self.find.matches.len();
        let query_empty = self.find.query.read(cx).rope().len_chars() == 0;
        let count = match (total, self.current_match(cx)) {
            (0, _) if !query_empty => "No results".to_string(),
            (0, _) => String::new(),
            (n, Some(i)) => format!("{} of {n}", i + 1),
            (n, None) => format!("{n} found"),
        };
        let options = self.find.options;
        let in_selection = self
            .active_editor(cx)
            .is_some_and(|e| e.read(cx).find_scope.is_some());
        let replacing = self.find.replacing;

        div()
            .key_context("FindBar")
            .occlude()
            .absolute()
            .top_0()
            .right(scaled(RIGHT))
            .max_w(relative(0.95))
            .flex()
            .p_1()
            .gap_1()
            .rounded_b_md()
            .border_1()
            .border_color(theme::suggest_border())
            .bg(theme::suggest_background())
            .text_color(theme::suggest_foreground())
            .shadow_md()
            .child(
                div()
                    .id("toggle-replace")
                    .flex_none()
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|d| d.bg(theme::list_hover()))
                    .tooltip(|_, cx| ui::tooltip("Toggle Replace", cx))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.find.replacing = !this.find.replacing;
                        cx.notify();
                    }))
                    .child(chevron(replacing)),
            )
            .child(
                div()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(scaled(2.))
                            .child(input("FindInput", "Find", &self.find.query, cx))
                            .child(
                                toggle(
                                    "case",
                                    "Aa",
                                    command_tooltip("Match Case", "toggleFindCaseSensitive"),
                                    options.case_sensitive,
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| {
                                        this.toggle_case_sensitive(&ToggleCaseSensitive, window, cx)
                                    },
                                )),
                            )
                            .child(
                                toggle(
                                    "whole-word",
                                    "ab",
                                    command_tooltip("Match Whole Word", "toggleFindWholeWord"),
                                    options.whole_word,
                                )
                                .underline()
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| {
                                        this.toggle_whole_word(&ToggleWholeWord, window, cx)
                                    },
                                )),
                            )
                            .child(
                                toggle(
                                    "regex",
                                    ".*",
                                    command_tooltip("Use Regular Expression", "toggleFindRegex"),
                                    self.find.regex,
                                )
                                .on_click(cx.listener(
                                    |this, _: &ClickEvent, window, cx| {
                                        this.toggle_regex(&ToggleRegex, window, cx)
                                    },
                                )),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .w(scaled(72.))
                                    .px_1()
                                    .overflow_hidden()
                                    .whitespace_nowrap()
                                    .text_size(scaled(12.))
                                    .when(total == 0 && !query_empty, |d| {
                                        d.text_color(theme::error_foreground())
                                    })
                                    .child(count),
                            )
                            .child(
                                plain_icon_button("prev", Icon::ArrowUp)
                                    .tooltip(command_tooltip(
                                        "Previous Match",
                                        "editor.action.previousMatchFindAction",
                                    ))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.find_previous(&FindPrevious, window, cx)
                                    })),
                            )
                            .child(
                                plain_icon_button("next", Icon::ArrowDown)
                                    .tooltip(command_tooltip(
                                        "Next Match",
                                        "editor.action.nextMatchFindAction",
                                    ))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.find_next(&FindNext, window, cx)
                                    })),
                            )
                            .child(
                                plain_icon_button("in-selection", Icon::Selection)
                                    .tooltip(command_tooltip(
                                        "Find in Selection",
                                        "toggleFindInSelection",
                                    ))
                                    .when(in_selection, |d| d.bg(theme::toggle_active()))
                                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                        this.toggle_find_in_selection(
                                            &ToggleFindInSelection,
                                            window,
                                            cx,
                                        )
                                    })),
                            )
                            .child(icon_button("close-find", Icon::Close, "Close").on_click(
                                cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.close_find(&CloseFind, window, cx)
                                }),
                            )),
                    )
                    .when_some(self.find.error.clone(), |d, error| {
                        d.child(
                            div()
                                .max_w(scaled(440.))
                                .px_2()
                                .py_1()
                                .rounded_sm()
                                .text_size(scaled(12.))
                                .bg(theme::diff_removed())
                                .text_color(theme::foreground())
                                .child(error),
                        )
                    })
                    .when(replacing, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap(scaled(2.))
                                .child(input("ReplaceInput", "Replace", &self.find.replacement, cx))
                                .child(
                                    plain_icon_button("replace", Icon::Replace)
                                        .tooltip(command_tooltip(
                                            "Replace",
                                            "editor.action.replaceOne",
                                        ))
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.replace_next(&ReplaceNext, window, cx)
                                            },
                                        )),
                                )
                                .child(
                                    plain_icon_button("replace-all", Icon::ReplaceAll)
                                        .tooltip(command_tooltip(
                                            "Replace All",
                                            "editor.action.replaceAll",
                                        ))
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.replace_all(&ReplaceAll, window, cx)
                                            },
                                        )),
                                ),
                        )
                    }),
            )
    }
}

/// A text box with a hint while it is empty.
fn input(
    context: &'static str,
    hint: &'static str,
    editor: &Entity<Editor>,
    cx: &App,
) -> gpui::Div {
    let empty = editor.read(cx).rope().len_chars() == 0;
    div()
        .key_context(context)
        .relative()
        .w(scaled(220.))
        .min_w(scaled(60.))
        .h(scaled(24.))
        .child(editor.clone())
        .when(empty, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left(scaled(7.))
                    .h_full()
                    .flex()
                    .items_center()
                    .text_color(theme::muted_foreground())
                    .child(hint),
            )
        })
}

fn toggle(
    id: &'static str,
    label: &'static str,
    tip: impl Fn(&mut Window, &mut App) -> gpui::AnyView + 'static,
    on: bool,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .size(scaled(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .cursor_pointer()
        .text_size(scaled(12.))
        .when(on, |d| d.bg(theme::toggle_active()))
        .hover(|d| d.bg(theme::list_hover()))
        .tooltip(tip)
        .child(label)
}
