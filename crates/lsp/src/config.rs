//! Server configuration from the user's settings, in VS Code's shape: dotted keys
//! such as `"rust-analyzer.cargo.features": "all"` or a nested object under the
//! section name. A server asking for section "rust-analyzer" gets
//! `{"cargo": {"features": "all"}}`, so settings copied from VS Code keep working.

use std::path::Path;

use serde_json::{Map, Value, json};

/// Deepest nesting built from a dotted key; longer keys are ignored.
const MAX_DEPTH: usize = 16;

/// The value of `section` ("rust-analyzer", "rust-analyzer.cargo", ...) built from
/// the settings, or `Value::Null` when nothing is set under it.
pub fn section(settings: &Map<String, Value>, section: &str) -> Value {
    let mut out = Value::Null;
    let prefix = format!("{section}.");
    for (key, value) in settings {
        if key == section {
            merge(&mut out, value.clone());
        } else if let Some(rest) = key.strip_prefix(&prefix) {
            let parts: Vec<&str> = rest.split('.').collect();
            if parts.len() > MAX_DEPTH || parts.iter().any(|p| p.is_empty()) {
                continue;
            }
            let mut nested = value.clone();
            for part in parts.iter().rev() {
                let mut map = Map::new();
                map.insert((*part).to_string(), nested);
                nested = Value::Object(map);
            }
            merge(&mut out, nested);
        }
    }
    // A section that is itself a dotted path into a nested object ("a.b" with a
    // setting "a": {"b": ...}).
    if out.is_null()
        && let Some((head, tail)) = section.split_once('.')
    {
        let parent = self::section(settings, head);
        let mut node = &parent;
        for part in tail.split('.') {
            match node.get(part) {
                Some(next) => node = next,
                None => return Value::Null,
            }
        }
        return node.clone();
    }
    out
}

/// The answer to a server's question for `section` of the settings of the project at `root`.
pub fn answer(settings: &Map<String, Value>, server: &str, section: &str, root: &Path) -> Value {
    match (server, section) {
        // ESLint's server asks for everything at once and trusts its own extension to have
        // filled it in: without these it checks nothing.
        ("eslint", "") => {
            let mut answer = json!({
                "validate": "on",
                "run": "onType",
                "quiet": false,
                "options": {},
                "onIgnoredFiles": "off",
                "rulesCustomizations": [],
                "useESLintClass": false,
                "experimental": { "useFlatConfig": false },
                "problems": { "shortenToSingleLine": false },
                "nodePath": null,
                "codeAction": {
                    "disableRuleComment": {
                        "enable": true, "location": "separateLine", "commentStyle": "line"
                    },
                    "showDocumentation": { "enable": true }
                },
                "codeActionOnSave": { "mode": "all" }
            });
            merge(&mut answer, self::section(settings, "eslint"));
            // Not the settings' business: whether it runs is decided before it starts, its
            // formatting isn't offered, and a list of folders is read by its extension.
            answer["validate"] = "on".into();
            answer["format"] = false.into();
            answer["workspaceFolder"] = json!({
                "uri": crate::uri::from_path(root),
                "name": root.file_name().map(|n| n.to_string_lossy()),
            });
            answer
        }
        _ => self::section(settings, section),
    }
}

/// Deep-merges `value` into `into`; objects merge key by key, anything else replaces.
fn merge(into: &mut Value, value: Value) {
    match (into, value) {
        (Value::Object(a), Value::Object(b)) => {
            for (k, v) in b {
                merge(a.entry(k).or_insert(Value::Null), v);
            }
        }
        (slot, value) => *slot = value,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dotted_and_nested_settings_combine() {
        let settings = json!({
            "rust-analyzer.cargo.features": "all",
            "rust-analyzer.check.command": "clippy",
            "rust-analyzer": { "cargo": { "target": "x" } },
            "rust-analyzerX.other": 1,
            "editor.fontSize": 14,
            "rust-analyzer..bad": 1
        });
        let map = settings.as_object().unwrap();
        assert_eq!(
            section(map, "rust-analyzer"),
            json!({ "cargo": { "features": "all", "target": "x" }, "check": { "command": "clippy" } })
        );
        assert_eq!(
            section(map, "rust-analyzer.check"),
            json!({ "command": "clippy" })
        );
        assert_eq!(section(map, "gopls"), Value::Null);
    }

    #[test]
    fn eslint_gets_what_its_extension_would_fill_in() {
        let settings = json!({
            "eslint.quiet": true, "eslint.validate": ["javascript"], "eslint.format.enable": true,
            "eslint.codeAction.showDocumentation": { "enable": false }
        });
        let settings = settings.as_object().unwrap();
        let root = std::env::temp_dir().join("my project");
        let got = answer(settings, "eslint", "", &root);
        assert_eq!(
            (&got["validate"], &got["quiet"]),
            (&json!("on"), &json!(true))
        );
        assert_eq!(got["format"], json!(false));
        assert_eq!(
            got["codeAction"]["showDocumentation"]["enable"],
            json!(false)
        );
        assert_eq!(
            got["codeAction"]["disableRuleComment"]["enable"],
            json!(true)
        );
        assert_eq!(got["workspaceFolder"]["name"], json!("my project"));
        // Everyone else gets what is set.
        assert_eq!(answer(settings, "tsgo", "", &root), Value::Null);
        assert_eq!(answer(settings, "tsgo", "eslint.quiet", &root), json!(true));
    }
}
