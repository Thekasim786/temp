//! Opening Markdown previews, keeping them beside their text, and following the links
//! in them.

use std::path::{Component, Path, PathBuf};

use super::*;
use crate::markdown_preview::{Preview, PreviewEvent};

/// Whether `editor` holds Markdown.
pub(super) fn is_markdown(editor: &Entity<Editor>, cx: &App) -> bool {
    editor.read(cx).language_name(cx) == "Markdown"
}

impl Workspace {
    /// Open Preview (in this group) or Open Preview to the Side. In a preview, shows
    /// the text again.
    pub(super) fn markdown_preview(
        &mut self,
        to_side: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let TabKind::Preview(preview, editor) = &self.active_tab().kind {
            let line = preview.read(cx).top_line() + 1;
            let editor = editor.clone();
            return self.show_preview_source(&editor, line, window, cx);
        }
        let editor = self.active_tab().editor().cloned();
        let Some(editor) = editor.filter(|e| is_markdown(e, cx)) else {
            return self.show_message("Open a Markdown file to preview it.".into(), cx);
        };
        let buffer = editor.read(cx).buffer().clone();
        let line = editor.read(cx).top_line() as u32;
        let source_group = self.group().id;

        // An open one is shown instead of a second one. "To the side" of its own text
        // means any other group.
        let open = self
            .groups
            .iter()
            .filter(|g| (g.id != source_group) == to_side)
            .flat_map(|g| &g.tabs)
            .find(|t| {
                matches!(t.kind, TabKind::Preview(..))
                    && t.buffer_id(cx) == Some(buffer.entity_id())
            })
            .map(|t| t.id);
        if let Some(id) = open {
            self.activate_tab(id, window, cx);
        } else {
            let group = if to_side {
                match self.layout.neighbor(source_group, Direction::Right) {
                    Some(beside) => self.group_index(beside),
                    None => self.new_group(source_group, Direction::Right),
                }
            } else {
                Some(self.active_group)
            };
            let Some(group) = group else {
                return self.show_message(
                    "No more editor groups can be opened: close one first.".into(),
                    cx,
                );
            };
            self.add_preview(group, buffer, line, window, cx);
        }
        // Beside the text, the text stays the place to type.
        if to_side {
            self.focus_group(source_group, window, cx);
        }
    }

    fn add_preview(
        &mut self,
        group: usize,
        buffer: Entity<editor::Buffer>,
        line: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let hidden = cx.new(|cx| Editor::for_buffer(buffer.clone(), cx));
        let preview = cx.new(|cx| Preview::new(buffer, line, cx));
        let editor = hidden.clone();
        let subscription =
            cx.subscribe_in(
                &preview,
                window,
                move |this, _, event, window, cx| match event {
                    PreviewEvent::OpenLink { path, line } => {
                        this.open_preview_link(&editor, path.clone(), *line, window, cx)
                    }
                    PreviewEvent::ShowSource { line } => {
                        this.show_preview_source(&editor, *line, window, cx)
                    }
                    PreviewEvent::Message(text) => this.show_message(text.clone(), cx),
                },
            );
        self.push_tab_in(
            group,
            TabKind::Preview(preview, hidden),
            Some(subscription),
            window,
            cx,
        );
    }

    /// Shows line `line` (1-based) of a previewed document's text: in the editor that
    /// has it open, or a new one in this group.
    fn show_preview_source(
        &mut self,
        previewed: &Entity<Editor>,
        line: u32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buffer = previewed.read(cx).buffer().clone();
        let open = self
            .all_tabs()
            .find(|t| t.editor().is_some() && t.buffer_id(cx) == Some(buffer.entity_id()))
            .map(|t| t.id);
        match open {
            Some(id) => self.activate_tab(id, window, cx),
            None => {
                let editor = cx.new(|cx| Editor::for_buffer(buffer, cx));
                self.add_editor_view(self.active_group, editor, window, cx);
            }
        }
        if let Some(editor) = self.active_editor(cx) {
            editor.update(cx, |e, cx| e.go_to_line(line as usize, None, window, cx));
        }
    }

    /// The previews of `editor`'s document scroll along with it.
    pub(super) fn preview_follow(&mut self, editor: &Entity<Editor>, cx: &mut Context<Self>) {
        let buffer = editor.read(cx).buffer().entity_id();
        let previews: Vec<Entity<Preview>> = self
            .groups
            .iter()
            .filter_map(|g| g.tabs.get(g.active))
            .filter_map(|t| match &t.kind {
                TabKind::Preview(p, e) if e.read(cx).buffer().entity_id() == buffer => {
                    Some(p.clone())
                }
                _ => None,
            })
            .collect();
        if previews.is_empty() {
            return;
        }
        let line = editor.read(cx).top_line() as u32;
        for preview in previews {
            preview.update(cx, |p, cx| p.go_to_line(line, cx));
        }
    }

    /// Opens the file a link in a preview names, if it is inside the open folder (or,
    /// for a document outside it, inside the document's own folder).
    fn open_preview_link(
        &mut self,
        previewed: &Entity<Editor>,
        link: PathBuf,
        line: Option<u32>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let document = previewed.read(cx).doc(cx).path.clone();
        let Some(folder) = document.as_deref().and_then(Path::parent) else {
            return self.show_message(
                "Save this document first: its links are relative to where it is.".into(),
                cx,
            );
        };
        let root = match self.root(cx) {
            Some(root) if folder.starts_with(&root) => root,
            _ => folder.to_path_buf(),
        };
        let target = link_target(&root, folder, &link);
        cx.spawn_in(window, async move |this, cx| {
            let resolved = cx
                .background_spawn(async move {
                    let path = fileops::Confined::new(&root)?.resolve(&target.to_string_lossy())?;
                    if path.is_file() {
                        Ok(path)
                    } else {
                        Err(format!("There is no file {}.", path.display()))
                    }
                })
                .await;
            this.update_in(cx, |this, window, cx| match resolved {
                Ok(path) => this.open_path_at(&path, line, window, cx),
                Err(problem) => this.show_message(problem, cx),
            })
            .ok();
        })
        .detach();
    }
}

/// Where a link in a document in `folder` leads: relative to the document, or to
/// `root` when it starts with a slash (as on code hosting sites). Only the names are
/// put together; whether it may be opened is checked afterwards.
fn link_target(root: &Path, folder: &Path, link: &Path) -> PathBuf {
    let from_root = link.components().next() == Some(Component::RootDir);
    let mut target = if from_root && !link.starts_with(root) {
        root.to_path_buf()
    } else {
        folder.to_path_buf()
    };
    for component in link.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                target.pop();
            }
            Component::RootDir if from_root && !link.starts_with(root) => {}
            // An absolute path starts over, as joining paths does.
            other => target.push(other),
        }
    }
    target
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_are_relative_to_the_document_or_the_root() {
        let base = if cfg!(windows) { "C:\\p" } else { "/p" };
        let root = PathBuf::from(base);
        let docs = root.join("docs");
        let to = |link: &str| link_target(&root, &docs, Path::new(link));
        assert_eq!(to("a.md"), docs.join("a.md"));
        assert_eq!(to("../README.md"), root.join("README.md"));
        assert_eq!(to("/src/x.rs"), root.join("src").join("x.rs"));
        // One that climbs out stays outside, for the check that follows to refuse.
        assert!(!to("../../secret").starts_with(&root));
        assert!(!to("/../secret").starts_with(&root));
        let inside = docs.join("b.md");
        assert_eq!(link_target(&root, &docs, &inside), inside);
    }
}
