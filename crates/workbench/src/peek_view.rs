//! What a peek shows (Peek Definition, Peek References and the like): the places a
//! language server found, grouped by file, and the selected one in an editor beside
//! them.
//!
//! - A file already open in a tab is shown through that tab's document, so it can be
//!   edited right here and the tab sees the change. Any other file is read from disk
//!   (in the background) into a read-only document: editing it here would leave
//!   changes with no tab to save them from.
//! - The list is virtualized; the code shown for each place was read once, in the
//!   background, before the peek opened.

use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};

use editor::{Buffer, Editor};
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, ScrollStrategy,
    SharedString, Task, UniformListScrollHandle, WeakEntity, Window, div, prelude::*, uniform_list,
};
use text::Rope;
use ui::Row as _;
use ui::theme::{self, scaled};
use ui::{Icon, icon_button};

use crate::actions::peek;
use crate::language_servers::Target;

const ROW_HEIGHT: f32 = 22.;
/// At most this many places are listed.
const MAX_PEEK_ITEMS: usize = 2_000;
/// Files larger than this are not read for a preview (double-click opens them).
const MAX_PREVIEW_BYTES: u64 = 4 * 1024 * 1024;
/// Previews kept for switching back and forth between files.
const MAX_CACHED_PREVIEWS: usize = 8;
/// Longest line of code shown in the list.
const MAX_CODE_CHARS: usize = 200;

/// One place, with the line of code there.
pub struct PeekItem {
    pub target: Target,
    pub line: usize,
    pub col: usize,
    pub code: SharedString,
}

pub struct PeekFile {
    pub path: PathBuf,
    pub name: SharedString,
    pub dir: SharedString,
    pub items: Vec<PeekItem>,
}

/// Groups `targets` by file (files in path order, places in line order), reading
/// each file not in `open` once for the lines of code. Runs in the background.
pub fn peek_files(
    targets: Vec<Target>,
    open: HashMap<PathBuf, Rope>,
    root: Option<&Path>,
) -> Vec<PeekFile> {
    let mut by_path: HashMap<PathBuf, Vec<Target>> = HashMap::new();
    for target in targets.into_iter().take(MAX_PEEK_ITEMS) {
        by_path.entry(target.path.clone()).or_default().push(target);
    }
    let mut files: Vec<PeekFile> = by_path
        .into_iter()
        .map(|(path, targets)| {
            let rope = open.get(&path).cloned().or_else(|| {
                std::fs::metadata(&path)
                    .ok()
                    .filter(|m| m.len() <= MAX_PREVIEW_BYTES)
                    .and_then(|_| text::Document::open(&path).ok())
                    .map(|d| d.rope)
            });
            let mut items: Vec<PeekItem> = targets
                .into_iter()
                .map(|target| {
                    let (line, col, code) = match &rope {
                        Some(rope) => {
                            let start = target.char_range(rope).start;
                            let (line, col) = text::line_col(rope, start);
                            // Only the start of the line is copied (it may be very long).
                            let code: String = rope
                                .line(line)
                                .chars()
                                .skip_while(|c| c.is_whitespace())
                                .take(MAX_CODE_CHARS)
                                .collect();
                            let code = code.trim_end().to_owned();
                            (line, col, code)
                        }
                        None => (
                            target.range.start.line as usize,
                            target.range.start.character as usize,
                            String::new(),
                        ),
                    };
                    PeekItem {
                        target,
                        line,
                        col,
                        code: code.into(),
                    }
                })
                .collect();
            items.sort_by_key(|i| (i.line, i.col));
            items.dedup_by_key(|i| (i.line, i.col));
            let shown = root
                .and_then(|r| path.strip_prefix(r).ok())
                .unwrap_or(&path);
            let name = shown
                .file_name()
                .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            let dir = shown
                .parent()
                .map_or_else(String::new, |d| d.display().to_string());
            PeekFile {
                path,
                name: name.into(),
                dir: dir.into(),
                items,
            }
        })
        .collect();
    files.sort_by(|a, b| a.path.cmp(&b.path));
    files
}

pub enum PeekEvent {
    /// Open this place in its own tab (and close the peek).
    Open(Target),
    Close,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Row {
    File(usize),
    Item(usize, usize),
}

pub struct PeekView {
    /// What a place is called, singular and plural: "reference", "references" ...
    nouns: [&'static str; 2],
    files: Vec<PeekFile>,
    /// Places in all files.
    total: usize,
    collapsed: HashSet<usize>,
    rows: Vec<Row>,
    selected: Option<(usize, usize)>,
    /// Documents of open tabs, by path, when the peek opened.
    open_buffers: HashMap<PathBuf, WeakEntity<Buffer>>,
    /// Recently shown previews, the newest last.
    previews: Vec<(PathBuf, Entity<Editor>)>,
    preview: Option<Entity<Editor>>,
    preview_note: Option<SharedString>,
    load_task: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    focus_handle: FocusHandle,
}

impl EventEmitter<PeekEvent> for PeekView {}

impl Focusable for PeekView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PeekView {
    /// A peek over `files`, starting at the first place at or after `from` (the file
    /// and line the peek was opened on), or the first place.
    pub fn new(
        nouns: [&'static str; 2],
        files: Vec<PeekFile>,
        open_buffers: HashMap<PathBuf, WeakEntity<Buffer>>,
        from: (&Path, usize),
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let total = files.iter().map(|f| f.items.len()).sum();
        let mut view = Self {
            nouns,
            files,
            total,
            collapsed: HashSet::new(),
            rows: Vec::new(),
            selected: None,
            open_buffers,
            previews: Vec::new(),
            preview: None,
            preview_note: None,
            load_task: None,
            scroll: UniformListScrollHandle::new(),
            focus_handle: cx.focus_handle(),
        };
        view.rebuild_rows();
        let start = view
            .files
            .iter()
            .position(|f| f.path == from.0)
            .and_then(|f| {
                let items = &view.files[f].items;
                let i = items.iter().position(|i| i.line >= from.1).unwrap_or(0);
                (!items.is_empty()).then_some((f, i))
            })
            .or_else(|| {
                view.files
                    .iter()
                    .position(|f| !f.items.is_empty())
                    .map(|f| (f, 0))
            });
        if let Some((f, i)) = start {
            view.select(f, i, window, cx);
        }
        view
    }

    fn rebuild_rows(&mut self) {
        let mut rows = Vec::new();
        for (f, file) in self.files.iter().enumerate() {
            rows.push(Row::File(f));
            if !self.collapsed.contains(&f) {
                rows.extend((0..file.items.len()).map(|i| Row::Item(f, i)));
            }
        }
        self.rows = rows;
    }

    fn selected_row(&self) -> Option<usize> {
        let (f, i) = self.selected?;
        self.rows.iter().position(|r| *r == Row::Item(f, i))
    }

    /// Shows place `i` of file `f` in the preview.
    fn select(&mut self, f: usize, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(file) = self.files.get(f) else {
            return;
        };
        if i >= file.items.len() {
            return;
        }
        self.selected = Some((f, i));
        let path = file.path.clone();
        if let Some(row) = self.selected_row() {
            self.scroll.scroll_to_item(row, ScrollStrategy::Center);
        }
        // The open tab's document when there is one, else a read-only copy.
        let live = self.open_buffers.get(&path).and_then(WeakEntity::upgrade);
        let cached = self
            .previews
            .iter()
            .position(|(p, e)| {
                *p == path
                    && live
                        .as_ref()
                        .is_none_or(|b| e.read(cx).buffer().entity_id() == b.entity_id())
            })
            .map(|k| self.previews.remove(k).1);
        let editor = match (cached, live) {
            (Some(editor), _) => editor,
            (None, Some(buffer)) => cx.new(|cx| Editor::for_buffer(buffer, cx)),
            (None, None) => return self.load_preview(path, window, cx),
        };
        self.show(path, editor, window, cx);
    }

    fn show(
        &mut self,
        path: PathBuf,
        editor: Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.previews.retain(|(p, _)| *p != path);
        self.previews.push((path, editor.clone()));
        if self.previews.len() > MAX_CACHED_PREVIEWS {
            self.previews.remove(0);
        }
        self.preview_note = None;
        if let Some((f, i)) = self.selected
            && let Some(item) = self.files.get(f).and_then(|file| file.items.get(i))
        {
            let target = item.target.clone();
            editor.update(cx, |e, cx| {
                let range = target.char_range(e.rope());
                e.center_cursor = true;
                e.select_range(range, window, cx);
            });
        }
        self.preview = Some(editor);
        cx.notify();
    }

    /// Reads a file that is not open, in the background, into a read-only preview.
    fn load_preview(&mut self, path: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        self.preview = None;
        self.preview_note = Some("Reading the file…".into());
        let read = path.clone();
        let task = cx.background_spawn(async move {
            let size = std::fs::metadata(&read).map_err(|e| e.to_string())?.len();
            if size > MAX_PREVIEW_BYTES {
                return Err(
                    "This file is too large to show here: double-click a place to open it."
                        .to_string(),
                );
            }
            text::Document::open(&read)
                .map(|d| d.rope)
                .map_err(|e| format!("The file could not be read: {e}"))
        });
        self.load_task = Some(cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                // Another place may have been picked meanwhile.
                let still = this
                    .selected
                    .and_then(|(f, _)| this.files.get(f))
                    .is_some_and(|f| f.path == path);
                if !still {
                    return;
                }
                match result {
                    Ok(rope) => {
                        let buffer = cx.new(|_| Buffer::read_only(rope, &path));
                        let editor = cx.new(|cx| Editor::for_buffer(buffer, cx));
                        this.show(path, editor, window, cx);
                    }
                    Err(note) => {
                        this.preview_note = Some(note.into());
                        cx.notify();
                    }
                }
            })
            .ok();
        }));
        cx.notify();
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some((f, i)) = self.selected
            && let Some(item) = self.files.get(f).and_then(|file| file.items.get(i))
        {
            cx.emit(PeekEvent::Open(item.target.clone()));
        }
    }

    fn activate_row(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        match self.rows.get(row).copied() {
            Some(Row::File(f)) => {
                if !self.collapsed.remove(&f) {
                    self.collapsed.insert(f);
                }
                self.rebuild_rows();
                cx.notify();
            }
            Some(Row::Item(f, i)) => self.select(f, i, window, cx),
            None => {}
        }
    }

    /// Down and Up step through the places (file rows are skipped).
    fn step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let mut items = self.rows.iter().filter_map(|r| match *r {
            Row::Item(f, i) => Some((f, i)),
            Row::File(_) => None,
        });
        let next = match self.selected {
            None => items.next(),
            Some(at) if forward => items.skip_while(|x| *x != at).nth(1),
            Some(at) => items.take_while(|x| *x != at).last(),
        };
        if let Some((f, i)) = next {
            self.select(f, i, window, cx);
        }
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        range
            .filter_map(|ix| {
                let row = *self.rows.get(ix)?;
                let base = div()
                    .id(("peek-row", ix))
                    .w_full()
                    .h(scaled(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, e: &ClickEvent, window, cx| {
                        window.focus(&this.focus_handle, cx);
                        this.activate_row(ix, window, cx);
                        if e.click_count() == 2 {
                            this.open_selected(cx);
                        }
                    }));
                Some(match row {
                    Row::File(f) => {
                        let file = &self.files[f];
                        let folded = self.collapsed.contains(&f);
                        base.pl_1()
                            .list_row(false)
                            .child(ui::chevron(!folded))
                            .child(div().flex_none().child(file.name.clone()))
                            .child(
                                div()
                                    .min_w_0()
                                    .flex_1()
                                    .text_ellipsis()
                                    .text_size(scaled(11.))
                                    .text_color(theme::muted_foreground())
                                    .child(file.dir.clone()),
                            )
                            .child(ui::count_badge(file.items.len().to_string()))
                            .into_any_element()
                    }
                    Row::Item(f, i) => {
                        let item = &self.files[f].items[i];
                        let selected = self.selected == Some((f, i));
                        base.pl(scaled(22.))
                            .list_row(selected)
                            .child(
                                div()
                                    .flex_none()
                                    .text_size(scaled(11.))
                                    .text_color(theme::muted_foreground())
                                    .child(format!("{}", item.line + 1)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .font_family(theme::FONT_FAMILY)
                                    .text_size(scaled(12.))
                                    .child(if item.code.is_empty() {
                                        SharedString::from("(not read)")
                                    } else {
                                        item.code.clone()
                                    }),
                            )
                            .into_any_element()
                    }
                })
            })
            .collect()
    }
}

impl Render for PeekView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let (name, dir) = self
            .selected
            .and_then(|(f, _)| self.files.get(f))
            .map(|f| (f.name.clone(), f.dir.clone()))
            .unwrap_or_default();
        let read_only = self
            .preview
            .as_ref()
            .is_some_and(|e| e.read(cx).buffer().read(cx).is_read_only());
        div()
            .size_full()
            .flex()
            .flex_col()
            .font_family(theme::UI_FONT_FAMILY)
            .text_size(scaled(13.))
            .child(
                div()
                    .flex_none()
                    .h(scaled(26.))
                    .px_2()
                    .flex()
                    .items_center()
                    .gap_2()
                    .bg(theme::panel_background())
                    .border_b_1()
                    .border_color(theme::border())
                    .child(div().flex_none().child(name))
                    .child(
                        div()
                            .min_w_0()
                            .text_ellipsis()
                            .text_size(scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child(dir),
                    )
                    .when(read_only, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(scaled(11.))
                                .text_color(theme::muted_foreground())
                                .child("(read-only: not open in a tab)"),
                        )
                    })
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex_none()
                            .text_size(scaled(12.))
                            .text_color(theme::muted_foreground())
                            .child(format!(
                                "{} {}",
                                self.total,
                                self.nouns[usize::from(self.total != 1)]
                            )),
                    )
                    .child(
                        icon_button("peek-close", Icon::Close, "Close (Escape)").on_click(
                            cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(PeekEvent::Close)),
                        ),
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_row()
                    .child(div().flex_1().min_w_0().h_full().relative().map(|d| {
                        match (&self.preview, &self.preview_note) {
                            (Some(editor), None) => d.child(editor.clone()),
                            (_, note) => d.child(
                                div()
                                    .p_3()
                                    .text_color(theme::muted_foreground())
                                    .child(note.clone().unwrap_or_default()),
                            ),
                        }
                    }))
                    .child(
                        div()
                            .key_context("PeekList")
                            .track_focus(&self.focus_handle)
                            .on_action(cx.listener(|this, _: &peek::SelectNext, w, cx| {
                                this.step(true, w, cx)
                            }))
                            .on_action(cx.listener(|this, _: &peek::SelectPrevious, w, cx| {
                                this.step(false, w, cx)
                            }))
                            .on_action(
                                cx.listener(|this, _: &peek::Open, _, cx| this.open_selected(cx)),
                            )
                            .flex_none()
                            .w(scaled(300.))
                            .h_full()
                            .border_l_1()
                            .border_color(theme::border())
                            .bg(theme::panel_background())
                            .child(
                                ui::inset(uniform_list(
                                    "peek-list",
                                    self.rows.len(),
                                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                                ))
                                .track_scroll(&self.scroll)
                                .size_full(),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lsp::lsp_types::{Position, Range as LspRange};
    use lsp::position::Encoding;

    fn at(path: &Path, line: u32, character: u32) -> Target {
        let start = Position { line, character };
        Target {
            path: path.to_path_buf(),
            range: LspRange { start, end: start },
            encoding: Encoding::Utf16,
        }
    }

    #[test]
    fn places_are_grouped_by_file_in_order() {
        let root = std::env::temp_dir().join(format!("peek-files-{}", std::process::id()));
        std::fs::create_dir_all(root.join("src")).unwrap();
        let on_disk = root.join("src").join("b.rs");
        std::fs::write(&on_disk, "fn b() {}\n    let x = b();\n").unwrap();
        // Open in a tab with unsaved text: that text is used, not the disk's.
        let open_file = root.join("a.rs");
        let open = HashMap::from([(open_file.clone(), Rope::from_str("one\ntwo\nthree\n"))]);
        let missing = root.join("gone.rs");

        let files = peek_files(
            vec![
                at(&on_disk, 1, 12),
                at(&open_file, 2, 0),
                at(&on_disk, 0, 3),
                at(&open_file, 0, 1),
                at(&open_file, 2, 0), // the same place twice
                at(&missing, 4, 2),
            ],
            open,
            Some(&root),
        );
        std::fs::remove_dir_all(&root).ok();

        let names: Vec<&str> = files.iter().map(|f| f.name.as_ref()).collect();
        assert_eq!(names, ["a.rs", "gone.rs", "b.rs"]);
        assert_eq!(files[2].dir.as_ref(), "src");

        let a: Vec<(usize, usize, &str)> = files[0]
            .items
            .iter()
            .map(|i| (i.line, i.col, i.code.as_ref()))
            .collect();
        assert_eq!(a, [(0, 1, "one"), (2, 0, "three")]);

        let b: Vec<(usize, &str)> = files[2]
            .items
            .iter()
            .map(|i| (i.line, i.code.as_ref()))
            .collect();
        assert_eq!(b, [(0, "fn b() {}"), (1, "let x = b();")]);

        // A file that cannot be read still lists its place, without code.
        assert_eq!(files[1].items.len(), 1);
        assert_eq!((files[1].items[0].line, files[1].items[0].col), (4, 2));
        assert!(files[1].items[0].code.is_empty());
    }

    #[test]
    fn the_number_of_places_is_capped() {
        let path = std::env::temp_dir().join("peek-cap-not-there.rs");
        let targets = (0..MAX_PEEK_ITEMS as u32 + 50)
            .map(|line| at(&path, line, 0))
            .collect();
        let files = peek_files(targets, HashMap::new(), None);
        assert_eq!(files[0].items.len(), MAX_PEEK_ITEMS);
    }
}
