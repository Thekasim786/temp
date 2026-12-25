//! `plugin.json`: what a plugin is called, brings and asks for.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The version of the plugin interface this editor speaks (`knurl:plugin@1`).
pub const API: u32 = 1;

const MAX_ID: usize = 64;
/// Pairs that close themselves, for one language.
const MAX_PAIRS: usize = 16;
const MAX_NAME: usize = 80;
const MAX_VERSION: usize = 40;
const MAX_DESCRIPTION: usize = 400;
const MAX_COMMANDS: usize = 100;
const MAX_FORMATTERS: usize = 20;
const MAX_LANGUAGES: usize = 100;
/// Each runs again whenever the document or the cursor rests.
const MAX_STATUS: usize = 5;
const MAX_VIEWS: usize = 5;
/// Each is described to the model with every request.
const MAX_TOOLS: usize = 20;
const MAX_TOOL_DESCRIPTION: usize = 1000;
const MAX_PARAMETERS: usize = 16 * 1024;
/// The longest tool name that every AI provider takes.
const MAX_TOOL_NAME: usize = 64;
/// Languages one plugin describes.
const MAX_NEW_LANGUAGES: usize = 20;
/// Extensions, file names, comments or strings of a language.
const MAX_MARKS: usize = 40;
const MAX_WORDS: usize = 5000;
const MAX_KEY: usize = 60;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    /// Lowercase letters, digits and `-`: also the name of its folder.
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    /// The version of the plugin interface it was made for.
    pub api: u32,
    /// Its code: a file beside the manifest. A plugin that only describes languages has
    /// none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wasm: Option<String>,
    #[serde(default)]
    pub permissions: Vec<Permission>,
    #[serde(default)]
    pub commands: Vec<Command>,
    #[serde(default)]
    pub formatters: Vec<Formatter>,
    #[serde(default)]
    pub status: Vec<StatusItem>,
    #[serde(default)]
    pub views: Vec<View>,
    #[serde(default)]
    pub tools: Vec<Tool>,
    #[serde(default)]
    pub languages: Vec<Language>,
}

/// Something a plugin can't do unless the user allowed it on installing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub enum Permission {
    #[serde(rename = "workspace:read")]
    WorkspaceRead,
}

impl Permission {
    /// For the user, after "It can".
    pub fn words(self) -> &'static str {
        match self {
            Self::WorkspaceRead => "read the files of the folder you have open, if you trust it",
        }
    }
}

/// A command for the command palette.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    /// Given to the plugin when it is run.
    pub id: String,
    pub title: String,
    /// Its shortcut in text, written as in VS Code. It never takes a key that is in use.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// The shortcut on a Mac, if it is another one there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mac: Option<String>,
}

/// A command whose message is shown in the status bar, for the document in view.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StatusItem {
    pub command: String,
    /// Shown when the mouse is on it.
    pub title: String,
    /// VS Code's language ids it is for; empty for all.
    #[serde(default)]
    pub languages: Vec<String>,
    /// The command a click runs, one of `commands`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub click: Option<String>,
}

/// A view in the side bar.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct View {
    /// Given to the plugin when its rows are wanted.
    pub id: String,
    pub title: String,
    pub of: ViewOf,
}

/// What a view is about, and so when its rows are asked for again.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ViewOf {
    /// The document in front, which the plugin is given.
    Document,
    /// The open folder: of use with the permission to read it.
    Folder,
}

/// Something an agent can call.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Tool {
    /// Lowercase letters, digits and `_`.
    pub name: String,
    /// For the model: what it does and when to use it.
    pub description: String,
    /// JSON Schema of its arguments, an object.
    pub parameters: Value,
}

/// A language: how its files are called and how it looks. Data only: the editor's own
/// scanner colors it, and nothing of the plugin runs.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Language {
    /// As VS Code would call it: lowercase letters, digits and `-`.
    pub id: String,
    pub name: String,
    /// Without the dot.
    #[serde(default)]
    pub extensions: Vec<String>,
    /// Whole file names.
    #[serde(default)]
    pub files: Vec<String>,
    #[serde(default)]
    pub line_comments: Vec<String>,
    /// How each opens and closes.
    #[serde(default)]
    pub block_comments: Vec<(String, String)>,
    #[serde(default)]
    pub strings: Vec<Quotes>,
    #[serde(default)]
    pub keywords: Vec<String>,
    #[serde(default)]
    pub constants: Vec<String>,
    #[serde(default)]
    pub ignore_case: bool,
    /// Characters besides letters, digits and `_` that belong to words.
    #[serde(default)]
    pub word_characters: String,
    /// Whether a word starting with a capital letter names a type.
    #[serde(default)]
    pub capital_types: bool,
    /// Brackets and quotes that close themselves, one character each, as in VS Code's
    /// language configurations: `[["(", ")"], ["\"", "\""]]`. Left out: the usual ones.
    #[serde(default)]
    pub auto_closing_pairs: Vec<(String, String)>,
}

/// How a string opens and closes. Longer openings come first.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Quotes {
    pub open: String,
    pub close: String,
    /// The character that makes the next one ordinary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub escape: Option<char>,
    /// Whether it goes on over line ends.
    #[serde(default)]
    pub multiline: bool,
}

/// A command that formats the whole document, for Format Document.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Formatter {
    pub command: String,
    /// VS Code's language ids, such as `rust`.
    pub languages: Vec<String>,
}

impl Manifest {
    /// Reads and checks a manifest.
    pub fn parse(bytes: &[u8]) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Version {
            api: u32,
        }
        // First, so a plugin for a later editor is not called broken.
        if let Ok(Version { api }) = serde_json::from_slice(bytes)
            && api != API
        {
            return Err(format!(
                "it is made for version {api} of the plugin interface, and this editor has \
                 version {API}"
            ));
        }
        let manifest: Self = serde_json::from_slice(bytes)
            .map_err(|e| format!("its plugin.json can't be used: {e}"))?;
        manifest
            .check()
            .map_err(|e| format!("its plugin.json can't be used: {e}"))?;
        Ok(manifest)
    }

    fn check(&self) -> Result<(), String> {
        check_id("id", &self.id)?;
        // It becomes a folder's name: also not `con` and the like.
        fileops::validate_name(&self.id)?;
        check_line("name", &self.name, MAX_NAME)?;
        check_line("version", &self.version, MAX_VERSION)?;
        if !self.description.is_empty() {
            check_line("description", &self.description, MAX_DESCRIPTION)?;
        }
        // A plain name: never a path to somewhere else.
        if let Some(wasm) = &self.wasm {
            fileops::validate_name(wasm).map_err(|e| format!("wasm: {e}"))?;
        }
        if self.commands.len() > MAX_COMMANDS
            || self.formatters.len() > MAX_FORMATTERS
            || self.status.len() > MAX_STATUS
            || self.views.len() > MAX_VIEWS
            || self.tools.len() > MAX_TOOLS
            || self.languages.len() > MAX_NEW_LANGUAGES
        {
            return Err(format!(
                "it brings too much: at most {MAX_COMMANDS} commands, {MAX_FORMATTERS} \
                 formatters, {MAX_STATUS} status items, {MAX_VIEWS} views, {MAX_TOOLS} \
                 tools and {MAX_NEW_LANGUAGES} languages"
            ));
        }
        let runs = !(self.commands.is_empty()
            && self.formatters.is_empty()
            && self.status.is_empty()
            && self.views.is_empty()
            && self.tools.is_empty());
        if !runs && self.languages.is_empty() {
            return Err(
                "it brings nothing: no commands, formatters, status items, views, tools or \
                        languages"
                    .into(),
            );
        }
        if runs != self.wasm.is_some() {
            return Err(match runs {
                true => "what it brings needs code, and it names none (wasm)",
                false => "it has code (wasm) and nothing that uses it",
            }
            .into());
        }
        for (i, command) in self.commands.iter().enumerate() {
            check_id("a command's id", &command.id)?;
            check_line("a command's title", &command.title, MAX_NAME)?;
            if self.commands[..i].iter().any(|c| c.id == command.id) {
                return Err(format!("two commands are called {}", command.id));
            }
            for key in [&command.key, &command.mac].into_iter().flatten() {
                check_line("a command's key", key, MAX_KEY)?;
            }
        }
        for formatter in &self.formatters {
            check_id("a formatter's command", &formatter.command)?;
            if formatter.languages.is_empty() || formatter.languages.len() > MAX_LANGUAGES {
                return Err("a formatter needs 1 to 100 languages".into());
            }
            for language in &formatter.languages {
                check_line("a formatter's language", language, MAX_ID)?;
            }
        }
        for item in &self.status {
            check_id("a status item's command", &item.command)?;
            check_line("a status item's title", &item.title, MAX_NAME)?;
            if item.languages.len() > MAX_LANGUAGES {
                return Err("a status item has more than 100 languages".into());
            }
            for language in &item.languages {
                check_line("a status item's language", language, MAX_ID)?;
            }
            if let Some(click) = &item.click
                && !self.commands.iter().any(|c| c.id == *click)
            {
                return Err("a status item's click is not one of its commands".into());
            }
        }
        for (i, view) in self.views.iter().enumerate() {
            check_id("a view's id", &view.id)?;
            check_line("a view's title", &view.title, MAX_NAME)?;
            if self.views[..i].iter().any(|v| v.id == view.id) {
                return Err(format!("two views are called {}", view.id));
            }
            if view.of == ViewOf::Folder && !self.asks_for(Permission::WorkspaceRead) {
                return Err(format!(
                    "the view {} is of the folder, and there is no permission “workspace:read”",
                    view.id
                ));
            }
        }
        for (i, tool) in self.tools.iter().enumerate() {
            self.check_tool(tool)?;
            if self.tools[..i].iter().any(|t| t.name == tool.name) {
                return Err(format!("two tools are called {}", tool.name));
            }
        }
        for language in &self.languages {
            language.check()?;
        }
        Ok(())
    }

    fn check_tool(&self, tool: &Tool) -> Result<(), String> {
        let good = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_';
        if tool.name.is_empty() || !tool.name.chars().all(good) {
            return Err("a tool's name must be lowercase letters, digits and “_”".into());
        }
        if self.tool_name(tool).len() > MAX_TOOL_NAME {
            return Err(format!(
                "the tool {}'s name and the plugin's id are too long together",
                tool.name
            ));
        }
        check_line(
            "a tool's description",
            &tool.description,
            MAX_TOOL_DESCRIPTION,
        )?;
        if tool.parameters.get("type").and_then(Value::as_str) != Some("object") {
            return Err(format!(
                "the parameters of the tool {} must be a JSON Schema with the type “object”",
                tool.name
            ));
        }
        if tool.parameters.to_string().len() > MAX_PARAMETERS {
            return Err(format!(
                "the parameters of the tool {} are longer than 16 KB",
                tool.name
            ));
        }
        Ok(())
    }

    /// What the model calls `tool`: with the plugin's id, so it can't pass for one of the
    /// agent's own tools or another plugin's.
    pub fn tool_name(&self, tool: &Tool) -> String {
        format!("{}__{}", self.id, tool.name)
    }

    /// Whether the user has to allow `permission` for it.
    pub fn asks_for(&self, permission: Permission) -> bool {
        self.permissions.contains(&permission)
    }

    /// The command that formats documents of `language` (VS Code's id).
    pub fn formatter(&self, language: &str) -> Option<&str> {
        self.formatters
            .iter()
            .find(|f| f.languages.iter().any(|l| l == language))
            .map(|f| f.command.as_str())
    }
}

impl StatusItem {
    /// Whether it is for documents of `language` (VS Code's id).
    pub fn is_for(&self, language: &str) -> bool {
        self.languages.is_empty() || self.languages.iter().any(|l| l == language)
    }
}

impl Language {
    fn check(&self) -> Result<(), String> {
        check_id("a language's id", &self.id)?;
        check_line("a language's name", &self.name, MAX_ID)?;
        let of = |what: &str| format!("{what} of the language {}", self.name);
        if self.extensions.is_empty() && self.files.is_empty() {
            return Err(format!(
                "the language {} has no extensions and no files",
                self.name
            ));
        }
        let too_many = [
            self.extensions.len(),
            self.files.len(),
            self.line_comments.len(),
            self.block_comments.len(),
            self.strings.len(),
        ]
        .iter()
        .any(|n| *n > MAX_MARKS);
        if too_many || self.keywords.len() > MAX_WORDS || self.constants.len() > MAX_WORDS {
            return Err(format!("the language {} has too many parts", self.name));
        }
        for extension in &self.extensions {
            let good = |c: char| c.is_alphanumeric() || matches!(c, '-' | '_' | '+' | '#');
            if extension.is_empty() || extension.len() > MAX_ID || !extension.chars().all(good) {
                return Err(format!(
                    "{} must be written without the dot, as in “toml”",
                    of("an extension")
                ));
            }
        }
        for file in &self.files {
            check_line(&of("a file"), file, MAX_ID)?;
        }
        // None may be empty: the scanner would find it everywhere.
        let marks = (self.line_comments.iter())
            .chain(self.block_comments.iter().flat_map(|(a, b)| [a, b]))
            .chain(self.strings.iter().flat_map(|q| [&q.open, &q.close]));
        for mark in marks {
            check_line(&of("a comment or string mark"), mark, MAX_ID)?;
        }
        for word in self.keywords.iter().chain(&self.constants) {
            check_line(&of("a word"), word, MAX_ID)?;
            if word.contains(char::is_whitespace) {
                return Err(format!("{}, “{word}”, has a space", of("a word")));
            }
        }
        if self.auto_closing_pairs.len() > MAX_PAIRS {
            return Err(format!(
                "the language {} has too many autoClosingPairs",
                self.name
            ));
        }
        for (open, close) in &self.auto_closing_pairs {
            // Letters and digits are typed in words; they never pair.
            let single = |s: &str| {
                let mut chars = s.chars();
                matches!((chars.next(), chars.next()), (Some(c), None)
                    if !c.is_whitespace() && !c.is_control() && !c.is_alphanumeric())
            };
            if !single(open) || !single(close) {
                return Err(format!(
                    "{} must be one character each, not a letter or a digit, as in [\"(\", \")\"]",
                    of("autoClosingPairs")
                ));
            }
        }
        if !self.word_characters.is_empty() {
            check_line(&of("wordCharacters"), &self.word_characters, MAX_ID)?;
            if self.word_characters.contains(char::is_whitespace) {
                return Err(format!("{} has a space", of("wordCharacters")));
            }
        }
        Ok(())
    }
}

fn check_id(what: &str, id: &str) -> Result<(), String> {
    let good = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-';
    if id.is_empty() || id.len() > MAX_ID || !id.chars().all(good) || id.starts_with('-') {
        return Err(format!(
            "{what} must be 1 to {MAX_ID} lowercase letters, digits and “-”"
        ));
    }
    Ok(())
}

/// Text shown to the user on one line: nothing in it may break out of the line or make
/// it read differently than it is.
fn check_line(what: &str, line: &str, max: usize) -> Result<(), String> {
    if line.trim().is_empty() {
        return Err(format!("{what} is empty"));
    }
    if line.chars().count() > max {
        return Err(format!("{what} is longer than {max} characters"));
    }
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    if line.chars().any(hidden) {
        return Err(format!("{what} has characters that can't be seen"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOOD: &str = r##"{
        "id": "text-tools", "name": "Text Tools", "version": "1.0.0", "api": 1,
        "wasm": "text_tools.wasm", "permissions": ["workspace:read"],
        "commands": [{ "id": "sort", "title": "Sort Lines" }],
        "formatters": [{ "command": "format", "languages": ["ini"] }],
        "status": [{ "command": "words", "title": "Words", "click": "sort" }],
        "views": [{ "id": "parts", "title": "Parts", "of": "folder" }],
        "tools": [{ "name": "look_up", "description": "Looks a word up.",
                    "parameters": { "type": "object" } }],
        "languages": [{ "id": "toy", "name": "Toy", "extensions": ["toy"],
                        "lineComments": ["#"], "keywords": ["let"],
                        "strings": [{ "open": "'", "close": "'" }] }]
    }"##;

    #[test]
    fn a_plugin_that_only_describes_languages_has_no_code() {
        let language = r#""languages": [{ "id": "toy", "name": "Toy", "files": ["Toyfile"] }]"#;
        let head = r#""id": "toy", "name": "Toy", "version": "1", "api": 1"#;
        let parse = |rest: &str| Manifest::parse(format!("{{{head}, {rest}}}").as_bytes());
        assert_eq!(parse(language).unwrap().wasm, None);
        assert!(parse(&format!(r#"{language}, "wasm": "a.wasm""#)).is_err());
        assert!(parse(r#""commands": [{ "id": "a", "title": "A" }]"#).is_err());
        assert!(parse(r#""wasm": "a.wasm""#).is_err());
    }

    #[test]
    fn a_manifest_is_read() {
        let m = Manifest::parse(GOOD.as_bytes()).unwrap();
        assert_eq!(m.id, "text-tools");
        assert!(m.asks_for(Permission::WorkspaceRead));
        assert_eq!(m.formatter("ini"), Some("format"));
        assert_eq!(m.formatter("rust"), None);
        assert!(m.status[0].is_for("rust"));
        assert_eq!(m.tool_name(&m.tools[0]), "text-tools__look_up");
    }

    #[test]
    fn a_later_interface_is_named_as_the_reason() {
        let later = GOOD.replace("\"api\": 1", "\"api\": 2, \"new\": true");
        let err = Manifest::parse(later.as_bytes()).unwrap_err();
        assert!(err.contains("version 2"), "{err}");
    }

    #[test]
    fn what_could_mislead_or_escape_is_refused() {
        for (from, to) in [
            ("text-tools\"", "../evil\""),
            ("text-tools\"", "Text\""),
            ("text-tools\"", "con\""),
            ("text_tools.wasm", "../../evil.wasm"),
            ("text_tools.wasm", "C:\\\\evil.wasm"),
            ("Text Tools", "Good\\u202elive"),
            ("Text Tools", "Two\\nlines"),
            ("Text Tools", " "),
            ("Sort Lines", ""),
            ("workspace:read", "workspace:everything"),
            ("\"api\": 1", "\"api\": 1, \"unknown\": 1"),
            ("[\"ini\"]", "[]"),
            ("\"id\": \"sort\"", "\"id\": \"sort it\""),
            ("\"click\": \"sort\"", "\"click\": \"other\""),
            ("\"id\": \"parts\"", "\"id\": \"a.b\""),
            ("\"of\": \"folder\"", "\"of\": \"everything\""),
            ("\"workspace:read\"", ""),
            ("look_up", "look-up"),
            ("look_up", &"x".repeat(60)),
            ("\"type\": \"object\"", "\"type\": \"string\""),
            ("[\"toy\"]", "[\".toy\"]"),
            ("[\"toy\"]", "[]"),
            ("[\"#\"]", "[\"\"]"),
            ("\"close\": \"'\"", "\"close\": \"\""),
            ("[\"let\"]", "[\"let it\"]"),
        ] {
            let bad = GOOD.replacen(from, to, 1);
            assert_ne!(bad, GOOD);
            assert!(Manifest::parse(bad.as_bytes()).is_err(), "{to}");
        }
        let twice = GOOD.replace(
            r#"[{ "id": "sort", "title": "Sort Lines" }]"#,
            r#"[{ "id": "sort", "title": "A" }, { "id": "sort", "title": "B" }]"#,
        );
        assert!(Manifest::parse(twice.as_bytes()).is_err());
        assert!(Manifest::parse(b"").is_err());
    }
}
