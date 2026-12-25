//! Converting a VS Code color theme.
//!
//! The interface colors have the same names as ours and are taken over. Where a theme
//! leaves one out, it is derived from the colors it does have ([`DERIVED`]), so the
//! result looks of one piece. Token colors are given for TextMate scopes, while we
//! highlight with tree-sitter: for each of our token kinds, the rule that VS Code would
//! apply to the scopes such a token has there decides ([`TOKENS`]).

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::package::{Package, resolve};

/// Themes that include each other end somewhere.
const MAX_INCLUDES: usize = 8;
const MAX_COLORS: usize = 2000;
const MAX_RULES: usize = 5000;
/// Per rule.
const MAX_SELECTORS: usize = 500;

/// A theme in our own format (what `ui` reads).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Theme {
    pub name: String,
    #[serde(rename = "type")]
    pub appearance: Appearance,
    pub colors: BTreeMap<String, String>,
    #[serde(default)]
    pub syntax: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Appearance {
    Dark,
    Light,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
struct Source {
    include: Option<String>,
    colors: Value,
    token_colors: Value,
}

/// Reads and converts the theme at `path`. The second value is `false` when its token
/// colors are in a format that is not supported (a TextMate property list).
pub(crate) fn read(
    package: &mut Package,
    path: &str,
    name: String,
    appearance: Appearance,
) -> Result<(Theme, bool)> {
    // From the theme to what it is based on.
    let mut chain: Vec<Source> = Vec::new();
    let mut next = Some(path.to_owned());
    while let Some(path) = next.take() {
        if chain.len() == MAX_INCLUDES {
            bail!("the theme includes too many others");
        }
        if !path.ends_with("json") && !path.ends_with("jsonc") {
            bail!("only JSON themes are supported");
        }
        let source: Source = package.json(&path)?;
        next = source
            .include
            .as_deref()
            .and_then(|file| resolve(&path, file));
        chain.push(source);
    }
    let mut colors = BTreeMap::new();
    let mut rules = Vec::new();
    let mut readable = true;
    for source in chain.iter().rev() {
        if let Some(map) = source.colors.as_object() {
            for (key, value) in map.iter().take(MAX_COLORS) {
                match value.as_str().and_then(color) {
                    Some(color) => colors.insert(key.clone(), color),
                    // `null` or "default" takes a color back.
                    None => colors.remove(key),
                };
            }
        }
        match &source.token_colors {
            Value::Array(list) => rules.extend(list.iter().take(MAX_RULES).filter_map(rule)),
            Value::Null => {}
            _ => readable = false,
        }
    }
    Ok((convert(name, appearance, colors, &rules), readable))
}

/// `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`, as one of the last two.
fn color(value: &str) -> Option<String> {
    let hex = value.trim().strip_prefix('#')?;
    if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let hex = hex.to_ascii_lowercase();
    match hex.len() {
        3 | 4 => Some(
            std::iter::once('#')
                .chain(hex.chars().flat_map(|c| [c, c]))
                .collect(),
        ),
        6 | 8 => Some(format!("#{hex}")),
        _ => None,
    }
}

/// One entry of `tokenColors`: selectors and the color they give.
struct Rule {
    selectors: Vec<String>,
    color: String,
}

fn rule(entry: &Value) -> Option<Rule> {
    let color = color(entry.get("settings")?.get("foreground")?.as_str()?)?;
    let mut selectors = Vec::new();
    let mut add = |text: &str| {
        selectors.extend(
            text.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty()),
        )
    };
    match entry.get("scope")? {
        Value::String(text) => add(text),
        Value::Array(list) => list.iter().filter_map(Value::as_str).for_each(&mut add),
        _ => {}
    }
    selectors.truncate(MAX_SELECTORS);
    Some(Rule { selectors, color })
}

/// How well `selector` fits a token with this scope in some source file: `None` if it
/// does not apply, otherwise how specific it is.
fn fit(selector: &str, scope: &str) -> Option<(usize, usize)> {
    let selector = selector
        .trim_start_matches("L:")
        .trim_start_matches("R:")
        .trim();
    // "a b - c": not inside c. The tokens we ask about have no such context.
    let selector = selector.split(" -").next().unwrap_or_default();
    let mut parts = selector
        .split_whitespace()
        .filter(|part| *part != ">")
        .rev();
    let last = parts.next()?;
    let rest = scope.strip_prefix(last)?;
    if !rest.is_empty() && !rest.starts_with('.') {
        return None;
    }
    // What it must be inside of: anything other than "some source file" is a special case.
    let mut inside = 0;
    for part in parts {
        if part != "source" && part != "text" {
            return None;
        }
        inside += 1;
    }
    Some((last.split('.').count(), inside))
}

/// The color the rules give `scope`: the most specific one, the last among equals.
fn token_color(rules: &[Rule], scope: &str) -> Option<String> {
    let mut best: Option<((usize, usize), &str)> = None;
    for rule in rules {
        for selector in &rule.selectors {
            if let Some(fit) = fit(selector, scope)
                && best.is_none_or(|(old, _)| fit >= old)
            {
                best = Some((fit, &rule.color));
            }
        }
    }
    best.map(|(_, color)| color.to_owned())
}

/// Our token kinds, with scopes such a token has in VS Code's grammars. The first one a
/// rule applies to is used.
const TOKENS: &[(&str, &[&str])] = &[
    ("comment", &["comment.line.double-slash"]),
    ("string", &["string.quoted.double"]),
    ("string.escape", &["constant.character.escape"]),
    ("string.regex", &["string.regexp"]),
    (
        "string.special.key",
        &[
            "support.type.property-name.json",
            "meta.object-literal.key",
            "variable.other.property",
        ],
    ),
    ("number", &["constant.numeric.decimal"]),
    ("boolean", &["constant.language.boolean"]),
    ("constant", &["variable.other.constant", "constant.other"]),
    ("constant.builtin", &["constant.language.null"]),
    (
        "keyword",
        &["storage.type.function", "keyword.other", "keyword.control"],
    ),
    ("keyword.control", &["keyword.control.flow"]),
    ("operator", &["keyword.operator.arithmetic"]),
    ("function", &["entity.name.function", "support.function"]),
    (
        "function.macro",
        &["entity.name.function.macro", "support.function"],
    ),
    (
        "type",
        &["entity.name.type", "support.type", "support.class"],
    ),
    (
        "constructor",
        &["entity.name.type.class", "entity.name.class"],
    ),
    (
        "module",
        &["entity.name.namespace", "entity.name.type.module"],
    ),
    ("variable", &["variable.other.readwrite"]),
    ("variable.builtin", &["variable.language.this"]),
    ("variable.parameter", &["variable.parameter.function"]),
    (
        "property",
        &["variable.other.property", "variable.other.object.property"],
    ),
    ("attribute", &["entity.other.attribute-name"]),
    ("tag", &["entity.name.tag"]),
    ("label", &["entity.name.label"]),
    (
        "punctuation.special",
        &[
            "punctuation.definition.template-expression.begin",
            "punctuation.section.embedded",
        ],
    ),
];

/// What a color is made from when the theme leaves it out: the first of these that the
/// theme (or an earlier line here) gives, with another opacity if one is stated.
/// Colors that carry a meaning (errors, git states, ...) are not derived: ours are used.
type Sources = &'static [(&'static str, Option<u8>)];
const FG: &str = "editor.foreground";
const BG: &str = "editor.background";
const DERIVED: &[(&str, Sources)] = &[
    (FG, &[("foreground", None)]),
    ("descriptionForeground", &[(FG, Some(0xb3))]),
    (
        "focusBorder",
        &[("button.background", None), ("tab.activeBorder", None)],
    ),
    (
        "panel.border",
        &[
            ("sideBar.border", None),
            ("editorGroup.border", None),
            ("contrastBorder", None),
            (FG, Some(0x26)),
        ],
    ),
    ("editorLineNumber.foreground", &[(FG, Some(0x66))]),
    // (Older themes have the names without a number.)
    (
        "editorIndentGuide.background1",
        &[("editorIndentGuide.background", None), (FG, Some(0x1f))],
    ),
    (
        "editorIndentGuide.activeBackground1",
        &[
            ("editorIndentGuide.activeBackground", None),
            (FG, Some(0x4d)),
        ],
    ),
    ("editorWhitespace.foreground", &[(FG, Some(0x33))]),
    ("editorRuler.foreground", &[(FG, Some(0x26))]),
    (
        "editorStickyScroll.background",
        &[("editor.background", None)],
    ),
    (
        "editorStickyScroll.border",
        &[("panel.border", None), (FG, Some(0x26))],
    ),
    ("editorLineNumber.activeForeground", &[(FG, None)]),
    ("editor.lineHighlightBackground", &[(FG, Some(0x0d))]),
    ("editor.selectionBackground", &[(FG, Some(0x33))]),
    (
        "editor.findMatchHighlightBackground",
        &[("editor.findMatchBackground", None)],
    ),
    (
        "editor.wordHighlightBackground",
        &[
            ("editor.selectionHighlightBackground", None),
            (FG, Some(0x22)),
        ],
    ),
    (
        "editor.wordHighlightStrongBackground",
        &[("editor.wordHighlightBackground", None)],
    ),
    ("editorCodeLens.foreground", &[(FG, Some(0x99))]),
    ("editorInlayHint.foreground", &[(FG, Some(0x99))]),
    ("editorInlayHint.background", &[(FG, Some(0x14))]),
    ("editor.foldBackground", &[(FG, Some(0x10))]),
    ("editorGutter.foldingControlForeground", &[(FG, None)]),
    ("editorCursor.foreground", &[(FG, None)]),
    (
        "editorHoverWidget.background",
        &[("editorWidget.background", None), (BG, None)],
    ),
    (
        "editorHoverWidget.border",
        &[("editorWidget.border", None), ("panel.border", None)],
    ),
    (
        "editorHoverWidget.foreground",
        &[("editorWidget.foreground", None), (FG, None)],
    ),
    ("textCodeBlock.background", &[(FG, Some(0x14))]),
    (
        "textLink.foreground",
        &[("textLink.activeForeground", None), ("focusBorder", None)],
    ),
    ("list.hoverBackground", &[(FG, Some(0x12))]),
    (
        "list.activeSelectionBackground",
        &[("list.inactiveSelectionBackground", None), (FG, Some(0x22))],
    ),
    ("list.dropBackground", &[("list.hoverBackground", None)]),
    (
        "editorSuggestWidget.background",
        &[("editorWidget.background", None), (BG, None)],
    ),
    (
        "editorSuggestWidget.border",
        &[("editorWidget.border", None), ("panel.border", None)],
    ),
    ("editorSuggestWidget.foreground", &[(FG, None)]),
    (
        "editorSuggestWidget.selectedBackground",
        &[("list.activeSelectionBackground", None)],
    ),
    (
        "editorSuggestWidget.highlightForeground",
        &[
            ("list.highlightForeground", None),
            ("textLink.foreground", None),
        ],
    ),
    ("scrollbarSlider.background", &[(FG, Some(0x33))]),
    ("sideBar.background", &[(BG, None)]),
    (
        "tab.inactiveBackground",
        &[
            ("editorGroupHeader.tabsBackground", None),
            ("sideBar.background", None),
        ],
    ),
    ("tab.activeForeground", &[(FG, None)]),
    (
        "tab.activeBorderTop",
        &[("tab.activeBorder", None), ("focusBorder", None)],
    ),
    ("editorGroup.dropBackground", &[(FG, Some(0x22))]),
    (
        "input.background",
        &[("dropdown.background", None), (FG, Some(0x10))],
    ),
    (
        "input.border",
        &[("dropdown.border", None), ("panel.border", None)],
    ),
    (
        "inputOption.activeBackground",
        &[("focusBorder", Some(0x66))],
    ),
    (
        "button.background",
        &[
            ("activityBarBadge.background", None),
            ("badge.background", None),
        ],
    ),
    (
        "button.foreground",
        &[
            ("activityBarBadge.foreground", None),
            ("badge.foreground", None),
        ],
    ),
    ("activityBar.background", &[("sideBar.background", None)]),
    ("activityBar.foreground", &[(FG, None)]),
    (
        "activityBar.inactiveForeground",
        &[("activityBar.foreground", Some(0x80))],
    ),
    (
        "activityBar.activeBorder",
        &[("activityBar.foreground", None)],
    ),
    (
        "quickInput.background",
        &[
            ("editorWidget.background", None),
            ("sideBar.background", None),
        ],
    ),
    (
        "titleBar.activeBackground",
        &[("activityBar.background", None)],
    ),
    ("titleBar.activeForeground", &[(FG, None)]),
    (
        "titleBar.inactiveForeground",
        &[("titleBar.activeForeground", Some(0x99))],
    ),
    (
        "menu.background",
        &[
            ("dropdown.background", None),
            ("editorWidget.background", None),
            ("sideBar.background", None),
        ],
    ),
    (
        "menu.foreground",
        &[("dropdown.foreground", None), (FG, None)],
    ),
    (
        "menu.selectionBackground",
        &[("list.activeSelectionBackground", None)],
    ),
    ("commandCenter.background", &[(FG, Some(0x0d))]),
    ("commandCenter.border", &[(FG, Some(0x33))]),
    ("statusBar.background", &[("activityBar.background", None)]),
    ("statusBar.foreground", &[(FG, None)]),
];

fn convert(
    name: String,
    appearance: Appearance,
    mut colors: BTreeMap<String, String>,
    rules: &[Rule],
) -> Theme {
    for (key, sources) in DERIVED {
        if colors.contains_key(*key) {
            continue;
        }
        let found = sources.iter().find_map(|(source, alpha)| {
            let color = colors.get(*source)?;
            Some(match alpha {
                // Colors are ASCII: "#" and 6 or 8 digits.
                Some(alpha) => format!("{}{alpha:02x}", &color[..7]),
                None => color.clone(),
            })
        });
        if let Some(color) = found {
            colors.insert(key.to_string(), color);
        }
    }
    let syntax = TOKENS
        .iter()
        .filter_map(|(kind, scopes)| {
            let color = scopes.iter().find_map(|s| token_color(rules, s))?;
            Some((kind.to_string(), color))
        })
        .collect();
    Theme {
        name,
        appearance,
        colors,
        syntax,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn rules(value: Value) -> Vec<Rule> {
        value.as_array().unwrap().iter().filter_map(rule).collect()
    }

    #[test]
    fn colors_are_checked_and_written_one_way() {
        assert_eq!(color("#ABC").as_deref(), Some("#aabbcc"));
        assert_eq!(color("#abcd").as_deref(), Some("#aabbccdd"));
        assert_eq!(color("#A1B2C3").as_deref(), Some("#a1b2c3"));
        assert_eq!(color("#a1b2c380").as_deref(), Some("#a1b2c380"));
        for bad in ["red", "", "#", "#12", "#12345", "#ggg", "#ééé", "#1234567"] {
            assert_eq!(color(bad), None, "{bad}");
        }
    }

    #[test]
    fn the_most_specific_rule_wins_and_the_last_among_equals() {
        let rules = rules(json!([
            { "settings": { "foreground": "#111111" } },
            { "scope": "keyword", "settings": { "foreground": "#222222" } },
            { "scope": ["keyword.control", "x"], "settings": { "foreground": "#333333" } },
            { "scope": "string, keyword", "settings": { "foreground": "#444444" } },
            { "scope": "keyword.control", "settings": { "fontStyle": "italic" } },
            { "scope": "source.css keyword.control.flow", "settings": { "foreground": "#555555" } },
            { "scope": "keyword.con", "settings": { "foreground": "#666666" } },
        ]));
        let get = |scope| token_color(&rules, scope);
        assert_eq!(get("keyword.control.flow").as_deref(), Some("#333333"));
        assert_eq!(get("keyword.other").as_deref(), Some("#444444"));
        assert_eq!(get("comment"), None);
    }

    #[test]
    fn missing_colors_come_from_the_ones_there_are() {
        let colors = [("editor.background", "#101010"), ("foreground", "#eeeeee")]
            .map(|(k, v)| (k.to_string(), v.to_string()));
        let theme = convert("T".into(), Appearance::Dark, colors.into(), &[]);
        let get = |key: &str| theme.colors.get(key).map(String::as_str);
        assert_eq!(get("editor.foreground"), Some("#eeeeee"));
        assert_eq!(get("statusBar.background"), Some("#101010"));
        assert_eq!(get("panel.border"), Some("#eeeeee26"));
        // Nothing to make it from: the built-in color is used.
        assert_eq!(get("button.background"), None);
        assert_eq!(get("editorError.foreground"), None);
    }
}
