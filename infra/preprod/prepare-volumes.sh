#!/bin/sh
# One-shot step before precheck, payer and server (docker-compose.yml, service `prepare`), as root and without network.
# It keeps the operator keys away from the mail server:
#   - /payer-shared (volume nightmail-preprod-payer-shared): the payer's socket and its copy of contracts.json. Owned by
#     the payer's user, group SHARED_GID, mode 2750: the server (another user in that group) can read and connect, never
#     write, and the socket takes the group.
#   - The issuer's files (database with its WAL, snapshot and receipt key) move once from the operator folder to
#     /server/preprod/issuer, in the server's own volume. If a file is in both places it stops and changes nothing.
#   - The server volume is given to the server's user (SERVER_UID), 0700.
#   - caddy's volume (certificates, ACME account) is given to caddy's user (CADDY_UID): caddy no longer runs as root.
# The operator volume keeps the payer's user (1000, `node` in the image), 0700. Runs again on every `up`: it is
# idempotent.
set -eu

PAYER_UID=1000
SERVER_UID=1001
SHARED_GID=1100
CADDY_UID=1002
OPERATOR=/operator/preprod
ISSUER=/server/preprod/issuer

say() { echo "prepare: $*"; }

# 1. The shared folder.
chown "$PAYER_UID:$SHARED_GID" /payer-shared
chmod 2750 /payer-shared

# 2. The issuer's files, once.
mkdir -p "$ISSUER/snapshots"
for name in issuer.sqlite issuer.sqlite-wal issuer.sqlite-shm issuer-receipt-key snapshots/issuer.sqlite; do
  if [ -e "$OPERATOR/$name" ] && [ -e "$ISSUER/$name" ]; then
    say "$name is both in the operator folder and in $ISSUER: nothing moved. Keep the right one by hand (README, \"The server never sees the operator keys\")." >&2
    exit 1
  fi
done
for name in issuer-receipt-key issuer.sqlite issuer.sqlite-wal issuer.sqlite-shm snapshots/issuer.sqlite; do
  if [ -e "$OPERATOR/$name" ]; then
    # Between volumes `mv` copies and then deletes; a copy cut short leaves the original where it was.
    mv "$OPERATOR/$name" "$ISSUER/$name"
    say "moved $name to the server volume"
  fi
done
rmdir "$OPERATOR/snapshots" 2>/dev/null || true
# The payer's old socket in the operator folder, if one is left: the payer now listens in /payer-shared.
rm -f "$OPERATOR/payer.sock"

# 3. The server volume, to the server's user.
chown -R "$SERVER_UID:$SERVER_UID" /server
chmod 700 /server "$ISSUER"
[ ! -e "$ISSUER/issuer-receipt-key" ] || chmod 600 "$ISSUER/issuer-receipt-key"

# 4. caddy's volume, to caddy's user.
chown -R "$CADDY_UID:$CADDY_UID" /caddy
chmod 700 /caddy
say "ready"
