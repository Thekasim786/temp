# Independent audit — findings outside `REVIEW_GUIDE.md`

Auditor: Qwen · Date: 2026-12-25 · Branch `main` @ `7036f3db`

This file is **not** a walkthrough of `docs/REVIEW_GUIDE.md`. It records what a
second pass found on its own, in crates and code paths the guide's project map
does not single out, plus the areas that were audited and held up so that the
next reviewer does not have to repeat them.

Method: source reading only. This sandbox has no `cargo`/`rustc`, so nothing was
compiled or run; every "evidence" line below says exactly what was done instead.
Where a claim depends on the behaviour of a pure text algorithm, the algorithm was
re-implemented line for line in Python and executed — that is noted per finding.

Severity follows `review/README.md`: critical = outside input runs code, leaks a
secret or destroys data with no user action; high = the same needing a plausible
action, or confinement/permission that can be bypassed; medium = wrong behaviour,
narrow data risk, missing limit; low = quality, minor inefficiency, missing test.

---

## Findings

### 1. Removing a setting leaves a stray comma when a comment sits between the value and its separator — the editor then writes a `settings.json` it cannot read back

**Kind:** data-safety
**Severity:** medium
**Where:**
- `crates/settings/src/jsonc.rs:230` — `comma_after` (the defect)
- `crates/settings/src/jsonc.rs:265` — `remove`, which trusts `comma_after`
- reached from `set_member` (`:303`, the `None` arm), `remove_items` (`:359`)
- written to disk by `crates/settings/src/lib.rs:521` (`Settings::update` → `set_member(.., None)`) → `edit_config_file` `:241` → `write_config_file` `:212`
- same path for keybindings: `crates/keymap/src/user.rs:124,152,163`

**What happens.** `comma_after(text, end)` looks for the `,` that separates an
entry from the next one. It scans the **original** text and skips only ASCII
whitespace:

```rust
let i = skip_ws(s, end);          // stops at the first non-space byte
(s.get(i) == Some(&b',')).then_some(i)
```

A comment starts with `/`, which is not whitespace, so `skip_ws` stops on it and
`comma_after` returns `None`. `remove` then believes there is no comma after the
entry, and — for any entry that is not the last one — takes neither separator
away. The comma is left in place, in front of nothing.

Minimal repro, `set_member(text, "a", None)`:

```jsonc
// in
{
  "a": 1 /* keep this */, "b": 2
}

// out
{
   /* keep this */, "b": 2
}
```

The result is not valid JSONC: after comments are blanked it reads `{ , "b": 2 }`,
and `strip` only blanks a comma when the **next** significant character closes a
container (`jsonc.rs:66-72`), so this leading comma survives and
`jsonc::parse` fails.

The same happens with a line comment whose comma is on the following line
(`"a": 1 // note` `, "b": 2`), and with array documents through
`remove_items`, which is what edits `keybindings.json`.

**Why it matters.** `edit_config_file` writes the edited text back atomically and
takes **no backup** (`crates/settings/src/lib.rs:208-213`). The user's settings
file is therefore replaced by a file the editor itself rejects; on the next start
the file is reported broken and every setting in it is gone from the UI until the
user repairs the file by hand. The data is recoverable (the stray comma is the
only damage, and the comment text is preserved), but the editor has silently
destroyed its own configuration, which is the one file it is supposed to treat as
precious. A settings file with a trailing `// why I chose this` next to a value is
common in hand-edited `settings.json`.

**Evidence.** Not executed against the crate. The functions `strip`, `skip_ws`,
`string_end`, `value_end`, `container`, `comma_after` and `remove` were ported to
Python from the Rust source and run over generated JSONC documents. Removing one
key from each produced invalid output in every case where a comment separated the
value from its comma, for example:

| input | output | parses |
|---|---|---|
| `{"a": 1, "b": 2}` | `{"b": 2}` | yes |
| `{"a": 1, "b": 2,}` | `{"b": 2,}` | yes (trailing comma blanked) |
| `{"a": 1, // c` `"b": 2}` | `{"b": 2}` | yes |
| `{"a": 1 /*c*/, "b": 2}` | `{ /*c*/, "b": 2}` | **no** |
| `{"a": 1 /*c*/,   "b": 2}` | `{ /*c*/,   "b": 2}` | **no** |

The existing tests do not cover this shape. `set_member_keeps_comments`
(`:398`) and `set_member_handles_trailing_comma_empty_and_blank` (`:428`) both put
the comment **before** the comma (`"a": 1, // keep`), which is the one arrangement
`comma_after` handles; the test at `:421` removes the **last** entry, which never
needs the comma after it.

**Suggested fix.** Search for the separator in `stripped`, not in `text`: `strip`
already replaced every comment with spaces at identical byte offsets, so the comma
is visible there and nothing inside a comment can be mistaken for one — which was
the original reason for the `/` check. `remove` and `append` both have `stripped`
in scope (`set_member` computes it at `:311`, `remove_items` at `:368`); pass it
in and drop the "comments start with `/`" note from the doc comment.

**Test.**

```rust
#[test]
fn removing_an_entry_before_a_comment_takes_its_comma() {
    let text = "{\n  \"a\": 1 /* note */, \"b\": 2\n}";
    let out = set_member(text, "a", None).unwrap();
    assert_eq!(parse::<Value>(&out).unwrap(), json!({"b": 2}));
    assert!(out.contains("/* note */"));

    let text = "[\n  1 /* note */,\n  2\n]";
    let out = remove_items(text, |v| v.as_u64() == Some(1)).unwrap();
    assert_eq!(parse::<Vec<Value>>(&out).unwrap(), vec![json!(2)]);
}
```

---

### 2. `spans_lines` does not recognise `(?s)` or escaped newline spellings, so regex matches that cross a line break are silently dropped

**Kind:** correctness
**Severity:** low
**Where:** `crates/search/src/in_document.rs:15-29` (`spans_lines`), used by
`Matcher::new` at `crates/search/src/lib.rs:79-81` and `pieces` at
`in_document.rs:47`.

**What happens.** The matcher searches the rope **line by line** unless the
pattern "may match across line breaks". That decision is a lexical scan of the
pattern: a literal `\n`/`\r`, or `\n`/`\r`/`\s`/`\W` after a backslash, sets the
flag. Three ways of writing the same thing are missed:

- `(?s)` — the dot-matches-newline flag, so `a.b` can match `a\nb`;
- `\x0a`, `\x0A`, `\u{a}`, `\u000a` — escape sequences for the line feed;
- a negated class with a newline in it, e.g. `[^x]`, when the pattern is used with
  the `s` flag elsewhere.

With `(?s)a.b` in a document containing `a\nb`, `spans_lines` returns `false`,
`pieces` hands the matcher each line separately, no line contains `a.b`, and the
find bar reports **no matches** — with no error and no hint that the pattern was
not searched as written. Replacing has the same outcome.

**Why it matters.** Silent wrong results from a search box are worse than an error:
the user concludes the text is not there. The heuristic is copied from VS Code's
 behaviour (the comment says so), and VS Code has the same gap, but this is a
correctness bug in the tool either way and it is cheap to close.

**Evidence.** Read the function; no execution. The three misses follow directly
from the `matches!(chars.next(), Some('n' | 'r' | 's' | 'W'))` arm, which looks at
the single character after the backslash only. The crate's own tests
(`in_document.rs:236-242`) assert the *positive* cases and `!spans_lines(r"\\n")`,
but nothing for `(?s)`.

**Suggested fix.** Treat a pattern as line-spanning when it contains `(?s)` or
`(?s:`, or `\x0a`/`\x0A`/`\u{a}`/`\u000a` (case-insensitively), or a `.` when the
`(?s)` flag is present. Cheapest correct option: if the pattern contains `(?`
followed by an `s` flag anywhere, return `true` — one extra string scan, and the
cost of the fallback is only that the whole rope is searched at once.

**Test.**

```rust
#[test]
fn the_dot_flag_spans_lines() {
    assert!(spans_lines(r"(?s)a.b"));
    assert!(spans_lines(r"a(?s:.*)b"));
    assert!(spans_lines(r"\x0a"));
    assert!(spans_lines(r"\u{a}"));
    assert!(!spans_lines(r"a\.b"));
}
```

plus an end-to-end case: a document `"x\ny"`, pattern `(?s)x.y`, expect one match.

---

### 3. A debug configuration that no longer exists silently starts a different one

**Kind:** correctness
**Severity:** low
**Where:** `crates/workbench/src/workspace/debug.rs:424`

**What happens.** When a launch configuration is requested by name (from the
drop-down's remembered selection, a keybinding, or a task), the code resolves the
name to an index and then falls back:

```rust
let at = chosen.and_then(|name| choices.iter().position(|c| c.name() == name));
let choice = if choices.is_empty() { fallback }
             else { Some(choices.swap_remove(at.unwrap_or(0))) };
```

`at` is `None` both when nothing was chosen **and** when the chosen name is not in
the list, and both collapse to index `0`. So if `launch.json` was edited and the
selected configuration renamed, pressing F5 starts the *first* configuration in
the file instead of saying the selected one is gone.

**Why it matters.** "Run the wrong thing" in a debugger is not destructive, but it
is confusing and can attach to or launch an unintended process. The `choices.is_empty()`
branch above already has the right idea — report "nothing to debug" — and the
missing-name case deserves the same treatment.

**Evidence.** Read only; no execution. The two `None` cases are visibly merged by
`unwrap_or(0)`.

**Suggested fix.** Split the cases: `chosen` = `Some(name)` and no match → show a
message ("The configuration `name` is no longer in launch.json") and return;
`chosen` = `None` → index 0.

**Test.** A `launch.json` with configurations `a` and `b`; ask for `c`; assert no
debug session starts and a message is shown.

---

## Audited and found sound

Listed so the next pass can skip them. Each was read in full, not grepped.

- **`crates/git/src/command.rs`** — argv passed to `Command` with no shell
  (`GIT_*` scrubbed from the environment, `GIT_TERMINAL_PROMPT=0`, `GIT_EDITOR=:`,
  `--literal-pathspecs`), output and stderr bounded. A branch or file name that
  begins with `-` cannot become an option.
- **`crates/tasks/src/command.rs`** — shell-line parsing for tasks: a bare program
  name is never looked up in the current directory, arguments are re-quoted per
  shell flavour, and `harmless` decides what may run without a prompt. No way
  found to turn a task's `args` into a second command.
- **`crates/search` / `crates/tasks/src/matcher.rs`** — both use the `regex`
  crate, which is linear-time and does not backtrack; `CompiledTooBig` is handled
  (`matcher.rs:142`) instead of panicking on a pathological pattern.
- **`crates/terminal/src/lib.rs:744`** — OSC 52 clipboard writes are hard-disabled
  (`Osc52::Disabled`), with a test at `:1280-1285`. A program running in the
  terminal cannot read the clipboard through an escape sequence.
- **`crates/ui/src/markdown.rs:759,806` and `crates/workbench/src/markdown_preview.rs:83`,
  `workspace/preview.rs:160,202`** — link schemes are limited to `http(s)` and
  `file`; `javascript:` and `data:` are refused; a `file:` link is re-resolved
  through `fileops::Confined` before it is opened, so `..` cannot leave the
  workspace.
- **`crates/dap/src/client.rs:347-363`, `crates/claude_code/src/tools.rs:310`,
  `crates/keymap/src/when.rs:283-284`, `crates/tasks/src/order.rs:76-77`,
  `crates/syntax/src/{embedded.rs:45,lexical.rs:462,languages.rs:57}`** — the
  `- 1` / slicing arithmetic around lines and columns is guarded (`is_empty`
  checks, `saturating_sub`, `get`); no off-by-one that reaches a slice bound.
- **`crates/lsp/src/uri.rs`** — `to_path` refuses non-`file` schemes, remote hosts
  (except Windows shares), `%00`, malformed escapes, and hosts containing
  `/ \ ?`; `decode` clamps to one byte. No traversal from a server-supplied URI;
  callers still confine the resulting path.
- **`crates/agent-cli/src/run_command.rs`** — the agent's `run_command` tool takes
  `argv: Vec<String>`, never a shell string, refuses NUL and over-long commands
  before the user is asked, and quotes every argument for display so one argument
  cannot be mistaken for two.
- **`crates/agent-providers/src/{client,error,sse}.rs`** — the API key is sent only
  in `x-api-key`/`authorization` and never logged; the stream (256 MiB), an error
  body (64 KiB), an SSE line (4 MiB) and an event (16 MiB) are all capped, and an
  error message is cut at 500 characters before it is shown.
- **`crates/workbench/src/workspace/extension_host.rs:98`** — the command
  allow-list for extensions is a fixed prefix list plus an explicit
  `contains("clipboard")` refusal, which is what keeps
  `editor.action.clipboardPasteAction` out of reach. None of the allowed prefixes
  starts a program: `editor.action.*` covers editing, folding, navigation and
  formatting with whatever the *user* configured (and extensions cannot change
  `editor.*` settings, `may_configure:120`).
- **`crates/editor/src/editor.rs:493-530,3169` and `buffer.rs:1040-1060`** — an
  external change to a clean file reloads it; to a dirty file it keeps the edits
  and says so; a save over a changed file requires a second, explicit save
  (`overwrite_armed`); the auto-save path re-checks `disk_status` on the writer
  thread.
- **`crates/workbench/src/workspace/watch.rs`** — event batches are de-duplicated
  and capped at 2 000 paths, above which a full rescan is requested instead of an
  unbounded list.
- **Non-test panics** — every `unwrap()`/`expect()`/`panic!`/`unreachable!`/direct
  index found by grepping the crates sits inside a `#[cfg(test)]` module.

---

## Caveats

- Nothing here was compiled or run: there is no Rust toolchain in this sandbox.
  Finding 1 is backed by a faithful re-implementation of the algorithm that was
  executed, not by the Rust code itself; the port is not in the repository.
- Findings 2 and 3 rest on reading alone. Both are small and the fixes are
  local, so a test is the cheapest way to confirm or refute them.
- This is a second pass over a large tree (30 crates, ~180k lines). Areas that
  were **not** re-read here and that still deserve one: the WASM plugin host's
  memory accounting beyond the byte caps, the extension host's Node-side
  `main.cjs` (`host.caller()` matches on stack substrings; `host.read(uri)` is
  unbounded when called with `options.full`), and the workspace-group layout
  arithmetic in `groups.rs`.
