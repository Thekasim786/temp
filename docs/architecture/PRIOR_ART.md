# Prior Art: Inspiration, Not Copying

**Rule (ADR-021): we build our own.** Other editors and agent harnesses are references for *ideas*. For each one we note what is good, where it falls short, and how we do better. **We don't copy or port their code, and we don't depend on their packages.** General-purpose libraries (serde, tokio, tree-sitter, ropey, GPUI and so on) are normal dependencies; this rule is about competing products.

Licenses are listed for awareness only:
- VS Code, VSCodium and OpenCode: MIT.
- Codex CLI and Lapce: Apache-2.0.
- Helix: MPL-2.0.
- DeepSeek Harness: MIT.
- Zed: GPL-3.0 / AGPL-3.0. With Zed in particular, don't read its GPL source while writing the equivalent part of ours.

---

## IDEs and editors

### VS Code / Code-OSS
| Good idea | Where it falls short | Our approach |
|---|---|---|
| Activity bar, command palette, quick open, settings, welcome walkthrough: UX people already know | Electron: heavy memory, slow startup, everything loading at launch | The same familiar layout, rendered natively; nothing heavy starts until used |
| Theme color key names (`editor.background` and so on) | Extensions can slow the whole editor, and you can't see which one | Use the same key names in our own theme files (easy to understand, easy to import later). Every background process is visible in the resource panel |
| Source Control view, GitHub sign-in | Some features are tied to Microsoft's proprietary builds | Our own git and GitHub integration, open and built in |

### VSCodium
| Good idea | Falls short | Ours |
|---|---|---|
| No telemetry; Open VSX | Still VS Code underneath, with the same weight | No telemetry by default from day one |

### Zed (ideas only)
| Good idea | Falls short | Ours |
|---|---|---|
| A layered display map (folds, inlays, wraps); multibuffers | No VS Code familiarity; GPL licensing | Our own display map design |
| Fast GPU UI; an agent panel with external agents | No resource visibility for language servers and agents | Resource manager, per-agent worktrees, provider neutrality |

### Lapce
| Good idea | Falls short | Ours |
|---|---|---|
| Rust + remote proxy design; WASI plugins | Development slowed; less polish | The same goals with a steadier scope and roadmap |

### Helix
| Good idea | Falls short | Ours |
|---|---|---|
| Transactions, change sets, multi-range selections: a clean editing model | Terminal-only; modal editing as the only mode | Our own editing engine with the same concepts, in a GUI with familiar keys |
| Good tree-sitter queries per language | Queries are coupled to Helix's capture names | We write our own queries, starting from each grammar's bundled queries |

---

## AI coding agents and harnesses

Full study: [AGENT_RUNTIME_STUDY.md](AGENT_RUNTIME_STUDY.md).

### OpenCode
| Good idea | Falls short | Ours |
|---|---|---|
| Steer or queue input into a running agent | TypeScript/Bun runtime: heavy | Native Rust inside the editor |
| One tool shape (input, model content, UI metadata), bounded output | No OS-level sandbox in its core: permission prompts only | Sandbox on by default on every OS |
| Agents as presets (build, plan, custom); separate permission service | Effect-TS makes the code hard to follow | Plain traits, small crates |
| Crash recovery with a write-ahead claim | No exactly-once guarantee after a crash | Git checkpoints, so you can see and roll back what changed |

### DeepSeek Harness
| Good idea | Falls short | Ours |
|---|---|---|
| "Model-visible means logged": exact replay of what the model saw | About 57 packages plus the Cordis meta-framework: very complex | About 4 agent crates with an explicit, tested hook order |
| A tool pipeline with guards that can only deny | Electron desktop app | Native |
| A fail-closed sandbox that reports full or partial enforcement | The Windows sandbox confines **writes only** | Windows confinement for reads and network too |
| Compaction strategies (pressure check, tool-result pruning) | Core hooks deprecated soon after release | A small, versioned public API |

### OpenAI Codex CLI
| Good idea | Falls short | Ours |
|---|---|---|
| A Rust harness; OS sandboxes; a structured patch format; approval modes | Built around one vendor's models | Provider-neutral from the start |

---

## Where each idea lands

| Idea | Inspired by | Our phase |
|---|---|---|
| Themes with familiar color keys | VS Code | 1 |
| Activity bar, welcome and setup page, command palette | VS Code | 3 |
| Change sets and multi-range selections | Helix | 2 |
| Display map layers, multibuffer | Zed | 2–3 |
| Git view, GitHub sign-in, clone and publish | VS Code | 5 |
| Provider layer: Anthropic, OpenAI, Gemini, OpenAI-compatible (OpenRouter, DeepSeek, custom) | OpenCode | 6 |
| Session log, tool pipeline, sandbox design | DeepSeek Harness, Codex CLI | 6 |
| Steer and queue input, agent presets, permissions | OpenCode | 6–7 |
| Right-panel agent view with linked external agents | Zed, Antigravity | 7 |
| Remote proxy | Lapce, Zed | 11 |
