//! Drawing what surrounds the message box and what only Claude Code has: its sign-in
//! card, its questions, the list of models, and the list of slash commands.

use claude_code::auth::Account;

use super::question::Questions;
use super::render::{button, field, icon, muted};
use super::*;
use gpui::{ClickEvent, IntoElement, ParentElement, Styled, div, prelude::*};
use ui::Icon;
use ui::theme::{self, scaled};

/// Height the lists above the message box grow to before they scroll.
const MENU_HEIGHT: f32 = 410.;

/// A list floating above the message box.
fn menu(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .max_h(scaled(MENU_HEIGHT))
        .overflow_y_scroll()
        .py_1()
        .rounded_md()
        .border_1()
        .border_color(theme::border())
        .bg(theme::input_background())
}

/// A small choice in a row of them.
fn pill(id: impl Into<gpui::ElementId>, current: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .px_2()
        .rounded_sm()
        .border_1()
        .cursor_pointer()
        .text_size(scaled(12.))
        .when(current, |d| {
            d.border_color(theme::focus_border())
                .bg(theme::toggle_active())
        })
        .when(!current, |d| {
            d.border_color(theme::border())
                .text_color(theme::muted_foreground())
                .hover(|d| d.bg(theme::list_hover()))
        })
}

impl AgentPanel {
    /// Signing in to Claude Code. `message` says why.
    pub(super) fn render_sign_in(
        &self,
        message: &SharedString,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let card = self.session.as_ref()?.claude.sign_in.as_ref()?;
        let page = card.page.clone();
        let mut body = div()
            .mx_3()
            .my_2()
            .p_3()
            .flex()
            .flex_col()
            .gap_2()
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .child(
                div()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child("Sign in to Claude Code"),
            )
            .when(!message.is_empty(), |d| d.child(muted(message.clone())));
        if !card.busy {
            body = body
                .child(
                    button("claude-sign-in", "Sign In with Claude", true).on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.begin_sign_in(Account::Subscription, window, cx)
                        },
                    )),
                )
                .child(
                    button(
                        "claude-sign-in-console",
                        "Use an Anthropic Console Account",
                        false,
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            this.begin_sign_in(Account::Console, window, cx)
                        },
                    )),
                )
                .child(
                    muted(
                        "Opens your browser. Claude Code keeps the sign-in itself, for every place \
                         you use it on this computer; Knurl never sees it. A Console account \
                         pays per use.",
                    )
                    .text_size(scaled(12.)),
                )
                .child(
                    div()
                        .id("claude-signed-in")
                        .cursor_pointer()
                        .text_size(scaled(12.))
                        .text_color(theme::link_foreground())
                        .child("I have signed in elsewhere: try again")
                        .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.restart_claude(window, cx)
                        })),
                );
        } else if let Some(page) = page {
            let copied = page.clone();
            body = body
                .child("Finish signing in in your browser. This goes on by itself.")
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap_2()
                        .child(
                            button("claude-open-page", "Open the Page Again", false)
                                .on_click(move |_: &ClickEvent, _, cx| cx.open_url(&page)),
                        )
                        .child(button("claude-copy-page", "Copy Its Link", false).on_click(
                            move |_: &ClickEvent, _, cx| {
                                cx.write_to_clipboard(gpui::ClipboardItem::new_string(
                                    copied.clone(),
                                ))
                            },
                        )),
                )
                .child(
                    muted("If the page shows a code instead, paste it here:")
                        .text_size(scaled(12.)),
                )
                .child(
                    div()
                        .flex()
                        .gap_2()
                        .child(div().flex_1().min_w_0().child(field(&card.code, "", cx)))
                        .child(button("claude-send-code", "Continue", false).on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.send_sign_in_code(window, cx)
                            }),
                        )),
                );
        } else {
            body = body.child(muted("One moment…"));
        }
        let body = body.when_some(card.error.clone(), |d, error| {
            d.child(div().text_color(theme::error_foreground()).child(error))
        });
        Some(body.when(card.busy, |d| {
            d.child(
                button("claude-cancel-sign-in", "Cancel", false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.cancel_sign_in(cx))),
            )
        }))
    }

    /// The model in use and its effort, opening the list of both.
    pub(super) fn render_model_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let claude = &self.session.as_ref()?.claude;
        if claude.catalog.models.is_empty() {
            return None;
        }
        let name = match (claude.model(), &claude.applied.model) {
            (Some(model), _) => clean_title(&model.name),
            (None, Some(id)) => clean_title(id),
            (None, None) => "Model".into(),
        };
        let label = match &claude.applied.effort {
            Some(effort) => format!("{name} · {}", capitalized(effort)),
            None => name,
        };
        Some(
            pill("agent-model", self.model_menu)
                .flex()
                .items_center()
                .gap_1()
                .child(label)
                .child(icon(Icon::ChevronDown, theme::muted_foreground()))
                .tooltip(|_, cx| ui::tooltip("Model and Effort", cx))
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.model_menu = !this.model_menu;
                    cx.notify();
                })),
        )
    }

    pub(super) fn render_model_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let session = self.session.as_ref()?;
        session.ready_id()?;
        let claude = &session.claude;
        if !self.model_menu || claude.catalog.models.is_empty() {
            return None;
        }
        let current = claude.model();
        let mut list = menu("agent-models");
        if let Some(efforts) = current.map(|m| &m.efforts).filter(|e| !e.is_empty()) {
            let mut row = div()
                .px_2()
                .pb_1()
                .flex()
                .flex_wrap()
                .items_center()
                .gap_1()
                .child(muted("Effort").text_size(scaled(12.)));
            for (i, effort) in efforts.iter().enumerate() {
                let chosen = claude.applied.effort.as_ref() == Some(effort);
                let level = effort.clone();
                row = row.child(
                    pill(("agent-effort", i), chosen)
                        .child(capitalized(effort))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.set_effort(level.clone(), cx)
                        })),
                );
            }
            list = list.child(row);
        }
        for (i, model) in claude.catalog.models.iter().enumerate() {
            let value = model.value.clone();
            let chosen = current.is_some_and(|c| c.value == model.value);
            list = list.child(
                div()
                    .id(("agent-model-choice", i))
                    .px_2()
                    .py_1()
                    .cursor_pointer()
                    .when(chosen, |d| d.bg(theme::toggle_active()))
                    .hover(|d| d.bg(theme::list_hover()))
                    .child(clean_title(&model.name))
                    .child(muted(clean_title(&model.description)).text_size(scaled(12.)))
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.model_menu = false;
                        this.set_model(value.clone(), cx);
                        this.input.focus_handle(cx).focus(window, cx);
                        cx.notify();
                    })),
            );
        }
        Some(list)
    }

    /// The slash commands that fit what is typed.
    pub(super) fn render_commands(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let shown = self.shown_commands(cx);
        let chosen = self.command_index.min(shown.len().checked_sub(1)?);
        let mut list = menu("agent-commands");
        for (i, command) in shown.into_iter().enumerate() {
            let label = match command.hint.is_empty() {
                true => format!("/{}", command.name),
                false => format!("/{} {}", command.name, command.hint),
            };
            let one_line = || div().overflow_hidden().whitespace_nowrap().text_ellipsis();
            list = list.child(
                div()
                    .id(("agent-command", i))
                    .px_2()
                    .cursor_pointer()
                    .when(i == chosen, |d| d.bg(theme::toggle_active()))
                    .hover(|d| d.bg(theme::list_hover()))
                    .child(one_line().child(label))
                    .child(
                        one_line()
                            .text_size(scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child(command.description.clone()),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.command_index = i;
                        this.complete_command(window, cx);
                        this.input.focus_handle(cx).focus(window, cx);
                    })),
            );
        }
        Some(list)
    }

    /// The message waiting for the turn to end.
    pub(super) fn render_queued(&self, cx: &mut Context<Self>) -> Option<impl IntoElement> {
        let (text, attachments) = self.queued.as_ref()?;
        let mut line = clean_title(text.lines().next().unwrap_or_default());
        if !attachments.is_empty() {
            line.push_str(&format!(" (+{} attached)", attachments.len()));
        }
        Some(
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_size(scaled(12.))
                .child(muted("Next:").flex_none())
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .child(line),
                )
                .child(
                    div()
                        .id("agent-unqueue")
                        .flex_none()
                        .cursor_pointer()
                        .text_color(theme::link_foreground())
                        .child("Edit")
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.unqueue(window, cx)
                            }),
                        ),
                ),
        )
    }
}

/// Claude's questions; `ix` is their place in the conversation.
pub(super) fn render_questions(
    ix: usize,
    questions: &Questions,
    cx: &mut Context<AgentPanel>,
) -> gpui::AnyElement {
    let waiting = questions.answer.is_none();
    let mut card = div()
        .p_2()
        .flex()
        .flex_col()
        .gap_2()
        .rounded_md()
        .border_1()
        .border_color(if waiting {
            theme::focus_border()
        } else {
            theme::border()
        });
    for (q, item) in questions.items.iter().enumerate() {
        card = card.child(
            div()
                .when(!item.header.is_empty(), |d| {
                    d.child(muted(item.header.clone()).text_size(scaled(12.)))
                })
                .child(
                    div()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(item.text.clone()),
                ),
        );
        if !waiting {
            continue;
        }
        for (c, choice) in item.choices.iter().enumerate() {
            card = card.child(
                div()
                    // Questions and choices are far fewer than 64 each.
                    .id(("agent-choice", (ix * 64 + q) * 64 + c))
                    .px_2()
                    .py_1()
                    .flex()
                    .gap_2()
                    .rounded_sm()
                    .border_1()
                    .cursor_pointer()
                    .border_color(if choice.chosen {
                        theme::focus_border()
                    } else {
                        theme::border()
                    })
                    .when(choice.chosen, |d| d.bg(theme::toggle_active()))
                    .hover(|d| d.bg(theme::list_hover()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(choice.shown.clone())
                            .when(!choice.description.is_empty(), |d| {
                                d.child(muted(choice.description.clone()).text_size(scaled(12.)))
                            }),
                    )
                    .when(choice.chosen, |d| {
                        d.child(icon(Icon::Check, theme::foreground()))
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.choose_answer(ix, q, c, window, cx)
                    })),
            );
        }
        if let Some(written) = &item.written {
            card = card.child(muted(format!("Your answer: {}", clean_title(written))));
        }
    }
    match &questions.answer {
        Some(answer) => card.child(muted(format!("Answered: {answer}"))),
        None => {
            let ready = questions.answers().is_some();
            card.child(muted("Or write your own answer below.").text_size(scaled(12.)))
                .when(!questions.immediate(), |d| {
                    d.child(
                        button(("agent-submit-answers", ix), "Submit", true)
                            .when(!ready, |d| d.opacity(0.6))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.submit_answers(ix, cx)
                            })),
                    )
                })
        }
    }
    .into_any_element()
}

fn capitalized(word: &str) -> String {
    match word {
        "xhigh" => "Extra high".into(),
        _ => {
            let mut chars = word.chars();
            chars
                .next()
                .map_or_else(String::new, |c| c.to_uppercase().chain(chars).collect())
        }
    }
}
