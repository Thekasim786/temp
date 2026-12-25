# Code signing policy

**Status: releases are not signed yet.** Windows SmartScreen warns before the first run of an unsigned program. We plan to apply to the SignPath Foundation, which signs open-source projects for free. This page describes how signing will work, and will name the certificate once there is one.

## What is signed

Only files built by the [release workflow](../.github/workflows/release.yml) on GitHub, from a version tag in this repository: `knurl.exe`, `knurl-agent.exe`, `knurl-run.exe`, `knurl-plugin.exe` and the installer. Files built on anyone's own computer are never signed for release.

Libraries by others inside these programs come from crates.io, in the versions and with the checksums `Cargo.lock` records. Their licenses are in `THIRD-PARTY-LICENSES.txt`, next to the program.

## Who does what

- **Authors** can change the source code. They use two-factor sign-in.
- **Reviewers** review changes from everyone who is not an author before they are merged.
- **Approvers** approve every single signing request by hand, after checking that the tag, the version and the build belong together.

The project has one maintainer so far, who has all three roles.

## Check a download

- `SHA256SUMS.txt` lists the checksums of a release's files: `sha256sum --check SHA256SUMS.txt`, or `Get-FileHash` in PowerShell.
- Releases built on GitHub carry a record of the commit and workflow that made them: `gh attestation verify FILE --repo OWNER/REPOSITORY`.

## Privacy

Knurl collects no usage data and has no telemetry. It connects to other computers only for what you ask it to: an AI provider or agent you set up, and Git remotes. Programs it starts for you, such as language servers, agents and your own code, have their own rules.

## Report a problem

If a signed file looks wrong or harmful, open an issue. If it could put people at risk, use GitHub's private vulnerability reporting instead.
