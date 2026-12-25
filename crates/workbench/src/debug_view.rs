//! The Run and Debug view in the sidebar: what to start, the session's buttons, and
//! its Variables, Watch, Call Stack and Breakpoints, as one virtualized list.
//!
//! The rows are built from the debugger's state only when that state changes (its
//! generation) or a section is opened or closed; drawing shows only the visible rows.

use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use editor::Breakpoint;
use gpui::{
    App, ClickEvent, Context, EventEmitter, FocusHandle, Focusable, SharedString, Subscription,
    UniformListScrollHandle, Window, div, prelude::*, svg, uniform_list,
};
use ui::Row as _;
use ui::theme::{self, scaled};
use ui::{Icon, chevron, icon_button};

use crate::actions::*;
use crate::debugger::{
    self, Children, Debugger, Session, SessionState, WatchValue, child_key, scope_key, watch_key,
};

const ROW_HEIGHT: f32 = 22.0;
/// Rows listed at most (deeply expanded data is cut with a note).
const MAX_ROWS: usize = 20_000;
const INDENT: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Section {
    Variables,
    Watch,
    CallStack,
    Breakpoints,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Variables => "Variables",
            Section::Watch => "Watch",
            Section::CallStack => "Call Stack",
            Section::Breakpoints => "Breakpoints",
        }
    }
}

#[derive(Clone)]
enum Row {
    Section(Section),
    /// A scope, variable or watch result that may have children.
    Node {
        key: String,
        reference: i64,
        depth: usize,
        name: SharedString,
        value: SharedString,
        expanded: bool,
        /// Watch expressions can be removed.
        watch: Option<usize>,
        error: bool,
    },
    Note {
        depth: usize,
        text: SharedString,
    },
    AddWatch,
    /// One of several sessions.
    Session {
        id: u64,
        name: SharedString,
        state: SharedString,
        focused: bool,
    },
    Thread {
        depth: usize,
        name: SharedString,
        state: SharedString,
    },
    Frame {
        session: u64,
        depth: usize,
        index: usize,
        name: SharedString,
        place: SharedString,
        selected: bool,
    },
    ExceptionFilter {
        index: usize,
        label: SharedString,
        on: bool,
    },
    Breakpoint {
        path: PathBuf,
        breakpoint: Breakpoint,
        name: SharedString,
        detail: SharedString,
    },
}

pub enum DebugViewEvent {
    /// Start the chosen configuration (or the current file).
    Start,
    /// Pick which configuration Start uses.
    PickConfig,
    /// Open launch.json, making one first if there is none.
    OpenLaunchJson,
    OpenLocation {
        path: PathBuf,
        line: usize,
    },
    AddWatch,
}

/// What the folder's launch.json holds, for the configuration chooser.
#[derive(Default)]
pub struct LaunchInfo {
    pub exists: bool,
    pub names: Vec<SharedString>,
    pub problem: Option<SharedString>,
}

pub struct DebugView {
    rows: Vec<Row>,
    built_for: Option<u64>,
    collapsed: HashSet<Section>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
    folder: Option<PathBuf>,
    pub launch: LaunchInfo,
    _observe: Option<Subscription>,
}

impl EventEmitter<DebugViewEvent> for DebugView {}

impl Focusable for DebugView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl DebugView {
    pub fn new(folder: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        let observe = Debugger::global(cx).map(|d| {
            cx.observe(&d, |this, _, cx| {
                this.built_for = None;
                cx.notify();
            })
        });
        let mut view = Self {
            rows: Vec::new(),
            built_for: None,
            collapsed: HashSet::new(),
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
            folder,
            launch: LaunchInfo::default(),
            _observe: observe,
        };
        view.reload_launch(cx);
        view
    }

    pub fn set_folder(&mut self, folder: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.folder != folder {
            self.folder = folder;
            self.built_for = None;
            self.reload_launch(cx);
        }
    }

    /// Reads launch.json again (it was saved, or the folder changed).
    pub fn reload_launch(&mut self, cx: &mut Context<Self>) {
        let Some(folder) = self.folder.clone() else {
            self.launch = LaunchInfo::default();
            cx.notify();
            return;
        };
        cx.spawn(async move |this, cx| {
            let read = cx
                .background_spawn(async move { debugger::read_launch(&folder) })
                .await;
            this.update(cx, |this, cx| {
                this.launch = match read {
                    Ok(None) => LaunchInfo::default(),
                    Ok(Some(file)) => LaunchInfo {
                        exists: true,
                        names: (file.configurations.iter().map(|c| &c.name))
                            .chain(file.compounds.iter().map(|c| &c.name))
                            .map(|name| name.clone().into())
                            .collect(),
                        problem: file.problems.first().cloned().map(Into::into),
                    },
                    Err(err) => LaunchInfo {
                        exists: true,
                        names: Vec::new(),
                        problem: Some(err.into()),
                    },
                };
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn rebuild(&mut self, cx: &App) {
        let Some(debugger) = Debugger::global(cx) else {
            return;
        };
        let d = debugger.read(cx);
        if self.built_for == Some(d.generation) {
            return;
        }
        self.built_for = Some(d.generation);
        let mut rows = Vec::new();
        let session = d.session();
        let stopped = session.is_some_and(|s| s.state == SessionState::Stopped);

        rows.push(Row::Section(Section::Variables));
        if !self.collapsed.contains(&Section::Variables) {
            match session {
                Some(s) if stopped => {
                    for scope in &s.scopes {
                        let key = scope_key(scope);
                        let expanded = d.is_expanded(&key);
                        rows.push(Row::Node {
                            key: key.clone(),
                            reference: scope.variables_reference,
                            depth: 0,
                            name: scope.name.clone().into(),
                            value: SharedString::default(),
                            expanded,
                            watch: None,
                            error: false,
                        });
                        if expanded {
                            push_children(&mut rows, d, scope.variables_reference, &key, 1);
                        }
                    }
                    if s.scopes.is_empty() {
                        rows.push(note(0, "Loading…"));
                    }
                }
                Some(_) => rows.push(note(0, "Shown while the program is paused.")),
                None => rows.push(note(0, "Shown while debugging.")),
            }
        }

        rows.push(Row::Section(Section::Watch));
        if !self.collapsed.contains(&Section::Watch) {
            for (i, expression) in d.watches.iter().enumerate() {
                let key = watch_key(i);
                let expanded = d.is_expanded(&key);
                let value = session
                    .filter(|_| stopped)
                    .and_then(|s| s.watch_values.get(i).cloned());
                let (text, reference, error) = match value {
                    Some(WatchValue::Value(text, reference)) => (text, reference, false),
                    Some(WatchValue::Error(text)) => (text, 0, true),
                    Some(WatchValue::Pending) => ("…".into(), 0, false),
                    None => ("not available".into(), 0, false),
                };
                rows.push(Row::Node {
                    key: key.clone(),
                    reference,
                    depth: 0,
                    name: expression.clone(),
                    value: text,
                    expanded: expanded && reference > 0,
                    watch: Some(i),
                    error,
                });
                if expanded && reference > 0 {
                    push_children(&mut rows, d, reference, &key, 1);
                }
            }
            rows.push(Row::AddWatch);
        }

        rows.push(Row::Section(Section::CallStack));
        if !self.collapsed.contains(&Section::CallStack) {
            let sessions: Vec<&Session> = d.shown_sessions().collect();
            let several = sessions.len() > 1;
            let depth = usize::from(several);
            for s in &sessions {
                let stopped = s.state == SessionState::Stopped;
                let focused = session.is_some_and(|f| f.id == s.id);
                if several {
                    rows.push(Row::Session {
                        id: s.id,
                        name: s.name.clone(),
                        state: s.status(),
                        focused,
                    });
                }
                let threads: Vec<(i64, SharedString)> = if s.threads.is_empty() {
                    s.stopped_thread
                        .map(|t| vec![(t, format!("Thread {t}").into())])
                        .unwrap_or_default()
                } else {
                    s.threads
                        .iter()
                        .map(|t| (t.id, t.name.clone().into()))
                        .collect()
                };
                for (id, name) in threads {
                    let here = s.stopped_thread == Some(id) && stopped;
                    let state: SharedString = if here {
                        s.stop_reason.clone().unwrap_or_else(|| "Paused".into())
                    } else if stopped {
                        "Paused".into()
                    } else {
                        "Running".into()
                    };
                    rows.push(Row::Thread { depth, name, state });
                    if here {
                        for (index, frame) in s.frames.iter().enumerate() {
                            let place = match debugger::frame_code(frame) {
                                Some(_) => {
                                    format!("{}:{}", debugger::frame_file_name(frame), frame.line)
                                }
                                None => "no source".into(),
                            };
                            rows.push(Row::Frame {
                                session: s.id,
                                depth: depth + 1,
                                index,
                                name: frame.name.clone().into(),
                                place: place.into(),
                                selected: focused && index == s.selected_frame,
                            });
                        }
                    }
                }
                if !several && s.state == SessionState::Starting {
                    rows.push(note(0, "Starting…"));
                }
            }
            if sessions.is_empty() {
                let starting = d.is_debugging();
                rows.push(note(
                    0,
                    if starting {
                        "Starting…"
                    } else {
                        "Not debugging."
                    },
                ));
            }
        }

        rows.push(Row::Section(Section::Breakpoints));
        if !self.collapsed.contains(&Section::Breakpoints) {
            if let Some(s) = session {
                for (index, (filter, on)) in s.exception_filters.iter().enumerate() {
                    rows.push(Row::ExceptionFilter {
                        index,
                        label: filter.label.clone().into(),
                        on: *on,
                    });
                }
            }
            let all = d.all_breakpoints(self.folder.as_deref());
            if all.is_empty() {
                rows.push(note(0, "Press F9 or click beside a line number."));
            }
            for (path, list) in all {
                let name: SharedString = path
                    .file_name()
                    .map_or_else(String::new, |n| n.to_string_lossy().into_owned())
                    .into();
                for breakpoint in list {
                    let mut detail = format!("line {}", breakpoint.line + 1);
                    if let Some(c) = &breakpoint.condition {
                        detail.push_str(&format!(" · when {c}"));
                    }
                    if let Some(h) = &breakpoint.hit_condition {
                        detail.push_str(&format!(" · hits {h}"));
                    }
                    if let Some(l) = &breakpoint.log_message {
                        detail.push_str(&format!(" · logs {l}"));
                    }
                    if breakpoint.verified == Some(false) {
                        detail.push_str(" · not placed");
                    }
                    rows.push(Row::Breakpoint {
                        path: path.clone(),
                        breakpoint,
                        name: name.clone(),
                        detail: detail.into(),
                    });
                    if rows.len() >= MAX_ROWS {
                        break;
                    }
                }
            }
        }
        rows.truncate(MAX_ROWS);
        self.rows = rows;
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        range
            .filter_map(|ix| {
                let row = self.rows.get(ix)?.clone();
                let base = div()
                    .id(("debug-row", ix))
                    .w_full()
                    .h(scaled(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_size(scaled(theme::UI_FONT_SIZE));
                Some(self.render_row(base, row, cx))
            })
            .collect()
    }

    fn render_row(
        &mut self,
        base: gpui::Stateful<gpui::Div>,
        row: Row,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let indent = |depth: usize| scaled(8. + INDENT * depth as f32);
        match row {
            Row::Section(section) => {
                let open = !self.collapsed.contains(&section);
                base.list_row(false)
                    .section(section.title(), open)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        if !this.collapsed.remove(&section) {
                            this.collapsed.insert(section);
                        }
                        this.built_for = None;
                        cx.notify();
                    }))
                    .when(section == Section::Breakpoints, |d| {
                        d.child(
                            icon_button("bp-remove-all", Icon::Trash, "Remove All Breakpoints")
                                .on_click(cx.listener(|_, _: &ClickEvent, window, cx| {
                                    cx.stop_propagation();
                                    window.dispatch_action(Box::new(RemoveAllBreakpoints), cx);
                                })),
                        )
                    })
                    .when(section == Section::Watch, |d| {
                        d.child(
                            icon_button("watch-add", Icon::Plus, "Add Expression").on_click(
                                cx.listener(|_, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    cx.emit(DebugViewEvent::AddWatch);
                                }),
                            ),
                        )
                    })
                    .into_any_element()
            }
            Row::Node {
                key,
                reference,
                depth,
                name,
                value,
                expanded,
                watch,
                error,
            } => {
                let expandable = reference > 0;
                base.pl(indent(depth))
                    .list_row(false)
                    .when(!expandable, |d| d.cursor_default())
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        if expandable && let Some(d) = Debugger::global(cx) {
                            let key = key.clone();
                            d.update(cx, |d, cx| d.toggle_expanded(key, reference, cx));
                        }
                    }))
                    .child(if expandable {
                        chevron(expanded).into_any_element()
                    } else {
                        div().flex_none().w(scaled(16.)).into_any_element()
                    })
                    .child(
                        div()
                            .flex_none()
                            .max_w(scaled(140.))
                            .text_ellipsis()
                            .overflow_hidden()
                            .text_color(theme::foreground())
                            .child(name),
                    )
                    .when(!value.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_color(theme::muted_foreground())
                                .child(":"),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .text_ellipsis()
                                .overflow_hidden()
                                .text_color(if error {
                                    theme::console_error()
                                } else {
                                    theme::console_info()
                                })
                                .child(value),
                        )
                    })
                    .when_some(watch, |d, index| {
                        d.child(div().flex_1()).child(
                            icon_button(("watch-remove", index), Icon::Close, "Remove Expression")
                                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                    cx.stop_propagation();
                                    if let Some(d) = Debugger::global(cx) {
                                        d.update(cx, |d, cx| d.remove_watch(index, cx));
                                    }
                                })),
                        )
                    })
                    .into_any_element()
            }
            Row::Note { depth, text } => base
                .pl(indent(depth))
                .child(div().w(scaled(16.)))
                .text_color(theme::muted_foreground())
                .child(text)
                .into_any_element(),
            Row::AddWatch => base
                .pl(indent(0))
                .list_row(false)
                .text_color(theme::muted_foreground())
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(DebugViewEvent::AddWatch)))
                .child(
                    svg()
                        .size(scaled(14.))
                        .path(Icon::Plus.path())
                        .text_color(theme::muted_foreground()),
                )
                .child("Add Expression…")
                .into_any_element(),
            Row::Session {
                id,
                name,
                state,
                focused,
            } => base
                .pl(indent(0))
                .list_row(focused)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if let Some(d) = Debugger::global(cx) {
                        d.update(cx, |d, cx| d.focus_session(id, cx));
                    }
                }))
                .child(
                    svg()
                        .flex_none()
                        .size(scaled(14.))
                        .path(Icon::Debug.path())
                        .text_color(theme::muted_foreground()),
                )
                .child(div().flex_none().child(name))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .text_color(theme::muted_foreground())
                        .child(state),
                )
                .into_any_element(),
            Row::Thread { depth, name, state } => base
                .pl(indent(depth))
                .child(div().w(scaled(16.)))
                .child(div().flex_none().child(name))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .text_color(theme::muted_foreground())
                        .child(state),
                )
                .into_any_element(),
            Row::Frame {
                session,
                depth,
                index,
                name,
                place,
                selected,
            } => base
                .pl(indent(depth))
                .list_row(selected)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if let Some(d) = Debugger::global(cx) {
                        d.update(cx, |d, cx| d.select_frame(session, index, cx));
                    }
                }))
                .child(div().w(scaled(16.)).when(index == 0, |d| {
                    d.child(
                        svg()
                            .size(scaled(12.))
                            .path(Icon::DebugStackFrame.path())
                            .text_color(theme::stack_frame_arrow()),
                    )
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_ellipsis()
                        .overflow_hidden()
                        .child(name),
                )
                .child(
                    div()
                        .flex_none()
                        .text_color(theme::muted_foreground())
                        .child(place),
                )
                .into_any_element(),
            Row::ExceptionFilter { index, label, on } => base
                .pl(indent(0))
                .list_row(false)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    if let Some(d) = Debugger::global(cx) {
                        d.update(cx, |d, cx| d.toggle_exception_filter(index, cx));
                    }
                }))
                .child(check(on))
                .child(label)
                .into_any_element(),
            Row::Breakpoint {
                path,
                breakpoint,
                name,
                detail,
            } => {
                let open_path = path.clone();
                let line = breakpoint.line;
                let toggled = path.clone();
                let removed = path.clone();
                let toggle_line = breakpoint.line;
                base.pl(indent(0))
                    .list_row(false)
                    .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                        cx.emit(DebugViewEvent::OpenLocation {
                            path: open_path.clone(),
                            line,
                        })
                    }))
                    .child(
                        div()
                            .id(("bp-enable", line))
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                edit_breakpoint(&toggled, toggle_line, cx, |b| {
                                    b.enabled = !b.enabled
                                });
                            }))
                            .child(check(breakpoint.enabled)),
                    )
                    .child(div().flex_none().child(name))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_ellipsis()
                            .overflow_hidden()
                            .text_color(theme::muted_foreground())
                            .child(detail),
                    )
                    .child(
                        icon_button(("bp-remove", line), Icon::Close, "Remove Breakpoint")
                            .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                remove_breakpoint(&removed, toggle_line, cx);
                            })),
                    )
                    .into_any_element()
            }
        }
    }

    fn render_top(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let debugger = Debugger::global(cx);
        let session = debugger.as_ref().and_then(|d| {
            let d = d.read(cx);
            let (name, status) = d.session().map_or(("".into(), "Starting…".into()), |s| {
                (s.name.clone(), s.status())
            });
            Some((d.state()?, name, status))
        });
        let selected = debugger
            .as_ref()
            .and_then(|d| d.read(cx).selected_config.clone());
        let top = div()
            .flex_none()
            .px_2()
            .py_1()
            .flex()
            .flex_col()
            .gap_1()
            .text_size(scaled(12.))
            .border_b_1()
            .border_color(theme::border());
        match session {
            Some((state, name, status)) => {
                let start_another =
                    icon_button("debug-start-another", Icon::Plus, "Start Another Session")
                        .on_click(|_, window, cx| {
                            window.dispatch_action(Box::new(SelectAndStartDebugging), cx)
                        });
                let buttons = div().flex().items_center().justify_between();
                top.child(buttons.child(debug_toolbar(state, cx)).child(start_another))
                    .child(
                        div()
                            .flex()
                            .gap_1()
                            .overflow_hidden()
                            .child(div().flex_none().child(name))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .text_color(theme::muted_foreground())
                                    .child(status),
                            ),
                    )
                    .into_any_element()
            }
            None => {
                let names = &self.launch.names;
                let chosen: SharedString = selected
                    .filter(|s| names.iter().any(|n| n.as_ref() == s))
                    .map(Into::into)
                    .or_else(|| names.first().cloned())
                    .unwrap_or_else(|| "Current File".into());
                top.child(
                    div()
                        .flex()
                        .items_center()
                        .gap_1()
                        .child(
                            div()
                                .id("debug-start")
                                .flex_none()
                                .size(scaled(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded_sm()
                                .cursor_pointer()
                                .hover(|d| d.bg(theme::list_hover()))
                                .tooltip(|_, cx| ui::tooltip("Start Debugging (F5)", cx))
                                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                    cx.emit(DebugViewEvent::Start)
                                }))
                                .child(
                                    svg()
                                        .size(scaled(16.))
                                        .path(Icon::Play.path())
                                        .text_color(theme::git_added()),
                                ),
                        )
                        .child(
                            div()
                                .id("debug-config")
                                .flex_1()
                                .min_w_0()
                                .px_1()
                                .rounded_sm()
                                .border_1()
                                .border_color(theme::input_border())
                                .bg(theme::input_background())
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                    cx.emit(DebugViewEvent::PickConfig)
                                }))
                                .child(div().flex_1().min_w_0().text_ellipsis().child(chosen))
                                .child(
                                    svg()
                                        .flex_none()
                                        .size(scaled(14.))
                                        .path(Icon::ChevronDown.path())
                                        .text_color(theme::muted_foreground()),
                                ),
                        )
                        .child(
                            icon_button("debug-launch-json", Icon::Settings, "Open launch.json")
                                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                                    cx.emit(DebugViewEvent::OpenLaunchJson)
                                })),
                        ),
                )
                .when(!self.launch.exists, |d| {
                    d.child(div().text_color(theme::muted_foreground()).child(
                        "No launch.json here. Start debugs the current Python, JavaScript or Dart file; \
                                 the gear makes a launch.json for other languages.",
                    ))
                })
                .when_some(self.launch.problem.clone(), |d, problem| {
                    d.child(div().text_color(theme::warning_foreground()).child(problem))
                })
                .into_any_element()
            }
        }
    }
}

/// A checkbox mark.
fn check(on: bool) -> impl IntoElement {
    div()
        .flex_none()
        .size(scaled(14.))
        .rounded_sm()
        .border_1()
        .border_color(theme::input_border())
        .flex()
        .items_center()
        .justify_center()
        .when(on, |d| {
            d.bg(theme::button_background()).child(
                svg()
                    .size(scaled(12.))
                    .path(Icon::Check.path())
                    .text_color(theme::button_foreground()),
            )
        })
}

fn note(depth: usize, text: &'static str) -> Row {
    Row::Note {
        depth,
        text: text.into(),
    }
}

/// Rows for the children of `reference` (shown under `key`), and for theirs when
/// expanded.
fn push_children(rows: &mut Vec<Row>, d: &Debugger, reference: i64, key: &str, depth: usize) {
    if rows.len() >= MAX_ROWS {
        return;
    }
    let Some(session) = d.session() else {
        return;
    };
    match session.children.get(&reference) {
        None | Some(Children::Loading) => rows.push(note(depth, "Loading…")),
        Some(Children::Failed(error)) => rows.push(Row::Note {
            depth,
            text: error.clone(),
        }),
        Some(Children::Loaded(list, more)) => {
            for var in list {
                if rows.len() >= MAX_ROWS {
                    return;
                }
                let child = child_key(key, &var.name);
                let expanded = var.variables_reference > 0 && d.is_expanded(&child);
                rows.push(Row::Node {
                    key: child.clone(),
                    reference: var.variables_reference,
                    depth,
                    name: var.name.clone().into(),
                    value: var.value.clone().into(),
                    expanded,
                    watch: None,
                    error: false,
                });
                if expanded {
                    push_children(rows, d, var.variables_reference, &child, depth + 1);
                }
            }
            if list.is_empty() {
                rows.push(note(depth, "No values."));
            }
            if *more {
                rows.push(Row::Note {
                    depth,
                    text: format!("Only the first {} are shown.", debugger::MAX_CHILDREN).into(),
                });
            }
        }
    }
}

fn edit_breakpoint(path: &Path, line: usize, cx: &mut App, change: impl FnOnce(&mut Breakpoint)) {
    let Some(debugger) = Debugger::global(cx) else {
        return;
    };
    let list = debugger.read(cx).file_breakpoints(path);
    let mut list = list;
    if let Some(b) = list.iter_mut().find(|b| b.line == line) {
        change(b);
    }
    debugger.update(cx, |d, cx| d.set_file_breakpoints(path, list, cx));
}

fn remove_breakpoint(path: &Path, line: usize, cx: &mut App) {
    let Some(debugger) = Debugger::global(cx) else {
        return;
    };
    let mut list = debugger.read(cx).file_breakpoints(path);
    list.retain(|b| b.line != line);
    debugger.update(cx, |d, cx| d.set_file_breakpoints(path, list, cx));
}

/// The session's buttons: Continue or Pause, the steps, Restart and Stop. Each sends
/// its action, so the keys and the palette do the same.
pub fn debug_toolbar<T: 'static>(state: SessionState, cx: &mut Context<T>) -> impl IntoElement {
    let stopped = state == SessionState::Stopped;
    let button = |id: &'static str,
                  icon: Icon,
                  tip: &'static str,
                  enabled: bool,
                  color: gpui::Rgba,
                  action: Box<dyn gpui::Action>| {
        div()
            .id(id)
            .flex_none()
            .size(scaled(24.))
            .flex()
            .items_center()
            .justify_center()
            .rounded_sm()
            .when(enabled, |d| {
                d.cursor_pointer()
                    .hover(|d| d.bg(theme::list_hover()))
                    .on_click(move |_, window, cx| window.dispatch_action(action.boxed_clone(), cx))
            })
            .tooltip(move |_, cx| ui::tooltip(tip, cx))
            .child(
                svg()
                    .size(scaled(16.))
                    .path(icon.path())
                    .text_color(if enabled {
                        color
                    } else {
                        theme::muted_foreground()
                    }),
            )
    };
    let _ = cx;
    let accent = theme::console_info();
    div()
        .flex()
        .items_center()
        .gap(scaled(2.))
        .child(if stopped {
            button(
                "dbg-continue",
                Icon::DebugContinue,
                "Continue (F5)",
                true,
                accent,
                Box::new(ContinueDebugging),
            )
        } else {
            button(
                "dbg-pause",
                Icon::DebugPause,
                "Pause (F6)",
                state == SessionState::Running,
                accent,
                Box::new(PauseDebugging),
            )
        })
        .child(button(
            "dbg-step-over",
            Icon::DebugStepOver,
            "Step Over (F10)",
            stopped,
            accent,
            Box::new(StepOver),
        ))
        .child(button(
            "dbg-step-into",
            Icon::DebugStepInto,
            "Step Into (F11)",
            stopped,
            accent,
            Box::new(StepInto),
        ))
        .child(button(
            "dbg-step-out",
            Icon::DebugStepOut,
            "Step Out (Shift+F11)",
            stopped,
            accent,
            Box::new(StepOut),
        ))
        .child(button(
            "dbg-restart",
            Icon::Refresh,
            "Restart (Ctrl+Shift+F5)",
            true,
            theme::git_added(),
            Box::new(RestartDebugging),
        ))
        .child(button(
            "dbg-stop",
            Icon::DebugStop,
            "Stop (Shift+F5)",
            true,
            theme::console_error(),
            Box::new(StopDebugging),
        ))
}

impl Render for DebugView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.rebuild(cx);
        let count = self.rows.len();
        div()
            .key_context("DebugView")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .font_family(theme::UI_FONT_FAMILY)
            .text_color(theme::foreground())
            .child(self.render_top(cx))
            .child(
                ui::inset(uniform_list(
                    "debug-rows",
                    count,
                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                ))
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}
