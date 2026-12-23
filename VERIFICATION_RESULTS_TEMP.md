# Verification Results (PR #15)

Date: 2026-12-24

## Fedora 45 RPM build
- Verified in a Fedora 45 container (Rust 1.92.0).
- Release binary builds successfully (1m 30s, gh-hud/gh-app compiled).
- `audit_release.py --strict-ip --dir` fails on a pre-existing false positive:
  the binary contains a concatenated redaction-keyword list from diagnostics.rs
  (`ltoken_v2sessionidstoken_v2device_id...`). The audit regex matches
  `ltoken_v2` followed by 8+ chars. This is not a leaked secret. It fails on
  main too; not caused by this PR.
- RPM not produced because the audit step aborts the package script.

## Windows drag-end change (layered.rs)
- Cannot compile/run Windows target on this Linux machine (cfg(windows), MSVC).
- Change mirrors the working Linux path (end_direct_drag + edit-mode-off/hide
  handling in radar_map.rs). Shared radar_map.rs compiled; all 64 gh-hud tests
  and 881 workspace tests pass.
- Real Windows build/test still needed.

## Linux build/tests
- cargo build -p gh-hud: pass
- cargo clippy -p gh-hud -D warnings: pass
- cargo nextest -p gh-hud: 64 passed
- full workspace nextest: 881 passed, 29 skipped
- audit_release.py --dir rust --strict-ip: 171 files, 0 warnings
- verify_i18n_and_ext_v5.py: pass
- rust/target absent (external CARGO_TARGET_DIR used)

## Unverified
- Windows runtime of drag-end (start Radar drag, hold mouse, Alt+F3 or timeout)
- Fedora RPM produced in a real Fedora 45 container (audit blocks it)
"