//! The user's `keybindings.json`: same format as VS Code's, edited in place.

use std::path::PathBuf;

use anyhow::{Context as _, Result};
use serde_json::{Value, json};
use settings::jsonc;

use crate::keys::{KeySequence, Os};

const HEADER: &str = "\
// Keyboard shortcuts. Entries here override the defaults. The format is the same as
// VS Code's keybindings.json, so you can paste yours. Remove a default by putting \"-\"
// before the command. Example:
//     { \"key\": \"ctrl+shift+d\", \"command\": \"editor.action.copyLinesDownAction\" }
";

/// One entry of the file.
#[derive(Debug, Clone)]
pub struct UserEntry {
    pub key: Option<String>,
    pub command: String,
    pub when: Option<String>,
    pub has_args: bool,
}

pub fn path() -> Option<PathBuf> {
    Some(settings::config_dir()?.join("keybindings.json"))
}

/// Reads the entries. Malformed entries are skipped and reported in `problems`.
pub fn load(problems: &mut Vec<String>) -> Vec<UserEntry> {
    let Some(path) = path() else {
        return Vec::new();
    };
    let text = match settings::read_config_file(&path) {
        Ok(text) => text,
        Err(err) => {
            problems.push(format!("{err:#}"));
            return Vec::new();
        }
    };
    parse(&text, problems)
}

pub(crate) fn parse(text: &str, problems: &mut Vec<String>) -> Vec<UserEntry> {
    if jsonc::is_blank(text) {
        return Vec::new();
    }
    let items: Vec<Value> = match jsonc::parse(text) {
        Ok(items) => items,
        Err(err) => {
            problems.push(format!(
                "keybindings.json is not a valid list of shortcuts ({err}); using the defaults"
            ));
            return Vec::new();
        }
    };
    let mut entries = Vec::with_capacity(items.len());
    for (i, item) in items.iter().enumerate() {
        let Some(command) = item.get("command").and_then(Value::as_str) else {
            problems.push(format!(
                "keybindings.json entry {} has no \"command\"",
                i + 1
            ));
            continue;
        };
        let when = match item.get("when") {
            None => None,
            Some(Value::String(when)) => Some(when.trim()).filter(|w| !w.is_empty()),
            Some(_) => {
                problems.push(format!(
                    "keybindings.json, {command}: \"when\" must be text"
                ));
                continue;
            }
        };
        entries.push(UserEntry {
            key: item.get("key").and_then(Value::as_str).map(str::to_string),
            command: command.to_string(),
            when: when.map(str::to_string),
            has_args: item.get("args").is_some(),
        });
    }
    entries
}

/// Applies `edit` to the file text and writes it back atomically. Refuses to rewrite a
/// file that does not parse, so a half-written file is never lost.
fn edit_file(edit: impl FnOnce(&str) -> Result<String>) -> Result<()> {
    let path = path().context("no config directory on this system")?;
    settings::edit_config_file(&path, |text| {
        edit(text).with_context(|| format!("{} has errors", path.display()))
    })
}

fn entry_matches(item: &Value, command: &str, keys: Option<&KeySequence>) -> bool {
    item.get("command").and_then(Value::as_str) == Some(command)
        && keys.is_none_or(|keys| {
            item.get("key")
                .and_then(Value::as_str)
                .and_then(|k| KeySequence::parse(k).ok())
                .as_ref()
                == Some(keys)
        })
}

/// Whether an entry has exactly this condition.
fn has_when(item: &Value, when: Option<&str>) -> bool {
    let own = item.get("when").and_then(Value::as_str).map(str::trim);
    own.filter(|w| !w.is_empty()) == when
}

/// Binds `keys` to `command_id`, where `when` holds if one is given. Does disk I/O: call off the UI thread.
pub fn add_binding(command_id: &str, keys: &KeySequence, when: Option<&str>, os: Os) -> Result<()> {
    let removal = format!("-{command_id}");
    edit_file(|text| {
        if let Some(when) = when {
            let entry = json!({ "key": keys.to_vscode(os), "command": command_id, "when": when });
            return jsonc::push_item(text, &entry, HEADER);
        }
        // Re-adding a default the user had removed: drop the removal instead.
        let without_removal =
            jsonc::remove_items(text, |item| entry_matches(item, &removal, Some(keys)))?;
        if without_removal != text {
            return Ok(without_removal);
        }
        jsonc::push_item(
            text,
            &json!({ "key": keys.to_vscode(os), "command": command_id }),
            HEADER,
        )
    })
}

/// Removes one binding: deletes the user's entry, or for a default, adds a removal entry.
pub fn remove_binding(
    command_id: &str,
    keys: &KeySequence,
    when: Option<&str>,
    is_default: bool,
    os: Os,
) -> Result<()> {
    edit_file(|text| {
        if is_default {
            jsonc::push_item(
                text,
                &json!({ "key": keys.to_vscode(os), "command": format!("-{command_id}") }),
                HEADER,
            )
        } else {
            jsonc::remove_items(text, |item| {
                entry_matches(item, command_id, Some(keys)) && has_when(item, when)
            })
        }
    })
}

/// Drops every user entry for `command_id`, restoring its defaults.
pub fn reset_command(command_id: &str) -> Result<()> {
    let removal = format!("-{command_id}");
    edit_file(|text| {
        jsonc::remove_items(text, |item| {
            entry_matches(item, command_id, None) || entry_matches(item, &removal, None)
        })
    })
}

/// Creates the file with an explanatory header if it does not exist yet.
pub fn ensure_exists() -> Result<PathBuf> {
    let path = path().context("no config directory on this system")?;
    if !path.exists() {
        settings::edit_config_file(&path, |text| {
            Ok(if text.is_empty() {
                format!("{HEADER}[\n]\n")
            } else {
                text.to_owned()
            })
        })?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vscode_files_and_reports_bad_entries() {
        let text = r#"// copied from VS Code
        [
            { "key": "ctrl+shift+d", "command": "editor.action.copyLinesDownAction" },
            { "key": "ctrl+d", "command": "-editor.action.addSelectionToNextFindMatch", "when": "editorFocus" },
            { "key": "ctrl+x" },
        ]"#;
        let mut problems = Vec::new();
        let entries = parse(text, &mut problems);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].when.as_deref(), Some("editorFocus"));
        assert_eq!(problems.len(), 1);

        let mut problems = Vec::new();
        assert!(parse("{ not json", &mut problems).is_empty());
        assert_eq!(problems.len(), 1);
    }
}
