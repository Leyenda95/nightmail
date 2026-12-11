#!/bin/sh
# One-shot service of the Docker backend. It deploys the contracts to the local devnet the first time,
# resumes a deployment that did not finish, and on later runs only checks that the recorded contracts
# are still on the chain and that they are the ones compiled in this image.
set -u
umask 077
DIR=/app/.data/operator/undeployed
CONTRACTS="$DIR/contracts.json"
# Fingerprint of the compiled contracts (their verifier keys) the deployment was made with.
KEYS_FILE="$DIR/contracts-keys.sha256"
# Only the contracts deployed on chain: SendStamp (managed/stamp) never is, and leaving it out keeps the
# fingerprint of every deployment made before it existed.
KEYS="$(cat /app/contracts/managed/registry/keys/*.verifier /app/contracts/managed/token/keys/*.verifier | sha256sum | cut -d ' ' -f 1)"
HOST="$(cat /etc/hostname)"

# Locks recorded by this service (its host name) belong to an earlier run of it: no other container uses that
# host name, and this one runs alone. A run that was killed (docker compose stop, Ctrl+C) leaves them behind, and
# the payer would honor them forever since they come from another host.
clear_own_locks() {
  for lock in "$DIR/lock" "$DIR/deploy-lock/lock"; do
    if [ -f "$lock" ] && grep -q "\"host\":\"$HOST\"" "$lock"; then rm -f "$lock"; fi
  done
}
clear_own_locks

# Closing advice after a refusal. $1 is "chain" when the recorded contracts are gone from the chain, and
# "image" when they may not be the ones compiled in this image. No advice deletes anything.
start_over() {
  echo "[deploy] Nothing was changed or deleted. The backend volume and the keys in it are intact."
  if [ "$1" = chain ]; then
    echo "[deploy] These contracts cannot be used on this chain again, so the only way forward is a fresh deployment"
    echo "[deploy] of the contracts on an empty backend volume. Before that, copy the backend data out of Docker as a"
    echo "[deploy] backup. It holds the wallet seed and the keys, so keep it in a private place:"
    echo "[deploy]   docker cp nightmail-backend-deploy:/app/.data/operator nightmail-operator-backup"
  else
    echo "[deploy] To keep this deployment, start the backend from an image built from the same contract sources as the deployed contracts."
    echo "[deploy] To see which contracts are recorded, copy the backend data out of Docker. The copy is also a backup."
    echo "[deploy] It holds the wallet seed and the keys, so keep it in a private place:"
    echo "[deploy]   docker cp nightmail-backend-deploy:/app/.data/operator nightmail-operator-backup"
    echo "[deploy] The recorded deployment is then in nightmail-operator-backup/undeployed/contracts.json."
    echo "[deploy] If no such image is available, the only way forward is a fresh deployment of the contracts on an"
    echo "[deploy] empty backend volume. Make the backup above first."
  fi
  exit 1
}

# Exit 0 if contracts.json records a finished deployment whose registry exists on the indexer, 3 if the
# registry is not there, 4 if the indexer could not tell, 5 if the deployment is missing or unfinished
# (deploy-contracts saves it as it goes, so a crash or a timeout leaves it half written).
node -e '
  const [file, url] = process.argv.slice(1);
  let d;
  try { d = JSON.parse(require("fs").readFileSync(file, "utf8")); } catch { process.exit(5); }
  const a = d.registry?.address;
  const pending = d.pending && Object.keys(d.pending).length > 0;
  if (!/^[0-9a-f]{64}$/.test(a ?? "") || !d.token?.color || !d.deployedAt || pending) process.exit(5);
  fetch(url, { method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ query: `{ contractAction(address: "${a}") { __typename } }` }) })
    .then((r) => r.json())
    .then((j) => process.exit(j.errors ? 4 : j.data?.contractAction ? 0 : 3))
    .catch(() => process.exit(4));
' "$CONTRACTS" "$NIGHTMAIL_DEVNET_INDEXER_URL"
state=$?

if [ "$state" = 5 ]; then
  # The wallet has one holder. The payer's lock comes from another container, so it is checked here.
  # Exit 0: the payer answers (running). 1: nothing listens (stopped). 2: no answer in time (cannot tell).
  node -e '
    require("http").get({ socketPath: process.argv[1], path: "/health", timeout: 3000 }, () => process.exit(0))
      .on("error", (e) => process.exit(e.code === "ENOENT" || e.code === "ECONNREFUSED" ? 1 : 2))
      .on("timeout", () => process.exit(2));
  ' "$DIR/payer.sock"
  case $? in
    1) ;;
    0) echo "[deploy] ERROR: the deployment is not finished and the payer is running. Stop the payer first:"
       echo "[deploy]   docker compose -f infra/backend/docker-compose.yml stop payer server"
       exit 1 ;;
    *) echo "[deploy] ERROR: the deployment is not finished and the payer socket does not answer in time."
       echo "[deploy] It may still be running. Stop it, then run the demo again:"
       echo "[deploy]   docker compose -f infra/backend/docker-compose.yml stop payer server"
       exit 1 ;;
  esac
  if [ -f "$DIR/lock" ]; then
    echo "[deploy] the wallet lock left by another container (the payer, which is not running) is set aside"
    mv "$DIR/lock" "$DIR/lock.stale-$HOST-$(date +%s)"
  fi
  if [ -f "$CONTRACTS" ]; then echo "[deploy] resuming the unfinished deployment"
  else echo "[deploy] first run: deploying the contracts to the local network"; fi
  # deploy-contracts adopts what already landed and only sends what is missing (apps/server/src/chain/deploy.ts).
  # It runs as a child, with SIGTERM and SIGINT passed on to it (this shell is pid 1 and ignores them).
  node --max-old-space-size=4096 apps/server/src/bin/deploy-contracts.ts --price 100 &
  child=$!
  trap 'kill -TERM "$child" 2>/dev/null' TERM INT
  wait "$child"
  code=$?
  while kill -0 "$child" 2>/dev/null; do wait "$child"; code=$?; done
  trap - TERM INT
  clear_own_locks
  [ "$code" = 0 ] || exit 1
  echo "$KEYS" > "$KEYS_FILE"
  exit 0
fi

case $state in
  0) echo "[deploy] contracts already deployed" ;;
  3) echo "[deploy] ERROR: the contracts recorded in the backend volume are not on the local network."
     echo "[deploy] The local chain was reset (its containers were removed)."
     start_over chain ;;
  *) echo "[deploy] WARNING: could not ask the indexer whether the recorded contracts exist. Continuing." ;;
esac

if [ ! -f "$KEYS_FILE" ]; then
  # A volume deployed before this check existed has no fingerprint to compare with. It is judged by its date, as
  # tools/dev/contract-keys.sh does: it was made with these keys only if it finished after the keys of this image
  # were compiled. If so, and the chain confirmed it, the fingerprint is recorded; if not, it is refused.
  # Exit 0: made with these keys. 1: the keys are newer, so other contracts. 2: no readable date.
  node -e '
    const fs = require("fs");
    const [file, dir] = process.argv.slice(1);
    const at = Date.parse(JSON.parse(fs.readFileSync(file, "utf8")).deployedAt);
    if (!Number.isFinite(at)) process.exit(2);
    const keys = ["registry", "token"].flatMap((c) => {
      const k = dir + "/" + c + "/keys";
      return fs.existsSync(k) ? fs.readdirSync(k).filter((f) => f.endsWith(".verifier")).map((f) => fs.statSync(k + "/" + f).mtimeMs) : [];
    });
    process.exit(keys.length > 0 && Math.max(...keys) <= at ? 0 : 1);
  ' "$CONTRACTS" /app/contracts/managed
  case $? in
    0) if [ "$state" = 0 ]; then echo "$KEYS" > "$KEYS_FILE"; fi ;;
    *) echo "[deploy] ERROR: the contracts in this volume have no recorded fingerprint, and they were deployed before"
       echo "[deploy] the contracts of this image were compiled (or their date cannot be read). They may be other ones."
       echo "[deploy] The app would make proofs the deployed contracts reject."
       start_over image ;;
  esac
elif [ "$(cat "$KEYS_FILE")" != "$KEYS" ]; then
  echo "[deploy] ERROR: the contracts in this image were compiled from other sources than the deployed ones."
  echo "[deploy] The app would make proofs the deployed contracts reject."
  start_over image
fi
exit 0
