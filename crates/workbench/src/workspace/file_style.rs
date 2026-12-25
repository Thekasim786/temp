//! How each open file is indented and tidied on save. From the weakest to the strongest:
//! the settings, what the file shows already, the project's `.editorconfig`, and what the
//! user picked for the file in the status bar.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, PoisonError, RwLock};

use editor::Buffer;
use gpui::{AppContext as _, Context, Entity, EntityId, Task, WeakEntity, Window};
use serde_json::{Map, Value};
use settings::editorconfig::{self, EditorConfig};
use text::indent::{Detected, FileStyle, Indent, detect};
use text::pairs::{AutoClose, Overtype, PairSettings, Surround};

use super::Workspace;
use super::refactor::QuickPurpose;
use crate::quick_input::{ListItem, Pick};

/// VS Code's setting for editing both tags of a pair at once. Off unless set.
const RENAME_TAGS: &str = "editor.linkedEditing";

/// The name the Error Lens extension uses. Off unless set.
const AFTER_LINES: &str = "errorLens.enabled";

/// The settings at the top level of settings.json, or in a language's `"[id]"` block.
#[derive(Clone, Debug, Default, PartialEq)]
struct Block {
    tab_size: Option<usize>,
    /// `None` inside: as wide as a tab.
    indent_size: Option<Option<usize>>,
    insert_spaces: Option<bool>,
    detect: Option<bool>,
    trim_trailing: Option<bool>,
    final_newline: Option<bool>,
    rename_tags: Option<bool>,
    auto_brackets: Option<AutoClose>,
    auto_quotes: Option<AutoClose>,
    surround: Option<Surround>,
    overtype: Option<Overtype>,
    pair_delete: Option<Overtype>,
}

impl Block {
    fn read(map: &Map<String, Value>) -> Self {
        let flag = |key: &str| map.get(key).and_then(Value::as_bool);
        let word = |key: &str| map.get(key).and_then(Value::as_str);
        let columns = |key: &str| {
            let n = usize::try_from(map.get(key)?.as_u64()?).ok()?;
            (1..=text::indent::MAX_INDENT).contains(&n).then_some(n)
        };
        Self {
            tab_size: columns("editor.tabSize"),
            indent_size: match map.get("editor.indentSize") {
                Some(Value::String(s)) if s == "tabSize" => Some(None),
                _ => columns("editor.indentSize").map(Some),
            },
            insert_spaces: flag("editor.insertSpaces"),
            detect: flag("editor.detectIndentation"),
            trim_trailing: flag("files.trimTrailingWhitespace"),
            final_newline: flag("files.insertFinalNewline"),
            rename_tags: flag(RENAME_TAGS),
            auto_brackets: word("editor.autoClosingBrackets").map(AutoClose::parse),
            auto_quotes: word("editor.autoClosingQuotes").map(AutoClose::parse),
            surround: word("editor.autoSurround").map(Surround::parse),
            overtype: word("editor.autoClosingOvertype").map(Overtype::parse),
            pair_delete: word("editor.autoClosingDelete").map(Overtype::parse),
        }
    }

    /// What is not set here is taken from `other`.
    fn or(self, other: &Self) -> Self {
        Self {
            tab_size: self.tab_size.or(other.tab_size),
            indent_size: self.indent_size.or(other.indent_size),
            insert_spaces: self.insert_spaces.or(other.insert_spaces),
            detect: self.detect.or(other.detect),
            trim_trailing: self.trim_trailing.or(other.trim_trailing),
            final_newline: self.final_newline.or(other.final_newline),
            rename_tags: self.rename_tags.or(other.rename_tags),
            auto_brackets: self.auto_brackets.or(other.auto_brackets),
            auto_quotes: self.auto_quotes.or(other.auto_quotes),
            surround: self.surround.or(other.surround),
            overtype: self.overtype.or(other.overtype),
            pair_delete: self.pair_delete.or(other.pair_delete),
        }
    }
}

/// What a language needs unless the user says otherwise for it.
fn usual(language: Option<&str>) -> Block {
    let tabs = Block {
        insert_spaces: Some(false),
        ..Block::default()
    };
    match language {
        Some("go") => tabs,
        // Make refuses recipes that are indented with spaces, whatever else is in the file.
        Some("makefile") => Block {
            detect: Some(false),
            ..tabs
        },
        // YAML forbids tabs.
        Some("yaml") => Block {
            insert_spaces: Some(true),
            tab_size: Some(2),
            ..Block::default()
        },
        _ => Block::default(),
    }
}

#[derive(Clone, Default)]
struct Choices {
    general: Block,
    languages: HashMap<String, Block>,
}

impl Choices {
    fn read(settings: &Map<String, Value>) -> Self {
        let languages = settings
            .iter()
            .filter_map(|(key, value)| {
                let id = key.strip_prefix('[')?.strip_suffix(']')?;
                Some((id.to_owned(), Block::read(value.as_object()?)))
            })
            .collect();
        Self {
            general: Block::read(settings),
            languages,
        }
    }

    fn style(
        &self,
        language: Option<&str>,
        detected: Option<Detected>,
        config: EditorConfig,
    ) -> FileStyle {
        let own = language.and_then(|id| self.languages.get(id)).cloned();
        let block = own
            .unwrap_or_default()
            .or(&usual(language))
            .or(&self.general);
        let mut tab_width = block.tab_size.unwrap_or(Indent::default().tab_width());
        let mut size = block.indent_size.flatten().unwrap_or(tab_width);
        let mut tabs = block.insert_spaces == Some(false);
        if block.detect != Some(false)
            && let Some(found) = detected
        {
            tabs = found.tabs;
            if tabs {
                size = tab_width;
            } else if let Some(n) = found.size {
                (size, tab_width) = (n, n);
            }
        }
        tabs = config.tabs.unwrap_or(tabs);
        tab_width = config.tab_width.unwrap_or(tab_width);
        size = match config.indent_size {
            Some(n) => n,
            // The project says tabs and no more: one per level.
            None if config.tabs == Some(true) => tab_width,
            None => size,
        };
        FileStyle {
            indent: Indent::new(tabs, size, tab_width),
            trim_trailing: (config.trim_trailing).unwrap_or(block.trim_trailing == Some(true)),
            final_newline: (config.final_newline).unwrap_or(block.final_newline == Some(true)),
            crlf: config.crlf,
            rename_tags: block.rename_tags == Some(true),
            pairs: PairSettings {
                brackets: block.auto_brackets.unwrap_or_default(),
                quotes: block.auto_quotes.unwrap_or_default(),
                surround: block.surround.unwrap_or_default(),
                overtype: block.overtype.unwrap_or_default(),
                delete: block.pair_delete.unwrap_or_default(),
            },
        }
    }
}

static CHOICES: LazyLock<RwLock<Arc<Choices>>> = LazyLock::new(RwLock::default);

/// Takes over the settings; files that are open follow with [`Workspace::restyle_all`].
pub(crate) fn apply_settings(settings: &settings::Settings) {
    let choices = Arc::new(Choices::read(&settings.other));
    *CHOICES.write().unwrap_or_else(PoisonError::into_inner) = choices;
    let after_lines = settings.other.get(AFTER_LINES).and_then(Value::as_bool);
    editor::set_problems_after_lines(after_lines == Some(true));
}

/// A document whose style is known or being found out.
pub(super) struct Styled {
    pub(super) buffer: WeakEntity<Buffer>,
    path: Option<PathBuf>,
    language: &'static str,
    _task: Task<()>,
}

impl Workspace {
    /// Finds out how the document is to be written, if it is new here or has another name
    /// or language now.
    pub(super) fn style_file(&mut self, buffer: &Entity<Buffer>, cx: &mut Context<Self>) {
        let b = buffer.read(cx);
        let (path, language) = (b.doc().path.clone(), b.language_name());
        let known = self.styled.get(&buffer.entity_id());
        if b.is_read_only() || known.is_some_and(|s| s.path == path && s.language == language) {
            return;
        }
        let rope = b.doc().rope.clone();
        let choices = CHOICES
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let weak = buffer.downgrade();
        let task = cx.spawn({
            let (path, weak) = (path.clone(), weak.clone());
            async move |_, cx| {
                let style = cx
                    .background_spawn(async move {
                        let config = path.as_deref().map(editorconfig::for_file);
                        choices.style(
                            lsp::registry::language_id(language),
                            detect(&rope),
                            config.unwrap_or_default(),
                        )
                    })
                    .await;
                weak.update(cx, |b, cx| b.set_style(style, cx)).ok();
            }
        });
        self.styled.retain(|_, s| s.buffer.upgrade().is_some());
        self.styled.insert(
            buffer.entity_id(),
            Styled {
                buffer: weak,
                path,
                language,
                _task: task,
            },
        );
    }

    /// Finds it out again for every open document: the settings or an `.editorconfig`
    /// changed.
    pub(super) fn restyle_all(&mut self, cx: &mut Context<Self>) {
        let open: Vec<Entity<Buffer>> = std::mem::take(&mut self.styled)
            .into_values()
            .filter_map(|s| s.buffer.upgrade())
            .collect();
        for buffer in &open {
            self.style_file(buffer, cx);
        }
    }

    /// Turns problems written after their lines on or off, and remembers it.
    pub(super) fn toggle_problems_after_lines(&mut self, cx: &mut Context<Self>) {
        let on = !editor::problems_after_lines();
        editor::set_problems_after_lines(on);
        self.save_setting(
            move |s| {
                s.other.insert(AFTER_LINES.into(), on.into());
            },
            cx,
        );
        cx.refresh_windows();
    }

    /// Turns renaming both tags of a pair on or off, and remembers it.
    pub(super) fn toggle_tag_renaming(&mut self, cx: &mut Context<Self>) {
        let mut choices = CHOICES.write().unwrap_or_else(PoisonError::into_inner);
        let on = choices.general.rename_tags != Some(true);
        let mut changed = Choices::clone(&choices);
        changed.general.rename_tags = Some(on);
        *choices = Arc::new(changed);
        drop(choices);
        self.restyle_all(cx);
        self.save_setting(
            move |s| {
                s.other.insert(RENAME_TAGS.into(), on.into());
            },
            cx,
        );
        let state = if on { "together" } else { "one at a time" };
        self.show_message(format!("Tags of a pair are renamed {state}."), cx);
    }

    /// The list behind the indentation in the status bar.
    pub(super) fn indentation_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(editor) = self.active_editor(cx) else {
            return self.show_message("Open a file to change its indentation.".into(), cx);
        };
        let buffer = editor.read(cx).buffer().clone();
        if let Some(why) = buffer.read(cx).why_read_only() {
            return self.show_message(why.into(), cx);
        }
        let current = buffer.read(cx).style().indent;
        let mut choices = vec![None];
        choices.extend([2, 4, 8].map(|n| Some(Indent::spaces(n))));
        choices.extend([2, 4, 8].map(|n| Some(Indent::tabs(n))));
        let items = choices
            .iter()
            .enumerate()
            .map(|(i, choice)| ListItem {
                label: match choice {
                    None => "Automatic".into(),
                    Some(indent) => label(*indent).into(),
                },
                detail: match choice {
                    None => "from .editorconfig, the file itself, or the settings".into(),
                    Some(indent) if *indent == current => "current".into(),
                    Some(_) => Default::default(),
                },
                tag: None,
                pick: Pick::Item(i),
            })
            .collect();
        let title = "What Tab inserts in this file from now on".to_owned();
        self.open_quick_list(items, title, window, cx);
        self.quick_purpose = Some(QuickPurpose::Indentation { buffer, choices });
    }
}

/// The indentation, for the status bar.
pub(super) fn label(indent: Indent) -> String {
    if !indent.tabs {
        return format!("Spaces: {}", indent.size());
    }
    let width = indent.tab_width();
    match indent.size() {
        size if size == width => format!("Tabs: {width} wide"),
        size => format!("Tabs: {width} wide, {size} per level"),
    }
}

pub(super) type StyledFiles = HashMap<EntityId, Styled>;

#[cfg(test)]
mod tests {
    use super::*;

    fn choices(json: &str) -> Choices {
        Choices::read(
            serde_json::from_str::<Value>(json)
                .unwrap()
                .as_object()
                .unwrap(),
        )
    }

    const TWO: Option<Detected> = Some(Detected {
        tabs: false,
        size: Some(2),
    });
    const NOTHING: EditorConfig = EditorConfig {
        tabs: None,
        indent_size: None,
        tab_width: None,
        trim_trailing: None,
        final_newline: None,
        crlf: None,
    };

    #[test]
    fn each_source_wins_over_the_weaker_ones() {
        let none = choices("{}");
        let indent =
            |c: &Choices, language, detected, config| c.style(language, detected, config).indent;
        assert_eq!(indent(&none, None, None, NOTHING), Indent::spaces(4));
        assert_eq!(indent(&none, Some("rust"), TWO, NOTHING), Indent::spaces(2));
        assert_eq!(indent(&none, Some("go"), None, NOTHING), Indent::tabs(4));
        assert_eq!(
            indent(&none, Some("yaml"), None, NOTHING),
            Indent::spaces(2)
        );
        // A Makefile needs tabs even where spaces line things up.
        assert_eq!(
            indent(&none, Some("makefile"), TWO, NOTHING),
            Indent::tabs(4)
        );

        let mine = choices(
            r#"{ "editor.tabSize": 8, "editor.insertSpaces": false,
                 "files.trimTrailingWhitespace": true,
                 "[python]": { "editor.tabSize": 3, "editor.insertSpaces": true,
                               "editor.detectIndentation": false,
                               "files.trimTrailingWhitespace": false } }"#,
        );
        assert_eq!(indent(&mine, Some("rust"), None, NOTHING), Indent::tabs(8));
        assert_eq!(
            indent(&mine, Some("python"), TWO, NOTHING),
            Indent::spaces(3)
        );
        assert!(mine.style(None, None, NOTHING).trim_trailing);
        assert!(!mine.style(Some("python"), None, NOTHING).trim_trailing);

        let project = EditorConfig {
            tabs: Some(false),
            indent_size: Some(6),
            trim_trailing: Some(false),
            final_newline: Some(true),
            ..NOTHING
        };
        let style = mine.style(Some("go"), TWO, project);
        assert_eq!((style.indent.tabs, style.indent.size()), (false, 6));
        assert!(!style.trim_trailing && style.final_newline);
        let tabs = EditorConfig {
            tabs: Some(true),
            ..NOTHING
        };
        let found = indent(&none, None, TWO, tabs);
        assert!(found.tabs && found.unit() == "\t");
    }

    #[test]
    fn settings_that_make_no_sense_are_left_out() {
        let odd = choices(
            r#"{ "editor.tabSize": 0, "editor.insertSpaces": "no", "editor.indentSize": 1e9,
                 "[rust]": 5, "[go": { "editor.tabSize": 2 } }"#,
        );
        assert_eq!(odd.style(Some("rust"), None, NOTHING), FileStyle::default());
        let sizes = choices(r#"{ "editor.tabSize": 8, "editor.indentSize": 4 }"#);
        assert_eq!(
            sizes.style(None, None, NOTHING).indent,
            Indent::new(false, 4, 8)
        );
    }

    #[test]
    fn labels_say_what_tab_does() {
        assert_eq!(label(Indent::spaces(2)), "Spaces: 2");
        assert_eq!(label(Indent::tabs(8)), "Tabs: 8 wide");
        assert_eq!(label(Indent::new(true, 4, 8)), "Tabs: 8 wide, 4 per level");
    }
}
