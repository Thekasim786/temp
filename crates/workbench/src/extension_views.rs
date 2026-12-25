//! Views of extensions, in a part of the side bar of their own: trees whose branches are
//! asked for as the user opens them.
//!
//! What there is comes from what the extensions declare, so nothing runs until someone
//! looks: opening a view is what starts the extension behind it. A view that is closed or
//! out of sight is asked nothing; when it changed meanwhile, it is asked as it is shown.
//!
//! Views of Knurl's own plugins stand beside them. Those give all their rows at once,
//! made by the workspace, which has what they are of (`workspace/plugin_views`).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    AnyElement, ClickEvent, Context, Entity, EventEmitter, MouseButton, MouseDownEvent, Pixels,
    Point, SharedString, Subscription, Task, UniformListScrollHandle, Window, div, prelude::*,
    uniform_list,
};
use keymap::Fact;
use plugins::{Click, Plugin, Row as PluginRow, ViewOf};
use ui::Row as _;
use ui::theme::{self, scaled};
use ui::{FileIcon, Icon, chevron};

use crate::extension_menus::{self, Facts, MenuEntry};
use crate::extensions::Extensions;
use crate::language_servers::{
    LanguageServers, PageKey, RunOn, ViewChange, ViewItem, ViewItems, ViewState,
};
use crate::plugins::one_line;
use crate::web_page::PageView;

/// Changes are gathered this long, so that an extension that tells them one by one is
/// asked once.
const GATHER: Duration = Duration::from_millis(100);
/// Branches held for one view. Beyond them, items stay closed.
const MAX_BRANCHES: usize = 1000;
/// Deeper ones are not indented further.
const MAX_INDENT: usize = 12;
/// The key of the whole tree.
const ROOT: &str = "";

pub(crate) enum ViewsEvent {
    /// A menu is wanted.
    Menu {
        position: Point<Pixels>,
        entries: Vec<MenuEntry>,
        on: RunOn,
    },
    /// A link in an extension's text was clicked.
    Link {
        extension: SharedString,
        target: String,
    },
    Message(String),
    /// The rows of a plugin's view are wanted: [`ExtensionViews::rows_came`] takes them.
    PluginRows(PluginViewId),
    PluginClick(PluginViewId, Click),
}

/// A view of a plugin.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PluginViewId {
    pub plugin: SharedString,
    pub view: SharedString,
    pub of: ViewOf,
}

pub(crate) enum PluginRows {
    /// Rows to show, and how many more there are.
    Rows { rows: Vec<PluginRow>, more: usize },
    /// Why there is nothing to make rows of.
    Nothing(SharedString),
}

/// What a plugin's view has besides what an extension's has.
struct PluginView {
    id: PluginViewId,
    /// Its rows are being made.
    running: bool,
    clicks: HashMap<SharedString, Click>,
    nothing: Option<SharedString>,
}

/// A plugin's rows as the branches of a tree, and what clicks on them do.
fn branches(
    rows: Vec<PluginRow>,
    more: usize,
) -> (
    HashMap<SharedString, ViewItems>,
    HashMap<SharedString, Click>,
) {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut branches: HashMap<SharedString, ViewItems> = HashMap::new();
    let mut clicks = HashMap::new();
    branches.entry(ROOT.into()).or_default().more = more as u64;
    // The keys of the rows above, the last one the parent.
    let mut above: Vec<SharedString> = vec![ROOT.into()];
    let mut twins: HashMap<u64, u32> = HashMap::new();
    let depths: Vec<u32> = rows.iter().skip(1).map(|row| row.depth).collect();
    for (at, row) in rows.into_iter().enumerate() {
        above.truncate(row.depth as usize + 1);
        let Some(parent) = above.last().cloned() else {
            continue;
        };
        // From the names on the way, so that what the user opened stays open.
        let mut hasher = DefaultHasher::new();
        (&*parent, &row.label).hash(&mut hasher);
        let name = hasher.finish();
        let twin = twins.entry(name).or_default();
        let key: SharedString = format!("{name:x}.{twin}").into();
        *twin += 1;
        let has_more = depths.get(at).is_some_and(|next| *next > row.depth);
        if let Some(click) = row.click {
            clicks.insert(key.clone(), click);
        }
        let words = |words: &str| SharedString::from(one_line(words));
        let item = ViewItem {
            key: key.clone(),
            label: words(&row.label),
            description: words(row.detail.as_deref().unwrap_or_default()),
            tooltip: words(&row.label),
            open: has_more.then_some(row.open),
            context: String::new(),
            file: row.icon.as_deref().map(words),
            folder: false,
        };
        branches.entry(parent).or_default().items.push(item);
        above.push(key);
    }
    (branches, clicks)
}

#[derive(Default)]
struct Tree {
    /// By the key of the item they are below.
    branches: HashMap<SharedString, ViewItems>,
    /// Items the user opened or closed.
    toggled: HashMap<SharedString, bool>,
    rows: Vec<Row>,
    selected: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq)]
struct Row {
    parent: SharedString,
    index: usize,
    depth: usize,
}

impl Tree {
    fn is_open(&self, item: &ViewItem) -> bool {
        item.open
            .is_some_and(|open| *self.toggled.get(&item.key).unwrap_or(&open))
    }

    fn item(&self, row: &Row) -> Option<&ViewItem> {
        self.branches.get(&row.parent)?.items.get(row.index)
    }

    /// Whether what is below `key` is wanted: it is on the screen.
    fn wants(&self, key: &str) -> bool {
        key == ROOT
            || (self.rows.iter())
                .filter_map(|row| self.item(row))
                .any(|item| *item.key == *key && self.is_open(item))
    }

    /// Takes the items below `key`. Returns the open ones among them: what is below those
    /// has to be asked for (again), since the extension made them anew.
    fn take(&mut self, key: &SharedString, items: ViewItems) -> Vec<SharedString> {
        // Below the closed ones it is new too, and asked for when they are opened.
        for item in &items.items {
            if !self.is_open(item) {
                self.branches.remove(&item.key);
            }
        }
        self.branches.insert(key.clone(), items);
        self.lay_out();
        // Branches nothing leads to any more.
        let mut kept: HashSet<SharedString> = HashSet::from([ROOT.into()]);
        let mut left: Vec<SharedString> = vec![ROOT.into()];
        while let Some(branch) = left.pop() {
            for item in self
                .branches
                .get(&branch)
                .into_iter()
                .flat_map(|b| &b.items)
            {
                if item.open.is_some() && kept.insert(item.key.clone()) {
                    left.push(item.key.clone());
                }
            }
        }
        self.branches.retain(|key, _| kept.contains(key));
        self.toggled.retain(|key, _| kept.contains(key));
        let room = MAX_BRANCHES.saturating_sub(self.branches.len());
        let items = self.branches.get(key).into_iter().flat_map(|b| &b.items);
        (items.filter(|item| self.is_open(item)))
            .map(|item| item.key.clone())
            .take(room)
            .collect()
    }

    /// Takes a whole tree in place of the one there was.
    fn replace(&mut self, branches: HashMap<SharedString, ViewItems>) {
        self.toggled.retain(|key, _| branches.contains_key(key));
        self.branches = branches;
        self.lay_out();
    }

    /// The rows on the screen, from the branches that are open.
    fn lay_out(&mut self) {
        let mut rows = Vec::new();
        let mut seen = HashSet::new();
        // What is left to do, the next one last.
        let mut left: Vec<(SharedString, usize, usize)> = vec![(ROOT.into(), 0, 0)];
        while let Some((parent, index, depth)) = left.pop() {
            let Some(item) = self.branches.get(&parent).and_then(|b| b.items.get(index)) else {
                continue;
            };
            left.push((parent.clone(), index + 1, depth));
            rows.push(Row {
                parent,
                index,
                depth,
            });
            // Keys come from another program: one that is its own child must not go on.
            if self.is_open(item) && seen.insert(item.key.clone()) {
                left.push((item.key.clone(), 0, depth + 1));
            }
        }
        self.rows = rows;
    }
}

struct Section {
    extension: SharedString,
    /// The extension's name, and the view's as it was declared.
    from: SharedString,
    name: SharedString,
    id: String,
    open: bool,
    has_menu: bool,
    tree: Tree,
    problem: Option<SharedString>,
    /// Branches that changed and were not asked for yet.
    stale: HashSet<SharedString>,
    loading: HashMap<SharedString, Task<()>>,
    /// Whether the extension was told that the view is seen.
    told: bool,
    scroll: UniformListScrollHandle,
    /// Of one of our plugins, whose id is `extension` then.
    plugin: Option<PluginView>,
}

/// A view there should be.
struct Wanted {
    /// The id of the extension or plugin, and its name.
    from: SharedString,
    name: SharedString,
    id: String,
    title: String,
    plugin: Option<ViewOf>,
}

pub(crate) struct ExtensionViews {
    sections: Vec<Section>,
    /// The ones the sections were made of.
    plugins: Arc<[Plugin]>,
    /// The web pages extensions made for their views.
    pages: HashMap<PageKey, Entity<PageView>>,
    shown: bool,
    gathering: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ViewsEvent> for ExtensionViews {}

impl ExtensionViews {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut subscriptions = Vec::new();
        if let Some(store) = Extensions::global(cx) {
            subscriptions.push(cx.observe(&store, |this, _, cx| this.sync(cx)));
        }
        if let Some(servers) = LanguageServers::global(cx) {
            subscriptions.push(cx.observe(&servers, |this, _, cx| this.sync(cx)));
            subscriptions.push(cx.subscribe(&servers, |this, _, change, cx| {
                this.changed(change, cx);
            }));
        }
        let mut this = Self {
            sections: Vec::new(),
            plugins: Arc::new([]),
            pages: HashMap::new(),
            shown: false,
            gathering: None,
            _subscriptions: subscriptions,
        };
        this.sync(cx);
        this
    }

    pub fn is_empty(&self) -> bool {
        self.sections.is_empty()
    }

    /// Whether they are on the screen. Cheap when that is not new.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown != shown {
            self.shown = shown;
            self.catch_up(cx);
        }
    }

    /// Takes the page of a view: the view's own answer names it.
    pub fn add_page(&mut self, key: PageKey, page: Entity<PageView>, cx: &mut Context<Self>) {
        self.pages.insert(key, page);
        cx.notify();
    }

    /// Its extension closed it.
    pub fn remove_page(&mut self, key: PageKey, cx: &mut Context<Self>) {
        if self.pages.remove(&key).is_some() {
            cx.notify();
        }
    }

    /// Opens `view` and returns whether there is one.
    pub fn open_view(&mut self, view: &str, cx: &mut Context<Self>) -> bool {
        let mut sections = self.sections.iter_mut().filter(|s| s.plugin.is_none());
        let Some(section) = sections.find(|s| s.id == view) else {
            return false;
        };
        section.open = true;
        self.catch_up(cx);
        cx.notify();
        true
    }

    fn facts(view: &str, item: Option<&ViewItem>) -> Facts {
        let mut facts = vec![("view", Fact::Text(view.to_owned()))];
        if let Some(item) = item {
            facts.push(("viewItem", Fact::Text(item.context.clone())));
        }
        facts
    }

    /// Follows what extensions there are and what they said. It may be about anything.
    fn sync(&mut self, cx: &mut Context<Self>) {
        let Some(store) = Extensions::global(cx) else {
            return;
        };
        let programs = store.read(cx).programs().clone();
        let plugins = store.read(cx).plugins();
        let views = || {
            plugins
                .iter()
                .flat_map(|p| p.manifest.views.iter().map(move |v| (p, v)))
        };
        if self.sections.is_empty() && !programs.on() && views().next().is_none() {
            return;
        }
        if !Arc::ptr_eq(&self.plugins, &plugins) {
            self.plugins = plugins.clone();
            // A plugin may be another version now.
            for section in self.sections.iter_mut().filter(|s| s.plugin.is_some()) {
                section.stale.insert(ROOT.into());
                section.problem = None;
            }
        }
        let none = Vec::new();
        let mut wanted = Vec::new();
        for installed in programs.list.iter().filter(|_| programs.on()) {
            for view in &installed.program.views {
                let twice = wanted.iter().any(|(_, known): &(_, _)| *known == view);
                if !twice && extension_menus::holds(view.when.as_deref(), &none, cx) {
                    wanted.push((installed, view));
                }
            }
        }
        let wanted: Vec<Wanted> = (wanted.into_iter())
            .map(|(installed, view)| Wanted {
                from: installed.id.clone().into(),
                name: installed.name.clone(),
                id: view.id.clone(),
                title: view.name.clone(),
                plugin: None,
            })
            .chain(views().map(|(plugin, view)| Wanted {
                from: plugin.manifest.id.clone().into(),
                name: plugin.manifest.name.clone().into(),
                id: view.id.clone(),
                title: view.title.clone(),
                plugin: Some(view.of),
            }))
            .collect();
        let is = |section: &Section, wanted: &Wanted| {
            section.extension == wanted.from
                && section.id == wanted.id
                && section.plugin.as_ref().map(|p| p.id.of) == wanted.plugin
        };
        let same = self.sections.len() == wanted.len()
            && (self.sections.iter().zip(&wanted)).all(|(section, one)| is(section, one));
        if !same {
            let first = self.sections.is_empty();
            let mut before = std::mem::take(&mut self.sections);
            for (i, one) in wanted.into_iter().enumerate() {
                let known = before.iter().position(|s| is(s, &one));
                self.sections.push(match known {
                    Some(at) => before.swap_remove(at),
                    None => Section {
                        plugin: one.plugin.map(|of| PluginView {
                            id: PluginViewId {
                                plugin: one.from.clone(),
                                view: one.id.clone().into(),
                                of,
                            },
                            running: false,
                            clicks: HashMap::new(),
                            nothing: None,
                        }),
                        extension: one.from,
                        from: one.name,
                        name: one.title.into(),
                        id: one.id,
                        open: first && i == 0,
                        has_menu: false,
                        tree: Tree::default(),
                        problem: None,
                        stale: HashSet::from([ROOT.into()]),
                        loading: HashMap::new(),
                        told: false,
                        scroll: UniformListScrollHandle::new(),
                    },
                });
            }
        }
        if self.shown {
            for section in self.sections.iter_mut().filter(|s| s.plugin.is_none()) {
                let facts = Self::facts(&section.id, None);
                section.has_menu =
                    !extension_menus::entries(&["view/title"], &facts, cx).is_empty();
            }
            // The names, texts and counts may be new too.
            cx.notify();
        }
        let stale = (self.sections.iter()).any(|s| s.plugin.is_some() && !s.stale.is_empty());
        if !same || stale {
            self.catch_up(cx);
            cx.notify();
        }
    }

    fn changed(&mut self, change: &ViewChange, cx: &mut Context<Self>) {
        match change {
            ViewChange::Items { view, item } => {
                let mut sections = self.sections.iter_mut().filter(|s| s.plugin.is_none());
                let Some(section) = sections.find(|s| s.id == *view) else {
                    return;
                };
                section.stale.insert(item.clone().into());
                if self.shown && section.open && self.gathering.is_none() {
                    self.gathering = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(GATHER).await;
                        this.update(cx, |this, cx| {
                            this.gathering = None;
                            this.catch_up(cx);
                        })
                        .ok();
                    }));
                }
            }
            // Not asked for again by itself: that would start an extension that has just
            // failed. Once it runs again it says that its views are new.
            ViewChange::Gone => {
                self.pages.clear();
                for section in self.sections.iter_mut().filter(|s| s.plugin.is_none()) {
                    section.told = false;
                    if !section.tree.branches.is_empty() {
                        section.tree = Tree::default();
                        section.problem = Some("The extension stopped.".into());
                    }
                }
                cx.notify();
            }
        }
    }

    /// Asks for what is on the screen and not known, and tells extensions what is seen.
    fn catch_up(&mut self, cx: &mut Context<Self>) {
        for index in 0..self.sections.len() {
            let section = &mut self.sections[index];
            let seen = self.shown && section.open;
            if seen {
                // What is not wanted is asked for when it is opened.
                let stale = std::mem::take(&mut section.stale);
                let (now, later): (Vec<_>, Vec<_>) =
                    stale.into_iter().partition(|key| section.tree.wants(key));
                for key in later {
                    section.tree.branches.remove(&key);
                }
                // The whole tree brings the rest.
                let whole = now.iter().any(|key| **key == *ROOT);
                for key in now {
                    if !whole || *key == *ROOT {
                        self.load(index, key, cx);
                    }
                }
            }
            let section = &mut self.sections[index];
            if section.told != seen && (seen || !section.tree.branches.is_empty()) {
                section.told = seen;
                let (extension, id) = (section.extension.clone(), section.id.clone());
                let what = if seen { "show" } else { "hide" };
                self.tell(&extension, &id, what, ROOT, cx);
            }
        }
    }

    /// Asks for the items below `key`. An answer still awaited is not taken any more.
    fn load(&mut self, index: usize, key: SharedString, cx: &mut Context<Self>) {
        let section = self.sections.get(index);
        if section.is_some_and(|s| s.plugin.is_some()) {
            return self.make(index, cx);
        }
        let (Some(section), Some(servers)) =
            (self.sections.get_mut(index), LanguageServers::global(cx))
        else {
            return;
        };
        let (extension, id) = (section.extension.clone(), section.id.clone());
        let asked = servers.update(cx, |servers, cx| {
            servers.view_items(&extension, &id, &key, cx)
        });
        let branch = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let answer = asked.await;
            this.update(cx, |this, cx| {
                let at =
                    (this.sections.iter()).position(|s| s.id == id && s.extension == extension);
                if let Some(at) = at {
                    this.loaded(at, branch, answer, cx);
                }
            })
            .ok();
        });
        section.loading.insert(key, task);
        cx.notify();
    }

    /// Asks for the rows of a plugin's view. While they are being made it waits: only the
    /// last state counts, so there is never a queue.
    fn make(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        let Some(plugin) = &mut section.plugin else {
            return;
        };
        if std::mem::replace(&mut plugin.running, true) {
            section.stale.insert(ROOT.into());
            return;
        }
        cx.emit(ViewsEvent::PluginRows(plugin.id.clone()));
        cx.notify();
    }

    pub fn rows_came(
        &mut self,
        id: &PluginViewId,
        rows: Result<PluginRows, String>,
        cx: &mut Context<Self>,
    ) {
        let is = |s: &&mut Section| s.plugin.as_ref().is_some_and(|p| p.id == *id);
        let Some(section) = self.sections.iter_mut().find(is) else {
            return;
        };
        let Some(plugin) = &mut section.plugin else {
            return;
        };
        plugin.running = false;
        plugin.nothing = None;
        section.problem = None;
        let (tree, clicks) = match rows {
            Ok(PluginRows::Rows { rows, more }) => branches(rows, more),
            Ok(PluginRows::Nothing(why)) => {
                plugin.nothing = Some(why);
                branches(Vec::new(), 0)
            }
            Err(why) => {
                section.problem = Some(why.into());
                Default::default()
            }
        };
        plugin.clicks = clicks;
        section.tree.replace(tree);
        cx.notify();
        // Something changed meanwhile.
        self.catch_up(cx);
    }

    /// Whether a view is on the screen.
    pub fn on_screen(&self) -> bool {
        self.shown && self.sections.iter().any(|s| s.open)
    }

    /// The user trusts the folder now, which is what those that failed may have needed.
    pub fn trusted(&mut self, cx: &mut Context<Self>) {
        for section in &mut self.sections {
            if section.problem.take().is_some() {
                section.stale.insert(ROOT.into());
            }
        }
        self.catch_up(cx);
        cx.notify();
    }

    /// What plugins' views of this kind are about has changed. One that failed is left
    /// alone until the user asks again.
    pub fn refresh(&mut self, of: ViewOf, cx: &mut Context<Self>) {
        for section in &mut self.sections {
            let is = section.plugin.as_ref().is_some_and(|p| p.id.of == of);
            if is && section.problem.is_none() {
                section.stale.insert(ROOT.into());
            }
        }
        self.catch_up(cx);
    }

    /// Another document is in front.
    pub fn forget_document(&mut self, cx: &mut Context<Self>) {
        for section in &mut self.sections {
            if let Some(plugin) = &mut section.plugin
                && plugin.id.of == ViewOf::Document
            {
                plugin.clicks.clear();
                section.tree.replace(HashMap::new());
                section.problem = None;
            }
        }
        cx.notify();
    }

    fn try_again(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(section) = self.sections.get_mut(index) {
            section.problem = None;
            section.stale.insert(ROOT.into());
            self.catch_up(cx);
            cx.notify();
        }
    }

    fn loaded(
        &mut self,
        index: usize,
        key: SharedString,
        answer: Result<ViewItems, String>,
        cx: &mut Context<Self>,
    ) {
        let section = &mut self.sections[index];
        if let Some(task) = section.loading.remove(&key) {
            // This runs inside it.
            task.detach();
        }
        cx.notify();
        match answer {
            Ok(items) => {
                if *key == *ROOT {
                    section.problem = None;
                }
                // Taken away while it was asked for.
                if !section.tree.wants(&key) {
                    return;
                }
                for key in section.tree.take(&key, items) {
                    self.load(index, key, cx);
                }
            }
            Err(why) if *key == *ROOT => section.problem = Some(why.into()),
            Err(why) => cx.emit(ViewsEvent::Message(format!("{}: {why}", section.from))),
        }
    }

    fn tell(&self, extension: &str, view: &str, what: &str, key: &str, cx: &mut Context<Self>) {
        // A plugin has nothing to know: it runs only to make its rows.
        let is = |s: &Section| *s.extension == *extension && s.id == view && s.plugin.is_some();
        if self.sections.iter().any(is) {
            return;
        }
        let Some(servers) = LanguageServers::global(cx) else {
            return;
        };
        let told = servers.update(cx, |servers, cx| {
            servers.view_did(extension, view, what, key, cx)
        });
        let name = self.sections.iter().find(|s| *s.extension == *extension);
        let name = name.map(|s| s.from.clone()).unwrap_or_default();
        cx.spawn(async move |this, cx| {
            if let Err(why) = told.await {
                let message = ViewsEvent::Message(format!("{name}: {why}"));
                this.update(cx, |_, cx| cx.emit(message)).ok();
            }
        })
        .detach();
    }

    fn toggle_section(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        section.open = !section.open;
        // After a failure, opening it again is how to try again.
        if section.problem.take().is_some() {
            section.stale.insert(ROOT.into());
        }
        self.catch_up(cx);
        cx.notify();
    }

    fn click(&mut self, index: usize, row: usize, cx: &mut Context<Self>) {
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        let Some(item) = section
            .tree
            .rows
            .get(row)
            .and_then(|row| section.tree.item(row))
        else {
            return;
        };
        let (key, has_more) = (item.key.clone(), item.open.is_some());
        section.tree.selected = Some(key.clone());
        if let Some(plugin) = &section.plugin
            && let Some(click) = plugin.clicks.get(&key)
        {
            cx.emit(ViewsEvent::PluginClick(plugin.id.clone(), click.clone()));
            return cx.notify();
        }
        let (extension, id) = (section.extension.clone(), section.id.clone());
        if has_more {
            self.toggle_item(index, row, cx);
        }
        self.tell(&extension, &id, "select", &key, cx);
        cx.notify();
    }

    fn toggle_item(&mut self, index: usize, row: usize, cx: &mut Context<Self>) {
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        let tree = &mut section.tree;
        let Some(item) = tree.rows.get(row).and_then(|row| tree.item(row)) else {
            return;
        };
        if item.open.is_none() {
            return;
        }
        let (key, open) = (item.key.clone(), !tree.is_open(item));
        tree.toggled.insert(key.clone(), open);
        tree.lay_out();
        let known = tree.branches.contains_key(&key) && !section.stale.contains(&key);
        let full = tree.branches.len() >= MAX_BRANCHES;
        let (extension, id) = (section.extension.clone(), section.id.clone());
        self.tell(
            &extension,
            &id,
            if open { "open" } else { "close" },
            &key,
            cx,
        );
        if open && !known {
            if full {
                let words = "This view shows no more branches.".to_owned();
                cx.emit(ViewsEvent::Message(words));
            } else {
                self.load(index, key, cx);
            }
        }
        cx.notify();
    }

    fn open_menu(
        &mut self,
        index: usize,
        row: Option<usize>,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let Some(section) = self.sections.get_mut(index) else {
            return;
        };
        let row = row.and_then(|row| section.tree.rows.get(row));
        let item = row.and_then(|row| section.tree.item(row)).cloned();
        let facts = Self::facts(&section.id, item.as_ref());
        let menu = match item {
            Some(_) => "view/item/context",
            None => "view/title",
        };
        let on = match item {
            Some(item) => {
                section.tree.selected = Some(item.key.clone());
                RunOn::Item {
                    view: section.id.clone(),
                    item: item.key.to_string(),
                }
            }
            None => RunOn::Nothing,
        };
        let entries = extension_menus::entries(&[menu], &facts, cx);
        cx.notify();
        if !entries.is_empty() {
            cx.emit(ViewsEvent::Menu {
                position,
                entries,
                on,
            });
        }
    }

    // ------------------------------------------------------------------- drawing

    fn row(&self, index: usize, at: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let tree = &self.sections[index].tree;
        let row = tree.rows.get(at)?;
        let item = tree.item(row)?;
        let tooltip = item.tooltip.clone();
        let icon = item.file.as_ref().filter(|_| !item.folder);
        let element = div()
            .id(("view-row", at))
            .h(scaled(22.))
            .w_full()
            .pl(scaled(8. + 12. * row.depth.min(MAX_INDENT) as f32))
            .pr_2()
            .flex()
            .items_center()
            .gap_1()
            .list_row(tree.selected.as_ref() == Some(&item.key))
            .when(!tooltip.is_empty(), |d| {
                d.tooltip(move |_, cx| ui::tooltip(tooltip.clone(), cx))
            })
            .child(
                div()
                    .id(("view-chevron", at))
                    .size(scaled(16.))
                    .flex_none()
                    .when(item.open.is_some(), |d| {
                        d.child(chevron(tree.is_open(item))).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                cx.stop_propagation();
                                this.toggle_item(index, at, cx);
                            },
                        ))
                    }),
            )
            .when_some(icon, |d, name| {
                d.child(FileIcon::for_name(name).themed(name))
            })
            .child(
                div()
                    .flex_none()
                    .max_w_full()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(item.label.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(scaled(12.))
                    .text_color(theme::muted_foreground())
                    .child(item.description.clone()),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| this.click(index, at, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                    this.open_menu(index, Some(at), event.position, cx)
                }),
            );
        Some(element.into_any_element())
    }

    /// What an extension says of its view.
    fn state<'a>(section: &Section, cx: &'a Context<Self>) -> Option<&'a ViewState> {
        let servers = LanguageServers::global(cx).filter(|_| section.plugin.is_none())?;
        servers.read(cx).view_state(&section.id)
    }

    fn header(&self, index: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let section = &self.sections[index];
        let state = Self::state(section, cx);
        let title = state.and_then(|state| state.title.clone());
        let description = state.and_then(|state| state.description.clone());
        let badge = state.and_then(|state| state.badge);
        let from = section.from.clone();
        div()
            .id(("view-header", index))
            .h(scaled(25.))
            .flex_none()
            .pl(scaled(6.))
            .pr_1()
            .flex()
            .items_center()
            .gap(scaled(2.))
            .border_t_1()
            .border_color(theme::border())
            .cursor_pointer()
            // Whose view it is: the name is the extension's own words.
            .tooltip(move |_, cx| ui::tooltip(from.clone(), cx))
            .child(chevron(section.open))
            .child(
                div()
                    .flex_none()
                    .max_w_full()
                    .child(ui::section_title(title.unwrap_or(section.name.clone()))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .ml(scaled(6.))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_size(scaled(11.))
                    .text_color(theme::muted_foreground())
                    .children(description),
            )
            .when_some(badge, |d, badge| {
                d.child(ui::accent_badge(badge.to_string()))
            })
            .when(section.open && section.plugin.is_some(), |d| {
                let button = ui::icon_button(("view-refresh", index), Icon::Refresh, "Refresh");
                d.child(
                    button.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.try_again(index, cx);
                    })),
                )
            })
            .when(section.open && section.has_menu, |d| {
                let button = ui::icon_button(("view-menu", index), Icon::Ellipsis, "More Actions…");
                d.child(
                    button.on_click(cx.listener(move |this, event: &ClickEvent, _, cx| {
                        cx.stop_propagation();
                        this.open_menu(index, None, event.position(), cx)
                    })),
                )
            })
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.toggle_section(index, cx);
            }))
    }

    fn body(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let section = &self.sections[index];
        let says = |words: SharedString| {
            div()
                .px_3()
                .py_1()
                .flex_none()
                .text_color(theme::muted_foreground())
                .child(words)
        };
        let state = Self::state(section, cx);
        let message = state.and_then(|state| state.message.clone());
        let whole = div().flex_1().min_h_0().flex().flex_col();
        if let Some(problem) = &section.problem {
            let again = div()
                .id(("view-again", index))
                .px_3()
                .py_1()
                .flex_none()
                .text_color(theme::link_foreground())
                .cursor_pointer()
                .hover(|d| d.underline())
                .child("Try Again")
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.try_again(index, cx);
                }));
            let whole = whole.child(says(sentence(problem).into())).child(again);
            return whole.into_any_element();
        }
        let whole = whole.children(message.clone().map(says));
        let Some(root) = section.tree.branches.get(ROOT) else {
            return whole.child(says("Loading…".into())).into_any_element();
        };
        if let Some(key) = root.page {
            return match self.pages.get(&key) {
                Some(page) => whole.child(page.clone()).into_any_element(),
                None => whole
                    .child(says("The extension closed this page.".into()))
                    .into_any_element(),
            };
        }
        if root.items.is_empty() {
            let welcome = self.welcome(section, cx);
            return match (welcome, message) {
                (Some(welcome), _) => whole.child(welcome),
                (None, Some(_)) => whole,
                (None, None) if root.waiting => {
                    whole.child(says("The extension has put nothing here yet.".into()))
                }
                (None, None) => {
                    let why = section.plugin.as_ref().and_then(|p| p.nothing.clone());
                    whole.child(says(why.unwrap_or("There is nothing here.".into())))
                }
            }
            .into_any_element();
        }
        let more = root.more;
        whole
            .child(
                uniform_list(
                    ("view-rows", index),
                    section.tree.rows.len(),
                    cx.processor(move |this, range: std::ops::Range<usize>, _, cx| {
                        let rows = range.filter_map(|at| this.row(index, at, cx));
                        rows.collect::<Vec<_>>()
                    }),
                )
                .track_scroll(&section.scroll)
                .flex_1()
                .min_h_0(),
            )
            .when(more > 0, |d| {
                d.child(says(format!("…and {more} more").into()))
            })
            .into_any_element()
    }

    /// What the extension says while the view is empty.
    fn welcome(&self, section: &Section, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = Extensions::global(cx)?;
        let programs = store.read(cx).programs().clone();
        let program = &programs.running(&section.extension)?.program;
        let facts = Self::facts(&section.id, None);
        let lines: Vec<Vec<Part>> = (program.welcome.iter())
            .filter(|w| w.view == section.id)
            .filter(|w| extension_menus::holds(w.when.as_deref(), &facts, cx))
            .flat_map(|w| w.text.lines().map(parts))
            .collect();
        if lines.is_empty() {
            return None;
        }
        let mut links = 0usize;
        let mut link = |title: SharedString, target: SharedString, alone: bool| {
            links += 1;
            let extension = section.extension.clone();
            let tip = target.clone();
            div()
                .id(("view-link", links))
                .cursor_pointer()
                .map(|d| match alone {
                    true => d
                        .w_full()
                        .py_1()
                        .flex()
                        .justify_center()
                        .rounded_sm()
                        .bg(theme::button_background())
                        .text_color(theme::button_foreground()),
                    false => d.text_color(theme::link_foreground()),
                })
                .tooltip(move |_, cx| ui::tooltip(tip.clone(), cx))
                .child(title)
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(ViewsEvent::Link {
                        extension: extension.clone(),
                        target: target.to_string(),
                    })
                }))
        };
        let lines: Vec<_> = (lines.into_iter())
            .map(|line| {
                let alone = line.len() == 1;
                let parts: Vec<AnyElement> = (line.into_iter())
                    .map(|part| match part {
                        Part::Text(text) => div().child(text).into_any_element(),
                        Part::Link { title, target } => {
                            link(title, target, alone).into_any_element()
                        }
                    })
                    .collect();
                div().w_full().flex().flex_wrap().children(parts)
            })
            .collect();
        let whole = div().px_3().py_2().flex().flex_col().gap_2();
        Some(whole.children(lines).into_any_element())
    }
}

#[derive(Debug, PartialEq)]
enum Part {
    Text(SharedString),
    Link {
        title: SharedString,
        target: SharedString,
    },
}

/// Problems come as part of a longer message; here they stand alone.
fn sentence(problem: &str) -> String {
    let mut chars = problem.trim().chars();
    let mut words: String = match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => return "It did not work.".into(),
    };
    if !words.ends_with(['.', '!', '?', '…']) {
        words.push('.');
    }
    words
}

/// The text and the `[title](target)` links of one line.
fn parts(line: &str) -> Vec<Part> {
    let mut parts = Vec::new();
    let text = |parts: &mut Vec<Part>, words: &str| {
        if !words.trim().is_empty() {
            parts.push(Part::Text(words.to_owned().into()));
        }
    };
    let mut rest = line;
    while let Some(middle) = rest.find("](") {
        let Some(start) = rest[..middle].rfind('[') else {
            break;
        };
        let Some(length) = rest[middle + 2..].find(')') else {
            break;
        };
        let end = middle + 2 + length;
        text(&mut parts, &rest[..start]);
        // A title in quotes may follow the target.
        let target = rest[middle + 2..end].split_whitespace().next();
        parts.push(Part::Link {
            title: rest[start + 1..middle].to_owned().into(),
            target: target.unwrap_or_default().to_owned().into(),
        });
        rest = &rest[end + 1..];
    }
    text(&mut parts, rest);
    parts
}

impl Render for ExtensionViews {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sections: Vec<AnyElement> = (0..self.sections.len())
            .map(|index| {
                let open = self.sections[index].open;
                let header = self.header(index, cx).into_any_element();
                let body = open.then(|| self.body(index, cx));
                div()
                    .flex()
                    .flex_col()
                    .map(|d| match open {
                        true => d.flex_1().min_h(scaled(80.)),
                        false => d.flex_none(),
                    })
                    .child(header)
                    .children(body)
                    .into_any_element()
            })
            .collect();
        div()
            .id("extension-views")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .text_size(scaled(13.))
            .children(sections)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(key: &str, open: Option<bool>) -> ViewItem {
        ViewItem {
            key: key.to_owned().into(),
            label: key.to_owned().into(),
            description: Default::default(),
            tooltip: Default::default(),
            open,
            context: String::new(),
            file: None,
            folder: false,
        }
    }

    fn items(items: Vec<ViewItem>) -> ViewItems {
        ViewItems {
            items,
            ..ViewItems::default()
        }
    }

    fn rows(tree: &Tree) -> Vec<(String, usize)> {
        let rows = tree.rows.iter();
        rows.map(|row| (tree.item(row).unwrap().key.to_string(), row.depth))
            .collect()
    }

    fn at(rows: &[(&str, usize)]) -> Vec<(String, usize)> {
        rows.iter().map(|(key, d)| (key.to_string(), *d)).collect()
    }

    #[test]
    fn a_problem_is_a_sentence() {
        assert_eq!(
            sentence("trust it first (Trust)"),
            "Trust it first (Trust)."
        );
        assert_eq!(sentence("The extension stopped."), "The extension stopped.");
        assert_eq!(sentence("étape ratée"), "Étape ratée.");
        assert_eq!(sentence("  "), "It did not work.");
    }

    #[test]
    fn branches_are_asked_for_as_they_open() {
        let mut tree = Tree::default();
        let root = || {
            items(vec![
                item("a", Some(true)),
                item("b", Some(false)),
                item("c", None),
            ])
        };
        assert_eq!(tree.take(&ROOT.into(), root()), ["a"], "only the open one");
        tree.take(&"a".into(), items(vec![item("a1", None)]));
        assert_eq!(rows(&tree), at(&[("a", 0), ("a1", 1), ("b", 0), ("c", 0)]));
        assert!(tree.wants("a") && !tree.wants("b") && tree.wants(ROOT));

        tree.toggled.insert("b".into(), true);
        tree.lay_out();
        assert!(tree.wants("b"));
        // Made anew: what the user opened stays open and is asked for too.
        assert_eq!(tree.take(&ROOT.into(), root()), ["a", "b"]);
        tree.toggled.insert("a".into(), false);
        tree.lay_out();
        assert_eq!(rows(&tree), at(&[("a", 0), ("b", 0), ("c", 0)]));

        // What is gone is forgotten, with all below it.
        tree.take(&ROOT.into(), items(vec![item("c", None)]));
        assert_eq!(tree.branches.len(), 1);
        assert!(tree.toggled.is_empty());
    }

    #[test]
    fn a_plugins_rows_become_a_tree() {
        let row = |depth: u32, label: &str, open: bool| PluginRow {
            depth,
            label: label.into(),
            open,
            click: (depth == 1).then(|| Click::Run(label.into())),
            ..PluginRow::default()
        };
        let all = || {
            vec![
                row(0, "a.rs", true),
                row(1, "same", false),
                row(1, "same", false),
                row(0, "b.rs", false),
                row(1, "same", false),
                row(0, "\u{202e}c", true),
            ]
        };
        let (made, clicks) = branches(all(), 3);
        assert_eq!(
            (clicks.len(), made[ROOT].more),
            (3, 3),
            "each has a key of its own"
        );
        let mut tree = Tree::default();
        tree.replace(made);
        let depths = |tree: &Tree| tree.rows.iter().map(|r| r.depth).collect::<Vec<_>>();
        assert_eq!(depths(&tree), [0, 1, 1, 0, 0]);
        let last = tree.item(&tree.rows[4]).unwrap();
        // Nothing below it, so nothing to open; and nothing hidden in its name.
        assert_eq!((last.open, &*last.label), (None, "\u{fffd}c"));

        // What the user opened is open in the next one too.
        let b = tree.item(&tree.rows[3]).unwrap().key.clone();
        tree.toggled.insert(b, true);
        tree.replace(branches(all(), 0).0);
        assert_eq!(depths(&tree), [0, 1, 1, 0, 1, 0]);
    }

    #[test]
    fn a_tree_that_holds_itself_ends() {
        let mut tree = Tree::default();
        tree.take(&ROOT.into(), items(vec![item("a", Some(true))]));
        tree.take(&"a".into(), items(vec![item("a", Some(true))]));
        assert_eq!(tree.rows.len(), 2);
    }

    #[test]
    fn links_are_found_in_a_line() {
        let text = |text: &str| Part::Text(text.to_owned().into());
        let link = |title: &str, target: &str| Part::Link {
            title: title.to_owned().into(),
            target: target.to_owned().into(),
        };
        assert_eq!(parts("[Open](command:a.b)"), [link("Open", "command:a.b")]);
        assert_eq!(
            parts("See [the docs](https://a.b \"Docs\") or [ask](command:c)."),
            [
                text("See "),
                link("the docs", "https://a.b"),
                text(" or "),
                link("ask", "command:c"),
                text("."),
            ]
        );
        assert_eq!(parts("a](b"), [text("a](b")]);
        assert_eq!(parts("[a](b"), [text("[a](b")]);
        assert!(parts("  ").is_empty());
    }
}
