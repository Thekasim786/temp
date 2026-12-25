# Knurl Security & Performance Review

- **Date:** 2026-12-25
- **Reviewer:** Antigravity (AI code review)
- **Scope:** Confinement & sandbox, extension host & custom editors, WebView2 pages, archive/file parsing, data safety, and performance hot paths.
- **Verification note:** Static code audit only — no builds, tests, or editor runs were executed. Every finding below was traced through the relevant source paths (including helper functions and callers) before reporting.

---

## Summary

The security posture of Knurl is unusually strong for an editor of this scope: strict argument arrays instead of shell strings, explicit size bounds across JSON-RPC/archives/webviews, OS keyring-only secret storage, a random per-load user-activation mark in WebView2, WFP network blocking for the sandbox account, and careful `fileops::validate_name` checks.

I found **15 actionable issues**: 2 high-severity confinement/write-protection bypasses, 3 medium-severity security bugs, 2 low-severity security hardenings, 2 medium-severity data-safety/memory-safety bugs, and 6 performance optimizations.

---

## Security Findings

### 1. Symlink/junction bypass of protected directories (`.git`, `.hg`, `.svn`, `.knurl`) in `Confined::resolve_for_write`

- **Kind:** security
- **Severity:** high
- **Where:** `crates/fileops/src/confined.rs:64-82` (function `Confined::resolve_for_write`, calling `Confined::resolve` at lines 47-61)
- **What happens:** `Confined::resolve(input)` checks that the *canonicalized* path (or nearest existing ancestor via `check_inside`) starts with `self.canonical`, and then returns the **unresolved lexical path** `self.root.join(...)`. `Confined::resolve_for_write(input)` checks `PROTECTED` (`.git`, `.hg`, `.svn`, `.knurl`) against `self.relative_part(&path)` — the lexical path returned by `resolve()`, **not** the canonical path. If a symlink (or Windows directory junction, which requires no admin rights) exists inside the project root pointing to `.git`, `.git/hooks`, `.hg`, `.svn`, or `.knurl` (for example `link -> .git/hooks`), then `resolve("link/pre-commit")` passes because the canonical target is still inside `self.canonical`, and `resolve_for_write("link/pre-commit")` passes because neither `link` nor `pre-commit` is in `PROTECTED`.
- **Why it matters:** Both AI agent file writes (`crates/workbench/src/workspace/agent_files.rs:134`) and limited VS Code extension edits (`crates/workbench/src/language_servers/host.rs:629-646`, `may_change`) rely on `Confined::resolve_for_write`. An agent (e.g., via prompt injection in a cloned repository containing a committed symlink or junction) or a limited extension can overwrite `.git/hooks/*` (arbitrary code execution on the next git operation), `.git/config`, or `.knurl/agent-policy.toml`. Checking the canonical path also closes any 8.3 short-name aliasing of protected folders on Windows.
- **Evidence:** Traced `Confined::resolve` → `Confined::resolve_for_write` (`confined.rs:47-82`) → `Workspace::agent_write` (`agent_files.rs:134`) and `may_change` (`language_servers/host.rs:629-646`). The existing test `agents_cannot_write_where_code_or_policy_lives` (`confined.rs:219`) only tests direct lexical paths (`.git/hooks/pre-commit`, `sub/.GIT/config`, `.knurl/agent-policy.toml`). Static review only; did not run tests.
- **Suggested fix:** Have `resolve` return (or internally compute) the canonical target path (for non-existent targets, canonicalize the nearest existing ancestor and append the remaining validated components), and check `PROTECTED` against the components of that **canonical** relative path in `resolve_for_write`. Consider returning the canonicalized path from `resolve_for_write` to reduce TOCTOU exposure as well.
- **Test:** In `crates/fileops/src/confined.rs`, add a test creating a symlink (Unix) or directory junction (Windows) `out -> .git/hooks` and `cfg -> .knurl` inside the temp root, and asserting `ws.resolve_for_write("out/pre-commit").is_err()`, `ws.resolve_for_write("out/new-hook").is_err()`, and `ws.resolve_for_write("cfg/agent-policy.toml").is_err()`.

### 2. Custom editor saves for limited extensions skip `.git`/`.hg`/`.svn`/`.knurl` write protection

- **Kind:** security
- **Severity:** high
- **Where:** `crates/workbench/src/workspace/custom_editors.rs:614-621` (function `Workspace::save_custom_for`)
- **What happens:** When a limited extension saves its custom document via `knurl/saveCustom`, `save_custom_for` checks only `fileops::is_inside(&root, &path)` before calling `text::write_atomically(&path, &bytes)`. It does **not** run `Confined::resolve_for_write`. Meanwhile, `ProgramEditor::fits` (`crates/extensions/src/programs/editors.rs:34-40`) matches arbitrary manifest globs including `*`, and `editors_for` (`custom_editors.rs:159-183`) does not exclude protected directories.
- **Why it matters:** Unlike `workspace/applyEdit` (`may_change` in `crates/workbench/src/language_servers/host.rs:629-646`), which blocks writes into `.git`, `.hg`, `.svn`, and `.knurl`, a limited extension with a custom editor opened on a file in `.git/` or `.knurl/` (or through a symlink to one) can overwrite it when the user saves that tab.
- **Evidence:** Read `save_custom_for` (`custom_editors.rs:582-624`), `editors_for` (`custom_editors.rs:159-183`), and `ProgramEditor::fits` (`programs/editors.rs:34-55`). Static review only; did not run tests.
- **Suggested fix:** Replace `fileops::is_inside(&root, &path)` in `save_custom_for` with `fileops::Confined::new(&root)?.resolve_for_write(...)` (with Finding #1 fixed so symlinks/junctions to protected directories are also blocked). Optionally also refuse to open custom editors for files inside protected directories unless the extension has full access.
- **Test:** Add a test verifying `save_custom_for` refuses paths inside `.git/` and `.knurl/` (and symlinks/junctions pointing into them) even when `custom.saving > 0`.

### 3. Sandbox `reopen()` follows symlinks/junctions while running as the unrestricted sandbox account

- **Kind:** security
- **Severity:** medium
- **Where:** `crates/sandbox/src/windows/project.rs:91-103` (function `reopen`, called from `crates/sandbox/src/windows/inside.rs:125`)
- **What happens:** After the sandboxed command's job is terminated, `inside.rs` calls `reopen(&request.root, begin)` under the **full** sandbox account token (not the write-restricted token). `walk()` skips recursing into symlinks/junctions, **but still invokes the `look` closure on the symlink/junction `DirEntry` itself**. Inside `reopen()`, `entry.metadata()` follows symlinks/junctions, checks `is_dir() && created >= start`, checks `access::is_private()`, and calls `access::inherit(&entry.path())`, which calls `SetNamedSecurityInfoW` (follows links) and replaces the target's DACL with an empty unprotected DACL inheriting from its parent.
- **Why it matters:** A sandboxed command that creates a symlink or junction inside the project pointing at another folder on which the sandbox account has `WRITE_DAC` (for example a private folder the account created earlier, or another location outside the project) causes the unrestricted helper to strip that folder's protected DACL and make it inherit parent permissions.
- **Evidence:** Read `reopen` and `walk` (`crates/sandbox/src/windows/project.rs:91-103, 309-327`), `inherit` (`crates/sandbox/src/windows/access.rs:344-357`), and `serve` (`crates/sandbox/src/windows/inside.rs:125`). Static review only; did not run tests.
- **Suggested fix:** Check `entry.file_type().is_ok_and(|t| t.is_dir())` (which does not follow links/reparse points on Windows) before calling `entry.metadata()` or `access::inherit()`, and skip `LOCKED` directory names (`.git`, `.hg`, `.svn`, `.knurl`) during `reopen`.
- **Test:** In `crates/sandbox/src/windows/project.rs`, create a newly created private target directory outside `root` and a junction to it inside `root`, run `reopen(&root, before)`, and assert the target remains `is_private() == true`.

### 4. Catastrophic ReDoS in extension host glob matcher (`glob.cjs`)

- **Kind:** security
- **Severity:** medium
- **Where:** `crates/extensions/host/glob.cjs:11-36` (function `source`, called by `matches` in `api.cjs:491` and `main.cjs:595`)
- **What happens:** Every `**/` in a glob is emitted as `(?:[^/]+/)*` and every `**` as `.*`, with no deduplication or collapsing. A pattern like `**/**/**/**/**/x` compiles to `^(?:[^/]+/)*(?:[^/]+/)*(?:[^/]+/)*(?:[^/]+/)*(?:[^/]+/)*x$`, and repeated `**` compiles to `.*.*.*.*.*`, which causes exponential backtracking in V8 on non-matching paths.
- **Why it matters:** `matches()` runs inside the shared Node.js extension host (all limited extensions share one process) during `workspace.findFiles` (up to 200,000 files) and on every `workspace/didChangeWatchedFiles` notification. A single pathological glob pattern from an extension (or from `files.exclude`) can hang the entire host process until the 60-second ping watchdog kills it and restarts all extensions in that host.
- **Evidence:** Read `crates/extensions/host/glob.cjs:11-67`, `crates/extensions/host/api.cjs:485-496`, and `crates/extensions/host/main.cjs:591-598`. Compare with `crates/extensions/src/programs.rs:519` (`wild`), which already uses a linear-time DP matcher in Rust. Static review only; did not run tests.
- **Suggested fix:** Either collapse consecutive `**/` and `**` tokens during regex translation, or (better) replace the regex engine with a linear-time DP glob matcher mirroring `programs.rs`'s `wild()`.
- **Test:** In the extension host driver tests, assert `matches("**/**/**/**/**/**/**/never.txt", "a/b/c/d/e/f/g/h/i/j/k/l/m/n/o/p/q/r/s/t/other.js", "/")` returns `false` in < 5 ms.

### 5. No size limit on setting values written by `configure_extension`

- **Kind:** security
- **Severity:** medium
- **Where:** `crates/workbench/src/workspace/extension_host.rs:1100-1135` (function `Workspace::configure_extension`)
- **What happens:** `configure_extension` validates that `key` is declared by the extension and allowed by `may_configure(&key, access)`, then inserts `value` directly into `settings.other` with no check on serialized byte length or JSON depth.
- **Why it matters:** JSON-RPC accepts messages up to 128 MB (`crates/jsonrpc/src/transport.rs:16`). A buggy or hostile limited extension can write tens of megabytes into `settings.json` under its own declared setting key, risking exceeding `settings::read_config_file`'s size limit on next startup or causing slow settings reloads/saves for the user.
- **Evidence:** Read `configure_extension` (`extension_host.rs:1100-1135`). Static review only; did not run tests.
- **Suggested fix:** Cap the serialized size of `value` (e.g., `MAX_SETTING_VALUE_BYTES = 64 * 1024`) and reject larger updates with `reply.refuse(...)`.
- **Test:** Test that `configure_extension` rejects a value whose JSON serialization exceeds the limit without modifying `settings.json`.

### 6. Unix temporary save file is written before copying restricted file permissions

- **Kind:** security
- **Severity:** low
- **Where:** `crates/text/src/document.rs:319-335` (`temporary_beside`) and `387-402` (`write_atomically`)
- **What happens:** On Unix, `temporary_beside` creates `.{name}.knurl-{pid}-{count}.tmp` with the default process umask (typically `0o644`). `write_atomically` writes the entire file contents and calls `sync_all()` *before* copying `target`'s permissions (e.g., `0o600` for `.env` or SSH/config files) onto `temp`.
- **Why it matters:** Creates a brief TOCTOU window on multi-user Unix systems where another local user could read the newly written contents of a private file from the temporary file before `set_permissions` runs.
- **Evidence:** Read `temporary_beside` and `write_atomically` (`crates/text/src/document.rs:319-407`). Static review only; did not run tests.
- **Suggested fix:** On Unix, create the temp file with `OpenOptionsExt::mode(0o600)` (or apply `target`'s permissions before calling `file.write_all(bytes)`).
- **Test:** On Unix, save a `0o600` file and verify permissions are never wider than `0o600` (and verify the final mode is preserved as `0o600`).

### 7. `tools::allow` skips `secret()` scan when a folder looks like a Cargo home; `DEPTH = 4` / `MAX_FOLDERS = 20_000` limits both `LOCKED` and `secret()`

- **Kind:** security
- **Severity:** low
- **Where:** `crates/sandbox/src/windows/tools.rs:52-58, 108-117` (`parts`, `allow`) and `crates/sandbox/src/windows/project.rs:14-18` (`DEPTH`, `MAX_FOLDERS`)
- **What happens:**
  1. In `tools::allow`, if a folder contains `bin/cargo.exe` and `registry/` (or `bin/rustup.exe`), `parts()` returns `["bin", "registry", "git"]` (whichever exist), so `parts == [folder.as_path()]` is `false` and the `secret(&folder)` scan is skipped entirely — including for secrets inside `bin/`, `registry/`, or `git/`. (The comment notes Cargo packages can contain example `.env` files, so skipping `registry/` may be intentional, but `bin/` and `git/` are still skipped.)
  2. In `project.rs`, `locked()` only walks `DEPTH = 4` levels and `MAX_FOLDERS = 20_000` directories. Nested `.git`, `.hg`, `.svn`, or `.knurl` directories deeper than level 4 or beyond 20,000 scanned folders are neither locked before a command runs nor cleaned by `Project::clean()`.
- **Why it matters:** Low risk in typical repos, but in monorepos or deeply nested repos with sub-repositories, a sandboxed command could write to a nested `.git/hooks/` at depth 5, and `Project::clean()` would miss a `.git` created there.
- **Evidence:** Read `crates/sandbox/src/windows/tools.rs:42-125` and `crates/sandbox/src/windows/project.rs:13-250, 297-327`. Static review only; did not run tests.
- **Suggested fix:** Document the depth/folder limit in the sandbox UI when a folder exceeds `MAX_FOLDERS` or skip only `registry` in `tools::allow` while still scanning `bin` and `git` (and warning if `.git-credentials` or `.env` is found there).
- **Test:** Assert `tools::allow` still flags secrets inside `git/` of a Cargo home folder.

---

## Data-Safety Findings

### 8. `session::is_on_disk` can discard unsaved line-ending, encoding, or BOM changes on restore

- **Kind:** data-safety
- **Severity:** medium
- **Where:** `crates/session/src/lib.rs:413-425` (function `is_on_disk`)
- **What happens:** When restoring backups from a previous session, `is_on_disk(doc)` checks approximate byte length and then `Document::open(path).is_ok_and(|on_disk| on_disk.rope == doc.rope)`. Because `Document::open` normalizes `\r\n` to `\n` and decodes to UTF-8, `on_disk.rope == doc.rope` is `true` even if the user changed only the file's line endings (LF ↔ CRLF), encoding, or BOM without saving.
- **Why it matters:** If the user changes a file's format (e.g., LF → CRLF or UTF-8 → UTF-8 with BOM) and Knurl restarts or crashes before saving, the backup is silently deleted on restore as "already on disk".
- **Evidence:** Read `is_on_disk` (`crates/session/src/lib.rs:413-425`) and `read_backups` (`session/src/lib.rs:205-225`). Static review only; did not run tests.
- **Suggested fix:** Compare format metadata as well: `on_disk.rope == doc.rope && on_disk.crlf == doc.crlf && on_disk.encoding == doc.encoding && on_disk.bom == doc.bom`.
- **Test:** In `crates/session/src/tests.rs` (or `lib.rs`), write a file with LF, back up a `Document` with identical text and `crlf: true` (or `bom: true`), and assert `is_on_disk(&doc)` is `false`.

### 9. `search::search_folder` checks file size before an unbounded `std::fs::read`

- **Kind:** data-safety
- **Severity:** medium
- **Where:** `crates/search/src/lib.rs:242-260` (function `search_folder`)
- **What happens:** `search_folder` compares `entry.metadata().len()` against `limits.max_file_size` (16 MB), then calls unbounded `std::fs::read(entry.path())`.
- **Why it matters:** If a file grows past 16 MB between `metadata()` and `read()` (e.g., an active log file or generated bundle during a build), the entire file is read into memory without bound — unlike `Document::open_as` and `js_debug::download`, which both use `.take(limit + 1)`.
- **Evidence:** Read `crates/search/src/lib.rs:240-265`. Static review only; did not run tests.
- **Suggested fix:** Open the file, sniff the first `BINARY_SNIFF_LEN` (8 KiB) for NUL bytes (skipping binary files without reading the rest — also a performance win), then read at most `limits.max_file_size + 1` bytes with `.take(...)`.
- **Test:** Call `search_folder` on a folder containing a file slightly over `limits.max_file_size` (and verify the bounded reader skips it and increments `skipped_large`).

---

## Performance Findings

### 10. `Document::open_as` and `Document::save_to` allocate multiple full contiguous copies of large files

- **Kind:** performance
- **Severity:** high
- **Where:** `crates/text/src/document.rs:146-198` (`open_as`, `from_bytes_as`), `200-217` (`to_bytes`, `save_to`), `238-246` (`set_format`), `271-306` (`encode_text`)
- **What happens:**
  - On load near `MAX_FILE_BYTES` (512 MB), `open_as` holds `bytes` (512 MB), decoded `text` (512 MB for non-UTF-8), `text.replace("\r\n", "\n")` (512 MB copy whenever a single `\r\n` exists), and the `Rope` (~512 MB) simultaneously.
  - On save, `to_bytes` calls `self.rope.to_string()` (full contiguous allocation), `encode_text` calls `text.replace('\n', "\r\n")` (second full allocation), and then encodes into a third `Vec<u8>` buffer (plus UTF-16 or BOM).
  - `set_format` calls `encode_text(&self.rope.to_string(), ...)` just to test whether all characters are encodable.
- **Why it matters:** Opening or saving a 200–500 MB log/data file causes a 3–4× memory spike (up to ~1.5–2 GB transiently) and extra full-file memcpy passes.
- **Evidence:** Read `crates/text/src/document.rs:146-306`. Static review only; did not run benchmarks.
- **Suggested fix:** Stream `self.rope.chunks()` directly into a `BufWriter<File>` in `write_atomically` (converting `\n` → `\r\n` and encoding per chunk with `encoding_rs::Encoder`), eliminating the contiguous `String` and `Vec<u8>` copies on save. In `set_format`, validate chunks incrementally without keeping the output bytes. For `open_as`, build the `Rope` via `RopeBuilder` chunk-by-chunk while stripping `\r\n` so no second full-file `String` copy is needed.
- **Test / measurement:** Benchmark opening, saving, and calling `set_format` on a 100 MB CRLF file while tracking peak RSS.

### 11. `search::search_bytes` is O(matches × line_length) on long/minified lines

- **Kind:** performance
- **Severity:** high
- **Where:** `crates/search/src/lib.rs:321-322` (function `search_bytes`)
- **What happens:** On every match, `search_bytes` calls `memchr::memchr(b'\n', &bytes[m.start()..])` to find the end of the line for `preview()`. On a 10 MB single-line minified JS/JSON file with `max_matches_per_file = 2_000` matches, this scans forward to the end of the 10 MB line 2,000 times (up to ~20 GB scanned for a single 10 MB file).
- **Why it matters:** Searching a folder containing minified JS bundles, source maps, or large single-line JSON files can stall search worker threads dramatically.
- **Evidence:** Read `crates/search/src/lib.rs:297-335`. Static review only; did not run benchmarks.
- **Suggested fix:** Cache `last_line_end` across loop iterations: only re-run `memchr::memchr(b'\n', &bytes[m.start()..])` when `m.start() >= last_line_end`. Also combine with Finding #9 to sniff the first `BINARY_SNIFF_LEN` bytes before reading the rest of a file so large binary files are skipped early.
- **Test / measurement:** Benchmark `search_bytes` on a 5 MB single-line string containing 2,000 matches (before vs. after caching `line_end`).

### 12. `FileTree::rebuild_rows` clones every `Entry` (including `PathBuf`) on every folder update; `forget_missing` is O(gone × dirs)

- **Kind:** performance
- **Severity:** medium
- **Where:** `crates/workbench/src/file_tree.rs:283-286` (`forget_missing`) and `326-365` (`rebuild_rows`, `push_children`)
- **What happens:**
  - `Row::Entry` stores an owned `Entry` (containing a `PathBuf`, `SharedString`, `bool`, `FileIcon`). Every time *any* subfolder finishes loading, expands, collapses, or starts/ends an edit, `rebuild_rows` traverses the entire expanded tree and clones every `Entry` — heap-allocating a `PathBuf` copy for every single visible/expanded file.
  - `forget_missing` loops `for path in gone` and runs `self.children.retain(|k, _| !k.starts_with(&path))` and `self.expanded.retain(...)` inside the loop — scanning the whole `HashMap` and `HashSet` once per deleted folder.
- **Why it matters:** With 100,000 expanded entries in the Explorer, each single folder refresh allocates and frees 100,000 `PathBuf`s. Deleting a folder tree or switching git branches with hundreds of removed subdirectories triggers quadratic map scans on the UI thread.
- **Evidence:** Read `crates/workbench/src/file_tree.rs:76-82, 267-366`. Static review only; did not run benchmarks.
- **Suggested fix:** Change `Entry` inside `children` / `Row::Entry` to `Arc<Entry>` (making `rebuild_rows` a pointer+refcount bump instead of a `PathBuf` heap allocation per row). In `forget_missing`, collect `gone` into a `HashSet<PathBuf>` and do a single `retain` pass over `children` and `expanded` checking `k.ancestors().any(|a| gone_set.contains(a))`.
- **Test / measurement:** Measure `rebuild_rows` time and allocation count on a tree with 100,000 entries and `forget_missing` with 1,000 deleted subdirectories.

### 13. `EditorElement::prepaint` re-runs highlights and text shaping every frame, mixes pixels with columns in indent guides, and allocates `HashMap`s when diagnostics are empty

- **Kind:** performance
- **Severity:** medium
- **Where:** `crates/editor/src/element.rs:1022-1035` (`line_colors`), `1054` (indent guide loop), `1098-1116` (`problem_notes`), `1219-1275` (row `DisplayLine` / `colors_for` / `shape`)
- **What happens:**
  1. Unlike `minimap` and `sticky` in the same file (`element.rs:942, 1464`), visible-line syntax highlights (`line_colors`) and shaped lines (`DisplayLine` + `colors_for` + `dl.runs` + `shape`) are not cached across frames. Every repaint — including cursor blinks (2×/sec) and hover changes — re-queries tree-sitter and re-allocates and re-shapes every visible row.
  2. Line 1054 loops `for level in 0..deepest.min(visible_cols + scroll.x as usize)`, comparing indent `level` against `scroll.x` in **pixels** instead of columns, and starting at `0` instead of the first visible indent level.
  3. Lines 1098-1102 allocate `problem_notes` (and `by_line` when `problems_after_lines()` is on) as `HashMap`s on every frame even when `visible_diags.is_empty()`.
- **Why it matters:** Unnecessary CPU/allocation work on every idle cursor blink and mouse hover, plus wasted iterations on deeply indented lines scrolled horizontally.
- **Evidence:** Read `crates/editor/src/element.rs:416-440, 1018-1118, 1205-1285, 1455-1505`. Static review only; did not run benchmarks.
- **Suggested fix:** Guard `problem_notes`/`by_line` with `if !visible_diags.is_empty()`. Fix the indent-guide loop bounds to `first_level..deepest.min(last_level)` computed in columns from `scroll.x / (size_of_level as f32 * char_width)` and `text_width`. Add a small per-editor cache for `line_highlights` and shaped rows keyed by `(editor.version, syntax_parsed, theme_generation, first_row..last_row, font_size, tab)`.
- **Test / measurement:** Measure CPU usage during idle cursor blinking on a 5,000-line Rust file with inlay hints enabled before and after caching.

### 14. `findFiles` in `api.cjs` uses `Array.prototype.shift()` (O(n²))

- **Kind:** performance
- **Severity:** low
- **Where:** `crates/extensions/host/api.cjs:485` (function `findFiles`)
- **What happens:** The BFS loop calls `const folder = folders.shift()` on a plain JS array while scanning up to `MOST_FILES = 200_000` entries.
- **Why it matters:** On wide repositories (thousands of subdirectories), repeated `shift()` shifts the remaining array on every directory popped.
- **Evidence:** Read `crates/extensions/host/api.cjs:476-498`. Static review only; did not run benchmarks.
- **Suggested fix:** Use an index cursor (`let head = 0; while (head < folders.length && ...) { const folder = folders[head++]; }`).
- **Test:** Call `findFiles` on a synthetic tree with 10,000 sibling folders and compare elapsed time.

### 15. `save_custom_for` passes up to 64 MB files as base64 strings through JSON-RPC on the UI thread

- **Kind:** performance
- **Severity:** low
- **Where:** `crates/workbench/src/workspace/custom_editors.rs:582-624` (`save_custom_for`) and `crates/extensions/host/custom.cjs:222`
- **What happens:** Saving a 64 MB custom document base64-encodes it to an ~85 MB string inside JSON-RPC, deserializes it into a `serde_json::Value`, moves/clones it into `Ask::SaveCustom` on the UI thread, and then decodes it into a 64 MB `Vec<u8>` on a background thread.
- **Why it matters:** Causes a ~250–300 MB transient memory spike and noticeable UI-thread allocation/free cost when saving large binary files (e.g., images, archives) in a custom editor.
- **Evidence:** Read `custom.cjs:222`, `custom_editors.rs:34, 582-624`, and `language_servers/host.rs:527`. Static review only; did not run benchmarks.
- **Suggested fix:** Consider streaming binary saves via a temporary file inside the extension's writable storage directory (or a bounded side-channel pipe) that the editor validates and atomically moves into place, or at minimum avoid keeping the full `serde_json::Value` copy alongside `Ask::SaveCustom`.
- **Test:** Profile peak RSS when saving a 32–64 MB custom document.

---

## Verified Clean (Checked, No New Issue Found)

To avoid redundant effort by future reviewers, these areas were traced end-to-end and held up cleanly:

- `open_for_extension` (`crates/workbench/src/workspace/extension_host.rs:1086`): calls `text::normalize_path(&path)` (`crates/text/src/paths.rs:13`), which calls `std::fs::canonicalize` before checking `path.starts_with(root)`. (So symlinks to existing files outside `root` are properly refused.)
- `Package::unpack` (`crates/extensions/src/package.rs:116-171`): enforces `plain_path`, rejects symlinks, refuses collisions with `File::create_new`, and caps actual decompressed bytes with `.take(limit + 1)`.
- `js_debug::install` (`crates/extensions/src/js_debug.rs`): pins SHA-256 before unpacking, rejects symlinks/hardlinks/pax/devices/base-256 sizes, validates paths strictly, and swaps atomically.
- `git/src/copies.rs` (`check`): validates that a copy's `.git` file still points to a direct child of the parent repo's `worktrees` directory before running git in it, and deletes copies with `fileops::delete_permanently` without following links.
- `agent/src/policy.rs`: `Ask` mode denies all writes/executes regardless of session grants; `Execute` session grants match the exact `(tool, input)` JSON value only.
- `crates/pages` (`page.js`, `windows.rs`, `site.rs`, `limits.rs`): random 128-bit per-load mark guards `u` and `r` messages, `Reflect.apply` and `UserActivation.prototype.isActive` getter are captured before page scripts run, `chrome.webview` is locked to `undefined`, service workers are rejected, `Target::Elsewhere` returns 403 when `!network`, and `ALONE_POLICY` + Chromium proxy/host-resolver flags are applied on non-network pages.
- `crates/workbench/src/extension_secrets.rs` and `crates/secrets/src/lib.rs`: length-prefixed SHA-256 namespacing separates `(extension_id, access, key)`, no plaintext fallback, and `Secret` redacts `Debug` and strips error payloads that could contain secret bytes.
- `crates/run-helper/src/main.rs` and `crates/procs/src/lib.rs`: absolute paths only, argument arrays, relative `PATH` entries ignored, control characters stripped from displayed names.
- `crates/plugin-host/src/run.rs`: WASM epoch interruption, `StoreLimits` (128 MB), bounded file/folder read counts and bytes, `Confined` path checks.
- `crates/agent-providers/src/client.rs`: HTTPS-only (plain HTTP restricted to loopback), no redirects (prevents key leakage), no URL credentials/query/fragment, platform TLS verifier, bounded stream/error reads.
