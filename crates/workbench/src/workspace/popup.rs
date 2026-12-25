//! Menus that open where the user right-clicks: the editor's, and those of extensions'
//! views. One at a time; a click elsewhere or Escape closes it.

use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, MouseDownEvent, Pixels, Point, SharedString,
    Window, anchored, deferred, prelude::*,
};
use keymap::COMMANDS;
use lsp::registry;
use ui::theme::scaled;

use super::Workspace;
use super::extension_host::ExtensionCommand;
use crate::extension_menus::{self, MenuEntry};
use crate::language_servers::{Can, LanguageServers, RunOn};
use crate::menus;

pub(super) struct Popup {
    position: Point<Pixels>,
    items: Vec<Item>,
}

#[derive(Clone)]
enum Item {
    Separator,
    /// One of the editor's own commands, by id.
    Command(&'static str),
    Extension(MenuEntry, RunOn),
}

/// Entries of extensions, their groups apart.
fn grouped(entries: Vec<MenuEntry>, on: &RunOn) -> Vec<Item> {
    let mut items = Vec::new();
    let mut last: Option<String> = None;
    for entry in entries {
        if last.as_ref().is_some_and(|group| *group != entry.group) {
            items.push(Item::Separator);
        }
        last = Some(entry.group.clone());
        items.push(Item::Extension(entry, on.clone()));
    }
    items
}

/// The groups of the editor's own menu. The first are only there for what the language
/// servers of the file can do.
fn own_items(can: &Can, read_only: bool) -> Vec<Vec<&'static str>> {
    let mut go = Vec::new();
    if can.definition {
        go.extend([
            "editor.action.revealDefinition",
            "editor.action.peekDefinition",
        ]);
    }
    if can.type_definition {
        go.push("editor.action.goToTypeDefinition");
    }
    if can.implementation {
        go.push("editor.action.goToImplementation");
    }
    if can.references {
        go.push("editor.action.goToReferences");
    }
    let mut change = Vec::new();
    if !read_only {
        if can.rename {
            change.push("editor.action.rename");
        }
        change.push("editor.action.changeAll");
        change.push("editor.action.formatDocument");
        if can.actions {
            change.push("editor.action.quickFix");
        }
    }
    let clipboard = match read_only {
        true => vec!["editor.action.clipboardCopyAction"],
        false => vec![
            "editor.action.clipboardCutAction",
            "editor.action.clipboardCopyAction",
            "editor.action.clipboardPasteAction",
        ],
    };
    vec![go, change, clipboard]
}

impl Workspace {
    /// The menu of the code at `position` (its cursor is there already).
    pub(super) fn editor_menu(
        &mut self,
        editor: &Entity<Editor>,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        let code = editor.read(cx);
        let buffer = code.buffer().read(cx);
        let path = buffer.doc().path.clone();
        let language = registry::language_id(buffer.language_name()).unwrap_or("plaintext");
        let selected = !code.primary().is_empty();
        let read_only = code.is_read_only(cx);
        let servers = LanguageServers::global(cx);
        let can = servers.map(|servers| servers.read(cx).can(code.buffer().entity_id()));

        let mut groups: Vec<Vec<Item>> = Vec::new();
        let own = own_items(&can.unwrap_or_default(), read_only);
        groups.extend((own.into_iter()).map(|ids| ids.into_iter().map(Item::Command).collect()));
        if let Some(path) = path {
            let mut facts = extension_menus::of_file(&path, false, Some(language));
            for (key, is) in [
                ("editorHasSelection", selected),
                ("editorReadonly", read_only),
                ("editorTextFocus", true),
                ("editorFocus", true),
                ("textInputFocus", true),
            ] {
                facts.push((key, keymap::Fact::Is(is)));
            }
            // There is no row of buttons above the text for the ones of the title.
            let menus = ["editor/context", "editor/title/run", "editor/title"];
            let entries = extension_menus::entries(&menus, &facts, cx);
            groups.push(grouped(entries, &RunOn::File(path)));
        }
        groups.push(vec![Item::Command("workbench.action.showCommands")]);
        self.open_popup(position, groups, cx);
    }

    /// The menu of something of an extension, with its entries only.
    pub(super) fn extension_menu(
        &mut self,
        position: Point<Pixels>,
        entries: Vec<MenuEntry>,
        on: &RunOn,
        cx: &mut Context<Self>,
    ) {
        self.open_popup(position, vec![grouped(entries, on)], cx);
    }

    fn open_popup(
        &mut self,
        position: Point<Pixels>,
        groups: Vec<Vec<Item>>,
        cx: &mut Context<Self>,
    ) {
        let mut items = Vec::new();
        for group in groups.into_iter().filter(|group| !group.is_empty()) {
            if !items.is_empty() {
                items.push(Item::Separator);
            }
            items.extend(group);
        }
        self.popup = Some(Popup { position, items });
        cx.notify();
    }

    pub(super) fn close_popup(&mut self, cx: &mut Context<Self>) -> bool {
        let was_open = self.popup.take().is_some();
        if was_open {
            cx.notify();
        }
        was_open
    }

    fn choose_from_popup(&mut self, item: &Item, window: &mut Window, cx: &mut Context<Self>) {
        self.close_popup(cx);
        match item {
            Item::Separator => {}
            Item::Command(id) => {
                if let Some(action) = menus::build_action(id, cx) {
                    self.focus_active(window, cx);
                    window.dispatch_action(action, cx);
                }
            }
            Item::Extension(entry, on) => {
                let command = ExtensionCommand {
                    extension: entry.extension.clone(),
                    command: entry.command.clone(),
                };
                self.run_extension_on(&command, on, cx);
            }
        }
    }

    pub(super) fn render_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.popup.as_ref()?;
        let row = |index: usize, item: &Item, cx: &mut Context<Self>| {
            let (title, keys) = label(item, cx)?;
            let item = item.clone();
            let row = ui::menu_item(("popup-item", index), title, keys).on_click(cx.listener(
                move |this, _: &ClickEvent, window, cx| this.choose_from_popup(&item, window, cx),
            ));
            Some(row.into_any_element())
        };
        let mut rows = Vec::new();
        for (index, item) in popup.items.iter().enumerate() {
            rows.push(match row(index, item, cx) {
                Some(row) => row,
                None => ui::menu_separator().into_any_element(),
            });
        }
        let menu = ui::menu()
            .id("popup")
            .min_w(scaled(220.))
            .max_h(scaled(640.))
            .overflow_y_scroll()
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, _, cx| {
                this.close_popup(cx);
            }))
            .children(rows);
        let place = anchored().position(popup.position).snap_to_window();
        Some(
            deferred(place.child(ui::over_pages(menu)))
                .with_priority(2)
                .into_any_element(),
        )
    }

    pub(super) fn on_editor_menu(
        &mut self,
        editor: &Entity<Editor>,
        event: &EditorEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let EditorEvent::ContextMenu { position } = event {
            let (editor, position) = (editor.clone(), *position);
            // The editor is still handling its click.
            cx.defer_in(window, move |this, _, cx| {
                this.editor_menu(&editor, position, cx)
            });
        }
    }
}

/// The words of an item and its shortcut; none for a line between groups.
fn label(item: &Item, cx: &App) -> Option<(SharedString, SharedString)> {
    let keymap = keymap::current(cx);
    match item {
        Item::Separator => None,
        Item::Command(id) => {
            let index = keymap::command_index(id)?;
            let keys = keymap.label_for(index).cloned().unwrap_or_default();
            Some((COMMANDS[index].title.into(), keys))
        }
        Item::Extension(entry, _) => {
            let keys = keymap.label_for_id(&entry.command).cloned();
            Some((entry.title.clone(), keys.unwrap_or_default()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_offers_what_can_be_done() {
        let all = Can {
            definition: true,
            type_definition: true,
            implementation: true,
            references: true,
            rename: true,
            actions: true,
        };
        for id in own_items(&all, false).into_iter().flatten() {
            assert!(keymap::command_index(id).is_some(), "{id}");
        }
        let plain = own_items(&Can::default(), false);
        assert!(plain[0].is_empty());
        assert_eq!(
            plain[1],
            ["editor.action.changeAll", "editor.action.formatDocument"]
        );
        // Nothing that changes a text that can't be changed.
        let fixed = own_items(&all, true);
        assert!(fixed[1].is_empty());
        assert_eq!(fixed[2], ["editor.action.clipboardCopyAction"]);
    }
}
