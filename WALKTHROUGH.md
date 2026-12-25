# Walkthrough of Knurl, for reviewers

A guided tour of the code in the order worth reading it, then every source file with its
path and size. The rules and the format for findings are in [REVIEW_PROMPT.md](REVIEW_PROMPT.md)
and [docs/REVIEW_GUIDE.md](docs/REVIEW_GUIDE.md); this file only shows the way around.

Knurl is a native Rust code editor drawn with GPUI, with AI agents and VS Code extensions
run under limits. The workspace has 30 crates. Lower layers never depend on higher ones,
and only `ui`, `editor`, `workbench` and `app` use GPUI.

## The tour

Each stop names the files, what they do, and what to look for there.

### 1. Saving files: where user data can be lost
- `crates/text/src/document.rs`: loading with encodings, `write_atomically` (temporary file
  beside the target, then a rename), `file_behind` (the real path behind links).
- `crates/session/src/`: open tabs and unsaved text kept for restarts and crashes, one lock
  per folder. `model.rs` checks what it reads back.
- `crates/workbench/src/workspace/session.rs` and `auto_save.rs`: when the window saves them.
- Look for: a crash between steps, two windows on one folder, a file changed outside.

### 2. Confinement: paths from agents and extensions
- `crates/fileops/src/confined.rs`: every path an agent's tool touches is resolved and must
  stay in the project, also through links, `..`, junctions and 8.3 names; never `.git`.
- `crates/fileops/src/lib.rs`: `is_inside`, file create/rename/delete with checked names.
- `crates/workbench/src/workspace/agent_files.rs`: the agent's edits to open files.
- `crates/git/src/copies.rs`: an agent's copy of the project (git worktree), which must not
  let an agent point `.git` at a repository it made.
- Look for: any way to read or write outside the open folder.

### 3. The command sandbox (Windows)
- `crates/sandbox/src/`: its own Windows account, firewall filters, a restricted token.
- `crates/sandbox/tests/breakout.rs`: the attacks it is tested against.
- `docs/architecture/AGENT_SECURITY_DESIGN.md`: the design and what is still open.

### 4. VS Code extensions: the program side
- `crates/extensions/host/main.cjs`: starts the Node host with Node's permission model
  (reads the extension and the project, writes only its own storage, no processes, no
  network) unless the user gave that extension full access.
- `crates/extensions/host/api.cjs`: our own `vscode` module. `files()` is
  `workspace.fs`; `writeFile` hands one file to the editor while the user saves it in the
  extension's editor (`custom.cjs`, `saving`).
- Other host files: `pages.cjs` (web pages), `custom.cjs` (custom editors), `terminals.cjs`
  (pseudoterminals), `tasks.cjs`, `debug.cjs`, `documents.cjs`, `languages.cjs`.
- Look for: a function that reaches more than its access allows, or has no size limit.

### 5. VS Code extensions: the editor side of every request
- `crates/workbench/src/language_servers/host.rs`: every request of a host is parsed into
  `Ask` (untrusted text) and checked: `host_asks`, `read_ask`.
- `crates/workbench/src/workspace/extension_host.rs`: `extension_asks` answers each kind
  of request; `trusted_now` is full access, or a command the user started.
- `crates/workbench/src/workspace/apply_edit.rs`: edits extensions and servers make.
- `extension_debug.rs`, `extension_tasks.rs`, `extension_terminals.rs`,
  `custom_editors.rs` (same folder): debuggers, tasks, terminals and editors of extensions.
- `crates/extensions/src/`: reading `.vsix` packages and manifests (zip bombs, paths
  inside archives), `programs.rs` and `programs/` (what a manifest contributes).

### 6. Web pages of extensions (Windows, WebView2)
- `crates/pages/src/windows.rs`: the web view, its network rules, the keyboard, `hear`
  (messages from a page, with a random mark the page never sees for real clicks).
- `crates/pages/src/page.js`: the script put in every page.
- `crates/pages/src/site.rs`, `limits.rs`: files a page may read, and every bound.
- `crates/workbench/src/web_page.rs`, `workspace/web_pages.rs`: the tab around a page.
- Look for: a page faking a user's click, reaching the network, reading other files.

### 7. Agents and their permissions
- `crates/agent/src/`: Knurl's own agent; `policy.rs` decides allow, ask or deny for each
  tool, `session.rs` is its log (resumed by `session/load`), `turn.rs` the loop.
- `crates/claude_code/src/`: Claude Code driven over its stream-json interface; its
  permission prompts are answered by the editor's question.
- `crates/acp/src/`: the client for other agents (Agent Client Protocol).
- `crates/workbench/src/agent_panel/`: the panel; `question.rs` asks the user,
  `team.rs` and `team/` run a task shared by several agents.
- Look for: an agent's answer, a file it reads or a tool result that approves something
  without the user.

### 8. Parsing what comes from outside
- `crates/settings/src/`: settings.json (comments allowed), trusted folders.
- `crates/tasks/src/`: tasks.json, variables, tasks from extensions (`provided.rs`).
- `crates/lsp/src/`, `crates/dap/src/`, `crates/jsonrpc/src/`: protocol messages, with
  `MAX_MESSAGE_BYTES` in `jsonrpc/src/transport.rs`.
- `crates/workbench/src/untrusted_text.rs`: text from outside, cleaned before it is shown.

### 9. Hot paths: what runs on every key press or frame
- `crates/editor/src/`: input, selection, undo and drawing of the visible lines.
- `crates/syntax/src/`: incremental parsing on a background thread with a time budget.
- `crates/search/src/`: search across a folder.
- `crates/workbench/src/file_tree.rs`: the file tree, which must cope with 100,000 files.
- Look for: allocation, sorting, parsing or disk work per key press or per frame.

### 10. Everything else
`crates/workbench/src/` holds the rest of the window (source control, debugger views,
terminal panel, quick input, settings page). `crates/ui`, `crates/keymap` and
`crates/app` are drawing, shortcuts and start-up. The helper programs are `agent-cli`
(`knurl-agent`), `run-helper` (`knurl-run`), `plugin-host` (`knurl-plugin`) and `sandbox`
(`knurl-sandbox`).

## Every source file

Paths from the top of the repository, with their number of lines.


### (top level) (2 files, 221 lines)

- `Cargo.toml` (192)
- `deny.toml` (29)

### bench (4 files, 897 lines)

- `bench/editors.py` (324)
- `bench/projects.py` (238)
- `bench/search.py` (70)
- `bench/windows.py` (265)

### crates/acp (6 files, 1,351 lines)

- `crates/acp/Cargo.toml` (13)
- `crates/acp/src/connection.rs` (475)
- `crates/acp/src/files.rs` (52)
- `crates/acp/src/inline_edit.rs` (48)
- `crates/acp/src/lib.rs` (19)
- `crates/acp/src/types.rs` (744)

### crates/agent-cli (10 files, 5,517 lines)

- `crates/agent-cli/Cargo.toml` (30)
- `crates/agent-cli/src/args.rs` (582)
- `crates/agent-cli/src/edit.rs` (328)
- `crates/agent-cli/src/main.rs` (561)
- `crates/agent-cli/src/mcp.rs` (589)
- `crates/agent-cli/src/plugin_tools.rs` (177)
- `crates/agent-cli/src/provider.rs` (369)
- `crates/agent-cli/src/run_command.rs` (428)
- `crates/agent-cli/src/server.rs` (2,091)
- `crates/agent-cli/src/terminal.rs` (362)

### crates/agent-providers (11 files, 2,631 lines)

- `crates/agent-providers/Cargo.toml` (14)
- `crates/agent-providers/src/anthropic.rs` (443)
- `crates/agent-providers/src/client.rs` (547)
- `crates/agent-providers/src/decode.rs` (59)
- `crates/agent-providers/src/error.rs` (196)
- `crates/agent-providers/src/lib.rs` (28)
- `crates/agent-providers/src/models.rs` (523)
- `crates/agent-providers/src/openai_compat.rs` (451)
- `crates/agent-providers/src/retry.rs` (68)
- `crates/agent-providers/src/sse.rs` (177)
- `crates/agent-providers/src/types.rs` (125)

### crates/agent (10 files, 4,616 lines)

- `crates/agent/Cargo.toml` (17)
- `crates/agent/src/compaction.rs` (499)
- `crates/agent/src/context.rs` (175)
- `crates/agent/src/lib.rs` (23)
- `crates/agent/src/policy.rs` (196)
- `crates/agent/src/session.rs` (770)
- `crates/agent/src/tools/files.rs` (921)
- `crates/agent/src/tools/mod.rs` (225)
- `crates/agent/src/turn.rs` (1,643)
- `crates/agent/src/workspace.rs` (147)

### crates/app (5 files, 492 lines)

- `crates/app/Cargo.toml` (20)
- `crates/app/build.rs` (94)
- `crates/app/src/arguments.rs` (76)
- `crates/app/src/crash.rs` (133)
- `crates/app/src/main.rs` (169)

### crates/claude_code (11 files, 4,090 lines)

- `crates/claude_code/Cargo.toml` (15)
- `crates/claude_code/src/auth.rs` (307)
- `crates/claude_code/src/catalog.rs` (210)
- `crates/claude_code/src/connection.rs` (775)
- `crates/claude_code/src/decode.rs` (1,221)
- `crates/claude_code/src/history.rs` (680)
- `crates/claude_code/src/install.rs` (149)
- `crates/claude_code/src/lib.rs` (72)
- `crates/claude_code/src/notes.rs` (73)
- `crates/claude_code/src/question.rs` (131)
- `crates/claude_code/src/tools.rs` (457)

### crates/dap (8 files, 2,747 lines)

- `crates/dap/Cargo.toml` (16)
- `crates/dap/src/adapter.rs` (769)
- `crates/dap/src/client.rs` (594)
- `crates/dap/src/launch.rs` (469)
- `crates/dap/src/lib.rs` (27)
- `crates/dap/src/relay.rs` (227)
- `crates/dap/src/types.rs` (447)
- `crates/dap/tests/debugpy.rs` (198)

### crates/editor (23 files, 14,415 lines)

- `crates/editor/Cargo.toml` (18)
- `crates/editor/src/breakpoints.rs` (196)
- `crates/editor/src/buffer.rs` (1,118)
- `crates/editor/src/decorations.rs` (148)
- `crates/editor/src/diff.rs` (877)
- `crates/editor/src/display_map.rs` (1,722)
- `crates/editor/src/editor.rs` (4,066)
- `crates/editor/src/element.rs` (2,266)
- `crates/editor/src/guides.rs` (169)
- `crates/editor/src/inlay.rs` (69)
- `crates/editor/src/intel.rs` (733)
- `crates/editor/src/intel_view.rs` (1,077)
- `crates/editor/src/lens.rs` (60)
- `crates/editor/src/lib.rs` (52)
- `crates/editor/src/minimap.rs` (420)
- `crates/editor/src/on_screen.rs` (174)
- `crates/editor/src/peek.rs` (150)
- `crates/editor/src/semantic.rs` (182)
- `crates/editor/src/signature_view.rs` (245)
- `crates/editor/src/snippet_session.rs` (244)
- `crates/editor/src/sticky.rs` (254)
- `crates/editor/src/symbol_highlight.rs` (111)
- `crates/editor/src/view_options.rs` (64)

### crates/extensions (42 files, 12,242 lines)

- `crates/extensions/Cargo.toml` (23)
- `crates/extensions/host/api.cjs` (690)
- `crates/extensions/host/custom.cjs` (278)
- `crates/extensions/host/debug.cjs` (478)
- `crates/extensions/host/documents.cjs` (147)
- `crates/extensions/host/editors.cjs` (205)
- `crates/extensions/host/glob.cjs` (74)
- `crates/extensions/host/languages.cjs` (620)
- `crates/extensions/host/main.cjs` (635)
- `crates/extensions/host/pages.cjs` (367)
- `crates/extensions/host/rpc.cjs` (111)
- `crates/extensions/host/settings.cjs` (127)
- `crates/extensions/host/storage.cjs` (92)
- `crates/extensions/host/tasks.cjs` (378)
- `crates/extensions/host/terminals.cjs` (301)
- `crates/extensions/host/tests/debug_driver.cjs` (79)
- `crates/extensions/host/tests/debugger/adapter.js` (1)
- `crates/extensions/host/tests/debugger/main.js` (111)
- `crates/extensions/host/tests/driver.cjs` (197)
- `crates/extensions/host/tests/later/main.js` (14)
- `crates/extensions/host/tests/module/main.js` (7)
- `crates/extensions/host/tests/sample/helper.js` (1)
- `crates/extensions/host/tests/sample/main.js` (363)
- `crates/extensions/host/types.cjs` (806)
- `crates/extensions/host/views.cjs` (280)
- `crates/extensions/src/built_in.rs` (62)
- `crates/extensions/src/icons.rs` (349)
- `crates/extensions/src/js_debug.rs` (402)
- `crates/extensions/src/lib.rs` (633)
- `crates/extensions/src/limits.mjs` (206)
- `crates/extensions/src/open_vsx.rs` (301)
- `crates/extensions/src/package.rs` (263)
- `crates/extensions/src/picture.rs` (114)
- `crates/extensions/src/programs.rs` (828)
- `crates/extensions/src/programs/debug_tests.rs` (183)
- `crates/extensions/src/programs/debuggers.rs` (320)
- `crates/extensions/src/programs/editors.rs` (154)
- `crates/extensions/src/programs/tests.rs` (558)
- `crates/extensions/src/servers.rs` (507)
- `crates/extensions/src/snippet.rs` (98)
- `crates/extensions/src/tests.rs` (345)
- `crates/extensions/src/theme.rs` (534)

### crates/fileops (6 files, 1,766 lines)

- `crates/fileops/Cargo.toml` (17)
- `crates/fileops/src/confined.rs` (315)
- `crates/fileops/src/lib.rs` (536)
- `crates/fileops/src/transfer.rs` (504)
- `crates/fileops/src/trash.rs` (109)
- `crates/fileops/src/watch.rs` (285)

### crates/git (14 files, 5,098 lines)

- `crates/git/Cargo.toml` (12)
- `crates/git/src/blobs.rs` (154)
- `crates/git/src/clone.rs` (371)
- `crates/git/src/command.rs` (474)
- `crates/git/src/copies.rs` (813)
- `crates/git/src/graph.rs` (506)
- `crates/git/src/history.rs` (473)
- `crates/git/src/lib.rs` (140)
- `crates/git/src/log.rs` (116)
- `crates/git/src/ops.rs` (1,250)
- `crates/git/src/pick.rs` (231)
- `crates/git/src/refs.rs` (99)
- `crates/git/src/repo.rs` (127)
- `crates/git/src/status.rs` (332)

### crates/jsonrpc (5 files, 1,027 lines)

- `crates/jsonrpc/Cargo.toml` (13)
- `crates/jsonrpc/src/client.rs` (580)
- `crates/jsonrpc/src/lib.rs` (14)
- `crates/jsonrpc/src/process.rs` (184)
- `crates/jsonrpc/src/transport.rs` (236)

### crates/keymap (6 files, 6,141 lines)

- `crates/keymap/Cargo.toml` (14)
- `crates/keymap/src/commands.rs` (3,809)
- `crates/keymap/src/keys.rs` (380)
- `crates/keymap/src/lib.rs` (899)
- `crates/keymap/src/user.rs` (206)
- `crates/keymap/src/when.rs` (833)

### crates/lsp (11 files, 3,233 lines)

- `crates/lsp/Cargo.toml` (17)
- `crates/lsp/src/config.rs` (158)
- `crates/lsp/src/edits.rs` (869)
- `crates/lsp/src/lib.rs` (28)
- `crates/lsp/src/position.rs` (171)
- `crates/lsp/src/registry.rs` (913)
- `crates/lsp/src/server.rs` (489)
- `crates/lsp/src/sync.rs` (132)
- `crates/lsp/src/uri.rs` (215)
- `crates/lsp/src/vue.rs` (162)
- `crates/lsp/tests/real_server.rs` (79)

### crates/pages (8 files, 3,077 lines)

- `crates/pages/Cargo.toml` (26)
- `crates/pages/src/lib.rs` (206)
- `crates/pages/src/limits.rs` (131)
- `crates/pages/src/page.js` (154)
- `crates/pages/src/script.rs` (90)
- `crates/pages/src/site.rs` (321)
- `crates/pages/src/windows.rs` (1,596)
- `crates/pages/tests/windows.rs` (553)

### crates/plugin-host (6 files, 987 lines)

- `crates/plugin-host/Cargo.toml` (22)
- `crates/plugin-host/src/main.rs` (68)
- `crates/plugin-host/src/run.rs` (407)
- `crates/plugin-host/src/run/tests.rs` (306)
- `crates/plugin-host/src/run/tests/made.rs` (52)
- `crates/plugin-host/tests/helper.rs` (132)

### crates/plugins (7 files, 1,402 lines)

- `crates/plugins/Cargo.toml` (16)
- `crates/plugins/src/lib.rs` (31)
- `crates/plugins/src/manifest.rs` (585)
- `crates/plugins/src/message.rs` (217)
- `crates/plugins/src/store.rs` (221)
- `crates/plugins/src/view.rs` (90)
- `crates/plugins/src/worker.rs` (242)

### crates/procs (4 files, 1,087 lines)

- `crates/procs/Cargo.toml` (13)
- `crates/procs/src/lib.rs` (313)
- `crates/procs/src/list.rs` (277)
- `crates/procs/src/usage.rs` (484)

### crates/run-helper (2 files, 370 lines)

- `crates/run-helper/Cargo.toml` (17)
- `crates/run-helper/src/main.rs` (353)

### crates/sandbox (16 files, 3,933 lines)

- `crates/sandbox/Cargo.toml` (42)
- `crates/sandbox/src/command.rs` (84)
- `crates/sandbox/src/lib.rs` (159)
- `crates/sandbox/src/main.rs` (126)
- `crates/sandbox/src/windows/access.rs` (472)
- `crates/sandbox/src/windows/desktop.rs` (82)
- `crates/sandbox/src/windows/elevate.rs` (55)
- `crates/sandbox/src/windows/inside.rs` (469)
- `crates/sandbox/src/windows/mod.rs` (250)
- `crates/sandbox/src/windows/network.rs` (197)
- `crates/sandbox/src/windows/project.rs` (428)
- `crates/sandbox/src/windows/run.rs` (256)
- `crates/sandbox/src/windows/sys.rs` (241)
- `crates/sandbox/src/windows/tools.rs` (250)
- `crates/sandbox/src/windows/user.rs` (312)
- `crates/sandbox/tests/breakout.rs` (510)

### crates/search (4 files, 1,129 lines)

- `crates/search/Cargo.toml` (14)
- `crates/search/examples/time_search.rs` (37)
- `crates/search/src/in_document.rs` (354)
- `crates/search/src/lib.rs` (724)

### crates/secrets (2 files, 396 lines)

- `crates/secrets/Cargo.toml` (19)
- `crates/secrets/src/lib.rs` (377)

### crates/session (5 files, 1,491 lines)

- `crates/session/Cargo.toml` (15)
- `crates/session/src/backup.rs` (104)
- `crates/session/src/lib.rs` (591)
- `crates/session/src/model.rs` (426)
- `crates/session/src/tests.rs` (355)

### crates/settings (6 files, 2,059 lines)

- `crates/settings/Cargo.toml` (15)
- `crates/settings/src/editorconfig.rs` (452)
- `crates/settings/src/jsonc.rs` (502)
- `crates/settings/src/lib.rs` (794)
- `crates/settings/src/recent.rs` (142)
- `crates/settings/src/trust.rs` (154)

### crates/syntax (6 files, 4,443 lines)

- `crates/syntax/Cargo.toml` (56)
- `crates/syntax/src/embedded.rs` (303)
- `crates/syntax/src/languages.rs` (1,228)
- `crates/syntax/src/lexical.rs` (849)
- `crates/syntax/src/lib.rs` (1,479)
- `crates/syntax/src/outline.rs` (528)

### crates/tasks (8 files, 3,344 lines)

- `crates/tasks/Cargo.toml` (13)
- `crates/tasks/src/command.rs` (542)
- `crates/tasks/src/detect.rs` (286)
- `crates/tasks/src/lib.rs` (651)
- `crates/tasks/src/matcher.rs` (781)
- `crates/tasks/src/order.rs` (158)
- `crates/tasks/src/provided.rs` (431)
- `crates/tasks/src/variables.rs` (482)

### crates/terminal (6 files, 2,441 lines)

- `crates/terminal/Cargo.toml` (16)
- `crates/terminal/src/color.rs` (167)
- `crates/terminal/src/input.rs` (365)
- `crates/terminal/src/lib.rs` (1,336)
- `crates/terminal/src/linger.rs` (300)
- `crates/terminal/src/shell.rs` (257)

### crates/text (13 files, 4,944 lines)

- `crates/text/Cargo.toml` (16)
- `crates/text/src/document.rs` (803)
- `crates/text/src/graphemes.rs` (210)
- `crates/text/src/indent.rs` (282)
- `crates/text/src/lib.rs` (23)
- `crates/text/src/line_diff.rs` (567)
- `crates/text/src/ops.rs` (965)
- `crates/text/src/pairs.rs` (426)
- `crates/text/src/paths.rs` (53)
- `crates/text/src/search.rs` (223)
- `crates/text/src/selection.rs` (660)
- `crates/text/src/snippet.rs` (390)
- `crates/text/src/tags.rs` (326)

### crates/ui (10 files, 3,831 lines)

- `crates/ui/Cargo.toml` (15)
- `crates/ui/src/code_font.rs` (191)
- `crates/ui/src/file_icons.rs` (681)
- `crates/ui/src/icons.rs` (155)
- `crates/ui/src/lib.rs` (21)
- `crates/ui/src/markdown.rs` (1,503)
- `crates/ui/src/over_pages.rs` (85)
- `crates/ui/src/parts.rs` (227)
- `crates/ui/src/theme.rs` (858)
- `crates/ui/src/tooltip.rs` (95)

### crates/workbench (140 files, 78,975 lines)

- `crates/workbench/Cargo.toml` (49)
- `crates/workbench/src/actions.rs` (328)
- `crates/workbench/src/activity_bar.rs` (183)
- `crates/workbench/src/agent_panel.rs` (2,771)
- `crates/workbench/src/agent_panel/attach.rs` (383)
- `crates/workbench/src/agent_panel/chats.rs` (1,336)
- `crates/workbench/src/agent_panel/checks.rs` (171)
- `crates/workbench/src/agent_panel/claude.rs` (536)
- `crates/workbench/src/agent_panel/commands.rs` (141)
- `crates/workbench/src/agent_panel/diff.rs` (161)
- `crates/workbench/src/agent_panel/launch.rs` (781)
- `crates/workbench/src/agent_panel/meter.rs` (116)
- `crates/workbench/src/agent_panel/question.rs` (177)
- `crates/workbench/src/agent_panel/render.rs` (1,215)
- `crates/workbench/src/agent_panel/render_claude.rs` (429)
- `crates/workbench/src/agent_panel/render_team.rs` (684)
- `crates/workbench/src/agent_panel/setup.rs` (352)
- `crates/workbench/src/agent_panel/split.rs` (724)
- `crates/workbench/src/agent_panel/team.rs` (1,402)
- `crates/workbench/src/agent_panel/team/file.rs` (1,320)
- `crates/workbench/src/agent_panel/timeline.rs` (927)
- `crates/workbench/src/child_process.rs` (157)
- `crates/workbench/src/consent.rs` (51)
- `crates/workbench/src/debug_console.rs` (263)
- `crates/workbench/src/debug_view.rs` (1,050)
- `crates/workbench/src/debugger.rs` (805)
- `crates/workbench/src/debugger/console.rs` (325)
- `crates/workbench/src/debugger/extension.rs` (197)
- `crates/workbench/src/debugger/inspect.rs` (450)
- `crates/workbench/src/debugger/placing.rs` (272)
- `crates/workbench/src/debugger/sessions.rs` (1,043)
- `crates/workbench/src/debugger/store.rs` (219)
- `crates/workbench/src/debugger/tests.rs` (543)
- `crates/workbench/src/diff_view.rs` (899)
- `crates/workbench/src/drag.rs` (56)
- `crates/workbench/src/extension_menus.rs` (196)
- `crates/workbench/src/extension_page.rs` (540)
- `crates/workbench/src/extension_pictures.rs` (129)
- `crates/workbench/src/extension_secrets.rs` (258)
- `crates/workbench/src/extension_views.rs` (1,328)
- `crates/workbench/src/extensions.rs` (1,077)
- `crates/workbench/src/extensions_view.rs` (1,557)
- `crates/workbench/src/file_index.rs` (150)
- `crates/workbench/src/file_tree.rs` (1,815)
- `crates/workbench/src/fuzzy.rs` (337)
- `crates/workbench/src/git_marks.rs` (145)
- `crates/workbench/src/graph_view.rs` (909)
- `crates/workbench/src/image_view.rs` (823)
- `crates/workbench/src/image_view/animation.rs` (209)
- `crates/workbench/src/inline_edit_view.rs` (757)
- `crates/workbench/src/keybindings_editor.rs` (675)
- `crates/workbench/src/language_servers.rs` (2,676)
- `crates/workbench/src/language_servers/beside.rs` (460)
- `crates/workbench/src/language_servers/hints.rs` (150)
- `crates/workbench/src/language_servers/host.rs` (1,878)
- `crates/workbench/src/language_servers/host/debug.rs` (730)
- `crates/workbench/src/language_servers/lenses.rs` (304)
- `crates/workbench/src/language_servers/navigation.rs` (477)
- `crates/workbench/src/language_servers/on_save.rs` (308)
- `crates/workbench/src/language_servers/problems.rs` (286)
- `crates/workbench/src/language_servers/pull.rs` (177)
- `crates/workbench/src/language_servers/requests.rs` (677)
- `crates/workbench/src/language_servers/tokens.rs` (224)
- `crates/workbench/src/language_servers/vue.rs` (105)
- `crates/workbench/src/language_servers/web_pages.rs` (412)
- `crates/workbench/src/layout.rs` (563)
- `crates/workbench/src/lib.rs` (207)
- `crates/workbench/src/markdown_preview.rs` (386)
- `crates/workbench/src/menus.rs` (235)
- `crates/workbench/src/outline_view.rs` (338)
- `crates/workbench/src/output.rs` (341)
- `crates/workbench/src/panel_tabs.rs` (87)
- `crates/workbench/src/peek_view.rs` (642)
- `crates/workbench/src/plugins.rs` (436)
- `crates/workbench/src/prettier.rs` (377)
- `crates/workbench/src/problems_view.rs` (548)
- `crates/workbench/src/processes_view.rs` (529)
- `crates/workbench/src/questions.rs` (358)
- `crates/workbench/src/quick_input.rs` (1,267)
- `crates/workbench/src/run_code.rs` (741)
- `crates/workbench/src/run_code/project.rs` (633)
- `crates/workbench/src/run_code/project_tests.rs` (418)
- `crates/workbench/src/run_code/tools.rs` (320)
- `crates/workbench/src/search_view.rs` (935)
- `crates/workbench/src/settings_view.rs` (818)
- `crates/workbench/src/source_control.rs` (2,427)
- `crates/workbench/src/source_control/copies.rs` (84)
- `crates/workbench/src/source_control/history.rs` (853)
- `crates/workbench/src/source_control/pick.rs` (256)
- `crates/workbench/src/tab_strip.rs` (24)
- `crates/workbench/src/task_problems.rs` (149)
- `crates/workbench/src/terminal_panel.rs` (851)
- `crates/workbench/src/terminal_view.rs` (1,112)
- `crates/workbench/src/untrusted_text.rs` (31)
- `crates/workbench/src/web_page.rs` (883)
- `crates/workbench/src/welcome.rs` (431)
- `crates/workbench/src/workspace.rs` (4,048)
- `crates/workbench/src/workspace/agent_attach.rs` (180)
- `crates/workbench/src/workspace/agent_files.rs` (247)
- `crates/workbench/src/workspace/apply_edit.rs` (749)
- `crates/workbench/src/workspace/auto_save.rs` (104)
- `crates/workbench/src/workspace/blame.rs` (220)
- `crates/workbench/src/workspace/breadcrumbs.rs` (192)
- `crates/workbench/src/workspace/clone.rs` (212)
- `crates/workbench/src/workspace/command_sandbox.rs` (345)
- `crates/workbench/src/workspace/custom_editors.rs` (918)
- `crates/workbench/src/workspace/debug.rs` (1,271)
- `crates/workbench/src/workspace/extension_debug.rs` (530)
- `crates/workbench/src/workspace/extension_host.rs` (1,251)
- `crates/workbench/src/workspace/extension_tasks.rs` (486)
- `crates/workbench/src/workspace/extension_terminals.rs` (535)
- `crates/workbench/src/workspace/facts.rs` (110)
- `crates/workbench/src/workspace/file_format.rs` (197)
- `crates/workbench/src/workspace/file_style.rs` (436)
- `crates/workbench/src/workspace/find_bar.rs` (268)
- `crates/workbench/src/workspace/groups.rs` (1,063)
- `crates/workbench/src/workspace/images.rs` (71)
- `crates/workbench/src/workspace/inline_edit.rs` (114)
- `crates/workbench/src/workspace/language.rs` (315)
- `crates/workbench/src/workspace/lenses.rs` (97)
- `crates/workbench/src/workspace/navigation.rs` (252)
- `crates/workbench/src/workspace/outline.rs` (97)
- `crates/workbench/src/workspace/panel.rs` (513)
- `crates/workbench/src/workspace/peek.rs` (201)
- `crates/workbench/src/workspace/plugin_status.rs` (273)
- `crates/workbench/src/workspace/plugin_views.rs` (209)
- `crates/workbench/src/workspace/plugins.rs` (138)
- `crates/workbench/src/workspace/popup.rs` (279)
- `crates/workbench/src/workspace/preview.rs` (242)
- `crates/workbench/src/workspace/refactor.rs` (636)
- `crates/workbench/src/workspace/run_code.rs` (214)
- `crates/workbench/src/workspace/session.rs` (1,093)
- `crates/workbench/src/workspace/settings_page.rs` (166)
- `crates/workbench/src/workspace/sizes.rs` (155)
- `crates/workbench/src/workspace/source_control.rs` (708)
- `crates/workbench/src/workspace/tasks.rs` (1,124)
- `crates/workbench/src/workspace/title_bar.rs` (395)
- `crates/workbench/src/workspace/view_options.rs` (162)
- `crates/workbench/src/workspace/web_pages.rs` (507)
- `crates/workbench/src/workspace/windows.rs` (87)

### examples (4 files, 328 lines)

- `examples/plugins/text-tools/Cargo.toml` (25)
- `examples/plugins/text-tools/src/lib.rs` (143)
- `examples/plugins/todo-list/Cargo.toml` (24)
- `examples/plugins/todo-list/src/lib.rs` (136)

### review (2 files, 395 lines)

- `review/openrouter.py` (330)
- `review/test_openrouter.py` (65)

### script (4 files, 557 lines)

- `script/check-dependency-rules.sh` (33)
- `script/make-icon.py` (102)
- `script/package-windows.ps1` (308)
- `script/third-party-licenses.py` (114)

### vendor (20 files, 11,635 lines)

- `vendor/gpui_platform_windows/Cargo.toml` (222)
- `vendor/gpui_platform_windows/src/clipboard.rs` (402)
- `vendor/gpui_platform_windows/src/demand.rs` (136)
- `vendor/gpui_platform_windows/src/destination_list.rs` (207)
- `vendor/gpui_platform_windows/src/dialog.rs` (340)
- `vendor/gpui_platform_windows/src/direct_manipulation.rs` (384)
- `vendor/gpui_platform_windows/src/direct_write.rs` (2,499)
- `vendor/gpui_platform_windows/src/dispatcher.rs` (191)
- `vendor/gpui_platform_windows/src/display.rs` (244)
- `vendor/gpui_platform_windows/src/events.rs` (1,875)
- `vendor/gpui_platform_windows/src/gpui_platform_windows.rs` (39)
- `vendor/gpui_platform_windows/src/graphics.rs` (82)
- `vendor/gpui_platform_windows/src/keyboard.rs` (371)
- `vendor/gpui_platform_windows/src/platform.rs` (2,096)
- `vendor/gpui_platform_windows/src/system_notifications.rs` (280)
- `vendor/gpui_platform_windows/src/system_settings.rs` (88)
- `vendor/gpui_platform_windows/src/util.rs` (190)
- `vendor/gpui_platform_windows/src/vsync.rs` (119)
- `vendor/gpui_platform_windows/src/window.rs` (1,817)
- `vendor/gpui_platform_windows/src/wrapper.rs` (53)

447 files, 193,308 lines in all.
