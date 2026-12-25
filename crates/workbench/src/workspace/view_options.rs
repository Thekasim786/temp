//! The settings for how text looks and for what editors draw beside it: the font,
//! guides, blanks, rulers and sticky scroll, under VS Code's names. A value that makes no sense counts as not set.

use editor::{MAX_RULERS, ViewOptions, Whitespace, set_view_options, view_options};
use gpui::Context;
use serde_json::{Map, Value};

use super::Workspace;

const FONT_FAMILY: &str = "editor.fontFamily";
const FONT_SIZE: &str = "editor.fontSize";
const LINE_HEIGHT: &str = "editor.lineHeight";
const TERMINAL_FONT_SIZE: &str = "terminal.integrated.fontSize";
const GUIDES: &str = "editor.guides.indentation";
const ACTIVE_GUIDE: &str = "editor.guides.highlightActiveIndentation";
const WHITESPACE: &str = "editor.renderWhitespace";
const RULERS: &str = "editor.rulers";
const MINIMAP: &str = "editor.minimap.enabled";
const STICKY: &str = "editor.stickyScroll.enabled";
const STICKY_LINES: &str = "editor.stickyScroll.maxLineCount";
/// As in VS Code.
const MAX_STICKY_LINES: u64 = 20;
const MAX_RULER_COLUMN: u64 = 10_000;

fn read(map: &Map<String, Value>) -> ViewOptions {
    let default = ViewOptions::default();
    let flag = |key: &str| map.get(key).and_then(Value::as_bool);
    let whitespace = match map.get(WHITESPACE).and_then(Value::as_str) {
        Some("none") => Whitespace::None,
        Some("boundary") => Whitespace::Boundary,
        Some("selection") => Whitespace::Selection,
        Some("trailing") => Whitespace::Trailing,
        Some("all") => Whitespace::All,
        _ => default.whitespace,
    };
    let rulers = match map.get(RULERS) {
        // A column, or an object with one and a color, which is not used.
        Some(Value::Array(list)) => (list.iter())
            .filter_map(|v| v.as_u64().or_else(|| v.get("column")?.as_u64()))
            .filter(|column| (1..=MAX_RULER_COLUMN).contains(column))
            .take(MAX_RULERS)
            .map(|column| column as usize)
            .collect(),
        _ => Vec::new(),
    };
    let lines = (map.get(STICKY_LINES).and_then(Value::as_u64)).map_or(default.sticky_lines, |n| {
        n.clamp(1, MAX_STICKY_LINES) as usize
    });
    ViewOptions {
        guides: flag(GUIDES).unwrap_or(default.guides),
        // Also "always", for bracket pairs, which have no guides here.
        active_guide: flag(ACTIVE_GUIDE).unwrap_or(default.active_guide),
        whitespace,
        rulers,
        minimap: flag(MINIMAP).unwrap_or(default.minimap),
        sticky_lines: if flag(STICKY) == Some(false) {
            0
        } else {
            lines
        },
    }
}

pub(crate) fn apply_settings(settings: &settings::Settings) {
    set_view_options(read(&settings.other));
    let number = |key: &str| settings.other.get(key).and_then(Value::as_f64);
    let family = settings.other.get(FONT_FAMILY).and_then(Value::as_str);
    ui::code_font::set(
        family.unwrap_or_default(),
        number(FONT_SIZE),
        number(LINE_HEIGHT).unwrap_or(0.),
        number(TERMINAL_FONT_SIZE),
    );
}

impl Workspace {
    pub(super) fn toggle_sticky_scroll(&mut self, cx: &mut Context<Self>) {
        let mut options = ViewOptions::clone(&view_options());
        let on = options.sticky_lines == 0;
        options.sticky_lines = if on {
            ViewOptions::default().sticky_lines
        } else {
            0
        };
        self.change_view(options, STICKY, on.into(), cx);
    }

    pub(super) fn toggle_minimap(&mut self, cx: &mut Context<Self>) {
        let mut options = ViewOptions::clone(&view_options());
        options.minimap = !options.minimap;
        let on = options.minimap;
        self.change_view(options, MINIMAP, on.into(), cx);
    }

    /// Marks every blank, or none.
    pub(super) fn toggle_whitespace(&mut self, cx: &mut Context<Self>) {
        let mut options = ViewOptions::clone(&view_options());
        let all = options.whitespace != Whitespace::All;
        options.whitespace = if all {
            Whitespace::All
        } else {
            Whitespace::None
        };
        let value = if all { "all" } else { "none" };
        self.change_view(options, WHITESPACE, value.into(), cx);
    }

    fn change_view(
        &mut self,
        options: ViewOptions,
        key: &'static str,
        value: Value,
        cx: &mut Context<Self>,
    ) {
        set_view_options(options);
        self.save_setting(
            move |s| {
                s.other.insert(key.into(), value);
            },
            cx,
        );
        cx.refresh_windows();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn options(json: &str) -> ViewOptions {
        read(&serde_json::from_str(json).unwrap())
    }

    #[test]
    fn settings_are_read_and_nonsense_ignored() {
        assert_eq!(options("{}"), ViewOptions::default());
        let read = options(
            r#"{
                "editor.guides.indentation": false,
                "editor.minimap.enabled": true,
                "editor.guides.highlightActiveIndentation": "always",
                "editor.renderWhitespace": "trailing",
                "editor.rulers": [80, {"column": 120, "color": "red"}, 0, -5, "x", 99999999],
                "editor.stickyScroll.maxLineCount": 900
            }"#,
        );
        assert_eq!(
            read,
            ViewOptions {
                guides: false,
                minimap: true,
                active_guide: true,
                whitespace: Whitespace::Trailing,
                rulers: vec![80, 120],
                sticky_lines: 20,
            }
        );
        let off = r#"{"editor.stickyScroll.enabled": false, "editor.renderWhitespace": 3}"#;
        assert_eq!(options(off).sticky_lines, 0);
        assert_eq!(options(off).whitespace, Whitespace::Selection);
    }
}
