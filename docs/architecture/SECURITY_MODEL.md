# Security and Privacy Model

## Commitments

1. **No telemetry.** None, not even opt-out telemetry. If usage data is ever wanted, it must be opt-in, documented field by field, and off by default.
2. **No network traffic the user didn't cause.** Update checks and language-server downloads are visible settings. AI requests go only to providers the user configured.
3. **Credentials in the OS keychain**, never in plain-text config files.
4. **Every capability is visible and revocable**: plugins, extensions, agents, MCP servers.
5. **Crash reports stay local.** The user can choose to attach one to an issue.

## Trust boundaries

```
 ┌───────────────────────────── editor process ──────────────────────────────┐
 │  UI · text engine · project services · agent runtime · Wasm plugins (sandboxed)│
 └───┬───────────────┬──────────────┬───────────────┬──────────────┬──────────┘
     │               │              │               │              │
  language        VS Code ext     MCP servers    agent commands   terminals
  servers         host (Node)     (per server)   (sandbox tier)   (user's shell)
  (trust-gated)   (OS-restricted)
```

| Component | Isolation | Default trust |
|---|---|---|
| Wasm plugins | In-process Wasm sandbox + capabilities | Only what the user granted on install |
| VS Code extensions | Off by default. A Node.js process with Node's permission model: reads the extensions and the open project, writes only its own data, no programs, no network (ADR-032). Extensions with full access run in a second one. **Not isolated from each other** within a process | Limits; full user privileges only per extension, after a question. Malicious extensions are a real, growing problem: detections nearly quadrupled in 2025 ([Visual Studio Magazine](https://visualstudiomagazine.com/articles/2025/12/08/threat-actors-keep-weaponizing-vs-code-extensions.aspx)) |
| Web pages of extensions | Windows's web view (WebView2), in processes of its own that have less rights than the user; what a page asks for is refused (below) | Files of the extension and the project, no network. With full access: the network too |
| Language servers | Separate processes | Only auto-started in trusted workspaces, since several execute project code |
| Agent commands | Sandbox tiers | Restricted by default ([AGENT_SECURITY_DESIGN.md](AGENT_SECURITY_DESIGN.md)) |
| MCP servers | Separate processes or remote | Per-server, per-tool grants |
| Terminals | User's shell | Full user privileges (that's what a terminal is) |

## Workspace trust

Opening a folder for the first time asks whether to trust it. Until trusted: no tasks auto-run, no language servers that execute project code, no workspace agent policies or plugin recommendations honored, no project-local binaries executed. Restricted mode still allows editing, search and syntax highlighting.

The question opens by itself and takes the keyboard, so a key typed at that moment must not answer it with yes. Every question that hands over power (trust, full access or programs for extensions, installing a plugin, a language server deleting files) goes through `workbench/src/consent.rs`: the highlighted button, which Enter and Space press, says no, and so does Esc. Until 2026-12-24 "Trust Folder" was that button. The editor draws its questions itself (ADR-040), so this holds on every system.

## Extensions and plugins supply chain

- Install only from Open VSX (VS Code extensions) and our own registry (Wasm plugins), with signature or checksum verification.
- Show publisher, permissions, and for Node extensions a clear "runs with your full permissions" notice.
- **Pictures of extensions** come from strangers: at most 1 MB and 2048 pixels a side, checked before decoding, and only a small copy we wrote ourselves is kept. They are fetched from Open VSX only for results of a search the user made; addresses elsewhere are ignored.
- **Delay auto-updates** (VS Code added a 2-hour delay to limit supply-chain attacks; **Reported**) and allow pinning versions.

## Web pages of extensions

A page is written by a stranger, and may show text of still others: a README, an answer of a model. ADR-041 has the reasons; these are the rules, most of them tried by a hostile page in `crates/pages/tests/windows.rs`:

- **Only for programs the user allowed.** `"extensions.webPages": false` turns pages off.
- **Files:** only through an address of the extension's own, in the folders it named, which must lie in its own folders or the project. Links are followed before the check. No `file:`, no paths to other computers, no `..`, no second streams (`name:stream`).
- **No network** unless the extension has full access: neither names nor addresses, not this computer either, no calls between browsers, no frames from elsewhere.
- **Refused always:** going to another address, new windows, downloads, permissions (camera, microphone, place, clipboard, notifications and the rest), recording the screen, passwords and certificates, starting other programs, developer tools, the browser's own menus and shortcuts. There is no object of ours in a page, only messages.
- **Scripts** only if the extension asks for them.
- **A page can't pass for the editor:** a line above it that it can't reach says whose page it is, and every question of the editor hides all pages first. A page can still draw what it likes in its own place.
- **Links** are opened by the system's browser after the editor's question, which shows the real address, and only after a click.
- **Messages** are bounded in size and number, and are only text to us; the extension's program reads them.
- **What remains:** WebView2 is Chromium, with holes found every month; Windows keeps it up to date, not we. It reports to Microsoft about how it runs, which no program can turn off entirely ([Microsoft on it](https://learn.microsoft.com/en-us/microsoft-edge/webview2/concepts/data-privacy)); pages have no part in that. Pages of extensions with full access share one browser, each with an origin of its own.

## Credentials

- Provider API keys, MCP tokens and extension `SecretStorage` go to the OS keychain via the `keyring` crate: Windows Credential Manager, macOS Keychain, Linux Secret Service. If no Secret Service exists on Linux, refuse to store secrets in plain text and ask the user to set one up (or use environment variables for that session).
- Secrets are never passed into agent tool environments, logs, or model context.

## Unsaved text

Unsaved text is kept in the user's profile (`sessions/`) so that it survives a crash (ADR-034). It is plain text, like the file it will become, in files only the user's account can read (on Unix by their mode, on Windows because the profile folder is). It is deleted when the text is saved or discarded. `"files.hotExit": "off"` keeps none. The names of open files are kept there too; `"window.restoreWindows": "none"` stops them from being opened again.

## Network

- Proxy settings honored for all outgoing requests (corporate laptops are a core use case).
- TLS via the platform verifier (`rustls-platform-verifier`) so corporate root certificates work.

## Logs

Logs never contain file contents, prompts or secrets by default. A separate, opt-in verbose mode exists for debugging and says so in the UI while active.

## Vulnerability handling

See [OPEN_SOURCE_STRATEGY.md](OPEN_SOURCE_STRATEGY.md): `SECURITY.md`, private reporting via GitHub Security Advisories, target acknowledgement within 72 hours.
