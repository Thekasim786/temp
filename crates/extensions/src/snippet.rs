//! Reading the snippets an extension contributes.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::clean;

/// Most snippets kept from one extension.
pub(crate) const MAX_SNIPPETS: usize = 5000;
const MAX_BODY_BYTES: usize = 32 * 1024;
const MAX_PREFIXES: usize = 16;

/// A piece of text inserted by typing its prefix.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Snippet {
    /// VS Code's ids of the languages it is for; empty means all.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    pub prefixes: Vec<String>,
    /// In snippet syntax (`$1`, `${2:name}`), lines ending in `\n`.
    pub body: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
}

/// The usable snippets of a snippet file. `language` is the one the extension states for
/// the file; a snippet's own `scope` counts more.
pub(crate) fn read(file: &BTreeMap<String, Value>, language: Option<&str>) -> Vec<Snippet> {
    file.iter()
        .filter_map(|(name, entry)| {
            let lines = |key: &str| match entry.get(key) {
                Some(Value::String(text)) => vec![text.as_str()],
                Some(Value::Array(list)) => list.iter().filter_map(Value::as_str).collect(),
                _ => Vec::new(),
            };
            let prefixes: Vec<String> = lines("prefix")
                .into_iter()
                .map(|p| clean(p, 100))
                .filter(|p| !p.is_empty())
                .take(MAX_PREFIXES)
                .collect();
            let body = lines("body").join("\n").replace("\r\n", "\n");
            if prefixes.is_empty() || body.is_empty() || body.len() > MAX_BODY_BYTES {
                return None;
            }
            let languages = match entry.get("scope").and_then(Value::as_str) {
                Some(scope) => scope
                    .split(',')
                    .map(|s| clean(s, 50))
                    .filter(|s| !s.is_empty())
                    .collect(),
                None => language.map(|l| clean(l, 50)).into_iter().collect(),
            };
            let description = lines("description").join(" ");
            Some(Snippet {
                languages,
                prefixes,
                body,
                description: clean(
                    if description.trim().is_empty() {
                        name
                    } else {
                        &description
                    },
                    300,
                ),
            })
        })
        .take(MAX_SNIPPETS)
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn both_ways_of_writing_a_snippet_are_read() {
        let file = serde_json::from_value(json!({
            "For Loop": { "prefix": ["for", "fo\nr"], "body": ["for (;;) {", "\t$0", "}"], "description": "A loop" },
            "Log": { "prefix": "log", "body": "log($1)", "scope": "typescript, javascript" },
            "No prefix": { "body": "x" },
            "Broken": 3
        }))
        .unwrap();
        let list = read(&file, Some("c"));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].prefixes, ["for", "fo r"]);
        assert_eq!(list[0].body, "for (;;) {\n\t$0\n}");
        assert_eq!(list[0].languages, ["c"]);
        assert_eq!(list[1].languages, ["typescript", "javascript"]);
        assert_eq!(list[1].description, "Log");
    }
}
