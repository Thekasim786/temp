//! The installed extensions and the user's own snippets, shared by the whole window.
//!
//! Everything is read and converted in the background; the UI thread only swaps the
//! results in.

use std::collections::HashMap;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use anyhow::Context as _;
use editor::{CompletionItem, CompletionKind};
use extensions::{
    Access, Extension, IconNames, IconTheme, NodeLimits, Program, Python, ServerRecipe, Snippet,
};
use gpui::{App, AppContext as _, Context, Entity, Global, SharedString, Task};
use plugins::{Package, Plugin};
use settings::Settings;
use text::Rope;
use ui::theme::{self, Theme};
use ui::{IconPack, IconTable};

use crate::language_servers::LanguageServers;

/// Most snippets offered at once.
const MAX_OFFERED: usize = 1000;
/// The setting that lets programs of extensions run. Off unless the user turns it on.
const RUN_PROGRAMS: &str = "extensions.runPrograms";
/// The ids of the extensions that run without limits.
const FULL_ACCESS: &str = "extensions.fullAccess";
/// The setting that lets those programs show web pages: on unless the user turns it off.
const WEB_PAGES: &str = "extensions.webPages";

/// What is installed, read from disk.
pub struct Loaded {
    installed: Vec<Installed>,
    /// `None` once they are published.
    themes: Option<Vec<Theme>>,
    snippets: SnippetIndex,
    /// The icon theme the settings name, if it is there.
    icons: Option<Arc<IconPack>>,
    servers: Vec<ExtensionServer>,
    programs: Programs,
    plugins: Vec<Plugin>,
    problems: Vec<String>,
}

/// What the settings say about programs of extensions.
#[derive(Clone, Debug, Default, PartialEq)]
struct Permitted {
    on: bool,
    no_pages: bool,
    /// Lower case.
    full: Vec<String>,
}

impl Permitted {
    fn read(settings: &Settings) -> Self {
        let full = settings.other.get(FULL_ACCESS).and_then(|v| v.as_array());
        Self {
            on: settings.other.get(RUN_PROGRAMS) == Some(&serde_json::Value::Bool(true)),
            no_pages: settings.other.get(WEB_PAGES) == Some(&serde_json::Value::Bool(false)),
            full: (full.into_iter().flatten())
                .filter_map(|id| Some(id.as_str()?.to_ascii_lowercase()))
                .collect(),
        }
    }

    fn access(&self, id: &str) -> Access {
        match self.full.iter().any(|full| full == id) {
            true => Access::Full,
            false => Access::Limited,
        }
    }
}

/// An extension whose program is kept here.
pub(crate) struct InstalledProgram {
    pub id: String,
    pub name: SharedString,
    pub version: String,
    pub access: Access,
    pub program: Program,
}

/// The programs of extensions, and whether they may run.
#[derive(Clone, Default)]
pub(crate) struct Programs {
    permitted: Permitted,
    pub list: Arc<[InstalledProgram]>,
    /// Node.js, if there is one that can limit what they do. Only looked for if they may
    /// run and there are any.
    pub node: Option<(PathBuf, NodeLimits)>,
}

impl Programs {
    /// Whether the user lets them run.
    pub fn on(&self) -> bool {
        self.permitted.on
    }

    /// Why they can't show web pages, if they can't.
    pub fn no_pages(&self) -> Option<&'static str> {
        if self.permitted.no_pages {
            return Some("they are turned off in the settings");
        }
        (!cfg!(windows)).then_some("they work on Windows only so far")
    }

    pub fn get(&self, id: &str) -> Option<&InstalledProgram> {
        self.list.iter().find(|p| p.id == id)
    }

    /// The extension's program, if it may run.
    pub fn running(&self, id: &str) -> Option<&InstalledProgram> {
        self.get(id).filter(|_| self.on())
    }
}

/// The commands of programs for the keymap, by the ids VS Code knows them by, so that a
/// `keybindings.json` from there fits. None can stand in for one of the editor's own.
fn key_commands(programs: &Programs) -> Vec<keymap::AddedCommand> {
    let mut seen = std::collections::HashSet::new();
    let running = programs.list.iter().filter(|_| programs.on());
    let commands = running.flat_map(|p| p.program.commands.iter().map(move |c| (p, c)));
    commands
        .filter(|(_, command)| {
            keymap::command_index(&command.id).is_none() && seen.insert(command.id.as_str())
        })
        .map(|(p, command)| {
            let key = p.program.keys.iter().find(|key| key.command == command.id);
            keymap::AddedCommand {
                id: command.id.clone(),
                title: command.title.clone(),
                key: key.map(|key| key.key.clone()),
                when: key.and_then(|key| key.when.clone()),
                action: "workspace::RunExtension",
                args: serde_json::json!({ "extension": p.id, "command": command.id }),
            }
        })
        .collect()
}

/// A language server that came with an extension, ready to be started.
#[derive(Clone)]
pub(crate) struct ExtensionServer {
    recipe: &'static ServerRecipe,
    folder: PathBuf,
    /// Node.js, if there is one that can limit what the server does.
    node: Option<(PathBuf, NodeLimits)>,
}

impl ExtensionServer {
    /// Shown in place of a program that is not installed.
    pub const NEEDS: &'static str = "Node.js 22.13 or later";

    /// The program and its arguments for the project at `root`. `interpreter` is the Python
    /// the settings name. May ask Python: call it off the UI thread.
    pub fn command(
        &self,
        root: &Path,
        interpreter: Option<&str>,
    ) -> Option<(PathBuf, Vec<String>)> {
        let (node, limits) = self.node.clone()?;
        let python = (self.recipe.python)
            .then(|| find_python(root, interpreter))
            .flatten();
        let args = (self.recipe).arguments(&self.folder, root, limits, python.as_ref());
        Some((node, args))
    }

    pub fn has_node(&self) -> bool {
        self.node.is_some()
    }

    pub fn options(&self) -> serde_json::Value {
        self.recipe.options(&self.folder)
    }
}

/// The Node.js on this computer, if it can limit what a server does. Waits for it to
/// answer: call it off the UI thread.
fn find_node() -> Option<(PathBuf, NodeLimits)> {
    let node = procs::find_program("node")?;
    let mut command = Command::new(&node);
    command.args(["-e", extensions::NODE_PROBE]);
    let limits = NodeLimits::parse(&answer_of(command)?)?;
    Some((node, limits))
}

/// The Python of the project at `root`: the one the settings name, else its virtual
/// environment's, else the one on PATH. Runs it, so only for a trusted folder.
fn find_python(root: &Path, interpreter: Option<&str>) -> Option<Python> {
    let in_folder = match cfg!(windows) {
        true => ["Scripts", "python.exe"],
        false => ["bin", "python"],
    };
    let named = interpreter.and_then(|name| {
        let path = root.join(name);
        // A name alone is looked for on PATH, not in the project.
        match Path::new(name).components().count() {
            1 => procs::find_program(name),
            _ => path.is_file().then_some(path),
        }
    });
    let own = [".venv", "venv"].iter().map(|folder| {
        let path = root.join(folder).join(in_folder[0]).join(in_folder[1]);
        path.is_file().then_some(path)
    });
    let shared = ["python3", "python"]
        .iter()
        .map(|name| procs::find_program(name));
    let mut candidates = std::iter::once(named).chain(own).chain(shared).flatten();
    candidates.find_map(|python| {
        let mut command = Command::new(&python);
        command.args(["-c", Python::PROBE]);
        // Not in the project: Python looks for modules where it is started.
        command.current_dir(python.parent()?);
        Python::parse(&answer_of(command)?)
    })
}

/// What `command` prints, if it ends well and soon.
fn answer_of(mut command: Command) -> Option<String> {
    const PATIENCE: Duration = Duration::from_secs(5);
    const LONGEST: u64 = 64 * 1024;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    procs::configure(&mut command);
    let mut child = command.spawn().ok()?;
    let out = child.stdout.take()?;
    // Read meanwhile: a full pipe would hold it up.
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        out.take(LONGEST).read_to_string(&mut text).ok()?;
        Some(text)
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait().ok()? {
            Some(status) => break status,
            None if started.elapsed() > PATIENCE => {
                child.kill().ok();
                child.wait().ok();
                return None;
            }
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    status.success().then(|| reader.join().ok()?).flatten()
}

/// An installed extension, as the Extensions view shows it.
pub(crate) struct Installed {
    pub id: String,
    pub name: SharedString,
    pub publisher: SharedString,
    pub version: SharedString,
    pub license: SharedString,
    pub description: SharedString,
    /// Names of its themes, as in [`theme::all_themes`].
    pub themes: Vec<SharedString>,
    /// Names of its icon themes, for `workbench.iconTheme`.
    pub icon_themes: Vec<SharedString>,
    pub snippets: usize,
    /// How its language server works here, if it has one we can run.
    pub server: Option<&'static ServerRecipe>,
    /// Whether it has a program ([`Programs`]).
    pub program: bool,
    pub left_out: Vec<SharedString>,
}

/// Snippets by VS Code's language id; the ones for every language under "".
type SnippetIndex = HashMap<String, Arc<Vec<Snippet>>>;

/// Reads the installed extensions and the user's snippets. Disk I/O: call it off the UI
/// thread (or before there is one, for a theme needed by the first frame).
pub fn load() -> Loaded {
    let (list, mut problems) = extensions::folder()
        .map(|folder| extensions::load(&folder))
        .unwrap_or_default();
    let mut themes = Vec::new();
    let mut installed = Vec::new();
    let mut servers = Vec::new();
    let mut programs = Vec::new();
    let settings = Settings::load().0;
    let permitted = Permitted::read(&settings);
    let mut index: HashMap<String, Vec<Snippet>> = HashMap::new();
    let mut add = |snippets: Vec<Snippet>| {
        for snippet in snippets {
            if snippet.languages.is_empty() {
                index.entry(String::new()).or_default().push(snippet);
                continue;
            }
            for language in &snippet.languages {
                index
                    .entry(language.clone())
                    .or_default()
                    .push(snippet.clone());
            }
        }
    };
    for extension in list {
        let Extension {
            id,
            name,
            publisher,
            version,
            description,
            license,
            themes: sources,
            snippets,
            icon_themes,
            server,
            program,
            left_out,
            ..
        } = extension;
        let has_program = program.is_some();
        if let Some(program) = program {
            programs.push(InstalledProgram {
                name: name.clone().into(),
                version: version.clone(),
                access: permitted.access(&id),
                id: id.clone(),
                program,
            });
        }
        let mut names = Vec::new();
        for source in sources {
            let converted = serde_json::to_string(&source)
                .map_err(anyhow::Error::from)
                .and_then(|json| Theme::from_json(&json));
            match converted {
                Ok(mut theme) => {
                    let taken = |name: &str| {
                        theme::builtin_themes().iter().any(|t| t.name == name)
                            || themes.iter().any(|t: &Theme| t.name == name)
                    };
                    // Themes are chosen by name, so each needs its own.
                    if taken(&theme.name) {
                        theme.name = format!("{} ({name})", theme.name);
                    }
                    if taken(&theme.name) {
                        theme.name = format!("{} ({id})", source.name);
                    }
                    if taken(&theme.name) {
                        continue;
                    }
                    names.push(theme.name.clone().into());
                    themes.push(theme);
                }
                Err(err) => {
                    problems.push(format!("Theme \"{}\" can't be used: {err:#}.", source.name))
                }
            }
        }
        let recipe = extensions::server_recipe(&id);
        if server
            && let Some(recipe) = recipe
            && let Some(folder) =
                (extensions::folder()).and_then(|folder| extensions::server_folder(&folder, &id))
        {
            servers.push(ExtensionServer {
                recipe,
                folder,
                node: None,
            });
        }
        // Chosen by name too.
        let icon_themes = icon_themes
            .into_iter()
            .map(|icons| {
                let taken = |name: &str| {
                    (installed.iter()).any(|e: &Installed| e.icon_themes.iter().any(|n| n == name))
                };
                match taken(&icons) {
                    true => format!("{icons} ({id})").into(),
                    false => icons.into(),
                }
            })
            .collect();
        installed.push(Installed {
            id,
            name: name.into(),
            publisher: publisher.into(),
            version: version.into(),
            license: license.into(),
            description: description.into(),
            themes: names,
            icon_themes,
            snippets: snippets.len(),
            server: server.then_some(recipe).flatten(),
            program: has_program,
            left_out: left_out.into_iter().map(Into::into).collect(),
        });
        add(snippets);
    }
    if let Some(folder) = extensions::user_snippets_folder() {
        let (snippets, wrong) = extensions::load_user_snippets(&folder);
        add(snippets);
        problems.extend(wrong);
    }
    let icons = settings.icon_theme.and_then(|name| {
        load_icons(&installed, &name)
            .map_err(|err| problems.push(format!("{err:#}.")))
            .ok()
    });
    // Only asked when something needs it.
    let run = permitted.on && !programs.is_empty();
    let node = (run || !servers.is_empty()).then(find_node).flatten();
    for server in &mut servers {
        server.node = node.clone();
    }
    let (plugins, wrong) = plugins::folder()
        .map(|folder| plugins::list(&folder))
        .unwrap_or_default();
    problems.extend(wrong);
    Loaded {
        servers,
        programs: Programs {
            permitted,
            list: programs.into(),
            node,
        },
        plugins,
        installed,
        icons,
        themes: Some(themes),
        snippets: index.into_iter().map(|(k, v)| (k, Arc::new(v))).collect(),
        problems,
    }
}

/// Reads the icon theme called `name`. Disk I/O.
fn load_icons(installed: &[Installed], name: &str) -> anyhow::Result<Arc<IconPack>> {
    let (id, index) = installed
        .iter()
        .find_map(|e| Some((&e.id, e.icon_themes.iter().position(|n| n == name)?)))
        .with_context(|| format!("The icon theme \"{name}\" is not installed"))?;
    let folder = extensions::folder().context("This system has no configuration folder")?;
    let theme = extensions::load_icons(&folder, id, index)
        .with_context(|| format!("The icon theme \"{name}\" can't be used"))?;
    let IconTheme {
        icons,
        names,
        light,
        ..
    } = theme;
    let (dark, light) = (icon_table(names), icon_table(light));
    Ok(Arc::new(IconPack::new(
        name.to_owned().into(),
        icons,
        dark,
        light,
    )))
}

/// The names as the file lists look them up. They know a file's extension, not VS Code's
/// language for it, so icons for a language go to its extensions.
fn icon_table(names: IconNames) -> IconTable {
    let IconNames {
        file,
        folder,
        folder_open,
        mut extensions,
        files,
        folders,
        folders_open,
        languages,
    } = names;
    for language in syntax::all_languages() {
        for extension in language.extensions {
            let id = match *extension {
                "tsx" => Some("typescriptreact"),
                "jsx" => Some("javascriptreact"),
                _ => lsp::registry::language_id(language.name),
            };
            // An icon for the extension itself is the more exact one.
            if let Some(icon) = id.and_then(|id| languages.get(id))
                && !extensions.contains_key(*extension)
            {
                extensions.insert((*extension).to_owned(), *icon);
            }
        }
    }
    IconTable {
        file,
        folder,
        folder_open,
        extensions,
        files,
        folders,
        folders_open,
    }
}

impl Loaded {
    /// Makes the themes available by name.
    pub fn publish_themes(&mut self) {
        if let Some(themes) = self.themes.take() {
            theme::set_installed(themes);
        }
    }
}

/// The installed extensions of this window.
pub(crate) struct Extensions {
    /// Shared, so a view can draw it while it holds the app's context.
    installed: Arc<[Installed]>,
    snippets: SnippetIndex,
    servers: Vec<ExtensionServer>,
    programs: Programs,
    plugins: Arc<[Plugin]>,
    /// Whether one of them has something for the status bar.
    status_items: bool,
    problems: Vec<String>,
    _load: Option<Task<()>>,
}

struct GlobalExtensions(Entity<Extensions>);
impl Global for GlobalExtensions {}

/// Creates the app-wide list, from `loaded` or by reading it in the background.
pub fn init(loaded: Option<Loaded>, cx: &mut App) {
    let entity = cx.new(|_| Extensions {
        installed: Arc::new([]),
        snippets: SnippetIndex::new(),
        servers: Vec::new(),
        programs: Programs::default(),
        plugins: Arc::new([]),
        status_items: false,
        problems: Vec::new(),
        _load: None,
    });
    entity.update(cx, |this, cx| match loaded {
        Some(loaded) => this.apply(loaded, cx),
        None => this.reload(cx),
    });
    cx.set_global(GlobalExtensions(entity));
}

impl Extensions {
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<GlobalExtensions>().map(|g| g.0.clone())
    }

    pub fn installed(&self) -> Arc<[Installed]> {
        self.installed.clone()
    }

    pub fn is_installed(&self, id: &str) -> bool {
        self.installed.iter().any(|e| e.id == id)
    }

    /// The language server called `id` in our list, if an extension brought it.
    pub fn server(&self, id: &str) -> Option<&ExtensionServer> {
        self.servers.iter().find(|s| s.recipe.server == id)
    }

    /// The programs of extensions.
    pub fn programs(&self) -> &Programs {
        &self.programs
    }

    /// Reads everything again if `settings` say something new about programs.
    pub fn follow_settings(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        if Permitted::read(settings) != self.programs.permitted {
            self.reload(cx);
        }
    }

    /// Lets programs of extensions run, or not any more.
    pub fn run_programs(&mut self, on: bool, cx: &mut Context<Self>) -> Task<anyhow::Result<()>> {
        self.change_settings(cx, move |settings| {
            match on {
                true => settings.other.insert(RUN_PROGRAMS.into(), true.into()),
                false => settings.other.remove(RUN_PROGRAMS),
            };
        })
    }

    /// Lets those programs show web pages, or not any more.
    pub fn show_web_pages(&mut self, on: bool, cx: &mut Context<Self>) -> Task<anyhow::Result<()>> {
        self.change_settings(cx, move |settings| {
            match on {
                true => settings.other.remove(WEB_PAGES),
                false => settings.other.insert(WEB_PAGES.into(), false.into()),
            };
        })
    }

    /// Takes the limits off the program of extension `id`, or puts them back.
    pub fn give_access(
        &mut self,
        id: String,
        access: Access,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<()>> {
        self.change_settings(cx, move |settings| set_access(settings, &id, access))
    }

    fn change_settings(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Settings) + Send + 'static,
    ) -> Task<anyhow::Result<()>> {
        cx.spawn(async move |this, cx| {
            let loaded = cx
                .background_spawn(async move {
                    Settings::update(change)?;
                    anyhow::Ok(load())
                })
                .await?;
            this.update(cx, |this, cx| this.apply(loaded, cx))
        })
    }

    /// Knurl's own plugins.
    pub fn plugins(&self) -> Arc<[Plugin]> {
        self.plugins.clone()
    }

    pub fn has_status_items(&self) -> bool {
        self.status_items
    }

    pub fn plugin(&self, id: &str) -> Option<&Plugin> {
        self.plugins.iter().find(|p| p.manifest.id == id)
    }

    /// Installs a plugin the user has agreed to. Gives its name.
    pub fn install_plugin(
        &mut self,
        package: Package,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<SharedString>> {
        self.change_plugins(cx, move |folder| {
            package.install(folder)?;
            Ok(package.manifest.name.into())
        })
    }

    pub fn remove_plugin(
        &mut self,
        id: String,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<()>> {
        self.change_plugins(cx, move |folder| plugins::remove(folder, &id))
    }

    fn change_plugins<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&Path) -> anyhow::Result<T> + Send + 'static,
    ) -> Task<anyhow::Result<T>> {
        cx.spawn(async move |this, cx| {
            let (done, loaded) = cx
                .background_spawn(async move {
                    let folder =
                        plugins::folder().context("this system has no configuration folder")?;
                    let done = change(&folder);
                    // Also after a failure: a helper of the old code must not go on.
                    plugins::forget();
                    anyhow::Ok((done?, load()))
                })
                .await?;
            this.update(cx, |this, cx| this.apply(loaded, cx))?;
            Ok(done)
        })
    }

    pub fn problems(&self) -> &[String] {
        &self.problems
    }

    /// Reads everything again.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self._load = Some(cx.spawn(async move |this, cx| {
            let loaded = cx.background_spawn(async { load() }).await;
            this.update(cx, |this, cx| this.apply(loaded, cx)).ok();
        }));
    }

    /// As [`Self::reload`], and gives what is wrong, if anything.
    pub fn reload_and_tell(&mut self, cx: &mut Context<Self>) -> Task<Option<String>> {
        cx.spawn(async move |this, cx| {
            let loaded = cx.background_spawn(async { load() }).await;
            this.update(cx, |this, cx| {
                this.apply(loaded, cx);
                this.problems.first().cloned()
            })
            .ok()
            .flatten()
        })
    }

    fn apply(&mut self, mut loaded: Loaded, cx: &mut Context<Self>) {
        loaded.publish_themes();
        // Follow a theme that was updated, and drop one that was removed.
        let active = theme::active();
        let next = theme::theme_by_name(&active.name)
            .or_else(|| theme::theme_by_name(theme::DEFAULT_THEME));
        if let Some(next) = next
            && !Arc::ptr_eq(&next, &active)
        {
            theme::set_active(next);
            cx.refresh_windows();
        }
        let named = |pack: &Option<Arc<IconPack>>| pack.as_ref().map(|p| p.name.clone());
        if named(&loaded.icons).is_some() || named(&ui::icon_pack()).is_some() {
            ui::set_icon_pack(loaded.icons);
            cx.refresh_windows();
        }
        self.installed = loaded.installed.into();
        self.snippets = loaded.snippets;
        self.servers = loaded.servers;
        self.programs = loaded.programs;
        let retry = !self.servers.is_empty();
        // They read this list, so not before this update is over.
        cx.defer(move |cx| {
            if let Some(servers) = LanguageServers::global(cx) {
                servers.update(cx, |servers, cx| {
                    if retry {
                        servers.retry_missing(cx);
                    }
                    servers.plan_hosts(cx);
                });
            }
        });
        self.plugins = loaded.plugins.into();
        self.status_items = self.plugins.iter().any(|p| !p.manifest.status.is_empty());
        self.problems = loaded.problems;
        self.publish_plugins(cx);
        cx.notify();
    }

    /// Gives the rest of the editor what plugins bring without running: languages and
    /// shortcuts. Whoever has documents open observes this list.
    fn publish_plugins(&mut self, cx: &mut Context<Self>) {
        let languages = crate::plugins::publish_languages(&self.plugins);
        let mut commands = crate::plugins::key_commands(&self.plugins);
        commands.extend(key_commands(&self.programs));
        let keys = keymap::set_added(commands, cx);
        crate::PLUGINS_KNOWN.store(true, Ordering::Relaxed);
        if !languages && !keys {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (user, settings) = cx
                .background_spawn(async move {
                    (
                        keys.then(keymap::read_user),
                        languages.then(|| Settings::load().0),
                    )
                })
                .await;
            this.update(cx, |this, cx| {
                if let Some(user) = user {
                    keymap::apply(user, cx);
                }
                // `files.associations` may name one of the languages.
                if let Some(settings) = settings {
                    this.problems.extend(crate::apply_associations(&settings));
                }
                cx.notify();
                cx.refresh_windows();
            })
            .ok();
        })
        .detach();
    }

    /// Converts and keeps the extension that `get` provides as a file in the folder it is
    /// given. Gives the extension's name.
    pub fn install(
        &mut self,
        get: impl FnOnce(&std::path::Path) -> anyhow::Result<PathBuf> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<SharedString>> {
        let programs = self.programs.on();
        cx.spawn(async move |this, cx| {
            let (folder, scratch, package, id) = cx
                .background_spawn(async move {
                    let folder =
                        extensions::folder().context("this system has no configuration folder")?;
                    let scratch = extensions::Scratch::new(&folder)?;
                    let package = get(scratch.path())?;
                    let id = extensions::id_of(&package)?;
                    anyhow::Ok((folder, scratch, package, id))
                })
                .await?;
            // Files of a program that runs may be in use.
            if let Ok(Some(stopped)) = this.update(cx, |this, cx| this.stop_program(&id, cx)) {
                stopped.await;
            }
            let (installed, loaded) = cx
                .background_spawn(async move {
                    let installed = extensions::install(&folder, &package, programs);
                    drop(scratch);
                    (installed, load())
                })
                .await;
            this.update(cx, |this, cx| this.apply(loaded, cx))?;
            Ok(installed?.name.into())
        })
    }

    /// Stops the host that runs the program of extension `id`, if one does. It is planned
    /// again when the list is.
    fn stop_program(&self, id: &str, cx: &mut Context<Self>) -> Option<Task<()>> {
        let access = self.programs.running(id)?.access;
        let servers = LanguageServers::global(cx)?;
        servers.update(cx, |servers, cx| servers.stop_host(access, cx))
    }

    /// Shows the icons of an extension's icon theme, or our own for `None`.
    pub fn use_icons(
        &mut self,
        name: Option<String>,
        cx: &mut Context<Self>,
    ) -> Task<anyhow::Result<()>> {
        let installed = self.installed.clone();
        cx.spawn(async move |this, cx| {
            let pack = match name {
                Some(name) => Some(
                    cx.background_spawn(async move { load_icons(&installed, &name) })
                        .await?,
                ),
                None => None,
            };
            this.update(cx, |_, cx| {
                ui::set_icon_pack(pack);
                cx.refresh_windows();
                cx.notify();
            })
        })
    }

    pub fn uninstall(&mut self, id: String, cx: &mut Context<Self>) -> Task<anyhow::Result<()>> {
        let removed = self.installed.iter().find(|e| e.id == id);
        let (themes, icons) = removed
            .map(|e| (e.themes.clone(), e.icon_themes.clone()))
            .unwrap_or_default();
        if let Some(recipe) = removed.and_then(|e| e.server)
            && let Some(servers) = LanguageServers::global(cx)
        {
            servers.update(cx, |servers, cx| servers.stop_extension(recipe.server, cx));
        }
        let stopped = self.stop_program(&id, cx);
        cx.spawn(async move |this, cx| {
            if let Some(stopped) = stopped {
                stopped.await;
            }
            let removed: anyhow::Result<()> = cx
                .background_spawn(async move {
                    if let Some(folder) = extensions::folder() {
                        crate::extension_secrets::forget(&folder, &id)?;
                        extensions::remove(&folder, &id)?;
                    }
                    // The settings must not go on naming what is gone.
                    let gone = |list: &[SharedString], name: &Option<String>| {
                        (name.as_ref()).is_some_and(|name| list.iter().any(|n| n == name))
                    };
                    let settings = Settings::load().0;
                    // Another extension of this name must not find the way open.
                    let full = Permitted::read(&settings).access(&id) == Access::Full;
                    if full
                        || gone(&themes, &settings.color_theme)
                        || gone(&icons, &settings.icon_theme)
                    {
                        Settings::update(|s| {
                            set_access(s, &id, Access::Limited);
                            if gone(&themes, &s.color_theme) {
                                s.color_theme = None;
                            }
                            if gone(&icons, &s.icon_theme) {
                                s.icon_theme = None;
                            }
                        })?;
                    }
                    Ok(())
                })
                .await;
            // Also after a failure: what was stopped for it has to start again.
            let loaded = cx.background_spawn(async { load() }).await;
            this.update(cx, |this, cx| this.apply(loaded, cx))?;
            removed
        })
    }

    /// The snippets for a language (VS Code's id), the ones for every language last.
    pub fn snippets(&self, language: Option<&str>) -> Vec<Arc<Vec<Snippet>>> {
        (language.into_iter().chain([""]))
            .filter_map(|language| self.snippets.get(language).cloned())
            .collect()
    }
}

/// Adds extension `id` to the ones without limits, or takes it out.
fn set_access(settings: &mut Settings, id: &str, access: Access) {
    let mut full = Permitted::read(settings).full;
    let before = full.len();
    full.retain(|one| one != id);
    match access {
        Access::Full => full.push(id.to_owned()),
        Access::Limited if full.len() == before => return,
        Access::Limited => {}
    }
    match full.is_empty() {
        true => settings.other.remove(FULL_ACCESS),
        false => settings.other.insert(FULL_ACCESS.into(), full.into()),
    };
}

/// The snippets that may complete the word from `word` to `offset`.
pub(crate) fn completions(
    snippets: &[Arc<Vec<Snippet>>],
    rope: &Rope,
    word: usize,
    offset: usize,
) -> Vec<CompletionItem> {
    let typed = rope.get_slice(word..offset).and_then(|s| s.chars().next());
    let mut items = Vec::new();
    for snippet in snippets.iter().flat_map(|list| list.iter()) {
        for prefix in &snippet.prefixes {
            if items.len() == MAX_OFFERED {
                return items;
            }
            let mut chars = prefix.chars();
            let in_word = prefix.chars().all(|c| c.is_alphanumeric() || c == '_');
            let replace = if in_word {
                let fits = match (typed, chars.next()) {
                    // The rest is matched as it is typed.
                    (Some(typed), Some(first)) => typed.to_lowercase().eq(first.to_lowercase()),
                    (None, _) => true,
                    _ => false,
                };
                if !fits {
                    continue;
                }
                word..offset
            } else {
                // Such as "!" or "for-of": only once all of it is there.
                let len = prefix.chars().count();
                let Some(start) = offset.checked_sub(len) else {
                    continue;
                };
                if start > word || !rope.slice(start..offset).chars().eq(prefix.chars()) {
                    continue;
                }
                start..offset
            };
            items.push(CompletionItem {
                label: prefix.clone().into(),
                detail: Some(snippet.description.clone().into()),
                kind: CompletionKind::Snippet,
                filter: prefix.clone().into(),
                // After equally good answers of a language server.
                sort: format!("~{prefix}").into(),
                replace,
                text: snippet.body.clone(),
                snippet: true,
                additional: Vec::new(),
                deprecated: false,
                preselect: false,
            });
        }
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snippet(prefix: &str) -> Snippet {
        Snippet {
            languages: Vec::new(),
            prefixes: vec![prefix.into()],
            body: "x$1".into(),
            description: String::new(),
        }
    }

    #[test]
    fn programs_run_and_get_access_only_if_the_settings_say_so() {
        let mut settings = Settings::default();
        assert_eq!(Permitted::read(&settings), Permitted::default());
        // Only a plain `true` turns them on.
        settings.other.insert(RUN_PROGRAMS.into(), "true".into());
        assert!(!Permitted::read(&settings).on);
        settings.other.insert(RUN_PROGRAMS.into(), true.into());
        settings.other.insert(WEB_PAGES.into(), false.into());
        assert!(Permitted::read(&settings).no_pages);
        settings.other.remove(WEB_PAGES);

        set_access(&mut settings, "one.a", Access::Full);
        set_access(&mut settings, "one.b", Access::Full);
        set_access(&mut settings, "one.a", Access::Full);
        let permitted = Permitted::read(&settings);
        assert!(permitted.on);
        assert_eq!(permitted.full, ["one.b", "one.a"]);
        assert_eq!(permitted.access("one.a"), Access::Full);
        assert_eq!(permitted.access("one.ab"), Access::Limited);

        set_access(&mut settings, "one.a", Access::Limited);
        set_access(&mut settings, "one.b", Access::Limited);
        assert!(!settings.other.contains_key(FULL_ACCESS));
    }

    fn program(id: &str, commands: &[&str]) -> InstalledProgram {
        InstalledProgram {
            id: id.into(),
            name: id.to_owned().into(),
            version: "1".into(),
            access: Access::Limited,
            program: Program {
                commands: (commands.iter())
                    .map(|id| extensions::programs::ProgramCommand {
                        id: (*id).into(),
                        title: (*id).into(),
                    })
                    .collect(),
                ..Program::default()
            },
        }
    }

    #[test]
    fn commands_of_programs_never_replace_others() {
        let own = keymap::COMMANDS[0].id;
        let mut programs = Programs {
            list: Arc::new([
                program("one.a", &["a.run", own]),
                program("one.b", &["a.run", "b.run"]),
            ]),
            ..Programs::default()
        };
        assert!(key_commands(&programs).is_empty());
        programs.permitted.on = true;
        let commands = key_commands(&programs);
        let ids: Vec<_> = commands.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["a.run", "b.run"]);
        assert_eq!(commands[0].args["extension"], "one.a");
    }

    #[test]
    fn snippets_are_offered_for_what_was_typed() {
        let list = [Arc::new(vec![
            snippet("for"),
            snippet("Fn"),
            snippet("log"),
            snippet("!"),
            snippet("for-of"),
        ])];
        let offered = |text: &str, word: usize| -> Vec<(String, std::ops::Range<usize>)> {
            let rope = Rope::from_str(text);
            completions(&list, &rope, word, rope.len_chars())
                .into_iter()
                .map(|i| (i.label.to_string(), i.replace))
                .collect()
        };
        assert_eq!(
            offered("  f", 2),
            [("for".to_string(), 2..3), ("Fn".to_string(), 2..3)]
        );
        assert_eq!(offered("!", 1).last().unwrap(), &("!".to_string(), 0..1));
        assert_eq!(offered("for-of", 4), [("for-of".to_string(), 0..6)]);
        assert_eq!(offered("", 0).len(), 3);
    }
}
