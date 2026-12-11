# Fingerprints of the contracts, shared by demo.sh and up.sh (source it from the project root, do not run it).
# A deployment made with other compiled contracts than the ones in contracts/managed makes the app's proofs
# fail (CONTRACT_MISMATCH), so both scripts check that they still match.

# Records the sources and the compiler the contracts in contracts/managed were compiled from (written by demo.sh).
CONTRACTS_SOURCES_FILE=contracts/managed/.sources.sha256

# The contracts deployed on chain. SendStamp never is: it stays out of every fingerprint here, which
# are therefore the same as before it existed.
DEPLOYED_CONTRACTS='registry token'
DEPLOYED_SOURCES='contracts/src/NightMailRegistry.compact contracts/src/TestToken.compact'

# Fingerprint of the contract sources and the pinned compiler version.
contract_sources() {
  (
    export LC_ALL=C
    # shellcheck disable=SC2086
    sha256sum $DEPLOYED_SOURCES
    sed -n 's/.*"compact": *"+\([0-9.]*\)".*/\1/p' contracts/package.json
  ) | sha256sum | cut -d ' ' -f 1
}

# True if the contracts are compiled with their ZK keys.
contract_keys_present() { compgen -G 'contracts/managed/registry/keys/*.verifier' >/dev/null; }

# Fingerprint of the compiled contracts (their verifier keys), computed as in infra/backend/deploy.sh.
deployed_verifiers() { local c; for c in $DEPLOYED_CONTRACTS; do printf '%s\n' contracts/managed/"$c"/keys/*.verifier; done; }
contract_keys() { (export LC_ALL=C; deployed_verifiers | xargs cat | sha256sum | cut -d ' ' -f 1); }

# Time (seconds since 1970) of the newest verifier key.
contract_keys_time() { deployed_verifiers | xargs stat -c %Y | sort -n | tail -n 1; }

# True if the deployment in the operator folder $1 was made with the compiled contracts whose fingerprint is $2.
# demo.sh records that fingerprint in $1/contracts-keys.sha256. A deployment made before that file existed is
# judged by its date: it matches if it finished after the current keys were made.
deployment_matches() {
  local dir=$1 keys=$2 at
  if [ -f "$dir/contracts-keys.sha256" ]; then
    [ "$(cat "$dir/contracts-keys.sha256")" = "$keys" ]
    return
  fi
  at="$(node -e '
    const t = Date.parse(JSON.parse(require("fs").readFileSync(process.argv[1], "utf8")).deployedAt);
    console.log(Number.isFinite(t) ? Math.floor(t / 1000) : 0);
  ' "$dir/contracts.json" 2>/dev/null)" || at=0
  [ "${at:-0}" -ge "$(contract_keys_time)" ]
}

# True if the contract sources changed since the contracts in contracts/managed were compiled. Without the record
# of demo.sh (contracts compiled by hand or by an older version of it), judged by date: git gives the files it
# changes on a pull the time of the pull.
contract_sources_changed() {
  if [ -f "$CONTRACTS_SOURCES_FILE" ]; then
    [ "$(cat "$CONTRACTS_SOURCES_FILE")" != "$(contract_sources)" ]
    return
  fi
  # shellcheck disable=SC2086
  [ -n "$(find $DEPLOYED_SOURCES -newermt "@$(contract_keys_time)")" ]
}
