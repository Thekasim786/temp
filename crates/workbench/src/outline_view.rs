//! The Outline, under the Explorer's files: what the file being edited declares, read
//! from its syntax tree, so it needs no language server. The one the cursor is in is
//! marked; a click goes there.
//!
//! Closed (as it is until someone opens it), it does no work at all. Open, the file is
//! read again in the background a moment after the last edit.

use std::time::Duration;

use editor::{Buffer, Editor};
use gpui::{
    AnyElement, ClickEvent, Context, Entity, EntityId, EventEmitter, Rgba, ScrollStrategy,
    SharedString, Subscription, Task, UniformListScrollHandle, WeakEntity, Window, div, prelude::*,
    uniform_list,
};
use syntax::outline::{Symbol, SymbolKind};
use text::Rope;
use ui::Row as _;
use ui::theme::{self, scaled};

use crate::untrusted_text::clean;

/// The file is read again this long after the last change.
const DELAY: Duration = Duration::from_millis(300);
/// Deeper ones are not indented further.
const MAX_INDENT: usize = 12;

pub enum OutlineEvent {
    /// The header was clicked.
    Toggle,
    /// Go to this char of the editor's text.
    GoTo {
        editor: Entity<Editor>,
        offset: usize,
    },
}

struct Item {
    name: SharedString,
    kind: SymbolKind,
    depth: usize,
    /// Chars: where its name is, and all of it.
    offset: usize,
    start: usize,
    end: usize,
}

struct Followed {
    editor: WeakEntity<Editor>,
    id: EntityId,
    _subscriptions: [Subscription; 2],
}

pub struct OutlineView {
    open: bool,
    followed: Option<Followed>,
    items: Vec<Item>,
    /// The text's version `items` are of, and whether its tree was up to date.
    read: Option<(u64, bool)>,
    /// The file's language has no tree to read.
    unknown: bool,
    /// The innermost item the cursor is in.
    current: Option<usize>,
    /// The cursor `current` was found for.
    cursor: Option<usize>,
    scroll: UniformListScrollHandle,
    task: Option<Task<()>>,
}

impl EventEmitter<OutlineEvent> for OutlineView {}

impl OutlineView {
    pub fn new() -> Self {
        Self {
            open: false,
            followed: None,
            items: Vec::new(),
            read: None,
            unknown: false,
            current: None,
            cursor: None,
            scroll: UniformListScrollHandle::new(),
            task: None,
        }
    }

    /// Shows the outline of `editor`. Called whenever something changed in the window:
    /// it does nothing if that is the one shown.
    pub fn follow(&mut self, editor: Option<Entity<Editor>>, open: bool, cx: &mut Context<Self>) {
        let editor = editor.filter(|_| open);
        let id = editor.as_ref().map(|e| e.entity_id());
        if self.open == open && self.followed.as_ref().map(|f| f.id) == id {
            return;
        }
        self.open = open;
        self.task = None;
        self.items.clear();
        self.read = None;
        self.unknown = false;
        (self.current, self.cursor) = (None, None);
        self.followed = editor.map(|editor| {
            let buffer = editor.read(cx).buffer().clone();
            Followed {
                editor: editor.downgrade(),
                id: editor.entity_id(),
                _subscriptions: [
                    cx.observe(&buffer, |this, buffer, cx| {
                        if this.read != Some(state(buffer.read(cx))) {
                            this.read_again(DELAY, cx);
                        }
                    }),
                    cx.observe(&editor, |this, editor, cx| {
                        this.follow_cursor(editor.read(cx).primary().head, cx)
                    }),
                ],
            }
        });
        if self.followed.is_some() {
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            self.read_again(Duration::ZERO, cx);
        }
        cx.notify();
    }

    /// Reads the symbols after `delay`; a later call replaces an earlier one.
    fn read_again(&mut self, delay: Duration, cx: &mut Context<Self>) {
        self.task = Some(cx.spawn(async move |this, cx| {
            if !delay.is_zero() {
                cx.background_executor().timer(delay).await;
            }
            let job = this.update(cx, |this, cx| {
                let editor = this.followed.as_ref()?.editor.upgrade()?;
                let buffer = editor.read(cx).buffer().read(cx);
                Some((buffer.outline(), buffer.doc().rope.clone(), state(buffer)))
            });
            let Ok(Some((job, rope, state))) = job else {
                return;
            };
            let unknown = job.is_none();
            let items = cx
                .background_spawn(async move {
                    let symbols = job.map(|job| job.run()).unwrap_or_default();
                    items(symbols, &rope)
                })
                .await;
            this.update(cx, |this, cx| {
                this.items = items;
                this.read = Some(state);
                this.unknown = unknown;
                this.cursor = None;
                let editor = this.followed.as_ref().and_then(|f| f.editor.upgrade());
                if let Some(editor) = editor {
                    this.follow_cursor(editor.read(cx).primary().head, cx);
                }
                cx.notify();
            })
            .ok();
        }));
    }

    fn follow_cursor(&mut self, cursor: usize, cx: &mut Context<Self>) {
        if self.cursor.replace(cursor) == Some(cursor) {
            return;
        }
        let current = item_at(&self.items, cursor);
        if self.current != current {
            self.current = current;
            if let Some(index) = current {
                self.scroll.scroll_to_item(index, ScrollStrategy::Nearest);
            }
            cx.notify();
        }
    }

    fn row(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let item = self.items.get(index)?;
        let (badge, color) = badge(item.kind);
        let offset = item.offset;
        let row = div()
            .id(("outline-row", index))
            .h(scaled(22.))
            .w_full()
            .pl(scaled(20. + 12. * item.depth.min(MAX_INDENT) as f32))
            .pr_2()
            .flex()
            .items_center()
            .gap_2()
            .list_row(self.current == Some(index))
            .child(
                div()
                    .w(scaled(18.))
                    .flex_none()
                    .text_size(scaled(11.))
                    .text_color(color)
                    .child(badge),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(item.name.clone()),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                let editor = this.followed.as_ref().and_then(|f| f.editor.upgrade());
                if let Some(editor) = editor {
                    cx.emit(OutlineEvent::GoTo { editor, offset });
                }
            }));
        Some(row.into_any_element())
    }
}

/// What tells whether the symbols have to be read again.
fn state(buffer: &Buffer) -> (u64, bool) {
    (buffer.version(), buffer.syntax_is_current())
}

fn items(symbols: Vec<Symbol>, rope: &Rope) -> Vec<Item> {
    let char_at = |byte: usize| rope.byte_to_char(byte.min(rope.len_bytes()));
    (symbols.into_iter())
        .map(|s| Item {
            name: clean(&s.name).into_owned().into(),
            kind: s.kind,
            depth: s.depth,
            offset: char_at(s.start),
            start: char_at(s.range.start),
            end: char_at(s.range.end),
        })
        .collect()
}

/// The innermost of `items` (in the order of the text) that `cursor` is in. For headings,
/// which hold nothing themselves, that is the last one before it.
fn item_at(items: &[Item], cursor: usize) -> Option<usize> {
    let before = items.partition_point(|item| item.start <= cursor);
    (items[..before].iter())
        .rposition(|item| item.kind == SymbolKind::Section || cursor <= item.end)
}

fn badge(kind: SymbolKind) -> (&'static str, Rgba) {
    use SymbolKind::*;
    match kind {
        Function | Method => ("fn", theme::suggest_highlight()),
        Class => ("C", theme::warning_foreground()),
        Struct => ("S", theme::warning_foreground()),
        Enum => ("E", theme::warning_foreground()),
        Interface => ("I", theme::info_foreground()),
        Type => ("T", theme::info_foreground()),
        Module => ("{}", theme::muted_foreground()),
        Constant => ("=", theme::info_foreground()),
        Section => ("#", theme::muted_foreground()),
    }
}

impl Render for OutlineView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let header = ui::section_header("outline-header", "Outline", self.open)
            .on_click(cx.listener(|_, _: &ClickEvent, _, cx| cx.emit(OutlineEvent::Toggle)));
        let says = match (&self.followed, self.read) {
            (None, _) => Some("Open a file to see what is in it."),
            (_, None) => Some(""),
            _ if self.unknown => Some("There is no outline for this kind of file."),
            _ if self.items.is_empty() => Some("Nothing is declared in this file."),
            _ => None,
        };
        let body = match says {
            Some(says) => div()
                .px_3()
                .py_1()
                .text_color(theme::muted_foreground())
                .child(says)
                .into_any_element(),
            None => ui::inset(uniform_list(
                "outline-list",
                self.items.len(),
                cx.processor(|this, range: std::ops::Range<usize>, _, cx| {
                    range.filter_map(|i| this.row(i, cx)).collect::<Vec<_>>()
                }),
            ))
            .track_scroll(&self.scroll)
            .flex_1()
            .min_h_0()
            .into_any_element(),
        };
        div()
            .size_full()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(theme::border())
            .bg(theme::panel_background())
            .text_size(scaled(13.))
            .child(header)
            .when(self.open, |d| d.child(body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: SymbolKind, start: usize, end: usize) -> Item {
        Item {
            name: "x".into(),
            kind,
            depth: 0,
            offset: start,
            start,
            end,
        }
    }

    #[test]
    fn the_innermost_symbol_holds_the_cursor() {
        use SymbolKind::*;
        let code = [
            item(Class, 10, 100),
            item(Method, 20, 40),
            item(Method, 50, 70),
            item(Function, 110, 120),
        ];
        let at = |cursor| item_at(&code, cursor);
        assert_eq!(at(5), None);
        assert_eq!(at(15), Some(0));
        assert_eq!(at(30), Some(1));
        assert_eq!(at(45), Some(0), "between the methods");
        assert_eq!(at(70), Some(2));
        assert_eq!(at(105), None);
        assert_eq!(at(500), None);
        let text = [item(Section, 0, 5), item(Section, 50, 60)];
        assert_eq!(item_at(&text, 30), Some(0));
        assert_eq!(item_at(&text, 99), Some(1));
        assert_eq!(item_at(&[], 3), None);
    }
}
