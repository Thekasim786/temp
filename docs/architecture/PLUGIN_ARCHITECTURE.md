# Native Plugin Architecture

> **Built (2026-12-23, ADR-030):** version 1 of the interface ([plugin.wit](../../crates/plugin-host/wit/plugin.wit)) with commands and their shortcuts, formatters, status bar items, tools for agents (ours, and others over MCP: ADR-038), views in the side bar and languages described as data, one permission (`workspace:read`), and installing from a folder. How to write one: [PLUGINS.md](../PLUGINS.md). Differences from the plan below: the engine is in a program of its own, `knurl-plugin`, which ends 30 s after its last use (ADR-031), instead of in the editor; there is no WASI at all; the interface is synchronous. Not built: a registry, tree-sitter grammars and language servers from plugins, network and process permissions.

## Decision

**WebAssembly components run in-process by Wasmtime, with a capability-based WIT API, per-plugin memory limits and CPU interruption.** Native binaries that a plugin needs (a language server, a formatter) run as separate child processes supervised by the Resource Manager.

This is completely separate from the VS Code extension host. The two systems share no API and no runtime.

## Why WebAssembly

| Option | Isolation | Cost | Verdict |
|---|---|---|---|
| **Wasm in-process (Wasmtime)** | Memory-safe sandbox; no access to anything not passed in | Microseconds to call; MBs per instance | **Chosen** |
| Wasm, one process per plugin | Plus OS-level isolation | A process each (tens of MB) | Unnecessary: Wasm already isolates memory and capabilities. Reserve for untrusted plugins if needed later |
| Shared plugin process (like VS Code) | Plugins isolated from editor, not from each other | One process | Recreates VS Code's main weakness |
| Native Rust dynamic libraries | **None**: a bug crashes the editor, full system access | Fastest | **Rejected.** Rust has no stable ABI, so plugins must be rebuilt for each editor version. Zed's team rejected this for the same crash reason ([Zed blog](https://zed.dev/blog/zed-decoded-extensions)) |

Zed already ships Rust-compiled-to-Wasm extensions with a WIT-defined API ([Zed docs](https://zed.dev/docs/extensions/developing-extensions)). This validates the approach; our difference is **explicit user-granted permissions and resource limits**, which Zed's model does not emphasize.

## Platform status

- **WASI 0.3** (native async) was released as stable on 2026-06-11 ([wasi.dev](https://wasi.dev/releases/wasi-p3)). Wasmtime enables it by default from version 46 ([migration guide](https://component-model.bytecodealliance.org/design/migrating-to-p3.html)) (**Reported**; version numbers vary across sources).
- **WASI 1.0 and Component Model 1.0 are not done** (expected late 2026 or 2027; **Reported**). Expect one more round of breaking changes.
- Wasmtime provides `ResourceLimiter` for memory caps and fuel / epoch interruption for CPU limits (**from Wasmtime documentation knowledge; not re-verified in this research**).

## Capabilities (permissions)

Each plugin's manifest declares what it needs. The user approves on install, and can revoke later.

| Capability | Grants |
|---|---|
| `workspace:read` | Read files inside the open workspace (scoped preopen, not the whole disk) |
| `workspace:write` | Write files inside the workspace, through the editor's buffer layer so edits are undoable |
| `process:spawn:<name>` | Start a specific named binary (e.g. `rust-analyzer`), supervised |
| `net:<host>` | Network access to listed hosts only |
| `ui:panel`, `ui:statusbar`, `ui:commands` | Contribute UI |
| `lsp:provide` | Supply a language server configuration |
| `ai:tool` | Register a tool the AI agent can call (still subject to agent permissions) |

No capability = no access. The host implements every capability; plugins never get raw OS handles.

## Resource limits

- **Memory:** per-instance linear-memory cap (default e.g. 64 MB; adjustable).
- **CPU:** epoch interruption: every call into a plugin has a time budget; exceeding it traps the call and counts a strike. Repeated strikes disable the plugin with a notification.
- **Accounting:** the Resource Manager shows per-plugin memory and CPU time. In-process Wasm is easy to account for, which is an advantage over Node extensions.

## API design rules

- **Versioned WIT packages** (`knurl:plugin@1.0.0`). The host supports the current and previous major version.
- **Small and stable surface first:** commands, languages (grammar + LSP config), themes, formatters, status items, simple panels. UI contributions are *declarative* (the plugin describes a tree view; the host renders it with native widgets). No plugin-drawn pixels in v1.
- **Async by default** using WASI 0.3 async.

## Plugin kinds in priority order

1. Language support: grammar (tree-sitter compiled to Wasm), LSP launcher, highlight queries.
2. Themes and icon themes (data only, no code).
3. Formatters and linters (spawn a CLI, map output to diagnostics).
4. AI tools for the agent runtime.
5. UI panels.

## Unknowns that need prototypes

1. ~~Wasmtime's added binary size and startup cost.~~ Answered: kept out of the editor (ADR-030).
2. tree-sitter grammars as Wasm: parse speed vs. native C grammars.
3. Ergonomics of building a plugin in Rust with `cargo component`.
