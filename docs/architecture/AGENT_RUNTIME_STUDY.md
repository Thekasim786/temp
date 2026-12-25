# Agent Runtime Study: OpenCode and DeepSeek Harness

*Studied 2026-12-16 from source: OpenCode at commit `b38527ec` (2026-12-15) and DeepSeek Harness at `5cbf6b8d` (2026-12-14, release line 0.3.0-rc). We read their design docs, specs and package READMEs; we did not run either one.*

Purpose: learn from the two strongest open-source harnesses before we write our own runtime (Phase 6). This feeds [AI_HARNESS_DESIGN.md](AI_HARNESS_DESIGN.md) and [ADR-021](ARCHITECTURAL_DECISIONS.md).

> **Rule: these are references for inspiration, not code to copy.** We write our own runtime. We take *ideas* that are good, write down where each project falls short, and design ours to do better. No code is copied or ported from either project, and we don't depend on their packages.

## Licenses (verified in the repositories)

| | License | Third-party code inside |
|---|---|---|
| OpenCode (`sst/opencode`, now maintained under `anomalyco`) | MIT, "Copyright (c) 2025 opencode" | Normal npm and cargo dependencies |
| DeepSeek Harness (`deepseek-ai/deepseek-harness`) | MIT, "Copyright (c) 2026 DeepSeek" | `vendor/`: 13 vendored packages (Cordis framework and others), all MIT. `native/system`: BSD-3-Clause |

Both licenses would allow copying with attribution, but **we have chosen not to copy**: we build our own, so the licenses only matter as a safety margin for ideas.

## What each one is

**OpenCode:** a TypeScript (Effect-TS) agent with a client/server split. A local HTTP server plus an event stream is the core; the terminal UI, desktop app and SDK are clients. Its v2 specs (`specs/v2/`) are precise contracts for sessions, tools, providers and events. **It now includes a Rust provider SDK, `opencode-ai`** (`packages/ai-rs`, MIT, v0.1.1):
- 38 providers, including Anthropic, OpenAI, Google, **OpenRouter, DeepSeek**, Bedrock, Azure, Mistral, Groq, xAI, any **OpenAI-compatible** endpoint and an Anthropic-compatible one
- streaming, tool loops, prompt caching, provider-side compaction, and WebSocket mode
- dependencies: reqwest, rustls, tokio, serde

**DeepSeek Harness (`dsh`):** a TypeScript monorepo of about 57 packages built on the **Cordis** plugin framework, where *everything is a plugin*: the model adapter, tool registry, session log and even the agent loop. It ships local sandboxes for Linux, macOS and **Windows**, compaction strategies, subagents, agent teams, MCP, ACP, LSP, PTY terminals and an Electron desktop app.

---

## Take from DeepSeek Harness

1. **"Model-visible means logged."** Every model request must be rebuildable from the durable session log. Anything the model sees (system prompt changes, injected context, tool results) is a session event first. This makes resume, fork, replay, debugging and our context inspector exact rather than approximate. **Adopt as a law.**
2. **Turns and steps.** A *step* is one model request plus the tools it calls; a *turn* is the steps until nothing more is owed. Durable events: `turn/start`, `step/start`, `user/message`, `assistant/message`, `assistant/attempt` (failed or retried tries), `tool/call`, `tool/result`, `step/end`, `turn/end`. Live-only events stream text chunks to the UI.
3. **The tool execution pipeline** (`docs/tool-execution-pipeline.md`):
   - log `tool/call` *before* executing anything;
   - pre-execute hooks (permission, sandbox);
   - *monotonic guards* (they can only deny, never widen access);
   - approval prompt, where "no answer" means deny;
   - execute, wrapped with timeout and metrics; filesystem write-intent checks (read-before-edit);
   - post-execute hooks (accept, block, replace, add context);
   - finalize and log `tool/result`.

   **Adopt this shape** as a Rust trait chain.
4. **Concurrent tools, ordered results.** Tool calls run in a bounded pool, but results are committed in the order the model asked for them.
5. **Capability seams.** The filesystem, subprocess, shell, sandbox and model are each a swappable service. Because filesystem and subprocess share one "execution world", pointing them at a remote sandbox moves Bash, terminals and LSP with them. This matches our `Fs` trait and remote plan; extend it to subprocess and shell.
6. **Sandbox design** (`packages/sandbox/*`):
   - **Fail closed:** if no sandbox is usable, the command fails (`SANDBOX_UNAVAILABLE`); it never silently runs unconfined.
   - Every run reports **full or partial** enforcement, so a broken sandbox is distinguishable from a policy denial.
   - **One policy** (`read-only` by default, or `workspace-write`) governs bash, file tools and terminals together.
   - **Windows backend:** a write-restricted token, a capability-SID allow ACE per granted root, a deny on deleting through the parent directory, and a Low integrity label, so one granted root can't reach another. Documented limits: it restricts writes only (not reads or network), and hard links can alias files.

   This seemed to confirm our planned Windows approach (ADR-013); our own prototype later showed that it is not enough (see [AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md)). We write our own, and go further: see "Where they fall short" below.
7. **Compaction as several strategies:**
   - a pressure check before each step;
   - overflow recovery when the provider reports overflow;
   - **pruning old tool results before summarizing;**
   - offloading images.
8. **Session storage:** append-only JSONL, with versioned file generations and one migration per version step; committed files are never rewritten.

**Leave:**
- The Cordis meta-framework: dynamic plugin trees, YAML patch layers and "waterfall" hooks everywhere. It's powerful but very heavy, and its own docs are dense. In Rust we get most of the value from static traits and a small, ordered hook chain.
- The Electron desktop app.

## Take from OpenCode

1. **Inbox admission, steer versus queue** (`specs/v2/session.md`). A prompt becomes a durable inbox item before any execution.
   - **Steer** (the default): delivered at the next safe step boundary, so you can redirect a running agent.
   - **Queue:** waits until the agent is idle.

   **This is exactly the UX the right-hand AI panel needs:** type while the agent works.
2. **Crash safety:**
   - A *write-ahead execution claim* marks a session as running; on restart, claimed sessions resume.
   - Tool calls left "running" by a dead process are marked failed and **never replayed**, so side effects are not repeated.
3. **Narrow, visible retries.**
   - Retry only: rate limits, provider-internal errors, transport failures, and incomplete streams.
   - Budget: the first request plus at most 4 retries, with jittered exponential backoff that honours the provider's retry-after.
   - Retries don't count against the agent's step budget.
   - A content-filter stop is final, not retried.
4. **Instructions as content-hashed deltas.** AGENTS.md, skills and MCP guidance are hashed. A change is appended as a chronological system message instead of rewriting the system prompt, which **keeps the prompt cache warm**. Adopt.
5. **Compaction:**
   - Before each step, estimate the full request against the model's context window minus output headroom.
   - When over budget, store a structured rolling summary plus recent context. The full transcript stays durable.
   - Allow at most one overflow-triggered compaction per step.
6. **Tool contract** (`specs/v2/tools.md`):
   - **Shape:** one tool type with an input schema, an optional machine `output`, model-facing `content` and small UI `metadata`. Every call carries durable IDs (session, agent, assistant message, call).
   - **Registration:** registrations are scoped; the latest wins, and closing one reveals the previous.
   - **Output bounding:** oversized output keeps the head and tail with an omission marker, and the full text goes to managed storage.
   - **Errors and cancellation:** invalid input never executes, interruption is not a tool result, and one rejected call never fails another.
   - **Prompt cache:** on the final allowed step, tool definitions stay in the request with `toolChoice: none`, so the cached prompt prefix survives.
7. **Permissions:** a tool *formulates* a permission request (action, resources, patterns to save for "always allow"); a separate permission service *decides*. Clean separation; adopt.
8. **Agents as presets:** build (full access), plan (read-only) and custom agents defined in config, each with its own model, prompt, tools and permissions.

**Leave:** the Effect-TS abstraction layer, and the TypeScript and Bun runtime.

---

## Where they fall short, and how we do better

| Problem | Seen in | What we do instead |
|---|---|---|
| **Heavy runtime.** Node/Bun plus TypeScript, and DeepSeek Harness's desktop app is Electron: the same resource cost we are escaping | Both | Native Rust in one process. The agent runtime is a library inside the editor, with no separate Node server |
| **Framework complexity.** DeepSeek Harness has about 57 packages, the Cordis meta-framework, YAML patch layers, and "waterfall" hooks that each must call `next()` (easy to break ordering silently). OpenCode wraps everything in Effect-TS | Both | About 4 agent crates; plain Rust traits; one explicit, ordered hook list per pipeline stage, where order is visible in code and checked by tests |
| **Sandbox gaps.** DeepSeek Harness's Windows sandbox restricts **writes only**; reads and network are not confined, and hard links can alias files. We found **no OS-level sandbox in OpenCode's core package**: it relies on permission prompts | Both | A sandbox on by default on all three OSes, confining **reads and network as well as writes** (on Windows, add an AppContainer token for read and network isolation). Plus a container or VM tier for untrusted repos |
| **No resource control.** Neither shows or limits what agents and their commands consume | Both | Every agent, tool process and MCP server runs under our Supervisor, with memory and CPU shown in the resource panel, limits, and kill and restart controls |
| **Cost blind spots.** Little up-front budgeting | Both | Token and cost budgets per session and per agent, enforced *before* a request is sent; a live cost meter in the panel |
| **No exactly-once guarantee after a crash.** OpenCode documents this honestly; interrupted side effects may or may not have happened | Both | Git checkpoints before each write step: after a crash we show what changed on disk and let you roll back, instead of guessing |
| **Editor integration is bolted on.** The agent talks to the editor through an API or protocol | Both | First-class integration: LSP diagnostics after each edit, diffs reviewed in our native editor, a git worktree per agent, and a context inspector showing exactly what the model saw |
| **Provider breadth versus depth.** Lowest-common-denominator SDKs flatten provider features | OpenCode's SDK | Our own provider layer: native adapters for the protocols that matter (Anthropic Messages, OpenAI Responses, Gemini, OpenAI-compatible), which covers OpenRouter, DeepSeek, Ollama and custom endpoints, and keeps each provider's caching and reasoning features |
| **Deprecated hooks and API churn** (DeepSeek Harness marks core hooks deprecated a few months after release) | DeepSeek Harness | A small, versioned plugin API (ADR-007); internal hooks are not a public API until they are stable |

## Decisions this study changes

1. **Provider layer: our own (ADR-021).** We write it ourselves. OpenCode's Rust SDK is a reference for how to structure protocols versus providers, not a dependency. Initial adapters: Anthropic Messages, OpenAI Responses, Gemini, and OpenAI-compatible (which covers OpenRouter, DeepSeek, Ollama, LM Studio and custom base URLs).
2. **Session log (AI_HARNESS_DESIGN):** adopt the *ideas* of "model-visible means logged", turn and step events, write-ahead execution claims, orphan tool-call reconciliation, and append-only versioned storage.
3. **Tool pipeline:** our own ordered chain: log the call, policy, monotonic guards, approval, sandboxed execution, post-checks, bounded result, log the result.
4. **Windows sandbox (ADR-013):** the write-restricted-token approach was prototyped and dropped: deletes get through and Node breaks. A separate account confines reads and the network as well.
5. **Right-panel UX (Phase 7):** steer and queue input, live streaming, a durable timeline, and cost and resource meters.
