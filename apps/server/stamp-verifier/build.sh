#!/usr/bin/env bash
# Builds the stamp verifier (target/release/stamp-verifier). Cargo.lock is committed: `--locked` builds exactly it.
# midnight-storage 3.1.0 pulls sysinfo 0.39, which needs rustc 1.95 (`cfg_select!`); no older sysinfo satisfies it.
# With rustc >= 1.95 (the Docker image) this is a plain `cargo build --release --locked`. With 1.94, for development
# only, the macro (stable in 1.95) is switched on for this build with RUSTC_BOOTSTRAP.
set -euo pipefail
cd "$(dirname "$0")"
if rustc --version | grep -qE '^rustc 1\.(9[5-9]|[1-9][0-9]{2})'; then
  exec cargo "${1:-build}" --release --locked "${@:2}"
fi
echo "stamp-verifier: rustc < 1.95, building with RUSTC_BOOTSTRAP (development only)" >&2
RUSTC_BOOTSTRAP=1 RUSTFLAGS="-Zcrate-attr=feature(cfg_select)" exec cargo "${1:-build}" --release --locked --ignore-rust-version "${@:2}"
