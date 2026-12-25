//! The bottom panel (Problems, the integrated terminals and Processes): showing, hiding,
//! switching views, resizing, and the terminal commands that act on the whole panel.

use gpui::{DragMoveEvent, div, prelude::*, px};

use super::*;
use crate::actions::{ShowDebugConsole, ShowOutput, ShowProblems, ShowProcesses, terminal as term};
use crate::debug_console::{DebugConsole, DebugConsoleEvent};
use crate::language_servers::ProblemAt;
use crate::output::{OutputEvent, OutputView};
use crate::panel_tabs::{PanelView, SwitchView};
use crate::problems_view::{ProblemsEvent, ProblemsView};
use crate::processes_view::{ProcessesEvent, ProcessesView};
use crate::terminal_panel::{PanelEvent, TerminalPanel};

/// Default and smallest panel height, at 100% zoom.
pub(super) const DEFAULT_PANEL_HEIGHT: f32 = 260.0;
pub(super) const MIN_HEIGHT: f32 = 90.0;

/// Dragged while resizing the panel by its top edge.
pub(super) struct PanelResize;

impl Render for PanelResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// Space the editor keeps above the panel, at 100% zoom.
const MIN_EDITOR_HEIGHT: f32 = 120.;

impl Workspace {
    /// The terminal panel, made the first time it is needed.
    pub(super) fn terminal_panel(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TerminalPanel> {
        if let Some((panel, _)) = &self.terminal_panel {
            return panel.clone();
        }
        let panel = cx.new(TerminalPanel::new);
        let subscriptions = [
            cx.subscribe_in(&panel, window, |this, _, event, window, cx| match event {
                // The last terminal closed (or the panel's close button): only when
                // the panel shows the terminals, not when closed from Processes.
                PanelEvent::Hide if this.panel_view == PanelView::Terminal => {
                    this.hide_panel(window, cx)
                }
                PanelEvent::Hide => {}
                PanelEvent::Message(message) => this.show_message(message.clone(), cx),
                PanelEvent::CodeRunChanged => cx.notify(),
            }),
            cx.subscribe_in(&panel, window, |this, _, event: &SwitchView, window, cx| {
                this.switch_panel_view(event.0, window, cx)
            }),
        ];
        self.terminal_panel = Some((panel.clone(), subscriptions));
        if let Some((view, _)) = &self.processes_view {
            let weak = panel.downgrade();
            view.update(cx, |view, _| view.set_terminals(weak));
        }
        panel
    }

    /// The Processes view, made the first time it is needed.
    fn processes_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ProcessesView> {
        if let Some((view, _)) = &self.processes_view {
            return view.clone();
        }
        let scm = self.source_control.downgrade();
        let terminals = self.terminal_panel.as_ref().map(|(p, _)| p.downgrade());
        let view = cx.new(|cx| {
            let mut view = ProcessesView::new(scm, cx);
            if let Some(terminals) = terminals {
                view.set_terminals(terminals);
            }
            view
        });
        let subscriptions = [
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                ProcessesEvent::Hide => this.hide_panel(window, cx),
            }),
            cx.subscribe_in(&view, window, |this, _, event: &SwitchView, window, cx| {
                this.switch_panel_view(event.0, window, cx)
            }),
        ];
        self.processes_view = Some((view.clone(), subscriptions));
        view
    }

    /// Shows the Processes view and focuses it.
    fn show_processes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.processes_view(window, cx);
        self.panel_view = PanelView::Processes;
        self.panel_visible = true;
        window.focus(&view.focus_handle(cx), cx);
        cx.notify();
    }

    /// Shows the Output view, made the first time it is needed, and focuses it.
    fn show_output(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = match &self.output_view {
            Some((view, _)) => view.clone(),
            None => {
                let view = cx.new(OutputView::new);
                let subscriptions = [
                    cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                        OutputEvent::Hide => this.hide_panel(window, cx),
                    }),
                    cx.subscribe_in(&view, window, |this, _, event: &SwitchView, window, cx| {
                        this.switch_panel_view(event.0, window, cx)
                    }),
                ];
                self.output_view = Some((view.clone(), subscriptions));
                view
            }
        };
        self.panel_view = PanelView::Output;
        self.panel_visible = true;
        window.focus(&view.focus_handle(cx), cx);
        cx.notify();
    }

    pub(super) fn show_output_channel(
        &mut self,
        name: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.show_output(window, cx);
        if let Some((view, _)) = &self.output_view {
            view.update(cx, |view, cx| view.show_channel(name, cx));
        }
    }

    /// The Debug Console, made the first time it is needed.
    fn debug_console(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<DebugConsole> {
        if let Some((view, _)) = &self.debug_console {
            return view.clone();
        }
        let view = cx.new(DebugConsole::new);
        let subscriptions = [
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                DebugConsoleEvent::Hide => this.hide_panel(window, cx),
            }),
            cx.subscribe_in(&view, window, |this, _, event: &SwitchView, window, cx| {
                this.switch_panel_view(event.0, window, cx)
            }),
        ];
        self.debug_console = Some((view.clone(), subscriptions));
        view
    }

    /// Shows the Debug Console; `focus` puts the cursor in its input line.
    pub(super) fn show_debug_console(
        &mut self,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let view = self.debug_console(window, cx);
        self.panel_view = PanelView::DebugConsole;
        self.panel_visible = true;
        if focus {
            window.focus(&view.focus_handle(cx), cx);
        }
        cx.notify();
    }

    /// The Problems view, made the first time it is needed.
    fn problems_view(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<ProblemsView> {
        if let Some((view, _)) = &self.problems_view {
            return view.clone();
        }
        let root = self.root(cx);
        let view = cx.new(|cx| ProblemsView::new(root, cx));
        let subscriptions = [
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                ProblemsEvent::Hide => this.hide_panel(window, cx),
                ProblemsEvent::Open { path, at } => this.open_problem(path, at.clone(), window, cx),
            }),
            cx.subscribe_in(&view, window, |this, _, event: &SwitchView, window, cx| {
                this.switch_panel_view(event.0, window, cx)
            }),
        ];
        self.problems_view = Some((view.clone(), subscriptions));
        view
    }

    /// Shows the Problems view and focuses it.
    fn show_problems(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let view = self.problems_view(window, cx);
        self.panel_view = PanelView::Problems;
        self.panel_visible = true;
        window.focus(&view.focus_handle(cx), cx);
        cx.notify();
    }

    /// Ctrl+Shift+M (and the problem counts in the status bar): show the Problems
    /// view, or hide the panel when it is showing it already.
    pub(super) fn toggle_problems(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_visible && self.panel_view == PanelView::Problems {
            self.hide_panel(window, cx);
        } else {
            self.show_problems(window, cx);
        }
    }

    fn switch_panel_view(&mut self, view: PanelView, window: &mut Window, cx: &mut Context<Self>) {
        match view {
            PanelView::Problems => self.show_problems(window, cx),
            PanelView::Output => self.show_output(window, cx),
            PanelView::DebugConsole => self.show_debug_console(true, window, cx),
            PanelView::Terminal => self.show_terminal(false, window, cx),
            PanelView::Processes => self.show_processes(window, cx),
        }
    }

    /// Opens the file a problem is in and puts the cursor at its start.
    fn open_problem(
        &mut self,
        path: &Path,
        at: ProblemAt,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(point) = self.current_nav_point(cx) {
            self.push_nav(point);
        }
        let target = text::normalize_path(path);
        self.navigating = true;
        self.open_path_then(path, window, cx, move |this, window, cx| {
            if this.active_tab().path(cx).as_deref() != Some(target.as_path()) {
                return;
            }
            let Some(editor) = this.active_editor(cx) else {
                return;
            };
            editor.update(cx, |e, cx| {
                let offset = problem_offset(e, &at, cx);
                e.center_cursor = true;
                e.select_range(offset..offset, window, cx);
            });
        });
        self.navigating = false;
    }

    /// Shows the panel and focuses a terminal, starting one if there is none (or if
    /// `new` is set).
    fn show_terminal(&mut self, new: bool, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.terminal_panel(window, cx);
        let cwd = self.root(cx);
        self.panel_visible = true;
        self.panel_view = PanelView::Terminal;
        panel.update(cx, |panel, cx| {
            panel.cwd = cwd.clone();
            if new || panel.is_empty() {
                panel.new_terminal(cwd, window, cx);
            } else {
                panel.focus_active(window, cx);
            }
        });
        cx.notify();
    }

    fn hide_panel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let had_focus = self.panel_has_focus(window, cx);
        self.panel_visible = false;
        if had_focus {
            self.focus_active(window, cx);
        }
        cx.notify();
    }

    /// Whether the view the panel shows has focus.
    fn panel_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.panel_visible
            && match self.panel_view {
                PanelView::Terminal => self
                    .terminal_panel
                    .as_ref()
                    .is_some_and(|(panel, _)| panel.read(cx).has_focus(window, cx)),
                PanelView::Problems => self
                    .problems_view
                    .as_ref()
                    .is_some_and(|(view, _)| view.read(cx).has_focus(window, cx)),
                PanelView::Processes => self
                    .processes_view
                    .as_ref()
                    .is_some_and(|(view, _)| view.read(cx).has_focus(window, cx)),
                PanelView::Output => self
                    .output_view
                    .as_ref()
                    .is_some_and(|(view, _)| view.read(cx).has_focus(window, cx)),
                PanelView::DebugConsole => self
                    .debug_console
                    .as_ref()
                    .is_some_and(|(view, _)| view.read(cx).has_focus(window, cx)),
            }
    }

    /// Whether a terminal has focus (the panel may show Problems instead).
    fn terminal_has_focus(&self, window: &Window, cx: &App) -> bool {
        self.panel_visible
            && self.panel_view == PanelView::Terminal
            && self.panel_has_focus(window, cx)
    }

    /// Ctrl+`: focus the terminal, or hide the panel when a terminal already has focus.
    fn toggle_terminal(&mut self, _: &term::Toggle, window: &mut Window, cx: &mut Context<Self>) {
        if self.terminal_has_focus(window, cx) {
            self.hide_panel(window, cx);
        } else {
            self.show_terminal(false, window, cx);
        }
    }

    /// Ctrl+J: show or hide the panel, with the view it showed last.
    fn toggle_panel(&mut self, _: &term::TogglePanel, window: &mut Window, cx: &mut Context<Self>) {
        if self.panel_visible {
            self.hide_panel(window, cx);
        } else {
            self.switch_panel_view(self.panel_view, window, cx);
        }
    }

    pub(super) fn toggle_panel_button(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.toggle_panel(&term::TogglePanel, window, cx);
    }

    fn kill_terminal(&mut self, _: &term::Kill, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.terminal_panel.as_ref().map(|(p, _)| p.clone()) {
            panel.update(cx, |panel, cx| panel.kill_active(window, cx));
        }
    }

    fn cycle_terminal(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(panel) = self.terminal_panel.as_ref().map(|(p, _)| p.clone()) {
            panel.update(cx, |panel, cx| panel.cycle(forward, window, cx));
        }
    }

    /// New terminals start in the open folder; problems are shown relative to it.
    pub(super) fn panel_folder_changed(&mut self, cx: &mut Context<Self>) {
        let cwd = self.root(cx);
        if let Some((view, _)) = &self.problems_view {
            view.update(cx, |view, cx| {
                view.set_root(cwd.clone());
                cx.notify();
            });
        }
        if let Some((panel, _)) = &self.terminal_panel {
            panel.update(cx, |panel, _| panel.cwd = cwd);
        }
    }

    pub(super) fn register_panel_actions(&self, d: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        d.on_action(
            cx.listener(|this, _: &ShowProblems, window, cx| this.toggle_problems(window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &ShowProcesses, window, cx| this.show_processes(window, cx)),
        )
        .on_action(cx.listener(|this, _: &ShowOutput, window, cx| {
            if this.panel_visible && this.panel_view == PanelView::Output {
                this.hide_panel(window, cx);
            } else {
                this.show_output(window, cx);
            }
        }))
        .on_action(cx.listener(|this, _: &ShowDebugConsole, window, cx| {
            if this.panel_visible
                && this.panel_view == PanelView::DebugConsole
                && this.panel_has_focus(window, cx)
            {
                this.hide_panel(window, cx);
            } else {
                this.show_debug_console(true, window, cx);
            }
        }))
        .on_action(
            cx.listener(|this, _: &crate::actions::ToggleInlineDiff, _, cx| {
                this.toggle_inline_diff(cx)
            }),
        )
        .on_action(
            cx.listener(|this, _: &crate::actions::ToggleHideUnchanged, _, cx| {
                this.toggle_hide_unchanged(cx)
            }),
        )
        .on_action(cx.listener(Self::toggle_terminal))
        .on_action(cx.listener(Self::toggle_panel))
        .on_action(cx.listener(Self::kill_terminal))
        .on_action(
            cx.listener(|this, _: &term::New, window, cx| this.show_terminal(true, window, cx)),
        )
        .on_action(
            cx.listener(|this, _: &term::Focus, window, cx| this.show_terminal(false, window, cx)),
        )
        .on_action(cx.listener(|this, _: &term::FocusNext, window, cx| {
            this.cycle_terminal(true, window, cx)
        }))
        .on_action(cx.listener(|this, _: &term::FocusPrevious, window, cx| {
            this.cycle_terminal(false, window, cx)
        }))
    }

    /// Resizes the panel while its top edge is dragged; `bounds` is the area the editor
    /// and panel share.
    fn resize_panel(
        &mut self,
        event: &DragMoveEvent<PanelResize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scale = f32::from(window.rem_size()) / theme::BASE_REM;
        let bounds = event.bounds;
        let wanted = f32::from(bounds.bottom() - event.event.position.y) / scale;
        let max = (f32::from(bounds.size.height) / scale - MIN_EDITOR_HEIGHT).max(MIN_HEIGHT);
        let height = wanted.clamp(MIN_HEIGHT, max);
        if (self.panel_height - height).abs() >= 0.5 {
            self.panel_height = height;
            cx.notify();
        }
    }

    /// The editor area with the panel below it.
    pub(super) fn render_editor_and_panel(
        &self,
        editor_area: gpui::AnyElement,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let panel: Option<gpui::AnyView> = match self.panel_view {
            _ if !self.panel_visible => None,
            PanelView::Terminal => self.terminal_panel.as_ref().map(|(p, _)| p.clone().into()),
            PanelView::Problems => self.problems_view.as_ref().map(|(v, _)| v.clone().into()),
            PanelView::Processes => self.processes_view.as_ref().map(|(v, _)| v.clone().into()),
            PanelView::Output => self.output_view.as_ref().map(|(v, _)| v.clone().into()),
            PanelView::DebugConsole => self.debug_console.as_ref().map(|(v, _)| v.clone().into()),
        };
        let height = self.panel_height;
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .on_drag_move(cx.listener(Self::resize_panel))
            .child(editor_area)
            .when_some(panel, |d, panel| {
                d.child(
                    div()
                        .id("panel-resize")
                        .flex_none()
                        .h(px(4.))
                        .w_full()
                        .border_t_1()
                        .border_color(theme::border())
                        .cursor_row_resize()
                        .hover(|d| d.bg(theme::focus_border()))
                        .on_drag(PanelResize, |_, _, _, cx| cx.new(|_| PanelResize)),
                )
                .child(div().flex_none().h(scaled(height)).child(panel))
            })
    }
}

/// The char offset in `editor` where a problem starts: its current place when the
/// file was open when it was listed, else the server's position in the text now.
fn problem_offset(editor: &editor::Editor, at: &ProblemAt, cx: &App) -> usize {
    let rope = editor.rope();
    let len = rope.len_chars();
    match at {
        ProblemAt::Open {
            buffer,
            index,
            line,
            col,
        } => {
            let live = (buffer.entity_id() == editor.buffer().entity_id())
                .then(|| editor.buffer().read(cx).diagnostics().get(*index))
                .flatten()
                .map(|d| d.range.start.min(len));
            live.unwrap_or_else(|| {
                let line = (*line).min(rope.len_lines().saturating_sub(1));
                let start = rope.line_to_char(line);
                let end = if line + 1 < rope.len_lines() {
                    rope.line_to_char(line + 1) - 1
                } else {
                    len
                };
                start + (*col).min(end - start)
            })
        }
        ProblemAt::Closed { range, encoding } => {
            lsp::position::range_from_lsp(rope, *range, *encoding)
                .start
                .min(len)
        }
    }
}
