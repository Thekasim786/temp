//! Clicking a code lens.

use editor::{Editor, LensAction};
use gpui::{AppContext, Context, Entity, Window};

use super::peek::PeekKind;
use super::*;
use crate::language_servers::{LanguageServers, LensCommand, LocationKind, Runnable};
use crate::panel_tabs::PanelView;
use crate::run_code::{self, Plan};

impl Workspace {
    pub(super) fn run_lens(
        &mut self,
        editor: &Entity<Editor>,
        action: &LensAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let command = servers.read(cx).lens_command(action);
        match command {
            Err(err) => self.notify_message(err, cx),
            Ok(LensCommand::Places {
                line,
                places,
                implementations,
            }) => {
                let kind = match implementations {
                    true => PeekKind::Locations(LocationKind::Implementation),
                    false => PeekKind::References,
                };
                if places.is_empty() {
                    return self.notify_message(format!("No {} found.", kind.noun()), cx);
                }
                self.show_peek(editor.clone(), kind, places, line, window, cx)
            }
            Ok(LensCommand::Run(runnable)) => self.run_runnable(runnable, window, cx),
            Ok(LensCommand::Server(command)) => {
                let title = command.title.clone();
                let server = action.server;
                let running = servers.update(cx, |s, cx| s.execute_command(server, command, cx));
                cx.spawn(async move |this, cx| {
                    if let Err(err) = running.await {
                        this.update(cx, |this, cx| {
                            this.notify_message(format!("{title}: {err}"), cx)
                        })
                        .ok();
                    }
                })
                .detach();
            }
        }
    }

    /// Runs it in Run Code's terminal. Its server runs, so the folder is trusted.
    fn run_runnable(&mut self, runnable: Runnable, window: &mut Window, cx: &mut Context<Self>) {
        if !self.save_before_task(cx) {
            return self.show_message(
                "Some files could not be saved, so nothing was run.".into(),
                cx,
            );
        }
        cx.spawn_in(window, async move |this, cx| {
            let found = cx
                .background_spawn(async move {
                    let helper = super::run_code::helper_path()?;
                    let cargo = procs::find_program("cargo").ok_or("cargo was not found.")?;
                    let plan = Plan {
                        steps: vec![(cargo, runnable.args)],
                        cwd: runnable.cwd,
                    };
                    Ok::<_, String>((helper, plan, runnable.label))
                })
                .await;
            this.update_in(cx, |this, window, cx| match found {
                Ok((helper, plan, label)) => {
                    let program = ::terminal::Shell {
                        name: format!("Run: {label}"),
                        program: helper,
                        args: run_code::helper_args(&plan),
                    };
                    let panel = this.terminal_panel(window, cx);
                    this.panel_visible = true;
                    this.panel_view = PanelView::Terminal;
                    panel.update(cx, |p, cx| p.run_code(program, plan.cwd, window, cx));
                    cx.notify();
                }
                Err(problem) => this.show_message(problem, cx),
            })
            .ok();
        })
        .detach();
    }
}
