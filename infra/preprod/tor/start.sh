#!/bin/sh
# Entry point of the tor container. Starts tor, then copies each onion service's `hostname` (its public address, not
# a key) into /onion-names, the small volume the mail server reads read-only to accept requests signed for its onion
# address (NIGHTMAIL_API_ONION_HOSTNAME_FILE). The healthcheck (`onion ready`) needs all three there.
# tor writes the hostname files right after loading or creating the keys, before it is connected to the network.
NAMES='correo emisor direcciones'

# Names of an earlier run are removed first, so the healthcheck only passes for this run's addresses.
for name in $NAMES; do rm -f "/onion-names/$name"; done

tor -f /etc/tor/torrc &
pid=$!
trap 'kill -TERM "$pid" 2>/dev/null' TERM INT

# Waits for tor to end and leaves with its exit code, or with $1 when given (a signal interrupts `wait` first; tor
# then stops by itself, so it waits again).
finish() {
  status=0
  while kill -0 "$pid" 2>/dev/null; do
    if wait "$pid"; then status=0; else status=$?; fi
  done
  exit "${1:-$status}"
}

for name in $NAMES; do
  file="/var/lib/tor/onion/$name/hostname"
  tries=0
  while [ ! -s "$file" ]; do
    kill -0 "$pid" 2>/dev/null || finish
    tries=$((tries + 1))
    if [ "$tries" -gt 60 ]; then
      echo "onion: no address for $name after 60 s, stopping" >&2
      kill -TERM "$pid" 2>/dev/null
      finish 1
    fi
    sleep 1
  done
  # Readable by the server's user (tor's own file is 600). The address is public.
  cat "$file" >"/onion-names/$name.tmp"
  chmod 644 "/onion-names/$name.tmp"
  mv "/onion-names/$name.tmp" "/onion-names/$name"
  echo "onion: $name http://$(cat "/onion-names/$name")"
done

finish
