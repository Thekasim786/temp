# System Services Design: Git, Search, Filesystem, Terminal, Remote

## Git

**Hybrid: git CLI for porcelain and mutations, gitoxide (`gix`) for hot read paths, chosen by measurement.**

| Operation | Use | Why |
|---|---|---|
| `status` in large repos | git CLI with `core.fsmonitor` and untracked cache | Git's built-in filesystem monitor is the fastest known path for huge repos ([GitHub blog](https://github.blog/2022-06-29-improve-git-monorepo-performance-with-a-file-system-monitor/)). Slow CLI calls are a known VS Code bottleneck ([issue](https://github.com/microsoft/vscode/issues/162417)), so calls must be batched, debounced and never block the UI |
| Gutter diff (changed lines vs. HEAD) | `gix` to read the HEAD blob + `imara-diff` in-process | Runs on every edit; spawning a process per keystroke is too slow |
| History walk, blame | `gix` where supported; CLI fallback | gix blame is still early ([crate status](https://github.com/Byron/gitoxide/blob/c8bef2c39d4a6f8f547422405eb1827d520ea96d/crate-status.md)) (**Reported**) |
| Commit, branch, merge, rebase, push, worktrees | git CLI | Mutations must behave exactly like the user's git (hooks, signing, credential helpers, config). Reimplementing that is a trap |

**Do not assume native is faster.** Third-party benchmarks show gix ahead on history walks and even with libgit2 on index operations ([weavatrix BENCHMARKS](https://docs.rs/crate/weavatrix-git/0.3.0/source/BENCHMARKS.md)) (**Reported**). We'll benchmark on our own target repos before moving any operation off the CLI. `git2`/libgit2 is not used: it is C, lags git features, and gix covers the read side.

### As built (2026-12-18)

The first version uses the git CLI for everything, including the gutter diff's base text; `gix` is not a dependency yet.

- **Base text for gutter diffs:** one long-lived read per batch, not per keystroke: `git cat-file --batch-check` resolves `:path` (the staged version) for every open file at once, then `git cat-file --batch` reads only the blobs not already cached (cached by object id, 64 MB in total). The line diff itself (`imara-diff`, histogram) runs in-process on a background thread, 150 ms after the last edit, and the result is dropped if the text changed meanwhile. So a process is spawned per status refresh, never per edit, and gix is not needed for this path. We will revisit gix when blame and history arrive, by measurement as planned.
- **Status:** `git status --porcelain=v2 -z --branch --untracked-files=all`, refreshed when the folder watcher or the repository watcher (only `HEAD`, `index`, refs and similar; not objects or logs) reports a change. Only one read runs at a time; requests made during it are merged into one more read, delayed by at least twice the last read's cost (300 ms to 5 s). At most 10,000 entries are shown, and the view says how many were left out.
- **Safety:** git runs only in folders the user trusts (shared with language servers), because repository config and hooks can run programs. Every command gets `--no-pager --literal-pathspecs -c core.quotepath=false -c color.ui=false`, `GIT_TERMINAL_PROMPT=0` and no inherited `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE` or `GIT_CONFIG_*` overrides; read-only commands set `GIT_OPTIONAL_LOCKS=0`. Paths go through stdin (`--pathspec-from-file=- --pathspec-file-nul`) and commit messages through `-F -`, never the command line; branch names are checked with `git check-ref-format --branch` and passed after `--end-of-options`. Output is capped, every command has a time limit, and cancel kills the whole process tree. Paths from git are converted back only if they stay inside the repository.
- **Added since (2026-12-19):** blame (`git blame --porcelain --contents -` of the editor's text, for the active file only), file history (`git log --follow -z --name-status`), stash, merge, rebase and the diff editor, all on the CLI with the same safety rules. git is also given `GIT_EDITOR=:` and `GIT_SEQUENCE_EDITOR=:` so it never waits on an editor. Blame and history were fast enough on the CLI, so gix is still not a dependency.
- **Not yet:** worktrees, several repositories in one window.

### Worktrees for agents

Created and removed with `git worktree add/remove` via the CLI, under `.knurl/worktrees/`, which is added to the repo's local exclude file. Stale worktrees from crashed sessions are listed in the agent panel for cleanup. See [MULTI_AGENT_ARCHITECTURE.md](MULTI_AGENT_ARCHITECTURE.md).

## Search

- **Project search:** ripgrep's library crates in-process: `ignore` (parallel directory walk honoring `.gitignore`, `.ignore`, hidden files), `grep-searcher` + `grep-regex` (MIT/Unlicense). Same engine as `rg`, no subprocess, results streamed to the UI as found.
- **In-buffer search:** `regex-automata` over rope chunks (see [EDITOR_ENGINE_RESEARCH.md](EDITOR_ENGINE_RESEARCH.md)).
- **File finder (quick open):** a path list built from the ignore-aware walk, kept current by the watcher, with fuzzy matching (`nucleo`, MPL-2.0, used by Helix; or a small custom scorer).

## Filesystem and watching

- **Watcher:** `notify` crate (inotify / FSEvents / ReadDirectoryChangesW), with events filtered through the same ignore rules **before** they reach any consumer. Build outputs and `node_modules` never generate work.
- **Linux inotify limits:** VS Code users hit ENOSPC on large workspaces ([VS Code wiki](https://www.github.com/microsoft/vscode/wiki/File-Watcher-Issues)). Watching only non-ignored directories greatly reduces watch count; if the limit is still hit, show a clear message with the fix.
- **Optional Watchman** support for monorepos that already run it.
- **All filesystem access goes through a `Fs` trait** (local implementation now, remote later). This one abstraction is what makes remote development possible without rewriting services.
- File I/O never runs on the UI thread.

## Terminal

- **PTY:** `alacritty_terminal`'s own pseudo-terminal layer: ConPTY on Windows, openpty elsewhere (ADR-017, revised).
- **Emulation:** `alacritty_terminal` (Apache-2.0), the same VT engine Zed uses. We render its grid with our GPUI text pipeline.
- Terminals are supervised processes (Resource Manager) and are also an agent tool backend, so agent commands can be shown in a real terminal the user can watch and take over.

## Remote development (designed now, built later)

Zed's design is the right model: the local machine runs the UI; a **headless server binary** on the remote machine runs file access, language servers, terminals and search, connected over SSH, with the same interfaces as local work ([Zed docs](https://zed.dev/docs/remote-development), [DeepWiki](https://deepwiki.com/zed-industries/zed/11.2-remote-editing)). Zed uploads or downloads a version-matched server binary.

What we do **now** so remote doesn't require a rewrite later:

1. All project services sit behind traits (`Fs`, `ProcessSpawner`, `LspHost`, `Search`, `Git`).
2. The agent harness talks to these traits, not to `std::fs`, so **remote agent execution** comes for free.
3. Services communicate with the UI through async messages, never shared memory, so they can move across a network boundary.

Not in the first release: SSH transport, the server binary, containers, WSL integration. Known pitfall to design for later: corporate proxies on the remote side ([Zed issue #43694](https://github.com/zed-industries/zed/issues/43694)).
