//! What Claude Code offers, from its answer to the handshake: the models and their
//! effort levels, the slash commands, and whether anyone is signed in. Untrusted like
//! everything it sends: bounded, and fields of the wrong type are ignored.

use serde_json::Value;

use crate::tools::cut;

const MAX_MODELS: usize = 40;
const MAX_EFFORTS: usize = 8;
const MAX_COMMANDS: usize = 500;
const MAX_NAME: usize = 128;
const MAX_DESCRIPTION: usize = 300;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub models: Vec<Model>,
    pub commands: Vec<Command>,
    /// Claude Code has no account and no key: a message would fail.
    pub signed_out: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// What to ask for (`opus`, or a full model id).
    pub value: String,
    /// The model that stands for, if Claude Code says.
    pub resolved: Option<String>,
    pub name: String,
    pub description: String,
    /// The effort levels it takes, least first; empty if it has none.
    pub efforts: Vec<String>,
    /// Whether it can decide by itself which actions need asking ("auto" mode).
    pub auto_mode: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Command {
    /// Without the slash.
    pub name: String,
    pub description: String,
    /// What may follow the name (`[file]`), or empty.
    pub hint: String,
}

/// What the conversation runs with now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Applied {
    pub model: Option<String>,
    pub effort: Option<String>,
}

fn text(value: &Value, key: &str, max: usize) -> Option<String> {
    let text = value.get(key)?.as_str()?.trim();
    (!text.is_empty()).then(|| cut(text, max).to_owned())
}

fn list<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

/// A name that is sent back or typed as it is: one word without control characters.
fn word(text: &str) -> bool {
    !text.starts_with('-') && !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

impl Catalog {
    /// Reads the answer to `initialize`.
    pub fn read(answer: &Value) -> Self {
        let models = list(answer, "models")
            .filter_map(|m| {
                let value = text(m, "value", MAX_NAME).filter(|v| word(v))?;
                Some(Model {
                    resolved: text(m, "resolvedModel", MAX_NAME),
                    name: text(m, "displayName", MAX_NAME).unwrap_or_else(|| value.clone()),
                    description: text(m, "description", MAX_DESCRIPTION).unwrap_or_default(),
                    efforts: list(m, "supportedEffortLevels")
                        .filter_map(Value::as_str)
                        .filter(|e| e.len() <= 16 && word(e))
                        .take(MAX_EFFORTS)
                        .map(str::to_owned)
                        .collect(),
                    auto_mode: m.get("supportsAutoMode") == Some(&Value::Bool(true)),
                    value,
                })
            })
            .take(MAX_MODELS)
            .collect();
        let commands = list(answer, "commands")
            .filter_map(|c| {
                Some(Command {
                    name: text(c, "name", MAX_NAME).filter(|n| word(n))?,
                    description: text(c, "menuDescription", MAX_DESCRIPTION)
                        .or_else(|| text(c, "description", MAX_DESCRIPTION))
                        .unwrap_or_default(),
                    hint: text(c, "argumentHint", MAX_DESCRIPTION).unwrap_or_default(),
                })
            })
            .take(MAX_COMMANDS)
            .collect();
        let account = answer.get("account");
        let source = |key| account.and_then(|a| a.get(key)).and_then(Value::as_str);
        Self {
            models,
            commands,
            signed_out: source("tokenSource") == Some("none")
                && source("apiKeySource").is_none_or(|s| s == "none"),
        }
    }

    /// The model `applied` names. Several entries can stand for one model (the
    /// default one too): one that names it is preferred.
    pub fn model(&self, applied: &str) -> Option<&Model> {
        let same = |m: &&Model| m.value == applied || m.resolved.as_deref() == Some(applied);
        self.models
            .iter()
            .filter(same)
            .find(|m| m.value != "default")
            .or_else(|| self.models.iter().find(same))
    }
}

impl Applied {
    /// Reads the answer to `get_settings`.
    pub(crate) fn read(answer: &Value) -> Self {
        let Some(applied) = answer.get("applied") else {
            return Self::default();
        };
        Self {
            model: text(applied, "model", MAX_NAME),
            effort: text(applied, "effort", 16),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn models_and_commands_are_read() {
        let catalog = Catalog::read(&json!({
            "commands": [
                {"name": "compact", "description": "Free up context", "argumentHint": "<instructions>"},
                {"name": "review", "description": "Long", "menuDescription": "Short"},
                {"name": "two words"}, {"description": "no name"}, 3
            ],
            "models": [
                {"value": "default", "resolvedModel": "m-1", "displayName": "Default",
                 "description": "d", "supportedEffortLevels": ["low", "high", 5], "supportsAutoMode": true},
                {"value": "one", "resolvedModel": "m-1", "displayName": "One"},
                {"value": "--dangerous"}, "x"
            ],
            "account": {"email": "someone@example.com"}
        }));
        assert!(!catalog.signed_out);
        assert_eq!(catalog.commands.len(), 2);
        assert_eq!(catalog.commands[0].hint, "<instructions>");
        assert_eq!(catalog.commands[1].description, "Short");
        assert_eq!(catalog.models.len(), 2);
        assert_eq!(catalog.models[0].efforts, ["low", "high"]);
        assert!(catalog.models[0].auto_mode && !catalog.models[1].auto_mode);
        assert_eq!(catalog.model("m-1").unwrap().name, "One");
        assert_eq!(catalog.model("default").unwrap().name, "Default");
        assert_eq!(catalog.model("m-2"), None);
    }

    #[test]
    fn signed_out_only_when_it_says_so() {
        let out = |account| Catalog::read(&json!({ "account": account })).signed_out;
        assert!(out(json!({"tokenSource": "none"})));
        assert!(!out(
            json!({"tokenSource": "none", "apiKeySource": "ANTHROPIC_API_KEY"})
        ));
        assert!(!out(json!({"subscriptionType": "pro"})));
        assert!(!out(json!(null)));
        assert_eq!(Catalog::read(&json!({})), Catalog::default());
        assert_eq!(
            Catalog::read(&json!({"models": 3, "commands": {}})),
            Catalog::default()
        );
    }

    #[test]
    fn lists_are_bounded() {
        let many: Vec<_> = (0..2000)
            .map(|i| json!({"name": format!("c{i}")}))
            .collect();
        assert_eq!(
            Catalog::read(&json!({ "commands": many })).commands.len(),
            MAX_COMMANDS
        );
    }

    #[test]
    fn what_is_applied() {
        let applied = Applied::read(&json!({"applied": {"model": "m", "effort": "low"}}));
        assert_eq!(applied.model.as_deref(), Some("m"));
        assert_eq!(applied.effort.as_deref(), Some("low"));
        assert_eq!(
            Applied::read(&json!({"applied": {"effort": null}})),
            Applied::default()
        );
    }
}
