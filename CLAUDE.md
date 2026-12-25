# Knurl: mandatory rules for every change

Knurl is a native Rust (GPUI) IDE whose reason to exist is being fast and light where
VS Code is not. These rules are not optional. A change that breaks one is not finished.

## 0. Priority order (MANDATORY)

**Security and correctness > data safety > performance > everything else.**
Never open a security hole, skip validation, or ship something subtly broken to make it
faster. Speed comes from better design, never from cutting corners. In particular:

- Treat every outside input as untrusted: files, settings, keybindings, paths,
  clipboard, process output, network responses, extension and AI-agent output.
- No shell-string command building; pass arguments as arrays. No path traversal:
  resolve and check paths before reading or writing outside the opened folder.
- Secrets (API keys, tokens) live in the OS credential store, never in plain settings
  files or logs. No telemetry by default.
- AI agents and extensions run with least privilege, behind explicit user approval.

## 1. Build it right the first time (MANDATORY)

Every feature ships optimized, robust and complete enough that it never needs a
"clean-up pass" later. Do not land shortcuts with a plan to fix them afterwards.

- **Hot paths do no avoidable work.** Nothing per frame or per keystroke allocates,
  sorts, parses, or touches the disk unless it must. Cache derived data and invalidate it
  on change (generation counters, dirty flags). Never rebuild a whole structure for a
  one-item change.
- **Pick the right data structure up front.** Ropes for text, index maps and binary
  search over linear scans, precomputed lookup tables for static data, `SharedString`/
  `&'static str` over repeated `String` clones.
- **Never block the UI thread.** File walks, searches, process spawns, network and large
  reads run on background executors, with results streamed or posted back. Results that
  can be large are capped or virtualized (render only visible rows).
- **Bounded everything.** Lists, histories, matches and caches have limits.
- **Errors are handled, not unwrapped.** User files (settings, keybindings, documents)
  may be invalid; report the problem in the UI and keep working with defaults. No
  `unwrap()`/`expect()` on anything that comes from outside the program.
- **Data safety first.** Never lose or silently corrupt user data: atomic writes,
  detection of external changes, refusing lossy saves.
- **Tests come with the code**, especially for parsing, text transforms and anything
  that touches user data.

## 2. Our own work

References (VS Code, Zed, OpenCode, DeepSeek Harness, and others) are inspiration only.
Never copy or port their code or depend on their packages; learn from what they do
well and fix what they do badly. See ADR-021 in docs/architecture/.
Familiar *conventions* (VS Code command IDs, shortcut defaults, settings key names) are
fine and encouraged so users feel at home.

## 3. Before every commit

- `cargo fmt --all`
- `cargo clippy --workspace --all-targets -- -D warnings`
- `cargo test --workspace`
- `script/check-dependency-rules.sh` (text, syntax and settings stay GPUI-free)
- For UI changes: run the app and look at it.

## 4. Honesty in the UI

Features that do not exist yet say so plainly. No buttons that do nothing, no fake data.
