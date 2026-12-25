# AI Harness Design

## Decisions

1. **The harness is a set of Rust crates with no UI dependency.** The IDE is one client among several (CLI, other editors, third-party tools).
2. **We build our own agent runtime** (the loop, context management, tools, permissions, persistence). This is the core of the product and the main differentiator; outsourcing it means outsourcing the product.
3. **We reuse protocols, not frameworks:** MCP for tools (official Rust SDK `rmcp`), **ACP (Agent Client Protocol)** for connecting agents to editors, and each provider's native HTTP API.
4. **External agents (Claude Code, Codex, Gemini CLI, OpenCode) plug in as alternative backends** through ACP or their own server protocols, with their own authentication. We never handle subscription credentials.

## Prior art studied

| System | What we take from it |
|---|---|
| Claude Code | Agentic search (glob/grep/read) instead of a vector index; the team reportedly started with RAG and switched because agentic search worked better ([summary](https://smartscope.blog/en/ai-development/practices/rag-debate-agentic-search-code-exploration/)) (**Reported**). Permission modes, hooks, sub-agents, opt-in OS sandbox ([arXiv study of 11 agents](https://arxiv.org/pdf/2609.00006)) |
| OpenAI Codex | Policy-first sandbox enforced per OS. **App Server**: a long-lived process speaking bidirectional JSON-RPC over stdio, where the server can request approvals from the client and streams events ([OpenAI](https://openai.com/index/unlocking-the-codex-harness/)). The same harness backs CLI, IDE extensions and third-party integrations: proof that harness independence works |
| Aider | **Repo map**: tree-sitter symbol extraction + personalized PageRank over a definition/reference graph, trimmed to a token budget ([summary](https://ayushjj.github.io/knowledge-graph/insight/agentic-search-beats-rag-for-live-codebases)) (**Reported**) |
| Zed | ACP as the editor-agent boundary; Claude Code, Codex and Gemini CLI connect through it ([ACP overview](https://rywalker.com/research/zed-agent-client-protocol)) (**Reported**) |
| Cursor | Embeddings index (tree-sitter chunks, cloud vector store). Shows the alternative path and its cost: indexing infrastructure and staleness |

## Crate layout

```
crates/agent/            agent runtime (no UI, no GPUI)
  session/               event log, state machine, persistence, resume
  context/               context assembly, compaction, repo map, retrieval
  tools/                 tool registry + built-in tools (fs, search, code intel, terminal, git)
  policy/                permissions, approvals, audit log  (see AGENT_SECURITY_DESIGN.md)
  orchestrator/          multi-agent task board, worktrees (see MULTI_AGENT_ARCHITECTURE.md)
crates/agent-providers/  model provider abstraction + implementations
crates/sandbox/          OS sandbox launchers (shared with VS Code host and plugins)
crates/agent-cli/        terminal front end (binary)
crates/agent-acp/        ACP server (lets any ACP editor use our agent) and ACP client (lets our IDE host external agents)
```

The IDE talks to the harness through an **event stream + command API**, exactly what a remote client would use. If the IDE can do it, so can a CLI or another editor.

## Runtime model

### Sessions are event-sourced

Every session is an append-only log of typed events, persisted to SQLite (one database per workspace):

```
UserMessage · PlanProposed · PlanApproved · ModelRequest{provider, model, tokens_in}
ModelDelta (streamed, not persisted individually) · ModelResponse{tokens_out, cost}
ToolCallRequested{tool, args} · ApprovalRequested · ApprovalGranted/Denied
ToolCallStarted · ToolOutput(chunk) · ToolCallFinished{status}
FileChanged{path, transaction_id} · Checkpoint{git_tree_id}
Compacted{summary, replaced_range} · Error · Cancelled · Completed{summary}
```

From the log we get: **UI rendering** (the activity timeline is a view of the log), **resume after crash or restart** (replay to rebuild state), **audit** (who did what, when, with which permission), and **cost accounting**.

### The loop

```
loop {
    if cancelled { emit Cancelled; break }
    let request = context.assemble(session, budget)        // NOT "send everything"
    let response = provider.stream(request)                // emits deltas to subscribers
    match response.stop_reason {
        ToolUse(calls) => for call in calls (parallel where tools are independent) {
            policy.check(call) -> Allow | Ask(user) | Deny
            result = tools.run(call, cancel_token, timeout)
            session.append(result, truncated + stored in full on disk)
        }
        EndTurn  => if mode needs verification: run verify step; else Completed
        MaxTokens / ContextFull => context.compact(); continue
        Error(e) => retry with backoff (transient) or fallback provider or fail
    }
}
```

### Context management (why we don't resend the whole conversation)

Every LLM API is stateless per request (OpenAI's server-side conversation state is the exception), so *something* is sent each turn. The engineering question is what. Each request is assembled from:

1. **Stable prefix** (cached): system prompt, tool schemas, project rules file. Marked cacheable so providers with prompt caching (Anthropic, OpenAI, Gemini) bill it at a fraction of the cost and return it faster.
2. **Task state:** the goal, the approved plan, a checklist of done/remaining steps (maintained by the runtime, not re-derived by the model).
3. **Working set:** the files and symbols currently relevant, refreshed from disk (not stale copies from 40 turns ago).
4. **Recent turns** verbatim.
5. **Older turns compacted** into a summary when the budget is exceeded. Tool outputs are truncated in context with a handle (`output stored as result #17, 12,400 lines; use read_tool_output to page`).

### Checkpoints

Before each batch of file modifications, snapshot the working tree as a git tree object in a private ref (no commit on the user's branch). "Rewind to step 12" restores files exactly. This is cheap, works for any language, and is how per-step undo of agent work is possible.

### Cancellation, timeouts, retries

- One `CancellationToken` per session, propagated into provider streams and tool processes (process trees are killed via the Resource Manager's supervisor).
- Each tool has a default timeout; long-running processes (dev servers) are a separate tool kind with start/read/stop.
- Provider errors: retry transient (429, 5xx, network) with backoff honoring `retry-after`; never retry after a tool has partially run without re-checking state.

## Modes

Modes are **policy presets + prompt variants**, not separate code paths:

| Mode | Tools allowed | Approval |
|---|---|---|
| Ask | Read-only: read, search, code intel, git read | None needed |
| Plan | Read-only + `propose_plan` | Plan must be approved to continue in Agent mode |
| Agent | + edit/write files, run commands in the allowlist | Ask for anything outside policy |
| Autonomous | Same tools, broader allowlist, runs until done or budget exhausted | Only restricted actions (network, outside-workspace writes, deletes, git push) |
| Review | Read-only + diff tools; optional "prepare fixes" runs in a separate worktree | None for review; Agent-mode rules for fixes |

## Tools

All tools have a JSON schema, a permission class and a timeout. Built-in tools are Rust functions; MCP servers and Wasm plugins can add more.

| Group | Tools | Permission class |
|---|---|---|
| Filesystem | `read_file`, `list_dir`, `glob`, `file_info`, `write_file`, `edit_file` (exact-match replace), `create_dir`, `rename`, `delete` | read / write / **destructive** |
| Search | `grep` (ripgrep crates), `find_symbol` (tree-sitter index), `repo_map` | read |
| Code intel | `definition`, `references`, `diagnostics`, `hover`, `document_symbols` (via the `lsp` crate) | read |
| Terminal | `run` (argv, cwd, env, timeout), `start_process` / `read_output` / `stop_process` | **execute** |
| Git | `status`, `diff`, `log`, `show`; `branch`, `commit` (approval); `revert` (approval) | read / write |
| Project | `dependencies` (Cargo.toml, package.json, go.mod, …), `entry_points`, `read_config` | read |
| Meta | `propose_plan`, `ask_user`, `update_task`, `read_tool_output`, `spawn_subagent` | — |
| External | MCP servers (per-server permissions), plugin tools | declared per tool |

The terminal group so far is one tool, `run_command` (argv and a time limit, no environment and no other folder). It exists only where the command sandbox is ready ([AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md)); there is no way to run a command outside of it. Every call asks, "for this session" covers the exact same arguments only, and a command too long to be shown whole is refused before anyone is asked.

Edits go through the editor's text engine as transactions with `origin = agent:<id>`, so open buffers update live and the user can undo agent edits.

## Providers

### Abstraction with capability discovery

```rust
trait Provider {
    fn id(&self) -> &str;
    async fn models(&self) -> Result<Vec<ModelInfo>>;          // capabilities per model
    async fn stream(&self, req: ChatRequest) -> Result<EventStream>;
}
struct ModelInfo {
    id, context_window, max_output,
    tools: ToolSupport { native, parallel_calls, strict_schema },
    vision, reasoning: Option<ReasoningKind>, prompt_caching: CacheKind,
    structured_output: bool, pricing: Option<Pricing>,
}
```

Capabilities come from a **bundled, updatable registry** plus provider `/models` endpoints where available. Unknown models fall back to conservative assumptions (no parallel tools, text-only). The runtime adapts: no native tool calling → a structured-output fallback; small context → earlier compaction.

### Implementations

| Provider | Protocol |
|---|---|
| Anthropic | Messages API (native: tool use, prompt caching, extended thinking) |
| OpenAI | Responses API |
| Google Gemini | Gemini API |
| OpenAI-compatible | Chat Completions: **covers Qwen, DeepSeek, OpenRouter, Ollama, LM Studio, vLLM, llama.cpp server** |
| Cloud-hosted Claude/GPT | Bedrock, Vertex, Azure: later |

**Build vs reuse:** the `rig` crate offers 20+ providers with streaming ([docs.rs](https://docs.rs/crate/rig-core/latest)), but it is pre-1.0 with frequent releases (0.41 → 0.47 in a short span), and it brings its own agent abstractions we don't want. The provider layer is a few thousand lines of HTTP + SSE parsing that we must control precisely (caching headers, token accounting, error semantics). **Write our own thin provider layer**; revisit `rig` or `genai` if maintenance becomes a burden.

### Routing, fallback, accounting

- Per-role model selection: e.g. a cheap fast model for summarization/compaction, a strong model for planning and editing.
- Fallback chain per role when a provider fails or is rate-limited.
- Token and cost tracking per request, session and agent, from provider usage fields. Shown live in the UI and enforced as budgets.
- API keys stored in the OS keychain (see [SECURITY_MODEL.md](SECURITY_MODEL.md)).

## External coding agents

| Agent | Integration path | Authentication |
|---|---|---|
| **Claude Code** | ACP adapter built on the Claude Agent SDK ([ACP overview](https://memu.pro/blog/agent-client-protocol-cross-platform-memory)) (**Reported**) | **API key** (Console, Bedrock, Vertex, Azure). Anthropic does not allow third-party products to offer claude.ai login or subscription rate limits unless previously approved ([Agent SDK docs](https://platform.claude.com/docs/en/agent-sdk/overview)) |
| **OpenAI Codex** | `codex app-server` JSON-RPC over stdio; generate bindings with `codex app-server generate-json-schema` ([OpenAI](https://openai.com/index/unlocking-the-codex-harness/), [survey](https://zenn.dev/suwash/articles/codex-app-server_20260514?locale=en)) | Managed by the user's own Codex CLI installation. We launch the official binary; we never see credentials. **Whether ChatGPT-plan sign-in is permitted for third-party clients must be confirmed in OpenAI's terms before shipping** |
| Gemini CLI | ACP | Its own auth |
| OpenCode and others | ACP where supported | Their own auth |

**Rule:** we never collect, store or proxy a user's consumer subscription credentials. If a vendor's terms don't permit an integration path, we don't ship it.

Because our own agent also speaks ACP, **external agents and our agent are interchangeable in the UI**: the same panel, timeline, diff review and approval flow.

## Context engine (v1: no embeddings)

Evidence from Claude Code and Codex suggests agentic search with good tools beats a vector index for live codebases, mainly because indexes go stale while code changes ([summary](https://yage.ai/share/why-coding-agents-still-use-grep-en-20260327.html)) (**Reported**). v1 therefore uses:

1. **Lexical search:** ripgrep's crates, respecting ignore rules.
2. **Structural index:** tree-sitter `tags` queries extract definitions and references per file into SQLite. Incrementally updated from the file watcher. Cheap (no model calls).
3. **Repo map:** Aider-style ranking over the definition/reference graph, personalized toward files in the current working set, trimmed to a token budget.
4. **LSP queries** for precise definitions, references and diagnostics.
5. **Session memory:** notes the agent writes (`project facts`, `conventions`) persisted per workspace and reviewable by the user.

Embeddings are an **optional plugin** later, for natural-language queries over very large codebases, with a local embedding model option for privacy.

## Exposure to other applications

- **Rust API:** `agent::Runtime`, `Session`, `ToolRegistry`, `Provider` traits, documented on docs.rs.
- **ACP server:** `agent-acp` binary; any ACP-capable editor (Zed, JetBrains) can use our agent.
- **CLI:** `agent-cli` for terminal use and CI.

## Unknowns that need prototypes

1. Compaction quality: how often does summarizing old turns lose a detail the agent later needs? Needs an eval set of real tasks.
2. Repo map vs. plain agentic search on our own eval tasks: does the repo map reduce tokens without hurting success?
3. ACP's fit for our multi-agent dashboard (ACP is session-per-agent oriented).
4. Exact Codex app-server authentication rules for third-party clients.
