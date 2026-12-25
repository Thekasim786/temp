#!/usr/bin/env bash
# Enforces the crate rules in docs/architecture/REPOSITORY_ARCHITECTURE.md:
# crates below the UI layer must not depend on gpui, so the buffer, parsing and
# (later) the AI agent runtime stay usable without a window.
set -euo pipefail
cd "$(dirname "$0")/.."

# Crates that must stay UI-free. Add new ones (project, lsp, agent, ...) here.
ui_free=(text syntax settings search fileops terminal jsonrpc lsp procs git dap agent-providers agent secrets agent-cli run-helper tasks extensions plugins plugin-host session sandbox pages)

status=0
for crate in "${ui_free[@]}"; do
    # Captured first so a failing `cargo tree` stops the script (set -e) instead
    # of looking like "no gpui found".
    tree=$(cargo tree -p "$crate" -e normal --prefix none)
    if grep -q '^gpui' <<<"$tree"; then
        echo "error: crate '$crate' depends on gpui; it must stay UI-free" >&2
        status=1
    fi
done

# Only the app binary may depend on the workbench.
for manifest in crates/*/Cargo.toml; do
    crate_dir=$(dirname "$manifest")
    if [[ "$crate_dir" != crates/app && "$crate_dir" != crates/workbench ]] \
        && grep -q '^workbench' "$manifest"; then
        echo "error: $manifest depends on workbench; only crates/app may" >&2
        status=1
    fi
done

[[ $status -eq 0 ]] && echo "dependency rules: ok"
exit $status
