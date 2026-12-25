# Project Audit

*Audited: 2026-12-16. Scope: everything in this repository at that date.*

> **Update (2026-12-16, Phase 0):** the build is fixed (commit `dd263ed`). It compiles with no warnings, all 7 tests pass, and the app launches. The rest of this audit is the original snapshot.

## Summary

The repository is a **single-crate GPUI prototype of a text editor**, about 3,000 lines of Rust, written in a few sessions. Its foundations (rope buffer, viewport-only rendering, incremental tree-sitter parsing, IME support) are sound. Almost everything else an IDE needs is missing, and the code has no internal architecture beyond one file per concern.

**The current working tree does not compile.** A refactor that added tabs, a file tree, find/replace and syntax highlighting was interrupted before `main.rs` was updated. `cargo check` reports 4 errors, all in wiring code:

```
src\editor.rs:24  unresolved import `crate::syntax` (module not declared in main.rs)
src\main.rs:77    cannot find value `New`   (action moved to workspace.rs)
src\main.rs:78    cannot find value `Open`  (action moved to workspace.rs)
src\main.rs:120   no method `should_close` on Editor (moved to Workspace)
```

**Nothing has been committed to git.** The repository has an initialized `master` branch with zero commits. Any accidental deletion is unrecoverable. This should be fixed before any other work.

## Repository facts

| Item | Value |
|---|---|
| Crates | 1 (`knurl`, binary) |
| Rust edition | 2024 |
| Toolchain | stable 1.100.1, MSVC on Windows |
| Source size | ~3,000 lines across 8 files |
| Dependencies | 597 packages in `Cargo.lock` (most pulled in by GPUI) |
| Tests | 7 unit tests in source. The last passing run covered only the first 4; the newer tests have never run because the tree does not compile |
| CI | None |
| License | MIT (`LICENSE`), copyright "The Knurl contributors" |
| Platforms tested | Windows 11 only (debug build launched and edited a file) |
| AI-related code | None |
| Platform-specific code | Font family choice per OS; `windows_subsystem` attribute for release builds |

## Component classification

| Component | File | Status | Verdict |
|---|---|---|---|
| App shell, key bindings | `main.rs` | Stale, breaks the build | **Improve** (finish wiring, move bindings to a keymap file) |
| Text buffer & file I/O | `document.rs` | Works for UTF-8 | **Improve** (see defects below) |
| Editor model + view | `editor.rs` | Works, single selection | **Improve, then split** into a UI-free `text` crate and a GPUI view |
| Rendering | `element.rs` | Viewport-only, works | **Keep**, add caching |
| Syntax highlighting | `syntax.rs` | Incremental, written but never compiled | **Keep**, move parsing off the UI thread, add injections |
| File explorer | `file_tree.rs` | Written but never compiled | **Improve** (async I/O, watcher, ignore rules) |
| Tabs, find/replace, status bar | `workspace.rs` | Written but never compiled | **Improve** (single pane only, no command palette) |
| Theme | `theme.rs` | Hard-coded colors | **Replace** with a theme loader (should read VS Code theme JSON) |
| Search (project-wide) | — | — | **Not implemented** |
| Terminal | — | — | **Not implemented** |
| LSP | — | — | **Not implemented** |
| Git | — | — | **Not implemented** |
| Settings | — | — | **Not implemented** |
| Command palette | — | — | **Not implemented** |
| Split panes / docks | — | — | **Not implemented** |
| Multiple cursors | — | — | **Not implemented** |
| Code folding, minimap, diff view | — | — | **Not implemented** |
| Plugins / extensions | — | — | **Not implemented** |
| AI agents | — | — | **Not implemented** |
| Resource manager | — | — | **Not implemented** |

## What is good and worth keeping

- **Rope buffer (`ropey`).** O(log n) edits, cheap O(1) clones, so undo snapshots and render snapshots cost almost nothing.
- **Viewport-only rendering.** `element.rs` shapes and paints only visible lines. Cost per frame tracks window height, not file size.
- **Incremental tree-sitter parsing.** Each edit sends an `InputEdit` to the tree and reparses incrementally. Highlight queries run only over the visible byte range. This is the same approach Zed and Helix use.
- **Platform text input (IME).** The editor implements GPUI's `EntityInputHandler` with UTF-16 offsets, so CJK input methods work in principle. *Not tested with an actual IME.*
- **Single-line mode reuse.** The find and replace boxes are full editors in single-line mode, so every input gets undo, selection and clipboard for free.
- **Line ending handling.** CRLF files are normalized to LF in memory and restored on save.

## Defects and technical debt

### Data-safety defects (fix first)

1. **Non-UTF-8 files are silently corrupted on save.** `Document::open` uses `String::from_utf8_lossy`, which replaces invalid bytes with U+FFFD. Saving writes those replacement characters back. A Latin-1 or Shift-JIS file opened and saved is damaged. *Fix:* detect encoding (`chardetng` + `encoding_rs`), or open such files read-only with a warning.
2. **Non-atomic save.** `std::fs::write` truncates then writes. A crash or full disk mid-save destroys the file. *Fix:* write to a temp file in the same directory, `fsync`, then rename.
3. **Mixed line endings are rewritten.** A file with both CRLF and LF is detected as CRLF and saved entirely as CRLF, changing lines the user never touched.
4. **No external-change detection.** If another program (or an AI agent) edits an open file, saving overwrites its changes without warning.
5. **Unsaved-changes prompts use "press again" instead of a dialog.** It works, but it's easy to miss. Should use the platform's prompt dialog.

### Architectural problems

1. **Model and view are mixed.** `Editor` holds the buffer, selection, undo stack, syntax tree, scroll position, blink timer and GPUI focus handle in one struct. Nothing in it can be used without GPUI. The AI agent, LSP layer and tests all need a UI-free text model.
2. **Single selection only.** `Selection { anchor, head }`. Multiple cursors need a selection *set* and edits expressed as change sets applied to all selections. Retrofitting this touches every editing command.
3. **Undo is snapshot-based.** Cheap thanks to rope sharing, but it cannot tell *what* changed. Agents, LSP edits, collaborative editing and "undo only this agent's edits" all need change sets (operations with positions).
4. **Everything runs on the UI thread.** File reads, directory listing, tree-sitter reparses (a full reparse after undo on a large file will freeze the UI), and `find_all`, which copies the whole document to a `String` on every keystroke in the find box.
5. **Cursor movement is per `char`, not per grapheme.** Moving over an emoji or a combining accent takes several key presses. `unicode-segmentation` is a dependency but unused.
6. **No settings, keymap or theme files.** Everything is a constant.
7. **No crate boundaries.** One crate means every change recompiles everything, and nothing (for example a future AI harness) can depend on just the buffer.

### Performance notes (not yet measured)

- Every frame re-runs the highlight query for visible lines, even when nothing changed. Should be cached per buffer version.
- `find_all` allocates a full copy of the document per search. Fine at 1 MB, slow at 100 MB.
- All 14 grammars are compiled into the binary. This adds binary size and build time. Zed loads grammars as WebAssembly on demand.
- The debug build used ~100 MB working set on Windows with one file open. A release build has not been measured. This number includes GPU driver allocations and must not be quoted as a benchmark.

### Dependency risks

| Dependency | Risk |
|---|---|
| `gpui` 0.3.0 | Published 2026-12-09, **one week before this audit**, from GPUI's new standalone repository. Pre-1.0: expect breaking changes. API learned from examples, not stable docs. |
| `gpui_platform` 0.3.0 | Same. |
| tree-sitter grammar crates (14) | Compile C code at build time. Version spread (0.23–0.25) is fine because grammars link through `tree-sitter-language`, but each needs separate upgrades. |
| `ropey` 1.6 | Mature, MIT. Ropey 2.0 has been in development; 1.x is stable. |

No GPL or AGPL dependencies were found among the direct dependencies. A full transitive license check has not been done; adding `cargo-deny` to CI would make this automatic.

## Reuse opportunities

- Keep `ropey`, `tree-sitter`, the rendering approach and the IME handling.
- Move `document.rs` helpers (line/column math, word motion, search) into a UI-free `text` crate as the seed of the editor engine.
- The single-line editor pattern should become the standard text input for all UI (command palette, settings search, agent chat box).

## Recommended immediate actions

1. Make the first git commit (even of a non-compiling tree), so work can no longer be lost.
2. Finish the `main.rs` wiring so the tree compiles, then commit again.
3. Fix data-safety defects 1–4 before anyone uses the editor on real files.
4. Do not add features until the workspace split in [REPOSITORY_ARCHITECTURE.md](REPOSITORY_ARCHITECTURE.md) is decided.
