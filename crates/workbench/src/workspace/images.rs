//! Tabs that show pictures.

use super::*;

impl Workspace {
    /// Adds a tab showing the picture at `path` to group `group` (an index).
    pub(super) fn add_image_tab(
        &mut self,
        group: usize,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.remember(&path, false, cx);
        let view = cx.new(|cx| ImageView::new(path, cx));
        self.push_tab_in(group, TabKind::Image(view), None, window, cx);
    }

    /// Tab `id` came back from the last session and is shown for the first time.
    pub(super) fn load_image_tab(
        &mut self,
        id: u64,
        path: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((group, index)) = self.find_tab(id) else {
            return;
        };
        let tab = &mut self.groups[group].tabs[index];
        let had_focus = tab.focus_handle(cx).is_focused(window);
        tab.kind = TabKind::Image(cx.new(|cx| ImageView::new(path, cx)));
        if had_focus {
            let handle = tab.focus_handle(cx);
            window.focus(&handle, cx);
        }
        cx.notify();
    }

    fn images(&self) -> Vec<Entity<ImageView>> {
        self.all_tabs()
            .filter_map(|t| match &t.kind {
                TabKind::Image(image) => Some(image.clone()),
                _ => None,
            })
            .collect()
    }

    /// Files changed on disk (`None`: any may have).
    pub(super) fn images_changed(&self, paths: Option<&[PathBuf]>, cx: &mut Context<Self>) {
        for image in self.images() {
            let file = image.read(cx).path();
            if paths.is_none_or(|paths| paths.iter().any(|p| file.starts_with(p))) {
                image.update(cx, |image, cx| image.check_disk(cx));
            }
        }
    }

    /// Follows a renamed file or folder.
    pub(super) fn rename_images(
        &self,
        moved: impl Fn(&Path) -> Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        for image in self.images() {
            if let Some(path) = moved(image.read(cx).path()) {
                image.update(cx, |image, cx| image.set_path(path, cx));
            }
        }
    }
}
