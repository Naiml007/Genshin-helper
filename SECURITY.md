# Security Policy

## Supported Versions

| Version | Supported |
| --- | --- |
| `5.x` (current) | Yes |
| `4.5.x` | Security fixes only |
| `< 4.5` | No |

---

## Security & Privacy Architecture

Genshin-Helper is designed as a **strictly passive, local-only companion tool**:

1. **No Game Memory Access or Injection:** Genshin-Helper never calls `ReadProcessMemory` / `WriteProcessMemory`, never injects DLLs, and never hooks game engine internals.
2. **No Synthetic Game Input:** Genshin-Helper never calls `SendInput`, `mouse_event`, or `keybd_event` against the Genshin Impact window. Global hotkeys use read-only Win32 hooks (`SetWindowsHookExW` / `WH_KEYBOARD_LL` / `WH_MOUSE_LL`) via typed `windows` (`windows-rs`) bindings in `gh-win32`.
3. **Localhost-Only Transport & Hardened Opt-In LAN Mode:** The desktop sync server (`gh-net::sync_server`) binds to `127.0.0.1` (default port `8765`), validates strict loopback `Host` + bound-port headers (anti-DNS-rebinding), enforces an explicit `Origin` allowlist (`chrome-extension://nfkijdoblmphmdljfogooajhbldkeojh`, `moz-extension://<uuid>`, and `https://tuanminh26596.github.io` restricted to minimal `GET`/`OPTIONS /status`) with zero wildcard CORS/PNA, blocks cross-site Fetch Metadata requests, checks the calling process on Chromium extension and `Origin`-less requests (other logon sessions, AppContainer and Low-IL processes are refused; a browser running under another Windows account on the same desktop may only read five status routes without the extension `Origin`), enforces `POST`-only (`403`) on all state-changing routes (including `/shutdown`), gates web map-tab bridge calls behind an explicit 13-route allowlist and trusted-extension-page sender checks, and restricts `/launch_borderless` to Authenticode-verified executables (`COGNOSPHERE`/`miHoYo`/`HoYoverse`). Optional read-only LAN Companion mode (`0.0.0.0:8766`) enforces PIN rate limiting (`429`), constant-time token comparison (`subtle`), and strict `no-store`/CSP headers. No telemetry or analytics are transmitted to external servers.
4. **Zero Credential Collection & Ephemeral Local Wish Extraction:** Genshin-Helper never asks for, stores, or transmits HoYoLAB passwords or authentication cookies (`ltoken_v2`, `cookie_token`). Cross-map pin export runs passively inside the user's existing browser session and outputs local files only. Paimon.moe 1-Tap Wish Import (`gh-win32::wish_cache`, `gh-net::wish_validator`, `POST /wish_url`) reads local `webCaches` directly into RAM with shared read flags (no `%TEMP%` cache copies), rejects symlinks/UNC/`..` paths, restricts URL hosts strictly to official HoYoverse/miHoYo domains with `redirect::Policy::none()`, drops non-allowlisted query keys while preserving raw `authkey` encoding, attaches `Cache-Control: no-store, private`, blocks `X-GH-Caller-Tier: map-tab` callers (`403`), and isolates the `https://paimon.moe/wish/import` UI inside an `ISOLATED`-world closed Shadow DOM requiring `event.isTrusted === true` without ever logging, writing to disk, or caching `authkey` URLs or UIDs.
5. **Pinned Native Messaging Origin:** The Chromium MV3 Extension uses a pinned Extension ID (`nfkijdoblmphmdljfogooajhbldkeojh`) enforced in `installer/native_host_manifest.json` so only this extension can invoke `GenshinHelperHost.exe`.
6. **Privacy-Safe Diagnostics & Release Auditing:**
   - Diagnostic bundles (`Alt+F12`) automatically blur the in-game UID region in captured screenshots.
   - Release binaries (`GenshinHelper.exe` & `GenshinHelperHost.exe`) are compiled with static CRT (`+crt-static`), stripped symbols (`strip = "symbols"`), `/PDBALTPATH:%_PDB%`, and `--remap-path-prefix` so local developer paths never leak into released executables.
   - `scripts/audit_release.py --strict-ip` scans git-tracked files, `rust/`, and compiled `dist/GenshinHelper` binaries to block accidental leaks of cookies, private keys, 9-10 digit UIDs, personal filesystem paths, HoYoLAB `.npz` assets, or `scratch/` dumps.
7. **Code Signing & Build Provenance:** Release signing scope, CI-only build provenance, governance roles, and privacy guarantees are documented in [CODE_SIGNING_POLICY.md](CODE_SIGNING_POLICY.md).

---

## Reporting a Vulnerability

If you discover a security vulnerability (such as a localhost authentication bypass, Native Messaging command injection, path traversal, or accidental credential/UID leak):

1. **Do not open a public GitHub issue** with exploit details or sensitive traces.
2. Report privately via **GitHub Security Advisories** ("Report a vulnerability" under the repository's **Security** tab), or contact the repository maintainers directly.
3. Include:
   - Affected component and version/commit SHA.
   - Clear reproduction steps or minimal proof of concept.
   - Potential impact assessment.
4. **Never include** personal HoYoLAB cookies (`ltoken_v2`, `cookie_token`), private keys, or unredacted Genshin UIDs in reports.

We aim to acknowledge security reports within **72 hours** and publish a coordinated fix once verified.
