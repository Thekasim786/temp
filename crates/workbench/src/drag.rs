//! What can be dragged around the window, and how it looks while dragged.

use std::path::PathBuf;

use gpui::{App, Context, Entity, Modifiers, SharedString, Window, div, prelude::*};
use ui::theme::{self, scaled};

/// A file or folder dragged from the Explorer.
#[derive(Clone)]
pub struct DraggedEntry {
    pub path: PathBuf,
    pub is_dir: bool,
    pub name: SharedString,
}

/// An editor tab dragged from a tab strip, by tab id.
#[derive(Clone)]
pub struct DraggedTab {
    pub tab: u64,
    pub title: SharedString,
}

/// The label that follows the pointer during a drag.
pub struct DragPreview {
    label: SharedString,
}

pub fn preview(label: SharedString, cx: &mut App) -> Entity<DragPreview> {
    cx.new(|_| DragPreview { label })
}

impl Render for DragPreview {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py(scaled(2.))
            .rounded_sm()
            .border_1()
            .border_color(theme::focus_border())
            .bg(theme::menu_background())
            .text_color(theme::menu_foreground())
            .text_size(scaled(12.))
            .shadow_md()
            .child(self.label.clone())
    }
}

/// Whether the modifier that turns a move into a copy is held: Ctrl, or Option on
/// macOS, as in the system file managers.
pub fn copy_modifier(modifiers: &Modifiers) -> bool {
    if cfg!(target_os = "macos") {
        modifiers.alt
    } else {
        modifiers.control
    }
}
