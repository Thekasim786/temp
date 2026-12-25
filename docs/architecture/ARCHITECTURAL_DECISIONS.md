# Architectural Decision Records

Status of all records: **Proposed** (awaiting approval). Once approved, a decision is changed only by a new ADR that supersedes it.

The sources behind each decision are cited in the linked research documents; the Evidence field summarizes them. **Confidence:** High = backed by documentation and production use elsewhere; Medium = sound reasoning, still needs a prototype; Low = a bet.

---

## ADR-001 — GPUI as the UI framework

- **Decision:** Build the UI on GPUI (`gpui` 0.3.0, Apache-2.0), pinned to an exact version.
- **Context:** The UI must be native Rust, GPU-rendered, cross-platform, and fast with very large lists and text. No Electron, Chromium or React.
- **Alternatives:** Iced, Slint, egui, Floem/Lapce, Makepad, Dioxus native (Blitz), Tauri. See [UI_FRAMEWORK_COMPARISON.md](UI_FRAMEWORK_COMPARISON.md).
- **Evidence:** GPUI powers Zed, a production code editor on Windows, macOS and Linux. It is now a standalone crate. Its text input supports IME (`EntityInputHandler`). The current prototype already renders with it and handled 100k-line files in manual tests.
- **Trade-offs:**
  - Pre-1.0 API churn, with priorities set by Zed.
  - Thin documentation and almost no ready-made widgets. Zed's widget crates are GPL, so we build our own.
  - Accessibility is weak.
- **Consequences:** We own a `ui` widget crate. Every GPUI upgrade is a deliberate, tested change.
- **Confidence:** Medium-High.
- **Reversible?** Expensive. Containment: only 3 crates depend on GPUI, and the editor model lives in GPUI-free crates.

## ADR-002 — Own editing engine on a rope (ropey)

- **Decision:** Use `ropey` for storage, plus our own change sets, selection sets, undo tree and display map. Follow the design of helix-core (MPL-2.0) and Zed's DisplayMap, without copying GPL code.
- **Context:** We need multi-cursor editing, incremental parsing, a large-file mode, and an API that agents can call without a UI.
- **Alternatives:**
  - Piece table: used by VS Code. Its advantage matters mostly in garbage-collected JS.
  - Zed's SumTree CRDT buffer: GPL, and collaborative editing is not a goal.
  - Xi-rope: unmaintained.
  - Using helix-core directly: tightly coupled to helix.
- **Evidence:** ropey offers O(log n) edits and line indexing, and is used by Helix and Lapce. See [EDITOR_ENGINE_RESEARCH.md](EDITOR_ENGINE_RESEARCH.md).
- **Trade-offs:** No built-in CRDT, so real-time collaboration would need a later redesign of the buffer layer.
- **Consequences:** The `text` crate is the single source of editing truth for the UI, LSP sync and agent edits.
- **Confidence:** High.
- **Reversible?** Moderately: the storage sits behind the `text` crate API.

## ADR-003 — Tree-sitter for syntax, LSP for semantics

- **Decision:** Use tree-sitter for highlighting, folding, outline, tags and text objects, and LSP servers for everything semantic. No TextMate grammars in the core.
- **Context:** We need fast highlighting during typing, plus deep language intelligence across many languages.
- **Alternatives:**
  - TextMate grammars, as VS Code does: regex-based, slower, no syntax tree.
  - Writing our own analyzers: impossible at this scale.
- **Evidence:** tree-sitter parses incrementally and is used by Zed, Helix, Neovim and GitHub. The prototype integrates it with highlighting limited to the viewport.
- **Trade-offs:** Grammar quality varies by language. Bundling grammars grows the binary, so they will load on demand (Wasm grammars, later).
- **Consequences:** TextMate grammars from VS Code extensions are a Level-1 fallback only, for languages that have no tree-sitter grammar.
- **Confidence:** High.
- **Reversible?** Yes per language.

## ADR-004 — LSP-first, native language servers

- **Decision:** The primary language-intelligence path is our own LSP client, talking directly to native servers: rust-analyzer, tsgo (TypeScript 7), gopls, clangd, pyright/basedpyright, ruff. Servers start lazily and shut down when idle.
- **Context:** In VS Code, language support is usually an extension wrapping a server, all running inside a Node extension host.
- **Alternatives:** Going through VS Code language extensions in the extension host. Kept as a fallback only.
- **Evidence:** See [LANGUAGE_SERVICES_DESIGN.md](LANGUAGE_SERVICES_DESIGN.md). The TypeScript native port is a large speed and memory improvement over tsserver, as reported by Microsoft.
- **Trade-offs:** Each language needs a small config (server command, settings), and server quirks are our problem.
- **Consequences:** Common languages need no Node at all.
- **Confidence:** High.
- **Reversible?** N/A (additive).

## ADR-005 — VS Code extensions through Microsoft's extension host with a thin bridge

- **Replaced by ADR-032 (2026-12-23)**, which writes the `vscode` module itself.
- **Decision:** Run Code-OSS's extension host (MIT) in Node, only when an extension that needs it is installed and activated. A thin TypeScript bridge translates its internal protocol to our own stable JSON-RPC.
- **Context:** Extension compatibility is wanted, but reimplementing the `vscode` API is enormous.
- **Alternatives:**
  - (A) Reimplement the `vscode` API ourselves, like Eclipse Theia's plugin host. Very large, and permanently behind.
  - (B) Implement VS Code's internal RPC protocol directly in Rust. That protocol is unstable and undocumented.
  - (D) No compatibility. Loses a key differentiator.
- **Evidence:** VS Code's extension host is a separate process that talks over the RPC defined in `extHost.protocol.ts`. Theia and code-server show that reusing it is feasible. See [EXTENSION_COMPATIBILITY.md](EXTENSION_COMPATIBILITY.md).
- **Trade-offs:**
  - We track an internal protocol that changes every month, so the bridge pins a Code-OSS version.
  - Node uses memory, but only when activated.
- **Consequences:** Ship Level 1 (declarative contributions, no Node) first. Spike the bridge before committing to Level 2.
- **Confidence:** Medium. Prototype required.
- **Reversible?** Yes: it is isolated in `vscode-host/` and `vscode-compat`.

## ADR-006 — Open VSX only

- **Decision:** Use Open VSX as the extension registry. Never connect to the Visual Studio Marketplace.
- **Context:** The Marketplace terms restrict use to Microsoft's products. Some Microsoft extensions (Pylance, C# Dev Kit, Remote-SSH and others) have licenses that restrict them to Microsoft's VS Code builds.
- **Alternatives:** Using the Marketplace anyway, as some forks do. A legal and reputational risk.
- **Evidence:** Marketplace Terms of Use; the license terms of those extensions; VSCodium's and Gitpod's use of Open VSX.
- **Trade-offs:** Some popular extensions are missing or out of date on Open VSX.
- **Consequences:** Ship native alternatives for the gaps: pyright/basedpyright instead of Pylance, our own remote development instead of Microsoft's Remote extensions.
- **Confidence:** High.
- **Reversible?** No, deliberately.

## ADR-007 — Native plugins are WebAssembly components (Wasmtime)

- **Decision:** Native plugins are Wasm components with a capability-based WIT API. They run in-process in Wasmtime with fuel or epoch limits and memory limits.
- **Context:** We want our own plugin system that is safe, cross-platform and language-agnostic.
- **Alternatives:**
  - Native dynamic libraries: unsafe, no stable Rust ABI.
  - Lua: limited ecosystem for this use.
  - JS in an embedded engine: this is what we're escaping.
  - Out-of-process plugins over RPC: higher overhead; kept for heavy tools, via LSP/MCP.
- **Evidence:** Zed's extension system uses Wasm components. WASI 0.3 is stable. See [PLUGIN_ARCHITECTURE.md](PLUGIN_ARCHITECTURE.md).
- **Trade-offs:**
  - Plugins can't reach arbitrary OS APIs without a capability.
  - The component model tooling outside Rust is still maturing.
- **Consequences:** The WIT API is versioned, and breaking changes need a new major version.
- **Confidence:** Medium-High.
- **Reversible?** Hard once plugins exist.

## ADR-008 — The AI harness is Rust and independent of the UI

- **Decision:** The agent runtime is a set of Rust crates (`agent`, `agent-providers`, `sandbox`) with no GPUI dependency. The IDE, a CLI and an ACP server are three front ends on the same runtime.
- **Context:** Agents must be first-class, testable headlessly, and usable outside the IDE.
- **Alternatives:**
  - A TypeScript or Python harness: needs a runtime and a second language in the core.
  - Embedding an existing agent (Claude Code, Codex) as *the* agent: ties us to one vendor.
- **Evidence:** Codex CLI moved to Rust. Zed's agent is Rust. Event-sourced sessions fit naturally in SQLite. See [AI_HARNESS_DESIGN.md](AI_HARNESS_DESIGN.md).
- **Trade-offs:** We maintain provider integrations ourselves.
- **Consequences:** The agent crate defines traits (file access, LSP queries, terminal) that the IDE implements.
- **Confidence:** High.
- **Reversible?** No (foundational).

## ADR-009 — Own provider layer, not a framework

- **Decision:** A small `agent-providers` crate with native adapters for the Anthropic Messages, OpenAI Responses and Gemini APIs, plus a generic OpenAI-compatible adapter (Ollama, LM Studio, vLLM, OpenRouter). Capabilities are discovered per model.
- **Context:** Provider independence is a core goal, and provider-specific features (prompt caching, reasoning, tool formats) matter for quality and cost.
- **Alternatives:** `rig`, `genai` or other Rust LLM frameworks. Churny APIs, and they flatten provider features into a lowest common denominator.
- **Evidence:** See [AI_HARNESS_DESIGN.md](AI_HARNESS_DESIGN.md).
- **Trade-offs:** About 4 adapters to maintain as APIs change.
- **Consequences:** User-supplied API keys are stored in the OS keychain. We never use consumer subscriptions through unofficial APIs.
- **Confidence:** High.
- **Reversible?** Yes.

## ADR-010 — ACP and MCP as the agent interoperability protocols

- **Decision:**
  - Act as an **ACP client**, to drive external agents (Claude Code via its ACP adapter, Codex, Gemini CLI).
  - Act as an **ACP server**, so our agent runs inside other editors.
  - Act as an **MCP client**, for tools.
- **Context:** Users already have preferred agents. Interoperability beats lock-in.
- **Alternatives:** Custom integration per agent. Codex's app-server protocol is supported as an additional adapter where ACP is missing.
- **Evidence:** ACP is supported by Zed, JetBrains and others. MCP is the de facto tool protocol (`rmcp` is the official Rust SDK).
- **Trade-offs:** ACP is young and evolving.
- **Consequences:** External agents run under the same Supervisor and sandbox as our own.
- **Confidence:** Medium-High.
- **Reversible?** Yes.

## ADR-011 — No embeddings in context engine v1

- **Decision:** Retrieval v1 uses:
  - ripgrep-style search
  - the tree-sitter tags/symbol index
  - a PageRank-ranked repo map, in the style of Aider
  - LSP queries (definitions, references)
  - git history

  Embeddings are a later, optional addition.
- **Context:** Embedding indexes cost CPU, memory and disk, and need a model. Their benefit over agentic search with good tools is debated.
- **Alternatives:** A local embedding model plus a vector store from day one.
- **Evidence:** Claude Code and Codex rely mainly on agentic search. Aider's repo map is effective. See [AI_HARNESS_DESIGN.md](AI_HARNESS_DESIGN.md).
- **Trade-offs:** Weaker on fuzzy "find code that does X" questions in huge repos.
- **Consequences:** The index is cheap and incremental, and it fits the resource-efficiency goal.
- **Confidence:** Medium.
- **Reversible?** Yes (additive).

## ADR-012 — One git worktree per concurrent agent

- **Decision:** Each write-capable agent works in its own git worktree on its own branch. An orchestrator assigns tasks with declared `owned_paths`. Merges go to an integration branch after a reviewer pass. Only you merge to your branch.
- **Context:** Several agents editing one working tree corrupt each other's state.
- **Alternatives:**
  - Shared tree with file locks: fragile.
  - Full container per agent: heavy. Kept as the Isolated tier.
  - Copy-on-write snapshots: platform-specific.
- **Evidence:** Worktrees are standard git, and existing multi-agent tools use the same pattern. See [MULTI_AGENT_ARCHITECTURE.md](MULTI_AGENT_ARCHITECTURE.md).
- **Trade-offs:**
  - Disk use (mitigated: worktrees share the object store).
  - Build caches are per worktree, so the first build in each is slow.
  - Untracked files need setup scripts.
- **Consequences:** Multi-agent mode requires a git repository.
- **Confidence:** High.
- **Reversible?** Yes.

## ADR-013 — Tiered sandboxing for agent execution

- **Decision:** Three tiers. **Restricted** is the default for agents.
  - **Trusted:** no sandbox; you opt in per project.
  - **Restricted:** OS sandbox. Seatbelt on macOS, Landlock + seccomp (or bubblewrap) on Linux, a separate account + ACLs + Job Object on Windows (a restricted token alone lets a command delete files outside the project; see [AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md)). Writes limited to the worktree, network off by default.
  - **Isolated:** container or VM.

  Command approval policies match parsed argv, not raw strings.
- **Context:** Agents run arbitrary commands, and prompt injection is a real threat.
- **Alternatives:** Approval prompts only, with no sandbox. Insufficient: people habituate and click yes.
- **Evidence:** Codex and Claude Code both ship OS-level sandboxes using these mechanisms. Research on string-based command filters shows they are bypassable. See [AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md).
- **Trade-offs:** The Windows sandbox is the least mature and the most work.
- **Consequences:** The `sandbox` crate gets platform-specific tests in CI.
- **Confidence:** Medium (Windows is Low-Medium).
- **Reversible?** Yes.

## ADR-014 — A Supervisor owns every child process

- **Decision:** All child processes (language servers, extension host, terminals, agents, MCP servers, plugin helpers) are started through one Supervisor and placed in an OS container: Job Objects on Windows, cgroup v2 on Linux, process groups on macOS. Memory is measured as private memory (PSS on Linux, private bytes on Windows, phys_footprint on macOS).
- **Context:** Resource transparency and control are the headline differentiator against VS Code.
- **Alternatives:** Ad-hoc spawning per subsystem, as most editors do. No limits, and orphaned processes.
- **Evidence:** See [RESOURCE_MANAGER_DESIGN.md](RESOURCE_MANAGER_DESIGN.md).
- **Trade-offs:**
  - macOS has no hard memory limits for process groups, so we monitor and kill instead.
  - Linux cgroup delegation varies by distro.
- **Consequences:** A lint or review rule bans direct `std::process::Command` outside `resources` and `sandbox`.
- **Confidence:** High (Medium on per-OS details).
- **Reversible?** N/A.

## ADR-015 — Git: CLI for mutations, gix for hot reads (revised)

- **Decision:**
  - Run the `git` CLI for status (with fsmonitor), commit, merge, rebase, push and fetch.
  - Use `gix` for hot read paths: blob reads for gutter diffs, HEAD and branch lookups.
- **Context:** Correctness on real-world repos (hooks, credentials, LFS, config) matters more than avoiding a subprocess.
- **Alternatives:**
  - `git2` (libgit2): C dependency, lags git features.
  - Pure gix for everything: write support is incomplete.
- **Evidence:** See [SYSTEM_SERVICES_DESIGN.md](SYSTEM_SERVICES_DESIGN.md).
- **Trade-offs:** Requires git installed, which is acceptable for developers.
- **Consequences:** Git runs under the Supervisor.
- **Confidence:** High.
- **Revision (2026-12-18):** The first version uses the CLI for the gutter diff's base text as well: one batched `git cat-file` read per refresh with a blob cache, never one per keystroke, so gix was not needed yet. gix stays the plan for blame and history if measurements favor it. See SYSTEM_SERVICES_DESIGN.md, "As built".
- **Reversible?** Yes.

## ADR-016 — Search and files with ripgrep's crates

- **Decision:** Use `ignore` and `grep-searcher` (ripgrep's libraries) for project search and file walking, `notify` for watching, all behind an `Fs` trait so remote workspaces can plug in later.
- **Context:** VS Code runs ripgrep as a separate binary; we can link its libraries directly.
- **Alternatives:** Running the `rg` binary; writing our own.
- **Evidence:** ripgrep is the de facto fastest code search.
- **Trade-offs:** None significant.
- **Consequences:** The same search engine serves the UI and the agent tools.
- **Confidence:** High.
- **Reversible?** Yes.

## ADR-017 — Terminal: portable-pty + alacritty_terminal

- **Decision:** `portable-pty` for PTYs (ConPTY on Windows) and `alacritty_terminal` for the VT state machine, rendered by our own GPUI element.
- **Alternatives:** `vt100` and similar crates (less complete); writing our own (no).
- **Evidence:** Zed uses the same combination.
- **Trade-offs:** `alacritty_terminal` has no stable API guarantee.
- **Confidence:** High.
- **Reversible?** Yes.
- **Revised (2026-12-18):** `alacritty_terminal` ships its own pseudo-terminal layer (ConPTY on Windows, openpty elsewhere) and a reader thread that parses output into the screen state. Using that instead of `portable-pty` removes a dependency and a hand-written reader loop, and keeps PTY and parser on one well-tested path. The crate is pinned to a minor version and wrapped by our `terminal` crate, so an API change touches one file.

## ADR-018 — Dual license MIT OR Apache-2.0; permissive dependencies only

- **Decision:** Relicense from MIT to `MIT OR Apache-2.0` now. cargo-deny bans GPL, AGPL and LGPL dependencies. No code is copied from Zed's GPL crates. Contributions use DCO sign-off.
- **Context:** Today there is one contributor, so relicensing is free. Later it would need everyone's consent.
- **Alternatives:**
  - MIT only: no patent grant.
  - GPL or AGPL, as Zed uses: blocks embedding the agent harness in other products.
- **Evidence:** This is the Rust ecosystem convention. See [OPEN_SOURCE_STRATEGY.md](OPEN_SOURCE_STRATEGY.md).
- **Trade-offs:** Others can build closed products on our work.
- **Confidence:** High.
- **Reversible?** Only with every contributor's consent.

## ADR-019 — On-demand system webviews for VS Code Level 3

- **Decision:** Webview-based extensions are supported later through the OS webview (`wry`): WebView2 on Windows, WKWebView on macOS, WebKitGTK on Linux. A webview is loaded only when an extension opens one, never at startup, and is shown as a separate cost in the resource panel.
- **Context:** Many popular extensions (GitLens panels, Markdown previews, Jupyter) need webviews.
- **Alternatives:**
  - Never support webviews: loses those extensions.
  - Bundle Chromium: rejected by the project's principles.
- **Evidence:** See [EXTENSION_COMPATIBILITY.md](EXTENSION_COMPATIBILITY.md).
- **Trade-offs:** WebView2 is Chromium-based. This is an honest exception, opt-in by usage.
- **Confidence:** Medium. Focus and keyboard integration with GPUI is unproven.
- **Reversible?** Yes.
- **Built (2026-12-24)** for Windows, without `wry`: see ADR-041.

## ADR-021 — Build our own; other projects are inspiration only

- **Decision:** We write our own code for the editor and the AI runtime. OpenCode, DeepSeek Harness, Codex CLI, Zed, Helix, Lapce and VS Code are studied for **ideas**. We record where each falls short and design ours to do better. No code is copied or ported, and we don't depend on their packages. This reaffirms ADR-009 (our own provider layer) and widens its scope. Adapters by protocol:
  - Anthropic Messages
  - OpenAI Responses
  - Gemini
  - OpenAI-compatible, which covers **OpenRouter, DeepSeek**, Ollama, LM Studio and any custom base URL
- **Context:** This is your direction (2026-12-16): "we are creating our own."
- **Alternatives:**
  - Depend on OpenCode's Rust provider SDK `opencode-ai` (MIT, 38 providers): considered and rejected.
  - Port code from permissively licensed projects: rejected.
- **Evidence:** the source study in [AGENT_RUNTIME_STUDY.md](AGENT_RUNTIME_STUDY.md), including the "Where they fall short" table.
- **Trade-offs:**
  - More code to write and maintain, and fewer providers on day one.
  - In exchange: full ownership, a consistent design, no inherited weaknesses, and a cleaner IP story.
- **Consequences:**
  - PRIOR_ART.md's "code allowed" column is informational only.
  - General-purpose library crates (serde, tokio, reqwest, tree-sitter and so on) remain normal dependencies. The rule covers competing products' code.
- **Confidence:** High.
- **Reversible?** Yes, case by case through a new ADR.

## ADR-020 — Remote development designed now, built later

- **Decision:** All project services (fs, search, git, LSP, terminals, agents) sit behind traits and talk over messages, so a headless `knurl-server` can run them over SSH later, as Zed does.
- **Context:** Remote development is expected by professionals, and Microsoft's Remote extensions can't be used (ADR-006).
- **Alternatives:** Bolting remote on later. Historically very painful.
- **Consequences:** A small, consistent cost now: async traits, no direct `std::fs` in UI code.
- **Confidence:** Medium-High.
- **Reversible?** Yes.

## ADR-022 — Provider HTTP: blocking ureq on our own threads, rustls with aws-lc

- **Decision:** Model providers are reached with `ureq` 3, a blocking HTTP client, one thread per streamed request, sending events through a bounded channel. This is the same model as the language server and debugger clients. TLS is rustls with the platform verifier (`RootCerts::PlatformVerifier`), so corporate root certificates work, and the aws-lc crypto provider with post-quantum key exchange preferred. ureq's own `rustls` feature is not used: it bundles a root certificate list (under CDLA-Permissive-2.0, not on our license list) that the platform verifier makes unnecessary.
- **Context:** The agent runtime (Phase 6) needs HTTPS and server-sent events. The rest of Knurl has no async runtime: GPUI has its own executors, and the LSP, DAP and git clients use threads.
- **Alternatives:**
  - `reqwest`: needs a tokio runtime next to GPUI's executors. Its gain, cancelling by dropping a future, matters little here, because a stream is cancelled at the next chunk or by dropping the receiver.
  - rustls with *ring*: smaller and builds without a C toolchain beyond `cc`. Rejected because rustls deprecated its *ring* provider (0.23.48) for lacking post-quantum key exchange. API traffic carries source code, so "harvest now, decrypt later" is a real risk. aws-lc builds with `cc` alone (no CMake) on Windows, Linux and macOS.
- **Safety rules in the client:**
  - Redirects are off, so a key is never forwarded to another host.
  - Base URLs are parsed with `url`. Plain `http` is allowed only to loopback (local model servers), and URLs may not hold credentials, a query or a fragment.
  - Keys are visible ASCII only (no header injection) and never printed.
  - Responses are bounded: 256 MB per stream, 64 KB per error body, 4 MB per line, 16 MB per event, 4 MB per tool call's arguments, and 128 tool calls.
  - Every read has a 300 s idle timeout.
- **Confidence:** High.
- **Reversible?** Yes: the transport is one file (`client.rs`) behind `stream()`.

## ADR-023 — Secrets: keyring-core with each platform's native store, no file fallback

- **Decision:** API keys and access tokens are kept by the `secrets` crate, built on `keyring-core` and the native store crates linked directly: `windows-native-keyring-store` (Credential Manager), `apple-native-keyring-store` with the legacy `keychain` module (the login keychain), and `zbus-secret-service-keyring-store` with pure-Rust session encryption (GNOME Keyring, KWallet) on Linux and the BSDs. Where no store answers, the crate reports "unavailable". Nothing ever falls back to a file.
- **Context:** SECURITY_MODEL.md requires credentials in the OS store. The `keyring` 4 umbrella crate itself says applications that choose their stores should link `keyring-core` and those stores directly. Its default features also pull in stores we do not want.
- **Rules in the crate:**
  - Secrets are visible ASCII, at most 1,024 bytes, and trimmed. That covers every API key and OAuth token, and it stays well inside Windows' 2,560-byte UTF-16 blob.
  - Account names use a small character set (`provider:openrouter`, `github:github.com`) that every store holds without escaping.
  - A `Secret` never prints itself.
  - Two store errors carry the raw stored bytes; both become a plain "corrupt" error, so a secret can never reach a log through an error.
  - Every call may block on an unlock prompt, so calls are made off the UI thread.
- **Alternatives:**
  - The `keyring` umbrella crate: a thin layer over the same crates. Its defaults add the Linux `dbus` store with a vendored libdbus.
  - An encrypted file with a key from a password: a weaker store, and a password prompt to maintain. Rejected.
- **Consequences:**
  - On Linux, a Secret Service daemon is required to save keys. Without one, keys come from the environment for that run.
  - Renaming the application changes the service name, which needs a migration step.
- **Confidence:** High.
- **Reversible?** Yes: the crate is one file behind `Secrets`.

## ADR-024 — Agents in the IDE: an ACP client of our own, one JSON-RPC core

- **Decision:** the agent panel talks to coding agents that run as separate programs through the Agent Client Protocol (ACP v1: JSON-RPC 2.0, one message per line on the agent's stdio). The `acp` crate is our own client, without any UI. The JSON-RPC client, framing and process handling moved out of `lsp` into a shared `jsonrpc` crate, now used by language servers, debug adapters and agents. The path rules for agent file access moved from the agent runtime into `fileops::Confined`, so the IDE checks paths the same way without linking the model providers.
- **Context:** OpenCode (`opencode acp`), Gemini CLI (`--acp`) and Codex (through `codex-acp`) speak ACP, so one client reaches several agents. The protocol is an open specification, so this is our own code and no competitor's (ADR-021). Before this, LSP had its own JSON-RPC client and DAP reused it; a third copy for ACP would have meant three places to fix every framing or cancellation bug.
- **How it is kept safe:**
  - An agent starts only when the user clicks Start, and only in a trusted folder: an agent reads the folder's own configuration and runs commands in it. Programs come from PATH or the user's own settings (`agent.servers.<id>`), never from the project. Every setting is checked and bounded.
  - We advertise file reads and writes and no terminals. Reads and writes go through the editor: unsaved text is read, and a write is one undo step that is refused over the user's unsaved changes. Paths stay inside the folder (links resolved, no `..`), never under `.git` or `.knurl`. At most 16 file requests run at once.
  - The agent's own permission prompts are shown with its options. Nothing is chosen for the user. Stopping a turn answers every waiting prompt as cancelled, as ACP requires.
  - Everything the agent sends is decoded strictly. Text is cleaned of control and bidirectional characters, and the conversation is bounded (1,000 entries, 1 MB a message). The agent's process tree ends with the conversation.
- **Performance:** the conversation is GPUI's virtualized list, which lays out only visible entries and measures an entry again only when it changed. Diff previews are computed on a background thread and cached per tool call. The shown text of a message is built once per change, not once per frame.
- **Alternatives:**
  - Each agent's own protocol: several clients to maintain, for the same features.
  - Running agents in a terminal tab only: no review of diffs or permission prompts in the editor.
- **Consequences:** an agent without native ACP needs an adapter, the user installs it. Claude Code no longer does: see ADR-025.
- **Confidence:** High for the protocol; medium for agent-specific behavior, tested against a scripted agent only so far.
- **Reversible?** Yes: the panel sees only the `acp` crate's decoded messages.

## ADR-025 — Claude Code natively: its own stream-json interface, no adapter

- **Decision:** the agent panel drives the official `claude` program directly, as `claude -p --input-format stream-json --output-format stream-json --verbose --include-partial-messages --permission-prompt-tool stdio`, through a crate of our own (`claude_code`, without any UI). Its messages are translated into the ACP update types, so Claude Code shows in the same timeline as every ACP agent. "Claude Code" in the picker is this native client; the community ACP adapter stays listed as "Claude Code (ACP adapter)" for those who use it.
- **Context:** Claude Code does not speak ACP. Before this, using it in the editor meant installing an adapter (a Node program) that wraps the Claude Agent SDK, which in turn runs the same `claude` program. That is two extra layers, another runtime to install, and a third party's release cycle between the user and Claude Code. The stream-json interface is the one the official Agent SDKs use, so it is stable and supported. We checked its messages against the real program (2.1.353): the handshake, a streamed answer, a permission prompt answered, a file written, and the end of the turn.
- **The protocol, as used:** one JSON message per line both ways. Out: `user` messages and `control_request`s (`initialize`, `interrupt`, `set_permission_mode`). In: `system` (`init` names the session, model and mode), `stream_event` (text and thinking as they arrive), `assistant` (finished blocks; tool calls with their full input), `user` (tool results), `result` (end of turn), `control_request` `can_use_tool` (a permission prompt) and `control_cancel_request`. Control requests we do not support (hooks, SDK-side MCP servers) are answered with an error, not ignored.
- **How it is kept safe:**
  - Started only with a click, in a trusted folder, like every agent: without `--bare`, `claude -p` runs the project's hooks and MCP servers. The program comes from PATH, Claude Code's own install locations in the user's home folder, the newest Claude Code extension for VS Code in the user's home folder (its bundled program uses the extension's existing sign-in), or the user's settings; never from the project. `CLAUDECODE` is removed from its environment.
  - Every permission prompt comes to the panel: Allow, Deny, and, when Claude Code suggests a rule, "Allow for this session". Those suggestions are rewritten to the `session` destination, so a click never writes rules into the user's or the project's settings files. The tool's input is sent back unchanged.
  - Commands are titled with the command itself, not the model's description of it, and the tool card opens above the prompt with the full command or diff. A change to a file outside the folder is marked "Outside the folder" in the prompt.
  - The permission modes offered are Ask, Accept edits, Plan and, when Claude Code reports that the account and model support it, Auto. Bypassing permissions is not offered in the UI; a mode set in the user's own configuration is shown as it is.
  - Claude Code's question tool is answered in the panel (since 2026-12-22): the question arrives as a permission prompt and the answers go back in its input. Until answered it is never allowed; Stop denies it.
  - Sign-in is Claude Code's own (`claude auth login`), run without a terminal. The panel opens the page it prints only when it is https on claude.ai, claude.com or anthropic.com, and passes a pasted code to its standard input. The code is checked for shape, never logged or saved, and the credentials stay with Claude Code. Signing in again restarts the program and resumes the same conversation.
  - Pasted pictures are decoded with size limits before they are sent, so a broken or huge one is refused in the editor.
  - Everything is untrusted: fields of the wrong type are ignored; ids, texts and the decoder's memory are bounded; the output channel is bounded, so a flood slows the program down instead of growing memory. Stop sends `interrupt` and denies every waiting prompt. The process tree ends with the conversation.
- **Performance:** text is shown from the streamed pieces as they arrive. Finished `assistant` blocks are used only for tool calls, so text is not shown twice. Decoding runs on the reader thread, not the UI thread. The UI gets one event per change, and the timeline re-measures only the entries that changed.
- **Alternatives:**
  - The ACP adapter only: works, but adds Node, an SDK and a third party between the user and Claude Code.
  - Embedding the Agent SDK: there is none for Rust, and a Node or Python runtime inside the editor is what we are avoiding.
  - Parsing the terminal UI: fragile and not an interface.
- **Consequences:** the editor depends on the shape of Claude Code's stream-json messages. The decoder is written to tolerate change: unknown message types and fields are ignored, and a tool it does not know is still shown by name with its input. A new conversation starts the program again. A saved conversation is continued with `--resume <id>` (the id checked to be a UUID); to show it again first, Claude Code's own transcript files are read (`claude_code::history`): undocumented storage, so it is only read, bounded, field-checked, and anything not understood is skipped.
- **Confidence:** High for the protocol (the official SDKs' interface, checked against the real program); medium for tools added after 2.1.353, which show generically.
- **Reversible?** Yes: the panel reaches it through one `Backend` variant; the ACP adapter entry still works.

## ADR-026 — VS Code extensions: convert the data, do not run the code

- **Decision:** installing a VS Code extension converts what is data in it, color themes, file icon themes and snippets for now, into our own format, and keeps only that. Its JavaScript is not run and not stored. Extensions come from Open VSX or a `.vsix` file. The crate `extensions` does this without any UI.
- **Context:** the user asked for the best way to support extensions, and whether one can be converted when it is installed (2026-12-22). This brings forward Level 1 of [EXTENSION_COMPATIBILITY.md](EXTENSION_COMPATIBILITY.md). An extension's program is written against VS Code's `vscode` API; no tool can turn it into native code. Themes, snippets and the like are JSON files, which can be converted completely.
- **How:**
  - A theme's interface colors have the names ours have. Missing ones are derived from the colors the theme does give. For each kind of token, the TextMate rule that VS Code would apply to such a token gives its color.
  - Snippets go into the completion list and are filled in with the editor's multiple cursors, so repeated places stay the same. Language servers' snippets use the same code.
  - What could not be converted is recorded and shown. An extension with nothing usable is refused, naming the built-in feature that replaces it if there is one.
- **How it is kept safe:** a package is a stranger's zip file. It is never unpacked: single files are read into memory by name, with limits on each and on the total, so there is no path traversal and no zip bomb. Names are checked before they become file names. Downloads go over https, start at open-vsx.org, and must match the registry's checksum (which guards against a damaged or swapped file on the download host, not against a malicious author; having no code does that). Snippets have limits on size and nesting, since places that repeat each other can multiply.
- **Alternatives:**
  - Running extensions in a Node host behind a bridge (Level 2): still possible later, started only when such an extension is used. It needs a decision on reusing VS Code's MIT-licensed host (against ADR-021), adds about one Node process, and gives extension code the user's full rights.
  - Compiling extensions to native code or Wasm: the API they call would have to be rebuilt anyway, which is the actual work.
  - Microsoft's Marketplace: not allowed for other products.
- **Consequences:** popular themes and snippet packs work, without cost at run time. Pictures of an icon theme are SVG files from a stranger: each is checked against a list of plain shapes (no scripts, links, text, filters or entities; few copies) and left out otherwise. Extensions that are programs need native replacements, our own plugins (Phase 9) or Level 2.
- **Confidence:** High for themes and snippets (tried with seven real packages); the token colors are a close match, not an exact one, because the two highlighters see code differently.
- **Reversible?** Yes: the stored files are our own format, one per extension.

## ADR-027 — Run the language servers of known extensions, without the extension

- **Decision:** for extensions we have a recipe for (`crates/extensions/src/servers.rs`), keep only their language server and run it with our own client. Everything else in the package is left out.
- **Why:** about 30 of the 100 most downloaded extensions on Open VSX are mostly a language server. The server speaks a protocol we already use; only the program around it needs VS Code. This gives the useful part for the memory of one small process (YAML 75 MB, BasedPyright 84 MB on the test files) and no extension host.
- **Rules:** opt-in (the user installs it); starts with the first matching file in a trusted folder and stops when idle; a server the user installed themselves is preferred; Node.js's permission model is required, not optional, so an older Node.js means the server does not run.
- **Access (tightened 2026-12-22):** every server may read its own files and the project, and nothing else; none may write or start programs. Three things made that possible, all in `limits.mjs`, a script of ours that runs in the server's process before it:
  - What may not be read looks like a missing file, and the folders above the project like plain folders. Node.js throws an error of its own instead, which ended servers that only looked for a settings file further up.
  - What servers started programs for is answered in the process: where a module is (ESLint), and where Python's libraries are and which version it is (BasedPyright). The editor asks Python once, before the server starts, and lets it read those folders.
  - Without permission for the network, connections, name lookups and listening fail. Only YAML has it.
- **Servers beside others:** a file has one server for its language, and any number that add to it. Each keeps its own problems, so one never erases another's; completions, hovers and code actions are put together, and a helper that takes longer than 0.7 s is left out. One is started only for a project that uses it.
- **Limits, honestly:** this is not a sandbox like a virtual machine. From versions with `--allow-net` on, Node.js itself keeps servers off the network; in Node.js 22 our script does, which stops ordinary code but not code written to get around it. ESLint and Tailwind run the project's own code, and `--allow-addons` lets that bring machine code, which nothing here limits; that is why they need a trusted folder. An extension cannot bring any: `.node` files are not kept.
- **Tested:** a server that tries 16 ways out (files, programs, threads, sockets, names, Node.js's inside) fails with each, in a real Node.js, in every test run.
- **Alternatives:**
  - Guessing the server from the package: how to start it is code, so a guess would run unknown programs. A list is short and each entry is tried.
  - Hosting VS Code's extension host: hundreds of megabytes for everyone who installs one extension; only if testers ask.
- **Consequences:** a recipe can break when an extension moves its files; installation then fails with the reason and nothing is kept. On Windows both spellings of a drive letter are allowed, since Node.js compares paths letter by letter.
- **Reversible?** Yes: a recipe is one entry in a table.

## ADR-028 — Vue through the user's own servers, and no debuggers out of extensions

- **Decision:** `.vue` files use `vue-language-server` and `typescript-language-server`, both installed by the user, connected by the editor. Neither Vue's extension nor any extension's debugger is run.
- **Context:** since version 3, Vue's server knows templates and styles only. It asks its editor to put questions about the script to TypeScript's server, which runs with Vue's plugin, and answers nothing until it hears back. Without that connection, every hover and completion in a `.vue` file hung.
- **How:** TypeScript's server runs beside Vue's and is asked about symbols (definitions, references, renames, signatures, hints); Vue's formats and gives the outline. Vue's questions are passed on (`language_servers/vue.rs`): only the plugin's own, which look and change nothing. They wait while TypeScript's server starts, and are answered with "nothing" if there is none, so that nothing hangs.
- **Why not Vue's extension:** its plugin runs inside TypeScript's program, which starts further programs. The limits of ADR-027 would not reach it.
- **Why no debuggers** (replaced by ADR-045 for extension programs the user turned on): 15 of the 100 most downloaded extensions declare one. Nearly all are started by the extension's own code. A debugger also has to start the user's program, so it can have no limits, against the rule that extension code runs with as few rights as possible. The debuggers themselves can be installed without an extension (`pip install debugpy`, CodeLLDB's release, Delve), and those are supported.
- **Alternatives:** a client of our own for TypeScript's older protocol would make `typescript-language-server` unnecessary, at the cost of rewriting it.
- **Consequences:** TypeScript 7 has no program that loads such plugins; `typescript-language-server` then uses the TypeScript 5.9 it brings and says so. In `.ts` files, an import of a `.vue` file depends on the TypeScript server for `.ts` files, which has no plugin.
- **Reversible?** Yes.

## ADR-029 — Several agents: chats side by side in copies of the project, the user in charge

- **Decision:** the agent panel holds up to 8 chats, each with an agent process of its own. A chat can work in the open folder, or in its own copy: a Git worktree on a branch `agent/copy-N`, made from the last commit. The user reads what changed and brings it in as a merge that is not committed. No agent hands out work to others yet.
- **Why:** agents that change the same files at once break each other's work; that is what copies solve, whoever hands out the tasks. Whether an agent that splits work itself does better than one agent is not known, and needs measuring first ([MULTI_AGENT_ARCHITECTURE.md](MULTI_AGENT_ARCHITECTURE.md)). People already know how to split work, and how to review a merge.
- **Where copies are:** in the user's local data folder, not in the project as first planned. Inside it, file watchers, searches, build tools and language servers would find every file several times.
- **Bringing in** is `git merge --no-ff --no-commit`: Git refuses, and changes nothing, where it would overwrite uncommitted changes; conflicts and taking it back (Abort Merge) work as in any merge; and the user's hooks run when they commit. The commits that keep an agent's work on its own branch skip hooks, so that a failing check doesn't hide the work from review.
- **Safety:** an agent can write anything in its copy, also the `.git` file that says where the repository is. Pointed at a repository the agent made, Git would run programs named in that one's settings. Git runs in a copy only while that file points at the copy's own record in the user's repository. Deleting a copy does not use Git, which can follow links (package managers make many) out of the folder.
- **What a copy is not:** a sandbox. The agent runs with the user's permissions, asks before it runs commands, and could be allowed to write elsewhere.
- **Costs:** uncommitted changes and ignored files (installed packages, build output) are not in a copy, and the panel says so. Each chat is a program with its own memory.
- **Alternatives:** `git clone` (more disk, a second object store), copying the folder (slow with packages, no way to merge), one shared folder with locks (agents don't know about them).
- **Reversible?** Yes: copies are ordinary worktrees and branches; `git worktree list` shows them.

## ADR-030 — Plugins: WebAssembly in a helper program that runs for one command

- **Decision:** our own plugins are WebAssembly programs with one exported function, `run(command, document)`, which answers with edits and a message. `knurl-plugin`, a separate program next to the editor, compiles and runs one for one command and ends. The interface is `knurl:plugin@1.0.0` in WIT; a plugin gets nothing else, no WASI.
- **Why WebAssembly:** it can do only what is handed to it. A plugin without permissions sees the document it is used on, and has no way to name a file, a network address or a program.
- **Why not in the editor's process** (the earlier plan): the engine is a compiler of its own, and people without plugins should not carry it. A fault in the engine, or in a plugin that breaks out of it, is then not in the process that holds unsaved work. A plugin uses no memory while it does nothing. It can be stopped for certain.
- **Costs:** each command starts a program and compiles the plugin; about 35 ms on our laptop for a 55 KB plugin, 75 ms to sort 100,000 lines; the first start of all takes longer (0.3 s). That is fine for commands and formatting, and too slow for anything on each key press, which plugins can't do.
- **Limits:** 5 s of the plugin's own time (15 s with everything), 128 MB, 4 MB of document, 2000 reads and 64 MB of files, 16 MB of code. Its edits are checked again in the editor: at real places, apart from each other, all or none, and only if the text is still the one it was given.
- **Permissions** are shown before installing. `workspace:read` works only in a trusted folder, and inside the open folder, links followed. There is no network, so a plugin that may read files has nowhere to send them but into the user's own document.
- **Fresh each time:** nothing stays in memory between commands, so one project can't leak into another.
- **Building one takes only the compiler:** the helper turns the plain module into a component itself.
- **Alternatives:** native libraries (no protection at all, and no stable interface in Rust), Node.js like VS Code (a heavy process with every right), a script language (a second language to learn, slower).
- **Reversible?** The helper can become longer-lived, or move, without a change to plugins. The interface can't change its meaning: new things come as a new version beside it.

## ADR-031 — Plugins: a helper that stays for a moment, and as much as possible as data

- **Decision:** `knurl-plugin` now serves many calls of one plugin, one after the other, and ends 30 s after the last (at most four are kept). What doesn't need code is data in `plugin.json`: languages, shortcuts, which status items and agent tools there are.
- **Why:** compiling took most of the time of a call. That was fine for a command and too slow for status bar items and an agent's tools. Measured in a release build on our laptop, with an 88 KB plugin: 50 ms for a call that starts a helper, 0.3 ms for one that finds it running (a 15 KB document; 55 ms and 6 ms with 937 KB). `crates/plugin-host/tests/helper.rs` has the measurement.
- **Why not keep the compiled code on disk,** which would make the first call fast too: Wasmtime's documentation says that loading such a file is safe only if nobody changed it, because it is machine code. Any program that can write to the settings folder could then run code in the helper.
- **Still nothing kept between calls:** the helper keeps compiled code, and each call gets a new instance with new memory. Calls stopped for taking too long can't stop the next one: the clock of a call has ended before the next starts.
- **Status items** run only after 0.4 s without a change, only if something is different, and never two rounds at once. Three failures in a row turn an item off.
- **Languages** use the scanner that already colors our languages without a grammar (it looks only at the lines on screen). Grammars of tree-sitter as WebAssembly, as Zed has them, would bring structure too, but put the engine into the editor's process, which ADR-030 avoids. Descriptions are kept in memory until the editor ends, once each, a few kilobytes.
- **Shortcuts** are worked out once when plugins change, not per key press. A plugin never takes a key from the editor, the user or another plugin, nor one that is for typing.
- **Agent tools** count as reading and are not asked about each time: the user agreed on installing, and a plugin can neither write nor reach the network. Their names carry the plugin's id, so none can stand in for a tool of the agent. Their descriptions and answers are untrusted text to the model, like files.
- **Reversible?** Yes: nothing about it is part of the interface but the new world `plugin-with-tools`.

## ADR-032 — Programs of VS Code extensions: our own `vscode` module, with limits, off by default

- **Decision:** with "Run Programs of Extensions" on (`extensions.runPrograms`, off by default), extensions with a program of their own can be installed and run. They run in Node.js, in a small program of ours (`crates/extensions/host`, about 3,300 lines of JavaScript without dependencies) that gives them the `vscode` module, written from the public documentation. It replaces ADR-005, which planned to run Microsoft's extension host with a bridge.
- **Why our own module after all:** Microsoft's host brings its internal protocol, which changes every month, and expects most of VS Code's workbench on the other side. Most popular extensions without web pages use a small part of the API: documents, diagnostics, formatting, completions, commands, decorations, status items, messages, settings. ADR-021 also says that we build our own.
- **The host speaks the Language Server Protocol** to the editor, with a few messages added (`knurl/...`). So diagnostics, completions, hovers, formatting and code actions of extensions take the way that language servers already take, with its limits, its merging of several servers for one file, its Processes view and its crash handling.
- **Off means nothing:** no Node.js is looked for or started, and an extension that is only a program is refused with a word about the switch.
- **On costs little:** a host starts only when something an installed extension waits for happens (its `activationEvents`), only in a trusted folder, and stops when nothing needs it. One host for all of them. Measured on our laptop with markdownlint, Color Highlight and TODO Highlight active: 66 MB; they started in 108, 32 and 22 ms. Node's compile cache made loading a 4 MB program take 85 ms instead of 215 ms.
- **Limits by default:** Node.js's permission model lets the program read the extensions and the open project, and write its own data. It can't write other files, start programs, load machine code or use the network, and does not see environment variables that look like secrets. Changes to files go through the editor: only in the open folder (links followed), never in `.git`, and unless the user ran a command only in files that are open. Settings of agents are not told.
- **Full access** is given per extension, after a question that says what it means. Those run in a second host, with data apart from the first, so that an extension with limits can't leave something for one without.
- **What the limits are not:** a wall against code written to break out of Node.js itself; its documentation says so. On Node.js 22 the network is closed by a script of ours that runs first, not by Node.js. And extensions in one host are not protected from each other, as in VS Code.
- **What does not work** is said in the Extensions view, per extension and only when one asks for it: source control, tests, sign-in and a few more. (Debugging works since ADR-045.)
- **Tasks (2026-12-25): a program never starts one.** It says what a task runs (`ShellExecution`, `ProcessExecution`), and the editor runs it through the same steps as a task of tasks.json: resolved by the `tasks` crate, its arguments a list, in a terminal of its own, only in a trusted folder. Tasks of providers are in "Tasks: Run Task" as `source: name`, with the command they run shown, not what the extension says of them. An entry of tasks.json whose `type` is an extension's is completed by its `resolveTask`, or else by the task it makes with the same definition; one that no extension completes is not offered, and says why. `tasks.executeTask` runs at once only for an extension with full access while the user waits for one of its commands. Any other time the user is asked first, with the command as it will start, its folder and its variables; out of the blue the question waits in the status bar, and a command too long to be shown is not run. An extension with limits is always asked for, and its tasks run in the open folder only. The settings of agents are not given to their `${config:}`. A provider has 10 seconds, at most 500 tasks, 2,000 in all; everything an extension says is bounded in the host and read again in Rust, where a command that does not fit is refused, not cut. The extension hears when its tasks start and end, with the process id of our runner (`knurl-run`) and the exit code. Left out: `CustomExecution` (it needs a terminal the extension writes itself, which ADR-037 left out), problem matchers an extension describes in its manifest (the known names work), events for tasks of tasks.json, and `fetchTasks` gives only the tasks of providers in the same host.
- **Palette commands get no arguments,** as in VS Code. Ours got the open file at first; markdownlint took it for the name of a rule and fixed nothing.
- **Secrets** of extensions are in the system's credential store, apart per extension and access, and deleted with the extension.
- **Alternatives:** Microsoft's host with a bridge (above); one Node.js per extension (about 40 MB each before it does anything); a JavaScript engine in the editor (no Node.js modules, which nearly all extensions use, and their code in the process with unsaved work).
- **Reversible?** Yes: nothing else depends on it, and switched off it is not there.

## ADR-033 — A task shared by agents: split by one, done in copies, checked by another

- **Decision:** "Share a Task Between Agents" in the agent panel. One agent, which can't change files, reads the project and splits the task into at most five parts. The user sees the parts, leaves out what they don't want, and starts them. Each part is done by an agent of its own in its own copy of the project (ADR-029), three at a time. Another agent checks each part, and what it finds goes back once for repair. "Put Together" merges the finished parts in one more copy, and the user brings that in. "Have It Checked" does the check alone, for any chat in a copy.
- **Why the steps are ours and not an agent's:** which part runs when, what is checked and when it ends is decided by a small state machine in the editor (`agent_panel/team.rs`), not by a model that hands out work. It is the same each time, it can't go round in circles, and it costs no tokens. MULTI_AGENT_ARCHITECTURE.md planned an orchestrating agent; only the split is left to a model.
- **The one that checks starts fresh:** it sees the task and the changes, and nothing of how they came about. So it does not inherit the reasons that led the first agent astray, and it has little to read.
- **Cost is kept down** because it grows with how often agents are asked times how much they have read: few agents, only their own part in the first message, changes sent with the question (up to 96 KB) instead of looked for, one round of repairs, no talk between agents.
- **Works with every agent the panel knows,** Claude Code and ACP agents alike, and the work and the checks can be done by different ones.
- **Safety:**
  - Plans and findings are text from a model: read strictly, cleaned, bounded. A plan does nothing until the user has seen it and starts it.
  - The agents that split and check are refused edits by the editor, and Claude Code is started without its editing tools. Commands ask the user as in every chat, so a command the user allows could still write.
  - "Let them change files in their copies without asking" is off by default. For agents that ask the editor, it allows edits only of files inside the copy, links followed, and not of hidden ones. Claude Code gets its own mode for that, "Accept edits", which also lets simple file commands such as `mkdir` and `mv` through inside the copy. Other commands ask all the same.
  - Nothing reaches the user's files without Bring In.
- **Parts that conflict** are left out when the parts are put together, and named. No agent resolves conflicts.
- **What we don't know:** whether this beats one agent with the same budget, and for which tasks. We have not measured it. The panel says that most tasks are done better by one agent and that this costs several times as much, and the agent that plans is told to answer with one part when that is better.
- **Left out:** agents that write to each other. (The chats of a shared task after the editor was closed: since 2026-12-25 they come back where the agent can continue a conversation, see below.)
- **Amended 2026-12-25, parts that need earlier parts:** the plan may say, per part, `needs`: the numbers of earlier parts whose result it builds on. A plan is refused, with a message that says which parts, when a part needs one that isn't there, itself, parts in a circle, or a later part. A part that needs others starts only when they are finished (and checked, when checks are on), and its copy begins with their work: on the last commit of the one it needs, or, for several, with them merged into a copy of the last commit as Put Together does (`git::copies::create_on`). If that merge conflicts, no copy is made and the part waits for the user. Its own work is told apart from theirs by the commit its copy began at, so its check sees only its own changes. Put Together still merges every finished part in the plan's order; since a part keeps the history of the ones it needs, their commits are already there when it is merged and come in once. Choosing a part brings along what it needs, and leaving one out leaves out what needs it. The bounds stay: five parts, three at a time, one round of repairs.
- **Amended 2026-12-25, the task outlives a restart:** the task is kept in `sessions/<hash of the folder>/agent-task.json` beside the folder's tabs (ADR-034), written like them: a moment after something changed, compared with what was written, and only a difference written, off the UI thread, in one step. It holds a version number, the task, the agents chosen, the check and "without asking" settings, the plan, each part's state, copy (folder and branch), first commit, check verdict and repairs, and what was spent. A lock beside it gives it to one window at a time: a second window on the same folder can't keep a task of its own and says so. On opening the folder the task comes back. Finished parts stay finished. Parts that were being done, checked, repaired or needed the user wait, marked as stopped, and nothing starts until the user goes on; the agent that takes such a part over is told that earlier work is in its copy. A copy that is gone is said, and its part waits to be done again. A task being split comes back as written down. Closing the task deletes the file. Folders with such a file are not forgotten when old tabs are pruned.
  - **Chats come back where agents can:** each part keeps the agent of its chat (an id as settings allow them) and its conversation: Claude Code's session id, which must be a UUID, or the session id of an ACP agent whose `initialize` answer said `loadSession` (1 to 256 printable ASCII characters); an agent that can do neither is kept without one, and its part says that its chat can't come back. The fields are optional, so files written before load as they were, and the version stays 1. "Open Its Chat", on a part with a conversation, a copy that is there and nothing at work on it, opens a chat in that copy which resumes the conversation (`--resume`, or `session/load`, whose replayed updates are shown) and is the part's chat again; it sends nothing, and a finished part's changes are listed again. Starting a part again goes on in its open chat or in its resumed conversation with a short "go on" message; otherwise, or for an agent that is gone or of another kind now, a new chat with the full part and the note about earlier work. When the conversation can't be continued after all (Claude Code's file is not there, the agent refuses the load or no longer offers it), a new conversation begins, says so, and gets the full part instead. Without its copy a part keeps no conversation.
  - **The file is untrusted:** at most 2 MB is read; the plan and verdicts are read by the same strict rules as an agent's answer; texts are cleaned and bounded; a copy counts only if `git worktree list` has it among this repository's copies in our folder and its folder is there; a commit must be a full id. A damaged file, or one written by a newer version, is not shown and not deleted, and the panel says that it is replaced when another task is shared.
- **Reversible?** Yes: it uses chats and copies as they are, and deleting `agent-task.json` forgets a task.

## ADR-034 — Tabs and unsaved text come back

- **Decision:** a new UI-free crate, `session`, keeps what a window has open per folder: tabs, layout, cursors, and the text of every unsaved document. Closing a window asks nothing; opening the folder again brings everything back. The same mechanism covers crashes and power cuts, because nothing special happens at closing time: the disk is brought up to date a second after the user pauses, and every five seconds while they go on typing.
- **Compared, not logged:** the window doesn't tell the store what happened. It says "something changed", and a moment later the state now is compared with the state written. A missed event can't leave them apart for long, and there is no order of events to get wrong.
- **Each unsaved document has a file of its own** that says everything about itself: one line of JSON, then the text as UTF-8. If the list of tabs is lost or damaged, the texts are still found and opened. A damaged one is set aside under another name and reported once, never deleted.
- **Two windows on one folder** each hold a numbered place with a locked file, so neither writes over the other's. The system lets go of the lock when a process dies, and the next window takes over what it left.
- **Files changed meanwhile:** a backup remembers the size and time of the file it came from. When another program changed the file, the unsaved text is shown and saving asks first, as always.
- **Changing folders in a window:** unsaved tabs come along, since text nobody saved should not go out of sight. They are guests there: the new folder doesn't remember them, and back in their own folder they take their old places.
- **Tabs without changes** are only names until they are shown, so twenty tabs cost no more at start than one.
- **Auto Save** writes on a background thread through the same atomic save. A gate with a counter keeps it from crossing a save by hand, a rename or a reload. It writes only when the file on disk is the one last read or written, and it never formats or trims under someone typing.
- **Safety:** see "Unsaved text" in SECURITY_MODEL.md. Everything read back is bounded and checked: paths have to be absolute, layouts have to make sense, texts end at 64 MB.
- **Left out:** the undo history (large, and it would have to be checked against the text), terminals and chats, texts over 64 MB (closing asks about those).
- **Reversible?** Yes: two settings turn it off, and deleting `sessions/` forgets it all.

## ADR-035 — Pictures are decoded in the editor, with limits; SVG is text

- **Decision:** PNG, JPEG, WebP, GIF and BMP open in a tab of their own, decoded in the background with the `image` crate (pure Rust, already in GPUI). The content decides the format, not the name.
- **Safety:** the size a picture claims is checked before any memory is taken for it: at most 64 MB of file, 100 million pixels, and 512 MB while decoding. Above 16.8 million pixels a smaller copy is kept, so that a tab holds at most 64 MB; the tab says so.
- **SVG stays text:** it is a document that can refer to other files and be made to take forever. Showing it safely needs a renderer with its own limits.
- **Moving pictures** (GIF, WebP, APNG) are decoded on a thread of their own, one frame ahead of the one shown, so a long one holds two or three frames and not all of them. Space stops it; one that isn't shown isn't decoded.
- **Left out:** editing, comparing two versions of a picture.
- **Reversible?** Yes.

## ADR-036 — Server colors, code lenses and the minimap ask only for what is on screen

- **Decision:** colors and lenses from language servers, and the rows of the minimap, share one small piece (`editor/on_screen.rs`): it knows which rows are shown and which of them have been asked about for this version of the text, and asks for the missing ones after a short pause.
- **Server colors lie over ours:** Tree-sitter colors the text at once. What the server says is laid over it when it arrives and moves along while someone types, so nothing flickers and nothing waits for a server.
- **Lenses stand at the end of their line,** not on a line above it as in VS Code: the code doesn't jump when they arrive, and no row of the screen is lost. A command of a lens is run only when it is one the editor knows (run, test, show places) or belongs to the extension that gave it.
- **The minimap is off by default.** It draws colored blocks and no letters, keeps the rows it has drawn, and costs nothing when it is off.
- **Safety:** answers are text from another program: bounded in number and length, and positions are checked against the text.
- **Reversible?** Yes: each has a setting.

## ADR-037 — Views, menus and terminals of extensions: drawn by us, asked for when seen

- **Decision:** the tree views, menu entries, choices of several items and terminals of extensions are drawn with Knurl's own parts. An extension only says what is in them, over the messages of ADR-032.
- **One icon for all views,** there only when an installed extension has one. A section that is closed asks for nothing and starts nothing; opening it starts the extension. A branch is asked for when it is opened: at most 2,000 items, the rest are counted.
- **Items have keys we make** (a hash of the names on the way to them). The editor never holds an object of an extension, and a branch stays open when a tree is made anew.
- **Conditions** (`when`) are read by the parser of the keyboard shortcuts, kept once read. One that can't be read, or asks about something unknown, hides its entry.
- **Safety:** texts are bounded in length and number, and shown as text. Links in welcome texts open web addresses only; a command there has to be the extension's own or one from the short list that ADR-032 allows. An entry of a menu can't name a command of the editor.
- **Terminals need full access:** text sent to a shell is a program started, which the limits are there to prevent. An extension without it is refused, and the Extensions view says so. They carry the name the extension gives them. (Since then, terminals an extension writes itself, which start nothing, are for all: ADR-046.)
- **Left out:** views made of web pages (since then: ADR-041), check boxes and dragging in trees, buttons in rows, submenus.
- **Reversible?** Yes: without extensions none of it is there.

## ADR-038 — Plugin views are rows, and plugin tools reach other agents over MCP

- **Views: decision.** A plugin answers with rows (depth, label, detail, icon, click) and the editor draws them, in the same place and with the same code as the trees of extensions (ADR-037). A plugin draws nothing itself: every view looks and works like the rest of the editor, and needs no browser engine.
- **Asked for, not kept:** each time is a fresh call with the limits of ADR-030. It runs only while the view is on the screen, after the document or the folder has rested. While one call runs the next waits, and only the last state counts, so there is never a queue. One that failed runs again only when the user asks, or trusts the folder.
- **Clicks are data:** a place or a command of the same plugin. A place in a file is resolved inside the open folder, links followed, when it is clicked. A view of the folder needs `workspace:read` and a trusted folder.
- **Tools: decision.** `knurl-agent mcp` is an MCP server (over standard input and output) with the tools of all installed plugins. The editor names it to Claude Code (`--mcp-config`) and to ACP agents (`mcpServers` of a new session). Our own agent has the tools already and doesn't get it.
- **Why MCP:** it is what the other agents speak. The alternative, one way for each agent, would be more code with the same result.
- **Both generations of the protocol** are answered: 2026-07-28, which has no handshake, and the older ones with `initialize`. The agents in use today are divided between them.
- **Safety:** the server gives nothing but plugin tools, which can change nothing and read the folder only under the rules of ADR-030. At most 8 calls run at once, and an answer has at most 64 KB. No port is opened. The agents ask their users by their own rules.
- **Reversible?** Yes: without plugins that bring them, neither is there, and no server is started.

## ADR-039 — GPUI's Windows backend is kept here, with one change

- **Decision:** `vendor/gpui_platform_windows` is the 0.3.0 source from crates.io with one change: its vsync thread sleeps until a window needs a frame. Cargo uses it through `[patch.crates-io]`. GPUI itself stays unmodified.
- **Context:** the backend woke every window on every refresh of the screen, 120 times a second here, also when nothing had changed. That was all of our processor use at rest, more than VS Code's in the same runs. We had left it to upstream before; missing our own budget by up to eighteen times, with a fix this small, is not worth the wait.
- **Why it is small:** GPUI 0.3.0 can already draw on demand and uses that on macOS. The backend only had to say so and wait.
- **Safety net:** the thread still ticks once a second, so a request that is forgotten somewhere shows up as a late frame, never as a window that hangs. After each request frames go on for 1.1 seconds, as GPUI expects after fast input.
- **Trade-offs:** a new GPUI version means looking at this folder again (`CHANGES.md` in it says how). The folder is not a member of the workspace, so our lints and formatting leave it alone; CI runs the tests of the change on Windows.
- **Rule:** no other changes go in there for convenience. Whatever can be done on our side of GPUI's interface is done there.
- **Reversible?** Yes: delete the folder and the patch entry. Best of all would be the same change upstream.

## ADR-040 — The editor draws its own questions

- **Decision:** "Delete this file?", "Trust this folder?" and all other questions are drawn by us (`workbench/src/questions.rs`), not by the system. Choosing files still uses the system's dialogs.
- **Context:** each system picks the button that Enter and Space press by rules of its own. On Windows it was the first, so one key pressed at the wrong moment trusted a folder; on macOS Space lands on another button than Enter. No order of the buttons was safe everywhere. The system's box also ignored the theme.
- **Rules:** the highlighted button is the one that Enter and Space press. For questions that hand over power (`consent.rs`) it is the "no". A key held down since before the question answers nothing. Esc presses Cancel.
- **One at a time:** the others wait. GPUI's own box for this drops the first question when a second one comes, which is why we don't use it.
- **While a question is open** nothing behind it gets keys, clicks or shortcuts. What asks for the keyboard meanwhile gets it afterwards. The window can still be moved, minimized and closed.
- **Trade-off:** the question can't leave the window, so in a very small window its text scrolls.
- **Reversible?** Yes: `questions::ask` takes what GPUI's `Window::prompt` takes.

## ADR-041 — Web pages of extensions, in the system's web view

- **Decision:** `createWebviewPanel` and `registerWebviewViewProvider` work on Windows. A new UI-free crate, `pages`, draws a page with WebView2 in a child window of ours, over the place GPUI leaves for it. On other systems an extension is told that pages are not there yet, and so is the user.
- **Not `wry`, as ADR-019 planned, but `webview2-com`,** Microsoft's interface as it is (MIT). What makes a page safe here is a dozen refusals: permissions, downloads, new windows, going to other addresses, sign-in boxes, certificates, dialogs, each file it loads. `wry` offers some of them, and we would have reached past it for the rest.
- **Loaded late, gone early:** no part of it is in the process before the first page opens, and its processes end with the last page. Nothing is downloaded: without WebView2 (Windows 11 has it) the page's place says so.
- **The network follows full access.** An extension limited to the project would otherwise get the network through its page. Such a page has none, for five reasons, each enough for most ways out: no name leads anywhere, a proxy that does not exist is asked for everything including this computer, calls between browsers may not go around it, a policy sent with the page, and a script that takes `RTCPeerConnection` and `WebTransport` away in every frame. Every request is also looked at, and anything but the page's own files is refused. Pages of extensions with full access use the network as in VS Code. The two kinds never share a browser process or its data.
- **Files** come through an address of the extension's own (`https://….knurl.invalid/file/…`), never `file:`. A path is resolved, links followed, and must be in a folder the extension named; that folder must itself be in the extension's own folders or the open project. `.invalid` can't belong to anyone.
- **Nothing on disk is kept:** the browser runs in private mode, and `getState`/`setState` live in the editor while the page is open.
- **Pages are under the editor, though the system puts them above:** a child window covers what GPUI draws. So each menu, tooltip and list notes where it is, and that area is cut out of the page. While the editor asks a question, the pages are hidden altogether, so none can cover or imitate one. A line that a page can't draw on says whose it is.
- **Keys:** a page sees a key only after the editor had its chance at it. Shortcuts of the editor work inside pages, except the ones for text (copy, paste, undo, select all) which belong to the page.
- **The keyboard is given, never taken:** a page that takes the keyboard by itself (a script's `focus()`, or the web view as it loads) gives it straight back, so what the user types for the editor never lands in a page by surprise. It keeps it after a click in it (its windows tell ours of the button, and a button held over it counts too), when the editor moves it there, or when the user comes back to the window the page had it in (`pages/src/windows.rs`, `Keyboard`).
- **Links** go through the editor's question with the real address. `command:` links work only after a click, if the extension turned them on, and for its own commands and the editor's harmless ones. Arguments in such a link, in a page or in a view's welcome text (`command:id?[...]`, JSON as in VS Code, at most 64 KB and 32 of them), go to the extension's own commands; the editor's own commands take none from a link, so such a link is refused with a word instead of running the command without them.
- **Hidden pages** are ended after a moment and made again with their state, as in VS Code. With `retainContextWhenHidden` they stay, at most five; the one unused longest goes first.
- **Bounds:** 50 pages, 32 MB of text for a page, 64 MB for a file, 16 MB for a message either way, 1000 messages a second. A page that says more is ended, with a word about it. The numbers are in `pages/src/limits.rs`.
- **What we can't turn off:** WebView2 itself reports to Microsoft about how it runs. Windows's setting for diagnostic data governs the optional part; the rest has no switch for programs. Its connection was seen with a page that has no network, and it is not the page's. The question for turning programs on says so.
- **Back after a restart** (`registerWebviewPanelSerializer`): an extension that registered a serializer tells the editor so, and only its tab pages of that kind are kept with the session. Each keeps its kind, title and what it stored with `setState` (up to 64 KB, else nothing; 16 pages at most). After a restart the tab waits, and starts nothing, until it is shown. Then the extension is asked (`onWebviewPanel:` activation, then `deserializeWebviewPanel`, given 30 seconds), and its new page takes that tab and nothing else: the tab must be waiting for that extension's page of that kind. One that can't come back says why. If it may later (the folder is not trusted yet), it is kept for next time; one whose extension has no serializer any more is not.
- **Editors of extensions** (`registerCustomEditorProvider`, 2026-12-25): an extension names its editors in its manifest (`customEditors`: a name and globs of file names), and only those it names are used; one it registers without naming gets a line in its output. A file opens in the extension's editor when the extension makes it the default (`priority: "default"`) or the user chose it in `workbench.editorAssociations` (as in VS Code; `"default"` means Knurl's own). "Reopen Editor With..." switches a tab between Knurl's editors and the extension's. The tab is Knurl's; the extension fills its page. Two kinds:
  - **Of text** (`resolveCustomTextEditor`): the document is Knurl's own text editor, kept hidden in the tab. The extension changes it with edits (as any open file), and saving, the unsaved dot, the question on close and the backup for the next start are the text editor's. A tab with unsaved text comes back after a restart as the text editor with its backup, never as a page that could lose it. Only files of the open folder, since extensions see only those.
  - **Of a document of the extension's** (`openCustomDocument`): the extension says when it changed (`onDidChangeCustomDocument`), and the editor shows the dot, asks before such a tab is closed or the window quits, and asks the extension to save, undo and redo, one thing at a time, each with a time limit. Unsaved changes of such a document can't be kept for the next start (the extension owns them); closing the window says so and closes only when asked again. Save As is not offered: the tab says to reopen the file with the text editor.
  - **Saving without full access:** an extension with limits can't write files, so it could never save its own document. While the user saves such a tab, and only then, the extension's `workspace.fs.writeFile` of that one file goes to the editor (`knurl/saveCustom`). The editor writes it, atomically, only if the tab is that extension's, a save of the user's is under way, the file is inside the open folder (links resolved) and it is at most 64 MB. Any other file stays refused.
  - **Keys:** Save in the page is the user's Save shortcut, and the menus' and command palette's Save, Undo and Redo work on the tab. In the page, Ctrl+Z and Ctrl+Y outside text fields are the tab's undo and redo, sent by `page.js` with the page's mark, for real key presses only.
  - A page that can't open, or an extension that fails, falls back to Knurl's own editor of the file, with a line that says why. Each file has one such tab per window. Clean tabs come back after a restart.
- **Alternatives:** WebView2 drawn into a texture of GPUI's instead of a window: no cutting out, but input, touch and text input methods would all be ours to pass on, and GPUI has no place for such a texture.
- **Reversible?** Yes: `"extensions.webPages": false` turns pages off, and nothing else uses the crate.

## ADR-042 — The name is Knurl; what the old name left behind moves over once

- **Context:** the editor was built as "swiftedit", a working name. On 2026-12-25 the user chose **Knurl** (the grip pattern on a tool's handle). `knurl` is taken on crates.io, npm and as a GitHub user name, and the usual domains are registered; the user chose it knowing that.
- **Decision:** everything is renamed: programs (`knurl`, `knurl-agent`, `knurl-run`, `knurl-plugin`, `knurl-sandbox`), folders, protocol names between our own processes, the plugin interface (`knurl:plugin@1.0.0`), settings (`agent.knurl.*`) and the installer. Text calls it "Knurl", identifiers `knurl`.
- **What users already have is kept, not orphaned:**
  - The settings folder and the local data folder (`%APPDATA%\swiftedit`, `%LOCALAPPDATA%\swiftedit`, and their macOS and Linux counterparts) are renamed once at start (`settings::move_old_folders`). If the settings folder can't be moved (an old window holds a file in it), it stays in use where it is, so nothing is split, and the user is told why.
  - Secrets saved under the old service name are moved to the new one the first time they are read; deleting one deletes both (`secrets`).
  - The sandbox keeps two old salts in its hashes: they name firewall filters and the marks that project folders already refuse. Changing them would lose a sandbox that is set up. Accounts made with the old description still count as ours, and its data is read from the old folder until the editor has moved it.
  - Lines that name the old name on purpose say "(old name)".
- **Not migrated:** settings keys `agent.swiftedit.*` and the environment variable `SWIFTEDIT_API_KEY` (no user had them yet), and a `.swiftedit` folder in a project (nothing reads it).
- **Reversible?** A new rename needs the same moves. They are small and tested.

## ADR-043 — js-debug is downloaded only when asked: one release, checked

- **Context:** JavaScript and TypeScript are debugged with Microsoft's js-debug (MIT). Asking users to find and unpack its release by hand is the step most of them would stop at. Bundling it would make every install carry 2.6 MB that most never use, and would make us its distributor.
- **Decision:** when a JavaScript session starts without js-debug, the editor asks "Download the JavaScript debugger?" with "Not Now" highlighted (Enter never downloads). The command "Download the JavaScript Debugger" does the same without the question. One release is pinned in the code (`extensions/src/js_debug.rs`: version, address and SHA-256); a different file is refused.
- **Unpacking is our own and strict:** gzip through `flate2`, then our own ustar reader that checks each header's checksum. Only files and folders, under `js-debug/`, with plain names (letters, digits and `.-_@+`, no `..`, no reserved Windows names, no trailing dot or space). Bounded: 8 MB download, 64 MB unpacked, 2,000 entries, 240-character paths. The script must be there.
- **Put in place whole:** the release is unpacked next to the old one, then swapped by renames, and the old one comes back if the swap fails. A half-written copy never runs.
- **Off the UI thread**, one download at a time, with a message when it is ready or why it failed.
- **Updating:** a new release is a new pin in a new Knurl version, checked by us first.
- **Reversible?** Yes. Unpacking a release by hand or `"debug.javascript.adapter"` still work, and nothing else uses this code.

## ADR-044 — The icon is drawn by a script

- **Context:** Knurl had no icon: Windows showed a blank program in the taskbar, Explorer and the installer.
- **Decision:** the mark is a knurled grip, a 3 by 3 lattice of raised diamonds lit from the top left, in amber on a dark rounded tile. `script/make-icon.py` (Pillow) draws it from one set of shapes into `assets/icon/knurl.svg` (website, documents), `knurl.ico` (ten sizes from 16 to 256 pixels, each drawn at its size rather than scaled from the largest, with a fuller lattice and wider grooves at small sizes) and `knurl-256.png`. The executable carries it as icon 1, which GPUI gives its windows; the installer uses it too.
- **Why a script:** the pictures never drift apart, and a change of colour or shape is one edit and one run, reviewable as text.
- **Reversible?** Yes: replace the files, or change the script and run it again.

## ADR-045 — Debuggers of extensions run in the editor's own debugger

- **Context:** ADR-028 ran no debugger out of extensions: an adapter starts the user's program, so it can't have limits. With extension programs (ADR-032) and full access per extension, the user can now decide which extension may start programs, as with terminals and tasks. Debuggers are among the most used parts of VS Code extensions.
- **Decision:** the editor's debugger (`dap` crate, `workbench/src/debugger`) runs every session, whoever's adapter serves it. An extension says how a configuration is completed and which adapter serves its type; its program never talks to the editor's debugger views. There is one debugger, not a second one inside the host.
- **What the manifest gives** (`contributes.debuggers`, `extensions/src/programs/debuggers.rs`): type, label, program, runtime and arguments with their `windows`/`osx`/`linux` overrides, languages, `initialConfigurations`, `configurationSnippets` and `variables`. Bounded: 20 debuggers, 100 arguments of 1,000 bytes, 50 configurations and 100 snippets of 64 KB each, 50 variables. The program must be a file inside the extension (no `..`, no drive, no backslash); runtime `node` (or a `.js` program) is the Node.js extensions run with, any other runtime a plain name found on PATH. `configurationAttributes` (a JSON schema for completion in launch.json) is not used.
- **Starting a session** (`workspace/extension_debug.rs`), in VS Code's order: `resolveDebugConfiguration` of the type's providers and of `*` (a provider may change the type, three times at most), then `${input:}` questions and the process picker, `${command:}` (the command the debugger's `variables` names, or the command of that name), substitution, `resolveDebugConfigurationWithSubstitutedVariables`, `preLaunchTask`. `undefined` calls it off, `null` opens launch.json. Without launch.json, F5 on a file whose language only an extension debugs gives that extension an empty configuration; if nothing comes of it, launch.json is opened, made from the providers' configurations or the manifest's `initialConfigurations`.
- **Full access to start a program:** the adapter of a session (the debugger asks `debugAdapter` of the host while connecting) is only for an extension with full access, with the editor's honest "needs full access" otherwise. It is `DebugAdapterExecutable` (a program found as it will start, absolute or on PATH, with an argument list, its folder and variables; started in the editor's process tree, no shell), `DebugAdapterServer` (only `127.0.0.1`, `::1` or `localhost`, as `debugServer`), `DebugAdapterInlineImplementation` (it runs in the host; its messages are passed through `dap::relay`, 8 MB each, 1,024 waiting, so it looks like any adapter to the debugger), or the manifest's program when there is no factory. Sessions an adapter asks for (`startDebugging` requests) get their adapter from the factory too. The folder must be trusted, as for all debugging.
- **Limits stay limits:** an extension with limits may provide and complete configurations and answer `${command:}`. If one of them changed what starts, the user is asked before it starts, shown the configuration as it will start (one too long to be shown does not start). It hears of sessions only their type, name and request, since substituted variables may hold what it should not see; it adds plain breakpoints in the open folder only (a condition or log message runs code in the program); it may stop sessions only while the user waits for one of its commands; it can't send a session requests (`customRequest`). `debug.startDebugging` runs at once only for an extension with full access while the user waits for it; otherwise the user is asked first, out of the blue in the status bar, as with tasks.
- **Everything they say is untrusted:** configurations are objects of 1 MB at most and are read again by `dap::launch::config`; providers have 10 s in the host and the editor gives a host 30 s; a command for a variable 150 s (it may ask the user); `customRequest` 30 s and 1 MB; an event told to hosts 1 MB; text for the Debug Console 64 KB; 2,000 breakpoints told. A host that runs is told of sessions (`debugStarted`, `debugEnded`, `debugActive`), adapters' own events and the breakpoints; none is started only to be told. The debugger tells them at the end of its update (`cx.defer`), so the debugger and the hosts never update each other in a loop.
- **Built-in adapters first:** a type an extension defines (label, program or runtime) uses the extension's adapter; extensions that are known to need an adapter of ours (Python, Go, Dart, CodeLLDB: `built_in.rs`) keep running none.
- **Left out, and said when asked:** adapters on named pipes (Windows named pipes would need their own reader; few extensions use them), `registerDebugAdapterTrackerFactory` (watching every message of a session from an extension), `DebugConfigurationProviderTriggerKind.Dynamic` configurations in the list of what to start, function breakpoints from extensions, `parentSession` (sessions an extension starts are on their own), and the `debug:` URIs of `asDebugSourceUri` open nothing.
- **Alternatives:** running VS Code's debug views' logic in the host: a second debugger, against "one way through" and the limits. Refusing extension debuggers as before: leaves the user to find each adapter by hand.
- **Tested:** Rust unit tests (manifest, checks, relay, local addresses), the host with a test extension (`host/tests/debugger`: providers, factories of each kind, variables, events, breakpoints, with and without full access), and sessions in the editor's debugger against a stand-in adapter reached as an extension's server and through a relay. Not yet tried with a published extension.
- **Reversible?** Yes: without "Run Programs of Extensions" nothing of it runs; the debugger's own adapters don't depend on it.

## ADR-046 — Terminals an extension writes itself, and tasks it runs itself

- **Decision:** `window.createTerminal({ name, pty })` and `new CustomExecution(callback)` work. A pseudoterminal is a tab of the terminal panel that runs no program: the extension's `onDidWrite` text (with ANSI escapes) is drawn by the same emulator as a shell's, keys typed there go to its `handleInput`, sizes to `open` and `setDimensions`, closing the tab calls `close()`, and `onDidClose(code)` ends it. A task with a `CustomExecution` runs in such a terminal: running it (Run Task, or `tasks.executeTask`) calls the callback, the returned pseudoterminal writes to the task's terminal, and the task ends with the code `onDidClose` gives. It replaces the "left out" of ADR-037 (terminals an extension writes) and of ADR-032 (`CustomExecution`).
- **Any extension may have one, also one with limits.** ADR-037 kept terminals for full access because text sent to a shell starts programs. A pseudoterminal has no shell: nothing in it starts a program, reads a file or reaches the network. What it can do is what the extension could do already: show text (as an output channel or a message does) and read what the user types into it (as `showInputBox` does, password boxes included). The two dangers that are left are handled rather than forbidden:
  - **Passing for the user's shell,** so that the user types a secret or a command into it: its tab always starts with the extension's name (`Name: what it calls it`, `extension_terminals.rs`, `pseudo_label`), renames included, and the window title it sets with an escape sequence is never shown for it. A limited extension brings the panel forward only while the user waits for one of its commands.
  - **Flooding the editor:** see bounds below.
  - The same refusals as for real programs, because it is the same emulator with the same settings (`terminal::config`): no clipboard (OSC 52 off), titles cleaned of control characters and cut at 120 characters, links in output (OSC 8) never opened (the terminal opens no links), questions the output asks (cursor position, colors) answered to the extension only.
  - `sendText` on a pseudoterminal goes straight to its own `handleInput` in the host, as in VS Code: the editor never types for it. A program terminal still needs full access, as does text sent to one.
- **One host reaches only its own terminals.** Each terminal belongs to the host that opened it; every request (write, end, rename, size, show, close, text) is checked against that, so an extension with limits can't write to or close a terminal of one with full access.
- **Bounds on what it writes.** The host sends one piece at a time, at most 16,384 characters (so under 64 KiB of UTF-8), and the next only once the editor took the last; never half of a character. At most 2 million characters wait in the host per terminal; what comes beyond is left out and the terminal says how much. The editor refuses a piece over 64 KiB, a piece sent before the last was answered, and a piece when its queue (32 pieces) is full; it answers at most 2 MiB a second per terminal after a first 4 MiB (`Meter`), so a writer that never stops costs a bounded share of one core. Output is parsed on a thread of the terminal's own, never on the UI thread; the screen is drawn at most once per frame as for shells; scrollback is the user's setting, capped at 100,000 lines. What is typed into one waits for the UI at most 1 MiB; a larger paste is dropped whole, never cut. A size it fixes (`onDidOverrideDimensions`) is clamped to 1000 by 500 cells.
- **Its end:** `onDidClose()` or 0 closes the tab, another code keeps it with "(exit code N)" in its tab; the window's `onDidCloseTerminal` fires as for program terminals, with `exitStatus.reason` Extension (closed by itself or by `dispose`) or User (its tab closed). When its host stops, its pseudoterminals end. `processId` is `undefined`.
- **Tasks it runs itself** are listed and run as other tasks of extensions (ADR-032): problem matchers by name, `isBackground`, `reveal` and groups work as for shell tasks; their terminal is named `Task: source: name` and stays after the end, as a task's does. The user is not asked before one runs, even when the extension asks out of the blue, and nothing is saved before it: it starts no program, and the callback runs in the extension's own host with the access it already has. Folders must still be trusted. `onDidStartTask`, `onDidEndTask` and `onDidEndTaskProcess` (with the exit code) fire; `onDidStartTaskProcess` does not, since there is no process id to give.
- **Left out:** the definition given to the callback is the task's definition as the extension made it, without `${...}` variables put in; `presentationOptions.panel` and `clear` (each run has a fresh terminal, as for the other tasks of extensions); task terminals are not in `window.terminals`; links that extensions add to terminals (`registerTerminalLinkProvider`); terminals in the editor area (`location`); colours of a terminal's tab (`color`, `iconPath`).
- **Alternatives:** keeping pseudoterminals for full access (simpler to explain, but it refuses many harmless extensions: build logs, REPLs written in JavaScript, task runners); asking the user before each one opens (a question for something that is no more powerful than a message box teaches people to click yes).
- **Reversible?** Yes: limited extensions can be refused again in one place (the `Ask::Terminal` arm of `extension_host.rs`).

## ADR-047 — Brackets and quotes close themselves, and only the editor's own are typed over

- **Context:** VS Code closes brackets and quotes as you type, steps over the closing half, deletes an empty pair with one Backspace and wraps a selection. Developers type with that in their fingers; without it, every `(` needs a `)` by hand.
- **Decision:** the rules are pure functions in `text::pairs` (one cursor, one character, no GPUI), so they are tested on their own; the editor applies them at every cursor in one undo step. Each language has its own pairs in `syntax::auto_pairs`: no `'` where it starts a lifetime or a type variable (Rust, OCaml, Haskell...), backticks where they make strings (JavaScript, Go, shells...), only brackets in prose. Plugin languages name theirs in `autoClosingPairs`. Inside a script in HTML, the script's language decides.
- **When a pair closes:** before white space, the end of the text or a closing character (`;:.,=)]}>` and backtick), not before a word, so typing `(` in front of `foo` writes one bracket. A quote never closes right after a letter, a digit, `_`, `\` or the same quote, so `don't` and `\"` stay as typed.
- **Typed over only when the editor wrote it:** the editor remembers the closing characters it wrote (sorted positions, at most 64, moved through every edit; one an edit replaces is forgotten; all of them on undo or when the text changes under it). It forgets one when no cursor is before it on its line. So a `)` the user wrote by hand is never swallowed, which is VS Code's "auto" default; `"always"` and `"never"` are there too.
- **Settings** use VS Code's names and values (`editor.autoClosingBrackets`, `editor.autoClosingQuotes`, `editor.autoSurround`, `editor.autoClosingOvertype`, `editor.autoClosingDelete`), also in `"[language]"` blocks, through the same path as indentation. Unknown values mean the default.
- **Not done:** VS Code also skips closing quotes inside strings and comments, from its grammars; ours does not know that on every keystroke without parsing, and the after-a-word rule covers the common case (apostrophes). Input methods compose without pairs, as in VS Code.
- **Cost:** letters, digits and spaces skip it at once. Other characters look at a handful of characters around each cursor; when none of them pairs, the edit is made the usual way.
- **Reversible?** Yes: the five settings turn each part off.

## ADR-048 — Knurl Agent loads its own sessions again (`session/load`)

- **Context:** the editor brings back the chat of a part of a shared task (ADR-033) with `session/load` when the agent's handshake says `loadSession`. Knurl Agent said it could not, although its session log already holds everything the model is sent ("model-visible means logged"), which `--resume` uses in the terminal.
- **Decision:** `knurl-agent acp` says `loadSession: true`. A session's id is its log's file name without `.jsonl` (`YYYYMMDD-HHMMSS-<pid>-<n>`), so the id the editor keeps finds the same log after a restart. `session/load` reads that log back, makes the agent from it (the next message goes on with the whole conversation, or its last summary and what came after, exactly as before the restart), replays it to the client as `session/update` notifications (the user's messages, the answers, each tool call with its result, failures, summaries, then the usage), and only then answers. No second log is begun; the turns that follow are appended to the same one.
- **Untrusted id, own folder only:** an id is 1 to 64 ASCII letters, digits, `-` and `_`, never a Windows device name (`NUL`, `COM1`...), and is checked before any path is made from it (`agent::session::is_session_id`, `log_path`). The log is looked for only in the agent's sessions folder in the user's local data folder, and must be a file of its own, not a link. `cwd` must be absolute, as for `session/new`. New logs keep the session's folder (an optional field of the first event, so older logs still load and the format stays version 2); a session that kept it loads in that folder only.
- **Bounded:** a log of more than 128 MB is not read back (also by `--resume`); a replay is at most 2,000 updates and 8 MB of text, each tool result or error at most 32 KB. Past that, the oldest part is left out, starting at one of the user's messages where it can, and a note at the top says so; the model still has it.
- **Damage is reported, not guessed at:** a last line cut short by a crash is removed as for `--resume`; a broken line with more after it makes the load fail with the line's number, and nothing in the file is changed. A tool call left without a result is shown as interrupted and is never run again. Unknown ids, other folders and too large logs get a JSON-RPC error with a plain message; the editor then begins a new conversation and says why.
- **One agent per log:** loading a session that is open in the same connection closes the open one first (refused while it works). Two editor windows loading the same session at once, each with its own `knurl-agent`, are not prevented yet; their turns would be appended to the same log.
- **Nothing new is stored:** the log already existed and holds no keys (they come from the environment or the credential store); it gains only the folder's path.
- **Reversible?** Yes: `loadSession: false` again and the editor opens new conversations as before; the logs are unchanged.
