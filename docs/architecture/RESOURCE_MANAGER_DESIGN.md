# Resource Manager Design

## Purpose

Show users exactly where memory and CPU go, enforce limits, and keep expensive services from running when they aren't needed. This is a headline feature, so it must be **accurate**: wrong numbers would destroy trust faster than no numbers.

## One rule makes it possible: every child process goes through the Supervisor

Language servers, the VS Code extension host, MCP servers, terminals, agent commands, formatters: nothing calls `std::process::Command` directly. Everything is spawned through `resources::Supervisor`, which records **who owns it** (subsystem + plugin/extension/agent id), places it in an OS container, and tracks its whole process tree.

| OS | Container | Gives us |
|---|---|---|
| Windows | **Job Object** per service | Tree accounting, hard memory limit, kill whole tree on close (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`) |
| Linux | **cgroup v2** (via a systemd user scope when available) | Tree accounting, `memory.max`, `cpu.max`, freeze. Falls back to process-group tracking + `prlimit` when cgroups aren't delegated |
| macOS | Process group | Tree accounting and kill only. **No reliable hard memory limit** (RLIMIT_AS is not enforced as expected); limits are soft (warn, then restart) |

The editor's own process is the parent of everything, and children die with it.

## What is measured

| Subject | How |
|---|---|
| External processes (LSP, Node host, MCP, terminals, agent commands) | Sampled every 2 s from the OS (`sysinfo` crate, or Job/cgroup counters where available): memory, CPU %, process count, I/O |
| Wasm plugins (in-process) | Wasmtime memory size per instance; CPU time measured around each call |
| Editor subsystems (in-process) | Instrumented counters: buffer memory (rope sizes), syntax trees, search index, GPU texture atlas estimates, background task time |
| AI agents | Tokens in/out, cost, wall time, plus the processes they spawned |
| Startup / activation | Timestamps: process start → first frame; per-service start → ready (e.g. LSP `initialize` round trip) |

**Memory metric:** report **private/unique memory** (Windows private bytes, Linux PSS from `smaps_rollup`, macOS `phys_footprint`) rather than RSS, because RSS double-counts shared libraries. Label the metric in the UI.

## Policies

```toml
[resources.lsp.rust-analyzer]
memory_soft = "2GB"     # warn
memory_hard = "4GB"     # restart (Windows/Linux enforce; macOS restarts on next sample)
idle_shutdown = "never" # or "15m"

[resources.lsp.jdtls]
idle_shutdown = "10m"

[resources.agents]
max_concurrent = 3        # also bounded by CPU count and memory headroom
max_cost_per_session = "$5"
```

Defaults ship per service, based on measurements (see the benchmark plan), not guesses.

## Suspension vs. shutdown

- **Shut down idle services** by default. Frees memory; costs a restart (and re-indexing) later.
- **Freeze** (cgroup freezer, `SIGSTOP`, `NtSuspendProcess`) only for CPU relief of background work the user started (e.g. pausing a long agent build), never for LSPs: frozen servers miss protocol timeouts and resume in a confused state.
- **Memory pressure response:** when the system is low on memory, shut down idle services in order of (memory freed ÷ restart cost).

## Recovery

Crashed services restart with backoff (3 attempts in 5 minutes, then ask). Each crash is shown in the panel with its last stderr lines. A service that crashes repeatedly is disabled until the user re-enables it.

## UI

A Resource panel, like a task manager scoped to the editor:

```
Service                     Memory     CPU    State      Since    Actions
Editor core                 82 MB      0.1%   running             
rust-analyzer (Knurl)   1.21 GB    0.0%   idle       12m      [Stop] [Restart] [Limits]
tsgo (web)                  310 MB     2.3%   running             
VS Code host (3 ext)        140 MB     0.4%   running             [Per-extension ▸]
Agent "backend" (task 42)   ─          ─      running             12.4k tok · $0.08  [Pause]
  └ cargo test              890 MB     87%    running    1m       [Kill]
```

Plus a status-bar indicator that turns amber or red when a budget is exceeded.

## Unknowns

1. Accuracy of per-process sampling cost: sampling 30 processes every 2 s must stay below ~0.1% CPU.
2. Whether cgroup delegation is available by default on target distros for unprivileged desktop apps.
3. Per-extension CPU attribution inside the shared Node host (needs V8 profiling hooks; possibly coarse).
