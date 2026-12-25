//! The workspace's side of language servers: handing documents to the manager,
//! asking to trust a folder, restarting a server, and the status bar items (problem
//! counts and the server's state).

use std::path::PathBuf;

use editor::Editor;
use gpui::{
    AnyElement, ClickEvent, Context, Entity, IntoElement, ParentElement, PromptLevel, SharedString,
    StatefulInteractiveElement, Styled, Subscription, Window, div, prelude::*,
};
use ui::theme;

use super::Workspace;
use crate::actions::{ManageWorkspaceTrust, RestartLanguageServer};
use crate::consent;
use crate::language_servers::{
    ApplyEditRequest, LanguageServers, Registration, ServerMessage, Status, TrustNeeded,
};

impl Workspace {
    /// Redraws the status bar when servers change, and shows their error messages.
    pub(super) fn watch_language_servers(
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<Subscription> {
        let Some(servers) = LanguageServers::global(cx) else {
            return Vec::new();
        };
        let mut all = Vec::from(Self::watch_extension_hosts(&servers, window, cx));
        all.extend([
            cx.observe(&servers, |_, _, cx| cx.notify()),
            cx.subscribe_in(&servers, window, |this, _, event: &ServerMessage, _, cx| {
                this.notify_message(event.0.to_string(), cx);
            }),
            cx.subscribe_in(
                &servers,
                window,
                |this, _, event: &TrustNeeded, window, cx| {
                    this.ask_trust(event.0.clone(), false, window, cx);
                },
            ),
            cx.subscribe_in(
                &servers,
                window,
                |this, _, event: &ApplyEditRequest, window, cx| {
                    this.apply_server_edit(event, window, cx);
                },
            ),
        ]);
        all
    }

    /// Hands `editor`'s document to the language servers (once per document), asking
    /// to trust its folder when a server needs that.
    pub(super) fn attach_language_server(
        &mut self,
        editor: &Entity<Editor>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buffer = editor.read(cx).buffer().clone();
        self.style_file(&buffer, cx);
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let folder = self.root(cx);
        let outcome = servers.update(cx, |s, cx| {
            s.set_open_folder(folder.as_deref(), cx);
            s.register(&buffer, folder.as_deref(), cx)
        });
        if let Registration::NeedsTrust(folder) = outcome {
            self.ask_trust(folder, false, window, cx);
        }
    }

    /// Asks once per session (or again when `again`) whether to trust `folder`.
    pub(super) fn ask_trust(
        &mut self,
        folder: PathBuf,
        again: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.ask_trust_then(folder, again, window, cx, |_, _, _| {});
    }

    /// [`Self::ask_trust`], running `then` once the folder is trusted.
    pub(crate) fn ask_trust_then(
        &mut self,
        folder: PathBuf,
        again: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !again && !self.trust_asked.insert(folder.clone()) {
            return;
        }
        let name = folder.file_name().map_or_else(
            || folder.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        );
        let question = format!("Do you trust the authors of the files in “{name}”?");
        let detail = "Language servers such as rust-analyzer run code from the folder they \
            work on (build scripts, macros, project tools), Git runs the programs a \
            repository asks for (hooks, filters), and Run and Debug starts what the folder's \
            launch.json and tasks.json name, Run Code runs its files, Prettier runs its configuration \
            and plugins, and AI agents read its settings and run commands in it. Trust this \
            folder only if you trust where it came from.\n\n\
            Without trust, editing, search and syntax colors still work; problems, hovers, \
            completion, Go to Definition, Source Control, debugging, tasks, Run Code, Prettier and \
            agents stay off, and so do programs of extensions if you turned them on.";
        let answer = consent::ask(
            PromptLevel::Warning,
            &question,
            detail,
            "Trust Folder",
            "Not Now",
            window,
            cx,
        );
        let workspace_folder = self.root(cx);
        cx.spawn_in(window, async move |this, cx| {
            if !answer.await {
                return;
            }
            this.update_in(cx, |this, window, cx| {
                // Whatever led here ("trust it first") is done with.
                this.message = None;
                cx.notify();
                if let Some(servers) = LanguageServers::global(cx) {
                    servers.update(cx, |s, cx| {
                        s.trust_folder(&folder, workspace_folder.as_deref(), cx)
                    });
                }
                then(this, window, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn manage_trust(
        &mut self,
        _: &ManageWorkspaceTrust,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(folder) = self.root(cx).or_else(|| {
            self.active_editor(cx)
                .and_then(|e| e.read(cx).doc(cx).path.clone())
                .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        }) else {
            self.notify_message("Open a folder to choose whether to trust it.".into(), cx);
            return;
        };
        let granted_by = LanguageServers::global(cx).and_then(|s| s.read(cx).trusted_by(&folder));
        match granted_by {
            Some(trusted) => self.ask_untrust(folder, trusted, window, cx),
            None => self.ask_trust(folder, true, window, cx),
        }
    }

    /// Offers to stop trusting `trusted`, the trusted folder `folder` is in.
    fn ask_untrust(
        &mut self,
        folder: PathBuf,
        trusted: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let question = format!("Stop trusting “{}”?", trusted.display());
        let mut detail = String::from(
            "Language servers for files in it stop now, and start again only if you trust \
            the folder again.",
        );
        if trusted != folder {
            detail.insert_str(
                0,
                &format!(
                    "“{}” is trusted because it is inside this folder.\n\n",
                    folder.display()
                ),
            );
        }
        let answer = crate::questions::ask(
            PromptLevel::Info,
            &question,
            Some(&detail),
            &["Stop Trusting", "Cancel"],
            window,
            cx,
        );
        let workspace_folder = self.root(cx);
        cx.spawn_in(window, async move |_, cx| {
            if answer.await != Ok(0) {
                return;
            }
            cx.update(|_, cx| {
                if let Some(servers) = LanguageServers::global(cx) {
                    servers.update(cx, |s, cx| {
                        s.untrust_folder(&trusted, workspace_folder.as_deref(), cx)
                    });
                }
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn restart_language_server(
        &mut self,
        _: &RestartLanguageServer,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (Some(servers), Some(editor)) = (LanguageServers::global(cx), self.active_editor(cx))
        else {
            return;
        };
        let buffer = editor.read(cx).buffer().clone();
        let folder = self.root(cx);
        let outcome = servers.update(cx, |s, cx| s.restart(&buffer, folder.as_deref(), cx));
        if let Registration::NeedsTrust(folder) = outcome {
            self.ask_trust(folder, true, window, cx);
        }
    }

    /// Status bar items: problem counts (left) and the active file's server (right).
    pub(super) fn language_status(
        &self,
        cx: &mut Context<Self>,
    ) -> (Option<AnyElement>, Option<AnyElement>) {
        let Some(servers) = LanguageServers::global(cx) else {
            return (None, None);
        };
        let (errors, warnings, status) = {
            let s = servers.read(cx);
            let (errors, warnings) = s.totals();
            let status = self
                .active_editor(cx)
                .map(|e| s.status_for(e.read(cx).buffer().entity_id()))
                .unwrap_or(Status::None);
            (errors, warnings, status)
        };
        let problems =
            (errors + warnings > 0).then(|| {
                div()
                    .id("status-problems")
                    .flex()
                    .gap_2()
                    .px_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|d| d.bg(theme::status_bar_hover()))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.toggle_problems(window, cx)
                    }))
                    .items_center()
                    .tooltip(|_, cx| ui::tooltip("Problems", cx))
                    .children(
                        [(ui::Icon::Error, errors), (ui::Icon::Warning, warnings)].map(
                            |(icon, count)| {
                                div()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(
                                        gpui::svg()
                                            .path(icon.path())
                                            .size(theme::scaled(14.))
                                            .text_color(theme::status_bar_foreground()),
                                    )
                                    .child(count.to_string())
                            },
                        ),
                    )
                    .into_any_element()
            });
        let (text, muted): (SharedString, bool) = match status {
            Status::None => return (problems, None),
            Status::Restricted => ("Restricted Mode".into(), false),
            Status::NotInstalled(program) => (format!("{program} not installed").into(), true),
            Status::TooLarge => ("Too large for language features".into(), true),
            Status::Disabled => ("Language servers off".into(), true),
            Status::Starting(name) => (format!("{name}: starting\u{2026}").into(), true),
            Status::Running(name, None) => (name.into(), false),
            Status::Running(name, Some(progress)) => (format!("{name}: {progress}").into(), false),
            Status::Stopped(name, reason) => (format!("{name} {reason}").into(), false),
        };
        let restricted = text.as_ref() == "Restricted Mode";
        let server = div()
            .id("status-language-server")
            .px_1()
            .max_w(theme::scaled(360.))
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .rounded_sm()
            .cursor_pointer()
            .hover(|d| d.bg(theme::status_bar_hover()))
            .when(muted, |d| d.opacity(0.75))
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                if restricted {
                    this.manage_trust(&ManageWorkspaceTrust, window, cx);
                } else {
                    this.restart_language_server(&RestartLanguageServer, window, cx);
                }
            }))
            .child(text)
            .into_any_element();
        (problems, Some(server))
    }
}
