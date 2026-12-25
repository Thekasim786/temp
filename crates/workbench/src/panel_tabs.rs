//! The bottom panel's view switcher (Problems, Output, Debug Console, Terminal, Processes),
//! drawn at the start of each view's header.

use gpui::{App, ClickEvent, Context, EventEmitter, div, prelude::*};
use ui::theme::{self, scaled};

use crate::language_servers::LanguageServers;

/// Which view the bottom panel shows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelView {
    Problems,
    Output,
    DebugConsole,
    #[default]
    Terminal,
    Processes,
}

/// Asks the workspace to show another view in the panel.
pub struct SwitchView(pub PanelView);

/// The view names, `active` underlined; clicking another emits [`SwitchView`].
pub fn view_tabs<V: EventEmitter<SwitchView>>(
    active: PanelView,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let count = problem_count(cx);
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap_4()
        .child(tab(PanelView::Problems, "Problems", count, active, cx))
        .child(tab(PanelView::Output, "Output", 0, active, cx))
        .child(tab(PanelView::DebugConsole, "Debug Console", 0, active, cx))
        .child(tab(PanelView::Terminal, "Terminal", 0, active, cx))
        .child(tab(PanelView::Processes, "Processes", 0, active, cx))
}

/// Errors and warnings in all files.
fn problem_count(cx: &App) -> usize {
    LanguageServers::global(cx).map_or(0, |s| {
        let (errors, warnings) = s.read(cx).totals();
        errors + warnings
    })
}

fn tab<V: EventEmitter<SwitchView>>(
    view: PanelView,
    label: &'static str,
    count: usize,
    active: PanelView,
    cx: &mut Context<V>,
) -> impl IntoElement + use<V> {
    let is_active = view == active;
    div()
        .id(label)
        .flex_none()
        .flex()
        .items_center()
        .h(scaled(26.))
        .gap(scaled(6.))
        .text_size(scaled(theme::UI_FONT_SIZE))
        .cursor_pointer()
        .border_b_1()
        .text_color(if is_active {
            theme::foreground()
        } else {
            theme::muted_foreground()
        })
        .border_color(if is_active {
            gpui::Hsla::from(theme::tab_active_border())
        } else {
            gpui::transparent_black()
        })
        .hover(|d| d.text_color(theme::foreground()))
        .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
            if !is_active {
                cx.emit(SwitchView(view));
            }
        }))
        .child(label)
        .when(count > 0, |d| {
            d.child(ui::count_badge(count.min(99_999).to_string()))
        })
}
