//! How wide the side bar and the agent panel are: dragged by the edge toward the editor,
//! double-clicked back to normal, and kept with the tabs of the folder.

use gpui::{DragMoveEvent, div, prelude::*, relative};

use super::*;
use ::session::Sizes;

/// Widths at 100% zoom, normal and smallest.
pub(super) const SIDE_BAR: f32 = 240.;
const MIN_SIDE_BAR: f32 = 170.;
pub(super) const AGENT: f32 = 380.;
const MIN_AGENT: f32 = 260.;
/// What the editor keeps while one of them is dragged.
const MIN_EDITOR: f32 = 240.;
/// How much of the window each may fill at most: a window can be made smaller later.
const MOST: f32 = 0.6;

/// Which of them is dragged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Edge {
    SideBar,
    Agent,
}

impl Render for Edge {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

/// The width for an edge dragged to `wanted`, where `room` is left for it and the editor.
fn width(wanted: f32, least: f32, room: f32) -> f32 {
    wanted.clamp(least, (room - MIN_EDITOR).max(least))
}

impl Workspace {
    /// The part of the window at `edge`, with the edge to drag it by.
    pub(super) fn sized(
        &self,
        edge: Edge,
        content: gpui::AnyElement,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let wide = match edge {
            Edge::SideBar => self.side_bar_width,
            Edge::Agent => self.agent_width,
        };
        let handle = div()
            .id(match edge {
                Edge::SideBar => "side-bar-edge",
                Edge::Agent => "agent-edge",
            })
            .absolute()
            .top_0()
            .bottom_0()
            .w(scaled(4.))
            .map(|d| match edge {
                Edge::SideBar => d.right_0(),
                Edge::Agent => d.left_0(),
            })
            .occlude()
            .cursor_col_resize()
            .hover(|d| d.bg(theme::focus_border()))
            .on_drag(edge, |edge, _, _, cx| {
                let edge = *edge;
                cx.new(|_| edge)
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    match edge {
                        Edge::SideBar => this.side_bar_width = SIDE_BAR,
                        Edge::Agent => this.agent_width = AGENT,
                    }
                    cx.notify();
                }
            }));
        div()
            .relative()
            .flex_none()
            .h_full()
            .w(scaled(wide))
            .max_w(relative(MOST))
            .child(content)
            .child(ui::over_pages(handle))
    }

    /// Follows the mouse; the bounds of `event` are those of everything between the title
    /// bar and the status bar.
    pub(super) fn drag_edge(
        &mut self,
        event: &DragMoveEvent<Edge>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let scale = f32::from(window.rem_size()) / theme::BASE_REM;
        let (at, bounds) = (event.event.position.x, event.bounds);
        let icons = match self.zen {
            None => activity_bar::ACTIVITY_BAR_WIDTH,
            Some(_) => 0.,
        };
        let whole = f32::from(bounds.size.width) / scale - icons;
        let old = (self.side_bar_width, self.agent_width);
        match *event.drag(cx) {
            Edge::SideBar => {
                let other = if self.ai_panel_visible { old.1 } else { 0. };
                let wanted = f32::from(at - bounds.left()) / scale - icons;
                self.side_bar_width = width(wanted, MIN_SIDE_BAR, whole - other);
            }
            Edge::Agent => {
                let other = if self.sidebar_visible { old.0 } else { 0. };
                let wanted = f32::from(bounds.right() - at) / scale;
                self.agent_width = width(wanted, MIN_AGENT, whole - other);
            }
        }
        if old != (self.side_bar_width, self.agent_width) {
            cx.notify();
        }
    }

    pub(super) fn sizes(&self) -> Sizes {
        Sizes {
            side_bar: Some(self.side_bar_width),
            agent: Some(self.agent_width),
            panel: Some(self.panel_height),
        }
    }

    /// Takes on the sizes a folder was left with. Those it has none for stay.
    pub(super) fn restore_sizes(&mut self, sizes: Sizes) {
        if let Some(wide) = sizes.side_bar {
            self.side_bar_width = wide.max(MIN_SIDE_BAR);
        }
        if let Some(wide) = sizes.agent {
            self.agent_width = wide.max(MIN_AGENT);
        }
        if let Some(high) = sizes.panel {
            self.panel_height = high.max(panel::MIN_HEIGHT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_edge_stops_where_there_is_no_more_room() {
        assert_eq!(width(300., MIN_SIDE_BAR, 1000.), 300.);
        assert_eq!(width(-50., MIN_SIDE_BAR, 1000.), MIN_SIDE_BAR);
        assert_eq!(width(5000., MIN_SIDE_BAR, 1000.), 1000. - MIN_EDITOR);
        // A window too small for both.
        assert_eq!(width(300., MIN_SIDE_BAR, 100.), MIN_SIDE_BAR);
    }
}
