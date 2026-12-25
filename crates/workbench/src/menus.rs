//! The menu bar's contents, by VS Code command ID. Titles, actions and shortcut labels
//! come from `keymap::COMMANDS`, so menus always show the user's current shortcuts.
//! The same table builds the native macOS menu bar.

use gpui::{App, Menu, MenuItem};
use keymap::{COMMANDS, command_index};

pub enum Item {
    /// A VS Code command ID from `keymap::COMMANDS`.
    Command(&'static str),
    Separator,
}

pub struct MenuDef {
    pub name: &'static str,
    pub items: &'static [Item],
}

use Item::{Command as C, Separator as S};

pub static MENUS: &[MenuDef] = &[
    MenuDef {
        name: "File",
        items: &[
            C("workbench.action.files.newUntitledFile"),
            C("workbench.action.newWindow"),
            S,
            C("workbench.action.files.openFile"),
            C("workbench.action.files.openFolder"),
            C("git.clone"),
            C("workbench.action.openRecent"),
            S,
            C("workbench.action.files.save"),
            C("workbench.action.files.saveAs"),
            C("workbench.action.files.saveAll"),
            S,
            C("workbench.action.toggleAutoSave"),
            S,
            C("workbench.action.openSettings"),
            C("workbench.action.openGlobalKeybindings"),
            C("workbench.action.selectTheme"),
            S,
            C("workbench.action.files.revealActiveFileInWindows"),
            C("workbench.action.closeActiveEditor"),
            C("workbench.action.closeFolder"),
            C("workbench.action.closeWindow"),
            S,
            C("workbench.action.quit"),
        ],
    },
    MenuDef {
        name: "Edit",
        items: &[
            C("undo"),
            C("redo"),
            S,
            C("editor.action.clipboardCutAction"),
            C("editor.action.clipboardCopyAction"),
            C("editor.action.clipboardPasteAction"),
            S,
            C("actions.find"),
            C("editor.action.startFindReplaceAction"),
            S,
            C("editor.action.commentLine"),
            C("editor.action.blockComment"),
        ],
    },
    MenuDef {
        name: "Selection",
        items: &[
            C("editor.action.selectAll"),
            C("editor.action.smartSelect.expand"),
            C("editor.action.smartSelect.shrink"),
            S,
            C("editor.action.copyLinesUpAction"),
            C("editor.action.copyLinesDownAction"),
            C("editor.action.moveLinesUpAction"),
            C("editor.action.moveLinesDownAction"),
            C("editor.action.duplicateSelection"),
            S,
            C("editor.action.insertCursorAbove"),
            C("editor.action.insertCursorBelow"),
            C("editor.action.addSelectionToNextFindMatch"),
            C("editor.action.selectHighlights"),
        ],
    },
    MenuDef {
        name: "View",
        items: &[
            C("workbench.action.showCommands"),
            S,
            C("workbench.view.explorer"),
            C("workbench.view.search"),
            C("workbench.view.scm"),
            C("workbench.view.debug"),
            C("workbench.view.extensions"),
            S,
            C("workbench.action.toggleSidebarVisibility"),
            C("workbench.action.toggleAuxiliaryBar"),
            C("workbench.action.toggleFullScreen"),
            C("workbench.action.toggleZenMode"),
            S,
            C("workbench.action.splitEditorRight"),
            C("workbench.action.splitEditorDown"),
            C("workbench.action.toggleEditorGroupLayout"),
            C("workbench.action.evenEditorWidths"),
            S,
            C("workbench.action.zoomIn"),
            C("workbench.action.zoomOut"),
            C("workbench.action.zoomReset"),
            S,
            C("editor.action.toggleWordWrap"),
            C("editor.action.toggleStickyScroll"),
            C("editor.action.toggleMinimap"),
            C("editor.action.toggleRenderWhitespace"),
            C("errorLens.toggle"),
        ],
    },
    MenuDef {
        name: "Go",
        items: &[
            C("workbench.action.navigateBack"),
            C("workbench.action.navigateForward"),
            S,
            C("workbench.action.nextEditor"),
            C("workbench.action.previousEditor"),
            C("workbench.action.showAllEditors"),
            S,
            C("workbench.action.quickOpen"),
            C("workbench.action.gotoLine"),
            C("editor.action.jumpToBracket"),
            S,
            C("workbench.action.gotoSymbol"),
            C("editor.action.revealDefinition"),
            C("editor.action.goToReferences"),
        ],
    },
    MenuDef {
        name: "Run",
        items: &[
            C("workbench.action.debug.start"),
            C("workbench.action.debug.run"),
            C("workbench.action.debug.stop"),
            S,
            C("code-runner.run"),
            C("code-runner.stop"),
            S,
            C("editor.debug.action.toggleBreakpoint"),
        ],
    },
    MenuDef {
        name: "Terminal",
        items: &[
            C("workbench.action.terminal.new"),
            C("workbench.action.terminal.toggleTerminal"),
            S,
            C("workbench.action.tasks.runTask"),
            C("workbench.action.tasks.build"),
            C("workbench.action.tasks.reRunTask"),
            C("workbench.action.tasks.terminate"),
            S,
            C("workbench.action.tasks.configureTaskRunner"),
        ],
    },
    MenuDef {
        name: "Help",
        items: &[
            C("workbench.action.showWelcomePage"),
            S,
            C("workbench.action.showCommands"),
            C("workbench.action.openGlobalKeybindings"),
            C("workbench.action.openDefaultKeybindingsFile"),
            S,
            C("workbench.action.openProcessExplorer"),
        ],
    },
];

/// Builds the action for a command ID, or `None` if there is no such command.
pub fn build_action(id: &str, cx: &App) -> Option<Box<dyn gpui::Action>> {
    let command = &COMMANDS[command_index(id)?];
    let args = command.args.and_then(|a| serde_json::from_str(a).ok());
    cx.build_action(command.action, args).ok()
}

/// The native menu bar (macOS).
pub fn native_menus(cx: &App) -> Vec<Menu> {
    let mut menus = vec![Menu {
        name: "Knurl".into(),
        items: native_items(&[C("workbench.action.quit")], cx),
        disabled: false,
    }];
    menus.extend(MENUS.iter().map(|m| Menu {
        name: m.name.into(),
        items: native_items(m.items, cx),
        disabled: false,
    }));
    menus
}

fn native_items(items: &[Item], cx: &App) -> Vec<MenuItem> {
    items
        .iter()
        .filter_map(|item| match item {
            Item::Separator => Some(MenuItem::Separator),
            Item::Command(id) => {
                let command = &COMMANDS[command_index(id)?];
                let action = build_action(id, cx)?;
                Some(MenuItem::Action {
                    name: command.title.into(),
                    action,
                    os_action: None,
                    checked: false,
                    disabled: false,
                })
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_menu_command_exists() {
        for menu in MENUS {
            for item in menu.items {
                if let Item::Command(id) = item {
                    assert!(command_index(id).is_some(), "{} > {id}", menu.name);
                }
            }
        }
    }
}
