//! Vue's language server and TypeScript's work on a `.vue` file together. Vue's server knows
//! templates and styles, and asks its editor to put questions about the script to
//! TypeScript's, which runs with Vue's plugin; without answers it answers nothing itself.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

/// The id of Vue's server, and of TypeScript's beside it.
pub const SERVER: &str = "vue-language-server";
pub const TYPESCRIPT: &str = "vue-typescript";

/// The notifications the questions and answers come in.
pub const QUESTION: &str = "tsserver/request";
pub const ANSWER: &str = "tsserver/response";
/// The command of TypeScript's server that puts a question to TypeScript.
pub const ASK: &str = "typescript.tsserverRequest";

const PLUGIN: &str = "@vue/typescript-plugin";

/// A question of Vue's server for TypeScript.
#[derive(Debug, PartialEq)]
pub struct Question {
    pub id: Value,
    command: String,
    arguments: Value,
}

impl Question {
    /// Reads [`QUESTION`]'s parameters: `[id, command, arguments]`, in a list of their own
    /// or not. Only the plugin's own questions are passed on, which look and change nothing.
    /// Fails with the id of a question that gets no answer, if it has one.
    pub fn read(params: Value) -> Result<Self, Option<Value>> {
        let params = match params {
            Value::Array(mut list) if list.first().is_some_and(Value::is_array) => {
                list.swap_remove(0)
            }
            params => params,
        };
        let Value::Array(params) = params else {
            return Err(None);
        };
        let mut params = params.into_iter();
        let id = (params.next())
            .filter(|id| id.is_number() || id.is_string())
            .ok_or(None)?;
        match params.next() {
            Some(Value::String(command)) if command.starts_with("_vue:") => Ok(Self {
                id,
                command,
                arguments: params.next().unwrap_or_default(),
            }),
            _ => Err(Some(id)),
        }
    }

    /// The parameters of `workspace/executeCommand` for TypeScript's server.
    pub fn command(&self) -> Value {
        json!({
            "command": ASK,
            "arguments": [self.command, self.arguments, { "isAsync": true, "lowPriority": true }],
        })
    }
}

/// [`ANSWER`]'s parameters for question `id`, from what [`ASK`] returned.
pub fn answer(id: Value, mut returned: Value) -> Value {
    let body = returned.get_mut("body").map(Value::take);
    json!([[id, body]])
}

/// What TypeScript's server is started with to load the plugin that came with the Vue
/// server `program`. `None` if there is no plugin. Looks on the disk.
pub fn typescript_options(program: &Path) -> Option<Value> {
    Some(json!({
        "plugins": [{ "name": PLUGIN, "location": plugin_folder(program)?, "languages": ["vue"] }]
    }))
}

/// The folder whose `node_modules` has the plugin: that of the server's package, or one
/// above it.
fn plugin_folder(program: &Path) -> Option<PathBuf> {
    let package = Path::new("node_modules")
        .join("@vue")
        .join("language-server");
    // npm puts a script next to its packages on Windows, and a link into them elsewhere.
    let script = program.parent()?.join(package);
    // Windows' full form of a path means nothing to Node.js.
    let linked = match cfg!(windows) {
        true => None,
        false => std::fs::canonicalize(program).ok(),
    };
    let linked = linked.as_deref().unwrap_or(program);
    (script.ancestors())
        .chain(linked.ancestors().skip(1))
        .take(64)
        .find(|dir| dir.join("node_modules").join(PLUGIN).is_dir())
        .map(Path::to_path_buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn questions_are_read_and_answered() {
        let read = |params| Question::read(params).unwrap();
        let question = read(json!([[1, "_vue:projectInfo", { "file": "a.vue" }]]));
        assert_eq!(
            question,
            read(json!([1, "_vue:projectInfo", { "file": "a.vue" }]))
        );
        assert_eq!(
            question.command()["arguments"][0],
            json!("_vue:projectInfo")
        );
        assert_eq!(question.command()["arguments"][1]["file"], json!("a.vue"));
        // What could change something is refused, and still gets an answer.
        assert_eq!(
            Question::read(json!([[2, "applyCodeActionCommand", {}]])),
            Err(Some(json!(2)))
        );
        for bad in [
            json!(null),
            json!([]),
            json!([[]]),
            json!({}),
            json!([[{}, "_vue:x"]]),
        ] {
            assert_eq!(Question::read(bad), Err(None));
        }

        let returned = json!({ "success": true, "body": { "a": 1 } });
        assert_eq!(answer(json!(1), returned), json!([[1, { "a": 1 }]]));
        assert_eq!(answer(json!(1), Value::Null), json!([[1, null]]));
    }

    #[test]
    fn the_plugin_is_found_where_npm_puts_it() {
        let base = std::env::temp_dir().join(format!("lsp-vue-{}", std::process::id()));
        let own = |dir: &Path| dir.join("node_modules").join("@vue");
        let program = base.join("npm").join("vue-language-server.cmd");
        std::fs::create_dir_all(own(&base.join("npm")).join("language-server")).unwrap();
        std::fs::write(&program, "").unwrap();
        assert_eq!(typescript_options(&program), None);
        // Next to the server's package, then inside it (as npm does for programs).
        std::fs::create_dir_all(own(&base.join("npm")).join("typescript-plugin")).unwrap();
        assert_eq!(plugin_folder(&program), Some(base.join("npm")));
        let package = own(&base.join("npm")).join("language-server");
        std::fs::create_dir_all(own(&package).join("typescript-plugin")).unwrap();
        assert_eq!(plugin_folder(&program), Some(package.clone()));
        // Where a link leads.
        let script = package.join("bin").join("vue-language-server.js");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, "").unwrap();
        assert_eq!(
            plugin_folder(&script).unwrap().canonicalize().unwrap(),
            package.canonicalize().unwrap()
        );
        std::fs::remove_dir_all(&base).ok();
    }
}
