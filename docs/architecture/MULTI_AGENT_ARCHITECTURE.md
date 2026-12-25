# Multi-Agent Architecture

> **Built so far (2026-12-22, ADR-029):** several chats at once, each in the open folder or in its own copy of the project; reviewing a copy's changes, bringing them in as a merge, and deleting it (`git::copies`, `agent_panel/chats.rs`). Copies are kept in the user's local data folder, not in `.knurl/worktrees`.
>
> **Since 2026-12-23 (ADR-033):** an agent splits a task, the user starts the parts, agents do them in copies, another agent checks each, and the finished parts are merged in one more copy (`agent_panel/split.rs`, `team.rs`, `checks.rs`). It differs from the plan below: the steps are taken by the editor and not by an orchestrating agent, there is no database or shared list of findings, and conflicts and the final build are left to the user. Its benefit has not been measured.
>
> **Since 2026-12-25 (ADR-033, amended):** a part may need earlier parts (`needs` in the plan; circles, unknown parts and later parts are refused). It starts once they are finished and checked, in a copy that begins with their work: their branch, or several merged first; a conflict there makes it wait for the user. Put Together merges all as before, and nothing comes in twice since each part keeps the history of those it needs. The task is kept in a small versioned file per folder beside the tabs (`sessions/<hash>/agent-task.json`) and comes back on opening the folder: finished parts finished, stopped ones waiting for the user, gone copies said. It is written a moment after each change and at once when its window closes; writes are numbered, so an earlier one never replaces a later one. Bring In from a part that built on others says it brings their work too. This is the "task board" below, as a file of the editor's instead of a database, without an event log. Each part also keeps the agent of its chat and that agent's conversation, where the agent can continue one: Claude Code's session (a UUID, resumed with `--resume` in the part's copy, where Claude Code saved it), or the session of an ACP agent whose handshake says `loadSession` (loaded with `session/load`, which replays it). On a part whose copy is there, "Open Its Chat" opens a chat in the copy that goes on with that conversation, linked to the part again, and sends nothing; a finished part's changes are listed again for Bring In. A part started again ("Go On", "Start Again") goes on in its open chat, or in its resumed conversation, told only to go on; otherwise in a new one with the agent told of earlier work as before. A conversation that can't be continued after all (not found, refused) becomes a new one, which says so and gets the full part. A part of an agent that can do neither says that its chat can't come back. A copy that is gone takes the conversation with it.

## Honest framing

Parallel agents help when work splits into **loosely coupled pieces** (backend endpoint + its frontend + its docs + an independent review). They hurt when tasks touch the same files, because merge conflicts and duplicated understanding cost more than the parallelism saves. The design must make the good case easy and the bad case visible, and **v1 should ship single agent + reviewer before general multi-agent**.

## Core rule: one agent, one workspace copy

Agents never share a working directory. Each worker agent gets its own **git worktree** on its own branch:

```
repo/                        user's checkout (agents never write here directly)
.knurl/worktrees/
  task-42-backend/           git worktree, branch agent/task-42-backend
  task-42-frontend/          git worktree, branch agent/task-42-frontend
```

- Worktrees share the object store, so creating one is fast and cheap on disk compared with a clone.
- Each agent's sandbox (see [AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md)) grants write access only to its own worktree.
- Build caches: per-worktree `target/` or `node_modules` can be large. Mitigate with shared caches where the tool supports them (`CARGO_TARGET_DIR` per-agent subfolders, sccache, pnpm's content-addressed store). **This is a real disk and CPU cost to measure.**
- Non-git projects: fall back to a copy-on-write snapshot where the filesystem supports it, otherwise a full copy, with a warning.

## Roles

```
              ┌──────────────── Orchestrator (parent agent) ───────────────┐
              │ plans, splits work, owns the task board, merges, verifies   │
              └───────┬───────────────┬────────────────┬───────────────────┘
                      │               │                │
                 Worker A        Worker B         Reviewer
             (worktree A)     (worktree B)    (read-only, sees diffs)
```

- **Orchestrator:** turns the user's goal into tasks with dependencies, assigns them, monitors progress, merges results, runs final verification. Uses a strong model.
- **Workers:** each owns one task in one worktree. Can spawn their own sub-agents for read-only investigation (cheap model, isolated context, returns a summary).
- **Reviewer:** read-only, reviews each worker's diff before merge. Its findings go back to the worker.

## Task board (shared state)

A SQLite table per orchestration run, also the source for the UI dashboard:

```
task { id, title, description, depends_on[], status (pending|ready|running|review|done|failed),
       assignee, worktree, branch, owned_paths[], result_summary, cost }
```

- A task becomes `ready` when its dependencies are `done`. (Built: a part starts when the parts it needs are finished, in a copy with their work; see ADR-033.)
- **File ownership:** each task declares `owned_paths` (globs). The orchestrator avoids running two tasks with overlapping ownership in parallel. Ownership is a scheduling hint; worktrees remain the hard isolation.
- Concurrency limit comes from the Resource Manager (CPU, memory, and API rate/cost budget).

## Shared findings without shared contexts

Agents do **not** share conversation contexts (that would multiply tokens and confuse roles). They share small, structured artifacts:

- **Findings:** short facts with sources (`"Auth middleware lives in src/auth/mod.rs; tokens validated in validate_jwt()"`), published to the board and searchable by other agents.
- **Interface contracts:** when worker A defines an API worker B consumes, A publishes the signature as a finding *before* implementing, so B can start in parallel.
- **Result summaries** when a task completes.

The repository index (tree-sitter tags, repo map) is shared read-only by all agents; each worktree's changes are indexed separately.

## Merging

1. Worker finishes → its own tests pass in its worktree → reviewer approves.
2. Orchestrator merges the branch into an **integration branch** (never the user's branch), in dependency order.
3. Conflicts: trivial ones resolved by the orchestrator with a dedicated resolve step that sees both diffs and the task descriptions; non-trivial ones go to the user.
4. Full verification (build + tests) on the integration branch.
5. The user reviews the combined diff and chooses: merge into their branch, open a PR, or discard.

## Failure handling

| Failure | Response |
|---|---|
| Worker errors or stalls (no progress events for N minutes) | Cancel, keep its worktree for inspection, retry once with the failure summary, then mark failed |
| Worker exceeds budget | Pause and ask the user |
| Orchestrator crash | Resume from the event log and task board; workers keep running and report on reconnect |
| Merge breaks the build | Bisect by task branch, send the failing task back to its worker |

## UI

A dashboard view of the task board: one row per agent with status, current action, files touched, tokens and cost, and buttons to pause, redirect (send a message), or open its worktree diff.

## Unknowns

1. Real-world success rate of decomposition: for which kinds of tasks does multi-agent beat a single agent of the same total budget? Needs an eval set; until measured, multi-agent stays behind an "experimental" flag.
2. Disk and build-time overhead of N worktrees for large Rust and Node projects.
