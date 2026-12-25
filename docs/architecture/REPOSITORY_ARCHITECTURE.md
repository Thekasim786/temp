# Repository and Crate Architecture

## Principles

1. **GPUI stays at the edges.** Only `ui`, `editor` and `workbench` depend on GPUI. Everything else is plain Rust + Tokio, testable without a window, reusable without the IDE.
2. **The AI harness has no dependency on any editor crate** except through small traits it defines itself (for files, LSP queries, terminals). The IDE implements those traits; a CLI implements them differently.
3. **About 15 crates, not 50.** A crate earns its existence by being reused independently, isolating a heavy dependency, or meaningfully cutting compile times.

## Directory tree

```
knurl/
├── Cargo.toml                     workspace: members, shared [workspace.dependencies], lints
├── crates/
│   ├── app/                       binary `knurl`: startup, CLI args, wires everything
│   │
│   ├── text/                      buffer, ChangeSet, Transaction, SelectionSet, undo tree,
│   │                              line/column math, encodings, in-buffer search      (no GPUI)
│   ├── syntax/                    tree-sitter, language registry, highlights, injections,
│   │                              tags/symbol extraction                             (no GPUI)
│   ├── project/                   workspace model, Fs trait, watcher, ignore rules,
│   │                              project search, git, terminal PTY, settings files  (no GPUI)
│   ├── lsp/                       LSP client, server registry, lifecycle            (no GPUI)
│   ├── resources/                 Supervisor, OS containers, sampling, policies    (no GPUI)
│   ├── sandbox/                   Seatbelt / Landlock / Windows restricted launch  (no GPUI)
│   │
│   ├── ui/                        GPUI widgets: button, input, list, tree, menu,
│   │                              dock, tabs, theme loading
│   ├── editor/                    editor view, element (rendering), display map,
│   │                              input handling (IME)
│   ├── workbench/                 window layout, panes, panels, command palette,
│   │                              keymap, file explorer, search panel, terminal view,
│   │                              agent panels, resource panel
│   │
│   ├── agent/                     runtime: sessions, context engine, tools, policy,
│   │                              orchestrator                                     (no GPUI)
│   ├── agent-providers/           Anthropic, OpenAI, Gemini, OpenAI-compatible     (no GPUI)
│   ├── acp/                       ACP v1 types (both sides) + the editor's client  (no GPUI)
│   ├── agent-cli/                 binary `knurl-agent`: terminal front end and
│   │                              ACP server (`knurl-agent acp`)
│   ├── session/                   tabs, layout and unsaved text kept per folder, so that
│   │                              they come back                                   (no GPUI)
│   ├── run-helper/                binary `knurl-run`: runs the steps of Run Code in
│   │                              one terminal without a shell                      (no GPUI)
│   ├── sandbox/                   binary `knurl-sandbox`: the Windows account that
│   │                              agent commands run as, and running them          (no GPUI)
│   │
│   ├── plugins/                   plugin.json, installing plugins, what the editor and
│   │                              the plugin host say to each other                (no GPUI)
│   ├── plugin-host/               binary `knurl-plugin`: Wasmtime, the plugin
│   │                              interface (wit/) and its limits                  (no GPUI)
│   ├── pages/                     web pages of extensions in the system's web view:
│   │                              WebView2 on Windows, elsewhere none yet          (no GPUI)
│   ├── vscode-compat/             Level-1 loader (themes, grammars, snippets) +
│   │                              Rust side of the extension-host bridge
│   └── bench/                     benchmark scenarios
├── vscode-host/                   TypeScript package: runs VS Code's extension host,
│                                  bridges to our JSON-RPC protocol (Node; optional)
├── plugin-api/                    WIT definitions + Rust guest SDK for plugin authors
├── assets/                        icons, default themes, keymaps, fonts (if any)
├── bench/                         scripts and committed results
└── docs/
    └── architecture/              these documents
```

## Dependency graph

```
                         app
          ┌───────────────┼───────────────────────────┐
      workbench          agent-cli (+ acp)          (other binaries)
      ┌───┴─────┐          │
   editor      ui        agent ──► agent-providers
      │                    │  ╲
     text ◄── syntax       │   ╲──► sandbox
      ▲                    │
      └────── project ◄────┘ (through traits the agent crate defines; project implements them)
               │   ╲
              lsp   resources ◄── plugins, vscode-compat
```

Rules enforced by CI (`cargo-deny` bans + a small script that checks `cargo metadata`):

- `text`, `syntax`, `project`, `lsp`, `resources`, `sandbox`, `agent`, `agent-providers` must **not** depend on `gpui`.
- `agent` must not depend on `workbench`, `editor` or `ui`.
- No crate except `app` depends on `workbench`.

## Migration from the current prototype

| Current file | Destination |
|---|---|
| `document.rs` | `text` (buffer, line helpers, word motion) + `project` (file I/O) |
| `editor.rs` | split: model parts → `text`; view, actions, IME → `editor` |
| `element.rs` | `editor` |
| `syntax.rs` | `syntax` |
| `file_tree.rs` | `workbench` (view) + `project` (directory model, watcher) |
| `workspace.rs` | `workbench` |
| `theme.rs` | `ui` (loader) + `assets/themes` |
| `main.rs` | `app` |

Do the split in one focused change, with no behavior changes, after the current tree compiles and is committed.
