//! The title bar: menus (Windows and Linux; macOS uses its native menu bar), Back and
//! Forward, the command center (opens Go to File), layout toggles and window controls.
//!
//! The whole bar is a window drag area. Every control in it occludes, so the platform's
//! hit test sees the control and not the drag area underneath.

use gpui::{
    AnyElement, ClickEvent, Decorations, MouseButton, MouseDownEvent, WindowControlArea, deferred,
    div, prelude::*, px, rgb, svg,
};

use super::*;
use crate::menus::{Item, MENUS};
use crate::questions;
use ui::Icon;

const HEIGHT: f32 = 35.;
/// Room for the macOS traffic lights.
const MAC_TRAFFIC_LIGHTS_WIDTH: f32 = 78.;
const CONTROL_WIDTH: f32 = 46.;

impl Workspace {
    pub(super) fn render_title_bar(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let foreground = if window.is_window_active() {
            theme::title_bar_foreground()
        } else {
            theme::title_bar_inactive_foreground()
        };
        let mac = cfg!(target_os = "macos");

        drag_area("title-bar")
            .flex_none()
            .h(scaled(HEIGHT))
            .w_full()
            .flex()
            .items_center()
            .bg(theme::title_bar_background())
            .text_color(foreground)
            .text_size(scaled(13.))
            .border_b_1()
            .border_color(theme::border())
            // The sides share the room left, so the command center is in the middle of
            // the window. They never get narrower than what is in them: the command
            // center shrinks first, so nothing overlaps in a narrow window.
            .child(
                div()
                    .flex_grow(1.)
                    .flex_shrink_0()
                    .flex_basis(px(0.))
                    .h_full()
                    .pr_2()
                    .flex()
                    .items_center()
                    .when(mac, |d| {
                        d.child(div().w(px(MAC_TRAFFIC_LIGHTS_WIDTH)).flex_none())
                    })
                    .when(!mac, |d| d.child(self.render_menu_bar(cx))),
            )
            .child(self.render_center(cx))
            .child(
                div()
                    .flex_grow(1.)
                    .flex_shrink_0()
                    .flex_basis(px(0.))
                    .h_full()
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(self.render_layout_toggles(cx))
                    .children(render_window_controls(window)),
            )
    }

    /// While a question is open: a bar over everything, so that the window can still be
    /// moved, minimized and closed, and nothing else of the title bar can be used.
    pub(super) fn render_question_bar(&self, window: &Window) -> impl IntoElement {
        deferred(
            drag_area("question-bar")
                .occlude()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(scaled(HEIGHT))
                .flex()
                .justify_end()
                .children(render_window_controls(window)),
        )
        .with_priority(questions::PRIORITY + 1)
    }

    fn render_menu_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .h_full()
            .flex()
            .items_center()
            .pl_1()
            .children(MENUS.iter().enumerate().map(|(i, menu)| {
                let open = self.open_menu == Some(i);
                div()
                    .id(("menu", i))
                    .occlude()
                    .relative()
                    .h(scaled(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded_sm()
                    .cursor_default()
                    .when(open, |d| d.bg(theme::list_hover()))
                    .hover(|d| d.bg(theme::list_hover()))
                    .child(menu.name)
                    .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.open_menu = if this.open_menu == Some(i) {
                            None
                        } else {
                            Some(i)
                        };
                        cx.notify();
                    }))
                    // With a menu open, pointing at another menu opens that one instead.
                    .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                        if *hovered && this.open_menu.is_some() && this.open_menu != Some(i) {
                            this.open_menu = Some(i);
                            cx.notify();
                        }
                    }))
                    .when(open, |d| d.child(self.render_menu(i, cx)))
            }))
    }

    /// The open menu's items, drawn above everything else.
    fn render_menu(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let keymap = keymap::current(cx);
        let items = MENUS[index].items.iter().enumerate().map(|(row, item)| {
            let Item::Command(id) = item else {
                return ui::menu_separator().into_any_element();
            };
            let Some(command_index) = keymap::command_index(id) else {
                return div().into_any_element();
            };
            let command = &COMMANDS[command_index];
            let keys = keymap.label_for(command_index).cloned().unwrap_or_default();
            ui::menu_item(("menu-item", row), command.title, keys)
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.open_menu = None;
                    cx.notify();
                    if let Some(action) = menus::build_action(id, cx) {
                        this.focus_active(window, cx);
                        window.dispatch_action(action, cx);
                    }
                }))
                .into_any_element()
        });
        deferred(ui::over_pages(
            ui::menu()
                .id("menu-dropdown")
                .absolute()
                .top(scaled(28.))
                .left_0()
                .min_w(scaled(260.))
                // Clicks in the title bar are left to the menu buttons, so clicking the open
                // menu's name closes it instead of closing and reopening it.
                .on_mouse_down_out(cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    let bar_height = window.rem_size() * (HEIGHT / theme::BASE_REM);
                    if event.position.y > bar_height {
                        this.open_menu = None;
                        cx.notify();
                    }
                }))
                .children(items),
        ))
        .with_priority(1)
        .into_any_element()
    }

    fn render_center(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let label: SharedString = self
            .file_tree
            .as_ref()
            .map(|t| t.read(cx).root_name())
            .unwrap_or_else(|| "Knurl".into())
            .into();
        let can_back = !self.nav_back.is_empty();
        let can_forward = !self.nav_forward.is_empty();
        div()
            .flex_initial()
            .min_w_0()
            .flex()
            .items_center()
            .justify_center()
            .gap_1()
            .child(icon_button("nav-back", Icon::ArrowLeft, can_back).on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.navigate(true, window, cx)),
            ))
            .child(
                icon_button("nav-forward", Icon::ArrowRight, can_forward).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.navigate(false, window, cx)
                    }),
                ),
            )
            .child(
                div()
                    .id("command-center")
                    .occlude()
                    .ml_1()
                    .w(scaled(420.))
                    .min_w(scaled(120.))
                    .h(scaled(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .bg(theme::command_center_background())
                    .border_1()
                    .border_color(theme::command_center_border())
                    .rounded_md()
                    .cursor_pointer()
                    .hover(|d| d.border_color(theme::focus_border()))
                    .child(
                        svg()
                            .path(Icon::Search.path())
                            .size(scaled(14.))
                            .text_color(theme::muted_foreground()),
                    )
                    .child(div().overflow_hidden().whitespace_nowrap().child(label))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.open_quick_input(Mode::Files, window, cx)
                    })),
            )
            // As wide as the arrows, so the box itself is in the middle.
            .child(div().w(scaled(60.)).min_w_0())
    }

    fn render_layout_toggles(&self, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .flex()
            .items_center()
            .gap_1()
            .pr_1()
            .child(
                toggle_button("toggle-sidebar", Icon::PanelLeft, self.sidebar_visible).on_click(
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.sidebar_visible = !this.sidebar_visible;
                        cx.notify();
                    }),
                ),
            )
            .child(
                toggle_button("toggle-panel", Icon::PanelBottom, self.panel_visible).on_click(
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.toggle_panel_button(window, cx)
                    }),
                ),
            )
            .child(
                toggle_button(
                    "toggle-agent-panel",
                    Icon::PanelRight,
                    self.ai_panel_visible,
                )
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.toggle_ai_panel_visibility(window, cx)
                })),
            )
    }
}

fn icon_button(id: &'static str, icon: Icon, enabled: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .occlude()
        .size(scaled(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .when(enabled, |d| d.hover(|d| d.bg(theme::list_hover())))
        .child(
            svg()
                .path(icon.path())
                .size(scaled(16.))
                .text_color(if enabled {
                    theme::title_bar_foreground()
                } else {
                    theme::title_bar_inactive_foreground()
                }),
        )
}

fn toggle_button(id: &'static str, icon: Icon, on: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .occlude()
        .size(scaled(26.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_sm()
        .hover(|d| d.bg(theme::list_hover()))
        .child(svg().path(icon.path()).size(scaled(16.)).text_color(if on {
            theme::title_bar_foreground()
        } else {
            theme::title_bar_inactive_foreground()
        }))
}

/// Minimize, maximize/restore and close. On Windows the system handles the clicks
/// (including snap layouts on hover over maximize); on Linux the handlers run.
/// Moves the window when dragged, maximizes it on a double click.
fn drag_area(id: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .window_control_area(WindowControlArea::Drag)
        // Windows moves and maximizes through the drag area natively; elsewhere the
        // bar asks the window manager.
        .when(!cfg!(windows), |d| {
            d.on_mouse_down(MouseButton::Left, |event: &MouseDownEvent, window, _| {
                if event.click_count >= 2 {
                    if cfg!(target_os = "macos") {
                        window.titlebar_double_click();
                    } else {
                        window.zoom_window();
                    }
                } else {
                    window.start_window_move();
                }
            })
        })
}

/// Minimize, maximize and close; nothing where the system draws them.
fn render_window_controls(window: &Window) -> Option<impl IntoElement + use<>> {
    let ours = cfg!(windows)
        || (cfg!(target_os = "linux")
            && matches!(window.window_decorations(), Decorations::Client { .. }));
    if !ours {
        return None;
    }
    let maximized = window.is_maximized();
    let control = |id: &'static str, icon: Icon, area: WindowControlArea| {
        div()
            .id(id)
            .occlude()
            .window_control_area(area)
            .w(px(CONTROL_WIDTH))
            .h_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                svg()
                    .path(icon.path())
                    .size(px(16.))
                    .text_color(theme::title_bar_foreground()),
            )
    };
    let controls = div()
        .h_full()
        .flex()
        .child(
            control(
                "window-minimize",
                Icon::WindowMinimize,
                WindowControlArea::Min,
            )
            .hover(|d| d.bg(theme::list_hover()))
            .on_click(|_, window, _| window.minimize_window()),
        )
        .child(
            control(
                "window-maximize",
                if maximized {
                    Icon::WindowRestore
                } else {
                    Icon::WindowMaximize
                },
                WindowControlArea::Max,
            )
            .hover(|d| d.bg(theme::list_hover()))
            .on_click(|_, window, _| window.zoom_window()),
        )
        .child(
            control("window-close", Icon::WindowClose, WindowControlArea::Close)
                .hover(|d| d.bg(rgb(0xe81123)))
                .on_click(|_, window, cx| window.dispatch_action(Box::new(CloseWindow), cx)),
        );
    Some(controls)
}
