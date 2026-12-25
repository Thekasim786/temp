//! The workspace's side of Source Control: the view's events (open a file, trust,
//! branch pickers), the Git commands, change bars for opened files, and the branch
//! in the status bar.

use editor::Editor;
use gpui::{
    AnyElement, ClickEvent, Context, Entity, Focusable, IntoElement, ParentElement, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::*, svg,
};
use ui::{Icon, theme};

use std::path::PathBuf;

use super::refactor::QuickPurpose;
use super::{Asking, TabKind, Workspace};
use crate::actions::git_cmd as act;
use crate::activity_bar::SidebarView;
use crate::diff_view::{DiffView, DiffViewEvent};
use crate::graph_view::{GraphEvent, GraphView};
use crate::quick_input::{ListItem, Mode, Pick};
use crate::source_control::{
    BranchUse, Compare, Replay, ScmEvent, SourceControl, TagUse, short_oid,
};

/// The commit graph's menu for one commit, in order.
const GRAPH_COMMIT_ACTIONS: [&str; 7] = [
    "Copy Commit ID",
    "Copy Commit Message",
    "Create Branch Here…",
    "Create Tag Here…",
    "Check Out This Commit",
    "Cherry-Pick onto the Current Branch",
    "Revert on the Current Branch",
];

impl Workspace {
    /// The Source Control model and view, and its subscriptions.
    pub(super) fn new_source_control(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Entity<SourceControl>, Vec<Subscription>) {
        let scm = cx.new(SourceControl::new);
        let subscriptions = vec![
            cx.observe(&scm, |this, scm, cx| {
                let marks = scm.read(cx).marks().cloned();
                if let Some(tree) = &this.file_tree {
                    tree.update(cx, |tree, cx| tree.set_marks(marks, cx));
                }
                cx.notify()
            }),
            cx.subscribe_in(&scm, window, |this, _, event: &ScmEvent, window, cx| {
                this.on_scm_event(event, window, cx)
            }),
        ];
        (scm, subscriptions)
    }

    /// Gives a newly opened document its change bars.
    pub(super) fn attach_source_control(
        &mut self,
        editor: &Entity<Editor>,
        cx: &mut Context<Self>,
    ) {
        let buffer = editor.read(cx).buffer().clone();
        self.source_control
            .update(cx, |scm, cx| scm.track_buffer(buffer, cx));
    }

    fn on_scm_event(&mut self, event: &ScmEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            ScmEvent::Message(message) => self.notify_message(message.clone(), cx),
            ScmEvent::Open(path) => self.open_path(path, window, cx),
            ScmEvent::OpenChange(path, compare) => {
                self.open_change(path.clone(), compare.clone(), window, cx)
            }
            ScmEvent::Refreshed => self.reload_git_diffs(cx),
            ScmEvent::AskTrust(folder) => self.ask_trust(folder.clone(), true, window, cx),
            ScmEvent::PickBranch(branches) => {
                let mut items: Vec<ListItem> = branches
                    .iter()
                    .enumerate()
                    .map(|(i, b)| ListItem {
                        label: b.name.clone().into(),
                        detail: format!("{} · {} · {}", b.commit, b.subject, b.when).into(),
                        tag: if b.current {
                            Some("current".into())
                        } else if b.remote {
                            Some("remote".into())
                        } else {
                            None
                        },
                        pick: Pick::Item(i),
                    })
                    .collect();
                items.insert(
                    0,
                    ListItem {
                        label: "+ Create new branch…".into(),
                        detail: SharedString::default(),
                        tag: None,
                        pick: Pick::Item(branches.len()),
                    },
                );
                self.open_quick_list(items, "Select a branch to switch to".into(), window, cx);
                self.quick_purpose = Some(QuickPurpose::Checkout(branches.clone()));
            }
            ScmEvent::PickBranchFor(purpose, branches) => {
                let items = branches
                    .iter()
                    .enumerate()
                    .map(|(i, b)| ListItem {
                        label: b.name.clone().into(),
                        detail: format!("{} · {} · {}", b.commit, b.subject, b.when).into(),
                        tag: b.remote.then(|| "remote".into()),
                        pick: Pick::Item(i),
                    })
                    .collect();
                let prompt = match purpose {
                    BranchUse::Merge => "Pick a branch to merge into the current branch",
                    BranchUse::Delete => "Pick a branch to delete",
                    BranchUse::Rebase => "Pick a branch to rebase the current branch onto",
                };
                self.open_quick_list(items, prompt.into(), window, cx);
                self.quick_purpose = Some(QuickPurpose::BranchFor(*purpose, branches.clone()));
            }
            ScmEvent::AskTag(oid) => self.ask_tag(oid.clone(), window, cx),
            ScmEvent::PickTag(purpose, tags) => {
                let items = tags
                    .iter()
                    .map(|t| (t.name.clone(), t.subject.clone()))
                    .collect();
                let prompt = match purpose {
                    TagUse::Delete => "Pick a tag to delete",
                    TagUse::Push => "Pick a tag to push",
                };
                let picked = self.choose(items, prompt.into(), window, cx);
                let (purpose, tags) = (*purpose, tags.clone());
                cx.spawn_in(window, async move |this, cx| {
                    let Some(tag) = picked.await.ok().and_then(|i| tags.get(i).cloned()) else {
                        return;
                    };
                    this.update_in(cx, |this, window, cx| {
                        this.source_control
                            .update(cx, |scm, cx| scm.tag_picked(purpose, tag, window, cx))
                    })
                    .ok();
                })
                .detach();
            }
            ScmEvent::PickStash(purpose, stashes) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                let items = stashes
                    .iter()
                    .enumerate()
                    .map(|(i, s)| ListItem {
                        label: s.message.clone().into(),
                        detail: format!(
                            "{} · {}",
                            s.name(),
                            git::history::relative_time(s.time, now)
                        )
                        .into(),
                        tag: None,
                        pick: Pick::Item(i),
                    })
                    .collect();
                self.open_quick_list(items, purpose.prompt().into(), window, cx);
                self.quick_purpose = Some(QuickPurpose::Stash(*purpose, stashes.clone()));
            }
            ScmEvent::AskStashMessage { untracked } => {
                self.ask_text(
                    Asking {
                        prompt: Some(
                            "Stash message (optional), then Enter (Escape cancels)".into(),
                        ),
                        confirm: "Stash as",
                        confirm_empty: Some("Stash without a message"),
                        ..Asking::default()
                    },
                    window,
                    cx,
                );
                self.quick_purpose = Some(QuickPurpose::StashMessage {
                    untracked: *untracked,
                });
            }
            ScmEvent::PickFileCommit(name, commits) => {
                let now = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs() as i64);
                let items = commits
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let mut detail = format!(
                            "{} · {} · {}",
                            crate::source_control::short_oid(&c.oid),
                            c.author,
                            git::history::relative_time(c.time, now)
                        );
                        if let Some(old) = &c.old_path {
                            detail.push_str(&format!(" · from {}", old.display()));
                        }
                        let tag = match c.status {
                            'A' => Some("added".into()),
                            'D' => Some("deleted".into()),
                            'R' => Some("renamed".into()),
                            'C' => Some("copied".into()),
                            _ => None,
                        };
                        ListItem {
                            label: c.subject.clone().into(),
                            detail: detail.into(),
                            tag,
                            pick: Pick::Item(i),
                        }
                    })
                    .collect();
                self.open_quick_list(
                    items,
                    format!("History of {name}: pick a commit to see what it changed"),
                    window,
                    cx,
                );
                self.quick_purpose = Some(QuickPurpose::FileCommit(commits.clone()));
            }
            ScmEvent::MoreActions => self.open_quick_input_with(
                Mode::Commands,
                Vec::new(),
                Asking {
                    initial: Some("Git: ".into()),
                    ..Asking::default()
                },
                window,
                cx,
            ),
            ScmEvent::AskBranchName => {
                self.ask_text(
                    Asking {
                        prompt: Some("New branch name, then Enter (Escape cancels)".into()),
                        confirm: "Create branch",
                        ..Asking::default()
                    },
                    window,
                    cx,
                );
                self.quick_purpose = Some(QuickPurpose::CreateBranch);
            }
        }
    }

    /// Shows what changed in `path`, in a diff editor (switching to an open one).
    pub(crate) fn open_change(
        &mut self,
        path: PathBuf,
        compare: Compare,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let open = self
            .all_tabs()
            .find(|t| match &t.kind {
                TabKind::Diff(d, _) => {
                    let d = d.read(cx);
                    d.path() == &path && d.compare() == &compare
                }
                _ => false,
            })
            .map(|t| t.id);
        if let Some(id) = open {
            return self.activate_tab(id, window, cx);
        }
        if compare == Compare::WorkingTree {
            // The newer side is the file's own document (shared with its tabs).
            return self.load_editor(path.clone(), window, cx, move |this, editor, window, cx| {
                this.attach_language_server(&editor, window, cx);
                this.attach_source_control(&editor, cx);
                let view = cx.new(|cx| DiffView::working_tree(path, editor.clone(), cx));
                this.add_diff_tab(view, Some(editor), window, cx);
            });
        }
        let task = self
            .source_control
            .update(cx, |scm, cx| scm.load_versions(&compare, Vec::new(), cx));
        let Some(task) = task else {
            return self.show_message("Source Control is not ready.".to_string(), cx);
        };
        cx.spawn_in(window, async move |this, cx| {
            let loaded = task.await;
            this.update_in(cx, |this, window, cx| match loaded {
                Ok(Some(loaded)) => {
                    let view = cx.new(|cx| DiffView::versions(path, compare, loaded, cx));
                    this.add_diff_tab(view, None, window, cx);
                }
                Ok(None) => {}
                Err(err) => this.show_message(format!("Could not read it from Git: {err}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn add_diff_tab(
        &mut self,
        view: Entity<DiffView>,
        live: Option<Entity<Editor>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let subscription = cx.subscribe_in(
            &view,
            window,
            |this, _, event: &DiffViewEvent, window, cx| match event {
                DiffViewEvent::Stage(buffer, request) => {
                    let (buffer, request) = (buffer.clone(), request.clone());
                    this.source_control
                        .update(cx, |scm, cx| scm.stage_request(buffer, request, cx));
                }
                DiffViewEvent::OpenFile(path) => this.open_path(path, window, cx),
                DiffViewEvent::ToggleInline => this.toggle_inline_diff(cx),
                DiffViewEvent::ToggleHideUnchanged => this.toggle_hide_unchanged(cx),
                DiffViewEvent::Saved(editor) => this.editor_saved(editor, window, cx),
                DiffViewEvent::Unstage {
                    path,
                    index_oid,
                    request,
                } => {
                    let (path, oid, request) = (path.clone(), index_oid.clone(), request.clone());
                    this.source_control
                        .update(cx, |scm, cx| scm.unstage_request(path, oid, request, cx));
                }
            },
        );
        self.drop_blank_untitled(cx);
        self.push_tab(TabKind::Diff(view, live), Some(subscription), window, cx);
    }

    /// Reads the versions of open git-only comparisons again where they changed.
    fn reload_git_diffs(&mut self, cx: &mut Context<Self>) {
        let views: Vec<Entity<DiffView>> = self
            .all_tabs()
            .filter_map(|t| match &t.kind {
                TabKind::Diff(d, None) => Some(d.clone()),
                _ => None,
            })
            .collect();
        for view in views {
            let (compare, known) = {
                let v = view.read(cx);
                (v.compare().clone(), v.version_ids.clone())
            };
            let task = self
                .source_control
                .update(cx, |scm, cx| scm.load_versions(&compare, known, cx));
            let Some(task) = task else {
                continue;
            };
            let view = view.downgrade();
            cx.spawn(async move |_, cx| {
                if let Ok(Some(loaded)) = task.await {
                    view.update(cx, |v, cx| v.set_versions(loaded, cx)).ok();
                }
            })
            .detach();
        }
    }

    /// Open Changes: the active file's changes; Open File: the active diff's file.
    pub(super) fn open_change_or_file(
        &mut self,
        open_file: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let diff_path = match &self.active_tab().kind {
            TabKind::Diff(d, _) => Some(d.read(cx).path().clone()),
            _ => None,
        };
        if open_file {
            return match diff_path {
                Some(path) => self.open_path(&path, window, cx),
                None => self.show_message("Open File works from a diff editor.".to_string(), cx),
            };
        }
        if diff_path.is_some() {
            return;
        }
        let Some(path) = self.active_tab().path(cx) else {
            return self.show_message("Open a file to see its changes.".to_string(), cx);
        };
        match self.source_control.read(cx).compare_for(&path) {
            Ok(compare) => self.open_change(path, compare, window, cx),
            Err(why) => self.show_message(why, cx),
        }
    }

    /// A pick from the branch list or the branch name prompt.
    pub(super) fn run_scm_pick(
        &mut self,
        purpose: QuickPurpose,
        pick: Pick,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (purpose, pick) {
            (QuickPurpose::Checkout(branches), Pick::Item(i)) => {
                if i == branches.len() {
                    return self.on_scm_event(&ScmEvent::AskBranchName, window, cx);
                }
                if let Some(branch) = branches.get(i) {
                    self.source_control
                        .update(cx, |scm, cx| scm.switch_to(branch, &branches, cx));
                }
            }
            (QuickPurpose::CreateBranch, Pick::Text(name)) => {
                self.source_control
                    .update(cx, |scm, cx| scm.create_branch_named(name, cx));
            }
            (QuickPurpose::BranchFor(purpose, mut branches), Pick::Item(i))
                if i < branches.len() =>
            {
                let name = branches.swap_remove(i).name;
                self.source_control
                    .update(cx, |scm, cx| scm.branch_picked(purpose, name, window, cx));
            }
            (QuickPurpose::Stash(purpose, mut stashes), Pick::Item(i)) if i < stashes.len() => {
                let stash = stashes.swap_remove(i);
                self.source_control
                    .update(cx, |scm, cx| scm.stash_picked(purpose, stash, window, cx));
            }
            (QuickPurpose::FileCommit(commits), Pick::Item(i)) => {
                let change = commits
                    .get(i)
                    .and_then(|c| self.source_control.read(cx).file_commit_change(c));
                match change {
                    Some((path, compare)) => self.open_change(path, compare, window, cx),
                    None => self.show_message(
                        "This commit's file name can't be shown here.".to_string(),
                        cx,
                    ),
                }
            }
            (QuickPurpose::GraphCommit { oid, subject }, Pick::Item(i)) => {
                self.graph_commit_action(oid, subject, i, window, cx)
            }
            (QuickPurpose::BranchAt(oid), Pick::Text(name)) => self
                .source_control
                .update(cx, |scm, cx| scm.create_branch_at(name, oid, cx)),
            (QuickPurpose::StashMessage { untracked }, Pick::Text(message)) => {
                self.source_control
                    .update(cx, |scm, cx| scm.stash_with_message(message, untracked, cx));
            }
            _ => {}
        }
    }

    /// Switches every diff editor between side by side and inline, and remembers it
    /// (`diffEditor.renderSideBySide`).
    pub(super) fn toggle_inline_diff(&mut self, cx: &mut Context<Self>) {
        let side_by_side = crate::diff_view::toggle_side_by_side();
        self.save_setting(move |s| s.set_diff_side_by_side(side_by_side), cx);
        cx.notify();
    }

    /// Hides the lines far from any change in every diff editor, or shows them again,
    /// and remembers it (`diffEditor.hideUnchangedRegions.enabled`).
    pub(super) fn toggle_hide_unchanged(&mut self, cx: &mut Context<Self>) {
        let hide = crate::diff_view::toggle_hide_unchanged();
        self.save_setting(move |s| s.set_diff_hide_unchanged(hide), cx);
        cx.refresh_windows();
    }

    /// A Git command from the palette or a key.
    pub(super) fn git_action(
        &mut self,
        action: &dyn gpui::Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if action.as_any().is::<act::ToggleBlameEditorDecoration>()
            || action.as_any().is::<act::ToggleBlameStatusBarItem>()
        {
            let inline = action.as_any().is::<act::ToggleBlameEditorDecoration>();
            return self.toggle_blame(inline, cx);
        }
        if action.as_any().is::<act::ShowGraph>() {
            return self.show_graph(window, cx);
        }
        if action.as_any().is::<act::OpenChange>() || action.as_any().is::<act::OpenFile>() {
            let open_file = action.as_any().is::<act::OpenFile>();
            return self.open_change_or_file(open_file, window, cx);
        }
        if action.as_any().is::<act::Commit>() {
            // The message box must be on screen for a commit.
            self.sidebar_view = SidebarView::SourceControl;
            self.sidebar_visible = true;
        }
        let active = self.active_tab().path(cx);
        self.source_control
            .update(cx, |scm, cx| scm.run_action(action, active, window, cx));
        cx.notify();
    }

    /// Opens the commit graph (or switches to it).
    pub(super) fn show_graph(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let open = self
            .all_tabs()
            .find(|t| matches!(t.kind, TabKind::Graph(_)))
            .map(|t| t.id);
        if let Some(id) = open {
            return self.activate_tab(id, window, cx);
        }
        let scm = self.source_control.clone();
        let view = cx.new(|cx| GraphView::new(scm, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event, window, cx| match event {
                GraphEvent::OpenChange(path, compare) => {
                    this.open_change(path.clone(), compare.clone(), window, cx)
                }
                GraphEvent::Message(text) => this.show_message(text.clone(), cx),
                GraphEvent::CommitMenu { oid, subject } => {
                    let (oid, subject) = (oid.clone(), subject.clone());
                    cx.defer_in(window, move |this, window, cx| {
                        this.graph_commit_menu(oid, subject, window, cx)
                    });
                }
            });
        self.push_tab(TabKind::Graph(view), Some(subscription), window, cx);
    }

    fn graph_commit_menu(
        &mut self,
        oid: String,
        subject: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let items = GRAPH_COMMIT_ACTIONS
            .iter()
            .enumerate()
            .map(|(i, label)| ListItem {
                label: (*label).into(),
                detail: short_oid(&oid).to_string().into(),
                tag: None,
                pick: Pick::Item(i),
            })
            .collect();
        let title: String = subject.chars().take(80).collect();
        self.open_quick_list(items, title, window, cx);
        self.quick_purpose = Some(QuickPurpose::GraphCommit { oid, subject });
    }

    /// An entry of the commit menu was picked.
    pub(super) fn graph_commit_action(
        &mut self,
        oid: String,
        subject: String,
        index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match index {
            0 => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(oid));
                self.show_message("Copied the commit id.".into(), cx);
            }
            1 => {
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(subject));
                self.show_message("Copied the commit's first line.".into(), cx);
            }
            2 => {
                self.ask_text(
                    Asking {
                        prompt: Some(
                            format!(
                                "Name of the new branch at {}, then Enter (Escape cancels)",
                                short_oid(&oid)
                            )
                            .into(),
                        ),
                        confirm: "Create branch",
                        ..Asking::default()
                    },
                    window,
                    cx,
                );
                self.quick_purpose = Some(QuickPurpose::BranchAt(oid));
            }
            3 => self.ask_tag(oid, window, cx),
            4 => self
                .source_control
                .update(cx, |scm, cx| scm.checkout_commit(oid, cx)),
            5 | 6 => {
                let what = if index == 5 {
                    Replay::CherryPick
                } else {
                    Replay::Revert
                };
                self.source_control
                    .update(cx, |scm, cx| scm.replay(what, oid, subject, cx));
            }
            _ => {}
        }
    }

    /// Asks for a new tag's name and message, then makes it at commit `oid`.
    fn ask_tag(&mut self, oid: String, window: &mut Window, cx: &mut Context<Self>) {
        let name = Asking {
            prompt: Some(format!("Name of the new tag at {}", short_oid(&oid)).into()),
            confirm: "Create tag",
            ..Asking::default()
        };
        let name = self.ask(name, window, cx);
        cx.spawn_in(window, async move |this, cx| {
            let Ok(name) = name.await else { return };
            let message = Asking {
                prompt: Some("Message to keep with the tag (optional)".into()),
                confirm: "Tag with message",
                confirm_empty: Some("Tag without a message"),
                ..Asking::default()
            };
            let message = this.update_in(cx, |this, window, cx| this.ask(message, window, cx));
            let Ok(message) = message else { return };
            let Ok(message) = message.await else { return };
            this.update(cx, |this, cx| {
                this.source_control
                    .update(cx, |scm, cx| scm.create_tag(name, message, oid, cx))
            })
            .ok();
        })
        .detach();
    }

    /// Ctrl+Shift+G: shows Source Control with the cursor in the message box.
    pub(super) fn focus_source_control(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar_view = SidebarView::SourceControl;
        self.sidebar_visible = true;
        let handle = self
            .source_control
            .read(cx)
            .message_editor()
            .focus_handle(cx);
        window.focus(&handle, cx);
        cx.notify();
    }

    /// The branch (click to switch) and what there is to pull and push (click to
    /// sync), for the left of the status bar.
    pub(super) fn scm_status(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let scm = self.source_control.read(cx);
        let Some((branch, behind, ahead, tracked)) = scm.branch() else {
            return Vec::new();
        };
        let busy = scm.busy();
        let item = |id: &'static str| {
            div()
                .id(id)
                .flex()
                .items_center()
                .gap_1()
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(|d| d.bg(theme::list_hover()))
        };
        let icon = |icon: Icon| {
            svg()
                .path(icon.path())
                .size(theme::scaled(14.))
                .text_color(theme::status_bar_foreground())
        };
        let mut items = vec![
            item("status-branch")
                .child(icon(Icon::SourceControl))
                .child(branch)
                .tooltip(|_, cx| ui::tooltip("Checkout to… (switch branch)", cx))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.git_action(&act::Checkout, window, cx)
                }))
                .into_any_element(),
        ];
        let sync = match busy {
            Some(busy) => item("status-sync")
                .child(icon(Icon::Sync))
                .child(format!("{busy}…"))
                .tooltip(|_, cx| ui::tooltip("Running in Git: see Source Control", cx)),
            None if tracked => item("status-sync")
                .child(icon(Icon::Sync))
                .when(behind > 0 || ahead > 0, |d| {
                    d.child(format!("{behind}\u{2193} {ahead}\u{2191}"))
                })
                .tooltip(|_, cx| ui::tooltip("Sync Changes (pull, then push)", cx))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.git_action(&act::Sync, window, cx)
                })),
            None => item("status-sync")
                .child(icon(Icon::ArrowUp))
                .tooltip(|_, cx| ui::tooltip("Publish Branch", cx))
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.git_action(&act::Push, window, cx)
                })),
        };
        items.push(sync.into_any_element());
        items
    }
}
