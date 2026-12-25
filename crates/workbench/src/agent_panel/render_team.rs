//! Drawing a shared task ([`super::team`]): writing it down, its parts, and how they go.

use gpui::{
    AnyElement, ClickEvent, Context, Div, ElementId, Focusable as _, FontWeight, Hsla,
    IntoElement as _, ParentElement as _, SharedString, Stateful, Styled as _, Window, div,
    prelude::*,
};
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use super::chats::{AgentChats, Chat};
use super::render::{button, icon, muted};
use super::split::{self, Plan};
use super::team::{Stage, State, Team, Together, Working};

/// Lines of the task's text box.
const LINES: std::ops::RangeInclusive<usize> = 6..=16;
/// Files named of one part.
const FILES_SHOWN: usize = 6;

fn small(text: impl Into<SharedString>) -> Div {
    muted(text).text_size(scaled(12.))
}

fn heading(text: impl Into<SharedString>) -> Div {
    div().font_weight(FontWeight::SEMIBOLD).child(text.into())
}

/// A box to tick, with its words.
fn tick(id: impl Into<ElementId>, on: bool, words: impl Into<SharedString>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .items_start()
        .gap_2()
        .cursor_pointer()
        .child(
            div()
                .flex_none()
                .mt(scaled(2.))
                .size(scaled(14.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_sm()
                .border_1()
                .border_color(theme::muted_foreground())
                .when(on, |d| d.child(icon(Icon::Check, theme::foreground()))),
        )
        .child(div().flex_1().min_w_0().child(words.into()))
}

/// The titles of parts `indexes`, quoted: “A”, “B” and “C”.
fn titles(plan: &Plan, indexes: impl IntoIterator<Item = usize>) -> String {
    let named: Vec<_> = (indexes.into_iter())
        .filter_map(|i| plan.parts.get(i))
        .map(|part| format!("“{}”", part.title))
        .collect();
    match named.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => named.concat(),
    }
}

fn state_words(state: State) -> (&'static str, Hsla) {
    match state {
        State::Waiting => ("waits", theme::muted_foreground().into()),
        State::Working => ("is being done", theme::info_foreground().into()),
        State::Saving => ("changes are looked at", theme::info_foreground().into()),
        State::Checking => ("is being checked", theme::info_foreground().into()),
        State::Fixing => ("is being repaired", theme::info_foreground().into()),
        State::Stuck => ("needs you", theme::warning_foreground().into()),
        State::Ready => ("is done", theme::git_added().into()),
        State::Empty => ("is over", theme::muted_foreground().into()),
    }
}

impl AgentChats {
    /// What is to be said about the shared task, above the chats.
    /// For the copy bar of chat `chat`: its part began with the work of other parts, which
    /// Bring In merges as well.
    pub(super) fn built_on_note(&self, chat: u64) -> Option<String> {
        let Stage::Working(work) = &self.team.as_ref()?.stage else {
            return None;
        };
        let index = work.jobs.iter().position(|job| job.chat == Some(chat))?;
        let (job, part) = (&work.jobs[index], work.plan.parts.get(index)?);
        (!part.needs.is_empty() && job.start.is_some()).then(|| {
            format!(
                "This part began with the work of {}: Bring In brings that in too, unless it \
                 is in your files already.",
                titles(&work.plan, part.needs.iter().copied())
            )
        })
    }

    pub(super) fn render_team_note(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let note = self.team_note.clone()?;
        let waits = self.saved_team.is_some();
        Some(
            Self::bar()
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(icon(Icon::Split, theme::muted_foreground()))
                        .child(div().flex_1().min_w_0().child(note))
                        .child(
                            icon_button("agent-team-note-close", Icon::Close, "Close").on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.team_note = None;
                                    cx.notify();
                                }),
                            ),
                        ),
                )
                .when(waits, |d| {
                    d.child(
                        div().flex().child(
                            button("agent-team-forget", "Forget That Task", false)
                                .tooltip(|_, cx| {
                                    ui::tooltip(
                                        "Deletes what was kept of it. Its copies stay, listed \
                                         under a new chat.",
                                        cx,
                                    )
                                })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.forget_saved_team(cx)
                                })),
                        ),
                    )
                })
                .into_any_element(),
        )
    }

    pub(super) fn render_team_tab(&self, front: bool, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .id("agent-team-tab")
            .flex_none()
            .h_full()
            .px_2()
            .flex()
            .items_center()
            .gap_1()
            .cursor_pointer()
            .border_b_2()
            .border_color(match front {
                true => theme::tab_active_border(),
                false => gpui::transparent_black().into(),
            })
            .when(!front, |d| {
                d.text_color(theme::muted_foreground())
                    .hover(|d| d.bg(theme::list_hover()))
            })
            .child(icon(Icon::Split, theme::muted_foreground()))
            .child("Task")
            .when(front, |d| {
                d.child(
                    icon_button(
                        "agent-team-close",
                        Icon::Close,
                        "Close (Chats and Copies Stay)",
                    )
                    .on_click(cx.listener(
                        |this, _: &ClickEvent, window, cx| {
                            cx.stop_propagation();
                            this.close_team(window, cx)
                        },
                    )),
                )
            })
            .tooltip(|_, cx| ui::tooltip("The task that agents share", cx))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.show_team(window, cx)))
    }

    /// The shared task, in place of a chat.
    pub(super) fn render_team(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let team = self.team.as_ref()?;
        let body = match &team.stage {
            Stage::Writing => self.render_writing(team, window, cx),
            Stage::Planning(id) => self.render_planning(*id, cx),
            Stage::Choosing { plan, wanted } => self.render_choosing(team, plan, wanted, cx),
            Stage::Working(work) => self.render_working(team, work, cx),
        };
        Some(
            div()
                .id("agent-team")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .p_3()
                .flex()
                .flex_col()
                .gap_3()
                .child(body)
                .into_any_element(),
        )
    }

    fn render_writing(&self, team: &Team, window: &mut Window, cx: &mut Context<Self>) -> Div {
        let goal = team.goal.read(cx);
        let empty = goal.rope().len_chars() == 0;
        let lines = goal.rope().len_lines().clamp(*LINES.start(), *LINES.end()) as f32;
        let focus = goal.focus_handle(cx);
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Share a task between agents"))
            .child(small(
                "One agent splits the task into parts, and you see them before anything starts. \
                 Then agents do the parts at the same time, each in its own copy of the project. \
                 Nothing gets into your files until you bring it in.",
            ))
            .child(small(
                "This costs several times what one chat does, and most tasks are done better by \
                 one agent. It is worth it when the parts are in different files.",
            ))
            .child(
                div()
                    .id("agent-team-goal")
                    .relative()
                    .h(window.line_height() * lines + scaled(10.).to_pixels(window.rem_size()))
                    .px_2()
                    .py_1()
                    .bg(theme::input_background())
                    .border_1()
                    .border_color(theme::input_border())
                    .rounded_sm()
                    .on_click(move |_, window, cx| focus.focus(window, cx))
                    .child(team.goal.clone())
                    .when(empty, |d| {
                        d.child(
                            div()
                                .absolute()
                                .top(scaled(4.))
                                .left(scaled(8.))
                                .text_color(theme::muted_foreground())
                                .child("What is to be done?"),
                        )
                    }),
            )
            .child(self.render_agents("The work is done by", false, team, cx))
            .children(
                (team.error.clone())
                    .map(|why| div().text_color(theme::error_foreground()).child(why)),
            )
            .child(div().flex().gap_2().child(
                button("agent-team-plan", "Split It Up", true).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.plan_team(window, cx)),
                ),
            ))
    }

    /// The agents to choose from.
    fn render_agents(
        &self,
        words: &'static str,
        checks: bool,
        team: &Team,
        cx: &mut Context<Self>,
    ) -> Div {
        let chosen = match checks {
            true => &team.checker,
            false => &team.worker,
        };
        let mut list = div().flex().flex_wrap().gap_1();
        for (i, (id, name)) in team.agents.iter().enumerate() {
            let (group, own) = match checks {
                true => ("agent-team-checker", id.clone()),
                false => ("agent-team-worker", id.clone()),
            };
            list = list.child(
                button((group, i), name.clone(), id == chosen)
                    .text_size(scaled(12.))
                    .px_2()
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.choose_agent(checks, own.clone(), cx)
                    })),
            );
        }
        let none = team.agents.is_empty();
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(small(words))
            .child(list)
            .when(none, |d| {
                d.child("No agent is set up yet. A new chat (+) says how.")
            })
    }

    fn render_planning(&self, id: u64, cx: &mut Context<Self>) -> Div {
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("Splitting the task…"))
            .child(small(
                "An agent reads the project and makes a plan. It can't change files. If it asks \
                 for something, its tab shows a mark.",
            ))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button("agent-team-planner", "Show Its Chat", false).on_click(
                            cx.listener(move |this, _: &ClickEvent, _, cx| this.show_chat(id, cx)),
                        ),
                    )
                    .child(
                        button("agent-team-stop", "Stop", false).on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| this.stop_team(cx)),
                        ),
                    ),
            )
    }

    fn render_choosing(
        &self,
        team: &Team,
        plan: &Plan,
        wanted: &[bool],
        cx: &mut Context<Self>,
    ) -> Div {
        let count = wanted.iter().filter(|on| **on).count();
        let mut parts = div().flex().flex_col().gap_3();
        for (i, part) in plan.parts.iter().enumerate() {
            let on = wanted.get(i) == Some(&true);
            let more = part.files.len().saturating_sub(FILES_SHOWN);
            let mut files = part.files[..part.files.len().min(FILES_SHOWN)].join(", ");
            if more > 0 {
                files.push_str(&format!(" and {more} more"));
            }
            parts = parts.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(!on, |d| d.opacity(0.6))
                    .child(
                        tick(("agent-team-part", i), on, part.title.clone())
                            .font_weight(FontWeight::SEMIBOLD)
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.want_part(i, cx)
                            })),
                    )
                    .child(div().pl(scaled(22.)).child(part.task.clone()))
                    .when(!files.is_empty(), |d| d.child(small(files).pl(scaled(22.))))
                    .when(!part.needs.is_empty(), |d| {
                        d.child(
                            small(format!(
                                "Starts when {} {} done, with their work.",
                                titles(plan, part.needs.iter().copied()),
                                match part.needs.len() {
                                    1 => "is",
                                    _ => "are",
                                }
                            ))
                            .pl(scaled(22.)),
                        )
                    }),
            );
        }
        let clash = split::shared_files(plan);
        let clash = (count > 1 && !clash.is_empty()).then(|| {
            let shown = clash[..clash.len().min(FILES_SHOWN)].join(", ");
            div().text_color(theme::warning_foreground()).child(format!(
                "More than one part wants to change {shown}: that is likely to conflict."
            ))
        });
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading(match plan.parts.len() {
                1 => "The plan: one part".to_owned(),
                n => format!("The plan: {n} parts"),
            }))
            .when(!plan.reason.is_empty(), |d| {
                d.child(muted(plan.reason.clone()))
            })
            .child(parts)
            .when(!plan.shared.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .child(small("All of them are told"))
                        .child(plan.shared.clone()),
                )
            })
            .children(clash)
            .children(
                (team.error.clone())
                    .map(|why| div().text_color(theme::error_foreground()).child(why)),
            )
            .child(small(
                "Their copies are made from your last commit: your uncommitted changes, and \
                 files Git ignores (such as installed packages), are not in them.",
            ))
            .child(
                tick(
                    "agent-team-check",
                    team.check,
                    "Have each part checked by another agent, and repaired once",
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(team) = &mut this.team {
                        team.check = !team.check;
                        cx.notify();
                    }
                })),
            )
            .when(team.check && team.agents.len() > 1, |d| {
                d.child(self.render_agents("The checks are done by", true, team, cx))
            })
            .child(
                tick(
                    "agent-team-freely",
                    team.freely,
                    "Let them change files in their copies without asking. Running programs still asks.",
                )
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(team) = &mut this.team {
                        team.freely = !team.freely;
                        cx.notify();
                    }
                })),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        button(
                            "agent-team-start",
                            match count {
                                1 => "Start 1 Agent".to_owned(),
                                n => format!("Start {n} Agents"),
                            },
                            true,
                        )
                        .when(count == 0, |d| d.opacity(0.5))
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.start_team(cx))),
                    )
                    .child(
                        button("agent-team-back", "Change the Task", false).on_click(cx.listener(
                            |this, _: &ClickEvent, window, cx| {
                                if let Some(team) = &mut this.team {
                                    team.stage = Stage::Writing;
                                }
                                this.show_team(window, cx);
                            },
                        )),
                    ),
            )
    }

    fn render_working(&self, team: &Team, work: &Working, cx: &mut Context<Self>) -> Div {
        let mut rows = div().flex().flex_col().gap_1();
        for (i, (job, part)) in work.jobs.iter().zip(&work.plan.parts).enumerate() {
            let asks = (job.chat).is_some_and(|id| self.asking(id).is_some());
            // Its chat was opened again, and its agent is at it before the task went on.
            let busy = job.state == State::Waiting
                && (job.chat.and_then(|id| self.chat(id))).is_some_and(Chat::works);
            let (words, color) = match (asks, busy) {
                (true, _) => (
                    "asks you something",
                    Hsla::from(theme::warning_foreground()),
                ),
                (false, true) => (
                    "is being done in its chat",
                    Hsla::from(theme::info_foreground()),
                ),
                (false, false) => state_words(job.state),
            };
            let mut words = SharedString::from(words);
            if job.state == State::Waiting && !busy {
                let waits: Vec<_> = work.waits_for(i).collect();
                // One that is over without a copy is never done for it.
                let never: Vec<_> = (waits.iter().copied())
                    .filter(|&n| work.jobs.get(n).is_some_and(|j| j.state.is_over()))
                    .collect();
                if !never.is_empty() {
                    words = format!(
                        "can't start: {} has no copy any more",
                        titles(&work.plan, never)
                    )
                    .into();
                } else if !waits.is_empty() {
                    words = format!("waits for {}", titles(&work.plan, waits)).into();
                }
            }
            let built_on = (!part.needs.is_empty() && job.copy.is_some() && job.start.is_some())
                .then(|| {
                    small(format!(
                        "Began with the work of {}.",
                        titles(&work.plan, part.needs.iter().copied())
                    ))
                    .pl(scaled(15.))
                });
            let restart = (job.state == State::Stuck && job.chat.is_none()).then(|| {
                button(("agent-team-restart", i), "Start Again", false).on_click(cx.listener(
                    move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.restart_part(i, cx)
                    },
                ))
            });
            let reopen = job.can_come_back().is_some().then(|| {
                button(("agent-team-reopen", i), "Open Its Chat", false)
                    .tooltip(|_, cx| {
                        ui::tooltip(
                            "Opens a chat in its copy that goes on with its agent's \
                             conversation. Nothing is sent until you write, or go on.",
                            cx,
                        )
                    })
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        cx.stop_propagation();
                        this.open_part_chat(i, window, cx)
                    }))
            });
            let actions = (restart.is_some() || reopen.is_some()).then(|| {
                div()
                    .pl(scaled(15.))
                    .flex()
                    .gap_2()
                    .children(reopen)
                    .children(restart)
            });
            // Its agent can't continue a conversation: said where the button would be.
            let lost = (job.talk.as_ref())
                .filter(|talk| talk.id.is_none())
                .filter(|_| job.chat.is_none() && job.copy.is_some() && !job.state.is_running())
                .map(|talk| {
                    let name = (team.agents.iter())
                        .find(|(id, _)| *id == talk.agent)
                        .map_or(talk.agent.clone(), |(_, name)| name.clone());
                    small(format!(
                        "Its chat can't come back: {name} can't continue an earlier conversation."
                    ))
                    .pl(scaled(15.))
                });
            let chat = job.chat;
            rows = rows.child(
                div()
                    .id(("agent-team-job", i))
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .rounded_sm()
                    .border_1()
                    .border_color(theme::border())
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().flex_none().size(scaled(7.)).rounded_full().bg(color))
                            .child(div().flex_1().min_w_0().child(part.title.clone())),
                    )
                    .child(small(words).pl(scaled(15.)))
                    .children(built_on)
                    .children((job.note.clone()).map(|note| small(note).pl(scaled(15.))))
                    .children(lost)
                    .children(actions)
                    .when_some(chat, |d, id| {
                        d.cursor_pointer()
                            .hover(|d| d.bg(theme::list_hover()))
                            .tooltip(|_, cx| ui::tooltip("Show its chat", cx))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.show_chat(this.asking(id).unwrap_or(id), cx)
                            }))
                    }),
            );
        }
        let running = work.is_running();
        let waiting = work.jobs.iter().any(|j| j.state == State::Waiting);
        // Waiting, and nothing it needs is still to be done.
        let startable = (0..work.jobs.len())
            .any(|i| work.jobs[i].state == State::Waiting && work.waits_for(i).next().is_none());
        let ready = work.jobs.iter().filter(|j| j.state == State::Ready).count();
        let copies = work.jobs.iter().any(|j| j.copy.is_some());
        let making = matches!(work.together, Together::Making);
        let cost = self.team_cost(cx);
        let mut buttons = div().flex().flex_wrap().gap_2();
        if running {
            buttons = buttons.child(
                button("agent-team-stop", "Stop All", false)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.stop_team(cx))),
            );
        }
        if work.paused && waiting {
            buttons = buttons.child(
                button("agent-team-resume", "Go On", true)
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.resume_team(cx))),
            );
        }
        if ready > 0 && !running && !making {
            let first = matches!(work.together, Together::No);
            buttons = buttons.child(
                button("agent-team-together", "Put Together", first)
                    .tooltip(|_, cx| {
                        ui::tooltip(
                            "Merge the finished parts in a new copy. You look at the changes \
                             there and bring them in.",
                            cx,
                        )
                    })
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.put_together(cx))),
            );
        }
        if copies && !running && !making {
            buttons = buttons.child(
                button("agent-team-delete", "Delete Their Copies…", false).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| this.delete_parts(window, cx)),
                ),
            );
        }
        if !running && !making && (work.paused || !startable) {
            buttons = buttons.child(button("agent-team-new", "New Task", false).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.close_team(window, cx);
                    this.share_task(window, cx);
                }),
            ));
        }
        let result = match &work.together {
            Together::No => None,
            Together::Making => Some("Putting the parts together…".to_owned()),
            Together::Done { left_out } if left_out.is_empty() => Some(
                "The finished parts are in one copy, in the tab “All parts together”. Look at \
                 the changes there, then Bring In."
                    .into(),
            ),
            Together::Done { left_out } => Some(format!(
                "The finished parts are in one copy, in the tab “All parts together”, except \
                 these, which conflict with the others: {}. Bring those in from their own chats \
                 afterwards, one after the other.",
                left_out.join(", ")
            )),
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .child(heading("The task"))
            .child(small(super::timeline::clean_title(&work.goal)))
            .children(
                (work.note.clone())
                    .map(|note| div().text_color(theme::warning_foreground()).child(note)),
            )
            .child(rows)
            .children(result)
            .when(work.paused && waiting, |d| {
                d.child(small(
                    "The parts that wait are not started until you go on.",
                ))
            })
            .children((cost > 0.).then(|| {
                small(format!(
                    "The agents report ${cost:.2} so far{}.",
                    match team.check {
                        true => ", checks included",
                        false => "",
                    }
                ))
            }))
            .child(buttons)
    }
}
