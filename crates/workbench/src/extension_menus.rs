//! What extensions add to menus, and when: their conditions are tested on what extensions
//! told, the settings, and facts of the place the menu is for.
//!
//! A menu is worked out as it opens, never before.

use std::path::Path;

use ::extensions::Program;
use gpui::{App, SharedString};
use keymap::{Condition, Fact};

use crate::extensions::Extensions;
use crate::language_servers::LanguageServers;

/// Most entries of extensions in one menu.
const MAX_ENTRIES: usize = 50;

/// A command of an extension in a menu.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct MenuEntry {
    pub extension: SharedString,
    pub command: SharedString,
    pub title: SharedString,
    /// Entries of different groups are kept apart by a line.
    pub group: String,
    order: i64,
}

/// Facts of the place a menu is for.
pub(crate) type Facts = Vec<(&'static str, Fact)>;

/// The facts of a file or folder.
pub(crate) fn of_file(path: &Path, folder: bool, language: Option<&str>) -> Facts {
    let text = |text: String| Fact::Text(text);
    let part = |part: Option<&std::ffi::OsStr>| {
        part.map_or_else(String::new, |part| part.to_string_lossy().into_owned())
    };
    let extension = match path.extension() {
        Some(extension) if !folder => format!(".{}", extension.to_string_lossy()),
        _ => String::new(),
    };
    let mut facts = vec![
        ("explorerResourceIsFolder", Fact::Is(folder)),
        ("resourceSet", Fact::Is(true)),
        ("isFileSystemResource", Fact::Is(true)),
        ("resourceScheme", text("file".into())),
        ("resourcePath", text(path.to_string_lossy().into_owned())),
        ("resourceFilename", text(part(path.file_name()))),
        ("resourceExtname", text(extension)),
        (
            "resourceDirname",
            text(part(path.parent().map(Path::as_os_str))),
        ),
    ];
    if let Some(language) = language {
        facts.push(("resourceLangId", text(language.into())));
        facts.push(("editorLangId", text(language.into())));
    }
    facts
}

/// Tests conditions on `own` facts, and on those of the window and of extensions.
pub(crate) fn holds(condition: Option<&str>, own: &Facts, cx: &App) -> bool {
    let Some(condition) = condition else {
        return true;
    };
    // One that can't be read can't be said to hold.
    let Ok(condition) = Condition::parse(condition) else {
        return false;
    };
    let servers = LanguageServers::global(cx).map(|servers| servers.read(cx));
    condition.holds(&|key| {
        if let Some((_, fact)) = own.iter().find(|(known, _)| *known == key) {
            return Some(fact.clone());
        }
        if let Some(setting) = key.strip_prefix("config.") {
            return servers?.setting_fact(setting);
        }
        Some(match key {
            // Extensions run in a trusted folder on this computer, and nowhere else.
            "isWorkspaceTrusted" => Fact::Is(true),
            "workspaceFolderCount" => Fact::Text("1".into()),
            "workbenchState" => Fact::Text("folder".into()),
            "isWindows" => Fact::Is(cfg!(windows)),
            "isMac" => Fact::Is(cfg!(target_os = "macos")),
            "isLinux" => Fact::Is(cfg!(target_os = "linux")),
            _ => return servers?.told_fact(key).cloned(),
        })
    })
}

/// `group@order`.
fn group_of(text: &str) -> (String, i64) {
    match text.rsplit_once('@') {
        Some((group, order)) => (group.into(), order.parse().unwrap_or(0)),
        None => (text.into(), 0),
    }
}

/// The entries extensions have in `menus`, in their order. A command is there once.
pub(crate) fn entries(menus: &[&str], own: &Facts, cx: &App) -> Vec<MenuEntry> {
    let Some(store) = Extensions::global(cx) else {
        return Vec::new();
    };
    let programs = store.read(cx).programs();
    if !programs.on() {
        return Vec::new();
    }
    let mut entries: Vec<MenuEntry> = Vec::new();
    for installed in programs.list.iter() {
        let program = &installed.program;
        for item in (program.menus.iter()).filter(|item| menus.contains(&item.menu.as_str())) {
            let known = |e: &MenuEntry| *e.command == item.command && *e.extension == installed.id;
            if entries.iter().any(known) || !holds(item.when.as_deref(), own, cx) {
                continue;
            }
            let title = program.commands.iter().find(|c| c.id == item.command);
            let (group, order) = group_of(&item.group);
            entries.push(MenuEntry {
                extension: installed.id.clone().into(),
                command: item.command.clone().into(),
                title: title.map(|c| c.title.clone()).unwrap_or_default().into(),
                group,
                order,
            });
        }
    }
    in_order(&mut entries);
    entries.truncate(MAX_ENTRIES);
    entries
}

/// As VS Code has them: "navigation" first, then the groups by name.
fn in_order(entries: &mut [MenuEntry]) {
    entries.sort_by(|a, b| {
        let later = |e: &MenuEntry| !matches!(e.group.as_str(), "navigation" | "inline");
        (later(a).cmp(&later(b)))
            .then_with(|| a.group.cmp(&b.group))
            .then_with(|| a.order.cmp(&b.order))
            .then_with(|| a.title.cmp(&b.title))
    });
}

/// Whether the command palette lists command `id` of `program`.
pub(crate) fn in_palette(program: &Program, id: &str, own: &Facts, cx: &App) -> bool {
    let mut said = (program.menus.iter())
        .filter(|item| item.menu == "commandPalette" && item.command == id)
        .peekable();
    said.peek().is_none() || said.any(|item| holds(item.when.as_deref(), own, cx))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_stand_in_their_groups() {
        let entry = |title: &str, group: &str| {
            let (group, order) = group_of(group);
            MenuEntry {
                extension: "a.b".into(),
                command: title.to_owned().into(),
                title: title.to_owned().into(),
                group,
                order,
            }
        };
        let mut all = [
            entry("e", ""),
            entry("d", "z"),
            entry("c", "1_run@10"),
            entry("b", "1_run@9"),
            entry("f", "1_run@x"),
            entry("a", "navigation@99"),
        ];
        in_order(&mut all);
        let titles: Vec<&str> = all.iter().map(|e| e.title.as_ref()).collect();
        assert_eq!(titles, ["a", "e", "f", "b", "c", "d"]);
    }

    #[test]
    fn a_folder_has_no_extension() {
        let get = |facts: &Facts, key: &str| {
            let found = facts.iter().find(|(known, _)| *known == key);
            found.map(|(_, fact)| fact.clone())
        };
        let text = |text: &str| Some(Fact::Text(text.into()));
        let folder = of_file(Path::new("a/site.html"), true, None);
        assert_eq!(get(&folder, "resourceExtname"), text(""));
        assert_eq!(get(&folder, "resourceFilename"), text("site.html"));
        let file = of_file(Path::new("a/site.html"), false, Some("html"));
        assert_eq!(get(&file, "resourceExtname"), text(".html"));
        assert_eq!(get(&file, "editorLangId"), text("html"));
        assert_eq!(get(&file, "resourceDirname"), text("a"));
    }
}
