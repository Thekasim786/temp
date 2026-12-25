//! Tooltips: a short label shown when the mouse rests on a control.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{
    AnyView, App, AppContext, Context, ElementId, InteractiveElement, IntoElement, ParentElement,
    Render, SharedString, StatefulInteractiveElement, Styled, Window, div, svg,
};

use crate::Icon;

use crate::theme::{self, scaled};

/// A process has one window, so one of these is enough.
static MENU_OPEN: AtomicBool = AtomicBool::new(false);

/// Says whether a menu is open: a tooltip would lie on top of it.
pub fn set_menu_open(open: bool) {
    MENU_OPEN.store(open, Ordering::Relaxed);
}

pub struct Tooltip {
    text: SharedString,
}

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        if MENU_OPEN.load(Ordering::Relaxed) {
            return div().into_any_element();
        }
        let label = div()
            .font_family(theme::UI_FONT_FAMILY)
            .text_size(scaled(12.))
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(theme::hover_border())
            .bg(theme::hover_background())
            .text_color(theme::hover_foreground())
            .child(self.text.clone());
        crate::over_pages(label).into_any_element()
    }
}

/// A tooltip showing `text`, for `.tooltip(|_, cx| ui::tooltip("...", cx))`.
pub fn tooltip(text: impl Into<SharedString>, cx: &mut App) -> AnyView {
    let text = text.into();
    cx.new(|_| Tooltip { text }).into()
}

/// The arrow of a row that opens and closes.
pub fn chevron(open: bool) -> impl IntoElement {
    let icon = if open {
        Icon::ChevronDown
    } else {
        Icon::ChevronRight
    };
    svg()
        .path(icon.path())
        .size(scaled(16.))
        .flex_none()
        .text_color(theme::muted_foreground())
}

/// A small square button showing `icon`, with a tooltip. The caller adds the click
/// handler.
pub fn icon_button(
    id: impl Into<ElementId>,
    icon: Icon,
    tooltip_text: &'static str,
) -> gpui::Stateful<gpui::Div> {
    plain_icon_button(id, icon).tooltip(move |_, cx| tooltip(tooltip_text, cx))
}

/// [`icon_button`] without its tooltip, for callers that set their own.
pub fn plain_icon_button(id: impl Into<ElementId>, icon: Icon) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .size(scaled(22.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .cursor_pointer()
        .text_color(theme::muted_foreground())
        .hover(|d| d.bg(theme::list_hover()).text_color(theme::foreground()))
        .child(
            svg()
                .path(icon.path())
                .size(scaled(16.))
                .text_color(theme::foreground()),
        )
}
