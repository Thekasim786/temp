//! Requests the user starts: formatting, references, rename and code actions, plus
//! the commands code actions run and the edits servers ask to apply meanwhile.
//!
//! Edits a server sends on its own (`workspace/applyEdit`) are accepted only while a
//! command the user chose is running on that server: a server cannot rewrite files
//! out of the blue. (Extensions are used to that; see [`super::host`] for what they may.) Edits are applied by the workspace, which owns the editors.

use std::ops::Range;

use editor::{Buffer, Formatted};
use gpui::{App, AppContext, Context, Entity, SharedString, Task};
use lsp::edits::Step;
use lsp::lsp_types::{self, CodeActionOrCommand};
use lsp::position::{Encoding, range_from_lsp, range_to_lsp, to_lsp};
use serde_json::{Value, json};

use super::{LanguageServers, RequestContext, ServerState, Target, beside, host};
use crate::extensions::Extensions;
use crate::{plugins, prettier};
use ::plugins::Plugin;
use lsp::server::Features;
use lsp::{Client, registry, uri};

/// References kept from one answer.
const MAX_REFERENCES: usize = 5_000;
/// Code actions kept from one answer.
const MAX_CODE_ACTIONS: usize = 200;

/// What a rename at a place applies to: the symbol's range and the name to start from.
pub struct RenameTarget {
    pub range: Range<usize>,
    pub name: String,
}

/// A workspace edit from a server, with the position encoding of its edits.
#[derive(Clone)]
pub struct ServerEdit {
    /// Text edits and file operations, in the server's order.
    pub steps: Vec<Step>,
    pub encoding: Encoding,
    /// From an extension with limits: files open in tabs must be inside the open folder
    /// too, not only those changed on disk.
    pub confined: bool,
}

/// One code action a server offered.
#[derive(Clone)]
pub struct CodeAction {
    pub title: SharedString,
    /// `quickfix`, `refactor.extract`, ... when the server said.
    pub kind: Option<SharedString>,
    pub preferred: bool,
    /// Why it cannot be applied here, when the server offers it disabled.
    pub disabled: Option<SharedString>,
    server: u64,
    pub(super) raw: CodeActionOrCommand,
}

/// What choosing a code action does, once resolved: an edit, then a command.
pub struct ResolvedAction {
    pub edit: Option<Result<ServerEdit, String>>,
    pub command: Option<lsp_types::Command>,
    pub server: u64,
}

/// A server asks for an edit while running a command the user chose. The workspace
/// applies it and answers with [`ApplyEditRequest::respond`].
#[derive(Clone)]
pub struct ApplyEditRequest {
    pub edit: Result<ServerEdit, String>,
    pub label: Option<String>,
    client: Client,
    id: Value,
}

impl ApplyEditRequest {
    pub fn respond(&self, result: Result<(), String>) {
        let reply = match result {
            Ok(()) => json!({ "applied": true }),
            Err(reason) => json!({ "applied": false, "failureReason": reason }),
        };
        let _ = self.client.respond(self.id.clone(), Ok(reply));
    }
}

impl gpui::EventEmitter<ApplyEditRequest> for LanguageServers {}

/// The plugin that formats `buffer`, and its command for that: the one `chosen` names, or
/// the first for the language when none was chosen.
fn formatter_plugin(
    buffer: &Entity<Buffer>,
    chosen: Option<&Value>,
    cx: &App,
) -> Option<(Plugin, String)> {
    let store = Extensions::global(cx)?;
    let language = registry::language_id(buffer.read(cx).language_name())?;
    let find = |plugin: &Plugin| {
        if chosen.is_some_and(|id| id.as_str() != Some(&plugin.manifest.id)) {
            return None;
        }
        let command = plugin.manifest.formatter(language)?.to_owned();
        Some((plugin.clone(), command))
    };
    store.read(cx).plugins().iter().find_map(find)
}

impl LanguageServers {
    /// Formats the document (or `range` of it) with the chosen formatter: Prettier when
    /// `editor.defaultFormatter` names it, a plugin when it has that plugin's id, else the
    /// language server (or an extension: the named one first), else a plugin for the language, else Prettier for
    /// a language it formats when no other formatter was chosen. `None` when nothing
    /// can.
    pub fn format(
        &mut self,
        buffer: &Entity<Buffer>,
        range: Option<Range<usize>>,
        cx: &App,
    ) -> Option<Task<Result<Formatted, String>>> {
        let path = buffer.read(cx).doc().path.clone();
        let web = path.as_deref().and_then(prettier::language_id);
        // A language without a server has its block in the settings too.
        let language = web.or_else(|| registry::language_id(buffer.read(cx).language_name()));
        let chosen = self
            .setting_for(buffer.entity_id(), language, prettier::DEFAULT_FORMATTER)
            .cloned();
        // Plugins format whole documents only.
        let plugin = match range {
            None => formatter_plugin(buffer, chosen.as_ref(), cx),
            Some(_) => None,
        };
        let wants_prettier = prettier::is_prettier(chosen.as_ref());
        if !wants_prettier {
            if chosen.is_some()
                && let Some((plugin, command)) = plugin
            {
                return Some(self.plugin_format(buffer, plugin, command, cx));
            }
            let extension = chosen.as_ref().and_then(Value::as_str).is_some_and(|id| {
                let store = Extensions::global(cx);
                let id = id.to_ascii_lowercase();
                store.is_some_and(|store| store.read(cx).programs().running(&id).is_some())
            });
            if let Some(task) = self.server_format(buffer, range.clone(), extension, cx) {
                return Some(task);
            }
            if chosen.is_some() {
                // Another formatter was chosen, and it is not available.
                return None;
            }
            if let Some((plugin, command)) = plugin {
                return Some(self.plugin_format(buffer, plugin, command, cx));
            }
        }
        web?;
        Some(self.prettier_format(buffer, path?, range, cx))
    }

    fn plugin_format(
        &self,
        buffer: &Entity<Buffer>,
        plugin: Plugin,
        command: String,
        cx: &App,
    ) -> Task<Result<Formatted, String>> {
        let (input, version, trusted) = {
            let b = buffer.read(cx);
            let file = (b.doc().path.as_deref())
                .map(|path| plugins::file_name(path, self.open_folder.as_deref()));
            let trusted = self.trusted_open_folder();
            (
                plugins::document(b, std::slice::from_ref(&(0..0)), file),
                b.version(),
                trusted,
            )
        };
        let Some(input) = input else {
            return Task::ready(Err("the file is too large for plugins.".into()));
        };
        let run = plugins::run(plugin, command, trusted, input);
        cx.background_spawn(async move {
            let edits = run.await?.edits;
            Ok(Formatted { version, edits })
        })
    }

    /// Formats with Prettier, in a trusted folder only.
    fn prettier_format(
        &self,
        buffer: &Entity<Buffer>,
        path: std::path::PathBuf,
        range: Option<Range<usize>>,
        cx: &App,
    ) -> Task<Result<Formatted, String>> {
        let folder = path.parent().unwrap_or(&path);
        let Some(root) = self.trusted_by(folder) else {
            return Task::ready(Err(
                "Prettier runs this folder's configuration and plugins, which are code: \
                 trust the folder first (Manage Workspace Trust)."
                    .into(),
            ));
        };
        let (rope, version) = {
            let b = buffer.read(cx);
            (b.doc().rope.clone(), b.version())
        };
        let executor = cx.background_executor().clone();
        cx.background_spawn(async move {
            let found = prettier::find(&path, Some(&root))?;
            let formatted = prettier::format(
                executor,
                found,
                path,
                rope.to_string(),
                range,
                prettier::TIME_LIMIT,
            )
            .await?;
            let edits = prettier::edits(&rope, &formatted);
            Ok(Formatted { version, edits })
        })
    }

    /// Formats with the document's language server, or an extension: only that if one was
    /// chosen. `None` when they cannot.
    fn server_format(
        &mut self,
        buffer: &Entity<Buffer>,
        range: Option<Range<usize>>,
        extension: bool,
        cx: &App,
    ) -> Option<Task<Result<Formatted, String>>> {
        let has = |features: &Features| match range {
            None => features.formatting,
            Some(_) => features.range_formatting,
        };
        let ctx = match extension {
            false => self.request_context(buffer, cx, has)?,
            true => {
                self.flush(buffer, cx);
                self.first_context(buffer.entity_id(), None, has)?
            }
        };
        let encoding = ctx.features.encoding;
        let indent = buffer.read(cx).style().indent;
        let mut params = json!({
            "textDocument": { "uri": ctx.uri },
            "options": { "tabSize": indent.size(), "insertSpaces": !indent.tabs },
        });
        let method = match range {
            None => "textDocument/formatting",
            Some(range) => {
                params["range"] = json!(range_to_lsp(&ctx.rope, range, encoding));
                "textDocument/rangeFormatting"
            }
        };
        let request = ctx
            .client
            .request_raw::<Option<Vec<lsp_types::TextEdit>>>(method, params);
        let (rope, version) = (ctx.rope, ctx.buffer_version);
        Some(cx.background_spawn(async move {
            let edits = request
                .await
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            let edits = lsp::edits::text_edits(&rope, &edits, encoding)?;
            Ok(Formatted { version, edits })
        }))
    }

    /// Every reference to the symbol at `offset`, its declaration included.
    pub fn references(
        &mut self,
        buffer: &Entity<Buffer>,
        offset: usize,
        cx: &App,
    ) -> Option<Task<Result<Vec<Target>, String>>> {
        let ctx = self.symbol_context(buffer, cx, |features| features.references)?;
        let encoding = ctx.features.encoding;
        let request = ctx.client.request_raw::<Option<Vec<lsp_types::Location>>>(
            "textDocument/references",
            json!({
                "textDocument": { "uri": ctx.uri },
                "position": to_lsp(&ctx.rope, offset, encoding),
                "context": { "includeDeclaration": true },
            }),
        );
        Some(cx.background_spawn(async move {
            let locations = request
                .await
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            Ok(locations
                .into_iter()
                .take(MAX_REFERENCES)
                .filter_map(|l| {
                    Some(Target {
                        path: uri::to_path(l.uri.as_str())?,
                        range: l.range,
                        encoding,
                    })
                })
                .collect())
        }))
    }

    /// Where a rename at `offset` applies and the name to start from; `Ok(None)` when
    /// nothing there can be renamed. `None` when the server cannot rename.
    pub fn prepare_rename(
        &mut self,
        buffer: &Entity<Buffer>,
        offset: usize,
        cx: &App,
    ) -> Option<Task<Result<Option<RenameTarget>, String>>> {
        let ctx = self.symbol_context(buffer, cx, |features| features.rename.is_some())?;
        let prepare = ctx.features.rename?;
        let rope = ctx.rope.clone();
        let word = move || {
            let range = text::word_range(&rope, offset);
            (!range.is_empty()).then(|| RenameTarget {
                name: rope.slice(range.clone()).to_string(),
                range,
            })
        };
        if !prepare {
            return Some(Task::ready(Ok(word())));
        }
        let encoding = ctx.features.encoding;
        let request = ctx
            .client
            .request_raw::<Option<lsp_types::PrepareRenameResponse>>(
                "textDocument/prepareRename",
                json!({
                    "textDocument": { "uri": ctx.uri },
                    "position": to_lsp(&ctx.rope, offset, encoding),
                }),
            );
        let rope = ctx.rope;
        Some(cx.background_spawn(async move {
            use lsp_types::PrepareRenameResponse as P;
            let range = |r| range_from_lsp(&rope, r, encoding);
            Ok(match request.await.map_err(|e| e.to_string())? {
                None => None,
                Some(P::Range(r)) => {
                    let r = range(r);
                    Some(RenameTarget {
                        name: rope.slice(r.clone()).to_string(),
                        range: r,
                    })
                }
                Some(P::RangeWithPlaceholder {
                    range: r,
                    placeholder,
                }) => Some(RenameTarget {
                    range: range(r),
                    name: placeholder,
                }),
                Some(P::DefaultBehavior { .. }) => word(),
            })
        }))
    }

    /// Renames the symbol at `offset` to `new_name`: the edit for the workspace to apply.
    pub fn rename(
        &mut self,
        buffer: &Entity<Buffer>,
        offset: usize,
        new_name: String,
        cx: &App,
    ) -> Option<Task<Result<ServerEdit, String>>> {
        let ctx = self.symbol_context(buffer, cx, |features| features.rename.is_some())?;
        let encoding = ctx.features.encoding;
        let confined = self.is_limited_host(ctx.server);
        let request = ctx.client.request_raw::<Option<lsp_types::WorkspaceEdit>>(
            "textDocument/rename",
            json!({
                "textDocument": { "uri": ctx.uri },
                "position": to_lsp(&ctx.rope, offset, encoding),
                "newName": new_name,
            }),
        );
        Some(cx.background_spawn(async move {
            let edit = request
                .await
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            Ok(ServerEdit {
                steps: lsp::edits::workspace_edit(edit)?,
                encoding,
                confined,
            })
        }))
    }

    /// The code actions for `range` (the selection, or the cursor), with the problems
    /// reported there. `None` when no server has any.
    pub fn code_actions(
        &mut self,
        buffer: &Entity<Buffer>,
        range: Range<usize>,
        cx: &App,
    ) -> Option<Task<Result<Vec<CodeAction>, String>>> {
        let mut contexts = self.request_contexts(buffer, cx);
        contexts.retain(|context| context.features.code_actions.is_some());
        if contexts.is_empty() {
            return None;
        }
        let asked: Vec<_> = (contexts.iter())
            .map(|context| self.ask_code_actions(context, range.clone(), None))
            .collect();
        let asked = beside::all(asked, cx.background_executor().clone());
        Some(cx.background_spawn(async move {
            let mut actions = Vec::new();
            let mut problem = None;
            for answer in asked.await {
                match answer {
                    Ok(more) => actions.extend(more),
                    Err(err) => problem = problem.or(Some(err)),
                }
            }
            if let Some(problem) = problem.filter(|_| actions.is_empty()) {
                return Err(problem);
            }
            actions.truncate(MAX_CODE_ACTIONS);
            // Preferred fixes first, then the rest in the servers' order.
            actions.sort_by_key(|a| (!a.preferred, a.disabled.is_some()));
            Ok(actions)
        }))
    }

    /// The code actions of one server: those the user can pick, or for a file being saved
    /// those of the kind `on_save`.
    pub(super) fn ask_code_actions(
        &self,
        ctx: &RequestContext,
        range: Range<usize>,
        on_save: Option<&str>,
    ) -> impl Future<Output = Result<Vec<CodeAction>, String>> + Send + use<> {
        let encoding = ctx.features.encoding;
        let lsp_range = range_to_lsp(&ctx.rope, range, encoding);
        // The server's own problem objects (with their data) for the place, as it sent
        // them: quick fixes are often keyed on them.
        let own = (self.published.get(&ctx.path))
            .and_then(|lists| lists.iter().find(|p| p.server == ctx.server));
        let diagnostics: Vec<&lsp_types::Diagnostic> = own
            .map(|p| {
                p.diagnostics
                    .iter()
                    .filter(|d| d.range.start <= lsp_range.end && lsp_range.start <= d.range.end)
                    .take(64)
                    .collect()
            })
            .unwrap_or_default();
        let context = match on_save {
            None => json!({ "diagnostics": diagnostics, "triggerKind": 1 }),
            Some(kind) => json!({ "diagnostics": diagnostics, "only": [kind], "triggerKind": 2 }),
        };
        let request = ctx.client.request_raw::<Option<Vec<CodeActionOrCommand>>>(
            "textDocument/codeAction",
            json!({
                "textDocument": { "uri": ctx.uri },
                "range": lsp_range,
                "context": context,
            }),
        );
        let server = ctx.server;
        async move {
            let list = request
                .await
                .map_err(|e| e.to_string())?
                .unwrap_or_default();
            Ok((list.into_iter())
                .take(MAX_CODE_ACTIONS)
                .map(|raw| code_action(raw, server))
                .collect())
        }
    }

    /// What choosing `action` does: its edit (fetched from the server when it is
    /// filled in on request) and the command to run after it.
    pub fn resolve_code_action(
        &self,
        action: &CodeAction,
        cx: &App,
    ) -> Task<Result<ResolvedAction, String>> {
        let server = action.server;
        let Some(ServerState::Running {
            client, features, ..
        }) = self.server(server).map(|s| &s.state)
        else {
            return Task::ready(Err("the language server stopped; try again".into()));
        };
        let encoding = features.encoding;
        let resolves = features.code_actions == Some(true) || self.is_host(server);
        let confined = self.is_limited_host(server);
        let to_edit = move |edit: Option<lsp_types::WorkspaceEdit>| {
            edit.map(|e| {
                lsp::edits::workspace_edit(e).map(|steps| ServerEdit {
                    steps,
                    encoding,
                    confined,
                })
            })
        };
        match action.raw.clone() {
            CodeActionOrCommand::Command(command) => Task::ready(Ok(ResolvedAction {
                edit: None,
                command: Some(command),
                server,
            })),
            CodeActionOrCommand::CodeAction(a) if a.edit.is_some() || !resolves => {
                Task::ready(Ok(ResolvedAction {
                    edit: to_edit(a.edit),
                    command: a.command,
                    server,
                }))
            }
            CodeActionOrCommand::CodeAction(a) => {
                let fallback = a.command.clone();
                let request = client.request_raw::<lsp_types::CodeAction>(
                    "codeAction/resolve",
                    serde_json::to_value(&a).unwrap_or(Value::Null),
                );
                cx.background_spawn(async move {
                    let resolved = request.await.map_err(|e| e.to_string())?;
                    Ok(ResolvedAction {
                        edit: to_edit(resolved.edit),
                        command: resolved.command.or(fallback),
                        server,
                    })
                })
            }
        }
    }

    /// Runs `command` on `server` (`workspace/executeCommand`). While it runs, the edits
    /// the server asks to apply are accepted. Only commands the server says it runs
    /// are sent; others belong to editor extensions Knurl does not have.
    pub fn execute_command(
        &mut self,
        server: u64,
        command: lsp_types::Command,
        cx: &mut Context<Self>,
    ) -> Task<Result<(), String>> {
        let ours = self.is_host(server) && command.command == host::RUN_ACTION;
        let Some(s) = self.server_mut(server) else {
            return Task::ready(Err("the language server stopped; try again".into()));
        };
        let ServerState::Running {
            client, features, ..
        } = &s.state
        else {
            return Task::ready(Err("the language server stopped; try again".into()));
        };
        if !ours && !features.commands.contains(&command.command) {
            return Task::ready(Err(format!(
                "“{}” needs an editor extension Knurl does not have",
                command.title
            )));
        }
        let request = client.request_raw::<Value>(
            "workspace/executeCommand",
            json!({ "command": command.command, "arguments": command.arguments }),
        );
        // Held until the answer, or until whoever asked gives up and drops the task.
        let acting = s.acting.begin();
        cx.spawn(async move |_, _| {
            let result = request.await.map(|_| ()).map_err(|e| e.to_string());
            drop(acting);
            result
        })
    }

    /// `workspace/applyEdit` from server `id`: passed to the workspace while the user's
    /// command runs there, refused otherwise.
    pub(super) fn apply_edit_request(
        &mut self,
        id: u64,
        request: Value,
        params: Value,
        cx: &mut Context<Self>,
    ) {
        let Some(server) = self.server(id) else {
            return;
        };
        let ServerState::Running {
            client, features, ..
        } = &server.state
        else {
            return;
        };
        let refuse = |reason: &str| {
            let _ = client.respond(
                request.clone(),
                Ok(json!({ "applied": false, "failureReason": reason })),
            );
        };
        let is_host = self.is_host(id);
        if !server.acting.now() && !is_host {
            refuse("Knurl applies a server's edits only while running an action the user chose");
            return;
        }
        let Ok(params) = serde_json::from_value::<lsp_types::ApplyWorkspaceEditParams>(params)
        else {
            refuse("the edit could not be read");
            return;
        };
        let steps = lsp::edits::workspace_edit(params.edit);
        if let Ok(steps) = &steps
            && let Some(reason) = self.host_edit_refused(id, steps)
        {
            refuse(reason);
            return;
        }
        let own = is_host.then(|| "An extension's change".to_owned());
        let event = ApplyEditRequest {
            edit: steps.map(|steps| ServerEdit {
                steps,
                encoding: features.encoding,
                confined: self.is_limited_host(id),
            }),
            label: (params.label.map(|l| l.chars().take(200).collect())).or(own),
            client: client.clone(),
            id: request,
        };
        cx.emit(event);
    }
}

fn code_action(raw: CodeActionOrCommand, server: u64) -> CodeAction {
    let short =
        |s: &str, n: usize| -> SharedString { s.chars().take(n).collect::<String>().into() };
    match &raw {
        CodeActionOrCommand::Command(c) => CodeAction {
            title: short(&c.title, 200),
            kind: None,
            preferred: false,
            disabled: None,
            server,
            raw,
        },
        CodeActionOrCommand::CodeAction(a) => CodeAction {
            title: short(&a.title, 200),
            kind: a.kind.as_ref().map(|k| short(k.as_str(), 64)),
            preferred: a.is_preferred.unwrap_or(false),
            disabled: a.disabled.as_ref().map(|d| short(&d.reason, 200)),
            server,
            raw,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_actions_are_read_from_both_shapes() {
        let command: CodeActionOrCommand = serde_json::from_value(json!({
            "title": "Run test", "command": "test.run"
        }))
        .unwrap();
        let action: CodeActionOrCommand = serde_json::from_value(json!({
            "title": "Add missing import", "kind": "quickfix", "isPreferred": true,
            "disabled": { "reason": "nothing to import" }
        }))
        .unwrap();
        let c = code_action(command, 1);
        assert_eq!(
            (c.title.as_ref(), c.kind.is_none(), c.preferred),
            ("Run test", true, false)
        );
        let a = code_action(action, 1);
        assert_eq!(a.kind.as_deref(), Some("quickfix"));
        assert!(a.preferred);
        assert_eq!(a.disabled.as_deref(), Some("nothing to import"));
    }
}
