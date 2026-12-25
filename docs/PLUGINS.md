# Writing a plugin

A plugin is a folder with two files: `plugin.json`, which says what it brings, and a WebAssembly file with its code. One that only describes a language needs no code: see [Languages](#languages) and [examples/plugins/just-language](../examples/plugins/just-language). Any language that compiles to WebAssembly and has bindings for [WIT](https://component-model.bytecodealliance.org/design/wit.html) will do. This page uses Rust; the whole example is in [examples/plugins/text-tools](../examples/plugins/text-tools).

## 1. The code

```toml
# Cargo.toml
[lib]
crate-type = ["cdylib"]

[dependencies]
wit-bindgen = "0.64"
```

Copy [plugin.wit](../crates/plugin-host/wit/plugin.wit) into a folder `wit` of your project.

```rust
wit_bindgen::generate!({ path: "wit", world: "plugin" });

use knurl::plugin::types::Edit;

struct Shout;

impl Guest for Shout {
    fn run(command: String, input: Input) -> Result<Output, String> {
        match command.as_str() {
            "shout" => Ok(Output {
                edits: vec![Edit {
                    start: 0,
                    end: input.text.len() as u32,
                    text: input.text.to_uppercase(),
                }],
                message: Some("done".into()),
            }),
            _ => Err(format!("there is no command {command}")),
        }
    }
}

export!(Shout);
```

```sh
rustup target add wasm32-unknown-unknown
cargo build --release --target wasm32-unknown-unknown
```

Use this target and not a `wasip` one: plugins have no WASI, so a file made for it is refused.

## 2. plugin.json

```json
{
  "id": "shout",
  "name": "Shout",
  "version": "1.0.0",
  "description": "Makes everything loud.",
  "api": 1,
  "wasm": "shout.wasm",
  "permissions": [],
  "commands": [{ "id": "shout", "title": "Shout" }],
  "formatters": []
}
```

| Field | Meaning |
| --- | --- |
| `id` | Lowercase letters, digits and `-`. A plugin with the same id takes the place of the old one |
| `api` | The version of the interface: 1 |
| `wasm` | The code file, next to `plugin.json`. Leave it out if you only bring languages |
| `commands` | Listed in the command palette as "Shout: Shout". The `id` is what `run` gets |
| `formatters` | `{ "command": "format", "languages": ["ini"] }`: used by Format Document and format on save for these languages (VS Code's ids). The command gets the whole document |
| `permissions` | `"workspace:read"`: read files of the open folder |
| `status`, `views`, `tools`, `languages` | See below |

### Shortcuts

```json
"commands": [{ "id": "shout", "title": "Shout", "key": "ctrl+alt+u", "mac": "cmd+alt+u" }]
```

`key` is written as in VS Code, chords too, and works in text editors. A plugin gets a key only if it is free: never one that the editor, the user or another plugin has, and never one without Ctrl, Alt or Cmd (function keys are fine). If it gets none, the Keyboard Shortcuts editor says why. The user can change it there, or in `keybindings.json` with the command `plugin.shout.shout` (`plugin.`, the plugin's id, `.`, the command's id).

### Status bar items

```json
"status": [{ "command": "words", "title": "Words", "languages": ["markdown"], "click": "shout" }]
```

`run` is called with `command`, and the `message` it answers with is shown (up to 40 characters; no message, no item). `title` is the tooltip, `languages` may be left out for all, and `click` is one of your `commands`. It runs when the document and the cursor have rested for 0.4 s and something changed. It may not answer with edits. An item that fails three times in a row is turned off. Documents over 1 MB have no items.

### Views

```json
"permissions": ["workspace:read"],
"views": [
  { "id": "file", "title": "To Do in This File", "of": "document" },
  { "id": "folder", "title": "To Do in the Folder", "of": "folder" }
]
```

A view is a list or a tree in the side bar. You say what its rows are, and the editor draws them. The code uses the world `plugin-with-views` (with tools too: `plugin-with-tools-and-views`), which has one more function:

```rust
wit_bindgen::generate!({ path: "wit", world: "plugin-with-views" });

fn view(id: String, input: Option<Input>) -> Result<Vec<Row>, String>
```

- A view of the `document` gets the one in front (up to 1 MB). It is asked again when the document has rested for 0.4 s after a change, and when another one comes to the front.
- A view of the `folder` gets no input: it reads files, so it needs `workspace:read` and a folder the user trusts. It is asked again a second after files changed.
- Nothing runs while the view is closed or the side bar shows something else.
- `depth` makes the tree: rows deeper than the one before belong to it. `icon` is a file name, and the row gets the icon of such a file.
- `click` opens a place (`open`, in the folder or, without a file, in the document) or runs one of your commands (`run`).
- If a view fails, the user sees your message with Try Again. It isn't asked again by itself.

[examples/plugins/todo-list](../examples/plugins/todo-list) has one of each.

### Tools for agents

```json
"tools": [{
  "name": "count",
  "description": "Counts the words of a text exactly.",
  "parameters": {
    "type": "object",
    "properties": { "text": { "type": "string" } },
    "required": ["text"]
  }
}]
```

knurl's own agent can call it, as `shout__count`. So can Claude Code and agents connected over ACP, in chats started after the plugin was installed, and any program that speaks MCP and starts `knurl-agent mcp --dir <folder>`. Its code uses the world `plugin-with-tools`, which has one more function:

```rust
wit_bindgen::generate!({ path: "wit", world: "plugin-with-tools" });

fn call_tool(name: String, arguments: String) -> Result<String, String>
```

`arguments` is a JSON object as text, written by a model: check it. The answer is text for the model, of which it gets up to 64 KB. Knurl's own agent doesn't ask the user before each call, since a plugin can change nothing; other agents follow their own rules.

### Languages

```json
"languages": [{
  "id": "toy", "name": "Toy",
  "extensions": ["toy"], "files": ["Toyfile"],
  "lineComments": ["#"], "blockComments": [["/*", "*/"]],
  "strings": [{ "open": "\"", "close": "\"", "escape": "\\", "multiline": false }],
  "keywords": ["let", "if"], "constants": ["true", "false"],
  "ignoreCase": false, "wordCharacters": "-", "capitalTypes": true,
  "autoClosingPairs": [["(", ")"], ["[", "]"], ["\"", "\""]]
}]
```

This is data: the editor's own scanner uses it to color what is on screen, and none of your code runs. It gives colors, Toggle Comment and the brackets and quotes that close themselves (`autoClosingPairs`, up to 16, one character each; left out, the language gets brackets and both quotes). Longer openings come first in `strings`. A language can't take a name or a kind of file that a built-in language has; the user can still choose it for such files with `files.associations`.

## 3. Install it

The "…" menu of the Extensions view → Install Plugin from Folder…, and choose the folder with both files. Install it again after a change.

## What a plugin can do

- **Read the document:** `input` has its text, language, selections and indentation. The text is what the editor shows, also if it isn't saved.
- **Change it:** the edits are places in the text that was given, in bytes of UTF-8, that don't overlap. They are made together. If one place is wrong, or the user typed meanwhile, none is made.
- **Read files,** with `workspace:read`: `read-file` and `list-folder`, with paths relative to the open folder. In a folder the user doesn't trust, every call is an error.
- **Tell something:** `message` appears in the status bar; `log` writes to Output → Plugins.

Compiling your code takes most of the time of a first call. The compiled code is then kept in memory for 30 seconds after each call, so the next ones are quick. But each call gets a fresh instance, so nothing is kept from one to the next. There is no network, clock, randomness or environment. `std::time::Instant::now()` and threads panic.

## Limits

5 seconds, 128 MB of memory, documents up to 4 MB, code up to 16 MB, files up to 4 MB each (2000 reads and 64 MB for one command). A plugin can bring 100 commands, 20 formatters, 5 status items, 5 views (5000 rows each; the rest are counted), 20 tools and 20 languages; the agent uses up to 40 tools of all plugins together.
