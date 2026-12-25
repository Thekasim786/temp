//! The Search view (Ctrl+Shift+F): search every file in the folder, with match case,
//! whole word, regular expressions, include/exclude globs and replace in files.
//!
//! Searching runs on background threads (the `search` crate) and results stream in
//! every few milliseconds while it runs. Typing searches after a short pause; a new
//! search cancels the one running. Results are virtualized, so 20,000 matches scroll
//! as smoothly as 20.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, HighlightStyle,
    ScrollStrategy, SharedString, StrikethroughStyle, StyledText, Subscription, Task,
    UniformListScrollHandle, Window, div, prelude::*, px, svg, uniform_list,
};

use crate::actions::*;
use editor::{Editor, EditorEvent};
use search::{Buffers, FileMatches, Limits, LineMatch, Matcher, Options, Summary};
use ui::Row as _;
use ui::theme::{self, scaled};
use ui::{FileIcon, Icon, chevron, icon_button};

/// Typing pauses this long before a search starts.
const DEBOUNCE: Duration = Duration::from_millis(250);
/// Streamed results are shown at this interval while a search runs.
const STREAM_INTERVAL: Duration = Duration::from_millis(80);
const ROW_HEIGHT: f32 = 22.;

pub enum SearchEvent {
    /// Show a match in an editor. Lines and columns are 0-based, columns in characters.
    Open {
        path: PathBuf,
        line: u32,
        start_col: u32,
        end_line: u32,
        end_col: u32,
    },
    /// Replace every match in `files` (already confirmed by the user).
    ReplaceAll {
        files: Vec<PathBuf>,
        matcher: Matcher,
        replacement: String,
    },
}

struct FileResult {
    path: PathBuf,
    name: SharedString,
    dir: SharedString,
    icon: FileIcon,
    matches: Vec<LineMatch>,
    collapsed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowRef {
    File(usize),
    Match(usize, usize),
}

pub struct SearchView {
    focus_handle: FocusHandle,
    query: Entity<Editor>,
    replacement: Entity<Editor>,
    include: Entity<Editor>,
    exclude: Entity<Editor>,
    options: Options,
    show_replace: bool,
    show_details: bool,
    root: Option<PathBuf>,
    /// The unsaved text of open files, asked for when each search starts.
    buffers: Rc<dyn Fn(&App) -> Buffers>,
    results: Vec<FileResult>,
    /// Visible rows (collapsed files hide their matches), rebuilt when results change.
    rows: Vec<RowRef>,
    match_count: usize,
    selected: Option<usize>,
    running: bool,
    summary: Option<Summary>,
    error: Option<SharedString>,
    /// The pattern the shown results came from, for replacing.
    matcher: Option<Matcher>,
    cancel: Option<Arc<AtomicBool>>,
    _search: Option<Task<()>>,
    _debounce: Option<Task<()>>,
    scroll: UniformListScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SearchEvent> for SearchView {}

impl Focusable for SearchView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Drop for SearchView {
    fn drop(&mut self) {
        if let Some(cancel) = &self.cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl SearchView {
    pub fn new(
        root: Option<PathBuf>,
        buffers: Rc<dyn Fn(&App) -> Buffers>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(Editor::single_line);
        let replacement = cx.new(Editor::single_line);
        let include = cx.new(Editor::single_line);
        let exclude = cx.new(Editor::single_line);
        let mut subscriptions = Vec::new();
        for input in [&query, &include, &exclude] {
            subscriptions.push(cx.subscribe_in(input, window, |this, _, event, _, cx| {
                if *event == EditorEvent::Edited {
                    this.schedule_search(cx);
                }
            }));
        }
        // The replace preview in the results follows the replacement text.
        subscriptions.push(cx.subscribe(&replacement, |_, _, event, cx| {
            if *event == EditorEvent::Edited {
                cx.notify();
            }
        }));
        Self {
            focus_handle: cx.focus_handle(),
            query,
            replacement,
            include,
            exclude,
            options: Options::default(),
            show_replace: false,
            show_details: false,
            root,
            buffers,
            results: Vec::new(),
            rows: Vec::new(),
            match_count: 0,
            selected: None,
            running: false,
            summary: None,
            error: None,
            matcher: None,
            cancel: None,
            _search: None,
            _debounce: None,
            scroll: UniformListScrollHandle::new(),
            _subscriptions: subscriptions,
        }
    }

    pub fn set_root(&mut self, root: Option<PathBuf>, cx: &mut Context<Self>) {
        if self.root != root {
            self.root = root;
            self.run_search(cx);
        }
    }

    /// Focuses the search box, optionally filling it (from the editor's selection).
    pub fn focus_query(
        &mut self,
        text: Option<String>,
        replace: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if replace {
            self.show_replace = true;
        }
        let query = self.query.clone();
        query.update(cx, |q, cx| match &text {
            Some(text) => q.set_text(text, window, cx),
            None => {
                let len = q.rope().len_chars();
                q.select_range(0..len, window, cx);
            }
        });
        window.focus(&query.read(cx).focus_handle.clone(), cx);
        cx.notify();
    }

    // ---------------------------------------------------------------- searching

    fn schedule_search(&mut self, cx: &mut Context<Self>) {
        self._debounce = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(DEBOUNCE).await;
            this.update(cx, |this, cx| this.run_search(cx)).ok();
        }));
    }

    fn run_search(&mut self, cx: &mut Context<Self>) {
        self._debounce = None;
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self._search = None;
        self.results.clear();
        self.rows.clear();
        self.match_count = 0;
        self.selected = None;
        self.summary = None;
        self.error = None;
        self.matcher = None;
        self.running = false;
        cx.notify();

        let text = self.query.read(cx).text();
        if text.is_empty() {
            return;
        }
        let Some(root) = self.root.clone() else {
            self.error = Some("Open a folder to search in it.".into());
            return;
        };
        let matcher = match Matcher::new(&text, self.options) {
            Ok(m) => m,
            Err(err) => {
                self.error = Some(err.into());
                return;
            }
        };
        let filter = match search::path_filter(
            &root,
            &self.include.read(cx).text(),
            &self.exclude.read(cx).text(),
        ) {
            Ok(f) => f,
            Err(err) => {
                self.error = Some(err.into());
                return;
            }
        };
        self.matcher = Some(matcher.clone());
        self.running = true;
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        let found: Arc<Mutex<Vec<FileMatches>>> = Arc::default();
        let done = Arc::new(AtomicBool::new(false));

        self._search = Some(cx.spawn(async move |this, cx| {
            // Asked for here, not in `run_search`, which may run while the workspace
            // (the owner of the buffers) is busy calling this view.
            let Ok(buffers) = this.update(cx, |this, cx| (this.buffers)(cx)) else {
                return;
            };
            let job = {
                let (found, done, root) = (found.clone(), done.clone(), root.clone());
                cx.background_spawn(async move {
                    let summary = search::search_folder(
                        &root,
                        &matcher,
                        filter,
                        &buffers,
                        Limits::default(),
                        &cancel,
                        &|file| found.lock().unwrap_or_else(|p| p.into_inner()).push(file),
                    );
                    done.store(true, Ordering::Release);
                    summary
                })
            };
            loop {
                cx.background_executor().timer(STREAM_INTERVAL).await;
                let finished = done.load(Ordering::Acquire);
                let batch = std::mem::take(&mut *found.lock().unwrap_or_else(|p| p.into_inner()));
                if this
                    .update(cx, |this, cx| this.add_results(batch, &root, cx))
                    .is_err()
                {
                    return;
                }
                if finished {
                    break;
                }
            }
            let summary = job.await;
            this.update(cx, |this, cx| this.finish(summary, cx)).ok();
        }));
    }

    fn add_results(&mut self, batch: Vec<FileMatches>, root: &Path, cx: &mut Context<Self>) {
        if batch.is_empty() {
            return;
        }
        for file in batch {
            let relative = file.path.strip_prefix(root).unwrap_or(&file.path);
            let name = relative
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let dir = relative
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            self.match_count += file.matches.len();
            self.results.push(FileResult {
                path: file.path,
                icon: FileIcon::for_name(&name),
                name: name.into(),
                dir: dir.into(),
                matches: file.matches,
                collapsed: false,
            });
        }
        self.rebuild_rows();
        cx.notify();
    }

    fn finish(&mut self, summary: Summary, cx: &mut Context<Self>) {
        self.running = false;
        self.summary = Some(summary);
        // Files arrive in whatever order threads finish; show them sorted.
        self.results.sort_by(|a, b| a.path.cmp(&b.path));
        self.rebuild_rows();
        cx.notify();
    }

    fn rebuild_rows(&mut self) {
        self.rows.clear();
        for (f, file) in self.results.iter().enumerate() {
            self.rows.push(RowRef::File(f));
            if !file.collapsed {
                self.rows
                    .extend((0..file.matches.len()).map(|m| RowRef::Match(f, m)));
            }
        }
        if self.selected.is_some_and(|s| s >= self.rows.len()) {
            self.selected = None;
        }
    }

    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |q, cx| q.set_text("", window, cx));
        self.run_search(cx);
    }

    // ---------------------------------------------------------------- results

    fn toggle_file(&mut self, file: usize, cx: &mut Context<Self>) {
        if let Some(f) = self.results.get_mut(file) {
            f.collapsed = !f.collapsed;
            self.rebuild_rows();
            cx.notify();
        }
    }

    fn dismiss_file(&mut self, file: usize, cx: &mut Context<Self>) {
        if file < self.results.len() {
            let removed = self.results.remove(file);
            self.match_count -= removed.matches.len();
            self.rebuild_rows();
            cx.notify();
        }
    }

    fn open_row(&mut self, row: usize, cx: &mut Context<Self>) {
        self.selected = Some(row);
        self.scroll.scroll_to_item(row, ScrollStrategy::Nearest);
        cx.notify();
        match self.rows.get(row) {
            Some(RowRef::Match(f, m)) => {
                let file = &self.results[*f];
                let found = &file.matches[*m];
                cx.emit(SearchEvent::Open {
                    path: file.path.clone(),
                    line: found.line,
                    start_col: found.start_col,
                    end_line: found.end_line,
                    end_col: found.end_col,
                });
            }
            Some(RowRef::File(f)) => self.toggle_file(*f, cx),
            None => {}
        }
    }

    /// F4 / Shift+F4: the next or previous match, opened in the editor.
    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let n = self.rows.len();
        if n == 0 {
            return;
        }
        let mut row = self.selected.unwrap_or(if forward { n - 1 } else { 0 });
        for _ in 0..n {
            row = if forward {
                (row + 1) % n
            } else {
                (row + n - 1) % n
            };
            if matches!(self.rows[row], RowRef::Match(..)) {
                return self.open_row(row, cx);
            }
        }
    }

    pub fn toggle_option(&mut self, which: fn(&mut Options) -> &mut bool, cx: &mut Context<Self>) {
        let flag = which(&mut self.options);
        *flag = !*flag;
        self.run_search(cx);
    }

    pub fn toggle_details(&mut self, cx: &mut Context<Self>) {
        self.show_details = !self.show_details;
        cx.notify();
    }

    // ---------------------------------------------------------------- replacing

    /// Asks for confirmation, then asks the workspace to replace in `files` (all result
    /// files when `None`).
    pub fn replace_all(
        &mut self,
        only: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(matcher) = self.matcher.clone() else {
            return;
        };
        if self.running {
            return;
        }
        let files: Vec<PathBuf> = match only {
            Some(f) => self
                .results
                .get(f)
                .map(|r| r.path.clone())
                .into_iter()
                .collect(),
            None => self.results.iter().map(|r| r.path.clone()).collect(),
        };
        if files.is_empty() {
            return;
        }
        let count: usize = match only {
            Some(f) => self.results[f].matches.len(),
            None => self.match_count,
        };
        let replacement = self.replacement.read(cx).text();
        let message = format!(
            "Replace {count} occurrence{} in {} file{} with “{replacement}”?",
            if count == 1 { "" } else { "s" },
            files.len(),
            if files.len() == 1 { "" } else { "s" },
        );
        let mut detail = String::from(
            "Files open in tabs change in the editor, where Undo works and you save them. \
             Other files are changed and saved on disk.",
        );
        if self.summary.is_some_and(|s| s.truncated) {
            detail.push_str(
                " The search stopped at its result limit, so these files may hold more \
                 occurrences than counted; all of them are replaced.",
            );
        }
        let answer = crate::questions::ask(
            gpui::PromptLevel::Warning,
            &message,
            Some(&detail),
            &["Replace", "Cancel"],
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update(cx, |_, cx| {
                cx.emit(SearchEvent::ReplaceAll {
                    files,
                    matcher,
                    replacement,
                })
            })
            .ok();
        })
        .detach();
    }

    /// Called after a replacement finished, to show what is left.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.run_search(cx);
    }

    // ---------------------------------------------------------------- rendering

    fn status_text(&self) -> Option<SharedString> {
        if let Some(err) = &self.error {
            return Some(err.clone());
        }
        let files = self.results.len();
        let plural = |n: usize, word: &str| format!("{n} {word}{}", if n == 1 { "" } else { "s" });
        if self.running {
            return Some(
                format!("Searching… {} so far", plural(self.match_count, "result")).into(),
            );
        }
        let summary = self.summary?;
        let mut text = if self.match_count == 0 {
            "No results found. Check your exclude patterns and .gitignore.".to_string()
        } else {
            format!(
                "{} in {}",
                plural(self.match_count, "result"),
                plural(files, "file")
            )
        };
        if summary.truncated {
            text.push_str(". Stopped at the result limit: narrow the search to see the rest.");
        }
        if summary.skipped_large > 0 {
            text.push_str(&format!(
                ". {} too large to search.",
                plural(summary.skipped_large, "file")
            ));
        }
        Some(text.into())
    }

    fn render_rows(
        &mut self,
        range: Range<usize>,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        // With the replace box open, rows preview what each match becomes.
        let replacement = match (&self.matcher, self.show_replace) {
            (Some(matcher), true) => Some((matcher.clone(), self.replacement.read(cx).text())),
            _ => None,
        };
        let match_bg = theme::search_match();
        range
            .filter_map(|ix| {
                let row = *self.rows.get(ix)?;
                let selected = self.selected == Some(ix);
                let base = div()
                    .id(("search-row", ix))
                    .group("search-row")
                    .relative()
                    .w_full()
                    .h(scaled(ROW_HEIGHT))
                    .flex()
                    .items_center()
                    .gap_1()
                    .pr_2()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .list_row(selected)
                    .on_click(
                        cx.listener(move |this, _: &ClickEvent, _, cx| this.open_row(ix, cx)),
                    );
                Some(match row {
                    RowRef::File(f) => {
                        let file = &self.results[f];
                        base.pl_2()
                            .child(chevron(!file.collapsed))
                            .child(file.icon.themed(&file.name))
                            .child(div().flex_none().child(file.name.clone()))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .text_ellipsis()
                                    .text_size(scaled(12.))
                                    .text_color(theme::muted_foreground())
                                    .child(file.dir.clone()),
                            )
                            .child(ui::count_badge(file.matches.len().to_string()))
                            // Row actions float over the right end on hover, so they
                            // take no room from the file's folder.
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .right_0()
                                    .h_full()
                                    .invisible()
                                    .group_hover("search-row", |d| d.visible())
                                    .bg(theme::panel_background())
                                    .child(
                                        div()
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .gap_1()
                                            .px_1()
                                            .bg(theme::list_hover())
                                            .when(self.show_replace && !self.running, |d| {
                                                d.child(
                                                    row_button(("replace-file", ix), "Replace")
                                                        .on_click(cx.listener(
                                                        move |this, _: &ClickEvent, window, cx| {
                                                            cx.stop_propagation();
                                                            this.replace_all(Some(f), window, cx);
                                                        },
                                                    )),
                                                )
                                            })
                                            .child(
                                                icon_button(
                                                    ("dismiss-file", ix),
                                                    Icon::Close,
                                                    "Dismiss",
                                                )
                                                .on_click(cx.listener(
                                                    move |this, _: &ClickEvent, _, cx| {
                                                        cx.stop_propagation();
                                                        this.dismiss_file(f, cx);
                                                    },
                                                )),
                                            ),
                                    ),
                            )
                            .into_any_element()
                    }
                    RowRef::Match(f, m) => {
                        let found = &self.results[f].matches[m];
                        let text = preview_text(
                            found,
                            replacement.as_ref().map(|(m, r)| (m, r.as_str())),
                            match_bg,
                        );
                        base.pl(scaled(30.)).child(text).into_any_element()
                    }
                })
            })
            .collect()
    }
}

/// The preview line with the match highlighted, and with a replacement shown, the match
/// struck through followed by what replaces it.
fn preview_text(
    found: &LineMatch,
    replacement: Option<(&Matcher, &str)>,
    match_bg: gpui::Rgba,
) -> StyledText {
    let preview = &found.preview;
    // The range comes from the search crate; never trust it enough to panic on.
    let r = found.preview_match.clone();
    if r.start > r.end
        || r.end > preview.len()
        || !preview.is_char_boundary(r.start)
        || !preview.is_char_boundary(r.end)
    {
        return StyledText::new(preview.clone());
    }
    match replacement {
        None => StyledText::new(preview.clone()).with_highlights([(
            r,
            HighlightStyle {
                background_color: Some(match_bg.into()),
                ..Default::default()
            },
        )]),
        Some((matcher, with)) => {
            let with = search::preview_replacement(matcher, &preview[r.clone()], with);
            let with = with.as_str();
            let mut text = String::with_capacity(preview.len() + with.len());
            text.push_str(&preview[..r.end]);
            text.push_str(with);
            text.push_str(&preview[r.end..]);
            let inserted = r.end..r.end + with.len();
            StyledText::new(text).with_highlights([
                (
                    r,
                    HighlightStyle {
                        background_color: Some(theme::diff_removed().into()),
                        strikethrough: Some(StrikethroughStyle {
                            thickness: px(1.),
                            color: None,
                        }),
                        ..Default::default()
                    },
                ),
                (
                    inserted,
                    HighlightStyle {
                        background_color: Some(theme::diff_inserted().into()),
                        ..Default::default()
                    },
                ),
            ])
        }
    }
}

fn row_button(id: impl Into<gpui::ElementId>, label: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .px_1()
        .rounded_sm()
        .cursor_pointer()
        .hover(|d| d.bg(theme::toggle_active()))
        .child(label)
}

fn toggle(id: &'static str, label: &'static str, on: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .flex_none()
        .px_1()
        .h(scaled(20.))
        .flex()
        .items_center()
        .rounded_sm()
        .cursor_pointer()
        .text_size(scaled(12.))
        .when(on, |d| d.bg(theme::toggle_active()))
        .hover(|d| d.bg(theme::list_hover()))
        .child(label)
}

/// A text box, with a hint shown while it is empty.
pub(crate) fn input_box(editor: &Entity<Editor>, hint: &'static str, cx: &App) -> gpui::Div {
    let empty = editor.read(cx).rope().len_chars() == 0;
    div()
        .flex_1()
        .min_w_0()
        .h(scaled(24.))
        .px_1()
        .relative()
        .child(editor.clone())
        .when(empty, |d| {
            d.child(
                div()
                    .absolute()
                    .top_0()
                    .left(scaled(6.))
                    .h_full()
                    .flex()
                    .items_center()
                    .text_size(scaled(13.))
                    .text_color(theme::muted_foreground())
                    .child(hint),
            )
        })
}

impl Render for SearchView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let options = self.options;
        let count = self.rows.len();
        let status = self.status_text();
        let has_results = !self.results.is_empty();

        div()
            .key_context("SearchView")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &ToggleSearchCaseSensitive, _, cx| {
                this.toggle_option(|o| &mut o.case_sensitive, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleSearchWholeWord, _, cx| {
                this.toggle_option(|o| &mut o.whole_word, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleSearchRegex, _, cx| {
                this.toggle_option(|o| &mut o.regex, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleSearchDetails, _, cx| this.toggle_details(cx)))
            .on_action(cx.listener(|this, _: &ReplaceAllInFiles, window, cx| {
                this.replace_all(None, window, cx)
            }))
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex_none()
                    .px_2()
                    .pb_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(
                                div()
                                    .id("toggle-replace")
                                    .flex_none()
                                    .cursor_pointer()
                                    .child(chevron(self.show_replace))
                                    .tooltip(|_, cx| ui::tooltip("Toggle Replace", cx))
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.show_replace = !this.show_replace;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                input_box(&self.query, "Search", cx)
                                    .key_context("SearchInput")
                                    .on_action(cx.listener(|this, _: &RunSearch, _, cx| {
                                        this.run_search(cx)
                                    })),
                            )
                            .child(
                                toggle("search-case", "Aa", options.case_sensitive).on_click(
                                    cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.toggle_option(|o| &mut o.case_sensitive, cx)
                                    }),
                                ),
                            )
                            .child(
                                toggle("search-word", "ab", options.whole_word)
                                    .underline()
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                        this.toggle_option(|o| &mut o.whole_word, cx)
                                    })),
                            )
                            .child(toggle("search-regex", ".*", options.regex).on_click(
                                cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.toggle_option(|o| &mut o.regex, cx)
                                }),
                            )),
                    )
                    .when(self.show_replace, |d| {
                        d.child(
                            div()
                                .flex()
                                .items_center()
                                .gap_1()
                                .pl(scaled(20.))
                                .child(input_box(&self.replacement, "Replace", cx))
                                .child(
                                    toggle("replace-all-files", "Replace All", false)
                                        .when(!has_results || self.running, |d| d.opacity(0.5))
                                        .on_click(cx.listener(
                                            |this, _: &ClickEvent, window, cx| {
                                                this.replace_all(None, window, cx)
                                            },
                                        )),
                                ),
                        )
                    })
                    .child(
                        div().flex().justify_end().child(
                            div()
                                .id("toggle-details")
                                .px_1()
                                .cursor_pointer()
                                .text_size(scaled(12.))
                                .text_color(theme::muted_foreground())
                                .hover(|d| d.text_color(theme::foreground()))
                                .child(if self.show_details {
                                    "Hide filters"
                                } else {
                                    "Filters…"
                                })
                                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                                    this.toggle_details(cx)
                                })),
                        ),
                    )
                    .when(self.show_details, |d| {
                        let label = |text: &'static str| {
                            div()
                                .text_size(scaled(12.))
                                .text_color(theme::muted_foreground())
                                .child(text)
                        };
                        d.child(label("files to include"))
                            .child(div().flex().child(input_box(
                                &self.include,
                                "e.g. *.rs, src/**",
                                cx,
                            )))
                            .child(label("files to exclude"))
                            .child(div().flex().child(input_box(
                                &self.exclude,
                                "e.g. *.lock, tests",
                                cx,
                            )))
                    })
                    .when_some(status, |d, status| {
                        d.child(
                            div()
                                .pt_1()
                                .text_size(scaled(12.))
                                .text_color(if self.error.is_some() {
                                    theme::foreground()
                                } else {
                                    theme::muted_foreground()
                                })
                                .child(status),
                        )
                    })
                    .when(has_results && !self.running, |d| {
                        d.child(
                            div()
                                .id("clear-search")
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_size(scaled(12.))
                                .text_color(theme::muted_foreground())
                                .cursor_pointer()
                                .hover(|d| d.text_color(theme::foreground()))
                                .child(
                                    svg()
                                        .path(Icon::Close.path())
                                        .size(scaled(12.))
                                        .text_color(theme::muted_foreground()),
                                )
                                .child("Clear results")
                                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                    this.clear(window, cx)
                                })),
                        )
                    }),
            )
            .child(
                ui::inset(uniform_list(
                    "search-results",
                    count,
                    cx.processor(|this, range, _, cx| this.render_rows(range, cx)),
                ))
                .track_scroll(&self.scroll)
                .flex_1(),
            )
    }
}
