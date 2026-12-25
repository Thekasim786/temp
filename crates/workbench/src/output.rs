//! The OUTPUT panel view: what programs working behind the editor say. One channel for
//! the git commands that ran and one for each kind of language server.

use std::ops::Range;

use futures::StreamExt;
use gpui::{
    App, ClickEvent, ClipboardItem, Context, Entity, EventEmitter, FocusHandle, Focusable, Global,
    SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*, uniform_list,
};
use ui::Row as _;
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use crate::debugger::console::{Console, Kind};
use crate::panel_tabs::{PanelView, SwitchView, view_tabs};
use crate::tab_strip::TabStrip;
use crate::untrusted_text;

/// Where extensions' programs and their host write.
pub const EXTENSIONS: &str = "Extensions";
const ROW_HEIGHT: f32 = 18.0;
const GIT: &str = "Git";
/// Most channels; extensions name their own.
const MAX_CHANNELS: usize = 60;
/// Longest name of one, in characters.
const MAX_NAME: usize = 60;

struct Channel {
    name: SharedString,
    text: Console,
}

/// Everything said so far, bounded per channel. App-wide.
#[derive(Default)]
pub struct Output {
    /// In the order they first said something.
    channels: Vec<Channel>,
}

struct GlobalOutput(Entity<Output>);
impl Global for GlobalOutput {}

impl Output {
    /// Call once at startup.
    pub fn init(cx: &mut App) {
        let output = cx.new(|cx: &mut Context<Self>| {
            // Git runs on background threads; its commands are listed here.
            let (tx, mut rx) = futures::channel::mpsc::unbounded();
            git::log::send_to(move |ran| {
                // Fails only when the app is closing.
                let _ = tx.unbounded_send(ran);
            });
            cx.spawn(async move |this, cx| {
                while let Some(ran) = rx.next().await {
                    let line = format!("> {} [{}ms]", ran.command, ran.took.as_millis());
                    let shown = this.update(cx, |this, cx| {
                        this.push(GIT, &line, Kind::Output, cx);
                        if let Some(error) = &ran.error {
                            this.push(GIT, error, Kind::Error, cx);
                        }
                    });
                    if shown.is_err() {
                        break;
                    }
                }
            })
            .detach();
            Self::default()
        });
        cx.set_global(GlobalOutput(output));
    }

    fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalOutput>().map(|g| g.0.clone())
    }

    /// The channel an extension calls `name`, never one of the editor's own.
    pub fn channel_of(name: &str) -> String {
        let name = untrusted_text::clean(name).replace(['\n', '\t'], " ");
        let name: String = name.trim().chars().take(MAX_NAME).collect();
        match name.as_str() {
            "" | EXTENSIONS => EXTENSIONS.into(),
            name => format!("{name} (extension)"),
        }
    }

    /// Adds whole lines to a channel. The text is not trusted: escape sequences are
    /// removed, and lines and channels have a largest size.
    pub fn write(channel: &str, text: &str, kind: Kind, cx: &mut App) {
        if let Some(output) = Self::global(cx) {
            output.update(cx, |o, cx| o.push(channel, text, kind, cx));
        }
    }

    fn push(&mut self, channel: &str, text: &str, kind: Kind, cx: &mut Context<Self>) {
        let index = match self.channels.iter().position(|c| c.name == channel) {
            Some(index) => index,
            None if self.channels.len() >= MAX_CHANNELS => return,
            None => {
                self.channels.push(Channel {
                    name: channel.to_owned().into(),
                    text: Console::default(),
                });
                self.channels.len() - 1
            }
        };
        self.channels[index].text.push_line(text, kind);
        cx.notify();
    }
}

pub enum OutputEvent {
    Hide,
}

pub struct OutputView {
    /// The channel shown, by name (they are never removed).
    shown: Option<SharedString>,
    /// The channel and its generation last drawn.
    seen: Option<(SharedString, u64)>,
    scroll: UniformListScrollHandle,
    strip: TabStrip,
    focus_handle: FocusHandle,
    _output: Option<Subscription>,
}

impl EventEmitter<OutputEvent> for OutputView {}
impl EventEmitter<SwitchView> for OutputView {}

impl Focusable for OutputView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl OutputView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self {
            shown: None,
            seen: None,
            scroll: UniformListScrollHandle::new(),
            strip: TabStrip::default(),
            focus_handle: cx.focus_handle(),
            _output: Output::global(cx).map(|o| cx.observe(&o, |_, _, cx| cx.notify())),
        }
    }

    pub fn has_focus(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// Shows the channel called `name`, if it said something.
    pub fn show_channel(&mut self, name: String, cx: &mut Context<Self>) {
        self.shown = Some(name.into());
        cx.notify();
    }

    /// The index of the channel shown: the chosen one, or the first.
    fn index(&self, output: &Output) -> Option<usize> {
        let chosen = output
            .channels
            .iter()
            .position(|c| Some(&c.name) == self.shown.as_ref());
        chosen.or((!output.channels.is_empty()).then_some(0))
    }

    fn on_shown(
        &self,
        cx: &mut Context<Self>,
        act: impl FnOnce(&mut Console, &mut Context<Output>),
    ) {
        if let Some(output) = Output::global(cx) {
            output.update(cx, |o, cx| {
                if let Some(index) = self.index(o) {
                    act(&mut o.channels[index].text, cx);
                }
            });
        }
    }

    fn render_rows(&self, range: Range<usize>, cx: &mut Context<Self>) -> Vec<gpui::AnyElement> {
        let Some(output) = Output::global(cx) else {
            return Vec::new();
        };
        let output = output.read(cx);
        let Some(index) = self.index(output) else {
            return Vec::new();
        };
        range
            .filter_map(|ix| {
                let line = output.channels[index].text.line(ix)?;
                let color = match line.kind {
                    Kind::Error => theme::console_error(),
                    Kind::Warning => theme::console_warning(),
                    Kind::Info => theme::console_info(),
                    _ => theme::foreground(),
                };
                let row = div()
                    .h(scaled(ROW_HEIGHT))
                    .px_2()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_color(color)
                    .child(line.text);
                Some(row.into_any_element())
            })
            .collect()
    }
}

impl Render for OutputView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let output = Output::global(cx);
        let (names, index, count, generation) = output.map_or((Vec::new(), None, 0, 0), |o| {
            let o = o.read(cx);
            let index = self.index(o);
            let text = index.map(|i| &o.channels[i].text);
            (
                o.channels.iter().map(|c| c.name.clone()).collect(),
                index,
                text.map_or(0, |t| t.len()),
                text.map_or(0, |t| t.generation),
            )
        });
        if let Some(index) = index {
            self.strip.follow(index as u64, index);
            let now = (names[index].clone(), generation);
            let same_channel = self.seen.as_ref().is_some_and(|(name, _)| *name == now.0);
            // New lines are followed only from the bottom, so reading is not disturbed.
            if self.seen.as_ref() != Some(&now)
                && (!same_channel || self.scroll.is_scrolled_to_end() != Some(false))
            {
                self.scroll.scroll_to_bottom();
            }
            self.seen = Some(now);
        }
        let views = view_tabs(PanelView::Output, cx);
        let channels = names.into_iter().enumerate().map(|(i, name)| {
            let active = Some(i) == index;
            let chosen = name.clone();
            div()
                .id(("output-channel", i))
                .flex_none()
                .px_2()
                .py(scaled(2.))
                .whitespace_nowrap()
                .text_size(scaled(12.))
                .text_color(if active {
                    theme::foreground()
                } else {
                    theme::muted_foreground()
                })
                .list_row(active)
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.shown = Some(chosen.clone());
                    cx.notify();
                }))
                .child(name)
        });
        div()
            .key_context("Output")
            .track_focus(&self.focus_handle)
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::panel_background())
            .font_family(theme::UI_FONT_FAMILY)
            .child(
                div()
                    .flex_none()
                    .h(scaled(35.))
                    .pl_4()
                    .pr_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(views)
                    .child(
                        div()
                            .id("output-channels")
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .gap_1()
                            .overflow_x_scroll()
                            .track_scroll(&self.strip.scroll)
                            .children(channels),
                    )
                    .child(
                        icon_button("output-copy", Icon::Files, "Copy All").on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.on_shown(cx, |text, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(text.text()));
                                })
                            },
                        )),
                    )
                    .child(
                        icon_button("output-clear", Icon::Trash, "Clear Output").on_click(
                            cx.listener(|this, _: &ClickEvent, _, cx| {
                                this.on_shown(cx, |text, cx| {
                                    text.clear();
                                    cx.notify();
                                })
                            }),
                        ),
                    )
                    .child(
                        icon_button("output-hide", Icon::Close, "Hide Panel").on_click(
                            cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(OutputEvent::Hide)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .font_family(theme::FONT_FAMILY)
                    .text_size(scaled(13.))
                    .child(if count == 0 {
                        div()
                            .px_2()
                            .text_color(theme::muted_foreground())
                            .font_family(theme::UI_FONT_FAMILY)
                            .text_size(scaled(12.))
                            .child("Git commands and messages of language servers show here.")
                            .into_any_element()
                    } else {
                        uniform_list(
                            "output-lines",
                            count,
                            cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                        )
                        .track_scroll(&self.scroll)
                        .size_full()
                        .into_any_element()
                    }),
            )
    }
}
