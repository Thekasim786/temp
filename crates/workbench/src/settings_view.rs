//! The Settings editor (Ctrl+,): the settings people change most, searchable, each with
//! what it does and what it is now. Everything else, and settings per language, are in
//! settings.json, which a button opens.
//!
//! The view changes nothing itself: it asks the workspace, which writes the file (its
//! comments stay) and applies it, and then shows what the file says.

use std::ops::Range;

use editor::{Editor, EditorEvent};
use gpui::{
    AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    ScrollStrategy, SharedString, Subscription, UniformListScrollHandle, Window, div, prelude::*,
    uniform_list,
};
use serde_json::{Map, Value};
use ui::code_font;
use ui::theme::{self, scaled};

use crate::actions::picker::{Confirm, SelectNext, SelectPrevious};
use crate::untrusted_text::clean;

const ROW_HEIGHT: f32 = 54.;

/// What a setting can be.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    /// On or off, and which without being set.
    Toggle(bool),
    /// One of several values, each with its name; the first is the default.
    Choice(&'static [(&'static str, &'static str)]),
    /// Whole numbers unless `fine`.
    Number {
        default: f64,
        min: f64,
        max: f64,
        fine: bool,
    },
    /// Any text; what stands for none.
    Text(&'static str),
    /// The color theme: it has a list of its own, with a preview.
    Theme,
    /// Too much for one line.
    InFile,
}

pub struct Setting {
    pub key: &'static str,
    pub title: &'static str,
    pub about: &'static str,
    pub kind: Kind,
}

const fn toggle(key: &'static str, title: &'static str, on: bool, about: &'static str) -> Setting {
    Setting {
        key,
        title,
        about,
        kind: Kind::Toggle(on),
    }
}

const fn number(
    key: &'static str,
    title: &'static str,
    [default, min, max]: [f64; 3],
    about: &'static str,
) -> Setting {
    Setting {
        key,
        title,
        about,
        kind: Kind::Number {
            default,
            min,
            max,
            fine: false,
        },
    }
}

const fn choice(
    key: &'static str,
    title: &'static str,
    values: &'static [(&'static str, &'static str)],
    about: &'static str,
) -> Setting {
    Setting {
        key,
        title,
        about,
        kind: Kind::Choice(values),
    }
}

pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "workbench.colorTheme",
        title: "Window: Color Theme",
        about: "The colors of the window and of code",
        kind: Kind::Theme,
    },
    Setting {
        key: "window.zoomLevel",
        title: "Window: Zoom Level",
        about: "The size of everything: 0 is normal, each step is 20% larger or smaller",
        kind: Kind::Number {
            default: 0.,
            min: settings::MIN_ZOOM_LEVEL as f64,
            max: settings::MAX_ZOOM_LEVEL as f64,
            fine: true,
        },
    },
    choice(
        "workbench.startupEditor",
        "Window: At Startup",
        &[("welcomePage", "Welcome page"), ("none", "Nothing")],
        "What a window without files shows",
    ),
    choice(
        "window.restoreWindows",
        "Window: Reopen Files",
        &[("all", "On"), ("none", "Off")],
        "A folder's files open again as they were when you last closed it",
    ),
    number(
        "editor.fontSize",
        "Editor: Font Size",
        [
            theme::FONT_SIZE as f64,
            code_font::MIN_SIZE as f64,
            code_font::MAX_SIZE as f64,
        ],
        "The size of code, in pixels",
    ),
    Setting {
        key: "editor.fontFamily",
        title: "Editor: Font Family",
        about: "The font of code. With several names, the first one installed is used",
        kind: Kind::Text(theme::FONT_FAMILY),
    },
    Setting {
        key: "editor.lineHeight",
        title: "Editor: Line Height",
        about: "0 follows the font size; below 8 multiplies it; from 8 on it is in pixels",
        kind: Kind::Number {
            default: 0.,
            min: 0.,
            max: 200.,
            fine: true,
        },
    },
    choice(
        "editor.wordWrap",
        "Editor: Word Wrap",
        &[
            ("off", "Off"),
            ("on", "At the window's edge"),
            ("wordWrapColumn", "At the column below"),
            ("bounded", "At whichever comes first"),
        ],
        "Whether long lines go on in the next row",
    ),
    number(
        "editor.wordWrapColumn",
        "Editor: Word Wrap Column",
        [80., 1., 10_000.],
        "Where lines wrap when Word Wrap goes by a column",
    ),
    number(
        "editor.tabSize",
        "Editor: Tab Size",
        [4., 1., 16.],
        "Spaces in one level of indentation, unless the file or .editorconfig says otherwise",
    ),
    toggle(
        "editor.insertSpaces",
        "Editor: Insert Spaces",
        true,
        "Tab inserts spaces, unless the file, its language or .editorconfig says otherwise",
    ),
    toggle(
        "editor.detectIndentation",
        "Editor: Detect Indentation",
        true,
        "Indents a file the way it is already indented",
    ),
    choice(
        "editor.renderWhitespace",
        "Editor: Show Spaces and Tabs",
        &[
            ("selection", "In the selection"),
            ("none", "Never"),
            ("boundary", "All but single spaces"),
            ("trailing", "At the ends of lines"),
            ("all", "Always"),
        ],
        "Marks for characters one can't see",
    ),
    toggle(
        "editor.guides.indentation",
        "Editor: Indentation Guides",
        true,
        "Thin lines at each level of indentation",
    ),
    toggle(
        "editor.stickyScroll.enabled",
        "Editor: Sticky Scroll",
        true,
        "The class and function you are in stay at the top while you scroll",
    ),
    number(
        "editor.stickyScroll.maxLineCount",
        "Editor: Sticky Scroll Lines",
        [5., 1., 20.],
        "How many lines stay at the top at most",
    ),
    toggle(
        "editor.minimap.enabled",
        "Editor: Minimap",
        false,
        "The shape of the whole file at the right edge, to see where you are and go elsewhere",
    ),
    Setting {
        key: "editor.rulers",
        title: "Editor: Rulers",
        about: "Vertical lines at these columns, for example [80, 100]",
        kind: Kind::InFile,
    },
    toggle(
        "breadcrumbs.enabled",
        "Editor: Breadcrumbs",
        true,
        "The file's folders, above the text",
    ),
    choice(
        "editor.autoClosingBrackets",
        "Editor: Close Brackets",
        &[
            ("languageDefined", "Before spaces and closing characters"),
            ("always", "Always"),
            ("beforeWhitespace", "Before spaces only"),
            ("never", "Never"),
        ],
        "Typing an opening bracket also writes its closing one",
    ),
    choice(
        "editor.autoClosingQuotes",
        "Editor: Close Quotes",
        &[
            ("languageDefined", "Before spaces and closing characters"),
            ("always", "Always"),
            ("beforeWhitespace", "Before spaces only"),
            ("never", "Never"),
        ],
        "Typing a quote also writes the closing one, except right after a word",
    ),
    choice(
        "editor.autoSurround",
        "Editor: Wrap the Selection",
        &[
            ("languageDefined", "With brackets and quotes"),
            ("brackets", "With brackets only"),
            ("quotes", "With quotes only"),
            ("never", "Never"),
        ],
        "Typing a bracket or quote with text selected puts the text between the pair",
    ),
    choice(
        "editor.autoClosingOvertype",
        "Editor: Type Over Closing Characters",
        &[
            ("auto", "Ones the editor wrote"),
            ("always", "Always"),
            ("never", "Never"),
        ],
        "Typing a closing bracket or quote right before the same one moves past it",
    ),
    choice(
        "editor.autoClosingDelete",
        "Editor: Delete Empty Pairs",
        &[
            ("auto", "Ones the editor wrote"),
            ("always", "Always"),
            ("never", "Never"),
        ],
        "Backspace between an empty pair deletes both halves",
    ),
    toggle(
        "editor.linkedEditing",
        "Editor: Rename Both Tags",
        false,
        "Changing one tag of a pair changes the other, in HTML and the like",
    ),
    toggle(
        "editor.formatOnSave",
        "Languages: Format on Save",
        false,
        "Formats a file when you save it by hand",
    ),
    choice(
        "editor.inlayHints.enabled",
        "Languages: Hints in the Text",
        &[("on", "On"), ("off", "Off")],
        "Types and parameter names that language servers add between the code",
    ),
    choice(
        "editor.occurrencesHighlight",
        "Languages: Mark Other Uses",
        &[("singleFile", "On"), ("off", "Off")],
        "Marks the other uses of the name the cursor is on",
    ),
    toggle(
        "editor.semanticHighlighting.enabled",
        "Languages: Colors by Meaning",
        true,
        "A language server tells parameters, constants and types apart, for finer colors",
    ),
    toggle(
        "editor.codeLens",
        "Languages: Code Lenses",
        true,
        "What a language server offers for a function, such as Run Test, after its line",
    ),
    toggle(
        "errorLens.enabled",
        "Languages: Problems After Lines",
        false,
        "Writes errors and warnings after the lines they are on",
    ),
    choice(
        "files.autoSave",
        "Files: Auto Save",
        &[
            ("off", "Off"),
            ("afterDelay", "After a delay"),
            ("onFocusChange", "When you leave the editor"),
            ("onWindowChange", "When you leave the window"),
        ],
        "Saves changed files by itself",
    ),
    number(
        "files.autoSaveDelay",
        "Files: Auto Save Delay",
        [1000., 100., 3_600_000.],
        "Milliseconds after your last change, when Auto Save waits for a delay",
    ),
    choice(
        "files.hotExit",
        "Files: Keep Unsaved Text",
        &[("onExit", "On"), ("off", "Off")],
        "Unsaved text comes back at the next start. When off, closing asks",
    ),
    toggle(
        "files.trimTrailingWhitespace",
        "Files: Trim Trailing Spaces",
        false,
        "Removes spaces at the ends of lines when saving",
    ),
    toggle(
        "files.insertFinalNewline",
        "Files: Final Newline",
        false,
        "Ends every file with a line break when saving",
    ),
    toggle(
        "explorer.autoReveal",
        "Explorer: Follow the Editor",
        true,
        "Shows the file you are editing in the tree",
    ),
    toggle(
        "explorer.confirmDragAndDrop",
        "Explorer: Ask Before Moving",
        true,
        "Asks before files are moved by dragging them",
    ),
    toggle(
        "diffEditor.renderSideBySide",
        "Source Control: Side by Side",
        true,
        "Shows the two versions of a file beside each other instead of in one column",
    ),
    toggle(
        "diffEditor.hideUnchangedRegions.enabled",
        "Source Control: Hide Unchanged Parts",
        false,
        "Folds away what is far from any change",
    ),
    toggle(
        "git.blame.editorDecoration.enabled",
        "Source Control: Blame After the Line",
        true,
        "Who last changed the line the cursor is on, written after it",
    ),
    toggle(
        "git.blame.statusBarItem.enabled",
        "Source Control: Blame in the Status Bar",
        true,
        "The same, at the bottom of the window",
    ),
    number(
        "terminal.integrated.fontSize",
        "Terminal: Font Size",
        [
            theme::FONT_SIZE as f64,
            code_font::MIN_SIZE as f64,
            code_font::MAX_SIZE as f64,
        ],
        "The size of text in the terminal, in pixels",
    ),
    number(
        "terminal.integrated.scrollback",
        "Terminal: Scrollback",
        [
            terminal::DEFAULT_SCROLLBACK as f64,
            0.,
            terminal::MAX_SCROLLBACK as f64,
        ],
        "Lines a new terminal keeps above the screen",
    ),
    toggle(
        "runCode.saveFileBeforeRun",
        "Run Code: Save First",
        true,
        "Saves the file before it runs: what runs is what is on disk",
    ),
];

impl Setting {
    /// The value as it counts, for people: a value that makes no sense is the default.
    pub fn shown(&self, value: Option<&Value>) -> SharedString {
        match self.kind {
            Kind::Toggle(_) => match self.is_on(value) {
                true => "On".into(),
                false => "Off".into(),
            },
            Kind::Choice(values) => values[self.chosen(value)].1.into(),
            Kind::Number { default, .. } => {
                let number = value.and_then(Value::as_f64).unwrap_or(default);
                // As it is in the file: enough digits for every number here.
                format!("{}", number as f32).into()
            }
            Kind::Text(none) => match value.and_then(Value::as_str) {
                Some(text) if !text.trim().is_empty() => clean(text).into_owned().into(),
                _ => none.into(),
            },
            Kind::Theme => match value.and_then(Value::as_str) {
                Some(name) => clean(name).into_owned().into(),
                None => theme::DEFAULT_THEME.into(),
            },
            Kind::InFile => "In settings.json\u{2026}".into(),
        }
    }

    fn is_on(&self, value: Option<&Value>) -> bool {
        let Kind::Toggle(default) = self.kind else {
            return false;
        };
        value.and_then(Value::as_bool).unwrap_or(default)
    }

    /// The place of the value among the choices.
    pub fn chosen(&self, value: Option<&Value>) -> usize {
        let Kind::Choice(values) = self.kind else {
            return 0;
        };
        let name = match value {
            Some(Value::String(name)) => name.as_str(),
            // Older settings are a plain yes or no.
            Some(Value::Bool(false)) => "off",
            _ => return 0,
        };
        // VS Code has kinds of "off" that are not offered here, but count as it.
        let name = if name.starts_with("off") { "off" } else { name };
        (values.iter())
            .position(|(value, _)| *value == name)
            .unwrap_or(0)
    }

    /// What was typed, as the value to write; `None` goes back to the default.
    pub fn parse(&self, typed: &str) -> Result<Option<Value>, String> {
        let typed = typed.trim();
        if typed.is_empty() {
            return Ok(None);
        }
        let Kind::Number { min, max, fine, .. } = self.kind else {
            return Ok(Some(typed.into()));
        };
        let number = typed.parse::<f64>().ok();
        let number = number.filter(|n| (min..=max).contains(n) && (fine || n.fract() == 0.));
        match number {
            Some(n) if n.fract() == 0. => Ok(Some((n as i64).into())),
            Some(n) => Ok(Some(n.into())),
            None => {
                let whole = if fine { "" } else { "whole " };
                Err(format!(
                    "{}: type a {whole}number from {min} to {max}.",
                    self.title
                ))
            }
        }
    }
}

pub enum SettingsEvent {
    /// Write this value, or remove the setting.
    Set {
        key: &'static str,
        value: Option<Value>,
    },
    /// Ask for the value of `SETTINGS[index]`, which is `now`.
    Ask {
        index: usize,
        now: Option<Value>,
    },
    OpenFile,
}

pub struct SettingsView {
    search: Entity<Editor>,
    values: Map<String, Value>,
    /// Places in [`SETTINGS`] that match the search.
    visible: Vec<usize>,
    selected: usize,
    scroll: UniformListScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<SettingsEvent> for SettingsView {}

impl Focusable for SettingsView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle.clone()
    }
}

impl SettingsView {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let search = cx.new(Editor::single_line);
        let subscription = cx.subscribe(&search, |this, search, event, cx| {
            if *event == EditorEvent::Edited {
                this.visible = matching(&search.read(cx).text());
                this.selected = 0;
                this.scroll.scroll_to_item(0, ScrollStrategy::Top);
                cx.notify();
            }
        });
        Self {
            search,
            values: Map::new(),
            visible: matching(""),
            selected: 0,
            scroll: UniformListScrollHandle::new(),
            _subscription: subscription,
        }
    }

    /// Shows what settings.json says now.
    pub fn show(&mut self, values: Map<String, Value>, cx: &mut Context<Self>) {
        if self.values != values {
            self.values = values;
            cx.notify();
        }
    }

    fn step(&mut self, by: isize, cx: &mut Context<Self>) {
        let last = self.visible.len().saturating_sub(1);
        self.selected = self.selected.saturating_add_signed(by).min(last);
        self.scroll
            .scroll_to_item(self.selected, ScrollStrategy::Nearest);
        cx.notify();
    }

    /// Turns a setting over, or asks for its value.
    fn change(&mut self, index: usize, cx: &mut Context<Self>) {
        let setting = &SETTINGS[index];
        let now = self.values.get(setting.key);
        cx.emit(match setting.kind {
            Kind::Toggle(_) => SettingsEvent::Set {
                key: setting.key,
                value: Some((!setting.is_on(now)).into()),
            },
            Kind::InFile => SettingsEvent::OpenFile,
            _ => SettingsEvent::Ask {
                index,
                now: now.cloned(),
            },
        });
    }

    fn row(&self, place: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let index = *self.visible.get(place)?;
        let setting = &SETTINGS[index];
        let value = self.values.get(setting.key);
        let on = setting.is_on(value);
        let toggle = matches!(setting.kind, Kind::Toggle(_));
        let control = div()
            .id(("setting-value", index))
            .flex_none()
            .max_w(scaled(260.))
            .px_2()
            .py_1()
            .rounded_sm()
            .border_1()
            .border_color(theme::input_border())
            .bg(match on {
                true => theme::button_background(),
                false => theme::input_background(),
            })
            .when(on, |d| d.text_color(theme::button_foreground()))
            .when(toggle, |d| d.w(scaled(44.)).flex().justify_center())
            .overflow_hidden()
            .whitespace_nowrap()
            .text_ellipsis()
            .cursor_pointer()
            .child(setting.shown(value))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.selected = place;
                this.change(index, cx)
            }));
        let reset = value.is_some().then(|| {
            div()
                .id(("setting-reset", index))
                .flex_none()
                .px_1()
                .rounded_sm()
                .cursor_pointer()
                .text_color(theme::muted_foreground())
                .hover(|d| d.bg(theme::list_hover()))
                .child("Reset")
                .tooltip(|_, cx| ui::tooltip("Remove it from settings.json", cx))
                .on_click(cx.listener(move |_, _: &ClickEvent, _, cx| {
                    cx.emit(SettingsEvent::Set {
                        key: setting.key,
                        value: None,
                    })
                }))
        });
        let line = || div().overflow_hidden().whitespace_nowrap().text_ellipsis();
        let row = div()
            .id(("setting", index))
            .h(scaled(ROW_HEIGHT))
            .w_full()
            .px_4()
            .flex()
            .items_center()
            .gap_3()
            .rounded_md()
            .when(place == self.selected, |d| d.bg(theme::list_hover()))
            // The line may be cut off, and people look for the name to write in the file.
            .tooltip(|_, cx| ui::tooltip(format!("{}\n{}", setting.about, setting.key), cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        line()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(setting.title),
                    )
                    .child(
                        line()
                            .text_color(theme::muted_foreground())
                            .child(setting.about),
                    ),
            )
            .children(reset)
            .child(control);
        Some(row.into_any_element())
    }
}

/// The settings with every word of `query` in their name, key or description.
fn matching(query: &str) -> Vec<usize> {
    let query = query.to_lowercase();
    let words: Vec<&str> = query.split_whitespace().collect();
    (SETTINGS.iter().enumerate())
        .filter(|(_, s)| {
            let text = format!("{} {} {}", s.title, s.key, s.about).to_lowercase();
            words.iter().all(|word| text.contains(word))
        })
        .map(|(index, _)| index)
        .collect()
}

impl Render for SettingsView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let count = self.visible.len();
        div()
            .key_context("QuickInput")
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.step(1, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.step(-1, cx)))
            .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                if let Some(&index) = this.visible.get(this.selected) {
                    this.change(index, cx);
                }
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme::background())
            .text_color(theme::foreground())
            .child(
                div()
                    .flex_none()
                    .p_3()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(
                        div()
                            .flex_1()
                            .h(scaled(26.))
                            .px_1()
                            .relative()
                            .child(self.search.clone()),
                    )
                    .child(
                        ui::button("open-settings-json", "Open settings.json", false).on_click(
                            cx.listener(|_, _: &ClickEvent, _, cx| {
                                cx.emit(SettingsEvent::OpenFile)
                            }),
                        ),
                    ),
            )
            .child(match count {
                0 => div()
                    .px_4()
                    .text_color(theme::muted_foreground())
                    .child("Nothing here matches. settings.json takes more settings than these.")
                    .into_any_element(),
                _ => ui::inset(uniform_list(
                    "settings-list",
                    count,
                    cx.processor(|this, range: Range<usize>, _, cx| {
                        range.filter_map(|i| this.row(i, cx)).collect::<Vec<_>>()
                    }),
                ))
                .track_scroll(&self.scroll)
                .flex_1()
                .min_h_0()
                .into_any_element(),
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setting(key: &str) -> &'static Setting {
        SETTINGS.iter().find(|s| s.key == key).unwrap()
    }

    #[test]
    fn the_table_makes_sense() {
        for (i, s) in SETTINGS.iter().enumerate() {
            assert!(SETTINGS[..i].iter().all(|t| t.key != s.key), "{}", s.key);
            assert!(s.about.len() < 100, "{} has to fit on a line", s.key);
            if let Kind::Number {
                default, min, max, ..
            } = s.kind
            {
                assert!((min..=max).contains(&default), "{}", s.key);
            }
        }
    }

    #[test]
    fn values_that_make_no_sense_show_as_the_default() {
        let show = |key: &str, value: Value| setting(key).shown(Some(&value)).to_string();
        assert_eq!(show("editor.formatOnSave", true.into()), "On");
        assert_eq!(show("editor.formatOnSave", "yes".into()), "Off");
        assert_eq!(show("files.autoSave", "afterDelay".into()), "After a delay");
        assert_eq!(show("files.autoSave", 7.into()), "Off");
        assert_eq!(show("editor.inlayHints.enabled", false.into()), "Off");
        assert_eq!(show("editor.inlayHints.enabled", true.into()), "On");
        assert_eq!(show("editor.fontSize", 15.5.into()), "15.5");
        assert_eq!(show("editor.fontFamily", " ".into()), theme::FONT_FAMILY);
        assert_eq!(setting("editor.tabSize").shown(None), "4");
    }

    #[test]
    fn typed_values_are_checked() {
        let size = setting("editor.tabSize");
        assert_eq!(size.parse(" 8 "), Ok(Some(8.into())));
        assert_eq!(size.parse(""), Ok(None));
        for wrong in ["x", "2.5", "0", "99", "NaN", "inf"] {
            assert!(size.parse(wrong).is_err(), "{wrong}");
        }
        let height = setting("editor.lineHeight");
        assert_eq!(height.parse("1.5"), Ok(Some(1.5.into())));
        let family = setting("editor.fontFamily");
        assert_eq!(family.parse("Fira Code"), Ok(Some("Fira Code".into())));
    }

    #[test]
    fn a_search_needs_every_word() {
        let keys = |query: &str| -> Vec<&str> {
            matching(query)
                .into_iter()
                .map(|i| SETTINGS[i].key)
                .collect()
        };
        assert_eq!(keys("").len(), SETTINGS.len());
        assert_eq!(
            keys("auto SAVE delay"),
            ["files.autoSaveDelay"],
            "the names of the choices don't count"
        );
        assert_eq!(
            keys("stickyScroll.max"),
            ["editor.stickyScroll.maxLineCount"]
        );
        assert!(keys("nothing like this").is_empty());
    }
}
