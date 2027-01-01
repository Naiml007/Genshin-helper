# Code Signing Policy

This document describes the code signing, build provenance, governance, and privacy practices for **Genshin-Helper** (`tuanminh26596/Genshin-helper`), published under the [MIT License](LICENSE).

## Attribution & Signing Status

- **Current status:** Prepared for enrollment in the **SignPath Foundation** free open-source code signing program (GitHub Issue [#1](https://github.com/tuanminh26596/Genshin-helper/issues/1)). Until a signed release is published, official Windows releases are verified via `SHA256SUMS.txt` and [GitHub Build Provenance Attestations](https://docs.github.com/en/actions/security-for-github-actions/using-artifact-attestations/using-artifact-attestations-to-establish-provenance-for-builds).
- **Once enrolled in SignPath Foundation:**
  > Free code signing provided by [SignPath.io](https://signpath.io/), certificate by [SignPath Foundation](https://signpath.org/).
  Signed Windows binaries and installers will display **SignPath Foundation** as the certificate publisher on behalf of the Genshin-Helper open-source project.

## Scope of Signed Artifacts

Only official tagged releases (`v*`) built automatically from public source code by [`.github/workflows/release.yml`](.github/workflows/release.yml) on GitHub-hosted `windows-latest` runners are submitted for code signing:

1. `GenshinHelper.exe` — main pure-Rust desktop application (`rust/crates/gh-app`, SignPath config: [`.signpath/artifact-configurations/app-binaries.xml`](.signpath/artifact-configurations/app-binaries.xml)).
2. `GenshinHelperHost.exe` — pure-Rust browser Native Messaging Host (`rust/crates/gh-host`, SignPath config: [`.signpath/artifact-configurations/app-binaries.xml`](.signpath/artifact-configurations/app-binaries.xml)).
3. `GenshinHelper-Setup-v<version>.exe` — Windows Setup installer compiled by Inno Setup 6 around the signed binaries above (SignPath config: [`.signpath/artifact-configurations/windows-installer.xml`](.signpath/artifact-configurations/windows-installer.xml)).

The workflow verifies `Get-AuthenticodeSignature` validity and exact signer-subject parity between `GenshinHelper.exe`, `GenshinHelperHost.exe`, and `GenshinHelper-Setup-v<version>.exe` before computing `SHA256SUMS.txt` and publishing GitHub Build Provenance Attestations.

**Excluded / separately signed components:**
- `GenshinHelper-Firefox-v<version>.xpi` is signed separately by Mozilla Add-ons (AMO).
- Third-party runtime components (such as the Inno Setup compiler uninstaller stub `unins000.exe`) are not built from Genshin-Helper source and are excluded from project code signing.
- Locally built developer binaries, forks, or non-release CI builds are never signed with the release certificate.

## Team Roles & Governance

All project accounts participating in repository administration, release approval, and signing require multi-factor authentication (MFA):

- **Authors / Committers:** `@tuanminh26596` (repository owner and maintainer) — authorized to push commits and create release tags (`v*`) in `tuanminh26596/Genshin-helper`.
- **Reviewers:** `@tuanminh26596` — reviews all external community Pull Requests (requiring CI static, Rust, Linux, and privacy/IP gates to pass) before merging into `main`.
- **Approvers:** `@tuanminh26596` — sole signing approver who manually reviews and approves each tagged release signing request in the SignPath dashboard before a production signature is issued.

## Privacy Policy

This program will not transfer any information to other networked systems unless specifically requested by the user or the person installing or operating it.

Genshin-Helper is a **strictly passive, local-only, ad-free open-source tool**:

- **No telemetry, analytics, or user tracking:** Genshin-Helper does not collect, store, or transmit usage analytics, crash telemetry, hardware identifiers, or personal user data to any developer-operated server.
- **No credential collection:** Genshin-Helper never asks for, stores, or transmits game or third-party account passwords or session cookies.
- **Local-only operation:** The desktop companion server binds to `127.0.0.1:8765` (with an explicit, opt-in, PIN-protected LAN Companion mode on `0.0.0.0:8766`).
- **On-demand third-party services:** When explicitly requested by the user (or when opt-in startup update checks are enabled, which can be turned off in settings), the app or browser extension contacts public endpoints operated by third parties, each governed by its own privacy policy: **GitHub Releases** (app update checks and downloads), **HoYoLAB / Miyoushe**, **AppSample**, **Kongying Tavern** (public map metadata, pin guides, and user-initiated pin sync), **YouTube / Bilibili** (user-opened pin video guides), and **Paimon.moe** (explicit user-triggered local wish history import).
- **Privacy-safe diagnostics:** Diagnostic bundles (`Alt + F12`) are created locally only when requested by the user and automatically blur the in-game UID corner in captured frames.

For full security architecture details and vulnerability reporting instructions, see [SECURITY.md](SECURITY.md).
