//! The Extensions view in the sidebar: what is installed, and what a search on Open VSX
//! found. A row is short; everything there is to know about an extension is on its page
//! ([`crate::extension_page`]), which a click opens.
//!
//! Nothing is sent anywhere until the user searches or installs.

use std::path::PathBuf;
use std::sync::Arc;

use editor::{Editor, EditorEvent};
use extensions::Access;
use extensions::open_vsx::{self, Found};
use gpui::{
    AnyElement, App, ClickEvent, Context, Div, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, KeyDownEvent, ListAlignment, ListOffset, ListState, MouseButton, MouseDownEvent,
    PathPromptOptions, Pixels, Point, PromptLevel, RenderImage, SharedString, Stateful,
    Subscription, Task, Window, anchored, deferred, div, img, list, prelude::*, px, svg,
};
use plugins::Plugin;
use ui::theme::{self, scaled};
use ui::{Icon, Row as _};

use crate::RunSearch;
use crate::consent;
use crate::extension_pictures::{PictureOf, Pictures};
use crate::extensions::{ExtensionServer, Extensions, Installed};
use crate::language_servers::LanguageServers;
use crate::search_view::input_box;

pub(crate) enum ExtensionsViewEvent {
    /// Show the page of an extension or plugin.
    Open(Subject),
    /// The user chose this theme.
    UseTheme(SharedString),
    /// The user chose these file icons, or our own.
    UseIcons(Option<SharedString>),
    /// What the user looked for is in the agent panel.
    ShowAgents,
}

/// What a page is about.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Subject {
    Extension {
        id: String,
        name: SharedString,
        /// What the registry said, if it was found there.
        found: Option<Box<Found>>,
    },
    Plugin {
        id: String,
        name: SharedString,
    },
}

/// What the registry was asked for.
enum Listing {
    None,
    Searching,
    Found(Vec<Found>),
    Failed(SharedString),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Section {
    Results,
    Installed,
    Plugins,
}

impl Section {
    fn title(self) -> &'static str {
        match self {
            Section::Results => "Open VSX",
            Section::Installed => "Installed",
            Section::Plugins => "Plugins",
        }
    }
}

/// A row of the list. The numbers are places in the lists of the store and the results.
#[derive(Clone, Debug, PartialEq)]
enum Row {
    Section(Section, usize),
    Found(usize),
    Extension(usize),
    Plugin(usize),
    /// Words where there is nothing to list, or about something that is wrong.
    Says(SharedString),
    /// What works here, for someone who has no extensions yet.
    Welcome,
}

/// What a row with a picture shows.
struct Item {
    picture: Option<Arc<RenderImage>>,
    name: SharedString,
    /// After the name.
    aside: Option<AnyElement>,
    about: SharedString,
    publisher: SharedString,
    /// After the publisher.
    end: AnyElement,
}

struct Menu {
    position: Point<Pixels>,
    of: MenuOf,
}

enum MenuOf {
    View,
    /// The one at this place in the store's list.
    Extension(usize),
    Plugin(usize),
}

/// What an entry of a menu does.
#[derive(Clone)]
enum Act {
    Browse(&'static str, &'static str),
    InstallFile,
    InstallPlugin,
    RunPrograms(bool),
    ShowWebPages(bool),
    Open(Subject),
    Access(String, SharedString, Access),
    Uninstall(String),
    RemovePlugin(String),
}

pub(crate) struct ExtensionsView {
    focus_handle: FocusHandle,
    store: Entity<Extensions>,
    pictures: Entity<Pictures>,
    query: Entity<Editor>,
    listing: Listing,
    /// The words the results are for; empty for the popular ones of a category.
    asked: String,
    rows: Vec<Row>,
    list: ListState,
    /// The size of text the rows were measured with.
    measured: Pixels,
    selected: Option<usize>,
    /// Whether a [`Section`] is closed.
    folded: [bool; 3],
    menu: Option<Menu>,
    /// The ids being installed or removed.
    busy: Vec<String>,
    /// What came of the last installation: the extension's id or file, and the words.
    outcome: Option<(String, SharedString)>,
    _search: Option<Task<()>>,
    _changed: [Subscription; 4],
}

/// What the switch for programs is called in `busy` and `outcome`.
const PROGRAMS: &str = "programs";
const ROW_HEIGHT: f32 = 72.;
const HEADER_HEIGHT: f32 = 24.;
/// Problems listed; more say nothing new.
const MAX_PROBLEMS: usize = 20;

/// What of extensions works here, in general.
pub(crate) const WHAT_WORKS: &str = "Color themes, file icons and snippets of VS Code extensions \
    work here, and the language servers of ESLint, Tailwind CSS, YAML and BasedPyright. Others \
    are programs, which run only if you turn that on.";

impl EventEmitter<ExtensionsViewEvent> for ExtensionsView {}

impl Focusable for ExtensionsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl ExtensionsView {
    pub fn new(store: Entity<Extensions>, cx: &mut Context<Self>) -> Self {
        let query = cx.new(Editor::single_line);
        let pictures = cx.new(|_| Pictures::default());
        let changed = [
            cx.observe(&store, |this, _, cx| this.rebuild(cx)),
            // What extensions could not do is learned while they run.
            match LanguageServers::global(cx) {
                Some(servers) => cx.observe(&servers, |_, _, cx| cx.notify()),
                None => Subscription::new(|| {}),
            },
            cx.observe(&pictures, |_, _, cx| cx.notify()),
            cx.subscribe(&query, |this, query, event, cx| {
                if matches!(event, EditorEvent::Edited) {
                    // Emptied by hand: the results were for words that are gone.
                    let empty = query.read(cx).rope().len_chars() == 0;
                    match empty && !this.asked.is_empty() {
                        true => this.close_results(cx),
                        false => this.rebuild(cx),
                    }
                }
            }),
        ];
        let mut this = Self {
            focus_handle: cx.focus_handle(),
            store,
            pictures,
            query,
            listing: Listing::None,
            asked: String::new(),
            rows: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(200.)),
            measured: px(0.),
            selected: None,
            folded: [false; 3],
            menu: None,
            busy: Vec::new(),
            outcome: None,
            _search: None,
            _changed: changed,
        };
        this.rebuild(cx);
        this
    }

    pub fn store(&self) -> &Entity<Extensions> {
        &self.store
    }

    pub fn pictures(&self) -> &Entity<Pictures> {
        &self.pictures
    }

    /// Whether `id` ([`plugin_key`] for a plugin) is being installed, changed or removed.
    pub fn is_busy(&self, id: &str) -> bool {
        self.busy.iter().any(|busy| busy == id)
    }

    /// What came of the last thing done with `id`.
    pub fn outcome_of(&self, id: &str) -> Option<SharedString> {
        let (of, words) = self.outcome.as_ref()?;
        (of == id).then(|| words.clone())
    }

    pub fn close_menu(&mut self, cx: &mut Context<Self>) {
        if self.menu.take().is_some() {
            cx.notify();
        }
    }

    pub fn menu_is_open(&self) -> bool {
        self.menu.is_some()
    }

    /// Works out the rows again. The place in the list stays if it can.
    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let typed = self.query.read(cx).text().to_lowercase();
        let store = self.store.read(cx);
        let mut rows = Vec::new();
        let mut section = |section: Section, items: Vec<Row>| {
            let words = |r: &&Row| matches!(r, Row::Says(_) | Row::Welcome);
            let count = items.len() - items.iter().filter(words).count();
            rows.push(Row::Section(section, count));
            if !self.folded[section as usize] {
                rows.extend(items);
            }
        };
        match &self.listing {
            Listing::None => {}
            Listing::Searching => section(Section::Results, vec![Row::Says("Searching…".into())]),
            Listing::Failed(words) => section(Section::Results, vec![Row::Says(words.clone())]),
            Listing::Found(found) if found.is_empty() => section(
                Section::Results,
                vec![Row::Says("Nothing found on Open VSX.".into())],
            ),
            Listing::Found(found) => {
                section(Section::Results, (0..found.len()).map(Row::Found).collect())
            }
        }
        let (installed, plugins) = (store.installed(), store.plugins());
        let mut shown: Vec<Row> = (installed.iter().enumerate())
            .filter(|(_, e)| matches(&typed, &[&e.name, &e.id, &e.description]))
            .map(|(i, _)| Row::Extension(i))
            .collect();
        if shown.is_empty() && !installed.is_empty() {
            shown.push(Row::Says("None of them matches.".into()));
        }
        let problems = store.problems().iter().take(MAX_PROBLEMS);
        shown.extend(problems.map(|p| Row::Says(p.clone().into())));
        let nothing = installed.is_empty() && plugins.is_empty();
        if nothing && matches!(self.listing, Listing::None) {
            shown.push(Row::Welcome);
        } else if installed.is_empty() {
            shown.push(Row::Says("No extensions installed.".into()));
        }
        section(Section::Installed, shown);
        let shown: Vec<Row> = (plugins.iter().enumerate())
            .filter(|(_, p)| {
                let m = &p.manifest;
                matches(&typed, &[&m.name, &m.id, &m.description])
            })
            .map(|(i, _)| Row::Plugin(i))
            .collect();
        if !plugins.is_empty() {
            section(Section::Plugins, shown);
        }
        // The lists they point into may be others now.
        self.menu = None;
        if rows != self.rows {
            // What was selected stays so, wherever it went.
            let selected = self.selected.and_then(|at| self.rows.get(at));
            self.selected = selected.and_then(|row| rows.iter().position(|r| r == row));
            self.rows = rows;
            let top = self.list.logical_scroll_top();
            self.list.reset(self.rows.len());
            if top.item_ix < self.rows.len() {
                self.list.scroll_to(top);
            }
        }
        cx.notify();
    }

    /// Focuses the search box.
    pub fn focus_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.query.read(cx).focus_handle.clone(), cx);
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let query = self.query.read(cx).text();
        self.search_for(&query, None, cx);
    }

    fn search_for(&mut self, query: &str, category: Option<&'static str>, cx: &mut Context<Self>) {
        let query = query.trim().to_owned();
        self.outcome = None;
        if query.is_empty() && category.is_none() {
            return self.close_results(cx);
        }
        self.asked = query.clone();
        self.listing = Listing::Searching;
        self.pictures.update(cx, |p, cx| p.forget_found(cx));
        self.folded[Section::Results as usize] = false;
        self._search = Some(cx.spawn(async move |this, cx| {
            let found = cx
                .background_spawn(async move { open_vsx::search(&query, category) })
                .await;
            this.update(cx, |this, cx| {
                this.listing = match found {
                    Ok(found) => Listing::Found(found),
                    Err(err) => Listing::Failed(format!("{err:#}.").into()),
                };
                this.rebuild(cx);
            })
            .ok();
        }));
        self.rebuild(cx);
        self.list.scroll_to(ListOffset::default());
    }

    /// Lists the popular ones of a category, whatever the search box says.
    fn browse(&mut self, category: &'static str, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |q, cx| q.set_text("", window, cx));
        self.search_for("", Some(category), cx);
    }

    /// Back to what is installed only.
    fn close_results(&mut self, cx: &mut Context<Self>) {
        self._search = None;
        self.asked.clear();
        self.listing = Listing::None;
        self.pictures.update(cx, |p, cx| p.forget_found(cx));
        self.rebuild(cx);
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |q, cx| q.set_text("", window, cx));
        self.close_results(cx);
    }

    pub fn install_found(&mut self, found: &Found, cx: &mut Context<Self>) {
        let (publisher, name) = (found.publisher.clone(), found.name.clone());
        let get = move |folder: &std::path::Path| {
            let to = folder.join("package.vsix");
            open_vsx::download(&publisher, &name, &to)?;
            Ok(to)
        };
        self.install(found.id(), Some(found.display_name.clone()), get, cx);
    }

    fn install_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Install".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| {
                this.install("file".into(), None, move |_| Ok(path), cx)
            })
            .ok();
        })
        .detach();
    }

    fn install(
        &mut self,
        id: String,
        name: Option<String>,
        get: impl FnOnce(&std::path::Path) -> anyhow::Result<PathBuf> + Send + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy.contains(&id) {
            return;
        }
        self.outcome = None;
        self.busy.push(id.clone());
        let task = self.store.update(cx, |store, cx| store.install(get, cx));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                let words = match result {
                    Ok(name) => format!("{name} is installed."),
                    Err(err) => match name {
                        Some(name) => format!("{name} is not installed: {err:#}."),
                        None => format!("Not installed: {err:#}."),
                    },
                };
                this.pictures.update(cx, |p, cx| p.forget_installed(cx));
                this.finished(id, Some(words), cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn uninstall(&mut self, id: String, cx: &mut Context<Self>) {
        if self.busy.contains(&id) {
            return;
        }
        self.outcome = None;
        self.busy.push(id.clone());
        let task = (self.store).update(cx, |store, cx| store.uninstall(id.clone(), cx));
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                let words = result.err().map(|err| format!("Not removed: {err:#}."));
                this.finished(id, words, cx);
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Asks for the folder of a plugin, shows what it brings and may do, and installs it if
    /// the user agrees.
    fn install_plugin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose Plugin".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let Some(folder) = paths.into_iter().next() else {
                return;
            };
            this.update_in(cx, |this, window, cx| {
                this.install_plugin_from(folder, window, cx)
            })
            .ok();
        })
        .detach();
    }

    fn install_plugin_from(
        &mut self,
        folder: PathBuf,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        const ID: &str = "file";
        if self.busy.iter().any(|b| b == ID) {
            return;
        }
        self.outcome = None;
        self.busy.push(ID.into());
        let executor = cx.background_executor().clone();
        let read = cx.background_spawn(crate::plugins::read_package(executor, folder));
        cx.spawn_in(window, async move |this, cx| {
            let words = match read.await {
                Err(problem) => Some(format!("Not installed: {problem}.")),
                Ok(package) => {
                    let question = format!(
                        "Install the plugin {} {}?",
                        package.manifest.name, package.manifest.version
                    );
                    let detail = this
                        .update(cx, |this, cx| {
                            let installed = this.store.read(cx).plugin(&package.manifest.id);
                            crate::plugins::describe(&package.manifest, installed)
                        })
                        .unwrap_or_default();
                    let answer = cx.update(|window, cx| {
                        consent::ask(
                            PromptLevel::Info,
                            &question,
                            &detail,
                            "Install",
                            "Cancel",
                            window,
                            cx,
                        )
                    });
                    let agreed = match answer {
                        Ok(answer) => answer.await,
                        Err(_) => false,
                    };
                    match agreed {
                        true => {
                            let task = this.update(cx, |this, cx| {
                                (this.store)
                                    .update(cx, |store, cx| store.install_plugin(package, cx))
                            });
                            let Ok(task) = task else { return };
                            Some(match task.await {
                                Ok(name) => format!(
                                    "{name} is installed. Its commands are in the command palette."
                                ),
                                Err(err) => format!("Not installed: {err:#}."),
                            })
                        }
                        false => None,
                    }
                }
            };
            this.update(cx, |this, cx| this.finished(ID.into(), words, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    pub fn remove_plugin(&mut self, id: String, cx: &mut Context<Self>) {
        let key = plugin_key(&id);
        if self.busy.contains(&key) {
            return;
        }
        self.outcome = None;
        self.busy.push(key.clone());
        let task = (self.store).update(cx, |store, cx| store.remove_plugin(id, cx));
        cx.spawn(async move |this, cx| {
            let words = (task.await.err()).map(|err| format!("Not removed: {err:#}."));
            this.update(cx, |this, cx| this.finished(key, words, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    /// Turns programs of extensions on, after saying what that means, or off.
    fn run_programs(&mut self, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        const DETAIL: &str = "Extensions with a program of their own, such as linters, \
            formatters and language tools, can then be installed and run in the folders you \
            trust.\n\n\
            They run in Node.js, which has to be installed and takes about 80 MB of memory or \
            more, only while an extension is needed. They can read their own files and the \
            open folder, but not the rest of the computer, write only their own data, start \
            no programs and, with newer versions of Node.js, not use the network. An extension \
            that needs more says so here, and you decide.\n\n\
            Some show web pages, such as chat panels (on Windows only so far). Windows's own \
            web view, a part of Microsoft Edge, draws them, and it runs only while one is open. \
            The pages can't use the network, but the web view itself reports to Microsoft how it \
            runs, as Windows is set up to. You can turn pages off in this view's menu.\n\n\
            These limits hold back mistakes and simple attacks. They are not a wall against a \
            program made to break out, so install extensions from people you trust.";
        if !on {
            return self.change(PROGRAMS.into(), cx, |store, cx| {
                store.run_programs(false, cx)
            });
        }
        let answer = consent::ask(
            PromptLevel::Info,
            "Run Programs of Extensions?",
            DETAIL,
            "Turn On",
            "Cancel",
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await {
                this.update(cx, |this, cx| {
                    this.change(PROGRAMS.into(), cx, |store, cx| {
                        store.run_programs(true, cx)
                    })
                })
                .ok();
            }
        })
        .detach();
    }

    /// Asks before an extension gets full access; taking it back needs no question.
    pub fn give_access(
        &mut self,
        id: String,
        name: SharedString,
        access: Access,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let give = move |this: &mut Self, cx: &mut Context<Self>| {
            let of = id.clone();
            this.change(id, cx, move |store, cx| store.give_access(of, access, cx));
        };
        if access == Access::Limited {
            return give(self, cx);
        }
        let question = format!("Give {name} full access?");
        let detail = "It can then do everything your own programs can: read and change all your \
            files, start programs and use the network, also in its web pages. Do this only if \
            you trust who made it.";
        let answer = consent::ask(
            PromptLevel::Warning,
            &question,
            detail,
            "Give Full Access",
            "Cancel",
            window,
            cx,
        );
        cx.spawn(async move |this, cx| {
            if answer.await {
                this.update(cx, give).ok();
            }
        })
        .detach();
    }

    /// Changes something of `id` in the settings; what goes wrong is said there.
    fn change(
        &mut self,
        id: String,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Extensions, &mut Context<Extensions>) -> Task<anyhow::Result<()>>,
    ) {
        if self.busy.contains(&id) {
            return;
        }
        self.outcome = None;
        self.busy.push(id.clone());
        let task = self.store.update(cx, change);
        cx.spawn(async move |this, cx| {
            let words = (task.await.err()).map(|err| format!("Not changed: {err:#}."));
            this.update(cx, |this, cx| this.finished(id, words, cx))
                .ok();
        })
        .detach();
        cx.notify();
    }

    fn finished(&mut self, id: String, words: Option<String>, cx: &mut Context<Self>) {
        self.busy.retain(|b| *b != id);
        self.outcome = words.map(|words| (id, words.into()));
        cx.notify();
    }

    // ---------------------------------------------------------------- menu

    /// The menu of the whole view, for the button in its title.
    pub fn open_main_menu(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let of = MenuOf::View;
        self.menu = Some(Menu { position, of });
        cx.notify();
    }

    fn open_row_menu(&mut self, row: usize, position: Point<Pixels>, cx: &mut Context<Self>) {
        let of = match self.rows.get(row) {
            Some(Row::Extension(i)) => MenuOf::Extension(*i),
            Some(Row::Plugin(i)) => MenuOf::Plugin(*i),
            _ => return,
        };
        self.selected = Some(row);
        self.menu = Some(Menu { position, of });
        cx.notify();
    }

    /// The entries of the menu, in groups. A tick says that a switch is on.
    fn menu_groups(&self, of: &MenuOf, cx: &App) -> Vec<Vec<(SharedString, bool, Act)>> {
        let store = self.store.read(cx);
        let on = store.programs().on();
        match of {
            MenuOf::View => vec![
                vec![
                    (
                        "Popular Color Themes".into(),
                        false,
                        Act::Browse("", "Themes"),
                    ),
                    (
                        "Popular File Icon Themes".into(),
                        false,
                        Act::Browse("icon theme", "Themes"),
                    ),
                    (
                        "Popular Snippets".into(),
                        false,
                        Act::Browse("", "Snippets"),
                    ),
                ],
                vec![
                    ("Install from VSIX…".into(), false, Act::InstallFile),
                    (
                        "Install Plugin from Folder…".into(),
                        false,
                        Act::InstallPlugin,
                    ),
                ],
                {
                    let pages = store.programs().no_pages().is_none();
                    let mut group = vec![(
                        "Run Programs of Extensions".into(),
                        on,
                        Act::RunPrograms(!on),
                    )];
                    // Elsewhere there is nothing to choose yet.
                    if on && cfg!(windows) {
                        group.push((
                            "Show Web Pages of Extensions".into(),
                            pages,
                            Act::ShowWebPages(!pages),
                        ));
                    }
                    group
                },
            ],
            MenuOf::Extension(i) => {
                let installed = store.installed();
                let Some(extension) = installed.get(*i) else {
                    return Vec::new();
                };
                let id = extension.id.clone();
                let mut groups = vec![vec![(
                    "Show Details".into(),
                    false,
                    Act::Open(subject_of(extension)),
                )]];
                if let Some(program) = store.programs().running(&id) {
                    let (label, next) = access_change(program.access);
                    let name = extension.name.clone();
                    groups.push(vec![(
                        label.into(),
                        false,
                        Act::Access(id.clone(), name, next),
                    )]);
                }
                groups.push(vec![("Uninstall".into(), false, Act::Uninstall(id))]);
                groups
            }
            MenuOf::Plugin(i) => {
                let plugins = store.plugins();
                let Some(plugin) = plugins.get(*i) else {
                    return Vec::new();
                };
                let open = Act::Open(subject_of_plugin(plugin));
                let remove = Act::RemovePlugin(plugin.manifest.id.clone());
                vec![
                    vec![("Show Details".into(), false, open)],
                    vec![("Uninstall".into(), false, remove)],
                ]
            }
        }
    }

    fn act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        self.menu = None;
        match act {
            Act::Browse("", category) => self.browse(category, window, cx),
            Act::Browse(words, category) => self.search_for(words, Some(category), cx),
            Act::InstallFile => self.install_file(window, cx),
            Act::InstallPlugin => self.install_plugin(window, cx),
            Act::RunPrograms(on) => self.run_programs(on, window, cx),
            Act::ShowWebPages(on) => self.change(PROGRAMS.into(), cx, move |store, cx| {
                store.show_web_pages(on, cx)
            }),
            Act::Open(subject) => cx.emit(ExtensionsViewEvent::Open(subject)),
            Act::Access(id, name, access) => self.give_access(id, name, access, window, cx),
            Act::Uninstall(id) => self.uninstall(id, cx),
            Act::RemovePlugin(id) => self.remove_plugin(id, cx),
        }
        cx.notify();
    }

    fn render_menu(&self, menu: &Menu, cx: &mut Context<Self>) -> Div {
        let groups = self.menu_groups(&menu.of, cx);
        let mut number = 0_usize;
        let mut panel = ui::menu()
            .min_w(scaled(210.))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.menu = None;
                cx.notify();
            }));
        for (at, group) in groups.into_iter().enumerate() {
            if at > 0 {
                panel = panel.child(ui::menu_separator());
            }
            for (label, ticked, act) in group {
                number += 1;
                let tick = div().w(scaled(16.)).flex_none().when(ticked, |d| {
                    d.child(small_icon(Icon::Check, theme::menu_foreground().into()))
                });
                let item = div()
                    .id(("extensions-menu", number))
                    .pl_1()
                    .pr_3()
                    .h(scaled(24.))
                    .flex()
                    .items_center()
                    .gap_1()
                    .rounded_sm()
                    .cursor_pointer()
                    .hover(|d| d.bg(theme::menu_selection()))
                    .child(tick)
                    .child(label)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.act(act.clone(), window, cx)
                    }));
                panel = panel.child(item);
            }
        }
        panel
    }

    // ---------------------------------------------------------------- keyboard

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let k = &event.keystroke;
        if k.modifiers.control || k.modifiers.alt || k.modifiers.platform || k.modifiers.shift {
            return;
        }
        if k.key == "escape" {
            match self.menu.take() {
                Some(_) => cx.notify(),
                None => self.focus_query(window, cx),
            }
            return cx.stop_propagation();
        }
        let typing = self.query.read(cx).focus_handle.is_focused(window);
        if k.key == "down" && typing {
            self.enter_list(window, cx);
            return cx.stop_propagation();
        }
        // Not while something is typed.
        if !self.focus_handle.is_focused(window) || self.rows.is_empty() {
            return;
        }
        let last = self.rows.len() - 1;
        const PAGE: usize = 8;
        let target = match (k.key.as_str(), self.selected) {
            ("down", None) | ("home", _) => 0,
            ("up", None) | ("end", _) => last,
            ("down", Some(s)) => (s + 1).min(last),
            // Above the first row is the search box.
            ("up", Some(0)) => {
                self.focus_query(window, cx);
                return cx.stop_propagation();
            }
            ("up", Some(s)) => s - 1,
            ("pagedown", s) => (s.unwrap_or(0) + PAGE).min(last),
            ("pageup", s) => s.unwrap_or(0).saturating_sub(PAGE),
            ("enter" | "space", Some(s)) => {
                self.activate(s, cx);
                return cx.stop_propagation();
            }
            ("left" | "right", Some(s)) => {
                if let Some(Row::Section(section, _)) = self.rows.get(s)
                    && self.folded[*section as usize] == (k.key == "right")
                {
                    self.toggle(*section, cx);
                }
                return cx.stop_propagation();
            }
            _ => return,
        };
        self.selected = Some(target);
        self.list.scroll_to_reveal_item(target);
        cx.stop_propagation();
        cx.notify();
    }

    pub fn focus_list(&self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
    }

    /// From the search box into the list.
    fn enter_list(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus_handle, cx);
        self.selected = Some(
            self.selected
                .unwrap_or(0)
                .min(self.rows.len().saturating_sub(1)),
        );
        cx.notify();
    }

    fn toggle(&mut self, section: Section, cx: &mut Context<Self>) {
        let folded = &mut self.folded[section as usize];
        *folded = !*folded;
        self.rebuild(cx);
    }

    /// Opens or closes a section, or shows the page of an extension.
    fn activate(&mut self, row: usize, cx: &mut Context<Self>) {
        let subject = match self.rows.get(row) {
            Some(Row::Section(section, _)) => return self.toggle(*section, cx),
            Some(Row::Found(i)) => match &self.listing {
                Listing::Found(found) => found.get(*i).map(subject_of_found),
                _ => None,
            },
            Some(Row::Extension(i)) => (self.store.read(cx).installed().get(*i)).map(subject_of),
            Some(Row::Plugin(i)) => (self.store.read(cx).plugins().get(*i)).map(subject_of_plugin),
            Some(Row::Says(_) | Row::Welcome) | None => None,
        };
        if let Some(subject) = subject {
            self.selected = Some(row);
            cx.emit(ExtensionsViewEvent::Open(subject));
            cx.notify();
        }
    }

    // ---------------------------------------------------------------- rendering

    fn render_row(&mut self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        match self.rows.get(at).cloned() {
            Some(Row::Section(section, count)) => self.render_section(at, section, count, cx),
            Some(Row::Found(i)) => self.render_found(at, i, cx),
            Some(Row::Extension(i)) => self.render_installed(at, i, cx),
            Some(Row::Plugin(i)) => self.render_plugin(at, i, cx),
            Some(Row::Says(words)) => (muted(words).px_4().py_1p5()).into_any_element(),
            Some(Row::Welcome) => self.render_welcome(cx),
            None => div().into_any_element(),
        }
    }

    fn render_section(
        &self,
        at: usize,
        section: Section,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id(("extensions-section", at))
            .h(scaled(HEADER_HEIGHT))
            .w_full()
            .pr_2()
            .flex()
            .items_center()
            .list_row(self.selected == Some(at))
            .section(section.title(), !self.folded[section as usize])
            .child(ui::count_badge(count.to_string()))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle(section, cx)))
            .into_any_element()
    }

    /// The part all rows with a picture share.
    fn item(
        &self,
        at: usize,
        Item {
            picture,
            name,
            aside,
            about,
            publisher,
            end,
        }: Item,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let line = |text: SharedString| div().flex_1().min_w_0().truncate().child(text);
        div()
            .id(("extensions-row", at))
            .h(scaled(ROW_HEIGHT))
            .w_full()
            .px_2()
            .flex()
            .items_center()
            .gap_2p5()
            .list_row(self.selected == Some(at))
            .child(portrait(picture, 42.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(scaled(1.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(line(name).font_weight(gpui::FontWeight::SEMIBOLD))
                            .children(aside),
                    )
                    .child(
                        div()
                            .flex()
                            .text_size(scaled(12.))
                            .child(line(described(about))),
                    )
                    .child(
                        div()
                            .h(scaled(20.))
                            .flex()
                            .items_center()
                            .gap_1()
                            .text_size(scaled(12.))
                            .child(line(publisher).text_color(theme::muted_foreground()))
                            .child(end),
                    ),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.activate(at, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.open_row_menu(at, event.position, cx)
                }),
            )
    }

    fn render_found(&mut self, at: usize, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let Listing::Found(list) = &self.listing else {
            return div().into_any_element();
        };
        let Some(found) = list.get(index).cloned() else {
            return div().into_any_element();
        };
        let id = found.id();
        let picture = found
            .picture
            .clone()
            .and_then(|url| (self.pictures).update(cx, |p, cx| p.get(&PictureOf::Found(url), cx)));
        let instead = extensions::built_in(&id);
        let end = if self.is_busy(&id) {
            muted("Installing…").into_any_element()
        } else if self.store.read(cx).is_installed(&id) {
            muted("Installed").into_any_element()
        } else if id == extensions::CLAUDE_CODE {
            small_button(("extension-agents", at), "Open")
                .tooltip(|_, cx| ui::tooltip("Open the Agent Panel", cx))
                .on_click(cx.listener(|_, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    cx.emit(ExtensionsViewEvent::ShowAgents);
                }))
                .into_any_element()
        } else if instead.is_some() {
            muted("Not needed").into_any_element()
        } else {
            let found = found.clone();
            small_button(("extension-install", at), "Install")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    cx.stop_propagation();
                    this.install_found(&found, cx);
                }))
                .into_any_element()
        };
        let downloads = div()
            .id(("extension-downloads", at))
            .flex_none()
            .flex()
            .items_center()
            .text_size(scaled(11.))
            .text_color(theme::muted_foreground())
            .child(small_icon(
                Icon::ArrowDown,
                theme::muted_foreground().into(),
            ))
            .child(compact(found.downloads))
            .tooltip({
                let words = format!("{} downloads", thousands(found.downloads));
                move |_, cx| ui::tooltip(words.clone(), cx)
            })
            .into_any_element();
        // Why it is not needed says more than what it is.
        let about = match instead {
            Some(words) if id == extensions::CLAUDE_CODE => format!("{words}."),
            Some(words) => format!("Not needed: {words}."),
            None => found.description,
        };
        let item = Item {
            picture,
            name: found.display_name.into(),
            aside: Some(downloads),
            about: about.into(),
            publisher: found.publisher.into(),
            end,
        };
        self.item(at, item, cx).into_any_element()
    }

    fn render_installed(&mut self, at: usize, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let installed = self.store.read(cx).installed();
        let Some(extension) = installed.get(index) else {
            return div().into_any_element();
        };
        let of = PictureOf::Installed(extension.id.clone());
        let picture = self.pictures.update(cx, |p, cx| p.get(&of, cx));
        let end = self.row_end(
            at,
            self.is_busy(&extension.id),
            self.mark(extension, cx),
            cx,
        );
        let item = Item {
            picture,
            name: extension.name.clone(),
            aside: None,
            about: extension.description.clone(),
            publisher: extension.publisher.clone(),
            end,
        };
        self.item(at, item, cx).into_any_element()
    }

    /// What someone should know of an installed extension without opening its page.
    fn mark(&self, extension: &Installed, cx: &App) -> Option<(Icon, SharedString)> {
        let programs = self.store.read(cx).programs();
        let program = programs.get(&extension.id)?;
        if !programs.on() {
            return Some((
                Icon::Info,
                "Its program does not run: programs of extensions are off.".into(),
            ));
        }
        if program.access == Access::Full {
            return Some((
                Icon::Warning,
                "It has full access: it can do everything your own programs can.".into(),
            ));
        }
        let servers = LanguageServers::global(cx)?.read(cx);
        (!servers.host_notes(&extension.id).is_empty()).then(|| {
            let words = "Something of it did not work here. Its details say what.";
            (Icon::Info, words.into())
        })
    }

    fn row_end(
        &self,
        at: usize,
        busy: bool,
        mark: Option<(Icon, SharedString)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if busy {
            return muted("Working…").into_any_element();
        }
        let mark = mark.map(|(icon, words)| {
            let color = match icon {
                Icon::Warning => theme::warning_foreground(),
                _ => theme::info_foreground(),
            };
            div()
                .id(("extension-mark", at))
                .child(small_icon(icon, color.into()))
                .tooltip(move |_, cx| ui::tooltip(words.clone(), cx))
        });
        let manage = ui::icon_button(("extension-manage", at), Icon::Settings, "Manage")
            .size(scaled(20.))
            .on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                cx.stop_propagation();
                this.open_row_menu(at, event.position(), cx)
            }));
        (div().flex_none().flex().items_center().gap_1())
            .children(mark)
            .child(manage)
            .into_any_element()
    }

    fn render_plugin(&mut self, at: usize, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let plugins = self.store.read(cx).plugins();
        let Some(plugin) = plugins.get(index) else {
            return div().into_any_element();
        };
        let manifest = &plugin.manifest;
        let end = self.row_end(at, self.is_busy(&plugin_key(&manifest.id)), None, cx);
        let item = Item {
            picture: None,
            name: manifest.name.clone().into(),
            aside: None,
            about: manifest.description.clone().into(),
            publisher: format!("Plugin {}", manifest.version).into(),
            end,
        };
        self.item(at, item, cx).into_any_element()
    }

    fn render_welcome(&self, cx: &mut Context<Self>) -> AnyElement {
        let browse = |id, label, words: &'static str, category: &'static str| {
            link(id, label).on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                this.act(Act::Browse(words, category), window, cx)
            }))
        };
        div()
            .px_4()
            .py_2()
            .flex()
            .flex_col()
            .gap_2()
            .text_size(scaled(12.))
            .child("No extensions installed. Search for one above, or start with these:")
            .child(browse(
                "extensions-themes",
                "Popular color themes",
                "",
                "Themes",
            ))
            .child(browse(
                "extensions-icons",
                "Popular file icon themes",
                "icon theme",
                "Themes",
            ))
            .child(browse(
                "extensions-snippets",
                "Popular snippets",
                "",
                "Snippets",
            ))
            .child(muted(WHAT_WORKS))
            .into_any_element()
    }

    /// What needs to be known now: how the last thing went, and what keeps programs of
    /// extensions from running.
    fn render_notices(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut notices = Vec::new();
        if let Some((_, words)) = &self.outcome {
            let close = ui::icon_button("extensions-outcome-close", Icon::Close, "Dismiss")
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                    this.outcome = None;
                    cx.notify();
                }));
            notices.push(
                notice()
                    .child(words_in(words.clone()))
                    .child(close)
                    .into_any_element(),
            );
        }
        let programs = self.store.read(cx).programs();
        if programs.list.is_empty() {
            return notices;
        }
        if !programs.on() {
            let turn_on = link("extensions-turn-on", "Turn On…").on_click(
                cx.listener(|this, _: &ClickEvent, window, cx| this.run_programs(true, window, cx)),
            );
            notices.push(
                notice()
                    .child(words_in("Extension programs are off.".into()))
                    .child(turn_on)
                    .into_any_element(),
            );
        } else if programs.node.is_none() {
            let words = format!(
                "Programs of extensions need {}, which was not found on PATH.",
                ExtensionServer::NEEDS
            );
            notices.push(notice().child(words_in(words.into())).into_any_element());
        }
        notices
    }

    fn render_search(&self, cx: &mut Context<Self>) -> Div {
        let typed = self.query.read(cx).text();
        let typed = typed.trim();
        let results = !matches!(self.listing, Listing::None);
        let clear = (results || !typed.is_empty()).then(|| {
            ui::icon_button("extensions-clear", Icon::Close, "Clear Search").on_click(cx.listener(
                |this, _: &ClickEvent, window, cx| {
                    this.clear_search(window, cx);
                    this.focus_query(window, cx);
                },
            ))
        });
        // Typing narrows what is installed; the registry is asked only when told to.
        let ask = !typed.is_empty() && (typed != self.asked || !results);
        div()
            .flex_none()
            .px_3()
            .pb_2()
            .flex()
            .flex_col()
            .gap_1p5()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .child(
                        input_box(&self.query, "Search Extensions", cx)
                            .key_context("SearchInput")
                            .on_action(cx.listener(|this, _: &RunSearch, _, cx| this.search(cx))),
                    )
                    .children(clear),
            )
            .when(ask, |d| {
                d.child(
                    link("extensions-ask", "Search Open VSX (Enter)")
                        .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.search(cx))),
                )
            })
            .children(self.render_notices(cx))
    }
}

pub(crate) fn subject_of(extension: &Installed) -> Subject {
    Subject::Extension {
        id: extension.id.clone(),
        name: extension.name.clone(),
        found: None,
    }
}

fn subject_of_found(found: &Found) -> Subject {
    Subject::Extension {
        id: found.id(),
        name: found.display_name.clone().into(),
        found: Some(Box::new(found.clone())),
    }
}

fn subject_of_plugin(plugin: &Plugin) -> Subject {
    Subject::Plugin {
        id: plugin.manifest.id.clone(),
        name: plugin.manifest.name.clone().into(),
    }
}

/// What the button that changes `access` says, and what it changes it to.
pub(crate) fn access_change(access: Access) -> (&'static str, Access) {
    match access {
        Access::Limited => ("Give Full Access…", Access::Full),
        Access::Full => ("Take Full Access Back", Access::Limited),
    }
}

/// Whether one of `texts` holds each word of `typed`, which is in lower case.
fn matches(typed: &str, texts: &[&str]) -> bool {
    if typed.is_empty() {
        return true;
    }
    let texts: Vec<String> = texts.iter().map(|t| t.to_lowercase()).collect();
    (typed.split_whitespace()).all(|word| texts.iter().any(|text| text.contains(word)))
}

/// What an extension says it is.
pub(crate) fn described(words: SharedString) -> SharedString {
    match words.is_empty() {
        true => "It has no description.".into(),
        false => words,
    }
}

/// An extension's picture, or a drawn one if it has none.
pub(crate) fn portrait(picture: Option<Arc<RenderImage>>, side: f32) -> Div {
    let frame = div()
        .flex_none()
        .size(scaled(side))
        .flex()
        .items_center()
        .justify_center();
    match picture {
        Some(picture) => frame.child(img(picture).size_full()),
        None => frame
            .rounded_md()
            .border_1()
            .border_color(theme::border())
            .bg(theme::input_background())
            .child(
                svg()
                    .path(Icon::Extensions.path())
                    .size(scaled(side * 0.6))
                    .text_color(theme::muted_foreground()),
            ),
    }
}

/// A button that fits into a row.
fn small_button(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .h(scaled(18.))
        .px_2()
        .flex()
        .items_center()
        .rounded_sm()
        .bg(theme::button_background())
        .text_color(theme::button_foreground())
        .text_size(scaled(11.))
        .cursor_pointer()
        .hover(|d| d.opacity(0.9))
        .child(label)
}

fn small_icon(icon: Icon, color: gpui::Hsla) -> impl IntoElement {
    svg()
        .path(icon.path())
        .flex_none()
        .size(scaled(14.))
        .text_color(color)
}

/// A box for words between the search box and the list.
fn notice() -> Div {
    div()
        .p_1p5()
        .flex()
        .items_start()
        .gap_1()
        .rounded_sm()
        .bg(theme::input_background())
        .text_size(scaled(12.))
}

fn words_in(words: SharedString) -> Div {
    div().flex_1().min_w_0().child(words)
}

pub(crate) fn muted(text: impl Into<SharedString>) -> Div {
    div()
        .text_size(scaled(12.))
        .text_color(theme::muted_foreground())
        .child(text.into())
}

pub(crate) fn link(id: impl Into<ElementId>, label: &'static str) -> Stateful<Div> {
    div()
        .id(id)
        .flex_none()
        .text_size(scaled(12.))
        .text_color(theme::link_foreground())
        .cursor_pointer()
        .hover(|d| d.underline())
        .child(label)
}

/// What a plugin is called in `busy` and `outcome`, apart from extensions.
pub(crate) fn plugin_key(id: &str) -> String {
    format!("plugin:{id}")
}

/// 1234567 as "1,234,567".
pub(crate) fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// 1234567 as "1.2M". Never more than there are.
fn compact(n: u64) -> String {
    let (unit, name) = match n {
        0..1000 => return n.to_string(),
        1000..1_000_000 => (1000, "K"),
        1_000_000..1_000_000_000 => (1_000_000, "M"),
        _ => (1_000_000_000, "B"),
    };
    let (whole, tenth) = (n / unit, n % unit / (unit / 10));
    match whole >= 100 || tenth == 0 {
        true => format!("{whole}{name}"),
        false => format!("{whole}.{tenth}{name}"),
    }
}

impl Render for ExtensionsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Zooming changes how high the rows are.
        if self.measured != window.rem_size() {
            self.measured = window.rem_size();
            self.list.remeasure();
        }
        let menu = self.menu.as_ref().map(|menu| {
            let menu = anchored()
                .position(menu.position)
                .snap_to_window()
                .child(ui::over_pages(self.render_menu(menu, cx)));
            deferred(menu).with_priority(1)
        });
        div()
            .track_focus(&self.focus_handle)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .child(self.render_search(cx))
            .child(
                ui::inset(div().flex_1().min_h_0()).child(
                    list(
                        self.list.clone(),
                        cx.processor(|this, at: usize, _, cx| this.render_row(at, cx)),
                    )
                    .size_full(),
                ),
            )
            .children(menu)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_grouped_and_shortened() {
        for (n, long, short) in [
            (0, "0", "0"),
            (999, "999", "999"),
            (1000, "1,000", "1K"),
            (1990, "1,990", "1.9K"),
            (999_999, "999,999", "999K"),
            (1_234_567, "1,234,567", "1.2M"),
            (3_000_000_000, "3,000,000,000", "3B"),
        ] {
            assert_eq!(thousands(n), long);
            assert_eq!(compact(n), short);
        }
    }

    #[test]
    fn typing_finds_every_word_anywhere() {
        let texts = [
            "Live Server",
            "ritwickdey.liveserver",
            "Starts a local server",
        ];
        for typed in ["", "live", "local live", "ritwick server"] {
            assert!(matches(typed, &texts), "{typed}");
        }
        assert!(!matches("live python", &texts));
    }
}
