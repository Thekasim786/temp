# Knurl — Architecture

**Status:** Proposed, awaiting approval. This is the entry point; the detailed designs are in the linked documents, and each decision has a record in [ARCHITECTURAL_DECISIONS.md](ARCHITECTURAL_DECISIONS.md).

## What we are building

A native Rust code editor with three parts that work together but stand alone:

1. **The IDE:** a GPU-rendered editor and workbench with LSP-based language intelligence. Its headline is predictable, visible resource usage.
2. **The agent platform:** a UI-independent Rust agent runtime, which can be used from the IDE, a terminal CLI, or another editor through ACP.
3. **The compatibility layer:** selective VS Code extension support through Open VSX, loaded only when needed.

## Where we can win (and where we can't)

Zed already is a fast Rust + GPUI editor with agents and ACP. "Fast Rust editor with AI" alone is **not** a differentiator. Ours must come from:

| Differentiator | Why it's real |
|---|---|
| Resource manager | No mainstream editor shows and limits every child process (LSP, extension host, agents) with per-process limits and idle shutdown |
| VS Code extension compatibility | Zed has none. Level 1 (themes, icons, snippets, grammars) is cheap and covers a lot |
| Multi-agent with worktrees + review | Most tools are single-agent or experimental here |
| Provider independence + local models | First-class, not an afterthought |
| Permissive license | Zed is GPL/AGPL; our agent harness can be embedded anywhere |

Where we **can't** win soon: extension breadth (VS Code), polish and collaboration (Zed), debugging depth (JetBrains).

## System overview

```
┌──────────────────────────────── Knurl process (Rust) ─────────────────────────────────┐
│  UI thread (GPUI)                                                                          │
│   workbench ─ panes, panels, palette, explorer, search, terminal view, agent panels        │
│   editor    ─ view + element + display map + IME                                           │
│   ui        ─ widgets, themes                                                              │
│                                    ▲ entities / events                                     │
│  Background executor (Tokio-style tasks, no UI)                                            │
│   text ─ syntax ─ project (fs, watcher, search, git, settings) ─ lsp client                │
│   agent runtime ─ providers ─ context engine ─ policy ─ orchestrator                       │
│   plugins (Wasmtime, in-process, capability-limited)                                       │
│   resources: Supervisor ─────────────┐                                                     │
└──────────────────────────────────────┼─────────────────────────────────────────────────────┘
          every child process is spawned, contained, measured and limited here
        ┌──────────────┬───────────────┼─────────────────┬───────────────────┬──────────────┐
   language servers  PTY shells   extension host      agent tool commands   external agents
   (rust-analyzer,                (Node, on demand,   (sandboxed:            via ACP
    tsgo, ...)                     via bridge)         Restricted tier)     (Claude Code, Codex)
                                       │
                               system webview (Level 3 extensions only, on demand)
```

**Key properties:**
- **Single UI process.** No renderer/host split for our own code. Isolation happens at the child-process level, where the heavy and untrusted work runs.
- **Nothing heavy starts at launch.** Language servers, the extension host, the webview and agents all start on first use and stop when idle.
- **One spawning path.** Only the Supervisor creates processes, so everything is visible in the resource panel.

## Final recommendation (Part 20)

**1. UI framework.** GPUI 0.3.0, pinned exactly, used only in `ui`, `editor` and `workbench`.
- *Rejected:*
  - Iced: weaker text and editor performance track record.
  - Slint: declarative DSL, poor fit for a code editor, licensing nuances.
  - egui: immediate mode, high idle cost, poor text-editing fit.
  - Floem: small community since Lapce slowed.
  - Makepad: niche.
  - Tauri: a webview UI, against the principles.
- See [UI_FRAMEWORK_COMPARISON.md](UI_FRAMEWORK_COMPARISON.md).

**2. Editor engine.** Our own engine, with GPUI-free storage and logic:
- ropey for storage, plus our own change sets, multi-selection, undo tree and display map (fold, inlay, wrap).
- Tree-sitter for syntax.
- *Rejected:* piece table (no advantage in Rust), Zed's buffer (GPL), Xi-rope (dead), reusing helix-core wholesale (coupled).
- See [EDITOR_ENGINE_RESEARCH.md](EDITOR_ENGINE_RESEARCH.md).

**3. Cross-platform architecture.** One codebase, with platform code in only three places:
- GPUI (windowing and rendering)
- `resources` (Job Objects, cgroups, process groups)
- `sandbox` (restricted token, Landlock/seccomp, Seatbelt)

Every other crate is portable Rust. CI builds and tests Windows, Linux and macOS on every PR, and services sit behind traits so remote development is possible later.
- See [SYSTEM_SERVICES_DESIGN.md](SYSTEM_SERVICES_DESIGN.md) and [RESOURCE_MANAGER_DESIGN.md](RESOURCE_MANAGER_DESIGN.md).

**4. VS Code extension host.** In three levels:
- **Level 1:** declarative contributions (themes, icons, snippets, grammars, language configs), loaded natively with **no Node**.
- **Level 2:** Microsoft's own extension host (MIT), run in Node only when needed, with a thin bridge translating its internal RPC into our stable JSON-RPC. It runs under the Supervisor with a memory limit.
- **Level 3:** web pages in the system's web view, on demand: on Windows since 2026-12-24 (ADR-041), elsewhere later.

Extensions come from Open VSX only.
- *Rejected:* reimplementing the `vscode` API (too large), speaking VS Code's internal protocol directly from Rust (unstable), the Microsoft Marketplace (forbidden by its terms).
- See [EXTENSION_COMPATIBILITY.md](EXTENSION_COMPATIBILITY.md).

**5. VS Code APIs to implement first.** After Level 1, in this order:
1. `commands`, messages, quick pick and input box
2. `workspace`: documents, `fs`, configuration, file watchers
3. `languages` providers, plus `vscode-languageclient` support
4. Status bar, output channels, tree views
5. `SecretStorage` and the state stores
6. Tasks and terminals

Validate this order against the top 20 Open VSX extensions by downloads. The first proof is a bridge spike that runs one simple extension, then EditorConfig.

**6. Native plugin architecture.** Wasm components in Wasmtime, in-process:
- A versioned, capability-based WIT API, with fuel or epoch limits and memory limits.
- v1 scope: languages, themes, formatters, commands, status items and agent tools.
- Heavy integrations use LSP or MCP out of process instead.
- *Rejected:* dynamic libraries (unsafe, no ABI), Lua, embedded JS.
- See [PLUGIN_ARCHITECTURE.md](PLUGIN_ARCHITECTURE.md).

**7. Should the AI harness be entirely Rust?** **Yes, the core.**
- Runtime, sessions, context engine, tools, policy, sandbox and providers are Rust crates with no UI dependency.
- The exceptions are external processes we *talk to*, not code we embed: MCP servers and ACP agents, in any language.
- See [AI_HARNESS_DESIGN.md](AI_HARNESS_DESIGN.md).

**8. Build our own agent runtime or reuse?** **Build the runtime; reuse the protocols and the agents.**
- Our own runtime gives provider independence, our security model and multi-agent support.
- Standard protocols: ACP and MCP (`rmcp`).
- Existing agents (Claude Code via its ACP adapter with an API key, Codex via app-server/ACP, Gemini CLI) run as **guests** under our Supervisor and sandbox.
- *Rejected:*
  - Wrapping one vendor's agent as the core: lock-in.
  - Rust LLM frameworks such as `rig`: API churn, lowest-common-denominator design.
  - Using consumer subscriptions through unofficial APIs: against provider terms.

**9. Multiple concurrent agents.**
- Orchestrator, workers and reviewer roles, coordinated by a SQLite task board with declared `owned_paths`.
- One git worktree and branch per write-capable agent.
- Results merge onto an integration branch after review; you approve the final merge.
- Concurrency is capped by the Resource Manager and a token/cost budget.
- **Ship single agent + reviewer first.** Multi-agent stays behind a flag until evals show a benefit.
- See [MULTI_AGENT_ARCHITECTURE.md](MULTI_AGENT_ARCHITECTURE.md).

**10. Safe terminal commands.** Defense in depth:
1. **Restricted** OS sandbox by default: writes only inside the worktree, no network unless granted, secrets directories denied.
2. A policy engine over **parsed argv**: allow / ask / deny rules; shell metacharacters and unparseable commands fall back to "ask".
3. Approval UI showing the exact command, working directory and sandbox tier.
4. Everything recorded in the session log, with git checkpoints for rollback.
5. **Isolated** tier (container or VM) for untrusted repositories.

See [AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md) and [SECURITY_MODEL.md](SECURITY_MODEL.md).

**11. Repository context indexing.** v1 has no embeddings. It uses:
- ripgrep-crate search
- an incremental tree-sitter tags/symbol index (SQLite)
- a PageRank-ranked repo map
- LSP definitions and references on demand
- git history and recency signals

The agent retrieves context through tools (agentic search), and the context inspector shows exactly what was sent. Embeddings come later, optional and local-first.
- *Rejected for v1:* an always-on embedding index (resource cost, unclear gain).

**12. Resource Manager.**
- The Supervisor spawns every child process into an OS container: Job Object on Windows, cgroup v2 on Linux, process group on macOS.
- It samples private memory and CPU, and enforces per-category budgets (LSP, extensions, agents, terminals).
- It applies idle policies (shut down idle LSPs, stop the extension host when no extension needs it).
- The resource panel shows everything with kill and restart controls.

See [RESOURCE_MANAGER_DESIGN.md](RESOURCE_MANAGER_DESIGN.md).

**13. Rust workspace structure.** About 15 crates:
- `app`, `workbench`, `editor`, `ui`
- `text`, `syntax`, `project`, `lsp`, `resources`, `sandbox`
- `agent`, `agent-providers`, `acp`, `agent-cli` (the ACP server is `knurl-agent acp`)
- `run-helper` (`knurl-run`, the steps of Run Code in one terminal)
- `plugins` and `plugin-host` (`knurl-plugin`, which runs a plugin's command)
- `vscode-compat`, `bench`
- a `vscode-host/` TypeScript package

CI enforces that GPUI never leaks below the UI layer. See [REPOSITORY_ARCHITECTURE.md](REPOSITORY_ARCHITECTURE.md).

**14. What to build first.**
1. Commit the current code.
2. Fix the build.
3. Fix the data-safety gaps: encodings, atomic save, external-change detection.
4. Split into the workspace crates.
5. Set up CI on 3 OSes and the first benchmarks.

Then the editing engine and workbench (Phases 2–3), then LSP (Phase 4) leading to a **first public preview without AI**. **Priority: a complete native IDE first** (Phases 1–5). AI comes next; VS Code compatibility is low priority and comes last. See [ROADMAP.md](ROADMAP.md).

**15. Five biggest architectural risks.**

| # | Risk | Mitigation |
|---|---|---|
| 1 | **Scope vs. team size.** This is years of work. Spreading thin produces many unusable half-features | Strict phases, each ending in something usable; an AI-free preview first; recruit contributors around the independent agent runtime |
| 2 | **VS Code compatibility rests on an unstable internal protocol** (monthly changes), and popular extensions need webviews (WebView2 is Chromium on Windows) | Level 1 first; bridge spike before committing; pin Code-OSS versions; native alternatives for the top extensions; webviews on demand only |
| 3 | **GPUI is pre-1.0 and Zed-driven** | Pin versions; GPUI in 3 crates only; editor logic in GPUI-free crates; budget time for upgrades |
| 4 | **Windows sandboxing is hard and least mature**, and Windows is the main target (your company laptop) | Early prototype in Phase 6; Isolated (container/VM) tier as fallback; approval-based mode until the sandbox is proven |
| 5 | **Differentiation vs. Zed.** If ours is just "another Rust editor", nobody switches | Lead with what Zed lacks: resource manager, VS Code Level 1–2, provider-neutral multi-agent, permissive license; measure and publish resource numbers honestly |

## Rejected overall approaches

| Approach | Why rejected |
|---|---|
| Fork VS Code (Code-OSS) and optimize | Keeps Electron/Chromium, the root cause of the resource usage; a fork that big can't be maintained by a small team |
| Fork Zed | GPL/AGPL; a very large codebase moving fast; we'd inherit its priorities |
| Fork Lapce | Development has slowed; Floem UI; we'd still rewrite most of it |
| Tauri + web UI + Rust backend | Still a webview UI; doesn't meet the "Rust owns the UI" principle |
| Terminal-first editor (like Helix) | Doesn't serve VS Code users; extension and UI limits |

## Unknowns that need prototypes before commitments

1. VS Code bridge: how much workbench-side state must be replicated before a real extension activates.
2. Node extension-host baseline memory with ~5 typical extensions.
3. Windows Restricted sandbox: can an agent build a real project (cargo, npm) inside it?
4. GPUI + child webview focus and keyboard handling on all 3 OSes (solved on Windows: ADR-041).
5. Real-world memory and latency budgets on the low-end machine (see [PERFORMANCE_BENCHMARK_PLAN.md](PERFORMANCE_BENCHMARK_PLAN.md)). **No numbers are claimed until measured.**

## Document index

| Document | Covers |
|---|---|
| [PROJECT_AUDIT.md](PROJECT_AUDIT.md) | State of the current code, including the broken build |
| [UI_FRAMEWORK_COMPARISON.md](UI_FRAMEWORK_COMPARISON.md) | GPUI vs alternatives |
| [EDITOR_ENGINE_RESEARCH.md](EDITOR_ENGINE_RESEARCH.md) | Buffer, selections, display map, large files |
| [LANGUAGE_SERVICES_DESIGN.md](LANGUAGE_SERVICES_DESIGN.md) | LSP client and server lifecycle |
| [EXTENSION_COMPATIBILITY.md](EXTENSION_COMPATIBILITY.md) | VS Code extension levels and bridge |
| [PLUGIN_ARCHITECTURE.md](PLUGIN_ARCHITECTURE.md) | Wasm plugins |
| [AI_HARNESS_DESIGN.md](AI_HARNESS_DESIGN.md) | Agent runtime, providers, context |
| [AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md) | Sandboxing, policies, prompt injection |
| [MULTI_AGENT_ARCHITECTURE.md](MULTI_AGENT_ARCHITECTURE.md) | Orchestration and worktrees |
| [RESOURCE_MANAGER_DESIGN.md](RESOURCE_MANAGER_DESIGN.md) | Supervisor and limits |
| [SYSTEM_SERVICES_DESIGN.md](SYSTEM_SERVICES_DESIGN.md) | Fs, search, git, terminal, remote |
| [SECURITY_MODEL.md](SECURITY_MODEL.md) | Threat model, trust, credentials, privacy |
| [PERFORMANCE_BENCHMARK_PLAN.md](PERFORMANCE_BENCHMARK_PLAN.md) | What we measure and how |
| [REPOSITORY_ARCHITECTURE.md](REPOSITORY_ARCHITECTURE.md) | Crates and dependency rules |
| [OPEN_SOURCE_STRATEGY.md](OPEN_SOURCE_STRATEGY.md) | License, contribution, CI, releases |
| [ROADMAP.md](ROADMAP.md) | Phases, requested features, honest effort |
| [AGENT_RUNTIME_STUDY.md](AGENT_RUNTIME_STUDY.md) | Source study of OpenCode and DeepSeek Harness, and what we adopt |
| [PRIOR_ART.md](PRIOR_ART.md) | What we borrow from VS Code, Zed, Lapce, Helix, Codex CLI, OpenCode, and the license rules |
| [ARCHITECTURAL_DECISIONS.md](ARCHITECTURAL_DECISIONS.md) | ADR-001 … ADR-021 |
