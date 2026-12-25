//! New Window and Open View.
//!
//! Each window is a process of its own: a crash in one cannot take the unsaved work of
//! another with it, and each has its own language servers and debugger. What they share
//! is on disk, changed through `settings::edit_config_file`.

use std::process::{Command, Stdio};

use gpui::Action;

use super::*;
use crate::actions::terminal as term;

/// The argument that opens an empty window instead of the last folder.
pub const NEW_WINDOW: &str = "--new-window";

fn open_window() -> std::io::Result<()> {
    let mut command = Command::new(std::env::current_exe()?);
    if let Some(dir) = settings::chosen_config_dir() {
        command.arg(settings::USER_DATA_DIR).arg(dir);
    }
    let mut child = command
        .arg(NEW_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    // Unix keeps an ended process around until someone asks how it ended.
    if cfg!(unix) {
        std::thread::spawn(move || child.wait());
    }
    Ok(())
}

/// The views Open View lists: name, where it is, and what shows it.
fn views() -> Vec<(&'static str, &'static str, Box<dyn Action>)> {
    const SIDE: &str = "Side Bar";
    const PANEL: &str = "Panel";
    vec![
        ("Explorer", SIDE, Box::new(ShowExplorer)),
        ("Search", SIDE, Box::new(ShowSearch)),
        ("Source Control", SIDE, Box::new(ShowSourceControl)),
        ("Run and Debug", SIDE, Box::new(ShowDebug)),
        ("Extensions", SIDE, Box::new(ShowExtensions)),
        ("Problems", PANEL, Box::new(ShowProblems)),
        ("Output", PANEL, Box::new(ShowOutput)),
        ("Debug Console", PANEL, Box::new(ShowDebugConsole)),
        ("Terminal", PANEL, Box::new(term::Focus)),
        ("Processes", PANEL, Box::new(ShowProcesses)),
    ]
}

impl Workspace {
    fn new_window(&mut self, _: &NewWindow, _: &mut Window, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            if let Err(e) = cx.background_spawn(async { open_window() }).await {
                this.update(cx, |this, cx| {
                    this.show_message(format!("Could not open a window: {e}"), cx)
                })
                .ok();
            }
        })
        .detach();
    }

    fn open_view(&mut self, _: &OpenView, window: &mut Window, cx: &mut Context<Self>) {
        let mut views = views();
        let items = views
            .iter()
            .map(|(name, place, _)| ((*name).to_owned(), (*place).to_owned()))
            .collect();
        let chosen = self.choose(items, "View to open".into(), window, cx);
        cx.spawn_in(window, async move |_, cx| {
            if let Some(index) = chosen.await.ok().filter(|&i| i < views.len()) {
                let (_, _, action) = views.swap_remove(index);
                cx.update(|window, cx| window.dispatch_action(action, cx))
                    .ok();
            }
        })
        .detach();
    }

    pub(super) fn register_window_actions(d: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        d.on_action(cx.listener(Self::new_window))
            .on_action(cx.listener(Self::open_view))
    }
}
