//! Signature help: while the cursor is in a call's arguments, a popup above it shows
//! the function's parameters with the one being typed highlighted.
//!
//! It opens on the server's trigger characters (usually "(" and ",") or with
//! Ctrl+Shift+Space, follows typing, deleting and cursor moves while it shows, and
//! closes when the server says the cursor is no longer in a call, on Escape, or when
//! the editor loses the mouse or focus.

use gpui::{
    Anchor, AnyElement, Context, FontWeight, HighlightStyle, InteractiveElement, IntoElement,
    ParentElement, ScrollEvent, SharedString, StatefulInteractiveElement, Styled, StyledText, Task,
    Window, anchored, deferred, div, prelude::FluentBuilder, px,
};
use ui::theme::{self, scaled};

use crate::TriggerParameterHints;
use crate::editor::Editor;
use crate::intel::{HoverBlock, SignatureHelp, SignatureTriggers, language_provider};
use crate::intel_view::ends_with_at;

/// Documentation blocks shown under a signature; the rest is in the hover.
const MAX_DOC_BLOCKS: usize = 6;

#[derive(Default)]
pub(crate) struct SignatureState {
    popup: Option<SignaturePopup>,
    task: Option<Task<()>>,
}

impl SignatureState {
    pub(crate) fn is_open(&self) -> bool {
        self.popup.is_some()
    }
}

struct SignaturePopup {
    help: SignatureHelp,
    /// Where it is drawn (above this char): the cursor when it opened on this line.
    anchor: usize,
}

impl Editor {
    /// After typing: opens signature help on a trigger character, or updates it.
    pub(crate) fn signature_after_typing(&mut self, typed: &str, cx: &mut Context<Self>) {
        if self.single_line || self.sels.is_multiple() {
            self.close_signature(cx);
            return;
        }
        let Some(provider) = language_provider(cx) else {
            return;
        };
        let buffer = self.buffer().clone();
        let Some(SignatureTriggers {
            open: triggers,
            update: retriggers,
        }) = provider.signature_triggers(&buffer, cx)
        else {
            return;
        };
        let open = self.intel.signature.is_open();
        let head = self.sels.primary().head;
        let typed_here =
            |t: &&SharedString| typed.ends_with(t.as_ref()) && ends_with_at(self.rope(), head, t);
        let trigger = triggers
            .iter()
            .find(typed_here)
            .or_else(|| {
                if open {
                    retriggers.iter().find(typed_here)
                } else {
                    None
                }
            })
            .cloned();
        if trigger.is_some() || open {
            self.request_signature(trigger, open, cx);
        }
    }

    /// After deleting or moving the cursor: an open popup follows.
    pub(crate) fn signature_follow(&mut self, cx: &mut Context<Self>) {
        if self.intel.signature.is_open() {
            if self.sels.is_multiple() {
                self.close_signature(cx);
            } else {
                self.request_signature(None, true, cx);
            }
        }
    }

    pub(crate) fn trigger_parameter_hints(
        &mut self,
        _: &TriggerParameterHints,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.single_line {
            let open = self.intel.signature.is_open();
            self.request_signature(None, open, cx);
        }
    }

    fn request_signature(
        &mut self,
        trigger: Option<SharedString>,
        retrigger: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(provider) = language_provider(cx) else {
            return;
        };
        let head = self.sels.primary().head;
        let buffer = self.buffer().clone();
        let Some(task) = provider.signature_help(&buffer, head, trigger, retrigger, cx) else {
            self.close_signature(cx);
            return;
        };
        // Replacing the task drops (and so cancels) an older request.
        self.intel.signature.task = Some(cx.spawn(async move |this, cx| {
            let help = task.await;
            this.update(cx, |editor, cx| {
                editor.intel.signature.task = None;
                let help = help.filter(|h| !h.signatures.is_empty());
                editor.intel.signature.popup = help.map(|help| {
                    let line =
                        |o: usize| editor.rope().char_to_line(o.min(editor.rope().len_chars()));
                    let anchor = match &editor.intel.signature.popup {
                        Some(p) if line(p.anchor) == line(head) => p.anchor,
                        _ => head,
                    };
                    SignaturePopup { help, anchor }
                });
                cx.notify();
            })
            .ok();
        }));
    }

    /// Closes signature help. `true` if it was showing.
    pub(crate) fn close_signature(&mut self, cx: &mut Context<Self>) -> bool {
        self.intel.signature.task = None;
        let open = self.intel.signature.popup.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    pub(crate) fn render_signature(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.intel.signature.popup.as_ref()?;
        let origin = self.screen_point(popup.anchor.min(self.rope().len_chars()), false)?;
        let help = &popup.help;
        let index = help.active.min(help.signatures.len().saturating_sub(1));
        let signature = help.signatures.get(index)?;
        let highlight = HighlightStyle {
            color: Some(theme::suggest_highlight().into()),
            font_weight: Some(FontWeight::BOLD),
            ..Default::default()
        };
        let label = &signature.label;
        let highlights: Vec<_> = signature
            .active
            .clone()
            .filter(|r| {
                r.start < r.end
                    && label.is_char_boundary(r.start)
                    && label.is_char_boundary(r.end)
                    && r.end <= label.len()
            })
            .map(|r| (r, highlight))
            .into_iter()
            .collect();
        let counter =
            (help.signatures.len() > 1).then(|| format!("{}/{}", index + 1, help.signatures.len()));
        let docs: Vec<AnyElement> = signature
            .documentation
            .iter()
            .take(MAX_DOC_BLOCKS)
            .map(|block| match block {
                HoverBlock::Text(t) => div().child(t.clone()).into_any_element(),
                HoverBlock::Code(code) => div()
                    .px_2()
                    .py_1()
                    .rounded_sm()
                    .bg(theme::code_block_background())
                    .font_family(theme::FONT_FAMILY)
                    .child(code.clone())
                    .into_any_element(),
                HoverBlock::Rule => div().h(px(1.)).bg(theme::hover_border()).into_any_element(),
            })
            .collect();
        let body = div()
            .id("signature-help")
            .occlude()
            .max_w(scaled(640.))
            .max_h(scaled(240.))
            .overflow_y_scroll()
            .p_2()
            .flex()
            .flex_col()
            .gap_1()
            .bg(theme::hover_background())
            .border_1()
            .border_color(theme::hover_border())
            .rounded_sm()
            .shadow_md()
            .text_color(theme::hover_foreground())
            .text_size(scaled(13.))
            .font_family(theme::UI_FONT_FAMILY)
            .on_scroll(cx.listener(|_, _: &ScrollEvent, _, cx| cx.stop_propagation()))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .when_some(counter, |d, c| {
                        d.child(
                            div()
                                .flex_none()
                                .text_color(theme::muted_foreground())
                                .child(c),
                        )
                    })
                    .child(
                        div()
                            .font_family(theme::FONT_FAMILY)
                            .child(StyledText::new(label.clone()).with_highlights(highlights)),
                    ),
            )
            .when(!docs.is_empty(), |d| {
                d.child(div().h(px(1.)).bg(theme::hover_border()))
                    .children(docs)
            });
        Some(
            deferred(
                anchored()
                    .anchor(Anchor::BottomLeft)
                    .position(origin)
                    .snap_to_window_with_margin(px(8.))
                    .child(ui::over_pages(body)),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}
