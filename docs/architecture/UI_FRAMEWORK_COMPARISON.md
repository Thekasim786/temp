# UI Framework Comparison

*Researched 2026-12-16. Evidence levels: **Verified** = checked in source or official docs. **Reported** = secondary source. **Assumption** = needs a prototype.*

## The question

Which Rust-native UI framework can carry a full IDE: multiple editor groups, tabs, docks, an integrated terminal, a command palette, diff views, an AI agent dashboard, and extension-contributed views, on Windows, Linux and macOS, with editor-grade text and IME.

## What an IDE actually demands of a UI framework

Generic feature tables hide what matters. These six properties decide the outcome:

1. **Custom text rendering at 60–120 fps.** The editor surface is not a widget. It is a custom element that shapes and paints only visible lines, with per-glyph color runs. The framework must expose a low-level paint API with a fast text shaper and glyph cache.
2. **Platform text input (IME).** CJK input, dead keys and emoji pickers need the framework to implement each OS's text input protocol (TSF on Windows, NSTextInputClient on macOS, text-input-v3 / IBus on Linux) *and* let a custom element act as the input target.
3. **Retained, incremental UI at large scale.** An IDE has thousands of elements (file tree rows, tabs, diagnostics). Redrawing everything per frame on the CPU is too slow. Virtualized lists are mandatory.
4. **Accessibility.** Screen readers need an accessibility tree (AccessKit is the Rust standard).
5. **Low idle cost.** No redraw when nothing changes, no per-frame allocation storms.
6. **License compatible with a permissive open-source project.**

## Candidates

### GPUI (Zed) — **Recommended**

- **License:** Apache-2.0 (**Verified** in `gpui-0.3.0/Cargo.toml`).
- **Status:** Moved out of the Zed monorepo into its own repository on 2026-12-09, with version 0.3.0 on crates.io and docs at gpui.rs ([Zed blog](https://zed.dev/blog/gpui-own-repository), [AlphaSignal](https://alphasignal.ai/news/zed-spins-off-gpui-0-3-0-as-a-standalone-open-source-rust-ui-framework)). Platforms listed: macOS, Windows, Linux, web; iOS experimental (**Reported**).
- **Text:** Built for a code editor. `shape_line` with per-run colors, glyph atlas, `closest_index_for_x` / `x_for_index` hit-testing (**Verified**: our prototype uses these).
- **IME:** `EntityInputHandler` trait with UTF-16 ranges and marked text; works on Windows in our prototype (**Verified** for typing; real IME **untested**).
- **Accessibility:** GPUI 0.3 ships an `a11y.rs` example and pulls in `accesskit_windows` and `accesskit_macos` (**Verified** in the dependency lock). Coverage depth **unknown**.
- **Scale:** Zed itself is the proof: a full IDE with panes, docks, terminal, multibuffers and an agent panel runs on GPUI on all three desktop platforms.
- **Weaknesses:**
  - Pre-1.0 and one week out of the monorepo. Breaking changes are certain.
  - Sparse documentation. You learn from examples and Zed's source.
  - **No widget library.** Buttons, inputs, menus, docks, scroll bars and tree views must be built or borrowed. Zed's own `ui` and `workspace` crates are **GPL-3.0** ([Zed repo](https://github.com/zed-industries/zed)) and cannot be copied into a permissive project.
  - Priorities are set by Zed's product needs.

### Floem (Lapce)

- **License:** MIT. Reactive (signals) model, built for Lapce.
- **Status:** Latest published crate found is 0.2.0; repository activity was reported in mid-2026 ([docs.rs](https://docs.rs/crate/floem/latest), [ecosyste.ms](https://awesome.ecosyste.ms/projects/github.com%2Flapce%2Ffloem)) (**Reported**). No 2026 release found.
- **Proof:** Lapce is a working IDE on Floem.
- **Why not:** Smaller community and slower releases than GPUI. Lapce's own user base and development pace are smaller than Zed's, so the framework gets less real-world hardening. Choosing it trades GPUI's churn risk for a stagnation risk.

### Iced

- **License:** MIT. Elm-style architecture. Version 0.14 has a `text_editor` widget and IME preedit support ([iced releases](https://github.com/iced-rs/iced/releases)).
- **Proof:** System76's COSMIC desktop (including a text editor) uses it.
- **Why not:** Upstream 0.14 has **no built-in accessibility** (work tracked in iced issue #552; **Reported**). The message-passing architecture adds friction for an IDE with deeply shared state (the same buffer in multiple panes, agents editing buffers). The built-in `text_editor` is not editor-grade; we'd write a custom widget anyway.

### egui

- **License:** MIT/Apache-2.0. Immediate mode. Has AccessKit integration.
- **Why not:** Immediate mode rebuilds the UI every frame, which is great for tools but costly for an IDE that must idle at near-zero CPU. IME and complex text layout are weaker than GPUI's. Good choice for internal debug tools, wrong choice for the main workbench.

### Slint

- **License:** GPL-3.0 **or** a royalty-free license that requires disclosing Slint use **or** a paid commercial license ([Slint LICENSE](https://raw.githubusercontent.com/slint-ui/slint/HEAD/LICENSE.md)). Under the GPL option, programs linking Slint generally must be GPL-compatible.
- **Why not:** A permissively licensed IDE meant to be embedded and forked would push GPL or license conditions onto downstream users. Slint's declarative markup is designed for apps and embedded UIs, not for an editor with a custom text engine.

### winit + wgpu + custom UI layer

- **What it means:** Build our own GPUI. Text shaping (cosmic-text or swash), glyph atlas, layout (taffy), IME per platform, accessibility (AccessKit), clipboard, drag-and-drop, menus, file dialogs.
- **Why not:** This is 2–3 person-years before the first useful IDE screen, and it's exactly what GPUI already is. Only worth it if GPUI becomes unmaintained.

## Scoring

Scores 1–5, 5 is best. These are judgments from the evidence above, not measurements.

| Criterion (priority) | GPUI | Floem | Iced | egui | Slint | Custom |
|---|---|---|---|---|---|---|
| Windows (critical) | 4 | 3 | 4 | 4 | 4 | ? |
| Linux (critical) | 4 | 3 | 5 | 4 | 4 | ? |
| macOS (critical) | 5 | 3 | 4 | 4 | 4 | ? |
| GPU rendering (high) | 5 | 4 | 4 | 4 | 4 | 5 |
| Memory (critical) | 4 | 4 | 4 | 4 | 5 | 5 |
| Startup time (critical) | 4 | 4 | 4 | 5 | 5 | 5 |
| Complex IDE layouts (critical) | 5 | 4 | 3 | 3 | 2 | ? |
| Editor-grade text (critical) | 5 | 4 | 3 | 2 | 2 | ? |
| Accessibility (high) | 3 | 2 | 1 | 4 | 4 | 1 |
| IME (high) | 4 | 3 | 3 | 3 | 4 | 1 |
| Docking/panels (high) | 3 | 2 | 2 | 3 | 2 | 1 |
| API stability (high) | 2 | 2 | 3 | 4 | 5 | 5 |
| License (critical) | 5 | 5 | 5 | 5 | 2 | 5 |
| Maintenance (high) | 5 | 3 | 4 | 5 | 5 | 1 |
| Community (high) | 4 | 3 | 4 | 5 | 4 | 1 |

Memory and startup scores are close for all frameworks; none of them carries a browser engine. The differences that decide the choice are **editor-grade text, IDE-scale layouts, license and maintenance**.

## Recommendation

**Use GPUI**, and manage its risks deliberately:

1. **Pin exact versions** (`gpui = "=0.3.0"`) and upgrade on purpose, one minor version at a time.
2. **Isolate it.** Only the `workbench`, `editor` and `ui` crates may depend on GPUI. The text engine, project services, LSP client and AI harness must not. If GPUI ever has to be replaced, the non-UI 70% of the code is untouched.
3. **Build our own widget crate (`ui`).** Do not copy from Zed's GPL crates. Evaluate `gpui-component` (a third-party component library for GPUI) before writing widgets from scratch; its license and maturity were **not verified** in this research.
4. **Contribute upstream.** Fixing GPUI bugs we hit (especially Linux and accessibility) is cheaper than working around them.

## Unknowns that need prototypes

| Unknown | Prototype |
|---|---|
| IME correctness on all three OSes | Type Japanese (Microsoft IME, macOS Kotoeri, Linux IBus/Fcitx) into the editor and find box |
| Accessibility depth | Run NVDA (Windows) and VoiceOver (macOS) against the editor surface and file tree |
| Linux Wayland + X11 behavior | Run on GNOME Wayland, KDE Wayland and an X11 session; check fractional scaling |
| Docking system cost | Build a two-group split with draggable tabs and a bottom panel |
| Idle CPU | Measure an idle window with a blinking cursor for 60 s |
