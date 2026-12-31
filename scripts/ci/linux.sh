#!/usr/bin/env bash
# The Linux job of .github/workflows/ci.yml, kept here so that this PC runs the very same commands before a push:
# scripts/ci/linux_local.ps1 (`check.ps1 -Checks linux`) calls this file in WSL on a clean copy of the commit.
# No display server in either place: tests that need X11, Wayland or Hyprland are #[ignore]d.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

step() { local name=$1 t0=$SECONDS; shift; echo; echo "=== $name"; "$@"; echo "--- $name: $((SECONDS - t0)) s"; }

step "clippy (Linux)" cargo clippy --manifest-path rust/Cargo.toml --locked --workspace --all-targets -- -D warnings
step "tests (Linux)" cargo nextest run --manifest-path rust/Cargo.toml --locked --workspace --profile ci
step "privacy audit" python3 scripts/audit_release.py --strict-ip
step "privacy audit of rust/" python3 scripts/audit_release.py --dir rust --strict-ip
# The static job audits the Windows dependency graph; this covers the Linux-only crates. Only the last line of the table.
licences() { python3 scripts/collect_licenses.py --cargo-manifest rust/Cargo.toml --target x86_64-unknown-linux-gnu --strict | tail -n 1; }
step "licences (Linux crates)" licences
