#!/usr/bin/env bash
# Builds the desktop app on Linux or WSL, no installer: a debug build for development, or with --release a release
# build made the same way as the published Windows exe (tools/dev/build.ps1 -ForRelease).
#
#   bash tools/dev/build.sh [--release]
#
# Requires npm ci and the vendored base stylesheet (bash tools/vendor-base-styles.sh).
# The binary lands in apps/desktop/src-tauri/target/debug/nightmail-desktop (or $CARGO_TARGET_DIR/debug), and with
# --release in .../release/nightmail-desktop.
#
# --release: Cargo profile `release` (no inspector, no symbols, one codegen unit), `--locked`, the user's folders
# replaced in every path Rust embeds (`--remap-path-prefix`), SOURCE_DATE_EPOCH from the last commit. Afterwards it
# fails if the binary still names $HOME, the Cargo folder or the repository. No `-ffile-prefix-map` for the C code:
# OpenSSL embeds its compiler flags (`OpenSSL_version(OPENSSL_CFLAGS)`), so the flag itself would put the paths in.
set -uo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
RELEASE=0
case "${1:-}" in
  --release) RELEASE=1 ;;
  "") ;;
  *) echo "usage: bash tools/dev/build.sh [--release]"; exit 2 ;;
esac
export NVM_DIR="${NVM_DIR:-$HOME/.nvm}"
cd "$ROOT" || exit 1
set +u
# shellcheck disable=SC1091
[ -s "$NVM_DIR/nvm.sh" ] && . "$NVM_DIR/nvm.sh" >/dev/null && nvm use >/dev/null
set -u
[ -d "$ROOT/vendor/base-styles" ] || { echo "ERROR: vendor/base-styles is missing. Run: bash tools/vendor-base-styles.sh"; exit 1; }

TARGET="${CARGO_TARGET_DIR:-$ROOT/apps/desktop/src-tauri/target}"
CARGO_DIR="${CARGO_HOME:-$HOME/.cargo}"
ARGS=(build --debug --no-bundle)
if [ "$RELEASE" = 1 ]; then
  ARGS=(build --no-bundle -- --locked)
  # rustc applies the LAST prefix that matches: broadest first.
  RUST_REMAP=""
  sep=$'\x1f'
  for pair in "$HOME=/user" "$CARGO_DIR=/cargo" "${RUSTUP_HOME:-$HOME/.rustup}=/rustup" "$ROOT=/nightmail" "$TARGET=/target"; do
    RUST_REMAP+="${RUST_REMAP:+$sep}--remap-path-prefix=$pair"
  done
  export CARGO_ENCODED_RUSTFLAGS="$RUST_REMAP"
  SOURCE_DATE_EPOCH="$(git -C "$ROOT" log -1 --format=%ct 2>/dev/null || true)"
  export SOURCE_DATE_EPOCH
fi

mkdir -p "$ROOT/.data/dev"
LOG="$ROOT/.data/dev/build.log"
cd "$ROOT/apps/desktop" || exit 1
start=$(date +%s)
npx tauri "${ARGS[@]}" > "$LOG" 2>&1
code=$?
echo "Exit $code in $(( $(date +%s) - start )) s. Full log: $LOG"
tail -n 5 "$LOG"
if [ "$code" = 0 ] && [ "$RELEASE" = 1 ]; then
  BIN="$TARGET/release/nightmail-desktop"
  found=0
  for needle in "$HOME" "$ROOT" "$CARGO_DIR" "/home/"; do
    if grep -q -F -- "$needle" "$BIN"; then
      echo "FOUND in $BIN: $needle"
      found=1
    fi
  done
  if [ "$found" = 1 ]; then
    echo "ERROR: the release binary carries paths of this computer."
    exit 1
  fi
  echo "$BIN carries no path of this computer."
fi
exit $code
