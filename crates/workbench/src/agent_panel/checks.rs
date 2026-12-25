//! Checking an agent's work: another agent, which did not write it and has seen nothing of
//! how it came about, looks at the changes in a chat's copy and lists what is wrong.
//!
//! It gets the task and the changes in its first message, so it starts with little to read.
//! It can't change files with its tools ([`Role::Reads`]); commands ask the user as always.
//! What it finds is text from a model: shown, and sent on only as something to look at.

use git::{Cancel, copies};
use gpui::{AnyWindowHandle, AppContext as _, Context, SharedString};

use super::chats::{AgentChats, Seat};
use super::split::{self, Verdict};
use super::{Role, TurnEnd};

/// The check of what a chat's copy has in it.
pub(super) enum Check {
    /// `by`: the chat of the agent that checks, once it is there. `tip`: the commit it sees.
    Running {
        by: Option<u64>,
        tip: String,
    },
    Done {
        verdict: Verdict,
        tip: String,
    },
}

impl Check {
    pub fn is_running(&self) -> bool {
        matches!(self, Check::Running { .. })
    }
}

impl AgentChats {
    /// Has the changes in chat `id`'s copy, as last looked at, checked by `agent`. `task`:
    /// what was to be done. Returns whether the check began.
    pub(super) fn start_check(
        &mut self,
        id: u64,
        task: String,
        agent: SharedString,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) -> bool {
        let place = match self.place(cx) {
            Ok(place) => place,
            Err(why) => {
                self.say(why, cx);
                return false;
            }
        };
        let Some(chat) = self.chat_mut(id) else {
            return false;
        };
        if chat.check.as_ref().is_some_and(Check::is_running) {
            return false;
        }
        let (Some(copy), Some(work)) = (chat.copy.clone(), chat.review.clone()) else {
            return false;
        };
        chat.check = Some(Check::Running {
            by: None,
            tip: work.tip.clone(),
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (base, tip) = (work.base.clone(), work.tip.clone());
            let changes = cx
                .background_spawn(async move {
                    let cancel = Cancel::default();
                    copies::changes(
                        &place.git,
                        &place.root,
                        &base,
                        &tip,
                        split::MAX_DIFF,
                        &cancel,
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                let changes = match changes {
                    Ok(changes) => changes,
                    Err(err) => {
                        this.say(format!("The changes can't be checked: {err}"), cx);
                        return this.check_failed(id, cx);
                    }
                };
                let files: Vec<_> = work.files.iter().map(|f| f.path.display()).collect();
                let prompt = split::check_prompt(&task, &work.base, &files, changes.as_deref());
                this.in_window(window, cx, move |this, window, cx| {
                    let waits = this.chat_mut(id).is_some_and(|chat| {
                        matches!(&chat.check, Some(Check::Running { by: None, .. }))
                    });
                    if !waits {
                        return;
                    }
                    let shown = this.panel().clone();
                    let (by, panel) = this.seat(Seat::Look { copy, of: id }, cx);
                    if let Some(chat) = this.chat_mut(id) {
                        chat.check = Some(Check::Running {
                            by: Some(by),
                            tip: work.tip,
                        });
                    }
                    panel.update(cx, |p, cx| {
                        p.take_agents(&shown, cx);
                        p.assign(Role::Reads, prompt);
                        p.begin_agent(agent, window, cx);
                    });
                    cx.notify();
                });
            })
            .ok();
        })
        .detach();
        true
    }

    /// The agent in chat `by`, which checks chat `of`, finished or stopped.
    pub(super) fn check_over(&mut self, by: u64, of: u64, end: TurnEnd, cx: &mut Context<Self>) {
        let answer = match (end, self.chat_mut(by)) {
            (TurnEnd::Done, Some(chat)) => chat.panel.read(cx).answer(),
            _ => String::new(),
        };
        let verdict = split::read_verdict(&answer);
        let clear = verdict != Verdict::Unclear;
        if let Some(chat) = self.chat_mut(of)
            && let Some(Check::Running { tip, .. } | Check::Done { tip, .. }) = &chat.check
        {
            let tip = tip.clone();
            chat.check = Some(Check::Done { verdict, tip });
        }
        // What it said is in the verdict; otherwise the user has to read it.
        if clear {
            self.drop_chat(by, cx);
        }
        self.team_checked(of, cx);
        cx.notify();
    }

    /// No check came about, or it was closed.
    pub(super) fn check_failed(&mut self, of: u64, cx: &mut Context<Self>) {
        if let Some(chat) = self.chat_mut(of) {
            chat.check = None;
        }
        self.team_checked(of, cx);
        cx.notify();
    }

    /// Passes on to chat `id`'s agent what was found in its work.
    pub(super) fn send_findings(&mut self, id: u64, cx: &mut Context<Self>) -> bool {
        let Some(chat) = self.chat_mut(id) else {
            return false;
        };
        let Some(Check::Done {
            verdict: Verdict::Problems(findings),
            ..
        }) = &chat.check
        else {
            return false;
        };
        let text = split::fix_prompt(findings);
        let sent = chat.panel.update(cx, |p, cx| p.tell(&text, cx));
        if sent {
            chat.check = None;
        }
        cx.notify();
        sent
    }
}
