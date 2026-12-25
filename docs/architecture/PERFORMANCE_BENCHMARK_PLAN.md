# Performance Benchmark Plan

## Why this matters

Public editor benchmarks are unreliable. During research, several articles cited editor versions that don't exist (for example "VS Code 2.0") and figures ranged from 2× to 10× for the same comparison ([example of conflicting sources](https://tech-insider.org/zed-vs-vscode-2026/)). Zed's own comparison page claims sub-second startup and 3–4× lower memory than VS Code, but that is a vendor claim ([Zed](https://zed.dev/compare/vscode)). **We publish no performance claim that isn't reproducible from this repository.**

## Editors compared

knurl (release build), VS Code (current stable), Zed (current stable), Lapce (current stable). Exact versions recorded in every result file.

## Machines

| Class | Spec | Purpose |
|---|---|---|
| Low-end | 4 cores, 8 GB RAM, SATA SSD, integrated GPU, Windows 11 with Defender on | The "company laptop" case this project exists for |
| Mid | 8 cores, 16 GB, NVMe | Typical developer |
| Each OS | Windows 11, Ubuntu LTS (Wayland), macOS current | Cross-platform parity |

CI runners are too noisy for timing; they run benchmarks only for **regression detection** (relative changes on the same runner type). Published numbers come from dedicated machines.

## Fixtures (checked in or fetched by pinned commit)

- **Medium project:** a pinned commit of a ~2,000-file Rust + TypeScript repository.
- **Large repository:** a pinned commit of a 100,000+ file monorepo (e.g. the Chromium or Linux kernel source tree, pinned).
- **Large files:** generated 10 MB, 100 MB and 1 GB text/log files; a 50,000-character single-line minified JS file.

## Configurations

1. Empty editor (no folder).
2. Folder open, language services off.
3. Folder open, language servers on (same servers and versions for every editor where possible).
4. With the 10 most popular extensions (VS Code) vs. equivalent native features (ours).
5. AI enabled, idle.
6. One agent running a scripted task; then three agents.

## Metrics and methods

| # | Metric | Method |
|---|---|---|
| 1 | Cold start (after reboot / cache drop) | Process launch → first frame with content. Ours: internal timestamp. Cross-editor: screen capture at 240 fps + timestamped launch, or OS UI automation detecting the window |
| 2 | Warm start | Same, second launch |
| 3 | Idle memory | Private memory summed over the editor's whole process tree after 60 s idle (Windows private bytes, Linux PSS, macOS `footprint`) |
| 4 | Idle CPU | CPU time consumed by the process tree over 60 s idle, cursor blinking |
| 5–6 | Project open (medium, large) | Open folder → file tree populated and first file highlighted |
| 7 | Large file open | Open → first screen rendered; plus scroll to end |
| 8 | Typing latency | Keypress → pixel change. Cross-editor: **Typometer**-style external measurement. Ours additionally: internal input→present timestamps |
| 9 | Scrolling | Frame times during scripted scroll of a 10,000-line file (p50/p99) |
| 10 | Search | Project-wide regex search time vs. a raw `rg` baseline |
| 11 | LSP cost | Private memory and CPU of language-server processes, 5 min after open |
| 12 | Extension overhead | Delta of configuration 4 vs. 3 |
| 13 | AI agent overhead | Delta of config 5 vs. 3 (should be ~0), and config 6 (runtime only, excluding the commands the agent runs) |
| 14 | Multi-agent overhead | Config 6 with three agents: memory and disk of worktrees |

Each measurement: 10 runs, report median and p90, discard nothing silently. Raw data and scripts in `bench/`.

## Budgets (targets to verify, not claims)

| Subsystem | Budget |
|---|---|
| Empty window, idle private memory | ≤ 80 MB |
| Cold start to first frame (mid machine) | ≤ 400 ms |
| Idle CPU (cursor blinking) | ≤ 0.2% of one core |
| Typing latency (internal, input → present) | ≤ 8 ms p99 |
| Open 100 MB file | first screen ≤ 1 s |
| Agent runtime idle | ≤ 5 MB, 0% CPU |
| Resource sampler | ≤ 0.1% CPU |

If a budget is missed, the plan is to fix it or change the budget openly, never to drop the metric.

**Missed until 2026-12-24: idle CPU.** With nothing to draw we used 0.3 to 3.7% of one core on a 120 Hz screen, whatever file was open. The editor itself stopped completely; the rest was GPUI's Windows backend (0.3.0), whose vsync thread woke every window on every screen refresh. It now sleeps until a window needs a frame (ADR-039). Three windows of a debug build then used 0.05 to 0.16% of one core over 30 seconds, and typing after a long rest showed as soon as typing without one. A release build (6ae9aff) used about 0.1% over 130 seconds in each of two windows left alone, but 0.6% in the published run, which was made while the computer was in use: the target of 0.2% is met only undisturbed. Earlier idle numbers were taken with the question whether to trust the folder open over the window; the benchmark now avoids it, and stops if Knurl started any other program.

## Implementation

In place (2026-12-22):

- `bench/editors.py`: launches each editor with a throwaway profile, measures from outside startup (until the file is on screen, read from the window's picture), idle memory and idle CPU of the whole process tree, and writes JSON. Windows only, Python's standard library only. It prints committed memory first: private memory in RAM is lower for us, but may miss what is shared with the graphics driver.
- `bench/projects.py`: the same for real projects and large files, with the processor time of scrolling, and VS Code with and without its TypeScript service. It works on copies and reports sizes, not names.
- `bench/search.py`: our folder search against ripgrep on the same files.
- `bench/results/`: committed results with machine, system and editor versions.

Still to do:

- Typing latency and frame times, measured by the editor itself.
- Linux and macOS.
- A regression gate in CI: fail if a metric on the same runner type gets more than 10% worse than the previous main-branch run.
