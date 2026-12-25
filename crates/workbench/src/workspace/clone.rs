//! Git: Clone. Asks for an address, then where to put the repository, and clones it
//! in the background with its progress in the status bar. Works without an open
//! folder, unlike the rest of Source Control.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use git::{Cancel, Git, GitError, clone::Source};
use gpui::{
    AnyElement, ClickEvent, Context, IntoElement, ParentElement, PathPromptOptions, PromptButton,
    PromptLevel, SharedString, StatefulInteractiveElement, Styled, Window, div, prelude::*, svg,
};
use ui::{Icon, theme};

use super::refactor::QuickPurpose;
use super::{Asking, Workspace};

/// How often the progress shown is brought up to date.
const REFRESH: Duration = Duration::from_millis(250);

/// A clone under way.
pub(super) struct Cloning {
    name: String,
    /// What git is doing, for the status bar.
    progress: SharedString,
    cancel: Cancel,
}

impl Workspace {
    pub(super) fn ask_clone(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(cloning) = &self.cloning {
            let message = format!("Wait until {} is cloned, or cancel it.", cloning.name);
            return self.show_message(message, cx);
        }
        self.ask_text(
            Asking {
                prompt: Some(
                    "Repository to clone: its https or ssh address, or owner/name on GitHub".into(),
                ),
                confirm: "Clone",
                ..Asking::default()
            },
            window,
            cx,
        );
        self.quick_purpose = Some(QuickPurpose::CloneFrom);
    }

    /// The address was typed: checks it and asks for the folder to clone into.
    pub(super) fn clone_from(
        &mut self,
        address: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = match Source::parse(address) {
            Ok(source) => source,
            Err(problem) => return self.show_message(problem, cx),
        };
        let Some(git) = Git::find() else {
            return self.show_message(
                "Git was not found on PATH. Install it to clone repositories.".into(),
                cx,
            );
        };
        let folder = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some(format!("Clone “{}” Here", source.name).into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(folders))) = folder.await else {
                return;
            };
            if let Some(parent) = folders.into_iter().next() {
                this.update_in(cx, |this, window, cx| {
                    this.start_clone(git, source, parent, window, cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn start_clone(
        &mut self,
        git: Git,
        source: Source,
        parent: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Another one may have started while the folder was being picked.
        if self.cloning.is_some() {
            return self.show_message("Another repository is being cloned.".into(), cx);
        }
        let cancel = Cancel::default();
        let name = source.name.clone();
        self.cloning = Some(Cloning {
            name: name.clone(),
            progress: "".into(),
            cancel: cancel.clone(),
        });
        cx.notify();

        let newest = Arc::new(Mutex::new(String::new()));
        let sink = newest.clone();
        let work = cx.background_spawn(async move {
            git::clone::clone(&git, &source, &parent, &cancel, &|text| {
                if let Ok(mut newest) = sink.lock() {
                    newest.clear();
                    newest.push_str(text);
                }
            })
        });
        // Ends by itself when the clone is no longer there.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;
                let running = this.update(cx, |this, cx| {
                    let Some(cloning) = &mut this.cloning else {
                        return false;
                    };
                    if let Ok(newest) = newest.lock()
                        && *newest != *cloning.progress
                    {
                        cloning.progress = newest.clone().into();
                        cx.notify();
                    }
                    true
                });
                if !matches!(running, Ok(true)) {
                    break;
                }
            }
        })
        .detach();
        cx.spawn_in(window, async move |this, cx| {
            let result = work.await;
            this.update_in(cx, |this, window, cx| {
                this.cloning = None;
                cx.notify();
                match result {
                    Ok(folder) => this.offer_clone(folder, window, cx),
                    Err(GitError::Cancelled) => {
                        this.show_message(format!("Cloning {name}: cancelled"), cx)
                    }
                    Err(error) => this.show_message(format!("Cloning {name}: {error}"), cx),
                }
            })
            .ok();
        })
        .detach();
    }

    /// Cloned: asks whether to open it, since that replaces the open folder.
    fn offer_clone(&mut self, folder: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let answer = crate::questions::ask(
            PromptLevel::Info,
            "The repository was cloned. Open it?",
            Some(&folder.display().to_string()),
            &[PromptButton::new("Open"), PromptButton::cancel("Not Now")],
            window,
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |this, window, cx| this.set_root(folder, window, cx))
                    .ok();
            }
        })
        .detach();
    }

    /// The running clone, for the status bar.
    pub(super) fn clone_status(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let cloning = self.cloning.as_ref()?;
        let text = if cloning.progress.is_empty() {
            format!("Cloning {}…", cloning.name)
        } else {
            format!("Cloning {}: {}", cloning.name, cloning.progress)
        };
        Some(
            div()
                .id("status-clone")
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .hover(|d| d.bg(theme::status_bar_hover()))
                .child(
                    svg()
                        .path(Icon::Sync.path())
                        .size(theme::scaled(14.))
                        .text_color(theme::status_bar_foreground()),
                )
                .child(text)
                .tooltip(|_, cx| ui::tooltip("Click to cancel", cx))
                .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                    if let Some(cloning) = &this.cloning {
                        cloning.cancel.cancel();
                    }
                }))
                .into_any_element(),
        )
    }
}
