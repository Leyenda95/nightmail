#!/usr/bin/env bash
# Builds equix.wasm (this crate, for wasm32) into packages/core-ts/wasm/equix.wasm, the file the server loads.
#
#   bash packages/pow-wasm/build.sh            build and copy, print the SHA-256
#   bash packages/pow-wasm/build.sh --check    build and compare with the committed file (fails if it differs)
#
# Reproducible: pinned toolchain (the CI one), Cargo.lock (--locked), local paths removed from the binary
# (--remap-path-prefix), no debug data. The SHA-256 is pinned in packages/core-ts/test/pow.test.ts: after a deliberate
# rebuild, update it there. Needs rustup with the target: rustup target add --toolchain 1.94.0 wasm32-unknown-unknown
set -euo pipefail

TOOLCHAIN=1.94.0
here="$(cd "$(dirname "$0")" && pwd)"
out="$here/../core-ts/wasm/equix.wasm"
registry="${CARGO_HOME:-$HOME/.cargo}/registry/src"
sysroot="$(rustup run "$TOOLCHAIN" rustc --print sysroot)"

export CARGO_TARGET_DIR="$here/target"
export RUSTFLAGS="--remap-path-prefix=$registry=/cargo --remap-path-prefix=$here=/pow-wasm --remap-path-prefix=$sysroot=/rust"
cargo "+$TOOLCHAIN" build --manifest-path "$here/Cargo.toml" --release --locked --target wasm32-unknown-unknown
built="$here/target/wasm32-unknown-unknown/release/nightmail_pow_wasm.wasm"

if [ "${1:-}" = "--check" ]; then
  if cmp -s "$built" "$out"; then
    echo "equix.wasm matches the build: $(sha256sum "$out" | cut -d' ' -f1)"
  else
    echo "equix.wasm differs from the build: built $(sha256sum "$built" | cut -d' ' -f1), committed $(sha256sum "$out" | cut -d' ' -f1)"
    exit 1
  fi
else
  mkdir -p "$(dirname "$out")"
  cp "$built" "$out"
  echo "$out: $(sha256sum "$out" | cut -d' ' -f1) ($(stat -c %s "$out") bytes)"
fi
