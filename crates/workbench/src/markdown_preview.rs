//! The Markdown preview: a document drawn as it reads, beside or instead of its text.
//!
//! - **Live:** it shows the open document, unsaved edits included. Edits are read
//!   again on a background thread shortly after typing pauses, and only the blocks
//!   that changed are replaced in the list, so the scroll position holds still.
//! - **Only what is in view is drawn:** the blocks are items of a list, so a long
//!   document costs no more per frame than a short one. Text past [`MAX_BYTES`] and
//!   the parser's own limits is left out, and the preview says so.
//! - **Nothing runs or loads:** the drawing is `ui::markdown`'s: HTML is shown as text
//!   and images are links. A web address opens in the browser on a click; a file link
//!   is handed to the workspace, which keeps it inside the open folder.

use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use editor::{Buffer, BufferEvent};
use gpui::{
    App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable, KeyDownEvent,
    ListAlignment, ListOffset, ListState, Subscription, Task, Window, div, list, prelude::*, px,
};
use text::Rope;
use ui::markdown::{self, Link, Markdown, OnLink};
use ui::theme::{self, scaled};

use crate::untrusted_text::clean;

/// The document is read again this long after the last edit.
const DELAY: Duration = Duration::from_millis(120);
/// Bytes of a document that are previewed.
const MAX_BYTES: usize = 4 * 1024 * 1024;
/// The text column's widest, at 100% zoom: longer lines are hard to read.
const COLUMN: f32 = 860.;
/// What an arrow key scrolls, and how much of a page Page Down keeps in view.
const STEP: f32 = 48.;

pub enum PreviewEvent {
    /// A link to a file was clicked: its path as written in the document.
    OpenLink {
        path: PathBuf,
        line: Option<u32>,
    },
    /// Show line `line` (1-based) of the document's text.
    ShowSource {
        line: u32,
    },
    Message(String),
}

pub struct Preview {
    buffer: Entity<Buffer>,
    markdown: Arc<Markdown>,
    /// The document's version `markdown` was read from.
    version: Option<u64>,
    /// A line to scroll to once the text is read.
    pending_line: Option<u32>,
    list: ListState,
    on_link: OnLink,
    focus_handle: FocusHandle,
    task: Option<Task<()>>,
    _subscription: Subscription,
}

impl EventEmitter<PreviewEvent> for Preview {}

impl Focusable for Preview {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Preview {
    /// A preview of `buffer`, scrolled to the 0-based `line` of its text.
    pub fn new(buffer: Entity<Buffer>, line: u32, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&buffer, |this, _, event, cx| {
            if matches!(event, BufferEvent::Changed { .. }) {
                this.read(DELAY, cx);
            }
        });
        let this = cx.entity().downgrade();
        let on_link: OnLink = Rc::new(move |link, _, cx| match link {
            Link::Web(url) => cx.open_url(url),
            Link::File { path, line } => {
                let (path, line) = (PathBuf::from(path.as_ref()), *line);
                this.update(cx, |_, cx| cx.emit(PreviewEvent::OpenLink { path, line }))
                    .ok();
            }
            Link::Heading(name) => {
                this.update(cx, |this, cx| this.go_to_heading(name, cx))
                    .ok();
            }
        });
        let mut preview = Self {
            buffer,
            markdown: Arc::default(),
            version: None,
            pending_line: Some(line),
            list: ListState::new(0, ListAlignment::Top, px(600.)),
            on_link,
            focus_handle: cx.focus_handle(),
            task: None,
            _subscription: subscription,
        };
        preview.read(Duration::ZERO, cx);
        preview
    }

    /// Reads the document in the background after `delay`; a later call replaces an
    /// earlier one that has not finished.
    fn read(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let Ok((rope, version, old)) = this.update(cx, |this, cx| {
                let buffer = this.buffer.read(cx);
                (
                    buffer.doc().rope.clone(),
                    buffer.version(),
                    this.markdown.clone(),
                )
            }) else {
                return;
            };
            let (new, changed) = cx
                .background_spawn(async move {
                    let new = parse(&rope);
                    let changed = changed_blocks(&old, &new);
                    (new, changed)
                })
                .await;
            this.update(cx, |this, cx| this.show(new, changed, version, cx))
                .ok();
        }));
    }

    fn show(
        &mut self,
        new: Markdown,
        (old, count): (Range<usize>, usize),
        version: u64,
        cx: &mut Context<Self>,
    ) {
        self.markdown = Arc::new(new);
        self.version = Some(version);
        if !old.is_empty() || count > 0 {
            self.list.splice(old, count);
        }
        if let Some(line) = self.pending_line.take() {
            self.go_to_line(line, cx);
        }
        cx.notify();
    }

    /// Scrolls to what line `line` (0-based) of the text became.
    pub fn go_to_line(&mut self, line: u32, cx: &mut Context<Self>) {
        if self.version.is_none() {
            self.pending_line = Some(line);
            return;
        }
        let block = match line {
            0 => 0,
            line => self.markdown.block_at_line(line),
        };
        self.go_to_block(block, cx);
    }

    fn go_to_block(&mut self, block: usize, cx: &mut Context<Self>) {
        if self.list.logical_scroll_top().item_ix != block || block == 0 {
            self.list.scroll_to(ListOffset {
                item_ix: block,
                offset_in_item: px(0.),
            });
            cx.notify();
        }
    }

    fn go_to_heading(&mut self, name: &str, cx: &mut Context<Self>) {
        match self.markdown.heading(name) {
            Some(block) => self.go_to_block(block, cx),
            None => cx.emit(PreviewEvent::Message(format!(
                "There is no heading “{}” in this document.",
                clean(name)
            ))),
        }
    }

    /// The 0-based line of the text at the top of the preview.
    pub fn top_line(&self) -> u32 {
        let top = self.list.logical_scroll_top().item_ix;
        self.markdown.blocks.get(top).map_or(0, |b| b.line)
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        if keys.modifiers.control || keys.modifiers.alt || keys.modifiers.platform {
            return;
        }
        let page = (self.list.viewport_bounds().size.height - px(STEP)).max(px(STEP));
        let back = keys.modifiers.shift;
        match keys.key.as_str() {
            "down" => self.list.scroll_by(px(STEP)),
            "up" => self.list.scroll_by(px(-STEP)),
            "pagedown" => self.list.scroll_by(page),
            "space" if !back => self.list.scroll_by(page),
            "pageup" | "space" => self.list.scroll_by(-page),
            "home" => self.list.scroll_to(ListOffset::default()),
            "end" => self.list.scroll_to_end(),
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn render_row(&self, i: usize, cx: &mut Context<Self>) -> gpui::AnyElement {
        let count = self.markdown.blocks.len();
        let line = self.markdown.blocks.get(i).map_or(0, |b| b.line);
        div()
            .id(("preview-row", i))
            .w_full()
            .px(scaled(28.))
            .when(i == 0, |d| d.pt(scaled(20.)))
            .when(i + 1 == count, |d| d.pb(scaled(40.)))
            .child(
                markdown::render_block(&self.markdown, i, &markdown::DOCUMENT, &self.on_link)
                    .max_w(scaled(COLUMN)),
            )
            .when(i + 1 == count && self.markdown.cut, |d| {
                d.child(
                    div()
                        .pt_4()
                        .text_color(theme::muted_foreground())
                        .child("This document is very long: the preview leaves out some of it."),
                )
            })
            .on_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    cx.emit(PreviewEvent::ShowSource { line: line + 1 });
                }
            }))
            .into_any_element()
    }
}

impl Render for Preview {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.version.is_some() && self.markdown.blocks.is_empty();
        let body = if empty {
            div()
                .p(scaled(28.))
                .text_color(theme::muted_foreground())
                .child("Nothing to preview: the document is empty.")
                .into_any_element()
        } else {
            list(
                self.list.clone(),
                cx.processor(|this, i, _, cx| this.render_row(i, cx)),
            )
            .size_full()
            .into_any_element()
        };
        div()
            .key_context("MarkdownPreview")
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .bg(theme::background())
            .text_color(theme::foreground())
            .font_family(theme::UI_FONT_FAMILY)
            .text_size(scaled(14.))
            .line_height(gpui::relative(1.55))
            .child(body)
    }
}

/// The document as Markdown, at most [`MAX_BYTES`] of it.
fn parse(rope: &Rope) -> Markdown {
    if rope.len_bytes() <= MAX_BYTES {
        return markdown::parse_document(&clean(&rope.to_string()));
    }
    // Cut after a whole line, unless the text is one enormous line.
    let line = rope.byte_to_line(MAX_BYTES);
    let end = match rope.line_to_char(line) {
        0 => rope.byte_to_char(MAX_BYTES),
        end => end,
    };
    let mut markdown = markdown::parse_document(&clean(&rope.slice(..end).to_string()));
    markdown.cut = true;
    markdown
}

/// Which blocks of `old` were replaced, and by how many of `new`: everything between
/// the blocks both begin with and the ones both end with.
fn changed_blocks(old: &Markdown, new: &Markdown) -> (Range<usize>, usize) {
    let (a, b) = (&old.blocks, &new.blocks);
    let shorter = a.len().min(b.len());
    let mut start = 0;
    while start < shorter && a[start].looks_like(&b[start]) {
        start += 1;
    }
    let mut same_end = 0;
    while same_end < shorter - start
        && a[a.len() - 1 - same_end].looks_like(&b[b.len() - 1 - same_end])
    {
        same_end += 1;
    }
    if start == a.len() && start == b.len() {
        return (0..0, 0);
    }
    // The space under a block depends on the next one, and the first and last blocks
    // have the page's margins: the neighbors are measured again too.
    start = start.saturating_sub(1);
    same_end = same_end.saturating_sub(1);
    (start..a.len() - same_end, b.len() - same_end - start)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changed(old: &str, new: &str) -> (Range<usize>, usize) {
        changed_blocks(
            &markdown::parse_document(old),
            &markdown::parse_document(new),
        )
    }

    #[test]
    fn only_changed_blocks_are_replaced() {
        let old = "a\n\nb\n\nc\n\nd\n\ne\n\nf\n";
        assert_eq!(changed(old, old), (0..0, 0));
        // Moving down a line changes no block's look.
        assert_eq!(changed(old, &format!("\n{old}")), (0..0, 0));
        assert_eq!(
            changed(old, "a\n\nb\n\nc\n\nD\n\ne\n\nf\n"),
            (2..5, 3),
            "the changed block and its neighbors"
        );
        assert_eq!(changed("", "a\n\nb"), (0..0, 2));
        assert_eq!(changed("a\n\nb", ""), (0..2, 0));
    }

    #[test]
    fn replacing_the_blocks_always_gives_the_new_count() {
        let texts = [
            "",
            "a",
            "a\n\na",
            "a\n\nb\n\na",
            "a\n\na\n\na\n\na",
            "# x\n\n- a\n- b",
        ];
        for old in texts {
            for new in texts {
                let (range, count) = changed(old, new);
                let (a, b) = (
                    markdown::parse_document(old).blocks.len(),
                    markdown::parse_document(new).blocks.len(),
                );
                assert!(range.end <= a, "{old:?} -> {new:?}");
                assert_eq!(a - range.len() + count, b, "{old:?} -> {new:?}");
            }
        }
    }

    #[test]
    fn a_huge_document_is_cut_at_a_line() {
        let line = "word word word\n\n";
        let rope = Rope::from_str(&line.repeat(MAX_BYTES / line.len() + 100));
        assert!(parse(&rope).cut);
        let one_line = Rope::from_str(&"é".repeat(MAX_BYTES));
        assert!(parse(&one_line).cut);
        assert!(!parse(&Rope::from_str("short")).cut);
    }

    #[test]
    fn hidden_direction_marks_are_shown() {
        let parsed = parse(&Rope::from_str("a\u{202e}b"));
        let markdown::BlockKind::Paragraph(text) = &parsed.blocks[0].kind else {
            panic!("not a paragraph");
        };
        assert_eq!(text.text, "a\u{fffd}b");
    }
}
