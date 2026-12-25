//! Code lenses: "Run test", "3 references" and the like, from the servers of a file and
//! from extensions.
//!
//! Nothing runs until the user clicks one. Then only a command the server itself runs is
//! sent to it, or one of the few done here (see [`LensCommand`]).

use std::collections::HashMap;
use std::ops::Range;
use std::path::PathBuf;
use std::sync::Arc;

use editor::{Buffer, CodeLens, Found, LensAction};
use futures::future::join_all;
use gpui::{App, AppContext, Entity, Task};
use lsp::lsp_types;
use lsp::position::{Encoding, from_lsp};
use serde::Deserialize;
use serde_json::{Value, json};
use text::Rope;

use super::hints::clean_label;
use super::{LanguageServers, ServerState, Target};

/// Lenses kept from one answer.
const MAX_LENSES: usize = 2_000;
/// Those a server is asked to fill in, for the lines on screen.
const MAX_RESOLVED: usize = 100;
const MAX_WORDS: usize = 256;

/// What a lens that is not run by its server does.
#[derive(Debug, PartialEq)]
pub enum LensCommand {
    /// Shows places, under `line`.
    Places {
        line: Option<usize>,
        places: Vec<Target>,
        /// Of what implements it rather than of its uses.
        implementations: bool,
    },
    /// Runs a program of the project in the terminal, such as one test.
    Run(Runnable),
    /// The server runs it.
    Server(lsp_types::Command),
}

#[derive(Debug, PartialEq)]
pub struct Runnable {
    pub label: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
}

/// rust-analyzer's description of something to run with Cargo.
#[derive(Deserialize)]
struct CargoRunnable {
    label: String,
    kind: String,
    args: CargoArgs,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CargoArgs {
    cwd: Option<PathBuf>,
    workspace_root: Option<PathBuf>,
    cargo_args: Vec<String>,
    #[serde(default)]
    executable_args: Vec<String>,
}

impl LanguageServers {
    /// The lenses in `lines` of `buffer`; `None` when no running server has any.
    pub fn code_lenses(
        &mut self,
        buffer: &Entity<Buffer>,
        lines: Range<usize>,
        cx: &App,
    ) -> Option<Task<Option<Found<CodeLens>>>> {
        let mut contexts = self.request_contexts(buffer, cx);
        contexts.retain(|c| c.features.code_lens.is_some());
        let version = contexts.first()?.buffer_version;
        let whole_file = contexts.iter().all(|c| c.features.code_lens == Some(false));
        let asked = contexts.into_iter().map(move |ctx| {
            let lines = lines.clone();
            let request = ctx.client.request_raw::<Option<Vec<lsp_types::CodeLens>>>(
                "textDocument/codeLens",
                json!({ "textDocument": { "uri": ctx.uri } }),
            );
            async move {
                let mut lenses = request.await.ok()?.unwrap_or_default();
                lenses.truncate(MAX_LENSES);
                if ctx.features.code_lens == Some(true) {
                    lenses.retain(|l| lines.contains(&(l.range.start.line as usize)));
                    let mut asked = 0;
                    let filled = lenses.into_iter().filter_map(|lens| {
                        let missing = lens.command.is_none();
                        asked += usize::from(missing);
                        let request = (missing && asked <= MAX_RESOLVED).then(|| {
                            (ctx.client).request_raw::<lsp_types::CodeLens>(
                                "codeLens/resolve",
                                serde_json::to_value(&lens).unwrap_or(Value::Null),
                            )
                        });
                        if missing && request.is_none() {
                            return None;
                        }
                        Some(async move {
                            match request {
                                Some(request) => request.await.ok(),
                                None => Some(lens),
                            }
                        })
                    });
                    lenses = (join_all(filled).await.into_iter()).flatten().collect();
                }
                let encoding = ctx.features.encoding;
                Some(convert(lenses, ctx.server, &ctx.rope, encoding))
            }
        });
        let asked = join_all(asked);
        Some(cx.background_spawn(async move {
            let answers = asked.await;
            if answers.iter().all(Option::is_none) {
                return None;
            }
            let mut items: Vec<CodeLens> = answers.into_iter().flatten().flatten().collect();
            items.sort_by_key(|l| l.offset);
            Some(Found {
                version,
                items,
                whole_file,
            })
        }))
    }

    /// What clicking a lens does.
    pub fn lens_command(&self, action: &LensAction) -> Result<LensCommand, String> {
        let encoding = match self.server(action.server).map(|s| &s.state) {
            Some(ServerState::Running { features, .. }) => features.encoding,
            _ => return Err("the language server stopped; try again".into()),
        };
        let command: lsp_types::Command =
            serde_json::from_str(&action.command).map_err(|e| e.to_string())?;
        read_command(command, encoding)
    }
}

fn read_command(command: lsp_types::Command, encoding: Encoding) -> Result<LensCommand, String> {
    let arguments = command.arguments.as_deref().unwrap_or_default();
    match command.command.as_str() {
        "editor.action.showReferences" | "rust-analyzer.showReferences" => {
            let places = arguments.get(2).cloned().unwrap_or(Value::Null);
            let places: Vec<lsp_types::Location> =
                serde_json::from_value(places).map_err(|e| e.to_string())?;
            let places = lsp_types::GotoDefinitionResponse::Array(places);
            let line = (arguments.get(1)).and_then(|at| at["line"].as_u64());
            Ok(LensCommand::Places {
                line: line.and_then(|line| usize::try_from(line).ok()),
                places: super::navigation::targets(Some(places), encoding),
                implementations: command.title.contains("implementation"),
            })
        }
        "rust-analyzer.runSingle" => {
            let given = arguments.first().cloned().unwrap_or(Value::Null);
            let given: CargoRunnable = serde_json::from_value(given)
                .map_err(|_| "this kind of run is not known".to_string())?;
            runnable(given).map(LensCommand::Run)
        }
        _ => Ok(LensCommand::Server(command)),
    }
}

fn runnable(given: CargoRunnable) -> Result<Runnable, String> {
    let cwd = (given.args.cwd.or(given.args.workspace_root))
        .filter(|cwd| cwd.is_absolute())
        .ok_or("the server did not say where to run it")?;
    if given.kind != "cargo" {
        return Err(format!(
            "\u{201c}{}\u{201d} is not run with Cargo",
            given.kind
        ));
    }
    let mut args = given.args.cargo_args;
    if !given.args.executable_args.is_empty() {
        args.push("--".into());
        args.extend(given.args.executable_args);
    }
    if args.len() > MAX_WORDS || args.iter().any(|a| a.contains('\0')) {
        return Err("the server's command makes no sense".into());
    }
    Ok(Runnable {
        label: clean_label(&given.label).unwrap_or_else(|| "cargo".into()),
        args,
        cwd,
    })
}

fn convert(
    list: Vec<lsp_types::CodeLens>,
    server: u64,
    rope: &Rope,
    encoding: Encoding,
) -> Vec<CodeLens> {
    // Several lenses often do the same: "Run test" of one module.
    let mut known: HashMap<String, Arc<LensAction>> = HashMap::new();
    (list.into_iter())
        .filter_map(|lens| {
            let command = lens.command?;
            let title = clean_label(&command.title)?;
            let action = (!command.command.is_empty())
                .then(|| serde_json::to_string(&command).ok())
                .flatten()
                .map(|command| {
                    let action = known.entry(command).or_insert_with_key(|command| {
                        Arc::new(LensAction {
                            server,
                            command: command.clone(),
                        })
                    });
                    action.clone()
                });
            Some(CodeLens {
                offset: from_lsp(rope, lens.range.start, encoding),
                title: title.into(),
                action,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn command(name: &str, arguments: Value) -> lsp_types::Command {
        serde_json::from_value(json!({
            "title": "x", "command": name, "arguments": arguments
        }))
        .unwrap()
    }

    #[test]
    fn lenses_have_clean_titles_and_know_their_command() {
        let rope = Rope::from_str("a\nfn b() {}\n");
        let start = |line| json!({ "start": { "line": line, "character": 0 }, "end": { "line": line, "character": 1 } });
        let list = serde_json::from_value(json!([
            { "range": start(1), "command": { "title": "\u{25b6} Run\n", "command": "go" } },
            { "range": start(1), "command": { "title": "2 uses", "command": "" } },
            { "range": start(0) },
            { "range": start(0), "command": { "title": " ", "command": "go" } }
        ]))
        .unwrap();
        let lenses = convert(list, 7, &rope, Encoding::Utf16);
        let titles: Vec<_> = lenses
            .iter()
            .map(|l| (l.offset, l.title.as_ref()))
            .collect();
        assert_eq!(titles, [(2, "\u{25b6} Run"), (2, "2 uses")]);
        assert_eq!(lenses[0].action.as_ref().unwrap().server, 7);
        assert!(lenses[1].action.is_none());
    }

    #[test]
    fn a_test_runs_with_cargo_and_its_words_stay_apart() {
        let cwd = std::env::temp_dir();
        let run = |given: Value| {
            read_command(
                command("rust-analyzer.runSingle", json!([given])),
                Encoding::Utf8,
            )
        };
        let args = json!({
            "cwd": cwd, "cargoArgs": ["test", "--lib"], "executableArgs": ["a b; c", "--exact"]
        });
        let Ok(LensCommand::Run(found)) =
            run(json!({ "label": "test a", "kind": "cargo", "args": args }))
        else {
            panic!("not something to run")
        };
        assert_eq!(found.args, ["test", "--lib", "--", "a b; c", "--exact"]);
        assert_eq!(found.cwd, cwd);
        let shell = json!({ "label": "x", "kind": "shell", "args": args });
        assert!(run(shell).is_err());
        let relative = json!({ "cwd": "here", "cargoArgs": ["test"] });
        assert!(run(json!({ "label": "x", "kind": "cargo", "args": relative })).is_err());
        assert!(run(Value::Null).is_err());
    }

    #[test]
    fn other_commands_are_the_servers() {
        let own = command("gopls.run_tests", json!([1]));
        assert_eq!(
            read_command(own.clone(), Encoding::Utf8),
            Ok(LensCommand::Server(own))
        );
        assert!(
            read_command(
                command("editor.action.showReferences", json!([])),
                Encoding::Utf8
            )
            .is_err()
        );
    }
}
