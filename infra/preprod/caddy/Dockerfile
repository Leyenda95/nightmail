# Caddy with the Cloudflare DNS module (caddy-dns/cloudflare), so Let's Encrypt certificates come through the
# DNS challenge: nothing on this machine has to be reachable from the internet. Built by the commands in
# infra/preprod/README.md. Caddy 2.11.9 and the module v0.2.4, pinned (images by digest).
FROM caddy:2.11.9-builder@sha256:cda07fe9d82728c7ac44d844306d435e98131423dc7b114f05a8a8ecfff94707 AS builder
# xcaddy gives the binary the capability to open ports below 1024. Here caddy listens on 8443 and its container has no
# capabilities (docker-compose.yml): with that mark on the file, the kernel would refuse to run it at all.
RUN xcaddy build --with github.com/caddy-dns/cloudflare@v0.2.4 && setcap -r /usr/bin/caddy

FROM caddy:2.11.9@sha256:4851e54a46b206517c574821bb5cc67f170d2156041e9fbc4c9193b45e84a75b
COPY --from=builder /usr/bin/caddy /usr/bin/caddy
