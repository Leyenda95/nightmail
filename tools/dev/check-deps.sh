#!/usr/bin/env bash
# Dependency checks, the same as the CI job "Rust dependencies" plus npm's own audit:
#   - cargo deny (deny.toml) on the server's Rust crates: advisories, licenses, sources;
#   - npm audit of the production dependencies (warns; the CI does not fail on it).
# cargo-deny is not installed by this script: `cargo install --locked cargo-deny@0.21.0` (the CI pins the same).
set -euo pipefail
cd "$(dirname "$0")/../.."

status=0
if command -v cargo-deny >/dev/null 2>&1; then
  for crate in apps/server/stamp-verifier packages/pow-wasm; do
    echo "== cargo deny: $crate"
    cargo deny --manifest-path "$crate/Cargo.toml" --config deny.toml check || status=1
  done
else
  echo "cargo-deny is not installed: cargo install --locked cargo-deny@0.21.0" >&2
  status=1
fi

echo "== npm audit (production dependencies)"
npm audit --omit=dev || echo "npm audit reported advisories: read them above" >&2
exit "$status"
