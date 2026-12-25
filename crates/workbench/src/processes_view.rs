//! The PROCESSES view in the bottom panel: Knurl itself and the programs it
//! started (language servers, terminal shells, the git command running), with the
//! memory and processor share each uses together with everything it started.
//!
//! Measuring runs on a background thread every two seconds, and only while the
//! view is on screen: the loop stops when a sample finds the view was not drawn
//! since the one before.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use gpui::{
    App, ClickEvent, Context, EntityId, EventEmitter, FocusHandle, Focusable, SharedString, Task,
    WeakEntity, Window, div, prelude::*, svg,
};
use ui::Icon;
use ui::theme::{self, scaled};

use crate::language_servers::LanguageServers;
use crate::panel_tabs::{PanelView, SwitchView, view_tabs};
use crate::source_control::SourceControl;
use crate::terminal_panel::TerminalPanel;

/// Time between samples.
const INTERVAL: Duration = Duration::from_secs(2);
const ROW_HEIGHT: f32 = 26.;

pub enum ProcessesEvent {
    Hide,
}

/// What a row is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Kind {
    App,
    Server(u64),
    Terminal(EntityId),
    Git,
}

struct Row {
    kind: Kind,
    name: SharedString,
    detail: SharedString,
    meter: Option<procs::Meter>,
    usage: Option<procs::Usage>,
    /// Share of all processors since the last sample, 0 to 1.
    cpu: Option<f32>,
    /// Whether its buttons show (not while a server is stopping).
    actions: bool,
}

pub struct ProcessesView {
    rows: Vec<Row>,
    /// The processor time each row had at the last sample, to turn into a rate.
    last: HashMap<(Kind, u32), (Duration, Instant)>,
    cores: usize,
    scm: WeakEntity<SourceControl>,
    terminals: Option<WeakEntity<TerminalPanel>>,
    /// Drawn since the last sample (the loop stops when not).
    drawn: bool,
    sampled: bool,
    focus_handle: FocusHandle,
    _sampler: Option<Task<()>>,
}

impl EventEmitter<ProcessesEvent> for ProcessesView {}
impl EventEmitter<SwitchView> for ProcessesView {}

impl Focusable for ProcessesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ProcessesView {
    pub fn new(scm: WeakEntity<SourceControl>, cx: &mut Context<Self>) -> Self {
        Self {
            rows: Vec::new(),
            last: HashMap::new(),
            cores: std::thread::available_parallelism().map_or(1, |n| n.get()),
            scm,
            terminals: None,
            drawn: false,
            sampled: false,
            focus_handle: cx.focus_handle(),
            _sampler: None,
        }
    }

    /// The terminal panel (made the first time a terminal opens).
    pub fn set_terminals(&mut self, panel: WeakEntity<TerminalPanel>) {
        self.terminals = Some(panel);
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// Starts measuring if it is not running (called when drawn).
    fn keep_sampling(&mut self, cx: &mut Context<Self>) {
        self.drawn = true;
        if self._sampler.is_some() {
            return;
        }
        self._sampler = Some(cx.spawn(async move |this, cx| {
            loop {
                let meters = this.update(cx, |view, cx| {
                    if !std::mem::take(&mut view.drawn) {
                        return None;
                    }
                    view.collect(cx);
                    Some(
                        view.rows
                            .iter()
                            .filter_map(|r| r.meter.clone())
                            .collect::<Vec<_>>(),
                    )
                });
                let Ok(Some(meters)) = meters else {
                    break;
                };
                let usage = cx
                    .background_spawn(async move { procs::measure(&meters) })
                    .await;
                if this
                    .update(cx, |view, cx| view.apply(usage, Instant::now(), cx))
                    .is_err()
                {
                    return;
                }
                cx.background_executor().timer(INTERVAL).await;
            }
            this.update(cx, |view, _| view._sampler = None).ok();
        }));
    }

    /// Lists what runs now (usage is filled in by the next [`Self::apply`]).
    fn collect(&mut self, cx: &App) {
        let mut rows = vec![Row {
            kind: Kind::App,
            name: "Knurl".into(),
            detail: "The editor itself, all windows".into(),
            meter: Some(procs::Meter::current()),
            usage: None,
            cpu: None,
            actions: false,
        }];
        if let Some(servers) = LanguageServers::global(cx) {
            for s in servers.read(cx).servers() {
                let root = s.root.file_name().map_or_else(
                    || s.root.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let files = match s.files {
                    1 => "1 open file".to_string(),
                    n => format!("{n} open files"),
                };
                rows.push(Row {
                    kind: Kind::Server(s.id),
                    name: s.name.into(),
                    detail: format!("Language server · {root} · {files} · {}", s.state).into(),
                    meter: s.meter,
                    usage: None,
                    cpu: None,
                    actions: !s.stopping,
                });
            }
        }
        if let Some(panel) = self.terminals.as_ref().and_then(|t| t.upgrade()) {
            for (id, title, meter) in panel.read(cx).terminals(cx) {
                rows.push(Row {
                    kind: Kind::Terminal(id),
                    name: format!("Terminal {title}").into(),
                    detail: if meter.is_some() {
                        "Shell, with the programs started in it".into()
                    } else {
                        "Exited".into()
                    },
                    meter,
                    usage: None,
                    cpu: None,
                    actions: true,
                });
            }
        }
        if let Some(busy) = self.scm.upgrade().and_then(|s| s.read(cx).busy()) {
            rows.push(Row {
                kind: Kind::Git,
                name: "git".into(),
                detail: format!("Source Control: {busy} (not measured: it runs briefly)").into(),
                meter: None,
                usage: None,
                cpu: None,
                actions: true,
            });
        }
        // Usage stays on screen until the new sample arrives.
        for row in &mut rows {
            if let Some(old) = self.rows.iter().find(|r| r.kind == row.kind) {
                row.usage = old.usage;
                row.cpu = old.cpu;
            }
        }
        self.rows = rows;
    }

    /// Takes a sample (in row order, for the rows with a meter).
    fn apply(&mut self, usage: Vec<Option<procs::Usage>>, now: Instant, cx: &mut Context<Self>) {
        let mut usage = usage.into_iter();
        let mut seen = HashMap::new();
        for row in &mut self.rows {
            let Some(meter) = &row.meter else {
                continue;
            };
            let key = (row.kind, meter.pid());
            row.usage = usage.next().flatten();
            row.cpu = None;
            if let Some(u) = row.usage {
                if let Some(&(cpu, at)) = self.last.get(&key) {
                    row.cpu = Some(procs::cpu_share(cpu, u.cpu, now - at, self.cores));
                }
                seen.insert(key, (u.cpu, now));
            }
        }
        // Rows that are gone are forgotten.
        self.last = seen;
        self.sampled = true;
        cx.notify();
    }

    fn summary(&self) -> String {
        if !self.sampled {
            return "Measuring…".into();
        }
        let memory: u64 = self
            .rows
            .iter()
            .filter_map(|r| r.usage)
            .map(|u| u.memory)
            .sum();
        let cpu: f32 = self.rows.iter().filter_map(|r| r.cpu).sum();
        format!(
            "{} and {} of the processors in all",
            format_memory(memory),
            format_share(cpu)
        )
    }

    fn act(&mut self, kind: Kind, stop: bool, window: &mut Window, cx: &mut Context<Self>) {
        match kind {
            Kind::App => {}
            Kind::Server(id) => {
                if let Some(servers) = LanguageServers::global(cx) {
                    servers.update(cx, |s, cx| {
                        if stop {
                            s.stop_server(id, cx)
                        } else {
                            s.restart_server(id, cx)
                        }
                    });
                }
            }
            Kind::Terminal(id) => {
                if let Some(panel) = self.terminals.as_ref().and_then(|t| t.upgrade()) {
                    panel.update(cx, |p, cx| p.kill(id, window, cx));
                }
            }
            Kind::Git => {
                if let Some(scm) = self.scm.upgrade() {
                    scm.update(cx, |s, cx| s.cancel_running(cx));
                }
            }
        }
        // Show the change now rather than at the next sample.
        self.collect(cx);
        cx.notify();
    }

    fn button(
        id: (&'static str, usize),
        label: &'static str,
        kind: Kind,
        stop: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(id)
            .flex_none()
            .px_2()
            .rounded_sm()
            .cursor_pointer()
            .text_color(theme::suggest_highlight())
            .hover(|d| d.bg(theme::list_hover()))
            .on_click(
                cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.act(kind, stop, window, cx)
                }),
            )
            .child(label)
    }

    fn render_row(&self, ix: usize, row: &Row, cx: &mut Context<Self>) -> impl IntoElement {
        let cell = |w: f32| {
            div()
                .flex_none()
                .w(scaled(w))
                .text_right()
                .text_color(theme::muted_foreground())
        };
        let (cpu, memory) = match (row.meter.is_some(), row.usage) {
            (false, _) => (String::new(), String::new()),
            (true, Some(u)) => (
                row.cpu.map(format_share).unwrap_or_default(),
                format_memory(u.memory),
            ),
            (true, None)
                if self.sampled && cfg!(any(windows, target_os = "linux", target_os = "macos")) =>
            {
                ("ended".into(), String::new())
            }
            (true, None) => (String::new(), String::new()),
        };
        let processes = row
            .usage
            .map(|u| u.processes.to_string())
            .unwrap_or_default();
        let actions = div()
            .flex_none()
            .w(scaled(130.))
            .flex()
            .justify_end()
            .gap_1();
        let actions = match row.kind {
            _ if !row.actions => actions,
            Kind::App => actions,
            Kind::Server(_) => actions
                .child(Self::button(
                    ("proc-restart", ix),
                    "Restart",
                    row.kind,
                    false,
                    cx,
                ))
                .child(Self::button(("proc-stop", ix), "Stop", row.kind, true, cx)),
            Kind::Terminal(_) => {
                actions.child(Self::button(("proc-kill", ix), "Kill", row.kind, true, cx))
            }
            Kind::Git => actions.child(Self::button(
                ("proc-cancel", ix),
                "Cancel",
                row.kind,
                true,
                cx,
            )),
        };
        div()
            .id(("proc-row", ix))
            .h(scaled(ROW_HEIGHT))
            .mx(scaled(ui::LIST_INSET))
            .px(scaled(12.))
            .rounded_sm()
            .flex()
            .items_center()
            .gap_3()
            .whitespace_nowrap()
            .hover(|d| d.bg(theme::list_hover()))
            .child(
                div()
                    .flex_none()
                    .w(scaled(190.))
                    .text_ellipsis()
                    .overflow_hidden()
                    .child(row.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(scaled(12.))
                    .text_color(theme::muted_foreground())
                    .child(row.detail.clone()),
            )
            .child(
                cell(70.).child(
                    row.meter
                        .as_ref()
                        .map(|m| m.pid().to_string())
                        .unwrap_or_default(),
                ),
            )
            .child(cell(80.).child(processes))
            .child(cell(60.).child(cpu))
            .child(cell(80.).child(memory))
            .child(actions)
    }
}

/// "812 KB", "143.2 MB", "1.25 GB".
fn format_memory(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB * KB {
        format!("{:.0} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.2} GB", b / (KB * KB * KB))
    }
}

/// "0%", "0.4%", "12%".
fn format_share(share: f32) -> String {
    let percent = share * 100.0;
    if percent > 0.0 && percent < 10.0 {
        format!("{percent:.1}%")
    } else {
        format!("{percent:.0}%")
    }
}

impl Render for ProcessesView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.keep_sampling(cx);
        if self.rows.is_empty() {
            self.collect(cx);
        }
        let header =
            |label: &'static str, w: f32| div().flex_none().w(scaled(w)).text_right().child(label);
        let rows: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .map(|(ix, row)| self.render_row(ix, row, cx).into_any_element())
            .collect();
        div()
            .track_focus(&self.focus_handle)
            .key_context("ProcessesPanel")
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel_background())
            .child(
                div()
                    .flex_none()
                    .h(scaled(35.))
                    .pl_4()
                    .pr_2()
                    .flex()
                    .items_center()
                    .gap_4()
                    .child(view_tabs(PanelView::Processes, cx))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child(self.summary()),
                    )
                    .child(
                        div()
                            .id("processes-hide")
                            .p(scaled(3.))
                            .rounded_sm()
                            .cursor_pointer()
                            .hover(|d| d.bg(theme::list_hover()))
                            .on_click(
                                cx.listener(|_, _: &ClickEvent, _, cx| {
                                    cx.emit(ProcessesEvent::Hide)
                                }),
                            )
                            .child(
                                svg()
                                    .path(Icon::Close.path())
                                    .size(scaled(16.))
                                    .text_color(theme::foreground()),
                            ),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .h(scaled(22.))
                    .px_4()
                    .flex()
                    .items_center()
                    .gap_3()
                    .text_size(scaled(12.))
                    .text_color(theme::muted_foreground())
                    .child(div().flex_none().w(scaled(190.)).child("Name"))
                    .child(div().flex_1().min_w_0().child("What it is"))
                    .child(header("PID", 70.))
                    .child(header("Processes", 80.))
                    .child(header("CPU", 60.))
                    .child(header("Memory", 80.))
                    .child(div().flex_none().w(scaled(130.))),
            )
            .child(
                div()
                    .id("processes-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .text_size(scaled(13.))
                    .children(rows),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_shares_read_well() {
        assert_eq!(format_memory(812 * 1024), "812 KB");
        assert_eq!(format_memory(150 * 1024 * 1024), "150.0 MB");
        assert_eq!(format_memory(3 * 1024 * 1024 * 1024 / 2), "1.50 GB");
        assert_eq!(format_share(0.0), "0%");
        assert_eq!(format_share(0.004), "0.4%");
        assert_eq!(format_share(0.123), "12%");
    }
}
