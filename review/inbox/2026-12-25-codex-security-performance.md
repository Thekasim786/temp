# Independent security and performance review

Independent static security and performance review. Existing inbox reports were checked for overlap. No application, tests or benchmarks were run. This is not a complete release audit.

## Coverage and verification

- Traced confinement and file operations, Windows sandbox setup and command cleanup, process launching, Git worktrees, agent tools and permissions, provider HTTP and streaming, credential storage, JSON-RPC, MCP cancellation, plugins and their host.
- Traced the extension host bridge, Node host permissions and API, language-server host requests, web pages and limits, workspace edits, task and launch configuration, Run Code, saving, search and diff paths.
- Examined editor rendering and display mapping, syntax parsing, file-tree loading and rendering, and session storage. Existing reports already cover some findings in these areas.
- Ran `cargo metadata --locked --offline --no-deps --format-version 1` (30 workspace packages) and `cargo fmt --all -- --check` (passed). Formatting does not validate behavior.
- Checked tracked filenames for common credential files and private-key extensions, and searched repository text for common PEM private-key headers. No matches. This is not a comprehensive secret scan.
- Coverage is risk-based. Remaining gaps include exhaustive review of all UI actions and platform-specific implementations, all parser inputs, and end-to-end trust boundaries. Windows behavior and performance impacts need runtime validation. No release approval is implied.

## Findings

### Project configuration reads can exceed their declared limits

- **Kind:** security
- **Severity:** medium
- **Where:** `crates/workbench/src/workspace/tasks.rs:227` (`read_tasks_json`), `crates/workbench/src/debugger.rs:511` (`read_launch`)
- **What happens:** Both check metadata length and then call `read_to_string` without a read limit. A file replaced or grown after the check can allocate arbitrarily more than the configured maximum. On Unix a named pipe with reported length zero can also block the read indefinitely.
- **Why it matters:** A hostile or concurrently modified project can exhaust memory or tie up background workers when task or launch configuration is read. The task and launch flows have trust gates; this is not evidence of automatic code execution on opening a folder.
- **Evidence:** Follow the metadata checks through the reads at tasks.rs:238 and debugger.rs:522. Static inspection only.
- **Suggested fix:** Open once, inspect the opened handle for a regular file, and read at most the limit plus one byte before parsing. Consider platform-specific nonblocking handling for special files, since opening a FIFO itself can block.
- **Test:** Replace or grow a configuration after the initial check and assert bounded rejection. On Unix test a FIFO using a timeout.

### Workspace replace can overwrite a change made during replacement

- **Kind:** data-safety
- **Severity:** medium
- **Where:** `crates/search/src/lib.rs:461` (`replace_in_file`), `crates/text/src/document.rs:213` (`save_to`)
- **What happens:** The replacement reads the file, transforms its snapshot and saves without checking `disk_status`. Another process can edit the file between open and save. Atomic rename replaces that newer content.
- **Why it matters:** Replace in Files can silently discard an external edit. The editor's normal save path checks disk status, but the disk replacement path bypasses that check.
- **Evidence:** `replace_in_file` calls `Document::open` then `doc.save_to` at line 475. `save_to` writes directly. Compare `crates/editor/src/editor.rs:3169`. Static inspection only.
- **Suggested fix:** Recheck the captured disk identity and modification state before replacing, report conflicts and leave the file untouched. A check alone still leaves a small race, so document the remaining limitation or use stronger platform-specific coordination.
- **Test:** Modify a file between reading and committing a replacement and assert the external content survives.

### Search previews repeatedly scan whitespace before each match

- **Kind:** performance
- **Severity:** medium
- **Where:** `crates/search/src/lib.rs:359` (`preview`)
- **What happens:** `cut` scans `bytes[line_start..from]` for every match. A long line with millions of leading spaces and many matches immediately after them repeatedly scans the same whitespace prefix.
- **Why it matters:** Search workers can spend time proportional to prefix length times match count. This remains even if the previously reported forward scan for line endings is fixed.
- **Evidence:** `search_bytes` calls `preview` for each match and line 376 scans from the line start. Static inspection only; no timing measured.
- **Suggested fix:** Track the first non-whitespace position of the current line once and compare it with `from`. Preserve behavior on multiline matches and invalid UTF-8.
- **Test:** Search a single line containing a multi-megabyte whitespace prefix followed by many short matches. Benchmark increasing prefix length and match count independently.

### Diff limits do not bound the current document's byte size

- **Kind:** performance
- **Severity:** medium
- **Where:** `crates/text/src/line_diff.rs:88` (`line_changes`), `crates/editor/src/buffer.rs:528` (`schedule_diff`)
- **What happens:** The diff checks line counts but converts the whole current rope to a string at line 94 without a byte limit. A very large single-line document passes the line count check. Scheduled comparisons can repeat this allocation after edits.
- **Why it matters:** A large minified or generated file can create substantial temporary memory pressure and background CPU work even with the existing line limit.
- **Evidence:** Follow `schedule_diff` into `line_changes` and its `InternedInput` construction. Static inspection only; no benchmark run.
- **Suggested fix:** Add a byte budget for the current rope and base before materialization, and expose an unavailable comparison state when exceeded. Consider cancellation of already-running comparisons.
- **Test:** Compare a rope with a single line exceeding the byte budget and verify it is rejected before flattening.

### Closed-file language-server edits can overwrite newer disk contents

- **Kind:** data-safety
- **Severity:** medium
- **Where:** `crates/workbench/src/workspace/apply_edit.rs:420` (`on_disk`), `:274` (save loop)
- **What happens:** Preparation reads and modifies closed files in memory. The application may then wait for a user confirmation before saving those snapshots. The save loop does not check whether the files changed meanwhile.
- **Why it matters:** An external editor or build can change a file while the confirmation is open. Applying the edit can silently replace that change.
- **Evidence:** Follow `prepare` through `on_disk`, the confirmation at line 184 onward, then `doc.save_to` at line 278. `save_to` itself does not check disk status. Static inspection only.
- **Suggested fix:** Check each snapshot's disk state immediately before saving and report conflicts. Account for the remaining check-to-write race and avoid running dependent file operations after a conflict.
- **Test:** Change a closed file while the confirmation is pending and verify that the newer content survives.

### Interrupted sandbox commands skip project permission restoration

- **Kind:** data-safety
- **Severity:** medium
- **Where:** `crates/sandbox/src/windows/run.rs:100` (`run_with`), `crates/sandbox/src/windows/inside.rs:110` (`serve`)
- **What happens:** On timeout or cancellation the caller terminates the helper. The helper's `reopen` and `clear_homes` calls occur after `start` returns, so terminating it bypasses those calls. The caller's `project.clean` performs different cleanup.
- **Why it matters:** A command that created directories with private permissions can leave them inaccessible to the user after interruption. Temporary home files may also remain.
- **Evidence:** Static trace from the termination branch in `run_with` to the post-command cleanup in `serve` and `Project::clean`. Windows behavior has not been tested.
- **Suggested fix:** Arrange recovery after interruption through a trusted cleanup path, preserving the account permissions needed to restore affected directories. Ensure cleanup cannot follow untrusted links.
- **Test:** In a disposable Windows test environment, cancel a command after it creates a private directory and verify that the user can access it and temporary homes are cleaned.

### Applying workspace edits scans open tabs for each file

- **Kind:** performance
- **Severity:** medium
- **Where:** `crates/workbench/src/workspace/apply_edit.rs:360` (`prepare`)
- **What happens:** `is_open` linearly searches `open_paths` for each planned file. A large workspace edit with many open tabs repeats the same comparisons.
- **Why it matters:** Preparation can spend O(files × open tabs) time on path comparisons, especially during a workspace-wide rename.
- **Evidence:** `is_open` uses `open_paths.iter().any` and is called while partitioning `plan.edits`. Static complexity assessment only, no benchmark.
- **Suggested fix:** Build a set of normalized open paths once for the preparation pass, retaining the existing path equality rules.
- **Test:** Benchmark preparation with increasing tab and edited-file counts, including files not open in any tab.

### Run Code copies the entire selection before checking its size

- **Kind:** performance
- **Severity:** medium
- **Where:** `crates/workbench/src/workspace/run_code.rs:27` (`run_code`)
- **What happens:** The selection is converted to a string on the window thread before its length is compared with `MAX_SELECTION_BYTES`. Selecting a large document can allocate a large buffer even though the command will reject it.
- **Why it matters:** A large selection can pause the editor and temporarily increase memory use when Run Code is invoked.
- **Evidence:** Follow `e.rope().slice(range).to_string()` to the subsequent size check. Static inspection only.
- **Suggested fix:** Check the rope slice's byte length before copying it. Only materialize accepted selections.
- **Test:** Invoke the selection preparation with a rope slice above 1 MB and verify it is rejected before conversion.

### Agent file reads use a metadata check followed by an unbounded read

- **Kind:** security
- **Severity:** medium
- **Where:** `crates/agent/src/tools/files.rs:49` (`read_bytes`)
- **What happens:** The function checks metadata against 8 MB, then calls `fs::read`. A file that grows or is replaced between those operations can exceed the intended limit. The later binary check does not limit the allocation.
- **Why it matters:** A concurrently modified workspace can cause an agent tool to consume excessive memory.
- **Evidence:** Follow the metadata check to `fs::read` at line 64 and its use by read and edit tools. Static inspection only.
- **Suggested fix:** Read from a single opened regular-file handle with `take(MAX_FILE_BYTES + 1)` and reject excess bytes. Keep the existing path confinement checks.
- **Test:** Grow the file after opening it and verify the read never consumes more than the limit plus one byte.

### Cancelling an MCP call releases its slot before the worker ends

- **Kind:** security
- **Severity:** medium
- **Where:** `crates/agent-cli/src/mcp.rs:232` (`message`), `:320` (`call`)
- **What happens:** A cancellation removes the request from `calls` immediately, although the worker may still be running. Repeated calls and cancellations can exceed the eight-worker limit. If the same ID is reused before the old worker finishes, its completion can remove the new call's entry and send the old answer under that ID.
- **Why it matters:** An MCP client can accumulate workers and plugin processes, or receive a response belonging to an earlier request.
- **Evidence:** Cancellation removes the entry at line 234. The worker later removes by key at line 342 without checking which invocation owns it. Plugin cancellation is cooperative through `plugins::call`. Static inspection only.
- **Suggested fix:** Keep a running-worker slot until the worker actually exits. Track cancellation separately, and use a unique invocation token when removing a request. Reject reuse of an ID until its previous worker finishes.
- **Test:** Hold a mock tool after cancellation, reuse its ID, then release the old call. Verify no stale response and that cancelled workers count toward the concurrency limit.

### Limited extensions can invoke Save All without an active user command

- **Kind:** security
- **Severity:** medium
- **Where:** `crates/workbench/src/workspace/extension_host.rs:98` (`may_run`), `:843` (`Ask::Command`), `:955` (`Ask::SaveAll`), `crates/workbench/src/workspace.rs:2337` (`save_all`)
- **What happens:** The command allowlist accepts the prefix `workbench.action.files.save`, including `workbench.action.files.saveAll`. The command handler dispatches it without checking `acting` or `full`. The dedicated Save All request checks `trusted_now`.
- **Why it matters:** A limited extension can request saving all dirty named documents, including ones outside its project, while the user is not running its command. Saving changes on disk can affect work the user intended to keep unsaved.
- **Evidence:** The Node API forwards allowed command IDs to `knurl/command` in `crates/extensions/host/api.cjs:588`. The Rust handler builds and dispatches the action. The keymap maps the ID to `workspace::SaveAll`, whose handler calls `save_if_dirty` across all tabs. Static trace only.
- **Suggested fix:** Use exact IDs for sensitive commands and apply the same authorization checks to command dispatch as to dedicated requests. Require an active user command or explicit confirmation for Save All from limited extensions.
- **Test:** Send `knurl/command` with the Save All ID from a limited host while `acting` is false. Verify that dirty files remain unsaved and no save action is dispatched.

### Helper output joins can outlive the command timeout

- **Kind:** performance
- **Severity:** medium
- **Where:** `crates/workbench/src/child_process.rs:45` (`run_to_end`), `:109` (`try_wait`), `crates/procs/src/lib.rs:57` (`attach`), `:190` (`job_for`)
- **What happens:** On Windows a process is spawned before it is assigned to a job. A descendant started in that interval can retain the output pipes outside the job. Job creation or assignment failure also silently leaves no job. Once the root exits, the code kills the tracked tree and synchronously joins pipe threads without a deadline.
- **Why it matters:** A descendant holding a pipe open can keep the helper future blocked past its limit. Depending on the executor, this can stall other background work. The Windows race has not been reproduced.
- **Evidence:** `run_to_end` joins the writer and readers after `try_wait` returns. `ProcessTree::kill` falls back to killing the root when there is no job. Static inspection only.
- **Suggested fix:** Arrange job assignment before the child can execute where practical, surface assignment failures, and ensure pipe completion has a deadline independent of root exit. Avoid blocking executor threads on joins.
- **Test:** Use a disposable Windows helper that starts a descendant retaining stdout and exits. Exercise job assignment failure and confirm the future returns within its deadline.

### Agent reads bypass the file limit for open documents

- **Kind:** performance
- **Severity:** medium
- **Where:** `crates/workbench/src/workspace/agent_files.rs:73` (`agent_read`)
- **What happens:** The 16 MB check applies only to the disk branch. If the file is open, the background task flattens the entire rope to a string before extracting the requested line window. Even a one-line request can copy a much larger document.
- **Why it matters:** A large open document can create substantial memory pressure. Multiple permitted concurrent requests can repeat the allocation. The selected result can also be large when no line limit is supplied.
- **Evidence:** `agent_read` returns through `window_of(rope)` before reaching the metadata check. The same closure calls `rope.to_string()` before `acp::files::line_window`. Static inspection only.
- **Suggested fix:** Enforce a byte budget for open documents too, or extract the requested line range directly from the rope with an explicit output byte limit. Preserve the current handling of unsaved text.
- **Test:** Open a document over 16 MB, request one short line through ACP, and verify the operation rejects it or copies only the requested bounded range.

### ACP file writes bypass the permission prompt

- **Kind:** security
- **Severity:** high
- **Where:** `crates/workbench/src/agent_panel.rs:1676` (`WriteTextFile`), `:1730` (`decide_permission`), `crates/workbench/src/workspace/agent_files.rs:118` (`agent_write`)
- **What happens:** A connected ACP agent can send `fs/write_text_file` directly for a path in its session root. The handler rejects the read-only role, then calls `agent_write` without requiring a matching permission approval or an active turn. The separate `session/request_permission` flow does not authorize this write.
- **Why it matters:** A user who chose a role that asks before editing can have a file changed without being asked. The editor still confines paths and refuses to overwrite dirty editor buffers. An external agent process may already have OS-level access to the same files, so this is an editor authorization bypass, not an OS sandbox escape.
- **Evidence:** `acp::connection::decode` accepts the write request, `WriteTextFile` checks session identity and `Role::Reads`, then `agent_write` saves the supplied content. `Role::Works { freely: false }` asks through `decide_permission` for permission requests, but the write handler never requires one. Static inspection only.
- **Suggested fix:** Bind write authorization to the current session and an approved operation with a defined path and content scope. Reject unsolicited writes and writes after a turn stops. If ACP cannot reliably correlate a write with an approval, prompt for the write itself or disable client-side writes for that mode.
- **Test:** Use a fake ACP agent that sends a write without a permission request in the ask-before-editing role. Verify the file remains unchanged, including when no turn is active. Test the explicitly approved path separately.
