# Editor Engine Research

## Decision in one line

**Build a small, UI-free `text` crate on top of `ropey` and `tree-sitter`, using a change-set + selection-set model.** Do not adopt a whole external engine, and do not write a rope from scratch.

## Options considered

| Option | License | Verdict |
|---|---|---|
| **ropey + our own change sets** | MIT | **Chosen.** Mature rope; we own the editing model that agents, LSP and multi-cursor all depend on |
| Zed's `text` / `rope` / `multi_buffer` crates (SumTree, CRDT) | **GPL-3.0** ([Zed repo](https://github.com/zed-industries/zed)) | **Rejected.** Best-in-class design, but GPL code cannot be copied into a permissive project. Study the design, don't copy the code |
| `helix-core` (rope, `ChangeSet`, `Transaction`, `Selection`) | **MPL-2.0** ([Debian copyright](https://sources.debian.org/src/hx/25.01.1-4/debian/copyright)) | **Strong design reference.** MPL is file-level copyleft, so using it as a dependency is allowed, but it carries Helix-specific assumptions (modal editing, its config and grammar loader). We re-implement the same concepts in a small crate |
| xi-editor / xi-rope | Apache-2.0 | **Rejected.** Project archived. Its lesson (async, multi-process editor core) mostly showed that complexity outweighed the benefit |
| `cosmic-text` editor | MIT/Apache | **Rejected** for the core. Built for general text editing, not code (no change sets, no tree-sitter integration) |
| Write our own rope | — | **Rejected.** Ropey is proven; a rope is hard to get right and gives no product advantage |

## The model

```
Buffer      = Rope + version counter + line-ending/encoding metadata
ChangeSet   = ordered list of Retain(n) / Delete(n) / Insert(text)   (positions in chars)
Transaction = ChangeSet + selection after + origin (user / agent:<id> / lsp / undo)
SelectionSet= sorted, non-overlapping Vec<Selection{anchor, head, goal_col}>, one primary
History     = undo tree of Transactions (inverse ChangeSets), grouped by time and origin
```

Why change sets instead of today's rope snapshots:

- **Multiple cursors:** one keystroke becomes one change set with an edit at each cursor. Selections are mapped through it.
- **AI agents:** an agent's edit is a transaction with `origin = agent:<id>`. The UI can show exactly what the agent changed, and "undo this agent's changes" becomes possible.
- **LSP:** text edits from formatting and code actions arrive as ranges; change sets apply them atomically and keep cursors stable.
- **Incremental parsing:** each change maps directly to a tree-sitter `InputEdit`, which is already how `syntax.rs` works.
- **Collaboration later:** change sets are the input to OT/CRDT layers if we ever add them.

Rope snapshots stay useful for rendering and background work: a snapshot is an O(1) clone that a background thread can read while the user keeps typing.

## Feature-by-feature

| Feature | Approach |
|---|---|
| Unicode | Grapheme-aware movement with `unicode-segmentation`; width via `unicode-width`. Today's prototype moves by `char` (a known defect) |
| Multiple cursors | Selection set + change sets (above). Ctrl+D "add next match", Alt+click, column selection |
| Undo/redo | Undo tree of inverse change sets, grouped by idle time. Each group records origin |
| Search/replace | Regex over rope chunks with `regex-automata` (streams across chunk boundaries, no full-text copy). Project-wide search uses ripgrep's crates, see [SYSTEM_SERVICES_DESIGN.md](SYSTEM_SERVICES_DESIGN.md) |
| Syntax highlighting | tree-sitter queries on the visible range (already built). Add **injections** (JS in HTML, code blocks in Markdown) and move parsing to a background thread with snapshot + version checks |
| Semantic highlighting | Layered on top from LSP semantic tokens |
| Code folding | tree-sitter "fold" queries for structure, LSP folding ranges when available. Requires a **display map**: buffer rows ≠ screen rows |
| Soft wrap | Also part of the display map |
| Minimap | Low priority. Render tree-sitter colors as 1-px lines into a cached texture |
| Diff rendering | `imara-diff` (Apache-2.0/MIT) for line diffs, word diffs within changed lines. Needed for agent review, git and merge views |
| Very long lines | Shape only the visible horizontal slice of lines over a threshold (e.g. 10,000 chars). Never disable highlighting outright the way VS Code does above its limits |
| Large files | Ropey loads the whole file. For files over a threshold (e.g. 256 MB), open a **read-only, memory-mapped viewer** with a line index built in the background. Editing multi-GB files is out of scope |

## The display map (new, required)

Folding, soft wrap, inlay hints (LSP type annotations shown inline) and inline AI suggestions all make "what's on screen" differ from "what's in the buffer". Zed solves this with a stack of maps (inlay → fold → tab → wrap). We need a simpler version of the same idea:

```
Buffer rows/cols  →  FoldMap  →  InlayMap  →  WrapMap  →  Display rows/cols
```

Each layer translates positions both ways. Rendering, mouse hit-testing and cursor movement all go through it. This is the largest piece of new engine work and should be designed before folding or inlay hints are built.

## Threading

- **UI thread:** applies transactions to the buffer (fast, O(log n)), paints.
- **Background:** tree-sitter reparse on a snapshot, search, diff, LSP sync. Results carry the buffer version they were computed for; stale results are discarded or mapped forward.

## Unknowns that need prototypes

1. Selection-set + change-set editing with 1,000 cursors on a 50,000-line file: does every keystroke stay under one frame (8 ms at 120 Hz)?
2. Background reparse latency vs. highlight flicker: how long can colors lag behind typing before it looks wrong?
3. Memory-mapped viewer on Windows for a 2 GB log file: time to first screen.
