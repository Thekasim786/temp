# Open-Source Strategy

## License

**Recommendation: switch now to dual `MIT OR Apache-2.0`**, the Rust ecosystem convention (used by Rust itself, Tokio, Serde).

- Apache-2.0 adds an explicit **patent grant**, which matters for a project that companies may embed (the AI harness especially).
- MIT keeps compatibility with GPLv2 projects, which Apache-2.0 alone does not.
- GPUI is Apache-2.0, ropey and tree-sitter are MIT. All compatible.
- One library is kept in this repository with a change of ours: GPUI's Windows backend, `vendor/gpui_platform_windows` (Apache-2.0: its license stays with it and `CHANGES.md` lists what we changed; see ADR-039).
- **Do it now.** Today there is one contributor; relicensing later requires every contributor's agreement.

**Why not GPL/AGPL like Zed?** A permissive license is a real differentiator: companies can embed the agent harness and ship plugins without copyleft obligations. The cost: we can never copy code from Zed's GPL crates. Their designs can be studied; their code cannot be reused.

## Dependency license policy

`cargo-deny` in CI with an allowlist: MIT, Apache-2.0, BSD-2/3, ISC, Zlib, Unicode-3.0, CC0, Unlicense, **MPL-2.0** (file-level copyleft, fine as an unmodified dependency). **Denied:** GPL, AGPL, LGPL (static linking makes LGPL impractical in Rust), SSPL, and any "source-available" license. Exceptions require a recorded decision in [ARCHITECTURAL_DECISIONS.md](ARCHITECTURAL_DECISIONS.md).

Vendored VS Code extension-host code (MIT) keeps its copyright notice in `vscode-host/THIRD_PARTY_NOTICES`.

## Distribution licensing

- **Wasm plugins:** authors choose their own license; the registry requires an SPDX identifier.
- **VS Code extensions:** we install them from Open VSX under each extension's own license. We do not redistribute Microsoft-licensed extensions or connect to the Visual Studio Marketplace ([Marketplace terms](https://www-1.nuget.org/policies/Terms)).

## Contribution model

- **DCO (Developer Certificate of Origin)** sign-off (`git commit -s`), not a CLA. Lower friction; no copyright assignment.
- `CONTRIBUTING.md`: build instructions per OS, architecture overview link, how to pick an issue, PR checklist (tests, `cargo fmt`, `cargo clippy -D warnings`, docs updated).
- Labels: `good first issue`, `help wanted`, `needs-design` (requires an ADR before code).
- Large changes start with an issue or a short design note; architecture changes add or amend an ADR.
- **AI-assisted contributions** are welcome and disclosed in the PR description; the author must understand and be able to explain the code.
- `CODE_OF_CONDUCT.md`: Contributor Covenant.

## Governance

1. **Now:** single maintainer (BDFL) with public decision records (ADRs).
2. **When there are 3+ regular contributors:** maintainer team with area owners (`CODEOWNERS` per crate), two-approval rule for core crates.
3. **Later, if it grows:** a written governance document and possibly a foundation home.

## Security reporting

`SECURITY.md` with private reporting through GitHub Security Advisories, a supported-versions table, and target response times (acknowledge within 72 hours, fix or mitigation plan within 14 days for high severity).

## CI/CD

GitHub Actions:

| Job | Runs on | Does |
|---|---|---|
| check | Windows, Linux, macOS | `cargo fmt --check`, `cargo clippy -D warnings`, `cargo test`, `cargo-deny` |
| dependency rules | Linux | Script enforcing the crate dependency rules |
| bench-regression | Linux (fixed runner type) | Scenario benchmarks, compare to main |
| release | all three, on tag | Build, sign, package, publish |

## Releases

- Installers: MSI/MSIX (Windows), signed + notarized `.dmg` (macOS), AppImage + `.deb` + Flatpak (Linux). `cargo-dist` can generate much of this pipeline.
- **Code signing costs money and time:** Apple Developer Program ($99/year) for notarization; a Windows code-signing certificate or Azure Trusted Signing. Unsigned builds trigger scary warnings (SmartScreen, Gatekeeper) and corporate laptops often block them. Budget for this before the first public release.
- Channels: nightly (every main commit), preview (weekly), stable (monthly once mature).
