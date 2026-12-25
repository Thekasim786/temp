//! Themes: colors and fonts.
//!
//! A theme is a JSON file. UI colors use VS Code's color key names (`editor.background`,
//! `sideBar.background`, ...) so they are familiar and easy to import later; `syntax` maps
//! tree-sitter highlight capture names (`keyword`, `function.method`, ...) to colors.
//!
//! One theme is active at a time. The color functions below read it, so a theme switch
//! takes effect on the next frame; call `cx.refresh_windows()` after [`set_active`].

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};

use anyhow::{Context as _, Result, bail};
use gpui::{Hsla, Rems, Rgba, rems, rgba};
use serde::Deserialize;

pub const FONT_FAMILY: &str = if cfg!(target_os = "windows") {
    "Consolas"
} else if cfg!(target_os = "macos") {
    "Menlo"
} else {
    "DejaVu Sans Mono"
};
pub const UI_FONT_FAMILY: &str = if cfg!(target_os = "windows") {
    "Segoe UI"
} else if cfg!(target_os = "macos") {
    ".SystemUIFont"
} else {
    "Ubuntu"
};
pub const FONT_SIZE: f32 = 14.0;
pub const LINE_HEIGHT: f32 = 20.0;
pub const UI_FONT_SIZE: f32 = 13.0;

/// The window's rem size at 100% zoom. Zooming changes the rem size, so every size
/// given through [`scaled`] grows and shrinks with it.
pub const BASE_REM: f32 = 16.0;

/// A size in pixels at 100% zoom, as a zoom-aware length.
pub fn scaled(px_at_100: f32) -> Rems {
    rems(px_at_100 / BASE_REM)
}

/// The theme used when no theme is chosen, or the chosen one is not found.
pub const DEFAULT_THEME: &str = "Graphite";

/// Color keys every theme must define (checked by tests for the built-in themes).
pub const COLOR_KEYS: &[&str] = &[
    "editor.background",
    "editor.foreground",
    "editorLineNumber.foreground",
    "editorLineNumber.activeForeground",
    "editor.lineHighlightBackground",
    "editor.selectionBackground",
    "editor.findMatchHighlightBackground",
    "editor.findRangeHighlightBackground",
    "editor.wordHighlightBackground",
    "editor.wordHighlightStrongBackground",
    "editorCodeLens.foreground",
    "editorInlayHint.foreground",
    "editorInlayHint.background",
    "editor.foldBackground",
    "editorIndentGuide.background1",
    "editorIndentGuide.activeBackground1",
    "editorWhitespace.foreground",
    "editorRuler.foreground",
    "editorStickyScroll.background",
    "editorStickyScroll.border",
    "editorGutter.foldingControlForeground",
    "editorCursor.foreground",
    "editorError.foreground",
    "editorWarning.foreground",
    "editorInfo.foreground",
    "editorHint.foreground",
    "editorHoverWidget.background",
    "editorHoverWidget.border",
    "editorHoverWidget.foreground",
    "textCodeBlock.background",
    "textLink.foreground",
    "editorSuggestWidget.background",
    "editorSuggestWidget.border",
    "editorSuggestWidget.foreground",
    "editorSuggestWidget.selectedBackground",
    "editorSuggestWidget.highlightForeground",
    "scrollbarSlider.background",
    "sideBar.background",
    "panel.border",
    "descriptionForeground",
    "list.hoverBackground",
    "list.activeSelectionBackground",
    "tab.inactiveBackground",
    "tab.activeForeground",
    "tab.activeBorderTop",
    "input.background",
    "input.border",
    "focusBorder",
    "list.dropBackground",
    "editorGroup.dropBackground",
    "button.background",
    "button.foreground",
    "inputOption.activeBackground",
    "activityBar.background",
    "activityBar.foreground",
    "activityBar.inactiveForeground",
    "activityBar.activeBorder",
    "quickInput.background",
    "titleBar.activeBackground",
    "titleBar.activeForeground",
    "titleBar.inactiveForeground",
    "menu.background",
    "menu.foreground",
    "menu.selectionBackground",
    "commandCenter.background",
    "commandCenter.border",
    "statusBar.background",
    "statusBar.foreground",
    "diffEditor.insertedTextBackground",
    "diffEditor.removedTextBackground",
    "diffEditor.insertedLineBackground",
    "diffEditor.removedLineBackground",
    "diffEditor.diagonalFill",
    "editorGutter.addedBackground",
    "editorGutter.modifiedBackground",
    "editorGutter.deletedBackground",
    "debugIcon.breakpointForeground",
    "debugIcon.breakpointDisabledForeground",
    "debugIcon.breakpointUnverifiedForeground",
    "debugIcon.breakpointCurrentStackframeForeground",
    "editor.stackFrameHighlightBackground",
    "editor.focusedStackFrameHighlightBackground",
    "statusBar.debuggingBackground",
    "statusBar.debuggingForeground",
    "debugConsole.errorForeground",
    "debugConsole.warningForeground",
    "debugConsole.infoForeground",
    "gitDecoration.addedResourceForeground",
    "gitDecoration.modifiedResourceForeground",
    "gitDecoration.deletedResourceForeground",
    "gitDecoration.untrackedResourceForeground",
    "gitDecoration.conflictingResourceForeground",
    "gitDecoration.renamedResourceForeground",
    "scmGraph.foreground1",
    "scmGraph.foreground2",
    "scmGraph.foreground3",
    "scmGraph.foreground4",
    "scmGraph.foreground5",
    "scmGraph.historyItemRefColor",
    "scmGraph.historyItemRemoteRefColor",
    "scmGraph.historyItemTagColor",
];

const BUILTIN_SOURCES: &[&str] = &[
    include_str!("../themes/graphite.json"),
    include_str!("../themes/daylight.json"),
    include_str!("../themes/midnight.json"),
    include_str!("../themes/paper.json"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Dark,
    Light,
}

#[derive(Deserialize)]
struct ThemeFile {
    name: String,
    #[serde(rename = "type")]
    appearance: Appearance,
    colors: HashMap<String, String>,
    #[serde(default)]
    syntax: HashMap<String, String>,
}

pub struct Theme {
    pub name: String,
    pub appearance: Appearance,
    colors: HashMap<String, Rgba>,
    syntax: HashMap<String, Rgba>,
}

impl Theme {
    pub fn from_json(json: &str) -> Result<Self> {
        let file: ThemeFile = serde_json::from_str(json).context("invalid theme file")?;
        let parse_all = |map: HashMap<String, String>| -> Result<HashMap<String, Rgba>> {
            map.into_iter()
                .map(|(key, value)| {
                    let color = parse_hex(&value).with_context(|| format!("{key}: {value}"))?;
                    Ok((key, color))
                })
                .collect()
        };
        Ok(Self {
            name: file.name,
            appearance: file.appearance,
            colors: parse_all(file.colors)?,
            syntax: parse_all(file.syntax)?,
        })
    }

    /// A UI color. Keys the theme leaves out come from the built-in theme of the same
    /// appearance, so partial themes still work.
    pub fn color(&self, key: &str) -> Rgba {
        if let Some(color) = self.colors.get(key) {
            return *color;
        }
        let base = match self.appearance {
            Appearance::Dark => "Graphite",
            Appearance::Light => "Daylight",
        };
        builtin_themes()
            .iter()
            .find(|t| t.name == base)
            .and_then(|t| t.colors.get(key).copied())
            .unwrap_or(rgba(0xff00ffff))
    }

    /// Every UI color by its key, with those [`Self::color`] would find elsewhere.
    pub fn all_colors(&self) -> HashMap<String, Rgba> {
        let built_in = builtin_themes().iter().flat_map(|t| t.colors.keys());
        (built_in.chain(self.colors.keys()))
            .map(|key| (key.clone(), self.color(key)))
            .collect()
    }

    /// A color as someone outside writes it: `#rrggbb`, `#rrggbbaa` or the name of one of
    /// the UI's.
    pub fn find_color(&self, key: &str) -> Option<Rgba> {
        if key.starts_with('#') {
            return parse_hex(key).ok();
        }
        let known = |theme: &Theme| theme.colors.contains_key(key);
        (known(self) || builtin_themes().iter().any(|t| known(t))).then(|| self.color(key))
    }

    /// Color for a highlight capture such as "function.method.builtin", falling back to
    /// "function.method", then "function". `None` means the default text color.
    fn capture_color(&self, capture: &str) -> Option<Rgba> {
        let mut name = capture;
        loop {
            let found = self
                .syntax
                .get(name)
                .or_else(|| capture_alias(name).and_then(|alias| self.syntax.get(alias)));
            if let Some(color) = found {
                return Some(*color);
            }
            name = &name[..name.rfind('.')?];
        }
    }
}

/// Older or grammar-specific capture names, mapped to the names themes define.
fn capture_alias(name: &str) -> Option<&'static str> {
    Some(match name {
        "character" => "string",
        "escape" => "string.escape",
        "string.special.regex" => "string.regex",
        // JSON's object keys, apart from its string values.
        "string.special.key" => "property",
        "float" | "constant.numeric" => "number",
        "conditional" | "repeat" | "include" | "exception" | "storageclass" => "keyword",
        "keyword.return" => "keyword.control",
        "method" => "function",
        "parameter" => "variable.parameter",
        "field" => "property",
        "namespace" => "module",
        "variable.member" => "property",
        "type.qualifier" | "preproc" => "keyword",
        "tag.attribute" => "attribute",
        // Markup: headings, code, links.
        "text.title" | "markup.heading" => "keyword",
        "text.literal" | "markup.raw" => "string",
        "text.uri" | "text.reference" | "markup.link" => "attribute",
        "embedded" => "punctuation.special",
        _ => return None,
    })
}

/// "#rrggbb" or "#rrggbbaa".
fn parse_hex(value: &str) -> Result<Rgba> {
    let hex = value.strip_prefix('#').context("colors start with #")?;
    let n = u32::from_str_radix(hex, 16).context("not a hex color")?;
    match hex.len() {
        6 => Ok(rgba((n << 8) | 0xff)),
        8 => Ok(rgba(n)),
        _ => bail!("expected #rrggbb or #rrggbbaa"),
    }
}

/// The themes that ship with the editor.
pub fn builtin_themes() -> &'static [Arc<Theme>] {
    static BUILTIN: OnceLock<Vec<Arc<Theme>>> = OnceLock::new();
    BUILTIN.get_or_init(|| {
        BUILTIN_SOURCES
            .iter()
            .map(|json| Arc::new(Theme::from_json(json).expect("built-in theme is valid")))
            .collect()
    })
}

static INSTALLED: RwLock<Vec<Arc<Theme>>> = RwLock::new(Vec::new());

/// Replaces the themes that extensions brought.
pub fn set_installed(themes: Vec<Theme>) {
    let themes = themes.into_iter().map(Arc::new).collect();
    *INSTALLED.write().unwrap_or_else(|p| p.into_inner()) = themes;
}

/// Every theme there is, the built-in ones first.
pub fn all_themes() -> Vec<Arc<Theme>> {
    let installed = INSTALLED.read().unwrap_or_else(|p| p.into_inner());
    (builtin_themes().iter().chain(installed.iter()).cloned()).collect()
}

pub fn theme_by_name(name: &str) -> Option<Arc<Theme>> {
    let installed = INSTALLED.read().unwrap_or_else(|p| p.into_inner());
    (builtin_themes().iter().chain(installed.iter()))
        .find(|t| t.name == name)
        .cloned()
}

static ACTIVE: RwLock<Option<Arc<Theme>>> = RwLock::new(None);
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// The active theme.
pub fn active() -> Arc<Theme> {
    if let Some(theme) = ACTIVE.read().ok().and_then(|t| t.clone()) {
        return theme;
    }
    theme_by_name(DEFAULT_THEME).expect("default theme exists")
}

/// Makes `theme` active. Views pick it up on their next render.
pub fn set_active(theme: Arc<Theme>) {
    if let Ok(mut active) = ACTIVE.write() {
        *active = Some(theme);
    }
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

/// Changes every time the active theme changes, so views can rebuild cached colors.
pub fn generation() -> u64 {
    GENERATION.load(Ordering::Relaxed)
}

fn with_active<R>(f: impl FnOnce(&Theme) -> R) -> R {
    match ACTIVE.read().ok().as_deref() {
        Some(Some(theme)) => f(theme),
        _ => f(&active()),
    }
}

/// Whether the active theme is dark or light.
pub fn appearance() -> Appearance {
    with_active(|theme| theme.appearance)
}

fn color(key: &str) -> Rgba {
    with_active(|theme| theme.color(key))
}

/// Color for a highlight capture; `None` means the default text color.
pub fn color_for_capture(capture: &str) -> Option<Hsla> {
    with_active(|theme| theme.capture_color(capture)).map(Into::into)
}

// Editor
pub fn background() -> Rgba {
    color("editor.background")
}
pub fn foreground() -> Rgba {
    color("editor.foreground")
}
pub fn gutter_foreground() -> Rgba {
    color("editorLineNumber.foreground")
}
pub fn gutter_active_foreground() -> Rgba {
    color("editorLineNumber.activeForeground")
}
pub fn indent_guide() -> Rgba {
    color("editorIndentGuide.background1")
}
pub fn active_indent_guide() -> Rgba {
    color("editorIndentGuide.activeBackground1")
}
pub fn whitespace() -> Rgba {
    color("editorWhitespace.foreground")
}
pub fn ruler() -> Rgba {
    color("editorRuler.foreground")
}
/// Has to be opaque: it covers the text it is above.
pub fn sticky_background() -> Rgba {
    Rgba {
        a: 1.,
        ..color("editorStickyScroll.background")
    }
}
pub fn sticky_border() -> Rgba {
    color("editorStickyScroll.border")
}
pub fn current_line() -> Rgba {
    color("editor.lineHighlightBackground")
}
pub fn selection() -> Rgba {
    color("editor.selectionBackground")
}
pub fn search_match() -> Rgba {
    color("editor.findMatchHighlightBackground")
}
/// Behind the other places the symbol at the cursor appears; the strong color marks
/// where it is written.
pub fn word_highlight() -> Rgba {
    color("editor.wordHighlightBackground")
}
pub fn word_highlight_strong() -> Rgba {
    color("editor.wordHighlightStrongBackground")
}
/// Code lenses that do something when clicked.
pub fn lens_foreground() -> Rgba {
    color("editorCodeLens.foreground")
}
/// Inlay hints (types and parameter names a language server shows inside the code).
pub fn inlay_hint_foreground() -> Rgba {
    color("editorInlayHint.foreground")
}
pub fn inlay_hint_background() -> Rgba {
    color("editorInlayHint.background")
}
/// Behind the text Find in Selection searches.
pub fn find_scope() -> Rgba {
    color("editor.findRangeHighlightBackground")
}
/// Behind a folded line.
pub fn fold_background() -> Rgba {
    color("editor.foldBackground")
}
/// The fold chevrons in the gutter.
pub fn folding_control() -> Rgba {
    color("editorGutter.foldingControlForeground")
}
/// The change bars in the gutter: lines added, changed, or removed (a wedge) since
/// git's copy of the file.
pub fn gutter_added() -> Rgba {
    color("editorGutter.addedBackground")
}
pub fn gutter_modified() -> Rgba {
    color("editorGutter.modifiedBackground")
}
pub fn gutter_deleted() -> Rgba {
    color("editorGutter.deletedBackground")
}
/// File names and status letters in Source Control and the Explorer.
pub fn git_added() -> Rgba {
    color("gitDecoration.addedResourceForeground")
}
/// The commit graph's lane colors, by lane color number.
pub fn graph_lane(n: u16) -> Rgba {
    const LANES: [&str; 5] = [
        "scmGraph.foreground1",
        "scmGraph.foreground2",
        "scmGraph.foreground3",
        "scmGraph.foreground4",
        "scmGraph.foreground5",
    ];
    color(LANES[usize::from(n) % LANES.len()])
}
/// Labels in the commit graph: local branches, remote branches and tags.
pub fn graph_branch() -> Rgba {
    color("scmGraph.historyItemRefColor")
}
pub fn graph_remote() -> Rgba {
    color("scmGraph.historyItemRemoteRefColor")
}
pub fn graph_tag() -> Rgba {
    color("scmGraph.historyItemTagColor")
}
pub fn git_modified() -> Rgba {
    color("gitDecoration.modifiedResourceForeground")
}
pub fn git_deleted() -> Rgba {
    color("gitDecoration.deletedResourceForeground")
}
pub fn git_untracked() -> Rgba {
    color("gitDecoration.untrackedResourceForeground")
}
pub fn git_conflicting() -> Rgba {
    color("gitDecoration.conflictingResourceForeground")
}
pub fn git_renamed() -> Rgba {
    color("gitDecoration.renamedResourceForeground")
}
/// Squiggles and markers for problems, by severity.
pub fn error_foreground() -> Rgba {
    color("editorError.foreground")
}
pub fn warning_foreground() -> Rgba {
    color("editorWarning.foreground")
}
pub fn info_foreground() -> Rgba {
    color("editorInfo.foreground")
}
pub fn hint_foreground() -> Rgba {
    color("editorHint.foreground")
}
/// The hover popup (type information, problem messages).
pub fn hover_background() -> Rgba {
    color("editorHoverWidget.background")
}
pub fn hover_border() -> Rgba {
    color("editorHoverWidget.border")
}
pub fn hover_foreground() -> Rgba {
    color("editorHoverWidget.foreground")
}
/// Behind code blocks in the hover popup.
pub fn code_block_background() -> Rgba {
    color("textCodeBlock.background")
}
/// Links in text, such as those in the agent's answers.
pub fn link_foreground() -> Rgba {
    color("textLink.foreground")
}
/// The completion list.
pub fn suggest_background() -> Rgba {
    color("editorSuggestWidget.background")
}
pub fn suggest_border() -> Rgba {
    color("editorSuggestWidget.border")
}
pub fn suggest_foreground() -> Rgba {
    color("editorSuggestWidget.foreground")
}
pub fn suggest_selected() -> Rgba {
    color("editorSuggestWidget.selectedBackground")
}
/// The typed characters within each completion.
pub fn suggest_highlight() -> Rgba {
    color("editorSuggestWidget.highlightForeground")
}
pub fn cursor() -> Rgba {
    color("editorCursor.foreground")
}
pub fn scrollbar_thumb() -> Rgba {
    color("scrollbarSlider.background")
}

// Workbench
pub fn panel_background() -> Rgba {
    color("sideBar.background")
}
pub fn border() -> Rgba {
    color("panel.border")
}
pub fn muted_foreground() -> Rgba {
    color("descriptionForeground")
}
/// Behind counts, under text in the color of all text.
pub fn badge_background() -> Rgba {
    Rgba {
        a: 0.13,
        ..foreground()
    }
}
pub fn list_hover() -> Rgba {
    color("list.hoverBackground")
}
pub fn list_selected() -> Rgba {
    color("list.activeSelectionBackground")
}
pub fn tab_inactive() -> Rgba {
    color("tab.inactiveBackground")
}
pub fn tab_active_foreground() -> Rgba {
    color("tab.activeForeground")
}
pub fn tab_active_border() -> Rgba {
    color("tab.activeBorderTop")
}
pub fn input_background() -> Rgba {
    color("input.background")
}
pub fn input_border() -> Rgba {
    color("input.border")
}
pub fn focus_border() -> Rgba {
    color("focusBorder")
}
/// Behind the Explorer rows a dragged file would land among.
pub fn list_drop() -> Rgba {
    color("list.dropBackground")
}
/// Over the part of an editor group a dragged tab or file would go to.
pub fn editor_group_drop() -> Rgba {
    color("editorGroup.dropBackground")
}
pub fn button_background() -> Rgba {
    color("button.background")
}
pub fn button_foreground() -> Rgba {
    color("button.foreground")
}
pub fn toggle_active() -> Rgba {
    color("inputOption.activeBackground")
}
pub fn activity_bar_background() -> Rgba {
    color("activityBar.background")
}
pub fn activity_bar_foreground() -> Rgba {
    color("activityBar.foreground")
}
pub fn activity_bar_inactive_foreground() -> Rgba {
    color("activityBar.inactiveForeground")
}
/// Behind the icon of the view that is shown: made from the color of the icons, so that it
/// fits an activity bar of any color.
pub fn activity_bar_active_background() -> Rgba {
    Rgba {
        a: 0.12,
        ..activity_bar_foreground()
    }
}
pub fn activity_bar_active_border() -> Rgba {
    color("activityBar.activeBorder")
}
pub fn quick_input_background() -> Rgba {
    color("quickInput.background")
}
pub fn title_bar_background() -> Rgba {
    color("titleBar.activeBackground")
}
pub fn title_bar_foreground() -> Rgba {
    color("titleBar.activeForeground")
}
pub fn title_bar_inactive_foreground() -> Rgba {
    color("titleBar.inactiveForeground")
}
pub fn menu_background() -> Rgba {
    color("menu.background")
}
pub fn menu_foreground() -> Rgba {
    color("menu.foreground")
}
pub fn menu_selection() -> Rgba {
    color("menu.selectionBackground")
}
pub fn command_center_background() -> Rgba {
    color("commandCenter.background")
}
pub fn command_center_border() -> Rgba {
    color("commandCenter.border")
}
pub fn diff_inserted() -> Rgba {
    color("diffEditor.insertedTextBackground")
}
pub fn diff_removed() -> Rgba {
    color("diffEditor.removedTextBackground")
}
/// Whole lines added or removed, in the diff editor (words that changed get
/// [`diff_inserted`] / [`diff_removed`] on top).
pub fn diff_inserted_line() -> Rgba {
    color("diffEditor.insertedLineBackground")
}
pub fn diff_removed_line() -> Rgba {
    color("diffEditor.removedLineBackground")
}
/// Filler rows that line the two sides of the diff editor up.
pub fn diff_filler() -> Rgba {
    color("diffEditor.diagonalFill")
}
/// Breakpoint dots in the gutter: enabled, disabled, and not (yet) placed by the
/// debugger.
pub fn breakpoint() -> Rgba {
    color("debugIcon.breakpointForeground")
}
pub fn breakpoint_disabled() -> Rgba {
    color("debugIcon.breakpointDisabledForeground")
}
pub fn breakpoint_unverified() -> Rgba {
    color("debugIcon.breakpointUnverifiedForeground")
}
/// The arrow at the line where the program stopped.
pub fn stack_frame_arrow() -> Rgba {
    color("debugIcon.breakpointCurrentStackframeForeground")
}
/// The line where the program stopped, and the line of another chosen frame.
pub fn stack_frame_line() -> Rgba {
    color("editor.stackFrameHighlightBackground")
}
pub fn focused_stack_frame_line() -> Rgba {
    color("editor.focusedStackFrameHighlightBackground")
}
/// The status bar while a debug session runs.
pub fn status_bar_debugging_background() -> Rgba {
    color("statusBar.debuggingBackground")
}
pub fn status_bar_debugging_foreground() -> Rgba {
    color("statusBar.debuggingForeground")
}
/// Debug Console text: errors, warnings, and the debugger's own messages.
pub fn console_error() -> Rgba {
    color("debugConsole.errorForeground")
}
pub fn console_warning() -> Rgba {
    color("debugConsole.warningForeground")
}
pub fn console_info() -> Rgba {
    color("debugConsole.infoForeground")
}
pub fn status_bar_background() -> Rgba {
    color("statusBar.background")
}
pub fn status_bar_foreground() -> Rgba {
    color("statusBar.foreground")
}
/// Behind an entry of the status bar under the mouse: made from the color of its text, so
/// that the text stays readable on it in every theme.
pub fn status_bar_hover() -> Rgba {
    Rgba {
        a: 0.15,
        ..status_bar_foreground()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How well `text` can be read on `back`, both opaque (WCAG 2: 1 to 21).
    fn contrast(text: Rgba, back: Rgba) -> f32 {
        let luminance = |c: Rgba| {
            let [r, g, b] = [c.r, c.g, c.b].map(|v| match v <= 0.04045 {
                true => v / 12.92,
                false => ((v + 0.055) / 1.055).powf(2.4),
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b
        };
        let (a, b) = (luminance(text), luminance(back));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_of_the_builtin_themes_can_be_read() {
        const LISTS: &[&str] = &[
            "sideBar.background",
            "list.hoverBackground",
            "list.activeSelectionBackground",
        ];
        const BOXES: &[&str] = &[
            "editor.background",
            "input.background",
            "quickInput.background",
            "menu.background",
            "menu.selectionBackground",
        ];
        const SIDE: &[&str] = &["sideBar.background"];
        let pairs: &[(&str, &[&str])] = &[
            ("editor.foreground", LISTS),
            ("editor.foreground", BOXES),
            ("descriptionForeground", LISTS),
            ("descriptionForeground", BOXES),
            (
                "menu.foreground",
                &["menu.background", "menu.selectionBackground"],
            ),
            ("tab.activeForeground", &["editor.background"]),
            ("button.foreground", &["button.background"]),
            (
                "titleBar.activeForeground",
                &["titleBar.activeBackground", "commandCenter.background"],
            ),
            ("statusBar.foreground", &["statusBar.background"]),
            (
                "statusBar.debuggingForeground",
                &["statusBar.debuggingBackground"],
            ),
            ("activityBar.foreground", &["activityBar.background"]),
            (
                "activityBar.inactiveForeground",
                &["activityBar.background"],
            ),
            (
                "textLink.foreground",
                &["editor.background", "sideBar.background"],
            ),
            ("gitDecoration.addedResourceForeground", LISTS),
            ("gitDecoration.modifiedResourceForeground", LISTS),
            ("gitDecoration.deletedResourceForeground", LISTS),
            ("gitDecoration.untrackedResourceForeground", LISTS),
            ("debugConsole.errorForeground", SIDE),
            ("debugConsole.warningForeground", SIDE),
            ("debugConsole.infoForeground", SIDE),
        ];
        for theme in builtin_themes() {
            for (text, backs) in pairs {
                for back in *backs {
                    let ratio = contrast(theme.color(text), theme.color(back));
                    assert!(ratio >= 4.5, "{}: {text} on {back}: {ratio:.2}", theme.name);
                }
            }
        }
    }

    #[test]
    fn builtin_themes_are_complete() {
        let themes = builtin_themes();
        assert_eq!(themes.len(), 4);
        assert!(themes.iter().any(|t| t.appearance == Appearance::Light));
        for theme in themes {
            for key in COLOR_KEYS {
                assert!(
                    theme.colors.contains_key(*key),
                    "{} lacks {key}",
                    theme.name
                );
            }
            for capture in ["comment", "string", "keyword", "function", "type", "number"] {
                assert!(
                    theme.capture_color(capture).is_some(),
                    "{} lacks {capture}",
                    theme.name
                );
            }
        }
    }

    #[test]
    fn captures_fall_back_and_alias() {
        let theme = theme_by_name("Graphite").unwrap();
        assert_eq!(
            theme.capture_color("function.method.builtin"),
            theme.capture_color("function")
        );
        assert_eq!(
            theme.capture_color("conditional"),
            theme.capture_color("keyword")
        );
        assert_eq!(theme.capture_color("punctuation.bracket"), None);
    }

    #[test]
    fn partial_themes_fall_back_to_builtin() {
        let theme = Theme::from_json(
            r##"{ "name": "Tiny", "type": "light", "colors": { "editor.background": "#102030" } }"##,
        )
        .unwrap();
        assert_eq!(theme.color("editor.background"), rgba(0x102030ff));
        let light = theme_by_name("Daylight").unwrap();
        assert_eq!(
            theme.color("sideBar.background"),
            light.color("sideBar.background")
        );
        assert!(parse_hex("#12345").is_err());
    }
}
