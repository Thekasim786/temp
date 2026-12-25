//! The window layout around the editors.

mod actions;
mod activity_bar;
mod agent_panel;
mod child_process;
mod consent;
mod debug_console;
mod debug_view;
mod debugger;
mod diff_view;
mod drag;
mod extension_menus;
mod extension_page;
mod extension_pictures;
mod extension_secrets;
mod extension_views;
mod extensions;
mod extensions_view;
mod file_index;
mod file_tree;
mod fuzzy;
mod git_marks;
mod graph_view;
mod image_view;
mod inline_edit_view;
mod keybindings_editor;
mod language_servers;
mod layout;
mod markdown_preview;
pub mod menus;
mod outline_view;
mod output;
mod panel_tabs;
mod peek_view;
mod plugins;
mod prettier;
mod problems_view;
mod processes_view;
mod questions;
mod quick_input;
mod run_code;
mod search_view;
mod settings_view;
mod source_control;
mod tab_strip;
mod task_problems;
mod terminal_panel;
mod terminal_view;
mod untrusted_text;
mod web_page;
mod welcome;
mod workspace;

use std::sync::atomic::{AtomicBool, Ordering};

pub use actions::*;
pub use activity_bar::SidebarView;
pub use extensions::{init as init_extensions, load as load_extensions};
pub use language_servers::init as init_language_servers;

/// Creates the app-wide debugger (breakpoints are read in the background).
/// Collects what git and language servers say, for the Output view. Call at startup,
/// before them.
pub fn init_output(cx: &mut gpui::App) {
    output::Output::init(cx);
}

pub fn init_debugger(cx: &mut gpui::App) {
    debugger::Debugger::init(cx);
}
pub use workspace::{NEW_WINDOW, Workspace};

/// Applies the editor settings that live outside the views (word wrap, Git blame,
/// breadcrumbs and the like) from
/// settings.json. Call at startup and whenever the file changes. Returns what is wrong
/// with them, if anything; the rest is applied.
pub fn apply_editor_settings(settings: &settings::Settings) -> Option<String> {
    editor::set_word_wrap(editor::WordWrap::from_setting(
        settings.word_wrap(),
        settings.word_wrap_column(),
    ));
    workspace::apply_blame_settings(settings);
    diff_view::apply_settings(settings);
    workspace::file_style::apply_settings(settings);
    workspace::session::apply_settings(settings);
    workspace::custom_editors::apply_settings(settings);
    workspace::view_options::apply_settings(settings);
    workspace::outline::apply_settings(settings);
    file_tree::apply_settings(settings);
    workspace::apply_breadcrumb_settings(settings);
    let problem = apply_associations(settings);
    // At startup plugins are not read yet, and one of them may bring the language.
    let waits = || {
        let entries = ::plugins::folder().and_then(|folder| std::fs::read_dir(folder).ok());
        !PLUGINS_KNOWN.load(Ordering::Relaxed) && entries.is_some_and(|mut e| e.next().is_some())
    };
    problem.filter(|_| !waits())
}

/// Whether the plugins were read, and their languages are known.
pub(crate) static PLUGINS_KNOWN: AtomicBool = AtomicBool::new(false);

/// Applies `files.associations`. Gives what is wrong with it.
pub(crate) fn apply_associations(settings: &settings::Settings) -> Option<String> {
    let (associations, problem) = file_associations(settings.other.get("files.associations"));
    syntax::set_file_associations(associations);
    problem
}

/// `files.associations` ({"*.foo": "python"}): which file names are which language.
fn file_associations(
    value: Option<&serde_json::Value>,
) -> (Vec<(String, &'static syntax::LanguageDef)>, Option<String>) {
    let Some(value) = value else {
        return (Vec::new(), None);
    };
    let Some(map) = value.as_object() else {
        let problem = "\"files.associations\" must be an object like {\"*.foo\": \"python\"}";
        return (Vec::new(), Some(problem.into()));
    };
    let mut problem = None;
    let list = map
        .iter()
        .filter_map(|(pattern, language)| {
            // Only names are looked at: "**/*.foo" means the same as "*.foo".
            let name = pattern.strip_prefix("**/").unwrap_or(pattern);
            let id = language.as_str().unwrap_or_default();
            let found = syntax::all_languages().find(|l| lsp::registry::names_language(id, l.name));
            let wrong = if name.is_empty() || name.contains(['/', '\\']) {
                "patterns with folders are not supported"
            } else if let Some(found) = found {
                return Some((name.to_string(), found));
            } else {
                "the language is not known"
            };
            problem
                .get_or_insert_with(|| format!("\"files.associations\", \"{pattern}\": {wrong}"));
            None
        })
        .collect();
    (list, problem)
}

/// A tooltip with `title` and the keys that run `command` now, for `.tooltip(...)`. The
/// keys are looked up when it is shown.
pub(crate) fn command_tooltip(
    title: &'static str,
    command: &'static str,
) -> impl Fn(&mut gpui::Window, &mut gpui::App) -> gpui::AnyView + 'static {
    debug_assert!(keymap::command_index(command).is_some(), "{command}");
    move |_, cx| {
        let keymap = keymap::current(cx);
        let keys = keymap::command_index(command).and_then(|i| keymap.label_for(i));
        match keys {
            Some(keys) if !keys.is_empty() => ui::tooltip(format!("{title} ({keys})"), cx),
            _ => ui::tooltip(title, cx),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn associations_name_languages_as_vs_code_does() {
        let value = serde_json::json!({
            "*.foo": "python",
            "**/*.bar": "jsonc",
            "Zed": "Rust",
            "src/*.x": "rust",
            "*.y": "klingon",
            "*.z": 3,
        });
        let (list, problem) = file_associations(Some(&value));
        let mut names: Vec<_> = list.iter().map(|(p, l)| (p.as_str(), l.name)).collect();
        names.sort_unstable();
        assert_eq!(
            names,
            [("*.bar", "JSON"), ("*.foo", "Python"), ("Zed", "Rust")]
        );
        assert!(problem.unwrap().starts_with("\"files.associations\""));
        assert!(file_associations(Some(&3.into())).1.is_some());
        assert!(file_associations(None).0.is_empty());
    }

    #[test]
    fn every_language_has_an_id_and_an_icon() {
        for language in &syntax::LANGUAGES {
            assert!(
                lsp::registry::language_id(language.name).is_some(),
                "{}",
                language.name
            );
            for ext in language.extensions {
                let icon = ui::FileIcon::for_name(&format!("a.{ext}"));
                assert_ne!(icon, ui::FileIcon::for_name("a.unknown-kind"), "{ext}");
            }
        }
        for server in lsp::SERVERS {
            for name in server.languages {
                assert!(syntax::language_by_name(name).is_some(), "{name}");
            }
        }
    }
}
