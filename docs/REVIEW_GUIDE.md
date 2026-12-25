# Review guide for outside reviewers (AI or human)

You are reviewing **Knurl**, a native code editor and AI agent platform written in Rust.
This guide is your map: what the program is, where each part lives, which rules it keeps,
where the risky edges are, and how to hand in what you find.

**Read-only.** You do not change code, docs, settings, git state or anything outside
the `review/` folder. You write findings, and the primary maintainer reviews each one,
then applies what holds up. Section 9 gives the format.

---

## 1. What Knurl is

A desktop code editor that aims to do what VS Code does while staying fast and light:
native Rust, drawn on the GPU with [GPUI](https://crates.io/crates/gpui), no browser
engine for its own interface. Heavy things (language servers, debuggers, AI agents,
VS Code extension programs) are separate processes, started on first use and only
when the user turned them on.

- About 30 crates and 160,000 lines of Rust, plus a small Node.js host for VS Code
  extensions (`crates/extensions/host/*.cjs`).
- Tested mostly on Windows 11. Linux and macOS code exists but has not been run.
- Not public yet: no release, no signing, no telemetry.

### The priority order (from [CLAUDE.md](../CLAUDE.md), mandatory)

**Security and correctness > data safety > performance > everything else.**

1. Every outside input is untrusted: files, settings, keybindings, paths, clipboard,
   process output, network answers, extension and AI-agent output.
2. No shell strings: programs get argument arrays. No path traversal: paths are resolved
   and checked before any read or write outside the opened folder.
3. Secrets live in the OS credential store only. No telemetry.
4. Agents and extensions get least privilege, behind explicit user approval.
5. Bounded everything (lists, caches, histories, messages, files read).
6. No `unwrap()`/`expect()` on outside data. Errors are shown in the UI, and the editor
   keeps working.
7. The UI thread never blocks: disk, network, processes and large work run in the background.
8. Data safety: atomic writes, external changes noticed, no lossy save.
9. Tests come with the code. The UI is honest: nothing that does nothing, no fake data.
10. References (VS Code, Zed, OpenCode and others) are inspiration only; their code is
    never copied or depended on ([ADR-021](architecture/ARCHITECTURAL_DECISIONS.md)).
    Familiar conventions (command IDs, shortcuts, setting names) are fine.

A finding that shows a break of one of these rules is always welcome.

---

## 2. Building and testing

Windows, Rust stable, from the repository root:

```sh
cargo build -p knurl                      # the editor (target/debug/knurl.exe)
cargo test --workspace                    # about 960 tests
cargo clippy --workspace --all-targets -- -D warnings
bash script/check-dependency-rules.sh     # crates below the UI stay GPUI-free
```

- Builds are large (tens of GB in `target/`). If you only read code, you don't need one.
- If you run the editor, use a profile of your own: `knurl --user-data-dir <empty folder>`.
  Never use the maintainer's real profile (`%APPDATA%\knurl`) or their projects.
- Some tests start real programs (Node.js, git, a web view). Tests that need tools that
  aren't installed are skipped or ignored, never failed.
- Don't run `knurl-sandbox setup` or `remove`. They create or remove a Windows account
  and firewall filters, and need an administrator.

---

## 3. The map

### 3.1 Crates by layer

Lower layers never depend on higher ones. Every crate except `ui`, `editor`,
`workbench` and `app` must stay free of GPUI; the script above enforces it.

| Layer | Crate | What it holds |
|---|---|---|
| Base | `text` | Rope buffer, line/word helpers, safe loading and **atomic saving** |
| | `settings` | settings.json (VS Code format, comments allowed), config folder, trusted folders, migration of the old folder |
| | `secrets` | OS credential store (Windows Credential Manager, Keychain, Secret Service), never a file |
| | `procs` | Starting helper programs: PATH lookup that ignores relative entries, no console windows, kill the whole tree, measuring use |
| | `jsonrpc` | JSON-RPC 2.0 framing and client, shared by LSP, DAP and ACP |
| Services (no UI) | `syntax` | Incremental tree-sitter parsing, highlight captures |
| | `search` | Search and replace across a folder (ripgrep's crates) |
| | `fileops` | Create/rename/delete-to-trash, folder watching, **confining agent paths** (`confined.rs`) |
| | `git` | Git CLI run safely, status, branches, worktree copies for agents (`copies.rs`) |
| | `terminal` | Shell in a pseudo-terminal, screen state |
| | `lsp`, `dap` | Language Server and Debug Adapter Protocol clients |
| | `tasks` | tasks.json, auto-detected tasks, variables, order, tasks provided by extensions (`provided.rs`) |
| | `session` | Open tabs and unsaved text kept on disk; per-folder files with a lock |
| | `extensions` | Open VSX, reading `.vsix`, converting themes/icons/snippets; running extension programs (`programs/`) |
| | `pages` | Web pages of extensions in WebView2 (Windows), confined to what the extension may reach |
| | `plugins` | Knurl's own WebAssembly plugins: manifest, install, protocol |
| AI | `agent-providers` | HTTP to model providers, streaming, one event format |
| | `agent` | Knurl's own agent: workspace, tools, policy, session log, loop |
| | `acp` | Agent Client Protocol client (Gemini CLI, OpenCode, Codex adapters, ...) |
| | `claude_code` | Claude Code driven through its own stream-json interface, permission prompts answered by the editor |
| UI | `ui` | Themes, colors, fonts, Markdown, shared widgets |
| | `keymap` | Command registry, VS Code default shortcuts, user keybindings |
| | `editor` | The text editor view: input, selection, undo, rendering |
| | `workbench` | Everything in the window (73,000 lines, see 3.2) |
| | `app` | `main`, window creation, crash reports |

**Helper programs**, each a separate executable:

| Program | Crate | Job |
|---|---|---|
| `knurl-agent` | `agent-cli` | Knurl's agent in a terminal, or behind the editor over ACP; also an MCP server for plugin tools |
| `knurl-run` | `run-helper` | Runs Run Code and task steps, each an argument list, never a shell string |
| `knurl-plugin` | `plugin-host` | Runs a WebAssembly plugin with memory and time limits |
| `knurl-sandbox` | `sandbox` | Windows sandbox for agent commands: own account, no network, few rights |

**Node.js extension host** (`crates/extensions/host/`): `main.cjs` (start, permissions,
JSON-RPC to the editor), `api.cjs` (our own `vscode` module), plus `documents`,
`editors`, `languages`, `pages`, `settings`, `storage`, `tasks`, `terminals`, `views`,
`types` and `glob`. It runs with Node's permission model: reads the extension and the
project, writes only its own storage, no child processes, no network, unless the user
gave that one extension full access.

### 3.2 Inside `workbench`

| Where | What |
|---|---|
| `workspace.rs`, `workspace/` | The window: tabs and groups, saving, sessions (`session.rs`), tasks (`tasks.rs`, `extension_tasks.rs`), Run Code, debugging, source control, the extension host bridge (`extension_host.rs`), web pages, plugins, the command sandbox (`command_sandbox.rs`), agent file edits (`agent_files.rs`) |
| `agent_panel.rs`, `agent_panel/` | The right panel: chats with agents (`chats.rs`, `claude.rs`, `launch.rs`, `timeline.rs`), copies of the project per chat, the **shared task** (`team.rs`, `team/file.rs`, `split.rs`, `checks.rs`, `render_team.rs`) |
| `language_servers.rs`, `language_servers/` | Starting servers per language, trust gating, extension language servers (`host.rs`), web page requests (`web_pages.rs`) |
| `extensions.rs`, `extensions_view.rs`, `extension_*.rs` | Install/uninstall, the Extensions view, extension menus, views, secrets, pictures |
| `consent.rs`, `questions.rs` | Questions to the user; the safe answer is the default |
| `untrusted_text.rs` | Cleaning text from outside before it is shown (control and direction characters) |
| `source_control/`, `debugger/`, `run_code/`, `image_view/` | Their views |
| `file_tree.rs`, `quick_input.rs`, `search_view.rs`, `terminal_panel.rs`, ... | The other views |

---

## 4. How the main paths work

- **A key press:** GPUI event → `keymap` resolves the binding and `when` clause → command
  → `editor` changes the rope (edits are batched for undo) → incremental reparse in
  `syntax` on a background thread with a time budget → redraw of the visible lines only.
- **Saving:** `text` writes a temporary file beside the target and renames it over
  (`write_atomically`). It checks the real path still exists first (a rare Windows case
  is covered in `document.rs`, `file_behind`). Unsaved text is also kept by `session` for
  restarts and crashes.
- **Language servers:** started on first use and only in trusted folders (several run
  project code). Messages go through `jsonrpc`; positions are converted UTF-16 ↔ bytes in `lsp`.
- **Agents in the panel:** Claude Code (`claude_code`, stream-json), ACP agents (`acp`) and
  Knurl's own agent (`knurl-agent` over ACP). Every permission request reaches the user.
  A chat may work in its own git worktree copy, and the user brings changes in after review.
- **Shared task:** one agent that can't edit splits a task into at most five parts; each
  part runs in its own copy, is checked by a fresh agent, and repaired once. A part may need
  earlier parts. The state is kept in `sessions/<hash>/agent-task.json`: versioned,
  strictly validated on read, writes numbered so an older one never replaces a newer one,
  and written also when the window closes. See [MULTI_AGENT_ARCHITECTURE.md](architecture/MULTI_AGENT_ARCHITECTURE.md).
- **Knurl's own agent:** a loop in `agent`: model asks for a tool → the policy decides
  allow / ask / deny → the tool runs confined to the project (`fileops::confined`) →
  the result goes back. Commands run only in `knurl-sandbox`.
- **VS Code extensions:** data (themes, icons, snippets, grammars) is converted, and the
  code doesn't run. Programs run only if the user switched them on (`extensions.runPrograms`)
  and only in trusted folders, in the Node host above, with limits by default
  ([ADR-032](architecture/ARCHITECTURAL_DECISIONS.md)). Their views, menus, terminals,
  tasks and web pages are drawn or run by the editor, which checks every request.
- **Plugins:** WebAssembly, one exported function, run by `knurl-plugin` with limits and
  only the capabilities granted at install ([PLUGIN_ARCHITECTURE.md](architecture/PLUGIN_ARCHITECTURE.md)).

---

## 5. Trust boundaries: what to attack

For each boundary, the invariant that must hold and where to look. Breaking any of these
is a high-value finding.

| Boundary | Must hold | Look at |
|---|---|---|
| Files of the project, the project's settings | Opening a folder runs nothing until the folder is trusted; the trust question defaults to "no" | `settings/src/trust.rs`, `workbench/src/consent.rs`, `language_servers.rs` |
| Agent file tools | No read or write outside the project, also through links, `..`, junctions or 8.3 names; never into `.git` or `.knurl` | `fileops/src/confined.rs`, `workbench/src/workspace/agent_files.rs` |
| Agent commands | Run in the sandbox account: no user files, no network, own desktop | `crates/sandbox`, [AGENT_SECURITY_DESIGN.md](architecture/AGENT_SECURITY_DESIGN.md) (table of attack results) |
| Agent copies (worktrees) | An agent can't redirect `.git` to a repository it made (git runs programs named in a repo's config) | `git/src/copies.rs` |
| Agent and model output shown in the UI | Cleaned of control/bidi characters, bounded, never run | `untrusted_text.rs`, `agent_panel/timeline.rs`, `split.rs` (plan parsing) |
| Extension programs (Node) | Limited by default: no processes, no network, writes only their storage; every editor request checked (paths, commands, sizes) | `extensions/host/main.cjs`, `api.cjs`, `workbench/src/workspace/extension_host.rs`, `language_servers/host.rs` |
| Extension web pages | No network unless full access; a page can't fake a user's click (random per-load mark); file reads confined and metered; keeps the keyboard only when the user gave it | `crates/pages` (`page.js`, `windows.rs`, `site.rs`, `limits.rs`), [SECURITY_MODEL.md](architecture/SECURITY_MODEL.md) |
| Editors of extensions (custom editors) | Only editors the manifest names; text is Knurl's own editor (no second copy); a limited extension writes only the file the user is saving, through the editor, inside the folder, while that save runs | `workspace/custom_editors.rs`, `extensions/host/custom.cjs`, `api.cjs` (`writeFile`), ADR-041 |
| `command:` links from extensions | Only the extension's own commands get arguments; arguments strictly decoded and bounded | `extension_host.rs`, `link_arguments` |
| Extension tasks | Run only in trusted folders; a limited extension only inside the open folder; argument lists, no shell strings; a `CustomExecution` task starts nothing | `tasks/src/provided.rs`, `workspace/extension_tasks.rs`, `workspace/tasks.rs` |
| Extension pseudoterminals | Start nothing; a host reaches only its own; output bounded (piece size, queue, rate) and parsed off the UI thread with the same emulator settings as a shell (no OSC 52); the tab names the extension | `workspace/extension_terminals.rs`, `terminal/src/lib.rs` (`Terminal::pseudo`), `extensions/host/terminals.cjs` |
| Plugins | Only granted capabilities; memory and time limits; protocol messages bounded | `crates/plugin-host`, `crates/plugins` |
| Helper programs | Found only by absolute path or next to the editor, never via relative PATH entries | `crates/procs` |
| Network | Only what the user asked for: model providers, Open VSX, git remotes, and js-debug when the user says Download (one pinned release, SHA-256 checked, unpacked by our own strict tar reader) | `agent-providers/src/client.rs`, `extensions` (`js_debug.rs`) |
| Secrets | Only in the credential store, never logged, never in settings or crash reports | `crates/secrets`, `app/src/crash.rs` |
| Files read from disk (sessions, task file, manifests, settings) | Size-capped before parsing; a damaged file is reported and the editor goes on | `session`, `agent_panel/team/file.rs`, `extensions` |

---

## 6. Performance: the invariants

- Nothing per frame or per keystroke allocates, sorts, parses or touches the disk unless it
  must. Derived data is cached and invalidated by generation counters.
- Only visible rows are drawn (editor, lists, trees, terminal, minimap).
- Parsing has a time budget and runs off the UI thread.
- Results that can be large are capped or virtualized.
- At rest the editor should use about 0.1–0.6% of one core ([ADR-039](architecture/ARCHITECTURAL_DECISIONS.md)).
- Measurements: `bench/` and README "Speed and memory".

Useful performance findings name the path (file, function), why it is hot (per key, per
frame, per file in a folder), and what it costs. Better still if they say how to measure it.

---

## 7. Already known: please don't report these as new

- No final signing, no auto-update, no plugin registry yet (they need a public repository).
- Linux and macOS haven't been run. Only one Windows laptop has been tested.
- Extension programs: pseudoterminals (`createTerminal({ pty })`) and `CustomExecution`
  tasks work also for extensions with limits (ADR-046): they start nothing, and what is
  typed there goes to the extension, as with an input box. The callback gets the task's
  definition without `${...}` variables, and task terminals are not in `window.terminals`.
  Debuggers of extensions work (ADR-045), but adapters on named pipes, adapter trackers
  and "dynamic" configurations are left out. Editors of extensions (custom editors) work,
  tried in the app with our own test extension only; Save As in them, unsaved documents
  of an extension across a restart, and Ctrl+Z pressed inside such a page (not yet tried)
  are the known gaps. None of these has been tried with a
  published extension in the app yet (only with our own test extensions). Web pages
  are Windows-only. A page that takes the keyboard by itself gives it back (`Keyboard` in
  `pages/src/windows.rs`); that a real click into a page still gives it the keyboard has
  not been tried with a real mouse yet.
- The sandbox is Windows-only, runs one command at a time, can't reach programs
  installed for one user only (e.g. `cargo` in the user folder). Name lookups could carry
  a little data out.
- Found in the first review round and already decided (see [review/DECISIONS.md](../review/DECISIONS.md)):
  extensions with limits share one host process, so one can act as another and read its
  storage and secrets (one process each is an open decision); an atomic save drops
  Windows ACLs, other streams and hard links (ReplaceFileW planned); Ctrl+S saves on the
  UI thread; the sandbox closes `.git` and the like in the 20,000 folders nearest the
  top of a project only, and says so for larger ones.
- Remote development (SSH) isn't built: it is "coming soon", after version 1 (design only,
  in [REMOTE_DESIGN.md](architecture/REMOTE_DESIGN.md)).
- The full list: [ROADMAP.md](architecture/ROADMAP.md) and the "Open" lines of each ADR.

A *new* consequence of a known limit (say, a way to use a name lookup to leak more than a
little) is a new finding.

---

## 8. Where review helps most

In this order:

1. **Confinement:** `fileops/src/confined.rs`, `sandbox`, `git/src/copies.rs`. Any escape.
2. **The extension boundary:** every request handler in `extension_host.rs` and
   `language_servers/host.rs`, and the permission flags in `extensions/host/main.cjs`.
   Look for a request that reads, writes or runs something it shouldn't, or that has no size limit.
3. **Web pages:** `crates/pages`. Faking user activation, reaching the network, reading
   files outside the allowed roots, resource exhaustion.
4. **Parsing untrusted files:** session files, the shared task file, `.vsix` packages
   (zip bombs, paths in archives), manifests, tasks.json, settings.
5. **Data safety:** saving (`text/src/document.rs`), sessions, auto save, and the shared
   task file under races (two windows, a crash mid-write).
6. **Agent permission flow:** can an agent's answer, a file it reads, or a tool result make
   the editor approve something without the user? (`agent/src/policy.rs`, `claude_code`,
   `acp`, `agent_panel/question.rs`)
7. **Hot paths:** `editor` rendering and input, `syntax`, `search`, the file tree with
   100,000 files.
8. Code quality, simplifications and missing tests, especially around user data.

---

## 9. How to hand in findings

Write **one Markdown file per review session** in `review/inbox/`, named
`<date>-<reviewer>-<topic>.md` (for example `2026-12-26-gemini-confinement.md`).
Change nothing else.

For each finding:

```markdown
### <short title>

- **Kind:** security | data-safety | correctness | performance | quality | test
- **Severity:** critical | high | medium | low
- **Where:** `crates/x/src/y.rs:123` (function `name`)
- **What happens:** the concrete input or state, and the wrong result. Be exact.
- **Why it matters:** the impact for a user.
- **Evidence:** the code path you followed, a command you ran, or a test that fails.
  Say plainly if you did not run anything.
- **Suggested fix:** in words or a short diff. Note trade-offs and what else it touches.
- **Test:** the test that would have caught it.
```

Severity:
- **critical:** outside input runs code, leaks secrets or user files, or destroys data,
  with no user action.
- **high:** the same, needing an unusual but plausible action; or a confinement or
  permission check that can be bypassed.
- **medium:** wrong behavior, data at risk in a narrow case, a missing limit, or a
  measurable slowdown on a hot path.
- **low:** quality, clarity, minor inefficiency, a missing test.

Rules for findings:
- **Check before you report.** Follow the code to the end, and read the tests next to it
  (`tests.rs`, `#[cfg(test)]`, `crates/*/tests/`). Many checks happen one layer up.
  A finding marked "unsure" is fine, but say so.
- **No copied code** from VS Code, Zed or other projects. Describe the idea instead.
- **No new dependency** without a reason why our own code can't do it, its licence
  (MIT/Apache/BSD only), and its size.
- **Don't suggest** telemetry, weaker defaults "for convenience", shell-string commands,
  or `unwrap` on outside data.
- Keep it to things that matter. Ten verified findings beat fifty guesses.

The maintainer answers each finding in `review/DECISIONS.md` (accepted, accepted with
changes, or declined, with the reason and the commit) and applies the accepted ones.

---

## 10. Documents worth reading

| Document | For |
|---|---|
| [CLAUDE.md](../CLAUDE.md) | The mandatory rules |
| [architecture/ARCHITECTURE.md](architecture/ARCHITECTURE.md) | The big picture and why |
| [architecture/ARCHITECTURAL_DECISIONS.md](architecture/ARCHITECTURAL_DECISIONS.md) | 41 decisions (ADRs) with reasons and open points |
| [architecture/SECURITY_MODEL.md](architecture/SECURITY_MODEL.md) | Trust boundaries and commitments |
| [architecture/AGENT_SECURITY_DESIGN.md](architecture/AGENT_SECURITY_DESIGN.md) | Agent threat model, sandbox design, attack results |
| [architecture/REPOSITORY_ARCHITECTURE.md](architecture/REPOSITORY_ARCHITECTURE.md) | Crate layout and dependency rules |
| [architecture/MULTI_AGENT_ARCHITECTURE.md](architecture/MULTI_AGENT_ARCHITECTURE.md) | Several agents, the shared task |
| [architecture/EXTENSION_COMPATIBILITY.md](architecture/EXTENSION_COMPATIBILITY.md) | What of VS Code extensions works |
| [architecture/PLUGIN_ARCHITECTURE.md](architecture/PLUGIN_ARCHITECTURE.md) | Plugins |
| [architecture/ROADMAP.md](architecture/ROADMAP.md) | What is done and what is open |
| [../README.md](../README.md) | Features from the user's side |
