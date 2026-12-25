//! Status bar items of plugins: what some of their commands say about the document in view.
//!
//! They run when the document, its text or the cursor has rested for a moment, never on a
//! key press, and only if something is different from the last time. While they run no
//! second round starts; one follows if it is needed by then. So however slow a plugin is,
//! typing doesn't wait for it, and there is never a queue.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use ::plugins::{Input, Plugin, StatusItem};
use gpui::{AnyElement, App, ClickEvent, Context, EntityId, SharedString, Task, div, prelude::*};
use ui::theme;

use super::Workspace;
use super::plugins::CHANNEL;
use crate::debugger::console::Kind;
use crate::extensions::Extensions;
use crate::output::Output;
use crate::plugins::{self, PluginCommand};

/// How long the document and the cursor must rest.
const DELAY: Duration = Duration::from_millis(400);
/// Larger documents have no items: each round copies the text.
const MAX_BYTES: usize = 1024 * 1024;
/// Longest text of an item, in characters.
const MAX_CHARS: usize = 40;
/// An item that fails this often in a row is not run again until the plugins change.
const MAX_FAILURES: u8 = 3;

/// What the items were worked out for.
#[derive(Clone, PartialEq)]
struct Subject {
    editor: EntityId,
    buffer: EntityId,
    version: u64,
    language: &'static str,
    selected: (usize, usize),
    cursors: usize,
}

#[derive(Default)]
pub(super) struct PluginStatus {
    plugins: Option<Arc<[Plugin]>>,
    subject: Option<Subject>,
    shown: Vec<Shown>,
    /// Failures in a row, by plugin and command.
    failures: HashMap<(String, String), u8>,
    running: bool,
    /// The subject changed while they ran.
    again: bool,
    task: Option<Task<()>>,
}

struct Shown {
    text: SharedString,
    tooltip: SharedString,
    click: Option<PluginCommand>,
}

/// The items of one plugin, which run one after the other in its helper.
type Round = (Plugin, Vec<StatusItem>);
type Said = Result<Option<String>, String>;

impl Workspace {
    /// Keeps the items current (called on every render: cheap when nothing changed).
    pub(super) fn sync_plugin_status(&mut self, cx: &mut Context<Self>) {
        let store = Extensions::global(cx).filter(|s| s.read(cx).has_status_items());
        let Some(plugins) = store.map(|s| s.read(cx).plugins()) else {
            if self.plugin_status.plugins.is_some() {
                self.plugin_status = PluginStatus::default();
            }
            return;
        };
        let state = &self.plugin_status;
        if !(state.plugins.as_ref()).is_some_and(|known| Arc::ptr_eq(known, &plugins)) {
            // Not only the parts that depend on them: a plugin may be another one now.
            self.plugin_status = PluginStatus {
                plugins: Some(plugins),
                ..PluginStatus::default()
            };
        }
        let subject = self.active_editor(cx).map(|editor| {
            let e = editor.read(cx);
            let selections = e.selections();
            let main = selections.primary().range();
            Subject {
                editor: editor.entity_id(),
                buffer: e.buffer().entity_id(),
                version: e.version(),
                language: e.language_name(cx),
                selected: (main.start, main.end),
                cursors: selections.all().len(),
            }
        });
        let state = &mut self.plugin_status;
        if state.subject == subject {
            return;
        }
        let buffer = |s: &Option<Subject>| s.as_ref().map(|s| s.buffer);
        if buffer(&state.subject) != buffer(&subject) {
            // What they say about another document would be wrong here.
            state.shown.clear();
        }
        state.subject = subject;
        if state.running {
            state.again = true;
        } else {
            self.plan_plugin_status(cx);
        }
    }

    /// Starts a round after a moment without changes: planning again replaces the plan.
    fn plan_plugin_status(&mut self, cx: &mut Context<Self>) {
        self.plugin_status.task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DELAY).await;
            let Ok(Some((subject, rounds, input, trusted))) =
                this.update(cx, |this, cx| this.plugin_status_round(cx))
            else {
                return;
            };
            // Different plugins side by side, each in its own helper.
            let rounds = rounds
                .into_iter()
                .map(move |round| run_round(round, trusted.clone(), input.clone()));
            let said = cx
                .background_spawn(async { futures::future::join_all(rounds).await })
                .await;
            this.update(cx, |this, cx| {
                this.plugin_status_done(&subject, said, cx);
            })
            .ok();
        }));
    }

    /// What to run now, if anything.
    fn plugin_status_round(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(Subject, Vec<Round>, Input, Option<PathBuf>)> {
        let input = self.plugin_status_input(cx);
        let state = &mut self.plugin_status;
        let (plugins, subject) = (state.plugins.clone()?, state.subject.clone()?);
        let rounds: Vec<Round> = match &input {
            Some(input) => (plugins.iter())
                .filter_map(|plugin| {
                    let items = plugin.manifest.status.iter().filter(|item| {
                        let key = (plugin.manifest.id.clone(), item.command.clone());
                        item.is_for(&input.language)
                            && state.failures.get(&key).is_none_or(|n| *n < MAX_FAILURES)
                    });
                    let items: Vec<_> = items.cloned().collect();
                    (!items.is_empty()).then(|| (plugin.clone(), items))
                })
                .collect(),
            None => Vec::new(),
        };
        if rounds.is_empty() {
            if !state.shown.is_empty() {
                state.shown.clear();
                cx.notify();
            }
            return None;
        }
        state.running = true;
        Some((subject, rounds, input?, self.trusted_root(cx)))
    }

    fn plugin_status_input(&self, cx: &App) -> Option<Input> {
        let editor = self.active_editor(cx)?;
        let editor = editor.read(cx);
        if editor.buffer().read(cx).doc().rope.len_bytes() > MAX_BYTES {
            return None;
        }
        let root = self.root(cx);
        let path = self.active_tab().path(cx);
        let file = path.map(|path| plugins::file_name(&path, root.as_deref()));
        plugins::input(editor, file, cx)
    }

    fn plugin_status_done(
        &mut self,
        subject: &Subject,
        said: Vec<(Round, Vec<Said>)>,
        cx: &mut Context<Self>,
    ) {
        let state = &mut self.plugin_status;
        state.running = false;
        let same = (state.subject.as_ref()).is_some_and(|s| s.buffer == subject.buffer);
        let mut shown = Vec::new();
        for ((plugin, items), said) in said {
            let manifest = &plugin.manifest;
            for (item, said) in items.into_iter().zip(said) {
                let key = (manifest.id.clone(), item.command.clone());
                let text = match said {
                    Ok(text) => {
                        state.failures.remove(&key);
                        text
                    }
                    Err(problem) => {
                        let failures = state.failures.entry(key).or_default();
                        *failures += 1;
                        let mut line =
                            format!("The status item \u{201c}{}\u{201d}: {problem}", item.title);
                        if *failures >= MAX_FAILURES {
                            line.push_str(" It failed too often and is off until you restart.");
                        }
                        Output::write(CHANNEL, &line, Kind::Info, cx);
                        None
                    }
                };
                let Some(text) = text else { continue };
                shown.push(Shown {
                    text: text.chars().take(MAX_CHARS).collect::<String>().into(),
                    tooltip: format!("{}: {}", manifest.name, item.title).into(),
                    click: item.click.map(|command| PluginCommand {
                        plugin: manifest.id.clone().into(),
                        command: command.into(),
                    }),
                });
            }
        }
        if same {
            state.shown = shown;
            cx.notify();
        }
        if std::mem::take(&mut state.again) {
            self.plan_plugin_status(cx);
        }
    }

    pub(super) fn plugin_status_items(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let items = self.plugin_status.shown.iter().enumerate();
        items
            .map(|(i, item)| {
                let tooltip = item.tooltip.clone();
                div()
                    .id(("status-plugin", i))
                    .px_1()
                    .rounded_sm()
                    .tooltip(move |_, cx| ui::tooltip(tooltip.clone(), cx))
                    .when_some(item.click.clone(), |d, command| {
                        d.cursor_pointer()
                            .hover(|d| d.bg(theme::status_bar_hover()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.run_plugin(&command, window, cx)
                            }))
                    })
                    .child(item.text.clone())
                    .into_any_element()
            })
            .collect()
    }
}

async fn run_round(
    (plugin, items): Round,
    trusted: Option<PathBuf>,
    input: Input,
) -> (Round, Vec<Said>) {
    let mut said = Vec::with_capacity(items.len());
    for item in &items {
        let command = item.command.clone();
        let done = plugins::run(plugin.clone(), command, trusted.clone(), input.clone()).await;
        said.push(done.and_then(|outcome| match outcome.edits.is_empty() {
            true => Ok(outcome.message),
            false => Err("it may not change the text.".into()),
        }));
    }
    ((plugin, items), said)
}
