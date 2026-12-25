//! Going to code a language server finds: definitions, implementations and type
//! definitions (one opens directly, several are listed), and the symbol lookups behind
//! the quick input's `@` (this file) and `#` (the workspace).

use std::path::{Path, PathBuf};
use std::rc::Rc;

use editor::{GoToDefinition, GoToImplementation, GoToTypeDefinition};
use gpui::{AppContext, Context, SharedString, Window};
use text::Rope;

use super::Workspace;
use super::peek::PeekKind;
use super::refactor::reference_items;
use crate::language_servers::{LanguageServers, LocationKind, Target, kind_name};
use crate::quick_input::{ListItem, Pick, SymbolSource};
use crate::untrusted_text::clean;

impl Workspace {
    pub(super) fn go_to_definition(
        &mut self,
        _: &GoToDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_locations(LocationKind::Definition, window, cx);
    }

    pub(super) fn go_to_implementation(
        &mut self,
        _: &GoToImplementation,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_locations(LocationKind::Implementation, window, cx);
    }

    pub(super) fn go_to_type_definition(
        &mut self,
        _: &GoToTypeDefinition,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.go_to_locations(LocationKind::TypeDefinition, window, cx);
    }

    /// Opens the place the server finds for the symbol at the cursor, or lists them
    /// when there are several.
    pub(super) fn go_to_locations(
        &mut self,
        kind: LocationKind,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(servers), Some(editor)) = (LanguageServers::global(cx), self.active_editor(cx))
        else {
            return;
        };
        let (buffer, head, word) = {
            let e = editor.read(cx);
            let head = e.primary().head;
            let range = text::word_range(e.rope(), head);
            (e.buffer().clone(), head, e.rope().slice(range).to_string())
        };
        let Some(task) = servers.update(cx, |s, cx| s.locations(&buffer, head, kind, cx)) else {
            self.notify_message(
                format!("No language server can find {} in this file.", kind.noun()),
                cx,
            );
            return;
        };
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            this.update_in(cx, |this, window, cx| {
                let targets = match result {
                    Ok(targets) => targets,
                    Err(err) => return this.notify_message(format!("Go to: {err}"), cx),
                };
                match targets.len() {
                    0 => this.notify_message(format!("No {} found.", kind.noun()), cx),
                    1 => {
                        if let Some(target) = targets.into_iter().next() {
                            this.open_target(target, window, cx);
                        }
                    }
                    // Several: peek at them, or list them where a peek cannot open.
                    _ if editor.read(cx).can_peek() => {
                        this.show_peek(editor, PeekKind::Locations(kind), targets, None, window, cx)
                    }
                    n => {
                        let prompt = format!("{n} {} of “{word}”", kind.noun());
                        this.list_targets(targets, prompt, window, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens the file of a place a server gave and puts the cursor there, remembering
    /// where we were so Go Back returns.
    pub(super) fn open_target(
        &mut self,
        target: Target,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(point) = self.current_nav_point(cx) {
            self.push_nav(point);
        }
        let path = target.path.clone();
        let expected = text::normalize_path(&path);
        self.navigating = true;
        self.open_path_then(&path, window, cx, move |this, window, cx| {
            if this.active_tab().path(cx).as_deref() != Some(expected.as_path()) {
                return;
            }
            let Some(editor) = this.active_editor(cx) else {
                return;
            };
            editor.update(cx, |e, cx| {
                let range = target.char_range(e.rope());
                e.center_cursor = true;
                e.select_range(range.start..range.start, window, cx);
            });
        });
        self.navigating = false;
    }

    /// Lists places in the quick input, each with its line of code: open files'
    /// text is used as it is in the editor, other files are read in the background.
    pub(super) fn list_targets(
        &mut self,
        targets: Vec<Target>,
        prompt: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut open: Vec<(PathBuf, Rope)> = Vec::new();
        for t in &targets {
            if !open.iter().any(|(p, _)| *p == t.path)
                && let Some(e) = self.editor_for_path(&t.path, cx)
            {
                open.push((t.path.clone(), e.read(cx).rope().clone()));
            }
        }
        let root = self.root(cx);
        cx.spawn_in(window, async move |this, cx| {
            let items = cx
                .background_spawn(async move { reference_items(targets, open, root.as_deref()) })
                .await;
            this.update_in(cx, |this, window, cx| {
                this.open_quick_list(items, prompt, window, cx);
            })
            .ok();
        })
        .detach();
    }

    /// What `@` lists: the active editor's symbols, picked as a line and column. A
    /// language server knows more of them; without one, the syntax tree says.
    pub(super) fn document_symbol_source(&self, cx: &mut Context<Self>) -> Option<SymbolSource> {
        let editor = self.active_editor(cx)?;
        let buffer = editor.read(cx).buffer().clone();
        Some(Rc::new(move |_: &str, cx: &mut gpui::App| {
            let asked = LanguageServers::global(cx)
                .and_then(|servers| servers.update(cx, |s, cx| s.document_symbols(&buffer, cx)));
            let outline = buffer.read(cx).outline();
            if asked.is_none() && outline.is_none() {
                return None;
            }
            let rope = buffer.read(cx).doc().rope.clone();
            Some(cx.background_spawn(async move {
                let answer = match asked {
                    Some(task) => task.await,
                    None => Ok(Vec::new()),
                };
                let symbols = match (answer, outline) {
                    (Ok(symbols), _) if !symbols.is_empty() => symbols,
                    (_, Some(outline)) => return Ok(outline_items(outline, &rope)),
                    (answer, None) => answer?,
                };
                Ok(symbols
                    .into_iter()
                    .map(|s| {
                        let (line, col) = text::line_col(&rope, s.start.min(rope.len_chars()));
                        // Nesting shows as indentation while the list is in file order.
                        let indent = "  ".repeat(s.depth.min(8));
                        ListItem {
                            label: format!("{indent}{}", s.name).into(),
                            detail: s.container.unwrap_or_default(),
                            tag: Some(kind_name(s.kind).into()),
                            pick: Pick::Line(line + 1, Some(col + 1)),
                        }
                    })
                    .collect())
            }))
        }))
    }

    /// What `#` lists: symbols every running server finds for the query.
    pub(super) fn workspace_symbol_source(&self, cx: &mut Context<Self>) -> Option<SymbolSource> {
        LanguageServers::global(cx)?;
        let root = self.root(cx);
        Some(Rc::new(move |query: &str, cx: &mut gpui::App| {
            let servers = LanguageServers::global(cx)?;
            let task = servers.read(cx).workspace_symbols(query, cx)?;
            let root = root.clone();
            Some(cx.background_spawn(async move {
                let symbols = task.await?;
                Ok(symbols
                    .into_iter()
                    .map(|s| {
                        let file = shown_path(&s.target.path, root.as_deref());
                        let detail: SharedString = match &s.container {
                            Some(c) if !c.is_empty() => format!("{c}  {file}").into(),
                            _ => file.into(),
                        };
                        ListItem {
                            label: s.name,
                            detail,
                            tag: Some(kind_name(s.kind).into()),
                            pick: Pick::Target(s.target),
                        }
                    })
                    .collect())
            }))
        }))
    }
}

/// A path relative to the open folder when inside it.
fn shown_path(path: &Path, root: Option<&Path>) -> String {
    root.and_then(|r| path.strip_prefix(r).ok())
        .unwrap_or(path)
        .display()
        .to_string()
}
fn outline_items(outline: syntax::outline::OutlineJob, rope: &Rope) -> Vec<ListItem> {
    (outline.run().into_iter())
        .map(|s| {
            let (line, col) = text::line_col(rope, rope.byte_to_char(s.start));
            ListItem {
                label: format!("{}{}", "  ".repeat(s.depth.min(8)), clean(&s.name)).into(),
                detail: SharedString::default(),
                tag: Some(s.kind.name().into()),
                pick: Pick::Line(line + 1, Some(col + 1)),
            }
        })
        .collect()
}
