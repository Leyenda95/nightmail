# C tor publishing the preprod server's three onion services (torrc): mailbox API, issuer and relayer. The Tor
# library inside the app is the client; for the server side it is marked experimental, so the server uses C tor.
# Built by the commands in infra/preprod/README.md (step 1). Alpine 3.25.0 by digest and tor 0.4.9.18 pinned: the
# build fails, rather than silently changing version, when Alpine replaces that package.
FROM alpine:3.25.0@sha256:69447917796609cfd4bc55d0e4989e311549510ca3c5ee4eb768e25dce5f78bc
# curl only for `onion check` (a request to each onion address through this tor's own SOCKS port).
# The build stops if this tor lacks the proof-of-work module (HiddenServicePoWDefensesEnabled in torrc).
RUN apk add --no-cache tor=0.4.9.18-r0 curl \
 && tor --list-modules | grep -qx 'pow: yes' \
 && install -d -o tor -g tor -m 700 /var/lib/tor /var/lib/tor/onion \
 && install -d -o tor -g tor -m 755 /onion-names
COPY --chmod=644 torrc /etc/tor/torrc
COPY --chmod=755 start.sh onion /usr/local/bin/
USER tor
ENTRYPOINT ["/usr/local/bin/start.sh"]
