//! Breadcrumbs: where the shown file is, above the editor. A folder shows itself in the
//! Explorer when clicked; the file name lists the file's symbols.

use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{ClickEvent, Context, SharedString, div, prelude::*, svg};
use ui::theme::{self, scaled};
use ui::{FileIcon, Icon};

use super::{GroupId, Workspace};
use crate::quick_input::Mode;

static ENABLED: AtomicBool = AtomicBool::new(true);

/// Applies `breadcrumbs.enabled` from settings.json.
pub fn apply_settings(settings: &settings::Settings) {
    ENABLED.store(settings.breadcrumbs(), Ordering::Relaxed);
}

pub(super) fn enabled() -> bool {
    ENABLED.load(Ordering::Relaxed)
}

/// The breadcrumbs of one file, kept until another file is shown.
pub(super) struct Crumbs {
    path: PathBuf,
    root: Option<PathBuf>,
    folders: Vec<Folder>,
    name: SharedString,
    icon: FileIcon,
}

struct Folder {
    name: SharedString,
    /// The folder, when it is inside the open folder and so in the Explorer.
    path: Option<PathBuf>,
}

impl Crumbs {
    /// The folders from `root` down to `path`, or from the top for a file outside it.
    fn new(path: &Path, root: Option<&Path>) -> Self {
        let inside = root.and_then(|r| Some((r, path.strip_prefix(r).ok()?)));
        let shown = inside.map_or(path, |(_, rest)| rest);
        let mut at = inside.map(|(r, _)| r.to_path_buf());
        let folders = shown
            .parent()
            .into_iter()
            .flat_map(Path::components)
            .filter(|c| !matches!(c, Component::RootDir | Component::CurDir))
            .map(|c| {
                if let Some(at) = &mut at {
                    at.push(c);
                }
                Folder {
                    name: c.as_os_str().to_string_lossy().into_owned().into(),
                    path: at.clone(),
                }
            })
            .collect();
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            path: path.to_path_buf(),
            root: root.map(Path::to_path_buf),
            folders,
            icon: FileIcon::for_name(&name),
            name: name.into(),
        }
    }
}

impl Workspace {
    /// Rebuilds the breadcrumbs of groups that show another file than before.
    pub(super) fn sync_breadcrumbs(&mut self, cx: &mut Context<Self>) {
        let on = enabled();
        let root = self.file_tree.as_ref().map(|t| t.read(cx).root.as_path());
        for group in &mut self.groups {
            let path = group
                .tabs
                .get(group.active)
                .filter(|_| on)
                .and_then(|t| t.file_path(cx));
            let Some(path) = path else {
                group.crumbs = None;
                continue;
            };
            let current = group
                .crumbs
                .as_ref()
                .is_some_and(|c| c.path == path && c.root.as_deref() == root);
            if !current {
                group.crumbs = Some(Crumbs::new(&path, root));
            }
        }
    }

    pub(super) fn render_breadcrumbs(
        crumbs: &Crumbs,
        group: GroupId,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let part = |ix: usize| {
            div()
                .id(("crumb", ix))
                .flex_none()
                .flex()
                .items_center()
                .gap_1()
                .px(scaled(2.))
                .rounded_sm()
        };
        let mut bar = div()
            .flex_none()
            .h(scaled(22.))
            .pl_3()
            .pr_2()
            .flex()
            .items_center()
            .overflow_hidden()
            .whitespace_nowrap()
            .bg(theme::background())
            .text_color(theme::muted_foreground());
        for (ix, folder) in crumbs.folders.iter().enumerate() {
            let target = folder.path.clone();
            bar = bar
                .child(
                    part(ix)
                        .child(folder.name.clone())
                        .when_some(target, |d, target| {
                            d.cursor_pointer()
                                .hover(|d| d.text_color(theme::foreground()))
                                .tooltip(|_, cx| ui::tooltip("Show in Explorer", cx))
                                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                                    this.with_explorer(window, cx, |tree, _, cx| {
                                        tree.reveal_path(&target, cx)
                                    })
                                }))
                        }),
                )
                .child(
                    svg()
                        .path(Icon::ChevronRight.path())
                        .size(scaled(14.))
                        .flex_none()
                        .text_color(theme::muted_foreground()),
                );
        }
        bar.child(
            part(crumbs.folders.len())
                .cursor_pointer()
                .hover(|d| d.text_color(theme::foreground()))
                .tooltip(|_, cx| ui::tooltip("Go to Symbol in Editor", cx))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.focus_group(group, window, cx);
                    this.open_quick_input(Mode::Symbols, window, cx)
                }))
                .child(crumbs.icon.themed(&crumbs.name))
                .child(crumbs.name.clone()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(crumbs: &Crumbs) -> Vec<&str> {
        crumbs.folders.iter().map(|f| f.name.as_ref()).collect()
    }

    #[test]
    fn folders_are_listed_from_the_open_one() {
        let root = Path::new("/w");
        let crumbs = Crumbs::new(Path::new("/w/src/net/mod.rs"), Some(root));
        assert_eq!(names(&crumbs), ["src", "net"]);
        assert_eq!(crumbs.folders[1].path, Some(root.join("src").join("net")));
        assert_eq!(crumbs.name, "mod.rs");
        assert!(names(&Crumbs::new(Path::new("/w/top.rs"), Some(root))).is_empty());
    }

    #[test]
    fn files_outside_show_their_whole_path_and_lead_nowhere() {
        for root in [None, Some(Path::new("/w"))] {
            let crumbs = Crumbs::new(Path::new("/other/a/b.rs"), root);
            assert_eq!(names(&crumbs), ["other", "a"]);
            assert!(crumbs.folders.iter().all(|f| f.path.is_none()));
        }
    }
}
