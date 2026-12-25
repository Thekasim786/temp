//! The web pages of extensions in this window: opening and closing them, keeping them where
//! they were drawn, and what they lead to.
//!
//! Pages lie above everything GPUI draws, so a question of the editor takes all of them away
//! as long as it is open, and menus are cut out of them: no page can cover or imitate either.

use extensions::programs;
use gpui::{AnyElement, WeakEntity};

use super::*;
use crate::extensions::Extensions;
use crate::language_servers::{LanguageServers, PageAsk, PageEvent, PageKey};
use crate::plugins::one_line;
use crate::web_page::{About, PageView, WebPageEvent};

/// Most pages in the window, and most that go on out of sight.
const MAX_PAGES: usize = 50;
const MAX_KEPT: usize = 5;
/// Most characters of a title kept with the session.
const MAX_SAVED_TITLE: usize = 120;

#[derive(Default)]
pub(super) struct WebPages {
    list: Vec<(PageKey, WeakEntity<PageView>)>,
}

/// A page of the last session, kept in its tab until its extension brings it back: when
/// the tab is first shown, so that nothing starts for tabs nobody looks at.
pub(super) struct AsleepPage {
    pub(super) page: ::session::Page,
    pub(super) focus_handle: FocusHandle,
    waking: Waking,
}

enum Waking {
    Not,
    Asked,
    /// Why it did not come back, in words for the user. `again`: it may when asked later
    /// (the folder was not trusted yet, say); if not, it is not kept with the session.
    Failed {
        why: SharedString,
        again: bool,
    },
}

impl AsleepPage {
    pub(super) fn new(page: ::session::Page, cx: &mut App) -> Self {
        Self {
            page,
            focus_handle: cx.focus_handle(),
            waking: Waking::Not,
        }
    }

    /// Whether it is kept with the session.
    fn may_come_back(&self) -> bool {
        !matches!(self.waking, Waking::Failed { again: false, .. })
    }
}

impl Workspace {
    pub(super) fn watch_web_pages(
        servers: &Entity<LanguageServers>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Subscription {
        cx.subscribe_in(servers, window, |this, _, event, window, cx| match event {
            PageEvent::Asked {
                key,
                access,
                acting,
                ask,
            } => this.page_asked(*key, *access, *acting, ask, window, cx),
            PageEvent::Gone { server } => {
                for page in this.web_pages.of(|key| key.server == *server) {
                    page.update(cx, |page, cx| page.end("The extension stopped.".into(), cx));
                }
                // Its pseudoterminals too: nobody writes to them any more.
                this.end_pseudo_terminals_of(*server, cx);
            }
            PageEvent::CustomDirty { server, tab, dirty } => {
                this.custom_dirty(*server, *tab, *dirty, cx)
            }
        })
    }

    fn page_asked(
        &mut self,
        key: PageKey,
        access: extensions::Access,
        acting: bool,
        ask: &PageAsk,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let PageAsk::Open {
            extension,
            view,
            title,
            view_type,
            beside,
            focus,
            retain,
            revive,
            custom,
        } = ask
        {
            // A page of the last session goes back into its tab, and only that one: the
            // tab must be waiting for this extension's page of this kind.
            let into = revive.map(|tab| {
                let (group, index) = self.find_tab(tab)?;
                let tab = &self.groups[group].tabs[index];
                match &tab.kind {
                    TabKind::Asleep(asleep)
                        if matches!(asleep.waking, Waking::Asked)
                            && asleep.page.extension == *extension
                            && Some(&asleep.page.view_type) == view_type.as_ref() =>
                    {
                        let focused = asleep.focus_handle.is_focused(window);
                        Some((tab.id, asleep.page.state.clone(), focused))
                    }
                    _ => None,
                }
            });
            if let Some(None) = into {
                if let Some(servers) = LanguageServers::global(cx) {
                    servers.read(cx).page_closed(key);
                }
                return;
            }
            let from = Extensions::global(cx)
                .and_then(|store| Some(store.read(cx).programs().get(extension)?.name.clone()));
            let folder = extensions::folder();
            let (Some(from), Some(folder), true) =
                (from, folder, self.web_pages.list.len() < MAX_PAGES)
            else {
                if let Some(servers) = LanguageServers::global(cx) {
                    servers.read(cx).page_closed(key);
                }
                return;
            };
            // The name of the editor it is for, as its tab has it.
            let editor = custom.map(|tab| match self.custom_tab(tab) {
                Some(custom) if custom.chosen.extension == *extension => custom.chosen.name.clone(),
                _ => SharedString::default(),
            });
            let mut within = programs::own_folders(&folder, access, extension);
            within.extend(self.root(cx));
            let about = About {
                key,
                extension: extension.clone().into(),
                from,
                access,
                title: one_line(title).into(),
                view_type: view_type
                    .as_deref()
                    .map(|v| SharedString::from(v.to_owned())),
                in_view: view.is_some(),
                custom: editor,
                retain: *retain,
                within,
            };
            let page = self.new_web_page(about, window, cx);
            // The editor of a file goes into the file's tab, if that waits for it; if not,
            // it is dropped, which closes it.
            if let Some(tab) = *custom {
                let kind = view_type.as_deref();
                self.take_custom_page(tab, extension, kind, &page, window, cx);
                return cx.notify();
            }
            if let Some(Some((tab, state, focused))) = into {
                page.update(cx, |page, _| page.restore_state(state));
                if let Some((group, index)) = self.find_tab(tab) {
                    let tab = &mut self.groups[group].tabs[index];
                    tab.kind = TabKind::Page(page.clone());
                    tab._subscription = None;
                    if focused {
                        window.focus(&page.focus_handle(cx), cx);
                    }
                }
                return cx.notify();
            }
            return match view {
                Some(_) => {
                    let views = self.extension_views.0.clone();
                    views.update(cx, |views, cx| views.add_page(key, page, cx));
                }
                None => self.open_web_page(page, acting, *beside, *focus, window, cx),
            };
        }
        let Some(page) = self.web_pages.of(|known| *known == key).pop() else {
            return;
        };
        match ask {
            PageAsk::Load {
                html,
                scripts,
                commands,
                roots,
            } => page.update(cx, |page, cx| {
                page.commands = *commands;
                page.load(html, *scripts, roots.clone(), cx);
            }),
            PageAsk::Post { json } => page.update(cx, |page, _| page.post(json.clone())),
            PageAsk::Title { title } => {
                page.update(cx, |page, _| page.about.title = one_line(title).into());
                cx.notify();
            }
            PageAsk::Show { focus } => {
                // Out of the blue it would take the user's place away.
                if let Some((group, index, _)) = self.web_page_tab(&page).filter(|_| acting) {
                    let before = self.group().id;
                    self.activate_in(group, index, window, cx);
                    if !focus {
                        self.focus_group(before, window, cx);
                    }
                }
            }
            PageAsk::Close => {
                // Forgotten first: the extension needs not be told.
                self.web_pages.list.retain(|(known, _)| *known != key);
                let custom = (self.web_page_tab(&page)).filter(|(group, index, _)| {
                    matches!(self.groups[*group].tabs[*index].kind, TabKind::Custom(_))
                });
                if let Some((_, _, id)) = custom {
                    self.custom_page_closed(id, window, cx);
                } else if let Some((group, index, _)) = self.web_page_tab(&page) {
                    self.remove_tabs_in(group, &[index], window, cx);
                }
                let views = self.extension_views.0.clone();
                views.update(cx, |views, cx| views.remove_page(key, cx));
                cx.notify();
            }
            PageAsk::TooMuch { why } => page.update(cx, |page, cx| page.end(why.into(), cx)),
            PageAsk::Open { .. } => {}
        }
    }

    fn new_web_page(
        &mut self,
        about: About,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<PageView> {
        let (key, from, extension) = (about.key, about.from.clone(), about.extension.clone());
        let in_view = about.in_view;
        let page = cx.new(|cx| PageView::new(about, window, cx));
        self.web_pages.list.push((key, page.downgrade()));
        cx.observe(&page, |_, _, cx| cx.notify()).detach();
        cx.observe_release(&page, move |this, _, cx| {
            let known = this.web_pages.list.iter().any(|(own, _)| *own == key);
            this.web_pages.list.retain(|(own, _)| *own != key);
            // The user closed it.
            if let Some(servers) = LanguageServers::global(cx).filter(|_| known) {
                servers.read(cx).page_closed(key);
            }
        })
        .detach();
        cx.subscribe_in(&page, window, move |this, page, event, window, cx| {
            let Some(servers) = LanguageServers::global(cx) else {
                return;
            };
            match event {
                WebPageEvent::Said { json, by_user } => {
                    if *by_user {
                        this.sync_extension_hosts(cx);
                    }
                    servers.update(cx, |servers, cx| servers.page_said(key, json, *by_user, cx));
                }
                WebPageEvent::Link(link) => {
                    let commands = page.read(cx).commands;
                    this.follow_page_link(&extension, &from, link, commands, window, cx);
                }
                // As a click elsewhere in the window would.
                WebPageEvent::Entered => {
                    this.close_popup(cx);
                    this.open_menu = None;
                    this.close_quick_input(true, window, cx);
                    if let Some(tree) = &this.file_tree {
                        tree.update(cx, |tree, cx| tree.close_menu(cx));
                    }
                    if let Some((view, _)) = &this.extensions_view {
                        view.update(cx, |view, cx| view.close_menu(cx));
                    }
                    if let Some((group, ..)) = this.web_page_tab(page)
                        && group != this.active_group
                    {
                        let id = this.groups[group].id;
                        this.focus_group(id, window, cx);
                    }
                    cx.notify();
                }
                // Views in the side bar are told as other views are.
                WebPageEvent::Seen { visible, active } => {
                    if !in_view {
                        servers.read(cx).page_seen(key, *visible, *active);
                    }
                }
                WebPageEvent::File(what) => this.custom_file_do(page, *what, window, cx),
            }
        })
        .detach();
        page
    }

    /// Shows a new page in a tab: at once if the user started it, else behind the others.
    fn open_web_page(
        &mut self,
        page: Entity<PageView>,
        acting: bool,
        beside: bool,
        focus: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let source = self.group().id;
        let tab = TabKind::Page(page.clone());
        if !acting {
            let from = page.read(cx).about.from.clone();
            self.place_tab(self.active_group, (tab, None));
            page.update(cx, |page, cx| page.stay_behind(cx));
            self.notify_message(format!("{from} opened a tab."), cx);
            return cx.notify();
        }
        let group = match beside {
            true => match self.layout.neighbor(source, Direction::Right) {
                Some(there) => self.group_index(there),
                None => self.new_group(source, Direction::Right),
            },
            false => None,
        };
        let group = group.unwrap_or(self.active_group);
        self.push_tab_in(group, tab, None, window, cx);
        if !focus {
            self.focus_group(source, window, cx);
        }
    }

    /// Asks the extension of the page asleep in tab `id` to bring it back, unless that was
    /// asked already.
    pub(super) fn wake_page(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some((group, index)) = self.find_tab(id) else {
            return;
        };
        let TabKind::Asleep(asleep) = &mut self.groups[group].tabs[index].kind else {
            return;
        };
        if matches!(
            asleep.waking,
            Waking::Asked | Waking::Failed { again: false, .. }
        ) {
            return;
        }
        let Some(servers) = LanguageServers::global(cx) else {
            let why = "Extensions are not available here.".into();
            asleep.waking = Waking::Failed { why, again: false };
            return cx.notify();
        };
        asleep.waking = Waking::Asked;
        let page = asleep.page.clone();
        let asked = servers.update(cx, |servers, cx| {
            servers.revive_page(&page.extension, &page, id, cx)
        });
        cx.spawn(async move |this, cx| {
            let answer = asked.await;
            this.update(cx, |this, cx| {
                let from = Extensions::global(cx)
                    .and_then(|store| {
                        Some(store.read(cx).programs().get(&page.extension)?.name.clone())
                    })
                    .unwrap_or_else(|| page.extension.clone().into());
                // One that came back has taken the tab.
                let Some((group, index)) = this.find_tab(id) else {
                    return;
                };
                let TabKind::Asleep(asleep) = &mut this.groups[group].tabs[index].kind else {
                    return;
                };
                asleep.waking = match answer {
                    Ok(true) => Waking::Failed {
                        why: format!("{from} said it brought the page back, but no page came.")
                            .into(),
                        again: true,
                    },
                    Ok(false) => Waking::Failed {
                        why: format!("{from} can't bring this page back. Close the tab.").into(),
                        again: false,
                    },
                    Err(why) => Waking::Failed {
                        why: format!("This page of {from} can't come back now: {why}.").into(),
                        again: true,
                    },
                };
                this.session_changed(cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Shown until the page comes back, or when it can't.
    pub(super) fn render_asleep(&self, asleep: &AsleepPage, _: &App) -> AnyElement {
        let says = match &asleep.waking {
            Waking::Not | Waking::Asked => SharedString::from(format!(
                "Bringing back {}\u{2026}",
                one_line(&asleep.page.title)
            )),
            Waking::Failed { why, .. } => why.clone(),
        };
        div()
            .size_full()
            .p_8()
            .bg(theme::background())
            .text_color(theme::muted_foreground())
            .track_focus(&asleep.focus_handle)
            .child(says)
            .into_any_element()
    }

    /// A tab's page as it is kept with the session: one in a tab, whose extension can bring
    /// it back.
    pub(super) fn saved_page(&self, tab: &Tab, cx: &App) -> Option<::session::Page> {
        match &tab.kind {
            TabKind::Asleep(asleep) => asleep.may_come_back().then(|| asleep.page.clone()),
            TabKind::Page(page) => {
                let page = page.read(cx);
                let about = &page.about;
                let view_type = about.view_type.as_ref().filter(|_| !about.in_view)?;
                let servers = LanguageServers::global(cx)?;
                if !servers.read(cx).revives(&about.extension, view_type) {
                    return None;
                }
                // Too much is left behind, not cut: half of it would be no JSON.
                let state = page
                    .state()
                    .filter(|s| s.len() <= ::session::MAX_PAGE_STATE);
                Some(::session::Page {
                    extension: about.extension.to_string(),
                    view_type: view_type.to_string(),
                    // Kept short enough to be read back.
                    title: about.title.chars().take(MAX_SAVED_TITLE).collect(),
                    state: state.map(str::to_owned),
                })
            }
            _ => None,
        }
    }

    /// The tab of a page: its group, its index there and its id.
    fn web_page_tab(&self, page: &Entity<PageView>) -> Option<(usize, usize, u64)> {
        self.groups.iter().enumerate().find_map(|(group, g)| {
            let is = |tab: &Tab| match &tab.kind {
                TabKind::Page(own) => own == page,
                TabKind::Custom(custom) => custom.page.as_ref() == Some(page),
                _ => false,
            };
            let index = g.tabs.iter().position(is)?;
            Some((group, index, g.tabs[index].id))
        })
    }

    /// Where pages go is known once the frame is drawn (called on every render: without
    /// pages it does nothing).
    pub(super) fn settle_web_pages(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        ui::begin_frame();
        if self.web_pages.list.is_empty() {
            return;
        }
        for page in self.web_pages.of(|_| true) {
            page.read(cx).begin_frame();
        }
        let this = cx.weak_entity();
        window.defer(cx, move |window, cx| {
            this.update(cx, |this, cx| {
                let covered = this.questions.read(cx).is_open() || cx.has_active_drag();
                let above = ui::parts_above_pages();
                let pages = this.web_pages.of(|_| true);
                for page in &pages {
                    page.update(cx, |page, cx| page.settle(covered, &above, window, cx));
                }
                // Those unused longest first.
                let mut kept: Vec<_> = (pages.iter())
                    .filter_map(|page| Some((page.read(cx).kept_since()?, page)))
                    .collect();
                let over = kept.len().saturating_sub(MAX_KEPT);
                if over > 0 {
                    kept.sort_by_key(|(since, _)| *since);
                    for (_, page) in &kept[..over] {
                        page.update(cx, |page, _| page.drop_kept());
                    }
                }
            })
            .ok();
        });
    }
}

impl WebPages {
    fn of(&self, which: impl Fn(&PageKey) -> bool) -> Vec<Entity<PageView>> {
        (self.list.iter())
            .filter(|(key, _)| which(key))
            .filter_map(|(_, page)| page.upgrade())
            .collect()
    }
}
