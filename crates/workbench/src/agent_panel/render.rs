//! Drawing the agent panel: the agent picker, the conversation (a virtualized list),
//! and the box to write in.

use acp::types::{PermissionOptionKind, PlanStatus, ToolCallStatus, ToolKind};
use gpui::{
    AnyElement, ClickEvent, Context, FontWeight, Hsla, IntoElement, ParentElement, Render,
    SharedString, Styled, Window, div, list, prelude::*, svg,
};
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use super::diff::{DiffPreview, LineKind};
use super::setup::{self, KeyUse, Setup};
use super::timeline::{Entry, ToolEntry};
use super::{AgentPanel, Agents, Phase, Send, Stop};

/// Lines the box to write in grows to before it scrolls.
const MAX_INPUT_LINES: usize = 10;
/// Places a tool call names that are listed.
const MAX_LOCATIONS: usize = 8;

impl Render for AgentPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = match &self.session {
            None => self.render_picker(cx).into_any_element(),
            Some(_) => self.render_session(window, cx).into_any_element(),
        };
        div()
            .key_context("AgentPanel")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::send))
            .on_action(cx.listener(Self::stop))
            .on_action(cx.listener(Self::dismiss))
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_header(cx))
            .child(body)
    }
}

pub(crate) use ui::button;

pub(super) fn icon(icon: Icon, color: impl Into<Hsla>) -> impl IntoElement {
    svg()
        .path(icon.path())
        .flex_none()
        .size(scaled(14.))
        .text_color(color.into())
}

/// A small label for something attached to a message.
fn chip(label: SharedString, selection: bool) -> gpui::Div {
    div()
        .max_w_full()
        .px_1()
        .flex()
        .items_center()
        .gap_1()
        .rounded_sm()
        .border_1()
        .border_color(theme::border())
        .text_size(scaled(12.))
        .text_color(theme::muted_foreground())
        .child(icon(
            if selection {
                Icon::Selection
            } else {
                Icon::Files
            },
            theme::muted_foreground(),
        ))
        .child(
            div()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label),
        )
}

/// A form label.
fn label(text: &'static str) -> gpui::Div {
    div()
        .text_size(scaled(12.))
        .font_weight(FontWeight::SEMIBOLD)
        .child(text)
}

/// A one-line input, with `placeholder` while it is empty.
pub(super) fn field(
    input: &gpui::Entity<editor::Editor>,
    placeholder: &str,
    cx: &gpui::App,
) -> gpui::Div {
    let empty = input.read(cx).text().is_empty();
    div()
        .relative()
        .h(scaled(26.))
        .px_1()
        .flex()
        .items_center()
        .child(div().size_full().child(input.clone()))
        .when(empty && !placeholder.is_empty(), |d| {
            d.child(
                div()
                    .absolute()
                    .left(scaled(6.))
                    .text_color(theme::muted_foreground())
                    .child(format!("for example {placeholder}")),
            )
        })
}

pub(super) fn muted(text: impl Into<SharedString>) -> gpui::Div {
    div()
        .text_color(theme::muted_foreground())
        .child(text.into())
}

impl AgentPanel {
    fn render_header(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let session = self.session.as_ref();
        let title: SharedString = session.map_or("Agent".into(), |s| s.launch.name.clone());
        let ready = session.is_some_and(|s| s.ready_id().is_some() && s.live.is_some());
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap_2()
            .h(scaled(35.))
            .px_3()
            .child(icon(Icon::Sparkle, theme::foreground()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .when(ready, |d| {
                d.child(
                    icon_button("agent-new-chat", Icon::NewFile, "Start This Chat Over").on_click(
                        cx.listener(|this, _: &ClickEvent, window, cx| this.new_chat(window, cx)),
                    ),
                )
            })
            .when(session.is_some(), |d| {
                d.child(
                    icon_button(
                        "agent-leave",
                        Icon::ArrowLeft,
                        "Stop the Agent and Choose Another",
                    )
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.leave(cx))),
                )
            })
            .child(
                icon_button("agent-close", Icon::Close, "Hide the Agent Panel").on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.workspace
                            .update(cx, |w, cx| w.toggle_ai_panel_visibility(window, cx))
                            .ok();
                    }),
                ),
            )
    }

    // ---------------------------------------------------------------- picker

    fn render_picker(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut body = div()
            .id("agent-picker")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px_3()
            .pb_3()
            .flex()
            .flex_col()
            .gap_3();
        if self.root.is_none() {
            return body
                .child(muted(
                    "Open a folder to start an agent: an agent works inside the open folder.",
                ))
                .child(button("agent-open-folder", "Open Folder…", true).on_click(
                    |_, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::OpenFolder), cx)
                    },
                ));
        }
        body = body.child(muted(
            "Each agent is a program installed on your computer. It runs in this folder with \
             your permissions; when it asks to edit a file or run a command, the question \
             appears here.",
        ));
        let agents = match &self.agents {
            Agents::Found(agents) => agents,
            Agents::NotLooked | Agents::Looking { .. } => {
                return body.child(muted("Looking for installed agents…"));
            }
        };
        for (i, agent) in agents.iter().enumerate() {
            let id = agent.id.clone();
            let mut card = div()
                .p_2()
                .flex()
                .flex_col()
                .gap_1()
                .rounded_md()
                .border_1()
                .border_color(theme::border())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(agent.name.clone()),
                        )
                        .when(agent.startable(), |d| {
                            d.child(button(("agent-start", i), "Start", true).on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.start(id.clone(), None, window, cx)
                                }),
                            ))
                        }),
                );
            if let Some(problem) = &agent.problem {
                card = card.child(muted(problem.clone()));
            } else if let Some(program) = &agent.program {
                card = card.child(
                    muted(program.display().to_string())
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis(),
                );
            }
            // Knurl Agent is set up here, once it is found.
            if agent.id == "knurl"
                && let Some(program) = agent.program.clone()
            {
                card = match &self.own_setup {
                    Some(form) => card.child(self.render_own_setup(form, cx)),
                    None => card.child(
                        div().flex().child(
                            button(
                                "agent-own-setup",
                                if agent.startable() {
                                    "Change Setup"
                                } else {
                                    "Set Up"
                                },
                                !agent.startable(),
                            )
                            .on_click(cx.listener(
                                move |this, _: &ClickEvent, window, cx| {
                                    this.open_own_setup(program.clone(), window, cx)
                                },
                            )),
                        ),
                    ),
                };
            }
            if agent.protocol == super::Protocol::ClaudeCode
                && agent.program.is_some()
                && !self.recent.is_empty()
            {
                card = card.child(self.render_recent(agent.id.clone(), cx));
            }
            body = body.child(card);
        }
        body.child(
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    button("agent-look-again", "Look Again", false)
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.find_agents(cx))),
                )
                .child(
                    muted("Change or add agents with the agent.servers setting.")
                        .flex_1()
                        .min_w_0(),
                ),
        )
    }

    /// Knurl Agent's setup: provider, model, endpoint (custom only) and key.
    fn render_own_setup(&self, form: &Setup, cx: &mut Context<Self>) -> gpui::Div {
        let chosen = setup::provider(form.provider);
        let mut providers = div().flex().flex_wrap().gap_1();
        for (i, p) in setup::PROVIDERS.iter().enumerate() {
            let current = p.id == form.provider;
            let id = p.id;
            providers = providers.child(
                div()
                    .id(("agent-own-provider", i))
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
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.choose_own_provider(id, cx)
                            }))
                    })
                    .child(p.label),
            );
        }
        let key_note: SharedString = match (chosen.key, form.key_saved) {
            (KeyUse::None, _) => "Runs on this computer: no key needed.".into(),
            (_, Some(true)) => "A key is saved. Type a new one only to replace it.".into(),
            (KeyUse::Optional, _) => {
                "Only if the endpoint needs one. Leave empty to keep a saved key.".into()
            }
            (KeyUse::Required, Some(false)) => "No key saved yet.".into(),
            (KeyUse::Required, None) => "Checking for a saved key…".into(),
        };
        let store = format!(
            "Kept by knurl-agent in {}, never in a file.",
            setup::key_store_name()
        );
        div()
            .flex()
            .flex_col()
            .gap_2()
            .pt_1()
            .child(label("Provider"))
            .child(providers)
            .child(label("Model"))
            .child(field(&form.model, chosen.example_model, cx))
            .when(form.provider == "custom", |d| {
                d.child(label("Endpoint"))
                    .child(field(&form.base_url, "https://…/v1", cx))
            })
            .when(chosen.key != KeyUse::None, |d| {
                d.child(label("API key"))
                    .child(field(&form.key, "", cx))
                    .child(muted(store).text_size(scaled(12.)))
            })
            .child(muted(key_note).text_size(scaled(12.)))
            .when_some(form.error.clone(), |d, error| {
                d.child(div().text_color(theme::error_foreground()).child(error))
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "agent-own-save",
                            if form.saving { "Saving…" } else { "Save" },
                            true,
                        )
                        .when(form.saving, |d| d.opacity(0.6))
                        .on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.save_own_setup(cx)),
                        ),
                    )
                    .child(button("agent-own-cancel", "Cancel", false).on_click(
                        cx.listener(|this, _: &ClickEvent, _, cx| this.close_own_setup(cx)),
                    )),
            )
    }

    /// Claude Code's saved conversations for this folder, to resume one.
    fn render_recent(&self, launch_id: SharedString, cx: &mut Context<Self>) -> gpui::Div {
        let now = std::time::SystemTime::now();
        let seconds = |t: std::time::SystemTime| {
            t.duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64)
        };
        let shown = if self.show_all_recent {
            self.recent.len()
        } else {
            self.recent.len().min(super::RECENT_SHOWN)
        };
        let mut list = div()
            .pt_1()
            .flex()
            .flex_col()
            .child(muted("Continue a conversation:").text_size(scaled(12.)));
        for (i, chat) in self.recent.iter().take(shown).enumerate() {
            let id = launch_id.clone();
            let saved = chat.id.clone();
            list = list.child(
                div()
                    .id(("agent-recent", i))
                    .px_1()
                    .flex()
                    .gap_2()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|d| d.bg(theme::list_hover()))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .child(chat.title.clone()),
                    )
                    .child(
                        muted(git::history::relative_time(
                            seconds(chat.modified),
                            seconds(now),
                        ))
                        .flex_none()
                        .text_size(scaled(12.)),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.start(id.clone(), Some(saved.clone()), window, cx)
                    })),
            );
        }
        if self.recent.len() > shown {
            let more = self.recent.len() - shown;
            list = list.child(
                div()
                    .id("agent-recent-more")
                    .px_1()
                    .cursor_pointer()
                    .text_size(scaled(12.))
                    .text_color(theme::link_foreground())
                    .child(format!("Show {more} more"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.show_all_recent = true;
                        cx.notify();
                    })),
            );
        }
        list
    }

    // ---------------------------------------------------------------- session

    fn render_session(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let Some(session) = &self.session else {
            return div();
        };
        let phase = session.phase.clone();
        let busy = session.turn.is_some();
        let stopping = session.stopping;
        let launch_id = session.launch.id.clone();
        let name = session.launch.name.clone();
        let modes = session.modes.clone();
        let methods = session.auth_methods.clone();
        let empty = self.timeline.is_empty();

        let conversation = if empty && matches!(phase, Phase::Ready { .. }) {
            div()
                .flex_1()
                .p_3()
                .child(muted(format!(
                    "Ask {name} to explain, change or build something in this folder."
                )))
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, ix: usize, window, cx| {
                            this.render_entry(ix, window, cx)
                        }),
                    )
                    .size_full(),
                )
                .into_any_element()
        };

        let status = match &phase {
            Phase::Ready { .. } => None,
            Phase::Starting(text) => Some(div().px_3().py_2().child(muted(text.clone()))),
            Phase::SignIn(message) if self.is_claude() => self.render_sign_in(message, cx),
            Phase::SignIn(message) => {
                let mut card = div()
                    .mx_3()
                    .my_2()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::warning_foreground())
                    .child(format!("{name} needs you to sign in."))
                    .when(!message.is_empty(), |d| d.child(muted(message.clone())));
                for (i, method) in methods.iter().enumerate() {
                    let method_id = method.id.clone();
                    card = card.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(
                                button(("agent-auth", i), super::clean_title(&method.name), true)
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.sign_in(method_id.clone(), window, cx)
                                        },
                                    )),
                            )
                            .when_some(method.description.as_deref(), |d, text| {
                                d.child(muted(super::clean_title(text)))
                            }),
                    );
                }
                card = card.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .child(
                            button("agent-retry", "Try Again", false).on_click(cx.listener(
                                |this, _: &ClickEvent, window, cx| this.retry_open(window, cx),
                            )),
                        )
                        .child(muted("after signing in from a terminal.")),
                );
                Some(card)
            }
            Phase::Ended(message) => Some(
                div()
                    .mx_3()
                    .my_2()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .rounded_md()
                    .border_1()
                    .border_color(theme::error_foreground())
                    .child(message.clone())
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(button("agent-restart", "Start Again", true).on_click(
                                cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.start(launch_id.clone(), None, window, cx)
                                }),
                            ))
                            .child(
                                button("agent-back", "Choose Another Agent", false).on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| this.leave(cx)),
                                ),
                            ),
                    ),
            ),
        };

        let ready = matches!(phase, Phase::Ready { .. });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(conversation)
            .children(status)
            .when(ready, |d| {
                d.child(self.render_composer(&name, busy, stopping, modes.as_ref(), window, cx))
            })
    }

    fn render_composer(
        &self,
        name: &SharedString,
        busy: bool,
        stopping: bool,
        modes: Option<&acp::types::SessionModeState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let meter = self.session.as_ref().and_then(|s| s.meter.clone());
        let inspects = self.can_inspect_context();
        let input = self.input.read(cx);
        let empty = input.rope().len_chars() == 0;
        let lines = input.rope().len_lines().clamp(3, MAX_INPUT_LINES) as f32;
        let line_height = window.line_height();
        let on_send = cx.listener(|this, _: &ClickEvent, window, cx| this.send(&Send, window, cx));
        let stop = busy.then(|| {
            button(
                "agent-stop",
                if stopping { "Stopping…" } else { "Stop" },
                false,
            )
            .gap_1()
            .child(icon(Icon::DebugStop, theme::foreground()))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.stop(&Stop, window, cx)))
        });
        // While the agent works, a message waits for it to finish; while its question
        // waits, the message is the answer.
        let send = (!busy || !empty).then(|| {
            let label = match (self.timeline.waiting_questions(), busy) {
                (Some(_), _) => "Answer",
                (None, true) => "Send Next",
                (None, false) => "Send",
            };
            button("agent-send", label, true)
                .when(empty, |d| d.opacity(0.6))
                .on_click(on_send)
        });
        let mut mode_row = div().flex().flex_wrap().gap_1();
        if let Some(modes) = modes {
            for (i, mode) in modes.available_modes.iter().enumerate() {
                let current = mode.id == modes.current_mode_id;
                let mode_id = mode.id.clone();
                mode_row = mode_row.child(
                    div()
                        .id(("agent-mode", i))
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
                        .child(super::clean_title(&mode.name))
                        .when_some(mode.description.clone(), |d, text| {
                            d.tooltip(move |_, cx| ui::tooltip(super::clean_title(&text), cx))
                        })
                        .when(!current, |d| {
                            d.on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.set_mode(mode_id.clone(), window, cx)
                            }))
                        }),
                );
            }
        }
        let mut attached = div().flex().flex_wrap().gap_1();
        for (i, attachment) in self.attachments.iter().enumerate() {
            attached = attached.child(
                chip(attachment.label(), attachment.attached().selection).child(
                    div()
                        .id(("agent-detach", i))
                        .flex_none()
                        .cursor_pointer()
                        .rounded_sm()
                        .hover(|d| d.bg(theme::list_hover()))
                        .tooltip(|_, cx| ui::tooltip("Remove", cx))
                        .child(icon(Icon::Close, theme::muted_foreground()))
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.remove_attachment(i, cx)
                        })),
                ),
            );
        }
        let attach_buttons = div()
            .flex()
            .gap_1()
            .child(
                icon_button("agent-attach-file", Icon::Plus, "Attach a File…").on_click(
                    |_: &ClickEvent, window, cx| {
                        window.dispatch_action(Box::new(crate::actions::AttachFileToAgent), cx)
                    },
                ),
            )
            .child(
                icon_button(
                    "agent-attach-selection",
                    Icon::Selection,
                    "Attach the Editor's Selection",
                )
                .on_click(|_: &ClickEvent, window, cx| {
                    window.dispatch_action(Box::new(crate::actions::AttachSelectionToAgent), cx)
                }),
            );
        div()
            .flex_none()
            .p_2()
            .flex()
            .flex_col()
            .gap_2()
            .border_t_1()
            .border_color(theme::border())
            .children(self.render_model_menu(cx))
            .children(self.render_commands(cx))
            .when(modes.is_some(), |d| {
                d.child(mode_row.children(self.render_model_button(cx)))
            })
            .children(self.render_queued(cx))
            .when(!self.attachments.is_empty(), |d| d.child(attached))
            .child(
                div()
                    .relative()
                    .h(line_height * lines + scaled(8.).to_pixels(window.rem_size()))
                    .py_1()
                    .bg(theme::input_background())
                    .border_1()
                    .border_color(theme::input_border())
                    .rounded_sm()
                    .key_context("AgentInput")
                    .capture_action(cx.listener(|this, _: &editor::MoveUp, _, cx| {
                        if this.move_command(false, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &editor::MoveDown, _, cx| {
                        if this.move_command(true, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &editor::Tab, window, cx| {
                        if this.chosen_command(cx).is_some() {
                            this.complete_command(window, cx);
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|this, _: &editor::Paste, window, cx| {
                        if this.paste_image(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .child(self.input.clone())
                    .when(empty, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(scaled(4.))
                                .left(scaled(8.))
                                .text_color(theme::muted_foreground())
                                .child(format!("Ask {name}…  (Shift+Enter: new line)")),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(attach_buttons)
                    .children(meter.map(|meter| {
                        div()
                            .id("agent-meter")
                            .flex_1()
                            .min_w_0()
                            .px_2()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_right()
                            .text_size(scaled(12.))
                            .text_color(if meter.nearly_full {
                                theme::warning_foreground()
                            } else {
                                theme::muted_foreground()
                            })
                            .child(meter.label)
                            .when(inspects, |d| {
                                d.cursor_pointer().on_click(cx.listener(
                                    |this, _: &ClickEvent, _, cx| this.inspect_context(cx),
                                ))
                            })
                            .tooltip(move |_, cx| {
                                let details = match inspects {
                                    true => {
                                        format!("{}\nClick to see what takes it up.", meter.details)
                                            .into()
                                    }
                                    false => meter.details.clone(),
                                };
                                ui::tooltip(details, cx)
                            })
                    }))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap_1()
                            .children(stop)
                            .children(send),
                    ),
            )
    }

    // ---------------------------------------------------------------- entries

    fn render_entry(&mut self, ix: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let root = self
            .session
            .as_ref()
            .map(|s| s.root.clone())
            .unwrap_or_default();
        let on_link = self.on_link.clone();
        let Some(entry) = self.timeline.entry_for_render(ix) else {
            return div().into_any_element();
        };
        let body =
            match entry {
                Entry::User(text, attached) => div()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded_md()
                    .bg(theme::input_background())
                    .border_1()
                    .border_color(theme::border())
                    .child(text.shared())
                    .when(!attached.is_empty(), |d| {
                        d.child(
                            attached
                                .iter()
                                .fold(div().flex().flex_wrap().gap_1(), |row, a| {
                                    row.child(chip(a.label.clone(), a.selection))
                                }),
                        )
                    })
                    .into_any_element(),
                Entry::Agent(text) => div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(ui::markdown::render(
                        ("agent-markdown", ix),
                        &text.markdown(),
                        &on_link,
                    ))
                    .child(
                        div()
                            .id(("agent-copy", ix))
                            .text_size(scaled(11.))
                            .text_color(theme::muted_foreground())
                            .cursor_pointer()
                            .hover(|d| d.text_color(theme::foreground()))
                            .child("Copy")
                            .on_click(
                                cx.listener(move |this, _: &ClickEvent, _, cx| this.copy(ix, cx)),
                            ),
                    )
                    .into_any_element(),
                Entry::Thought { text, expanded } => {
                    let expanded = *expanded;
                    let shown = if expanded {
                        text.shared()
                    } else {
                        first_line(text.as_str())
                    };
                    div()
                        .id(("agent-thought", ix))
                        .flex()
                        .gap_1()
                        .cursor_pointer()
                        .text_color(theme::muted_foreground())
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_expanded(ix, cx)
                        }))
                        .child(icon(
                            if expanded {
                                Icon::ChevronDown
                            } else {
                                Icon::ChevronRight
                            },
                            theme::muted_foreground(),
                        ))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .italic()
                                .when(!expanded, |d| {
                                    d.overflow_hidden().whitespace_nowrap().text_ellipsis()
                                })
                                .child(shown),
                        )
                        .into_any_element()
                }
                Entry::Tool(tool) => render_tool(ix, tool, &root, cx),
                Entry::Plan(steps) => {
                    let mut card = div()
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .rounded_md()
                        .border_1()
                        .border_color(theme::border())
                        .child(div().font_weight(FontWeight::SEMIBOLD).child("Plan"));
                    for step in steps.iter() {
                        let (mark, color) = match step.status {
                            PlanStatus::Completed => ("✓", theme::git_added()),
                            PlanStatus::InProgress => ("▸", theme::info_foreground()),
                            PlanStatus::Pending => ("○", theme::muted_foreground()),
                        };
                        card = card.child(
                            div()
                                .flex()
                                .gap_2()
                                .child(div().flex_none().text_color(color).child(mark))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .when(step.status == PlanStatus::Completed, |d| {
                                            d.text_color(theme::muted_foreground())
                                        })
                                        .child(step.content.clone()),
                                ),
                        );
                    }
                    card.into_any_element()
                }
                Entry::Permission(p) => {
                    let mut card = div()
                        .p_2()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .rounded_md()
                        .border_1()
                        .border_color(if p.answer.is_none() {
                            theme::warning_foreground()
                        } else {
                            theme::border()
                        })
                        .child(
                            div()
                                .flex()
                                .gap_2()
                                .child(icon(Icon::Warning, theme::warning_foreground()))
                                .child(div().flex_1().min_w_0().child(p.title.clone())),
                        );
                    match &p.answer {
                        Some(answer) => {
                            card = card.child(muted(format!("Answered: {answer}")));
                        }
                        None => {
                            let mut row = div().flex().flex_wrap().gap_2();
                            for (i, option) in p.options.iter().enumerate() {
                                let primary = option.kind.allows()
                                    && option.kind != PermissionOptionKind::AllowAlways;
                                row = row.child(
                                    button(
                                        ("agent-permission", ix * 16 + i),
                                        option.name.clone(),
                                        primary,
                                    )
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.answer_permission(ix, i, window, cx)
                                        },
                                    )),
                                );
                            }
                            card = card.child(row);
                        }
                    }
                    card.into_any_element()
                }
                Entry::Questions(questions) => {
                    super::render_claude::render_questions(ix, questions, cx)
                }
                Entry::Notice { text, error } => div()
                    .flex()
                    .gap_2()
                    .text_color(if *error {
                        theme::error_foreground()
                    } else {
                        theme::muted_foreground()
                    })
                    .child(icon(
                        if *error { Icon::Error } else { Icon::Info },
                        if *error {
                            theme::error_foreground()
                        } else {
                            theme::muted_foreground()
                        },
                    ))
                    .child(div().flex_1().min_w_0().child(text.clone()))
                    .into_any_element(),
            };
        div().px_3().py_1().child(body).into_any_element()
    }
}

fn first_line(text: &str) -> SharedString {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("Thinking");
    let line: String = line.chars().take(200).collect();
    line.into()
}

fn kind_label(kind: ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "Read",
        ToolKind::Edit => "Edit",
        ToolKind::Delete => "Delete",
        ToolKind::Move => "Move",
        ToolKind::Search => "Search",
        ToolKind::Execute => "Run",
        ToolKind::Think => "Think",
        ToolKind::Fetch => "Fetch",
        ToolKind::SwitchMode => "Mode",
        ToolKind::Other => "Tool",
    }
}

/// `path` relative to the folder when it is inside it.
fn shown_path(path: &std::path::Path, root: &std::path::Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .display()
        .to_string()
}

fn render_tool(
    ix: usize,
    tool: &ToolEntry,
    root: &std::path::Path,
    cx: &mut Context<AgentPanel>,
) -> AnyElement {
    let call = &tool.call;
    let (status_icon, status_color, status_text) = match call.status {
        ToolCallStatus::Completed => (Some(Icon::Check), theme::git_added(), None),
        ToolCallStatus::Failed => (Some(Icon::Error), theme::error_foreground(), Some("failed")),
        ToolCallStatus::InProgress => (None, theme::info_foreground(), Some("running…")),
        ToolCallStatus::Pending | ToolCallStatus::Unknown => {
            (None, theme::muted_foreground(), Some("waiting"))
        }
    };
    let has_details = !tool.texts.is_empty()
        || tool.diffs.as_ref().is_none_or(|d| !d.is_empty())
        || !call.locations.is_empty();
    let expanded = tool.expanded && has_details;
    let title: SharedString = if call.title.is_empty() {
        kind_label(call.kind).into()
    } else {
        call.title.clone().into()
    };
    let header = div()
        .id(("agent-tool", ix))
        .flex()
        .items_center()
        .gap_1()
        .when(has_details, |d| {
            d.cursor_pointer().on_click(
                cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_expanded(ix, cx)),
            )
        })
        .child(icon(
            if expanded {
                Icon::ChevronDown
            } else {
                Icon::ChevronRight
            },
            if has_details {
                theme::muted_foreground()
            } else {
                theme::panel_background()
            },
        ))
        .child(
            div()
                .flex_none()
                .px_1()
                .rounded_sm()
                .bg(theme::list_hover())
                .text_size(scaled(11.))
                .child(kind_label(call.kind)),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(title),
        )
        .children(status_icon.map(|i| icon(i, status_color)))
        .children(status_text.map(|t| {
            div()
                .flex_none()
                .text_size(scaled(11.))
                .text_color(status_color)
                .child(t)
        }));
    let mut card = div().flex().flex_col().gap_1().child(header);
    if !expanded {
        return card.into_any_element();
    }
    let mut details = div().pl(scaled(18.)).flex().flex_col().gap_1();
    let locations = call.locations.iter().take(MAX_LOCATIONS).enumerate();
    for (i, location) in locations {
        let path = location.path.clone();
        let line = location.line;
        let label = match line {
            Some(l) if l > 0 => format!("{}:{l}", shown_path(&path, root)),
            _ => shown_path(&path, root),
        };
        details = details.child(
            div()
                .id(("agent-location", ix * MAX_LOCATIONS + i))
                .text_size(scaled(12.))
                .text_color(theme::info_foreground())
                .cursor_pointer()
                .hover(|d| d.underline())
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(label)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_location(path.clone(), line, window, cx)
                })),
        );
    }
    for text in tool.texts.iter() {
        details = details.child(
            div()
                .p_1()
                .rounded_sm()
                .bg(theme::code_block_background())
                .font_family(theme::FONT_FAMILY)
                .text_size(scaled(12.))
                .child(text.clone()),
        );
    }
    match &tool.diffs {
        None => details = details.child(muted("Preparing the changes…")),
        Some(diffs) => {
            for preview in diffs.iter() {
                details = details.child(render_diff(preview, root));
            }
        }
    }
    card = card.child(details);
    card.into_any_element()
}

fn render_diff(preview: &DiffPreview, root: &std::path::Path) -> impl IntoElement {
    let mut summary = format!(
        "{}  +{} −{}",
        shown_path(&preview.path, root),
        preview.added,
        preview.removed
    );
    if preview.new_file {
        summary.push_str("  (new file)");
    }
    let out = div()
        .flex()
        .flex_col()
        .rounded_sm()
        .border_1()
        .border_color(theme::border())
        .overflow_hidden()
        .child(
            div()
                .px_1()
                .text_size(scaled(12.))
                .bg(theme::list_hover())
                .overflow_hidden()
                .whitespace_nowrap()
                .text_ellipsis()
                .child(summary),
        );
    out.child(diff_lines(preview))
}

/// The changed lines alone.
pub(crate) fn diff_lines(preview: &DiffPreview) -> gpui::Div {
    if preview.too_large {
        return div().px_1().child(muted("Too large to preview."));
    }
    let mut lines = div()
        .flex()
        .flex_col()
        .font_family(theme::FONT_FAMILY)
        .text_size(scaled(12.));
    for line in &preview.lines {
        let row = div().px_1().whitespace_nowrap().overflow_hidden();
        lines = lines.child(match line.kind {
            LineKind::Added => row.bg(theme::diff_inserted_line()).child(line.text.clone()),
            LineKind::Removed => row.bg(theme::diff_removed_line()).child(line.text.clone()),
            LineKind::Gap => row.text_color(theme::muted_foreground()).child("⋯"),
        });
    }
    lines.when(preview.more > 0, |d| {
        d.child(div().px_1().child(muted(format!(
            "{} more changed lines are not shown.",
            preview.more
        ))))
    })
}
