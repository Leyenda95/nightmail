# NightMail preprod server (local network only)

The NightMail server on the Midnight preprod network, on a Windows PC of the local network, behind HTTPS with real
Let's Encrypt certificates. Nothing is opened on the router: only devices on the same local network reach it.

| Name | What | Inside |
|---|---|---|
| `https://pruebas.nightmail-test.com` | answers "NightMail preprod test server" (a check that HTTPS works) | caddy |
| `https://correo.pruebas.nightmail-test.com` | mailbox API | server:8787 |
| `https://emisor.pruebas.nightmail-test.com` | issuer (bonos) | server:8788 |
| `https://direcciones.pruebas.nightmail-test.com` | relayer (address creation) | server:8789 |

Containers: `proof-server`, `precheck` (one-shot), `payer`, `server`, `caddy`. Only caddy is published (port 443).
Details in `docker-compose.yml`.

Two machines are involved. **Main PC**: the one with the repository in WSL (`~/nightmail`). **Server PC**: the
other Windows PC, address 192.168.1.163. Commands for the Server PC are for PowerShell.

## 0. Before you start (Server PC)

- Windows 10 or 11, 64-bit, with WSL 2 and Docker Desktop installed and running (Linux containers).
- At least 4 CPU cores and 8 GB of RAM (the payer alone can use 4 GB). Check it:

  ```powershell
  Get-ComputerInfo -Property OsName, OsVersion, CsNumberOfLogicalProcessors, CsTotalPhysicalMemory
  wsl --status
  docker version
  ```

- The address 192.168.1.163 must not change: reserve it for this PC in the router (DHCP reservation).
- The DNS records already exist in Cloudflare: `pruebas` and `*.pruebas` -> 192.168.1.163, grey cloud (DNS only).

## 1. Build and export the images (Main PC, WSL)

The images are built on the Main PC and carried over in one file, so the Server PC needs no source code.

```bash
cd ~/nightmail
git rev-parse --short HEAD    # note this commit: it is the code inside the images (write it next to images.tar)
docker build -f infra/backend/Dockerfile -t nightmail-backend:preprod .
docker build -t nightmail-caddy:preprod infra/preprod/caddy
docker pull midnightntwrk/proof-server:9.0.2    # only if the image is not already present (docker image ls)
# Must print sha256:787ef99db4b4706eb14d94ad389ca45f1c09bcdf740afecb01899bfbda63dc64 (the proof server already used on preprod)
docker image inspect midnightntwrk/proof-server:9.0.2 --format '{{join .RepoDigests " "}}'
mkdir -p /mnt/d/nightmail-preprod
docker save -o /mnt/d/nightmail-preprod/images.tar nightmail-backend:preprod nightmail-caddy:preprod midnightntwrk/proof-server:9.0.2
cp infra/preprod/docker-compose.yml infra/preprod/Caddyfile infra/preprod/.env.example infra/preprod/README.md /mnt/d/nightmail-preprod/
```

Carry `D:\nightmail-preprod` to the Server PC (USB drive or a shared folder of the local network). It holds no
secret.

## 2. Prepare the Server PC (PowerShell)

1. Copy the folder to `C:\nightmail-preprod` and load the images:

   ```powershell
   docker load -i C:\nightmail-preprod\images.tar
   docker image inspect nightmail-backend:preprod nightmail-caddy:preprod midnightntwrk/proof-server:9.0.2 --format "{{.Id}}"
   ```

   The last command must print three lines and no error. The compose file never downloads images (`pull_policy:
   never`): a missing image stops it with an error instead.

2. Secrets folder, outside the repository and readable only by your Windows user:

   ```powershell
   New-Item -ItemType Directory -Force C:\nightmail-secrets
   icacls C:\nightmail-secrets /inheritance:r /grant:r "${env:USERNAME}:(OI)(CI)F"
   ```

   - Copy the Cloudflare token file there as `C:\nightmail-secrets\cloudflare-token.txt`, then delete the original.
     It must hold the token alone, nothing else (no label, no quotes). The token is a custom API token created in the
     Cloudflare dashboard (My Profile > API Tokens > Create Custom Token) with the permissions Zone > DNS > Edit and
     Zone > Zone > Read, limited to the `nightmail-test.com` zone.
   - Create `C:\nightmail-secrets\blockfrost.env` with Notepad, one line: `BLOCKFROST_PROJECT_ID=<key>` (the preprod
     Blockfrost key).
   - Then give both files the folder's permissions (a file moved in keeps its old ones):

     ```powershell
     icacls "C:\nightmail-secrets\*" /reset
     icacls "C:\nightmail-secrets\*"
     ```

     The second command must list only your user (no Everyone, Users or Authenticated Users).

   - Windows hides file extensions, so a file saved in Notepad as `blockfrost.env` may really be
     `blockfrost.env.txt`. Check the real names, they must be exactly `blockfrost.env` and `cloudflare-token.txt`:

     ```powershell
     Get-ChildItem C:\nightmail-secrets
     ```

3. Settings: copy `.env.example` to `.env` and check it (the paths of the two secret files are already the ones
   above; `ACME_EMAIL` is optional, only for Let's Encrypt expiry warnings):

   ```powershell
   cd C:\nightmail-preprod
   Copy-Item .env.example .env
   notepad .env
   docker compose config --quiet
   ```

   The last command prints nothing when the settings are complete. Both secret files of the previous step must exist
   first, or it fails.

4. Let the other devices of the local network reach port 443 (PowerShell as administrator). The network of this PC
   must be "Private":

   ```powershell
   Get-NetConnectionProfile
   New-NetFirewallRule -DisplayName "NightMail HTTPS (local network)" -Direction Inbound -Protocol TCP -LocalPort 443 -Profile Private -RemoteAddress LocalSubnet -Action Allow
   ```

5. Optional: so the PC does not sleep while testers use it (plugged in):

   ```powershell
   powercfg /change standby-timeout-ac 0
   ```

## 3. HTTPS first, without keys

Caddy alone, to get the certificates before anything touches preprod:

```powershell
cd C:\nightmail-preprod
docker compose up -d caddy
docker compose logs -f caddy
```

Wait for "certificate obtained successfully" for the four names (a minute or two; Ctrl+C leaves the logs). Then, from
another device of the local network, open `https://pruebas.nightmail-test.com`: it must show "NightMail preprod test
server" with a valid padlock. The other three names answer 502 until the server runs.

## 4. Copy the operator keys (only with the operator's explicit permission)

The operator folder holds the payer's wallet seed and the contract keys of preprod. **Only one payer may ever run
with it**: the preprod payer service of the Main PC is removed below and never started again.

On the Main PC (WSL):

```bash
cd ~/nightmail
tools/operator-wallet-service.sh status        # must say inactive; if not: tools/operator-wallet-service.sh stop
tools/operator-wallet-service.sh uninstall     # removes the preprod payer service of this PC (the keys stay)
D=$(date +%F)
cp -a .data/operator/preprod ~/backups/operator-preprod-$D-pretransfer
diff -r .data/operator/preprod ~/backups/operator-preprod-$D-pretransfer && echo backup identical
tar -C .data/operator --exclude='preprod/lock' --exclude='preprod/lock.stale-*' --exclude='preprod/deploy-lock/lock' \
    --exclude='preprod/wallet.log' -czf ~/operator-preprod.tgz preprod
sha256sum ~/operator-preprod.tgz               # note the hash
```

Copy `~/operator-preprod.tgz` (in Windows: `\\wsl.localhost\Ubuntu\home\<user>\operator-preprod.tgz`) to a USB drive,
then delete it from WSL. Carry it on the USB drive only (never by mail, chat or cloud). On the Server PC, copy it to
`C:\nightmail-secrets\` and check that it arrived intact: the hash must be the one `sha256sum` printed on the Main PC
(PowerShell prints it in capitals, compare ignoring case):

```powershell
Get-FileHash C:\nightmail-secrets\operator-preprod.tgz
```

Only if the hash matches, load it:

```powershell
docker run --rm --user root -v nightmail-preprod-operator:/dst -v "C:\nightmail-secrets:/src:ro" --entrypoint sh nightmail-backend:preprod -c "test ! -e /dst/preprod && tar -xzf /src/operator-preprod.tgz -C /dst && chown -R node:node /dst && chmod 700 /dst && find /dst/preprod -type d -exec chmod 700 {} + && find /dst/preprod -type f -exec chmod 600 {} + && ls -la /dst/preprod"
Remove-Item C:\nightmail-secrets\operator-preprod.tgz
```

It refuses to overwrite a folder already copied. Then delete `operator-preprod.tgz` from the USB drive too (the
backups on the Main PC and `D:\Respaldo-NightMail` remain).

If the precheck (step 5) refuses a wallet lock taken on another host, the copy was made while another payer was
running. Make sure that payer is stopped for good (on the Main PC: `tools/operator-wallet-service.sh status`), then set
the lock aside in the volume:

```powershell
docker run --rm --user root -v nightmail-preprod-operator:/dst --entrypoint sh nightmail-backend:preprod -c "mv /dst/preprod/lock /dst/preprod/lock.stale-copied"
```

## 5. Start everything

In two steps, so that no command waits for long. First the payer (with the precheck before it), the proof server and
caddy:

```powershell
cd C:\nightmail-preprod
docker compose up -d proof-server payer caddy
docker compose logs precheck
docker compose logs -f payer
```

- The `up` command returns after a few seconds, once the precheck has finished. Do not press Ctrl+C while an `up`
  command runs: wait for it to return. In `logs -f`, Ctrl+C is safe: it only stops showing the log.
- `precheck` must end with "contracts in this image match the deployment". If it prints ERROR, the payer did not
  start and nothing was changed: the message says what is wrong.
- The payer first catches up with preprod: minutes, maybe more the first time. It is ready when
  `docker compose ps payer` says `healthy`.

Then, once the payer is `healthy`, the server:

```powershell
docker compose up -d server
docker compose ps
```

(Run before the payer is healthy, `up -d server` waits for it, as long as the payer's catch-up takes.)

Done when, from another device of the local network, `https://correo.pruebas.nightmail-test.com/v1/time` answers a
number with a valid padlock.

The issuer's receipt key is created on the first start. The app's preprod network needs its fingerprint:

```powershell
docker compose exec server node infra/backend/receipt-key.mjs
```

## Every day

```powershell
cd C:\nightmail-preprod
docker compose ps                               # state
docker compose logs --tail 100 server           # last lines of a container
docker compose stop                             # stop (the payer saves its wallet first)
docker compose up -d proof-server payer caddy   # start again: the payer first,
docker compose up -d server                     # then the server, once the payer is healthy
```

**Never `docker compose down -v`**: it deletes the volumes, the operator keys included.

Nothing starts by itself: not after a crash, not after a restart of the PC or of Docker Desktop. If a container
stops, it stays stopped (`docker compose ps -a` shows it as exited, `docker compose logs <name>` says why). After a
restart of the PC, open Docker Desktop and run the two start commands above.

Update: build and export the images again (step 1). Then, on the Server PC:

```powershell
cd C:\nightmail-preprod
docker compose stop
docker load -i C:\nightmail-preprod\images.tar
docker compose up -d proof-server payer caddy
docker compose up -d server                     # once the payer is healthy
```

The precheck runs again on every `up` and refuses an image whose contracts are not the deployed ones.

Changed `Caddyfile`: copy the new file over `C:\nightmail-preprod\Caddyfile` (compose mounts it from that folder, it
is not inside the image, so no rebuild or `docker load` is needed) and recreate caddy, which reads it again. The
certificates stay in their volume:

```powershell
cd C:\nightmail-preprod
docker compose up -d --force-recreate caddy
docker compose logs --tail 30 caddy
```

## Limits

Docker Desktop may show every device of the local network to the containers with one same address. The per-address
limits are then shared by all testers together:

- Relayer: raised in `.env.example` for testing (100 operations per hour instead of 20, `NIGHTMAIL_RELAYER_*`).
- Mailbox API: its per-address limits have no setting. Known limitation: with many testers at once, some may get
  "too many requests" for a while.
