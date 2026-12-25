//! The WebAssembly engine and what a plugin may ask it for.

use std::io::Read as _;
use std::path::Path;
use std::sync::mpsc::{RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use fileops::Confined;
use plugins::{Answer, Call, Click, Edit, Input, MAX_ROWS, MAX_WASM, Output, Reply, Request, Row};
use wasmtime::component::{Component, ComponentExportIndex, ComponentType, HasSelf, Lift, Linker};
use wasmtime::{Config, Engine, Store, StoreLimits, StoreLimitsBuilder, Trap};

mod api {
    wasmtime::component::bindgen!({ path: "wit", world: "plugin" });
}
use api::knurl::plugin::{types, workspace};

/// How long the plugin's own code may run.
pub const TIME_LIMIT: Duration = Duration::from_secs(5);
/// Memory of one plugin, in bytes.
const MAX_MEMORY: usize = 128 * 1024 * 1024;
/// The largest file a plugin may read, in bytes.
const MAX_FILE: u64 = 4 * 1024 * 1024;
/// Files and folders one command may read, and bytes of them.
const MAX_READS: usize = 2000;
const MAX_READ_BYTES: u64 = 64 * 1024 * 1024;
/// Most entries of a folder.
const MAX_ENTRIES: usize = 10_000;
const MAX_LOG_LINES: usize = 200;
const MAX_LOG_CHARS: usize = 1000;
/// Longest words of an error, in characters.
const MAX_ERROR: usize = 1000;
/// Longest answer of a tool, in bytes. The agent shortens it further.
const MAX_TOOL_ANSWER: usize = 1024 * 1024;

/// The rows of `views` in the interface. By hand, because the function that gives them is
/// not in the world every plugin has.
#[derive(ComponentType, Lift)]
#[component(record)]
struct ViewRow {
    depth: u32,
    label: String,
    detail: Option<String>,
    icon: Option<String>,
    click: Option<ViewClick>,
    open: bool,
}

#[derive(ComponentType, Lift)]
#[component(record)]
struct ViewPlace {
    file: Option<String>,
    line: u32,
}

#[derive(ComponentType, Lift)]
#[component(variant)]
enum ViewClick {
    #[component(name = "open")]
    Open(ViewPlace),
    #[component(name = "run")]
    Run(String),
}

/// What a running plugin can reach.
struct Host {
    limits: StoreLimits,
    /// The folder it may read, if it may.
    folder: Option<Confined>,
    reads: usize,
    read_bytes: u64,
    log: Vec<String>,
}

impl Host {
    fn count_read(&mut self) -> Result<&Confined, String> {
        self.reads += 1;
        if self.reads > MAX_READS || self.read_bytes > MAX_READ_BYTES {
            return Err("this command has read too many files".into());
        }
        self.folder
            .as_ref()
            .ok_or_else(|| "this plugin may not read files here".into())
    }
}

impl types::Host for Host {}

impl workspace::Host for Host {
    fn read_file(&mut self, path: String) -> Result<String, String> {
        let found = self.count_read()?.resolve(&path)?;
        let problem = |e: std::io::Error| format!("{path} can't be read: {e}");
        // Not a pipe or a device, which might never end.
        if !found.metadata().map_err(problem)?.is_file() {
            return Err(format!("{path} is not a file"));
        }
        let mut bytes = Vec::new();
        std::fs::File::open(&found)
            .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut bytes))
            .map_err(problem)?;
        self.read_bytes += bytes.len() as u64;
        if bytes.len() as u64 > MAX_FILE {
            return Err(format!("{path} is larger than 4 MB"));
        }
        String::from_utf8(bytes).map_err(|_| format!("{path} is not UTF-8 text"))
    }

    fn list_folder(&mut self, path: String) -> Result<Vec<workspace::Entry>, String> {
        let found = self.count_read()?.resolve(&path)?;
        let entries =
            std::fs::read_dir(&found).map_err(|e| format!("{path} can't be read: {e}"))?;
        let mut entries: Vec<_> = entries
            .flatten()
            .filter_map(|e| {
                Some(workspace::Entry {
                    name: e.file_name().into_string().ok()?,
                    folder: e.file_type().ok()?.is_dir(),
                })
            })
            .take(MAX_ENTRIES)
            .collect();
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(entries)
    }
}

impl api::PluginImports for Host {
    fn log(&mut self, message: String) {
        if self.log.len() < MAX_LOG_LINES {
            self.log.push(message.chars().take(MAX_LOG_CHARS).collect());
        }
    }
}

/// Whether `code` is a plugin this editor can run, with tools and views if it should have
/// some. Runs none of it.
pub fn check(code: &Path, tools: bool, views: bool) -> Result<(), String> {
    let plugin = Prepared::new(code)?;
    if tools && plugin.call_tool.is_none() {
        return Err("its plugin.json names tools, and its code has no call-tool".into());
    }
    if views && plugin.view.is_none() {
        return Err("its plugin.json names views, and its code has no view".into());
    }
    Ok(())
}

/// A plugin that is compiled and connected to what it asks for: everything that is the
/// same for each call. It holds no state of the plugin.
pub struct Prepared {
    engine: Engine,
    plugin: api::PluginPre<Host>,
    /// Where its tools are called, if it has any.
    call_tool: Option<ComponentExportIndex>,
    /// Where the rows of its views come from.
    view: Option<ComponentExportIndex>,
}

impl Prepared {
    pub fn new(code: &Path) -> Result<Self, String> {
        let mut bytes = Vec::new();
        std::fs::File::open(code)
            .and_then(|f| f.take(MAX_WASM + 1).read_to_end(&mut bytes))
            .map_err(|e| format!("its code can't be read: {e}"))?;
        if bytes.len() as u64 > MAX_WASM {
            return Err("its code is too large".into());
        }
        let bytes = component(bytes)?;
        let mut config = Config::new();
        config.epoch_interruption(true);
        let engine = Engine::new(&config).map_err(|e| words(&e))?;
        let component = Component::new(&engine, &bytes)
            .map_err(|e| format!("its code can't be used: {}", words(&e)))?;
        let call_tool = component.get_export_index(None, "call-tool");
        let view = component.get_export_index(None, "view");
        let mut linker = Linker::new(&engine);
        api::Plugin::add_to_linker::<_, HasSelf<_>>(&mut linker, |host| host)
            .map_err(|e| words(&e))?;
        let plugin = linker
            .instantiate_pre(&component)
            .and_then(api::PluginPre::new)
            .map_err(|e| {
                format!(
                    "it asks for something plugins don't get, or lacks something they need: {}",
                    words(&e)
                )
            })?;
        Ok(Self {
            engine,
            plugin,
            call_tool,
            view,
        })
    }

    /// Runs one call in a fresh instance, for `time_limit` at most.
    pub fn run(&self, request: Request, time_limit: Duration) -> Result<Reply, String> {
        let folder = request.root.as_deref().map(Confined::new).transpose()?;
        let mut store = Store::new(
            &self.engine,
            Host {
                limits: StoreLimitsBuilder::new()
                    .memory_size(MAX_MEMORY)
                    .table_elements(100_000)
                    .instances(20)
                    .tables(20)
                    .memories(4)
                    .build(),
                folder,
                reads: 0,
                read_bytes: 0,
                log: Vec::new(),
            },
        );
        store.limiter(|host| &mut host.limits);
        // The plugin is stopped when the clock below moves on.
        store.set_epoch_deadline(1);
        let clock = Clock::start(&self.engine, time_limit)?;
        let answer = match request.call {
            Call::Command { command, input } => self.command(&mut store, &command, input),
            Call::Tool { name, arguments } => self.tool(&mut store, name, arguments),
            Call::View { view, input } => self.view(&mut store, view, input),
        };
        // Before the next call, which it must not stop.
        drop(clock);
        let result = match answer {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(said)) => Err(limited(&said)),
            Err(err) => Err(match err.downcast_ref::<Trap>() {
                Some(Trap::Interrupt) => format!(
                    "it did not finish within {} s and was stopped",
                    time_limit.as_secs_f32()
                ),
                _ => format!("it crashed: {}", words(&err)),
            }),
        };
        Ok(Reply {
            result,
            log: store.into_data().log,
        })
    }

    fn command(
        &self,
        store: &mut Store<Host>,
        command: &str,
        input: Input,
    ) -> wasmtime::Result<Result<Answer, String>> {
        let input = given(input);
        let plugin = self.plugin.instantiate(&mut *store)?;
        let output = plugin.call_run(store, command, &input)?;
        Ok(output.map(|output| {
            Answer::Command(Output {
                edits: (output.edits.into_iter())
                    .map(|e| Edit {
                        start: e.start,
                        end: e.end,
                        text: e.text,
                    })
                    .collect(),
                message: output.message.map(|m| limited(&m)),
            })
        }))
    }

    fn view(
        &self,
        store: &mut Store<Host>,
        view: String,
        input: Option<Input>,
    ) -> wasmtime::Result<Result<Answer, String>> {
        type Rows = (Result<Vec<ViewRow>, String>,);
        let Some(export) = self.view else {
            return Ok(Err("it has no views".into()));
        };
        let instance = self.plugin.instance_pre().instantiate(&mut *store)?;
        let call =
            instance.get_typed_func::<(String, Option<types::Input>), Rows>(&mut *store, export)?;
        let (rows,) = call.call(store, (view, input.map(given)))?;
        Ok(rows.map(|rows| {
            // One more than are shown, so that the editor can tell that there are more.
            let rows = rows.into_iter().take(MAX_ROWS + 1).map(|row| Row {
                depth: row.depth,
                label: row.label,
                detail: row.detail,
                icon: row.icon,
                click: row.click.map(|click| match click {
                    ViewClick::Open(place) => Click::Open {
                        file: place.file,
                        line: place.line,
                    },
                    ViewClick::Run(command) => Click::Run(command),
                }),
                open: row.open,
            });
            Answer::View(rows.collect())
        }))
    }

    fn tool(
        &self,
        store: &mut Store<Host>,
        name: String,
        arguments: String,
    ) -> wasmtime::Result<Result<Answer, String>> {
        let Some(call_tool) = self.call_tool else {
            return Ok(Err("it has no tools".into()));
        };
        let instance = self.plugin.instance_pre().instantiate(&mut *store)?;
        let call = instance.get_typed_func::<(String, String), (Result<String, String>,)>(
            &mut *store,
            call_tool,
        )?;
        let (answer,) = call.call(store, (name, arguments))?;
        Ok(
            answer.and_then(|answer| match answer.len() > MAX_TOOL_ANSWER {
                true => Err("its answer is longer than 1 MB".into()),
                false => Ok(Answer::Tool(answer)),
            }),
        )
    }
}

fn given(input: Input) -> types::Input {
    types::Input {
        file: input.file,
        language: input.language,
        text: input.text,
        selections: (input.selections.iter())
            .map(|s| types::Selection {
                start: s.start,
                end: s.end,
            })
            .collect(),
        tab_size: input.tab_size,
        insert_spaces: input.insert_spaces,
    }
}

/// Moves the engine's clock on after a time, unless it is dropped before.
struct Clock {
    stop: Option<Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Clock {
    fn start(engine: &Engine, after: Duration) -> Result<Self, String> {
        let engine = engine.clone();
        let (stop, stopped) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .spawn(move || {
                if stopped.recv_timeout(after) == Err(RecvTimeoutError::Timeout) {
                    engine.increment_epoch();
                }
            })
            // Without it nothing would stop the plugin.
            .map_err(|e| format!("its clock could not be started: {e}"))?;
        Ok(Self {
            stop: Some(stop),
            thread: Some(thread),
        })
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        self.stop.take();
        // Afterwards it can't move the clock any more.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Compilers make plain modules; with the interface that wit-bindgen notes in them, they
/// become the components the engine runs.
fn component(bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    // After the magic number come the version and, for components, the layer.
    if bytes.get(4..8) != Some(&[1, 0, 0, 0]) {
        return Ok(bytes);
    }
    wit_component::ComponentEncoder::default()
        .validate(true)
        .module(&bytes)
        .and_then(|encoder| encoder.encode())
        .map_err(|e| {
            let words = e.chain().last().map(ToString::to_string);
            format!(
                "it is not made for Knurl's plugin interface: {}",
                limited(&words.unwrap_or_default())
            )
        })
}

/// The cause of an engine's error, on one line.
fn words(err: &wasmtime::Error) -> String {
    limited(&err.root_cause().to_string())
}

fn limited(words: &str) -> String {
    let line = words.split_whitespace().collect::<Vec<_>>().join(" ");
    line.chars().take(MAX_ERROR).collect()
}

#[cfg(test)]
mod tests;
