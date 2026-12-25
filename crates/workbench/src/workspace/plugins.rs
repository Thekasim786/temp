//! Commands of plugins: listed in the command palette, run on the active editor.

use std::path::PathBuf;

use editor::Editor;
use gpui::{App, AppContext, Context, Entity, SharedString, Window};

use super::Workspace;
use crate::actions::RunPlugin;
use crate::debugger::console::Kind;
use crate::extensions::Extensions;
use crate::language_servers::LanguageServers;
use crate::output::Output;
use crate::plugins::{self, PluginCommand};
use crate::quick_input::{ListItem, Pick};

/// Where the lines plugins write for their developers go.
pub(super) const CHANNEL: &str = "Plugins";

impl Workspace {
    /// The plugins changed: documents may have another language now.
    pub(super) fn plugins_changed(&mut self, cx: &mut Context<Self>) {
        let open = self.styled.values().filter_map(|s| s.buffer.upgrade());
        for buffer in open.collect::<Vec<_>>() {
            buffer.update(cx, |b, cx| b.languages_changed(cx));
        }
        cx.notify();
    }

    pub(super) fn run_plugin_action(
        &mut self,
        action: &RunPlugin,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let run = PluginCommand {
            plugin: action.plugin.clone().into(),
            command: action.command.clone().into(),
        };
        self.run_plugin(&run, window, cx);
    }

    /// The open folder, if the user trusts it.
    pub(super) fn trusted_root(&self, cx: &App) -> Option<PathBuf> {
        self.root(cx).filter(|root| {
            let servers = LanguageServers::global(cx);
            servers.is_some_and(|s| s.read(cx).trusted_by(root).is_some())
        })
    }

    pub(super) fn plugin_commands(&self, cx: &App) -> Vec<ListItem> {
        let Some(store) = Extensions::global(cx) else {
            return Vec::new();
        };
        let plugins = store.read(cx).plugins();
        let keymap = keymap::current(cx);
        let commands = plugins.iter().flat_map(|plugin| {
            let manifest = &plugin.manifest;
            manifest.commands.iter().map(|command| ListItem {
                label: command.title.clone().into(),
                detail: format!("{}: {}", manifest.name, command.title).into(),
                tag: (keymap.label_for_id(&plugins::command_id(&manifest.id, &command.id)))
                    .cloned(),
                pick: Pick::Plugin(PluginCommand {
                    plugin: manifest.id.clone().into(),
                    command: command.id.clone().into(),
                }),
            })
        });
        commands.collect()
    }

    pub(super) fn run_plugin(
        &mut self,
        run: &PluginCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plugin = Extensions::global(cx).and_then(|s| s.read(cx).plugin(&run.plugin).cloned());
        let Some(plugin) = plugin else {
            return self.notify_message("This plugin is not installed any more.".into(), cx);
        };
        let name: SharedString = plugin.manifest.name.clone().into();
        let Some(editor) = self.active_editor(cx) else {
            return self.notify_message(format!("Open a file to use {name} on."), cx);
        };
        if editor.read(cx).is_read_only(cx) {
            return self.notify_message(format!("{name}: this text cannot be changed."), cx);
        }
        let root = self.root(cx);
        let trusted = self.trusted_root(cx);
        let file =
            (self.active_tab().path(cx)).map(|path| plugins::file_name(&path, root.as_deref()));
        let (input, version) = {
            let e = editor.read(cx);
            (plugins::input(e, file, cx), e.version())
        };
        let Some(input) = input else {
            return self.notify_message(format!("{name}: this file is too large for plugins."), cx);
        };
        let task = plugins::run(plugin, run.command.to_string(), trusted, input);
        let task = cx.background_spawn(task);
        cx.spawn_in(window, async move |this, cx| {
            let done = task.await;
            this.update_in(cx, |this, window, cx| match done {
                Err(problem) => this.notify_message(problem, cx),
                Ok(outcome) => this.plugin_done(&name, outcome, &editor, version, window, cx),
            })
            .ok();
        })
        .detach();
    }

    fn plugin_done(
        &mut self,
        name: &str,
        outcome: plugins::Outcome,
        editor: &Entity<Editor>,
        version: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        for line in &outcome.log {
            Output::write(CHANNEL, &format!("[{name}] {line}"), Kind::Info, cx);
        }
        let changed = outcome.edits.is_empty()
            || editor.update(cx, |e, cx| {
                e.apply_edits(&outcome.edits, version, window, cx)
            });
        if !changed {
            let words = "the text changed while it worked, so nothing was done; run it again.";
            return self.notify_message(format!("{name}: {words}"), cx);
        }
        if let Some(message) = outcome.message {
            self.notify_message(format!("{name}: {message}"), cx);
        }
    }
}
