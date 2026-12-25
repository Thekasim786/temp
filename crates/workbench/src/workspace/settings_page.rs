//! The Settings editor in the window: opening it, writing what it changes, and showing
//! what settings.json says.

use gpui::{Context, Entity, Window};
use serde_json::Value;

use super::*;
use crate::settings_view::{Kind, SETTINGS, SettingsEvent, SettingsView};

impl Workspace {
    pub(super) fn open_settings(
        &mut self,
        _: &OpenSettings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // A view shows in one place only, so an open one is switched to.
        let open = (self.all_tabs())
            .find(|t| matches!(t.kind, TabKind::Settings(_)))
            .map(|t| t.id);
        if let Some(id) = open {
            return self.activate_tab(id, window, cx);
        }
        let view = cx.new(SettingsView::new);
        let subscription = cx.subscribe_in(&view, window, Self::on_settings_event);
        self.push_tab(TabKind::Settings(view), Some(subscription), window, cx);
        self.refresh_settings_page(cx);
    }

    pub(super) fn open_settings_file(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match Settings::path() {
            // A missing file opens empty and is created on first save.
            Some(path) => self.open_path(&path, window, cx),
            None => self.show_message("This system has no configuration folder.".into(), cx),
        }
    }

    fn settings_page(&self) -> Option<Entity<SettingsView>> {
        self.all_tabs().find_map(|t| match &t.kind {
            TabKind::Settings(view) => Some(view.clone()),
            _ => None,
        })
    }

    /// Shows what the file says now, if the page is open.
    pub(super) fn refresh_settings_page(&mut self, cx: &mut Context<Self>) {
        if self.settings_page().is_none() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let (settings, problem) = cx.background_spawn(async { Settings::load() }).await;
            this.update(cx, |this, cx| {
                if let Some(problem) = problem {
                    this.show_message(problem, cx);
                }
                this.show_on_settings_page(&settings, cx);
            })
            .ok();
        })
        .detach();
    }

    pub(super) fn show_on_settings_page(&mut self, settings: &Settings, cx: &mut Context<Self>) {
        if let Some(page) = self.settings_page() {
            page.update(cx, |page, cx| page.show(settings.values(), cx));
        }
    }

    fn on_settings_event(
        &mut self,
        _: &Entity<SettingsView>,
        event: &SettingsEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SettingsEvent::Set { key, value } => {
                self.change_setting(key, value.clone(), window, cx)
            }
            SettingsEvent::Ask { index, now } => {
                self.ask_for_setting(*index, now.clone(), window, cx)
            }
            SettingsEvent::OpenFile => self.open_settings_file(window, cx),
        }
    }

    /// Writes one setting (`None` removes it) and applies the file.
    fn change_setting(
        &mut self,
        key: &'static str,
        value: Option<Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.spawn_in(window, async move |this, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut set = Ok(());
                    Settings::update(|s| set = s.set_value(key, value))?;
                    set
                })
                .await;
            this.update_in(cx, |this, window, cx| match result {
                Ok(()) => this.reload_settings(window, cx),
                Err(err) => this.show_message(format!("Setting not saved: {err:#}"), cx),
            })
            .ok();
        })
        .detach();
    }

    fn ask_for_setting(
        &mut self,
        index: usize,
        now: Option<Value>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let setting = &SETTINGS[index];
        match setting.kind {
            Kind::Theme => self.open_theme_picker(window, cx),
            Kind::Choice(values) => {
                let chosen = setting.chosen(now.as_ref());
                let items = (values.iter().enumerate())
                    .map(|(i, (_, name))| {
                        let detail = if i == chosen { "current" } else { "" };
                        (name.to_string(), detail.to_owned())
                    })
                    .collect();
                let answer = self.choose(items, setting.title.into(), window, cx);
                cx.spawn_in(window, async move |this, cx| {
                    let Some((value, _)) = answer.await.ok().and_then(|i| values.get(i)) else {
                        return;
                    };
                    this.update_in(cx, |this, window, cx| {
                        this.change_setting(setting.key, Some((*value).into()), window, cx)
                    })
                    .ok();
                })
                .detach();
            }
            Kind::Number { .. } | Kind::Text(_) => {
                let asking = Asking {
                    prompt: Some(format!("{}. {}.", setting.title, setting.about).into()),
                    initial: Some(setting.shown(now.as_ref()).to_string()),
                    confirm: "Set to",
                    confirm_empty: Some("Go back to the default"),
                    ..Asking::default()
                };
                let answer = self.ask(asking, window, cx);
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(typed) = answer.await else {
                        return;
                    };
                    this.update_in(cx, |this, window, cx| match setting.parse(&typed) {
                        Ok(value) => this.change_setting(setting.key, value, window, cx),
                        Err(problem) => this.show_message(problem, cx),
                    })
                    .ok();
                })
                .detach();
            }
            Kind::Toggle(_) | Kind::InFile => {}
        }
    }
}
