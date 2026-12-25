//! Editor groups: splitting the editor area, moving between groups and editors, and
//! drawing each group (its tab strip and shown tab) where the layout puts it.

use gpui::{
    AnyElement, Bounds, DragMoveEvent, ExternalPaths, MouseDownEvent, Pixels, Point, div,
    prelude::*, px, relative, svg,
};
use std::collections::HashMap;

use ui::Icon;

use super::preview::is_markdown;
use super::*;
use crate::command_tooltip;
use crate::drag::{self, DraggedEntry, DraggedTab};
use crate::layout::{Axis, Node};

/// The most groups open at once (Ctrl+1..8 reach every one).
pub(super) const MAX_GROUPS: usize = 8;
/// Width of the draggable border between groups, at 100% zoom.
const SASH: f32 = 4.;
/// The smallest a group can be dragged to, at 100% zoom.
const MIN_GROUP_SIZE: f32 = 120.;
/// A drop this close to a group's edge (as a fraction of its size) splits the group.
const DROP_EDGE: f32 = 0.25;
/// The most files one drop opens in editors.
const MAX_DROPPED_EDITORS: usize = 20;

/// For tabs whose titles repeat in one strip, the end of the folder path that tells
/// them apart ("src", "docs/api"), shown beside the title as VS Code does. Tabs with a
/// unique title, or no file, get `None`.
fn tab_descriptions(titles: &[String], paths: &[Option<PathBuf>]) -> Vec<Option<String>> {
    let mut out = vec![None; titles.len()];
    let mut by_title: HashMap<&str, Vec<usize>> = HashMap::new();
    for (i, title) in titles.iter().enumerate() {
        by_title.entry(title.as_str()).or_default().push(i);
    }
    for tabs in by_title.values().filter(|tabs| tabs.len() > 1) {
        // Each tab's folder names, nearest first.
        let folders: Vec<Vec<String>> = tabs
            .iter()
            .map(|&i| {
                paths[i]
                    .as_deref()
                    .and_then(Path::parent)
                    .map(|dir| {
                        dir.components()
                            .rev()
                            .filter(|c| matches!(c, std::path::Component::Normal(_)))
                            .map(|c| c.as_os_str().to_string_lossy().into_owned())
                            .collect()
                    })
                    .unwrap_or_default()
            })
            .collect();
        let deepest = folders.iter().map(Vec::len).max().unwrap_or(0);
        let mut depth = 1;
        while depth < deepest {
            let distinct: HashSet<&[String]> =
                folders.iter().map(|f| &f[..depth.min(f.len())]).collect();
            if distinct.len() == tabs.len() {
                break;
            }
            depth += 1;
        }
        for (folder, &i) in folders.iter().zip(tabs) {
            if !folder.is_empty() {
                let shown: Vec<&str> = folder[..depth.min(folder.len())]
                    .iter()
                    .rev()
                    .map(String::as_str)
                    .collect();
                out[i] = Some(shown.join(std::path::MAIN_SEPARATOR_STR));
            }
        }
    }
    out
}

/// The part of a group a drop at `position` lands in: the edge it is near, or the middle
/// (`None`), which is the only choice when `can_split` is false.
fn drop_zone(
    position: Point<Pixels>,
    bounds: Bounds<Pixels>,
    can_split: bool,
) -> Option<Direction> {
    let (width, height) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    if !can_split || width <= 0. || height <= 0. {
        return None;
    }
    let x = f32::from(position.x - bounds.left()) / width;
    let y = f32::from(position.y - bounds.top()) / height;
    [
        (x, Direction::Left),
        (1. - x, Direction::Right),
        (y, Direction::Up),
        (1. - y, Direction::Down),
    ]
    .into_iter()
    .filter(|(distance, _)| *distance < DROP_EDGE)
    .min_by(|a, b| a.0.total_cmp(&b.0))
    .map(|(_, direction)| direction)
}

/// Dragged while resizing groups by the border after child `index` of split `split`.
#[derive(Clone, Copy)]
pub(super) struct SplitResize {
    split: u64,
    index: usize,
}

impl Render for SplitResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl Workspace {
    /// Switches to the tab with `id`, in whichever group it is.
    pub(super) fn activate_tab(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((group, index)) = self.find_tab(id) {
            self.activate_in(group, index, window, cx);
        }
    }

    /// Makes group `id` the active one, showing and focusing its tab.
    pub(super) fn focus_group(&mut self, id: GroupId, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(group) = self.group_index(id) {
            let index = self.groups[group].active;
            self.activate_in(group, index, window, cx);
        }
    }

    /// Adds an empty group beside group `beside` and returns its index. The caller
    /// gives it a tab right away (a group is never left empty).
    pub(super) fn new_group(&mut self, beside: GroupId, direction: Direction) -> Option<usize> {
        if self.groups.len() >= MAX_GROUPS {
            return None;
        }
        let id = self.next_group_id;
        if !self.layout.split(beside, id, direction) {
            return None;
        }
        self.next_group_id += 1;
        self.groups.push(Group::new(id));
        Some(self.groups.len() - 1)
    }

    /// Opens another view of the active editor's document in a new group beside the
    /// active one, scrolled to the same place. Both views edit the same document.
    fn split(&mut self, direction: Direction, window: &mut Window, cx: &mut Context<Self>) {
        if self.groups.len() >= MAX_GROUPS {
            return self.show_message(
                format!("At most {MAX_GROUPS} editor groups can be open at once."),
                cx,
            );
        }
        if let TabKind::Image(image) = &self.active_tab().kind {
            let path = image.read(cx).path().to_path_buf();
            if let Some(group) = self.new_group(self.group().id, direction) {
                self.add_image_tab(group, path, window, cx);
            }
            return;
        }
        let Some(editor) = self.active_tab().editor().cloned() else {
            return self.show_message("Only files can be split.".into(), cx);
        };
        let (buffer, state) = {
            let editor = editor.read(cx);
            (editor.buffer().clone(), editor.view_state())
        };
        let Some(group) = self.new_group(self.group().id, direction) else {
            return;
        };
        let view = cx.new(|cx| Editor::for_buffer(buffer, cx));
        view.update(cx, |e, cx| e.restore_view_state(state, window, cx));
        self.add_editor_view(group, view, window, cx);
    }

    /// Ctrl+1..8: focus a group by its place in reading order. Like VS Code, asking for
    /// one past the last makes it, by splitting the active editor to the right.
    fn focus_group_at(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.layout.groups().get(index) {
            Some(&id) => self.focus_group(id, window, cx),
            None => self.split(Direction::Right, window, cx),
        }
    }

    fn focus_direction(
        &mut self,
        direction: Direction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.layout.neighbor(self.group().id, direction) {
            self.focus_group(id, window, cx);
        }
    }

    /// Focuses the next or previous group in reading order, wrapping around.
    fn focus_cycle(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.layout.groups();
        let n = order.len();
        if n < 2 {
            return;
        }
        let at = order
            .iter()
            .position(|&g| g == self.group().id)
            .unwrap_or(0);
        let next = if forward {
            (at + 1) % n
        } else {
            (at + n - 1) % n
        };
        self.focus_group(order[next], window, cx);
    }

    /// Moves the active tab to the next or previous group in reading order. At the edge
    /// a new group is made, as long as this group keeps a tab.
    fn move_editor(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let order = self.layout.groups();
        let at = order
            .iter()
            .position(|&g| g == self.group().id)
            .unwrap_or(0);
        let neighbour = if forward {
            order.get(at + 1)
        } else {
            at.checked_sub(1).and_then(|i| order.get(i))
        };
        let (source, index) = (self.active_group, self.group().active);
        let target = match neighbour {
            Some(&id) => id,
            None => {
                if self.group().tabs.len() < 2 || self.groups.len() >= MAX_GROUPS {
                    return;
                }
                let direction = if forward {
                    Direction::Right
                } else {
                    Direction::Left
                };
                let Some(group) = self.new_group(self.group().id, direction) else {
                    return;
                };
                self.groups[group].id
            }
        };
        self.move_tab_to(source, index, target, None, window, cx);
    }

    /// Moves tab `index` of group `source` (an index) into group `target` (an id), at
    /// position `at` or the end, keeping its editor. If `target` already shows the same
    /// document, that view is shown instead and the moved one closes (nothing is lost:
    /// the document stays open there). A group left without tabs goes away.
    fn move_tab_to(
        &mut self,
        source: usize,
        index: usize,
        target: GroupId,
        at: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(target_index) = self.group_index(target) else {
            return;
        };
        if target_index == source || index >= self.groups[source].tabs.len() {
            return;
        }
        let tab = self.groups[source].tabs.remove(index);
        self.groups[source].mru.retain(|&t| t != tab.id);
        let same_document = tab.buffer_id(cx).and_then(|buffer| {
            self.groups[target_index]
                .tabs
                .iter()
                .find(|t| t.buffer_id(cx) == Some(buffer))
                .map(|t| t.id)
        });
        let shown = match same_document {
            Some(id) => id,
            None => {
                let id = tab.id;
                let tabs = &mut self.groups[target_index].tabs;
                match at {
                    Some(at) => tabs.insert(at.min(tabs.len()), tab),
                    None => tabs.push(tab),
                }
                id
            }
        };
        let source_id = self.groups[source].id;
        if self.groups[source].tabs.is_empty() {
            if self.layout.remove(source_id) {
                self.groups.remove(source);
                self.group_mru.retain(|&g| g != source_id);
            }
        } else {
            let group = &self.groups[source];
            let next = group
                .mru
                .iter()
                .find_map(|&id| group.tabs.iter().position(|t| t.id == id))
                .unwrap_or(0);
            self.groups[source].active = next;
        }
        // Group and tab indices may have shifted: find the tab again. Its old place is
        // gone, so it is not recorded for Go Back.
        if let Some((group, index)) = self.find_tab(shown) {
            self.active_group = group;
            self.navigating = true;
            self.activate_in(group, index, window, cx);
            self.navigating = false;
        }
    }

    // ---------------------------------------------------------------- drag and drop

    /// Notes which part of group `id` a drag is over (or that it left the group).
    fn track_group_drop(
        &mut self,
        id: GroupId,
        position: Point<Pixels>,
        bounds: Bounds<Pixels>,
        accepts: bool,
        can_split: bool,
        cx: &mut Context<Self>,
    ) {
        let here = accepts && bounds.contains(&position);
        let next = if here {
            Some((id, drop_zone(position, bounds, can_split)))
        } else if self.group_drop.is_some_and(|(g, _)| g == id) {
            None
        } else {
            return;
        };
        if self.group_drop != next {
            self.group_drop = next;
            cx.notify();
        }
    }

    /// The drop zone noted for group `id`: an edge to split off, or the middle.
    fn take_group_drop(&mut self, id: GroupId) -> Option<Direction> {
        match self.group_drop.take() {
            Some((group, zone)) if group == id => zone,
            _ => None,
        }
    }

    /// A tab dropped on group `target`: on one of its tabs (`at`), its tab strip or its
    /// middle it moves into the group (or along its own strip); on an edge it moves
    /// into a new group split off that side.
    fn drop_tab(
        &mut self,
        tab: u64,
        target: GroupId,
        at: Option<usize>,
        zone: Option<Direction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some((source, index)), Some(target_index)) =
            (self.find_tab(tab), self.group_index(target))
        else {
            return;
        };
        if let Some(direction) = zone {
            // A group's only tab dropped on its own edge would leave things as they are.
            if source == target_index && self.groups[source].tabs.len() == 1 {
                return;
            }
            let Some(group) = self.new_group(target, direction) else {
                return;
            };
            let id = self.groups[group].id;
            return self.move_tab_to(source, index, id, None, window, cx);
        }
        if source != target_index {
            return self.move_tab_to(source, index, target, at, window, cx);
        }
        // Along its own strip: it takes the place of the tab it was dropped on.
        let tabs = &mut self.groups[source].tabs;
        let at = at.map_or(index, |at| at.min(tabs.len() - 1));
        if at != index {
            let moved = tabs.remove(index);
            tabs.insert(at, moved);
        }
        // Reordering is not a move to remember for Go Back.
        self.navigating = true;
        self.activate_in(source, at, window, cx);
        self.navigating = false;
    }

    /// Files dropped on group `target` (from the Explorer or another program) open
    /// there; on an edge, in a new group split off that side.
    fn drop_files(
        &mut self,
        paths: Vec<PathBuf>,
        target: GroupId,
        zone: Option<Direction>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let total = paths.len();
        let mut files: Vec<PathBuf> = paths.into_iter().filter(|p| !p.is_dir()).collect();
        let folders = total - files.len();
        if files.len() > MAX_DROPPED_EDITORS {
            files.truncate(MAX_DROPPED_EDITORS);
            self.show_message(
                format!("Only the first {MAX_DROPPED_EDITORS} dropped files were opened."),
                cx,
            );
        } else if folders > 0 {
            self.show_message(
                "Folders cannot be opened in an editor: use File > Open Folder, or drop them on the Explorer to copy them in."
                    .into(),
                cx,
            );
        }
        let mut files = files.into_iter();
        let Some(first) = files.next() else {
            return;
        };
        match zone {
            Some(direction) if crate::image_view::is_image(&first) => {
                if let Some(group) = self.new_group(target, direction) {
                    self.add_image_tab(group, first, window, cx);
                }
            }
            Some(direction) => {
                // Open the file before making the group, so a file that cannot be read
                // never leaves an empty group behind.
                self.load_editor(first, window, cx, move |this, editor, window, cx| {
                    if let Some(group) = this.new_group(target, direction) {
                        this.add_editor_view(group, editor, window, cx);
                    }
                });
            }
            None => {
                self.focus_group(target, window, cx);
                self.open_path(&first, window, cx);
            }
        }
        for path in files {
            self.open_path(&path, window, cx);
        }
    }

    fn click_tab(
        &mut self,
        group: GroupId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.group_index(group) {
            self.activate_in(group, index, window, cx);
        }
    }

    fn close_tab_in(
        &mut self,
        group: GroupId,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(group) = self.group_index(group) {
            self.activate_in(group, index, window, cx);
            self.close_tab_at(index, window, cx);
        }
    }

    pub(super) fn register_group_actions(&self, d: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        d.on_action(cx.listener(|this, _: &SplitEditor, w, cx| this.split(Direction::Right, w, cx)))
            .on_action(cx.listener(|this, _: &SplitEditorOrthogonal, w, cx| {
                this.split(Direction::Down, w, cx)
            }))
            .on_action(
                cx.listener(|this, _: &SplitEditorRight, w, cx| {
                    this.split(Direction::Right, w, cx)
                }),
            )
            .on_action(
                cx.listener(|this, _: &SplitEditorDown, w, cx| this.split(Direction::Down, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SplitEditorLeft, w, cx| this.split(Direction::Left, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &SplitEditorUp, w, cx| this.split(Direction::Up, w, cx)),
            )
            .on_action(
                cx.listener(|this, a: &FocusGroupAt, w, cx| this.focus_group_at(a.index, w, cx)),
            )
            .on_action(cx.listener(|this, _: &FocusLeftGroup, w, cx| {
                this.focus_direction(Direction::Left, w, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusRightGroup, w, cx| {
                this.focus_direction(Direction::Right, w, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusAboveGroup, w, cx| {
                this.focus_direction(Direction::Up, w, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusBelowGroup, w, cx| {
                this.focus_direction(Direction::Down, w, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusNextGroup, w, cx| this.focus_cycle(true, w, cx)))
            .on_action(
                cx.listener(|this, _: &FocusPreviousGroup, w, cx| this.focus_cycle(false, w, cx)),
            )
            .on_action(
                cx.listener(|this, _: &MoveEditorToNextGroup, w, cx| this.move_editor(true, w, cx)),
            )
            .on_action(cx.listener(|this, _: &MoveEditorToPreviousGroup, w, cx| {
                this.move_editor(false, w, cx)
            }))
            .on_action(cx.listener(|this, _: &EvenEditorWidths, _, cx| {
                this.layout.even(None);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleEditorGroupLayout, _, cx| {
                this.layout.flip();
                cx.notify();
            }))
    }

    /// Moves a border between groups while it is dragged. `bounds` is the split's area.
    fn resize_split(
        &mut self,
        split: u64,
        axis: Axis,
        children: usize,
        event: &DragMoveEvent<SplitResize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let drag = *event.drag(cx);
        if drag.split != split {
            return;
        }
        let scale = f32::from(window.rem_size()) / theme::BASE_REM;
        let sash = SASH * scale;
        let (offset, size) = match axis {
            Axis::Row => (
                event.event.position.x - event.bounds.left(),
                event.bounds.size.width,
            ),
            Axis::Column => (
                event.event.position.y - event.bounds.top(),
                event.bounds.size.height,
            ),
        };
        // The borders take space too: positions are in the space left for the groups.
        let content = f32::from(size) - sash * children.saturating_sub(1) as f32;
        if content <= 1. {
            return;
        }
        let fraction = (f32::from(offset) - sash * (drag.index as f32 + 0.5)) / content;
        let min = (MIN_GROUP_SIZE * scale / content).min(0.5);
        self.layout.resize(split, drag.index, fraction, min);
        cx.notify();
    }

    /// The editor area: every group where the layout puts it.
    pub(super) fn render_editor_groups(&self, zen: bool, cx: &mut Context<Self>) -> AnyElement {
        self.render_node(self.layout.root(), zen, cx)
    }

    fn render_node(&self, node: &Node, zen: bool, cx: &mut Context<Self>) -> AnyElement {
        let split = match node {
            Node::Group(id) => return self.render_group(*id, zen, cx),
            Node::Split(split) => split,
        };
        let (id, axis, children) = (split.id, split.axis, split.children.len());
        let mut element = div()
            .id(("split", id))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .map(|d| match axis {
                Axis::Row => d.flex_row(),
                Axis::Column => d.flex_col(),
            })
            .on_drag_move(cx.listener(move |this, event, window, cx| {
                this.resize_split(id, axis, children, event, window, cx)
            }));
        for (i, (child, weight)) in split.children.iter().zip(&split.weights).enumerate() {
            if i > 0 {
                element = element.child(Self::render_sash(id, i - 1, axis, cx));
            }
            element = element.child(
                div()
                    .flex()
                    .flex_basis(relative(0.))
                    .flex_grow(*weight)
                    .flex_shrink(1.)
                    .min_w_0()
                    .min_h_0()
                    .child(self.render_node(child, zen, cx)),
            );
        }
        element.into_any_element()
    }

    /// The border between two groups: drag it to resize them, double-click it to give
    /// the split's groups equal sizes.
    fn render_sash(
        split: u64,
        index: usize,
        axis: Axis,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .id(("sash", index))
            .flex_none()
            .flex()
            .justify_center()
            .items_center()
            .map(|d| match axis {
                Axis::Row => d.w(scaled(SASH)).flex_row().cursor_col_resize(),
                Axis::Column => d.h(scaled(SASH)).flex_col().cursor_row_resize(),
            })
            .hover(|d| d.bg(theme::focus_border()))
            .child(div().bg(theme::border()).map(|d| match axis {
                Axis::Row => d.w(px(1.)).h_full(),
                Axis::Column => d.h(px(1.)).w_full(),
            }))
            .on_drag(SplitResize { split, index }, |drag, _, _, cx| {
                let drag = *drag;
                cx.new(|_| drag)
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.layout.even(Some(split));
                    cx.notify();
                }
            }))
    }

    fn render_group(&self, id: GroupId, zen: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(index) = self.group_index(id) else {
            return div().into_any_element();
        };
        let group = &self.groups[index];
        let active = index == self.active_group;
        let shown = group.tabs.get(group.active);
        let content = match shown.map(|t| &t.kind) {
            Some(TabKind::Editor(e)) => e.clone().into_any_element(),
            Some(TabKind::Shortcuts(k)) => k.clone().into_any_element(),
            Some(TabKind::Settings(s)) => s.clone().into_any_element(),
            Some(TabKind::Welcome(w)) => w.clone().into_any_element(),
            Some(TabKind::Diff(d, _)) => d.clone().into_any_element(),
            Some(TabKind::Graph(g)) => g.clone().into_any_element(),
            Some(TabKind::Preview(p, _)) => p.clone().into_any_element(),
            Some(TabKind::Image(i)) => i.clone().into_any_element(),
            Some(TabKind::Extension(p)) => p.clone().into_any_element(),
            Some(TabKind::Page(p)) => p.clone().into_any_element(),
            Some(TabKind::Unloaded(tab)) => self.render_unloaded(tab),
            Some(TabKind::Asleep(asleep)) => self.render_asleep(asleep, cx),
            Some(TabKind::Custom(custom)) => {
                let tab = shown.map_or(0, |t| t.id);
                self.render_custom(tab, custom, cx)
            }
            None => div().into_any_element(),
        };
        let can_split = self.groups.len() < MAX_GROUPS;
        let drop_overlay = self
            .group_drop
            .filter(|(g, _)| *g == id && cx.has_active_drag())
            .map(|(_, zone)| {
                let overlay = div().absolute().bg(theme::editor_group_drop());
                match zone {
                    None => overlay.inset_0(),
                    Some(Direction::Left) => overlay.top_0().bottom_0().left_0().w(relative(0.5)),
                    Some(Direction::Right) => overlay.top_0().bottom_0().right_0().w(relative(0.5)),
                    Some(Direction::Up) => overlay.left_0().right_0().top_0().h(relative(0.5)),
                    Some(Direction::Down) => overlay.left_0().right_0().bottom_0().h(relative(0.5)),
                }
            });
        div()
            .id(("group", id))
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            // Clicking anywhere in a group makes it the active one; the click then goes
            // on to whatever it was on.
            .capture_any_mouse_down(cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                if this.group().id != id {
                    this.focus_group(id, window, cx);
                }
            }))
            .when(!zen, |d| {
                d.child(self.render_tab_bar(index, active, cx))
                    .when_some(self.groups[index].crumbs.as_ref(), |d, crumbs| {
                        d.child(Self::render_breadcrumbs(crumbs, id, cx))
                    })
            })
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .relative()
                    .child(content)
                    .when(active && self.find.visible, |d| {
                        d.child(ui::over_pages(self.render_find_bar(cx)))
                    })
                    .children(drop_overlay)
                    .on_drag_move(
                        cx.listener(move |this, e: &DragMoveEvent<DraggedTab>, _, cx| {
                            this.track_group_drop(
                                id,
                                e.event.position,
                                e.bounds,
                                true,
                                can_split,
                                cx,
                            )
                        }),
                    )
                    .on_drag_move(cx.listener(
                        move |this, e: &DragMoveEvent<DraggedEntry>, _, cx| {
                            let file = !e.drag(cx).is_dir;
                            this.track_group_drop(
                                id,
                                e.event.position,
                                e.bounds,
                                file,
                                can_split,
                                cx,
                            )
                        },
                    ))
                    .on_drag_move(cx.listener(
                        move |this, e: &DragMoveEvent<ExternalPaths>, _, cx| {
                            this.track_group_drop(
                                id,
                                e.event.position,
                                e.bounds,
                                true,
                                can_split,
                                cx,
                            )
                        },
                    ))
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                        let zone = this.take_group_drop(id);
                        this.drop_tab(dragged.tab, id, None, zone, window, cx)
                    }))
                    .on_drop(
                        cx.listener(move |this, dragged: &DraggedEntry, window, cx| {
                            let zone = this.take_group_drop(id);
                            if !dragged.is_dir {
                                this.drop_files(vec![dragged.path.clone()], id, zone, window, cx)
                            }
                        }),
                    )
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                        let zone = this.take_group_drop(id);
                        this.drop_files(paths.paths().to_vec(), id, zone, window, cx)
                    })),
            )
            .into_any_element()
    }

    /// A group's tab strip, with a Split Editor button when its tab is a text editor.
    fn render_tab_bar(
        &self,
        group: usize,
        group_active: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let g = &self.groups[group];
        let gid = g.id;
        let splittable = g.tabs.get(g.active).is_some_and(|t| t.editor().is_some());
        let markdown = g
            .tabs
            .get(g.active)
            .and_then(|t| t.editor())
            .is_some_and(|e| is_markdown(e, cx));
        let titles: Vec<String> = g.tabs.iter().map(|t| t.title(cx)).collect();
        let paths: Vec<Option<PathBuf>> = g.tabs.iter().map(|t| t.path(cx)).collect();
        // Run Code's button, for a file in a language it knows; Stop while it runs.
        let run_button = splittable
            && paths
                .get(g.active)
                .and_then(|p| p.as_deref())
                .and_then(crate::run_code::language_id)
                .is_some();
        let running = run_button && self.code_running(cx);
        let mut descriptions = tab_descriptions(&titles, &paths);
        let mut titles = titles.into_iter();
        if let Some(tab) = g.tabs.get(g.active) {
            g.strip.follow(tab.id, g.active);
        }
        div()
            .h(scaled(35.))
            .flex()
            .flex_row()
            .flex_none()
            .bg(theme::panel_background())
            .child(
                div()
                    .id("tabs")
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .flex()
                    .flex_row()
                    .overflow_x_scroll()
                    .track_scroll(&g.strip.scroll)
                    // Dropped past the last tab: to the end of this group.
                    .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                        this.drop_tab(dragged.tab, gid, Some(usize::MAX), None, window, cx)
                    }))
                    .on_drop(
                        cx.listener(move |this, dragged: &DraggedEntry, window, cx| {
                            if !dragged.is_dir {
                                this.drop_files(vec![dragged.path.clone()], gid, None, window, cx)
                            }
                        }),
                    )
                    .on_drop(cx.listener(move |this, paths: &ExternalPaths, window, cx| {
                        this.drop_files(paths.paths().to_vec(), gid, None, window, cx)
                    }))
                    .children(g.tabs.iter().enumerate().map(|(ix, tab)| {
                        let shown = ix == g.active;
                        let dirty = tab.dirty(cx);
                        let title = titles.next().unwrap_or_default();
                        let description = descriptions.get_mut(ix).and_then(Option::take);
                        let dragged = DraggedTab {
                            tab: tab.id,
                            title: title.clone().into(),
                        };
                        div()
                            .id(("tab", ix))
                            .group("tab")
                            .relative()
                            .h_full()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap_2()
                            .pl_3()
                            .pr_2()
                            .border_r_1()
                            .border_color(theme::border())
                            .cursor_pointer()
                            .map(|d| {
                                if shown {
                                    d.bg(theme::background())
                                        .text_color(if group_active {
                                            theme::tab_active_foreground()
                                        } else {
                                            theme::muted_foreground()
                                        })
                                        // GPUI has one border color per element, so the
                                        // active tab's top accent is its own strip.
                                        .when(group_active, |d| {
                                            d.child(
                                                div()
                                                    .absolute()
                                                    .top_0()
                                                    .left_0()
                                                    .right_0()
                                                    .h(px(1.))
                                                    .bg(theme::tab_active_border()),
                                            )
                                        })
                                } else {
                                    d.bg(theme::tab_inactive())
                                        .text_color(theme::muted_foreground())
                                }
                            })
                            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                this.click_tab(gid, ix, window, cx)
                            }))
                            .on_drag(dragged, |dragged, _, _, cx| {
                                drag::preview(dragged.title.clone(), cx)
                            })
                            .drag_over::<DraggedTab>(|style, _, _, _| {
                                style.bg(theme::editor_group_drop())
                            })
                            .on_drop(cx.listener(move |this, dragged: &DraggedTab, window, cx| {
                                this.drop_tab(dragged.tab, gid, Some(ix), None, window, cx)
                            }))
                            .on_mouse_down(
                                MouseButton::Middle,
                                cx.listener(move |this, _, window, cx| {
                                    this.close_tab_in(gid, ix, window, cx)
                                }),
                            )
                            .child(tab.icon(&title))
                            .child(title)
                            .when_some(description, |d, description| {
                                d.child(
                                    div()
                                        .text_size(scaled(11.))
                                        .text_color(theme::muted_foreground())
                                        .child(description),
                                )
                            })
                            .child(
                                // The close button of the shown tab, of the one under
                                // the mouse and, as a dot, of those not saved.
                                div()
                                    .id(("close", ix))
                                    .group("close")
                                    .relative()
                                    .size(scaled(20.))
                                    .rounded_sm()
                                    .when(!shown && !dirty, |d| {
                                        d.invisible().group_hover("tab", |d| d.visible())
                                    })
                                    .hover(|d| d.bg(theme::list_hover()))
                                    .tooltip(|_, cx| ui::tooltip("Close", cx))
                                    .child(tab_mark(Icon::Close).when(dirty, |d| {
                                        d.invisible().group_hover("close", |d| d.visible())
                                    }))
                                    .when(dirty, |d| {
                                        d.child(
                                            tab_mark(Icon::Dot)
                                                .group_hover("close", |d| d.invisible()),
                                        )
                                    })
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            cx.stop_propagation();
                                            this.close_tab_in(gid, ix, window, cx);
                                        },
                                    )),
                            )
                    })),
            )
            .when(splittable, |d| {
                d.child(
                    div()
                        .flex_none()
                        .h_full()
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_1()
                        .when(run_button, |d| {
                            let (icon, title, command) = if running {
                                (Icon::DebugStop, "Stop Code Run", "code-runner.stop")
                            } else {
                                (Icon::Play, "Run Code", "code-runner.run")
                            };
                            d.child(
                                ui::plain_icon_button("run-code", icon)
                                    .tooltip(command_tooltip(title, command))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.focus_group(gid, window, cx);
                                            if running {
                                                this.stop_code_run(&StopCodeRun, cx);
                                            } else {
                                                this.run_code(&RunCode, window, cx);
                                            }
                                        },
                                    )),
                            )
                        })
                        .when(markdown, |d| {
                            d.child(
                                ui::plain_icon_button("markdown-preview", Icon::Preview)
                                    .tooltip(command_tooltip(
                                        "Open Preview to the Side",
                                        "markdown.showPreviewToSide",
                                    ))
                                    .on_click(cx.listener(
                                        move |this, _: &ClickEvent, window, cx| {
                                            this.focus_group(gid, window, cx);
                                            this.markdown_preview(true, window, cx);
                                        },
                                    )),
                            )
                        })
                        .child(
                            ui::plain_icon_button("split-editor", Icon::Split)
                                .tooltip(command_tooltip(
                                    "Split Editor Right",
                                    "workbench.action.splitEditor",
                                ))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.focus_group(gid, window, cx);
                                    this.split(Direction::Right, window, cx);
                                })),
                        ),
                )
            })
    }
}

/// A mark in the middle of a tab's close button.
fn tab_mark(icon: Icon) -> gpui::Svg {
    svg()
        .absolute()
        .top(scaled(2.))
        .left(scaled(2.))
        .path(icon.path())
        .size(scaled(16.))
        .text_color(theme::foreground())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{point, px, size};

    fn zone(x: f32, y: f32, can_split: bool) -> Option<Direction> {
        let bounds = Bounds::new(point(px(100.), px(50.)), size(px(400.), px(200.)));
        drop_zone(point(px(100. + x), px(50. + y)), bounds, can_split)
    }

    #[test]
    fn repeated_tab_titles_get_their_folders() {
        let sep = std::path::MAIN_SEPARATOR_STR;
        let p = |s: &str| Some(PathBuf::from(s.replace('/', sep)));
        let titles: Vec<String> = ["mod.rs", "main.rs", "mod.rs", "mod.rs", "Untitled-1"]
            .map(String::from)
            .into();
        let paths = [
            p("/w/src/net/mod.rs"),
            p("/w/src/main.rs"),
            p("/w/tests/net/mod.rs"),
            p("/w/src/db/mod.rs"),
            None,
        ];
        let d = tab_descriptions(&titles, &paths);
        assert_eq!(d[0], Some(format!("src{sep}net")));
        assert_eq!(d[1], None);
        assert_eq!(d[2], Some(format!("tests{sep}net")));
        assert_eq!(d[3], Some(format!("src{sep}db")));
        assert_eq!(d[4], None);
        // One folder up is enough when it differs.
        let two = tab_descriptions(
            &["a.txt".to_string(), "a.txt".to_string()],
            &[p("/w/docs/a.txt"), p("/w/src/a.txt")],
        );
        assert_eq!(two, [Some("docs".to_string()), Some("src".to_string())]);
    }

    #[test]
    fn drops_near_an_edge_split_that_side() {
        assert_eq!(zone(200., 100., true), None);
        assert_eq!(zone(10., 100., true), Some(Direction::Left));
        assert_eq!(zone(390., 100., true), Some(Direction::Right));
        assert_eq!(zone(200., 10., true), Some(Direction::Up));
        assert_eq!(zone(200., 190., true), Some(Direction::Down));
        // In a corner, the nearer edge wins.
        assert_eq!(zone(5., 30., true), Some(Direction::Left));
        assert_eq!(zone(60., 4., true), Some(Direction::Up));
        // With no room for another group, everything drops into this one.
        assert_eq!(zone(10., 100., false), None);
    }
}
