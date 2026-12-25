//! An inline peek: a view hosted in a gap under one line of the editor (Peek
//! Definition, Peek References). The gap is made of filler rows in the display map, so
//! the lines after it move down instead of being covered, the gap scrolls with the
//! text, and it moves with edits like any filler row. The editor only hosts the view;
//! what it shows is up to its owner.

use gpui::{AnyView, Context, IntoElement, MouseButton, ScrollEvent, div, prelude::*, px};
use ui::theme;

use crate::editor::Editor;

/// The height of a peek at places in the code, in rows.
pub const PEEK_ROWS: u32 = 18;

pub(crate) struct Peek {
    view: AnyView,
}

impl Editor {
    /// Shows `view` in a gap of `rows` under `line`, replacing any peek already open. Not
    /// in one-line inputs or diff editors (their filler rows line the sides up).
    pub fn show_peek(
        &mut self,
        line: usize,
        rows: u32,
        view: AnyView,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.can_peek() {
            return false;
        }
        let line = line.min(self.rope.len_lines().saturating_sub(1));
        self.peek = Some(Peek { view });
        self.set_gap(line, rows, cx);
        true
    }

    /// Makes the peek's gap this high.
    pub fn resize_peek(&mut self, rows: u32, cx: &mut Context<Self>) {
        if let Some(line) = self.peek_line() {
            self.set_gap(line, rows, cx);
        }
    }

    /// The gap under `line`, and room to see it: the line goes near the top if the gap
    /// would run off the end.
    fn set_gap(&mut self, line: usize, rows: u32, cx: &mut Context<Self>) {
        let rope = self.rope.clone();
        self.display.set_spacers(&rope, vec![(line + 1, rows)]);
        let lh = self.line_height();
        if let Some(layout) = &self.layout {
            let height = f32::from(layout.text_bounds.size.height);
            let line_top = self.display.first_row(line) as f32 * lh;
            let gap_bottom = line_top + lh * (1. + rows as f32);
            if line_top < self.scroll.y || gap_bottom > self.scroll.y + height {
                self.scroll.y = (line_top - 3. * lh).max(0.);
            }
        }
        cx.notify();
    }

    /// Whether this editor can host a peek.
    pub fn can_peek(&self) -> bool {
        !(self.single_line || self.text_box || self.diff.is_some())
    }

    /// Closes the peek; whether one was open.
    pub fn close_peek(&mut self, cx: &mut Context<Self>) -> bool {
        if self.peek.take().is_none() {
            return false;
        }
        let rope = self.rope.clone();
        self.display.set_spacers(&rope, Vec::new());
        cx.notify();
        true
    }

    /// Escape: closes this editor's peek, or leaves the key to the editor that has one
    /// (it comes here first from the editor inside a peek).
    pub(crate) fn close_peek_action(
        &mut self,
        _: &crate::editor::ClosePeek,
        window: &mut gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if self.close_peek(cx) {
            window.focus(&self.focus_handle, cx);
        } else {
            cx.propagate();
        }
    }

    pub fn has_peek(&self) -> bool {
        self.peek.is_some()
    }

    /// The line the peek is under, while its gap is there.
    pub fn peek_line(&self) -> Option<usize> {
        self.gap().map(|(line, _)| line)
    }

    /// The line the gap is under, and its rows.
    fn gap(&self) -> Option<(usize, u32)> {
        self.peek.as_ref()?;
        let &(below, rows) = self.display.spacers().first()?;
        Some((below.checked_sub(1)?, rows))
    }

    /// The peek, placed in its gap (from the last paint), clipped to the editor.
    pub(crate) fn render_peek(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let Some((line, rows)) = self.gap() else {
            // An edit took the line away: the gap went with it.
            if self.peek.take().is_some() {
                let rope = self.rope.clone();
                self.display.set_spacers(&rope, Vec::new());
            }
            return None;
        };
        let view = self.peek.as_ref()?.view.clone();
        let layout = self.layout.as_ref()?;
        let lh = layout.line_height;
        let gap_row =
            self.display.first_row(line) + self.display.line_rows(&self.rope, line).count();
        let y = layout.row0_y + (gap_row as f32 - layout.first_row as f32) * lh
            - f32::from(layout.bounds.top());
        let left = f32::from(layout.gutter_bounds.left() - layout.bounds.left());
        let width = f32::from(layout.text_bounds.right() - layout.gutter_bounds.left());
        let _ = cx;
        Some(
            div()
                .id("editor-peek")
                .absolute()
                .top(px(y))
                .left(px(left))
                .w(px(width))
                .h(px(lh * rows as f32))
                .occlude()
                .border_t_2()
                .border_b_2()
                .border_color(theme::focus_border())
                .bg(theme::background())
                // The editor under it must not act on these.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
                .on_scroll(|_: &ScrollEvent, _, cx| cx.stop_propagation())
                .child(view)
                .into_any_element(),
        )
    }
}
