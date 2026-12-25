# VS Code Extension Compatibility

> **Decided and built (2026-12-23, ADR-032):** option A after all, but small: our own `vscode` module in Node.js, off by default, with limits by default. Tried in the app, unchanged from Open VSX: markdownlint, Color Highlight and TODO Highlight. The text below is the study from before; where it disagrees with ADR-032, that one counts.

## Brutal summary

- Meaningful compatibility is achievable, **but most of the extensions people name as "must have" are better served natively** (language servers, themes, formatters) than through a Node extension host.
- **Microsoft's own extensions cannot legally be supported.** Pylance, C# Dev Kit, Remote-SSH/Containers/WSL, Live Share and Copilot are licensed only for Microsoft products, and Marketplace offerings from Microsoft may not be installed in other products ([Marketplace terms](https://www-1.nuget.org/policies/Terms), [C# Dev Kit license](https://marketplace.visualstudio.com/items/ms-dotnettools.csdevkit/license)).
- **We cannot use the Visual Studio Marketplace** at all; its terms limit offerings to Microsoft and GitHub products. **Open VSX** is the distribution channel ([Open VSX](https://en.wikipedia.org/wiki/Open_VSX)). Some extensions are not published there.
- Level 3 (webviews) **requires a browser engine**. On Windows the system webview, WebView2, is Chromium-based. This directly conflicts with the "no Chromium" preference; see the trade-off below.
- The extension host's internal protocol is **not a public API**. Whatever we build must be pinned to one VS Code version and upgraded deliberately.

## How VS Code's extension host works

- Extensions run in a separate **extension host** process (Node.js), isolated from the UI but **not from each other** ([VS Code wiki](https://www.github.com/microsoft/vscode/wiki/Performance-Issues/21f33e505f30dcce901dd06c4e50d99ac3dd6fbf)). It has the same permissions as VS Code ([Socket](https://socket.dev/glossary/ide-extension-security)).
- The `vscode` API that extensions see is implemented by **ExtHost\*** classes inside the host. Each talks over an RPC protocol (defined in `extHost.protocol.ts`) to a matching **MainThread\*** class in the workbench, which does the real work: showing a status bar item, opening an editor, registering a completion provider ([DeepWiki](https://deepwiki.com/microsoft/vscode/5.1-extension-host-architecture)) (**Reported**; verify against `microsoft/vscode` source).
- Data crossing the boundary is serialized DTOs.
- The VS Code repository (Code-OSS) is **MIT-licensed**, so its extension host code can legally be reused with attribution.

## Architecture options

| Option | Description | Verdict |
|---|---|---|
| A. Reimplement the `vscode` API ourselves in JS | What Eclipse Theia does with its own `plugin-ext` package ([Theia](https://www.github.com/eclipse-theia/theia/blob/master/doc/Plugin-API.md)) | **Rejected.** Theia is a funded multi-company effort and its API surface report checks interfaces, not behavior ([comparator](https://github.com/eclipse-theia/vscode-theia-comparator)). Far too large for us |
| B. Run Microsoft's ExtHost code, implement every MainThread\* in Rust | Rust speaks the internal RPC protocol directly | **Rejected as the starting point.** Puts an unstable, internal protocol and VS Code's serialization details into Rust, where every VS Code upgrade breaks us |
| **C. Run Microsoft's ExtHost code + a thin Node "bridge" that implements MainThread\* and translates to a small, stable JSON-RPC protocol we own** | Rust sees a protocol we control ("show status item", "register completion provider for selector X", "apply edit") | **Chosen.** VS Code churn is absorbed in TypeScript next to VS Code's own types. The Rust side stays stable |

The project RSCode reportedly runs VS Code's own extension host (on Bun) behind a Rust GPUI workbench, which suggests option B/C is technically workable ([opensourcealternatives.to](https://www.opensourcealternatives.to/item/rscode)) (**Reported**; not inspected).

### Process model

- **Not started unless a VS Code extension is installed and its activation event fires.** Zero cost for users who don't use VS Code extensions. This is the core of "pay only for what you use".
- **One shared host by default** (like VS Code). Many hosts multiply Node's baseline memory (tens of MB each).
- **Quarantine host:** an extension that exceeds CPU or memory budgets, or crashes repeatedly, can be moved to its own host process so it can't hurt the others. This is a hybrid that VS Code doesn't offer.
- **Permissions:** Node extensions cannot be sandboxed in-process. We can restrict the whole host process at the OS level (see [AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md) for platform sandboxes) and show per-extension declared capabilities, but we **must not claim** per-extension isolation for Node extensions.

## Compatibility levels and the API they need

### Level 1 — no extension host required

Themes, icon themes, snippets, TextMate grammars, language configuration (brackets, comments) and keybinding contributions are **declarative JSON in the extension package**. A Rust loader reads them directly from the `.vsix`. **No Node at all.** This alone covers the "popular themes" and "icon packs" rows below and should ship first.

### Level 2 — extension host required

| API area | Needed for |
|---|---|
| `commands`, `window.showInformationMessage`/`QuickPick`/`InputBox` | Almost every extension |
| `workspace` (documents, `fs`, configuration, file watchers) | Almost every extension |
| `languages` (completion, hover, definition, diagnostics, formatting, code actions, code lens) | Linters, formatters, language extensions |
| `vscode-languageclient` support | Extensions that wrap a language server (most language extensions) |
| `window.createStatusBarItem`, `OutputChannel`, `TreeView` | Tool integrations |
| `SecretStorage`, `globalState`/`workspaceState` | Auth, settings |
| Tasks, terminal (`createTerminal`) | Build tools. **Built:** terminals (ADR-037); tasks (2026-12-25, ADR-032): providers, `resolveTask`, `fetchTasks`, `executeTask` (the user is asked first unless waiting for an extension with full access), the events of start and end. Not `CustomExecution` |

### Level 3 — the hard part

| API area | Cost |
|---|---|
| **Webviews** (panels, views, custom editors) | Needs a browser engine. System webviews: **WebView2 (Chromium-based)** on Windows, WKWebView on macOS, WebKitGTK on Linux. Only loaded when an extension opens a webview. **Panels and views work on Windows** (2026-12-24, ADR-041); since 2026-12-25 also pages that come back after a restart, and editors of extensions (custom editors) |
| Debug Adapter Protocol | DAP is a protocol; we need it natively anyway for our own debugger. Moderate cost. Taking debuggers out of extensions was looked at (2026-12-22) and not done (ADR-028); since 2026-12-25 debuggers of extensions run in our own debugger, their adapters only with full access: see ADR-045 |
| Notebooks, SCM provider API, comments API, testing API | Each is a large UI surface |

**Trade-off to accept:** supporting webview-based extensions on Windows means loading a Chromium-based component *on demand*. The base editor stays Chromium-free. Recommendation: accept this, label it clearly, and never load it at startup.

## Compatibility matrix

**Nothing below has been tested unless the Status column says so.** "Target level" is what the extension needs; "native alternative" is what we'd ship instead.

| Extension | Open VSX? | Needs | Native alternative | Status |
|---|---|---|---|---|
| Prettier | Expected | Level 2 (formatting provider) | Run `prettier` CLI as a formatter, or dprint | Untested |
| ESLint | Yes | **Its server only** | Kept and run beside the language's own server (ADR-027) | Works (2026-12-22) |
| Tailwind CSS IntelliSense | Yes | **Its server only** | The same | Works (2026-12-22): completions, hovers, conflicts |
| GitLens | Expected | **Level 3** (webviews, tree views, code lens) | Our own git blame/history UI | Untested |
| Python (ms-python) | Expected (MIT) | Level 2, plus Pylance which **cannot be used** | basedpyright via LSP, installed by hand or from its extension (ADR-027) | BasedPyright works (2026-12-22) |
| YAML (Red Hat) | Yes | **Its server only** | Kept and run without the extension (ADR-027) | Works (2026-12-22) |
| rust-analyzer | Yes | Level 2 (language client) | **Native LSP: preferred** | Untested |
| Java (Red Hat) | Expected | Level 2–3 | JDT LS via our LSP layer | Untested |
| Docker (Microsoft Container Tools) | Check license | Level 2 (tree views, commands) | — | Untested; license to verify |
| REST Client | Expected | Level 2 + a results view | — | Untested |
| Markdown preview extensions | Varies | **Level 3** (webview) | Native Markdown preview | Untested |
| EditorConfig | Expected | Level 2 (simple) | Built in, with our own parser (`settings::editorconfig`) | Built in (2026-12-22) |
| markdownlint | Yes | Level 2 (diagnostics, code actions, commands) | — | Works (2026-12-23): warnings, fixing all, its commands; its tasks not tried |
| Color Highlight | Yes | Level 2 (decorations) | — | Works (2026-12-23) |
| Live Server | Yes | Level 2 with full access (it opens a port) | — | Works (2026-12-23): the button in the status bar, its menu entries, serving pages |
| Google Antigravity, Kimi Code | From VS Code | **Level 3** (their chats are web pages) | Our agent panel | Kimi Code, with full access: its chat shows in the side bar and in a tab up to signing in, which was not tried (2026-12-24). With limits it does not start and says why. Antigravity: its page shows, and says that it can't fetch the program it needs; with full access not tried, because it downloads and installs that program |
| TODO Highlight | Yes | Level 2 (decorations) | — | Works (2026-12-23): the marks; its list of all files was not tried |
| Popular themes | Mostly | **Level 1** | Converted on installation (ADR-026) | Works: One Dark Pro, Dracula, GitHub, Tokyo Night, Catppuccin |
| Popular icon packs | Mostly | **Level 1** | Load icon theme natively | Works (2026-12-22) for icons made of plain shapes |

"Expected" means likely published on Open VSX; each must be checked.

## What to build first

1. **Level 1 loader in Rust** (themes, icon themes, snippets, grammars, language configs). Large perceived compatibility for small effort.
2. **Bridge spike:** host Microsoft's extension host with the minimal Node bridge and get one real extension working end-to-end, for example a simple status-bar extension, then EditorConfig. This answers the biggest unknown (how much of the internal protocol must be bridged) before committing.
3. Level 2 APIs in the order of the table above, driven by the top 20 Open VSX extensions by downloads.
4. Level 3 only after the native workbench is mature.

## Unknowns that need prototypes

1. How much of VS Code's workbench-side code (configuration, document model) must the bridge replicate before a real extension activates?
2. Node baseline memory for a host with ~5 typical extensions.
3. Webview integration: can a GPUI window host a native child webview cleanly on all three platforms (`wry` crate)? Focus and keyboard handling are the risk. **On Windows yes** (2026-12-24, ADR-041, without `wry`); macOS and Linux are open.
