# Language Services Design

## Principle

**LSP first, native servers preferred, nothing running until it is needed.**

The editor speaks the Language Server Protocol to external language servers. We don't build language intelligence ourselves; we manage it well. This is where most of an IDE's memory goes, so lifecycle management is a core product feature, not plumbing.

## Servers per language

| Language | Default server | Runtime | Notes |
|---|---|---|---|
| Rust | rust-analyzer | Native | Runs build scripts and proc macros: **executes project code** (needs workspace trust) |
| TypeScript / JavaScript | **tsgo** (TypeScript 7 native, `tsgo --lsp`) | Native (Go) | TypeScript 7 shipped with the native compiler ([InfoQ](https://infoq.com/news/2026/08/typescript-7-released/)). Microsoft reports ~10× faster builds and error-file open dropping from ~17.5 s to ~1.3 s on the VS Code codebase ([Microsoft](https://devblogs.microsoft.com/typescript/typescript-native-port/)). **No Node.js needed** for TS intelligence |
| Python | basedpyright or pyright for types, **ruff** for lint/format | Node (pyright) / native (ruff) | Pylance is proprietary and licensed only for Microsoft products. pyright needs Node; consider `ty` or other native type checkers as they mature (**not evaluated**) |
| Go | gopls | Native | |
| C / C++ | clangd | Native | Needs `compile_commands.json` |
| Java | Eclipse JDT LS | JVM | The heaviest common server (hundreds of MB). Prime candidate for idle shutdown |
| JSON / YAML / HTML / CSS | vscode-langservers-extracted | Node | Lightweight, but Node. Consider native alternatives per language later |
| Markdown | marksman | Native | |
| TOML | taplo | Native | |

Servers are **not bundled**. They're found on PATH or downloaded on first use to a versioned cache, with checksums, as Zed and Helix do. Bundling would bloat the installer and tie our release cadence to theirs.

## Required features, in delivery order

1. Diagnostics, hover, go to definition, completion (Phase 4 minimum)
2. Find references, rename, formatting, document symbols, code actions
3. Workspace symbols, signature help, inlay hints, semantic tokens
4. Call hierarchy, type hierarchy, code lens

## Lifecycle

```
          first file of language opened
 [Stopped] ───────────────────────────► [Starting] ──► [Running] ◄──┐
     ▲                                                   │          │ activity
     │ idle > N min (per-language policy)                ▼          │
     └──────────────────────────────── [Idle] ───────────┘──────────┘
                                          │
                     crash ──► [Backoff] ─┴─► restart (max 3 in 5 min, then ask the user)
```

- **Lazy start:** a server starts only when a file of its language is opened, never at workspace open.
- **One server per (language, workspace root)**, shared across all open files in that root. Multi-root workspaces use LSP `workspaceFolders` when the server supports it, so one rust-analyzer serves several crates.
- **Idle shutdown, not suspension.** Freezing a process (SIGSTOP / `NtSuspendProcess`) saves CPU but not memory, and the server's internal timers misbehave after resuming. Shutting down frees everything. The cost is re-indexing on next use. Policy is per language: e.g. JDT LS after 10 min idle, rust-analyzer only on memory pressure (re-indexing large Rust projects is slow).
- **Crash recovery:** restart with exponential backoff; resend `didOpen` for open documents; keep last known diagnostics visible but dimmed.
- **Resource limits:** applied by the Resource Manager to the server's process tree. See [RESOURCE_MANAGER_DESIGN.md](RESOURCE_MANAGER_DESIGN.md).

## Architecture

```
lsp crate (no UI)
 ├─ transport: JSON-RPC over stdio, Content-Length framing, cancellation ($/cancelRequest)
 ├─ client: typed requests via `lsp-types`, capability negotiation
 ├─ registry: language → server config (command, args, init options, root markers)
 ├─ supervisor: lifecycle state machine above, owns the child process via resources::Supervisor
 └─ sync: buffer change sets → incremental didChange; versioned so stale responses are dropped
```

**Reuse:** `lsp-types` (MIT) for message types. Write the transport ourselves (small, and existing crates such as `tower-lsp` are server-side). `async-lsp` is a possible client foundation (**not evaluated**).

**AI integration:** the agent's code-intelligence tools (definition, references, diagnostics) call the same `lsp` crate. Agents get precise symbol information without loading files into the model's context.

## Workspace trust

rust-analyzer runs build scripts, many servers execute project-local binaries (e.g. `node_modules/.bin/eslint`), and some read project config that can point to arbitrary commands. Opening an untrusted repository must not auto-start servers that execute project code. Follow VS Code's "Restricted Mode" idea: on first open of a folder, ask; until trusted, only start servers on a known-safe list.

## As built (2026-12-18)

The first version follows the design above, with these differences:

- **The supervisor lives in the workbench** (`workbench::language_servers`), because the Resource Manager does not exist yet. The `lsp` crate has the transport, client, registry, sync and process launching. Each server's process tree is contained by a Windows job object or a Unix process group, so a stop or a crash never leaves helpers (such as rust-analyzer's proc-macro server) behind.
- **Idle shutdown applies to every server**, 10 minutes after its last open file closes; no server stops while it still has open files.
- **After a crash, the last diagnostics stay** (moved along with edits, not dimmed yet) until the restarted server reports again; a manual restart clears them.
- **Untrusted folders start no servers at all.** The known-safe list is not built yet.
- **Stale responses** are avoided by sending pending changes before every request (the `didChange` goes out first on the same ordered channel), instead of versioned responses; versioned `publishDiagnostics` are placed through a 64-version history of the document.
- **Workspace edits are all-or-nothing as far as the file system allows.** `lsp::edits` converts a `WorkspaceEdit` first (sorted, overlaps refused, CRLF normalized, bounded to 100,000 edits in 2,000 files); every closed file is read and edited in memory before any is written, a version-tagged edit for a document that has changed since is refused, and only then are files written (atomically, keeping encoding and line endings) and open editors changed (one undo step each, left unsaved). Resource operations (create, rename, delete) are played through first by `lsp::edits::plan`, which tracks each file's identity across steps against what is on disk (a closure, so the planner stays pure and tested): an edit after a rename goes to the renamed file, an edit after a create becomes the new file's text, and anything ambiguous is refused before anything changes (a file edited in two steps, creating or renaming onto a file unless the server allowed overwriting, never onto a folder, any step inside a folder an earlier step moved or deleted). Every path must be plain (no `.` or `..`) and inside the open folder, checked again with links resolved just before each operation; nothing is replaced except as the server asked, and whatever is removed (a delete or an overwrite) goes to the system trash after the user confirms a list of it. Text edits are made first, then the operations run in order, stopping at the first failure (`failureHandling: abort`), and open tabs follow renames and close for removals (a removal of a file with unsaved edits is refused).
- **Servers may not edit on their own.** `workspace/applyEdit` is accepted only while a command the user chose (from a code action) is running on that server, and only commands the server listed in `executeCommandProvider` are run.
- **Formatting on save** waits at most 1.5 s for the server; the file is saved either way, and edits that arrive for a buffer that changed meanwhile are dropped.
- **Fixes on save** (`editor.codeActionsOnSave`) run before formatting, one kind after the other, each on the text the one before left; 3 s for all. Every server of the file is asked with `only`. An action may only edit the file being saved: one that touches others or needs a command is left out, since nobody looks at it first. Of two that change the same place, the second waits for the next save.
- **Inlay hints** are asked for the visible lines plus 50 lines either side, 200 ms after scrolling or editing stops, and moved with edits until the next answer (text typed at a hint's spot goes before it; a hint whose spot is deleted goes). They are asked for again on `workspace/inlayHint/refresh`, when settings change, and when a server's last progress report ends (rust-analyzer answers empty while it loads a project). Labels are cleaned (control characters, at most 80 chars). Word wrap measures lines without their hints, so a wrapped line with hints can run past the edge; hints have no tooltips or click actions yet.
- **Symbol highlights** come from `documentHighlight` 250 ms after the cursor stops, stay while the cursor moves within one, and are shown only when the symbol appears more than once.
- **The Problems panel** reads open files' problems from their buffers (where edits move them) and closed files' from the server's last list, rebuilds only when a generation counter changes, and draws only the visible rows. Hints are not listed.

## Unknowns

1. tsgo LSP feature completeness compared with the old tsserver (refactorings, plugins such as Vue/Svelte).
2. Real memory of each server on a medium project. Measure, don't assume; these numbers feed the Resource Manager defaults.
3. Whether idle shutdown of rust-analyzer annoys users more than the memory it saves.
