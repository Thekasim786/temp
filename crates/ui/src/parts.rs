//! The parts every view of the workbench is made of: titles, section headers, rows of
//! lists, badges, buttons and menus. One place for their sizes and colors, so that the
//! views look alike.

use gpui::{
    Div, ElementId, FontWeight, InteractiveElement, IntoElement, ParentElement, Pixels,
    SharedString, Stateful, Styled, div, prelude::FluentBuilder, px,
};

use crate::theme::{self, scaled};
use crate::tooltip::chevron;

/// The height of the title of a view, of the tabs of the panel and of the editor.
pub const TITLE_HEIGHT: f32 = 35.0;
/// The room between the rows of a list and its sides: the list has it as padding, and the
/// background of a row ends there.
pub const LIST_INSET: f32 = 4.0;

/// Rows of lists and trees.
pub trait Row: Styled + InteractiveElement + ParentElement + FluentBuilder {
    /// The background of a row, and the hand over it.
    fn list_row(self, selected: bool) -> Self {
        self.rounded_sm()
            .cursor_pointer()
            .when(selected, |d| d.bg(theme::list_selected()))
            .when(!selected, |d| d.hover(|d| d.bg(theme::list_hover())))
    }

    /// The arrow and the words of a section header. What the caller adds comes after them,
    /// at the end of the row.
    fn section(self, title: impl Into<SharedString>, open: bool) -> Self {
        self.pl(scaled(2.))
            .gap(scaled(2.))
            .child(chevron(open))
            .child(ellipsis().flex_1().child(section_title(title)))
    }
}

impl<E: Styled + InteractiveElement + ParentElement + FluentBuilder> Row for E {}

/// A list with the sides that [`Row::list_row`] counts on.
pub fn inset<L: Styled>(list: L) -> L {
    list.px(scaled(LIST_INSET))
}

/// The header of a section that opens and closes, for a view that isn't one long list.
pub fn section_header(
    id: impl Into<ElementId>,
    title: impl Into<SharedString>,
    open: bool,
) -> Stateful<Div> {
    div()
        .id(id)
        .h(scaled(24.))
        .mx(scaled(LIST_INSET))
        .flex_none()
        .flex()
        .items_center()
        .cursor_pointer()
        .section(title, open)
}

/// The words of a section header.
pub fn section_title(title: impl Into<SharedString>) -> impl IntoElement {
    ellipsis()
        .text_size(scaled(12.))
        .font_weight(FontWeight::BOLD)
        .text_color(theme::foreground())
        .child(title.into())
}

/// The title row of a view in a side bar. Buttons go after the title, as children.
pub fn view_title(title: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .h(scaled(TITLE_HEIGHT))
        .pl(scaled(12.))
        .pr_2()
        .flex()
        .items_center()
        .gap(scaled(2.))
        .text_size(scaled(theme::UI_FONT_SIZE))
        .text_color(theme::foreground())
        .child(
            ellipsis()
                .flex_1()
                .font_weight(FontWeight::SEMIBOLD)
                .child(title.into()),
        )
}

/// One line, cut off with dots where there is no room.
fn ellipsis() -> Div {
    div()
        .min_w_0()
        .overflow_hidden()
        .whitespace_nowrap()
        .text_ellipsis()
}

/// How many there are of something, at the end of its row.
pub fn count_badge(count: impl Into<SharedString>) -> Div {
    badge(count)
        .bg(theme::badge_background())
        .text_color(theme::foreground())
}

/// A count that asks for a look.
pub fn accent_badge(count: impl Into<SharedString>) -> Div {
    badge(count)
        .bg(theme::button_background())
        .text_color(theme::button_foreground())
}

fn badge(count: impl Into<SharedString>) -> Div {
    div()
        .flex_none()
        .min_w(scaled(16.))
        .h(scaled(16.))
        .px(scaled(5.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .text_size(scaled(10.))
        .child(count.into())
}

/// A button with words on it. A view has at most one that is `primary`.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
) -> Stateful<Div> {
    button_box(id, primary).child(label.into())
}

/// A [`button`] without its words, for one with an icon.
pub fn button_box(id: impl Into<ElementId>, primary: bool) -> Stateful<Div> {
    let d = div()
        .id(id)
        .h(scaled(26.))
        .px_3()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap_2()
        .rounded_sm()
        .cursor_pointer()
        .border_1();
    if primary {
        d.bg(theme::button_background())
            .border_color(theme::button_background())
            .text_color(theme::button_foreground())
            .hover(|d| d.opacity(0.9))
    } else {
        d.border_color(theme::input_border())
            .hover(|d| d.bg(theme::list_hover()))
    }
}

/// The box of a menu, around [`menu_item`]s.
pub fn menu() -> Div {
    div()
        .occlude()
        .p(scaled(4.))
        .flex()
        .flex_col()
        .bg(theme::menu_background())
        .text_color(theme::menu_foreground())
        .text_size(scaled(theme::UI_FONT_SIZE))
        .border_1()
        .border_color(theme::border())
        .rounded_md()
        .shadow_lg()
}

/// A line of a menu, with the shortcut of what it does.
pub fn menu_item(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    keys: impl Into<SharedString>,
) -> Stateful<Div> {
    menu_line()
        .id(id)
        .cursor_pointer()
        .hover(|d| d.bg(theme::menu_selection()))
        .child(label.into())
        .child(
            div()
                .text_size(scaled(12.))
                .text_color(theme::muted_foreground())
                .child(keys.into()),
        )
}

/// A line of a menu that can't be chosen now.
pub fn menu_item_off(label: impl Into<SharedString>) -> Div {
    menu_line()
        .text_color(theme::muted_foreground())
        .opacity(0.7)
        .child(label.into())
}

fn menu_line() -> Div {
    div()
        .h(scaled(24.))
        .px(scaled(10.))
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap_8()
        .rounded_sm()
        .whitespace_nowrap()
}

pub fn menu_separator() -> Div {
    const LINE: Pixels = px(1.);
    div()
        .my_1()
        .mx(scaled(4.))
        .h(LINE)
        .flex_none()
        .bg(theme::border())
}
