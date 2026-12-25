//! Running Knurl's own plugins: WebAssembly programs, each run by a
//! `knurl-plugin` of its own (crates/plugin-host, ADR-030, ADR-031), and what they
//! bring without running: languages and shortcuts.
//!
//! What a plugin answers is checked here, not only where it runs: its edits must be at
//! real places of the text it was given, and its words are cleaned before they are shown.

use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use editor::{Buffer, Editor};
use futures::channel::oneshot;
use gpui::{App, BackgroundExecutor, SharedString};
use keymap::AddedCommand;
use lsp::registry;
use plugins::{
    Answer, Call, Input, Manifest, Package, Permission, Plugin, Request, Row, Selection, ViewOf,
};
use syntax::{AddedLanguage, AddedString};
use text::Rope;
use text::ops::Edit;

use crate::child_process::{self, Unfinished};
use crate::untrusted_text;

/// How long looking at a plugin before it is installed may take.
const TIME_LIMIT: Duration = Duration::from_secs(15);

/// Most commands or languages that are named in one line.
const MAX_LISTED: usize = 12;

/// A plugin's command, as the command palette lists it.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PluginCommand {
    pub plugin: SharedString,
    pub command: SharedString,
}

/// What a command made of the document.
pub(crate) struct Outcome {
    pub edits: Vec<Edit>,
    pub message: Option<String>,
    /// Lines for the plugin's developer.
    pub log: Vec<String>,
}

/// The id of a plugin's command in `keybindings.json`.
pub(crate) fn command_id(plugin: &str, command: &str) -> String {
    format!("plugin.{plugin}.{command}")
}

/// The commands of `plugins` for the keymap.
pub(crate) fn key_commands(plugins: &[Plugin]) -> Vec<AddedCommand> {
    let commands = plugins.iter().flat_map(|plugin| {
        let manifest = &plugin.manifest;
        manifest.commands.iter().map(|command| AddedCommand {
            id: command_id(&manifest.id, &command.id),
            title: format!("{}: {}", manifest.name, command.title),
            key: match &command.mac {
                Some(mac) if cfg!(target_os = "macos") => Some(mac.clone()),
                _ => command.key.clone(),
            },
            when: None,
            action: "workspace::RunPlugin",
            args: serde_json::json!({ "plugin": manifest.id, "command": command.id }),
        })
    });
    commands.collect()
}

/// Makes the languages of `plugins` the ones the editor knows besides its own. Gives
/// whether that changed anything.
pub(crate) fn publish_languages(plugins: &[Plugin]) -> bool {
    let languages = || plugins.iter().flat_map(|p| &p.manifest.languages);
    let added: Vec<_> = (languages())
        .map(|l| AddedLanguage {
            name: l.name.clone(),
            extensions: l.extensions.clone(),
            files: l.files.clone(),
            line_comments: l.line_comments.clone(),
            block_comments: l.block_comments.clone(),
            strings: (l.strings.iter())
                .map(|s| AddedString {
                    open: s.open.clone(),
                    close: s.close.clone(),
                    escape: s.escape,
                    lines: s.multiline,
                })
                .collect(),
            keywords: l.keywords.clone(),
            constants: l.constants.clone(),
            ignore_case: l.ignore_case,
            word: l.word_characters.clone(),
            capital_types: l.capital_types,
            pairs: (l.auto_closing_pairs.iter())
                .filter_map(|(open, close)| Some((open.chars().next()?, close.chars().next()?)))
                .collect(),
        })
        .collect();
    let ids = languages().map(|l| (l.name.clone(), l.id.clone()));
    registry::set_added_languages(ids.collect());
    syntax::set_added_languages(&added)
}

/// Reads the plugin in `folder` and makes sure it can be run here, without running any of
/// it. Touches the disk: call it off the UI thread.
pub(crate) async fn read_package(
    executor: BackgroundExecutor,
    folder: PathBuf,
) -> Result<Package, String> {
    let package = Package::read(&folder).map_err(|e| one_line(&format!("{e:#}")))?;
    let scratch = plugins::folder()
        .ok_or_else(|| "this system has no configuration folder".into())
        .and_then(|folder| extensions::Scratch::new(&folder).map_err(|e| format!("{e:#}")))?;
    let code = (package.write_code(scratch.path())).map_err(|e| format!("{e:#}"))?;
    // One that only describes languages has nothing to run.
    if let Some(code) = code {
        let mut command = Command::new(plugins::helper()?);
        command.arg("check").arg(code);
        if !package.manifest.tools.is_empty() {
            command.arg("tools");
        }
        if !package.manifest.views.is_empty() {
            command.arg("views");
        }
        finish(executor, command).await?;
    }
    Ok(package)
}

/// What a plugin brings, a line for each kind.
pub(crate) fn brings(manifest: &Manifest) -> Vec<String> {
    let mut lines = Vec::new();
    let listed = |words: Vec<&str>| {
        let more = words.len().saturating_sub(MAX_LISTED);
        let mut line = words[..words.len() - more].join(", ");
        if more > 0 {
            line.push_str(&format!(" and {more} more"));
        }
        line
    };
    if !manifest.commands.is_empty() {
        let titles = manifest.commands.iter().map(|c| c.title.as_str());
        lines.push(format!("Commands: {}", listed(titles.collect())));
    }
    let languages = manifest.formatters.iter().flat_map(|f| &f.languages);
    let languages: Vec<_> = languages.map(String::as_str).collect();
    if !languages.is_empty() {
        lines.push(format!("Formats: {}", listed(languages)));
    }
    let named = |words: Vec<&str>, what: &str, lines: &mut Vec<String>| {
        if !words.is_empty() {
            lines.push(format!("{what}: {}", listed(words)));
        }
    };
    let items = manifest.status.iter().map(|s| s.title.as_str());
    named(items.collect(), "In the status bar", &mut lines);
    let views = manifest.views.iter().map(|v| v.title.as_str());
    named(views.collect(), "Views in the side bar", &mut lines);
    let languages = manifest.languages.iter().map(|l| l.name.as_str());
    named(languages.collect(), "Languages", &mut lines);
    let tools = manifest.tools.iter().map(|t| t.name.as_str());
    named(tools.collect(), "Tools for agents", &mut lines);
    lines
}

/// What a plugin may do, and what not.
pub(crate) fn may(manifest: &Manifest) -> String {
    if manifest.wasm.is_none() {
        return "It only describes how files look: nothing of it runs.".into();
    }
    let mut may = "It gets the text of the document you use it on, and can change it.".to_owned();
    if !manifest.status.is_empty() {
        may.push_str(" For the status bar it gets the document you look at whenever it changes.");
    }
    if manifest.views.iter().any(|v| v.of == ViewOf::Document) {
        may.push_str(" So it does for its view, while you have that open.");
    }
    if !manifest.tools.is_empty() {
        may.push_str(
            " Agents can use its tools; Knurl's own does so without asking you each time.",
        );
    }
    for permission in &manifest.permissions {
        may.push_str(&format!(" It can {}.", permission.words()));
    }
    may.push_str(" It has no access to other files, the network or other programs.");
    may
}

/// The words under the question whether to install a plugin.
pub(crate) fn describe(manifest: &Manifest, installed: Option<&Plugin>) -> String {
    let mut lines = brings(manifest);
    lines.push(may(manifest));
    if let Some(installed) = installed {
        lines.push(format!(
            "It takes the place of version {}.",
            installed.manifest.version
        ));
    }
    lines.join("\n")
}

/// The name a plugin sees of the file at `path`: from the open folder `root` with `/`, or
/// only its own, so nothing about the user's other folders.
pub(crate) fn file_name(path: &Path, root: Option<&Path>) -> String {
    let inside = root.and_then(|root| path.strip_prefix(root).ok());
    let shown = inside.or_else(|| path.file_name().map(Path::new));
    let parts = shown.into_iter().flat_map(Path::components);
    let parts: Vec<_> = parts.map(|c| c.as_os_str().to_string_lossy()).collect();
    parts.join("/")
}

/// The program that offers the tools of plugins to agents other than ours, which has them
/// anyway (`knurl-agent mcp`).
pub(crate) struct ToolServer {
    pub command: String,
    pub args: Vec<String>,
}

/// What agents call it.
pub(crate) const TOOL_SERVER: &str = "knurl";

/// The tool server for an agent that works in `root`, a folder the user trusts; `None`
/// if no plugin has tools. Touches the disk: call it off the UI thread.
pub(crate) fn tool_server(plugins: &[Plugin], root: &Path) -> Option<ToolServer> {
    if plugins.iter().all(|p| p.manifest.tools.is_empty()) {
        return None;
    }
    let name = format!("knurl-agent{}", std::env::consts::EXE_SUFFIX);
    let program = std::env::current_exe().ok()?.parent()?.join(name);
    if !program.is_file() {
        return None;
    }
    // Paths that are not Unicode can't be told to an agent.
    let word = |path: &Path| path.to_str().map(str::to_owned);
    let mut args = vec!["mcp".to_owned(), "--dir".to_owned(), word(root)?];
    // The agent starts it, so it can't know which settings this window has.
    if let Some(folder) = settings::config_dir() {
        args.extend([settings::USER_DATA_DIR.to_owned(), word(&folder)?]);
    }
    Some(ToolServer {
        command: word(&program)?,
        args,
    })
}

/// The document of `editor` for a plugin. `file` is how the plugin may know its name.
/// `None` if it is too large.
pub(crate) fn input(editor: &Editor, file: Option<String>, cx: &App) -> Option<Input> {
    let selections = editor.selections();
    let main = selections.primary();
    let others = selections.all().iter().filter(|s| **s != main);
    let mut ranges = vec![main.range()];
    ranges.extend(others.map(|s| s.range()));
    document(editor.buffer().read(cx), &ranges, file)
}

/// As [`input`], with the char ranges selected in `buffer`.
pub(crate) fn document(
    buffer: &Buffer,
    selected: &[Range<usize>],
    file: Option<String>,
) -> Option<Input> {
    let language = registry::language_id(buffer.language_name()).unwrap_or("plaintext");
    let mut input = text_input(&buffer.doc().rope, selected, language)?;
    let indent = buffer.style().indent;
    input.tab_size = indent.size() as u32;
    input.insert_spaces = !indent.tabs;
    input.file = file;
    Some(input)
}

fn text_input(rope: &Rope, selected: &[Range<usize>], language: &str) -> Option<Input> {
    if rope.len_bytes() > plugins::MAX_TEXT {
        return None;
    }
    Some(Input {
        file: None,
        language: language.to_owned(),
        text: rope.to_string(),
        selections: (selected.iter())
            .map(|r| Selection {
                start: rope.char_to_byte(r.start) as u32,
                end: rope.char_to_byte(r.end) as u32,
            })
            .collect(),
        tab_size: 4,
        insert_spaces: true,
    })
}

/// Calls `plugin` in a thread of its own: it waits for the helper most of the time, and
/// must not take the place of other background work. Dropping the future ends the call.
async fn call(plugin: &Plugin, request: Request) -> Result<(plugins::Reply, Request), String> {
    struct Stop(Arc<AtomicBool>);
    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let helper = plugins::helper()?;
    let code = plugin.code.clone().ok_or("it has no code")?;
    let stop = Stop(Arc::default());
    let stopped = stop.0.clone();
    let (done, answer) = oneshot::channel();
    std::thread::Builder::new()
        .name("plugin-call".into())
        .spawn(move || {
            let reply = plugins::call(&helper, &code, &request, &stopped);
            // Nobody waits for it if the future was dropped.
            let _ = done.send(reply.map(|reply| (reply, request)));
        })
        .map_err(|e| e.to_string())?;
    let answer = answer.await;
    drop(stop);
    answer.unwrap_or_else(|_| Err("it ended without an answer".into()))
}

/// Runs a command of `plugin`. `trusted` is the open folder if the user trusts it; the
/// plugin may read it only if that was allowed on installing. Dropping the future stops it.
pub(crate) async fn run(
    plugin: Plugin,
    command: String,
    trusted: Option<PathBuf>,
    input: Input,
) -> Result<Outcome, String> {
    let name = plugin.manifest.name.clone();
    let answer = async {
        let request = Request {
            root: trusted.filter(|_| plugin.manifest.asks_for(Permission::WorkspaceRead)),
            call: Call::Command { command, input },
        };
        let (reply, request) = call(&plugin, request).await?;
        let (Answer::Command(output), Call::Command { input, .. }) = (reply.result?, request.call)
        else {
            return Err("its answer could not be understood".to_owned());
        };
        Ok(Outcome {
            edits: plugins::checked_edits(&input.text, output.edits)?,
            message: (output.message)
                .map(|m| one_line(&m))
                .filter(|m| !m.is_empty()),
            log: reply.log,
        })
    };
    (answer.await).map_err(|problem| format!("{name}: {}", one_line(&problem)))
}

/// The rows of a view of `plugin`, how many more there are, and what it wrote down. For
/// `trusted` see [`run`].
pub(crate) async fn view_rows(
    plugin: Plugin,
    view: String,
    trusted: Option<PathBuf>,
    input: Option<Input>,
) -> Result<(Vec<Row>, usize, Vec<String>), String> {
    let request = Request {
        root: trusted.filter(|_| plugin.manifest.asks_for(Permission::WorkspaceRead)),
        call: Call::View { view, input },
    };
    let (reply, _) = (call(&plugin, request).await).map_err(|problem| one_line(&problem))?;
    match reply.result {
        Ok(Answer::View(rows)) => {
            let (rows, more) = plugins::checked_rows(rows);
            Ok((rows, more, reply.log))
        }
        Ok(_) => Err("Its answer could not be understood.".into()),
        Err(problem) => Err(one_line(&problem)),
    }
}

/// Runs the helper to its end.
async fn finish(executor: BackgroundExecutor, command: Command) -> Result<(), String> {
    let done = child_process::run_to_end(executor, command, Vec::new(), 1024, TIME_LIMIT).await;
    let done = done.map_err(|e| match e {
        Unfinished::TooSlow => {
            format!(
                "it took longer than {} s and was stopped",
                TIME_LIMIT.as_secs()
            )
        }
        Unfinished::Failed(e) => format!("knurl-plugin could not be used: {e}"),
    })?;
    if !done.status.success() {
        let words = one_line(&String::from_utf8_lossy(&done.errors));
        return Err(match words.is_empty() {
            true => "knurl-plugin ended without an answer".into(),
            false => words,
        });
    }
    Ok(())
}

/// Words that are not ours, for one line of the interface.
pub(crate) fn one_line(words: &str) -> String {
    let clean = untrusted_text::clean(words);
    let line = clean.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(300).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_are_given_in_bytes() {
        let input = text_input(&Rope::from("éa\n"), &[1..2, 0..0], "plaintext").unwrap();
        let places: Vec<_> = (input.selections.iter())
            .map(|s| (s.start, s.end))
            .collect();
        assert_eq!(places, [(2, 3), (0, 0)]);
        let large = Rope::from("x".repeat(plugins::MAX_TEXT + 1).as_str());
        assert!(text_input(&large, std::slice::from_ref(&(0..0)), "plaintext").is_none());
    }

    #[test]
    fn a_plugin_learns_nothing_about_other_folders() {
        let root = Path::new("home").join("me").join("project");
        let inside = root.join("src").join("main.rs");
        assert_eq!(file_name(&inside, Some(&root)), "src/main.rs");
        assert_eq!(file_name(&inside, None), "main.rs");
        let other = Path::new("home").join("me").join("diary.md");
        assert_eq!(file_name(&other, Some(&root)), "diary.md");
    }

    #[test]
    fn words_of_a_plugin_stay_on_one_line() {
        assert_eq!(one_line("a\n\x1b[31mb\u{202e} "), "a \u{fffd}[31mb\u{fffd}");
        assert_eq!(one_line(&"x".repeat(5000)).len(), 300);
    }
}
