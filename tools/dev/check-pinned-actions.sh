#!/usr/bin/env bash
# Fails if a workflow or action in .github uses an action that is not pinned to a full commit SHA (40 hex characters).
# A tag or branch (@v4, @main) can be moved to other code; a commit cannot. Local actions (uses: ./...) are fine.
# Run by CI (.github/workflows/ci.yml) and by hand: bash tools/dev/check-pinned-actions.sh [folder, default .github]
set -euo pipefail

dir="${1:-$(cd "$(dirname "$0")/../.." && pwd)/.github}"
bad=0
checked=0
while IFS= read -r line; do
  file="${line%%:*}"
  rest="${line#*:}"
  num="${rest%%:*}"
  text="${rest#*:}"
  # The value after «uses:», without quotes and without a trailing comment.
  value="$(sed -E 's/^[[:space:]]*(-[[:space:]]+)?uses:[[:space:]]*//; s/[[:space:]]+#.*$//; s/^["'\'']//; s/["'\'']$//' <<<"$text")"
  checked=$((checked + 1))
  case "$value" in
    ./*) continue ;;
  esac
  if [[ ! "$value" =~ ^[A-Za-z0-9_.-]+/[A-Za-z0-9_./-]+@[0-9a-f]{40}$ ]]; then
    echo "$file:$num: not pinned to a commit SHA: $value"
    bad=$((bad + 1))
  fi
done < <(grep -rnE --include='*.yml' --include='*.yaml' '^[[:space:]]*(-[[:space:]]+)?uses:' "$dir" || true)

if [ "$checked" -eq 0 ]; then
  echo "no «uses:» found under $dir"
  exit 1
fi
if [ "$bad" -gt 0 ]; then
  echo "$bad action(s) not pinned: use owner/repo@<40-character commit SHA> # vX.Y.Z"
  exit 1
fi
echo "all $checked «uses:» are pinned to a commit SHA or local"
