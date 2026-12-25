//! The activity bar: the icon strip on the far left that switches the sidebar view,
//! with settings at the bottom.

use gpui::{ClickEvent, Context, Div, Stateful, div, prelude::*, svg};
use ui::{Icon, theme};

use crate::workspace::Workspace;

pub(crate) const ACTIVITY_BAR_WIDTH: f32 = 48.0;

/// What the left sidebar shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarView {
    Explorer,
    Search,
    SourceControl,
    Debug,
    Extensions,
    /// Views of extensions and plugins; there only when one has some.
    ExtensionViews,
}

impl SidebarView {
    pub const ALL: [SidebarView; 6] = [
        SidebarView::Explorer,
        SidebarView::Search,
        SidebarView::SourceControl,
        SidebarView::Debug,
        SidebarView::Extensions,
        SidebarView::ExtensionViews,
    ];

    pub fn title(self) -> &'static str {
        match self {
            SidebarView::Explorer => "Explorer",
            SidebarView::Search => "Search",
            SidebarView::SourceControl => "Source Control",
            SidebarView::Debug => "Run and Debug",
            SidebarView::Extensions => "Extensions",
            SidebarView::ExtensionViews => "Views of Extensions and Plugins",
        }
    }

    fn icon(self) -> Icon {
        match self {
            SidebarView::Explorer => Icon::Files,
            SidebarView::Search => Icon::Search,
            SidebarView::SourceControl => Icon::SourceControl,
            SidebarView::Debug => Icon::Debug,
            SidebarView::Extensions => Icon::Extensions,
            SidebarView::ExtensionViews => Icon::ExtensionViews,
        }
    }
}

/// One activity bar button: an icon, on a plate and with an accent mark when active.
fn item(
    id: &'static str,
    icon: Icon,
    tip: &'static str,
    active: bool,
    on_click: impl Fn(&mut Workspace, &mut gpui::Window, &mut Context<Workspace>) + 'static,
    cx: &mut Context<Workspace>,
) -> Stateful<Div> {
    let color = if active {
        theme::activity_bar_foreground()
    } else {
        theme::activity_bar_inactive_foreground()
    };
    div()
        .id(id)
        .group("activity")
        .relative()
        .w(theme::scaled(ACTIVITY_BAR_WIDTH))
        .h(theme::scaled(44.))
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .tooltip(move |_, cx| ui::tooltip(tip, cx))
        .when(active, |d| {
            d.child(
                div()
                    .absolute()
                    .left_0()
                    .top(theme::scaled(14.))
                    .h(theme::scaled(16.))
                    .w(theme::scaled(3.))
                    .rounded_r_sm()
                    .bg(theme::activity_bar_active_border()),
            )
        })
        .child(
            div()
                .size(theme::scaled(36.))
                .flex()
                .items_center()
                .justify_center()
                .rounded_md()
                .when(active, |d| d.bg(theme::activity_bar_active_background()))
                .child(
                    svg()
                        .path(icon.path())
                        .size(theme::scaled(24.))
                        .text_color(color)
                        .group_hover("activity", |d| {
                            d.text_color(theme::activity_bar_foreground())
                        }),
                ),
        )
        .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| on_click(this, window, cx)))
}

/// A count on an activity bar icon (changed files on Source Control).
fn badge(count: usize) -> Div {
    let text = if count > 9999 {
        "9999+".to_string()
    } else {
        count.to_string()
    };
    div()
        .absolute()
        .bottom(theme::scaled(6.))
        .right(theme::scaled(5.))
        .child(ui::accent_badge(text))
}

pub(crate) fn render(
    active: SidebarView,
    sidebar_visible: bool,
    scm_changes: usize,
    extension_views: bool,
    cx: &mut Context<Workspace>,
) -> impl IntoElement {
    let shown = |view: &SidebarView| *view != SidebarView::ExtensionViews || extension_views;
    let views: Vec<_> = (SidebarView::ALL.into_iter().filter(shown))
        .map(|view| {
            let id = match view {
                SidebarView::Explorer => "activity-explorer",
                SidebarView::Search => "activity-search",
                SidebarView::SourceControl => "activity-scm",
                SidebarView::Debug => "activity-debug",
                SidebarView::Extensions => "activity-extensions",
                SidebarView::ExtensionViews => "activity-extension-views",
            };
            item(
                id,
                view.icon(),
                view.title(),
                sidebar_visible && view == active,
                move |this, window, cx| this.click_activity(view, window, cx),
                cx,
            )
            .when(view == SidebarView::SourceControl && scm_changes > 0, |d| {
                d.child(badge(scm_changes))
            })
        })
        .collect();

    div()
        .w(theme::scaled(ACTIVITY_BAR_WIDTH))
        .flex_none()
        .h_full()
        .flex()
        .flex_col()
        .justify_between()
        .bg(theme::activity_bar_background())
        .child(
            div()
                .pt(theme::scaled(2.))
                .flex()
                .flex_col()
                .children(views),
        )
        .child(item(
            "activity-settings",
            Icon::Settings,
            "Color Theme",
            false,
            |this, window, cx| this.open_theme_picker(window, cx),
            cx,
        ))
}
