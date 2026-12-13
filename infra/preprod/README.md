# NightMail preprod server (local network only)

The NightMail server on the Midnight preprod network, on a Windows PC of the local network, behind HTTPS with real
Let's Encrypt certificates. Nothing is opened on the router: only devices on the same local network reach it.

| Name | What | Inside |
|---|---|---|
| `https://pruebas.nightmail-test.com` | answers "NightMail preprod test server" (a check that HTTPS works) | caddy |
| `https://correo.pruebas.nightmail-test.com` | mailbox API | server:8787 |
| `https://emisor.pruebas.nightmail-test.com` | issuer (bonos) | server:8788 |
| `https://direcciones.pruebas.nightmail-test.com` | relayer (address creation) | server:8789 |
| `http://<56 letters>.onion` (three addresses: correo, emisor, direcciones) | the same three servers, through Tor | tor -> caddy -> server |

The three .onion addresses are created by tor on its first start and kept in its volume. Read them with
`docker exec nightmail-preprod-tor onion` (it also checks that each one answers through Tor).

Containers: `proof-server`, `precheck` (one-shot), `payer`, `server`, `caddy`, `tor`. Only caddy is published to the
local network (port 443). tor publishes the onion services through the Tor network and opens no port here. The proof server is published on this PC's loopback only (127.0.0.1:6300, never the local
network), so that the NightMail app on the Server PC itself reuses it instead of starting a second one next to the
payer. Details in `docker-compose.yml`.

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
git status --short            # should print nothing: the images are built from this commit
docker build -f infra/backend/Dockerfile -t nightmail-backend:preprod .
docker build -t nightmail-caddy:preprod infra/preprod/caddy
docker build -t nightmail-tor:preprod infra/preprod/tor
docker pull midnightntwrk/proof-server:9.0.2    # only if the image is not already present (docker image ls)
# Must print sha256:787ef99db4b4706eb14d94ad389ca45f1c09bcdf740afecb01899bfbda63dc64 (the proof server already used on preprod)
docker image inspect midnightntwrk/proof-server:9.0.2 --format '{{join .RepoDigests " "}}'
mkdir -p /mnt/d/nightmail-preprod
docker save -o /mnt/d/nightmail-preprod/images.tar nightmail-backend:preprod nightmail-caddy:preprod nightmail-tor:preprod midnightntwrk/proof-server:9.0.2
git rev-parse --short HEAD > /mnt/d/nightmail-preprod/COMMIT.txt   # the code inside the images
cp infra/preprod/docker-compose.yml infra/preprod/Caddyfile infra/preprod/prepare-volumes.sh infra/preprod/.env.example infra/preprod/README.md infra/preprod/actualizar.ps1 /mnt/d/nightmail-preprod/
mkdir -p /mnt/d/nightmail-preprod/watch
cp infra/preprod/watch/*.ps1 infra/preprod/watch/*.cjs /mnt/d/nightmail-preprod/watch/   # alerts and backups, see "Watch and backups"
```

Carry `D:\nightmail-preprod` to the Server PC (USB drive or a shared folder of the local network). It holds no
secret.

## 2. Prepare the Server PC (PowerShell)

1. Copy the folder to `C:\nightmail-preprod` and load the images:

   ```powershell
   docker load -i C:\nightmail-preprod\images.tar
   docker image inspect nightmail-backend:preprod nightmail-caddy:preprod nightmail-tor:preprod midnightntwrk/proof-server:9.0.2 --format "{{.Id}}"
   ```

   The last command must print four lines and no error. The compose file never downloads images (`pull_policy:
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

5. Keep the PC awake and set up the alerts and the daily backup: section "Watch and backups" below (W1 to W3).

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
docker compose up -d proof-server payer caddy tor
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
number with a valid padlock, and `docker exec nightmail-preprod-tor onion` prints OK for the three .onion addresses
(a minute or two after tor starts).

The issuer's receipt key is created on the first start. The app's preprod network needs its fingerprint:

```powershell
docker compose exec server node infra/backend/receipt-key.mjs
```

Right after this first start, copy that receipt key once to the offline key backup: "Watch and backups", W6.

The keys of the three .onion addresses are created on tor's first start. They ARE the addresses: copy them once to
the secrets folder, then to the USB key backup, like the operator keys (the daily backup never holds them):

```powershell
docker run --rm --network none --user root -v nightmail-preprod-onion:/var/lib/tor:ro -v "C:\nightmail-secrets:/dst" --entrypoint onion nightmail-tor:preprod export /dst
Copy-Item -Recurse C:\nightmail-secrets\onion-keys E:\
```

`E:` is the USB key backup (change the letter). The first command prints the three addresses. It never overwrites an
earlier export with other keys. `actualizar.ps1` reminds you while the keys in the volume are not the exported ones.

## Every day

```powershell
cd C:\nightmail-preprod
docker compose ps                               # state
docker compose logs --tail 100 server           # last lines of a container
docker compose stop                             # stop (the payer saves its wallet first)
docker compose up -d proof-server payer caddy tor   # start again: the payer first,
docker compose up -d server                         # then the server, once the payer is healthy
docker exec nightmail-preprod-tor onion             # the .onion addresses, and whether they answer through Tor
```

**Never `docker compose down -v`**: it deletes the volumes, the operator keys included.

At every start and then every 24 h the server writes consistent copies of its databases: mailboxes and address index
to `/app/.data/server/preprod/snapshots/<registry-address>.sqlite`, issuer requests to
`/app/.data/server/preprod/issuer/snapshots/issuer.sqlite`. Those copies, not the live `.sqlite` files, are what the daily backup takes.

### The server never sees the operator keys

Only `precheck` and `payer` mount the operator volume (wallet seed, contract keys, wallet state). The mail server runs
as another user (1001) and gets from the payer only its socket and a copy of `contracts.json`, through the
`nightmail-preprod-payer-shared` volume (read-only for it). The issuer's files (`issuer.sqlite`, its snapshot and
`issuer-receipt-key`) live in the server volume, under `preprod/issuer/`.

Before every start, the one-shot `prepare` service (`prepare-volumes.sh`, as root, without network) gives each volume
its owner and, the first time, moves the issuer's files from the operator volume to the server volume. Do that first
start with everything stopped (`actualizar.ps1` stops it all first). If a file is in both places, `prepare` stops
and moves nothing (`docker compose logs prepare` says which): that happens only if an older image ran again after
the move. Keep the newer file by hand and delete the other.

The images must be rebuilt for this (`.data` must be crossable by the server's user, Dockerfile).

### The keys that should not be on this PC

Two keys in the operator volume can do more than this server needs them to, and on a public network neither stays
on the machine that serves:

- **The contract's maintenance key** (`maintenance-key-registry`) can change the contract's circuits. The payer never
  uses it. On preprod it is one key and it stays in the key backup; for mainnet the authority is handed to a
  committee of keys made and kept on other machines (2 of 3), every change is announced before it is signed, and
  the file is deleted from the volume. The procedure and its commands are in `contracts/README.md`, "Maintenance":
  the proposal is prepared on the Main PC, signed where each key lives and sent from the machine that holds the
  operator wallet. The watch reports any maintenance update it did not expect (W3).
- **The operator secret** (`operator-sk`) is what `issueBono` and `advancePeriod` are proved with. It is the preimage
  of a hash inside a zero-knowledge proof, not a signature key, so no HSM can hold it: the process that proves must
  read it. What can be done is to keep that process, the payer, on a machine of its own. The mail server only needs
  the payer's Unix socket and its copy of `contracts.json` (the `payer-shared` volume), so the payer, its volume and
  the proof server can run on a second machine that accepts no connections from the internet, with the socket
  brought over by an SSH tunnel that the payer's machine opens (OpenSSH forwards Unix sockets: `ssh -N -R <socket on the
  server>:<the payer's socket> server-host`, with `StreamLocalBindUnlink yes` on the server host). This split has not been set up or tried: it has to be done before mainnet.

### Hardened containers

Every container runs with a read-only root filesystem (it writes only to its volumes and to a `/tmp` in memory),
without Linux capabilities, unable to gain privileges, and with caps on memory and processes (memory caps in `.env`,
`*_MEM_LIMIT`). caddy no longer runs as root: it listens on 8443 inside its container, published as 443 (`prepare`
gives its volume to its user). Two networks: `front` (caddy, tor, the mail server) and `back` (payer, precheck,
proof server), so neither caddy nor the server can reach the proof server, which receives the payer's witnesses.

The proof server is Midnight's image: it is not read-only (its writes outside its volume are not known), the rest
applies. tor keeps its SOCKS port on the loopback it shares with caddy, which only `onion check` uses.

Nothing starts by itself: not after a crash, not after a restart of the PC or of Docker Desktop. If a container
stops, it stays stopped (`docker compose ps -a` shows it as exited, `docker compose logs <name>` says why). After a
restart of the PC, open Docker Desktop and run the two start commands above.

Stopping on purpose: create the `PAUSA` file first, so the watch does not alert, and delete it after starting again
("Watch and backups", W4).

Update: build and export the package again (step 1). On the Server PC, copy the package folder from the USB drive
anywhere (for example `C:\paquete`) and run:

```powershell
powershell -ExecutionPolicy Bypass -File C:\paquete\actualizar.ps1
```

It pauses the watch, stops the server, copies the new files into `C:\nightmail-preprod` (never `.env` or
`C:\nightmail-secrets`), loads the images, starts the payer, tor and then the server, checks the HTTPS name and the
three .onion addresses through Tor, prints OK or FALLO for each step and, at the end, the .onion addresses. While
the server is still stopped it also asks Caddy for a mailbox (a 502) and checks that Caddy's log holds no request
data (client address, path or headers); if it does, it says how to empty it. The precheck runs again on every start and refuses an image whose contracts are not the
deployed ones.

Changed `Caddyfile`: copy the new file over `C:\nightmail-preprod\Caddyfile` (compose mounts it from that folder, it
is not inside the image, so no rebuild or `docker load` is needed) and recreate caddy, which reads it again. The
certificates stay in their volume:

```powershell
cd C:\nightmail-preprod
docker compose up -d --force-recreate caddy tor
docker compose logs --tail 30 caddy
```

tor shares caddy's network, so whenever caddy is recreated, tor must be recreated with it (as above;
`docker compose restart caddy` restarts tor by itself). If tor is left behind, its healthcheck fails and the watch alerts. Its
keys stay in their volume: the .onion addresses do not change.

## Watch and backups (Server PC)

Two scheduled tasks of Windows, for your user, in the folder `C:\nightmail-preprod\watch`:

- **NightMail vigilancia** (`watch.ps1`): every 10 minutes, and 3 minutes after you sign in, it looks at Docker, the
  containers, the payer's state, the last log lines, the backups and the free disk space. When something needs you, a
  notification appears on this PC's screen and stays until you click it. It only reads: it never starts, stops or
  restarts anything, and it calls nothing on the internet. The same alert comes back at most every 6 hours.
  Every alert is also written to `C:\nightmail-preprod\watch\alerts.log`.
- **NightMail copia** (`backup.ps1`): every day at 04:00 (or as soon as the PC is on, if it was off) it copies the
  mailboxes and the address index, the issuer's database and the small payer and contract files into the backup
  folder, one folder per day, and keeps the newest 3. The databases and the payer's journal are encrypted to the
  backup key (W2), whose secret part is never on this PC: a mail deleted from a mailbox is gone
  from every copy within 4 days. It copies the daily snapshots the server writes itself (at
  every start and every 24 h), so the server is never stopped for it. It never copies the wallet seed, the operator
  keys, the onion keys or the wallet state (those are backed up elsewhere, step 4 and step 5). Of the onion services it
  keeps only the three addresses and a fingerprint (SHA-256) of each key: once tor runs, the day is an ERROR (and the
  watch alerts) if the onion volume is missing or a key differs from the previous day's (keys lost and recreated, so
  the app no longer reaches the server by Tor; W8 brings them back). A changed key stays an ERROR every day until W8
  brings the old keys back (or `watch\aceptar-llaves-onion.ps1` accepts the new ones on purpose, W8): the fingerprints
  they should have are kept in `onion-keys-expected.sha256` in the backup folder, and removed by the first backup that
  matches them again.

### W1. Keep the PC awake (PowerShell as administrator, plugged in)

```powershell
powercfg /change standby-timeout-ac 0
powercfg /change hibernate-timeout-ac 0
powercfg /change disk-timeout-ac 0
powercfg /change monitor-timeout-ac 15
Get-NetAdapter -Physical | ForEach-Object { Disable-NetAdapterPowerManagement -Name $_.Name -NoRestart }
powercfg /query SCHEME_CURRENT SUB_SLEEP STANDBYIDLE
powercfg /query SCHEME_CURRENT SUB_SLEEP HIBERNATEIDLE
```

The first two lines: the PC never sleeps or hibernates. The third: the disks never switch off. The fourth: the screen
may switch off after 15 minutes, that is fine. The fifth: the network card never switches itself off to save power.
The last two show the values: in each, the AC line (on a Spanish Windows, "corriente alterna") must end in
`0x00000000`. On a laptop, also make closing the
lid do nothing:

```powershell
powercfg /setacvalueindex SCHEME_CURRENT SUB_BUTTONS LIDACTION 0
powercfg /setactive SCHEME_CURRENT
```

Windows Update may still restart the PC. After any restart nothing of NightMail comes back by itself (on purpose):
the watch's check after you sign in shows "El ordenador se ha reiniciado..." and you start everything by hand as in
"Every day". Docker Desktop's "Start when you sign in" may stay on: it starts no container.

### W2. Install the watch and the daily backup (normal PowerShell, not administrator)

First the backup key, **on the Main PC, never on this one**. In WSL, from the repository:

```bash
node infra/preprod/watch/backup-key.cjs new ~/nightmail-backup-key.txt
```

It prints the public key, `age1...` (not secret: note it for the install command below). The file
`nightmail-backup-key.txt` is the secret key: copy it to the USB key backup next to the operator keys, check the copy
(`node infra/preprod/watch/backup-key.cjs public <copy>` prints the same `age1...`) and keep it off the Server PC.
Without it the backups cannot be opened; with it and a backup, anybody can. The standard `age-keygen` makes the same
kind of key.

The scripts came in the `watch` folder of step 1. Choose the backup folder: a second disk is better than `C:` (if the
Windows disk breaks, the copies survive). The example uses `D:\nightmail-backups`; change the letter to your second
disk (`Get-PSDrive -PSProvider FileSystem` lists them).

```powershell
cd C:\nightmail-preprod\watch
Unblock-File C:\nightmail-preprod\watch\*
Get-ChildItem C:\nightmail-preprod\watch
powershell -ExecutionPolicy Bypass -File C:\nightmail-preprod\watch\install-tasks.ps1 -BackupFolder D:\nightmail-backups -BackupRecipient age1...
```

- Put the `age1...` printed above after `-BackupRecipient`. Already installed without it (an older version): run the
  same command again with it; the tasks and the folder stay as they were. Without a key every backup is an ERROR and
  writes nothing.
- `Get-ChildItem` must list exactly `aceptar-llaves-onion.ps1`, `age.cjs`, `backup-copy.cjs`, `backup-key.cjs`,
  `backup.ps1`, `common.ps1`, `install-tasks.ps1`, `payer-health.cjs` and `watch.ps1`. Windows hides file extensions in the file explorer, so check the names here, not
  there.
- The last command creates the backup folder (only your user can read it), registers both tasks and shows a test
  notification ("La vigilancia y la copia diaria están instaladas..."). Running it again (for example with another
  folder) replaces the tasks.
- Check it now by hand. The watch, in test mode, prints the alerts instead of showing them:

  ```powershell
  powershell -ExecutionPolicy Bypass -File C:\nightmail-preprod\watch\watch.ps1 -DryRun
  ```

- The day after, check the backup log. The last line must say `OK`:

  ```powershell
  Get-Content D:\nightmail-backups\backup.log -Tail 5
  ```

  The first backup needs the server started once with an image that writes snapshots; before that the line says
  `ERROR ... no server snapshot`. A backup can also be made at any time: `Start-ScheduledTask 'NightMail copia'`.

To remove both tasks: `Unregister-ScheduledTask -TaskName 'NightMail vigilancia', 'NightMail copia' -Confirm:$false`.

### W3. What each alert means

| Alert | How it is detected | What to do |
|---|---|---|
| Docker Desktop no está en marcha | `docker info` fails | Open Docker Desktop, then start as in "Every day" |
| El ordenador se ha reiniciado | the PC's start time changed since the last check | Open Docker Desktop, start the payer, then the server |
| ... se ha parado: Midnight no ha respondido en una hora | container stopped with code 69 (payer or server: no answer from the indexer or the node for 1 hour) | Start it again by hand when preprod works again |
| ... se ha parado: hay un error de configuración | code 78 (payer: keys, permissions, network or journal) | Read `docker compose logs payer` before starting it |
| ... se ha parado: ha tenido un error inesperado | code 1 (a crash, or a hung wallet) | Read the log, then start it again |
| ... se ha quedado sin memoria / Docker lo ha detenido a la fuerza | code 137 | Read the log, then start it again |
| ... se ha detenido de forma ordenada | code 0 (shown once, as a quiet note) | Nothing, if you stopped it |
| ... está en marcha pero no responde bien | Docker's health check says `unhealthy` | Read the log |
| La comprobación previa ha encontrado un problema | the `precheck` container ended with an error | `docker compose logs precheck` |
| El pagador no contesta / aún no está listo | the payer's state (`/health`) does not answer, or is not ready, 30 minutes after it started | Wait (the first catch-up can take hours) or read the log |
| Al pagador le queda poco DUST | DUST below 5,000 (warning) | Plan to add DUST |
| Al pagador le queda muy poco DUST / no tiene DUST disponible | below 1,000, or no spendable DUST coin | Add DUST now: the payer will stop paying |
| La cola del pagador tiene N operaciones esperando | 16 or more of the 32 the payer accepts | Many users at once: watch it |
| El servidor ha rechazado N peticiones por estar ocupado | log line `relayer: refused, busy` | Users saw "try later": watch it |
| El pagador ha llegado a su límite de gasto por hora | log line `hourly DUST cap reached` | Heavy use or abuse |
| El servidor ha llegado a un tope compartido por todos | log line `limits: global cap reached` (section "Limits") | Heavy use or abuse: everyone is refused for a while |
| El servidor está muy cargado (...) y pide a las apps un trabajo de cálculo | log line `limits: proof of work raised, <route>` (section "Limits", "Proof of work") | Heavy use or abuse: users wait a few seconds more; it lowers itself |
| El pagador ha pagado N operaciones que no se aplicaron | the payer's lost-fee count went up, or log line `lost fee:` | Should never happen: keep the payer log |
| El pagador dio por hechos N envíos que al final no se confirmaron | log line `ANSWERED AS INCLUDED BUT` or its count | Keep the payer log |
| Se ha aplicado una actualización de mantenimiento al contrato | log line `registry: MAINTENANCE UPDATE of the contract`, every time | Nothing if you sent it (`maintenance submit`). If not, someone holds the maintenance keys: keep the server log and tell the team |
| El contrato del registro tiene circuitos o claves que este servidor no conoce | log line `registry: THE CONTRACT IS NOT THE KNOWN ONE`, every time | Apps refuse the contract. If you did not change it, stop the server, keep its log and tell the team (`contracts/README.md`, "Maintenance") |
| El servidor ha rechazado N operaciones ... (fallible-transcript) | log line `relayer: refused, not-relayable (fallible-transcript)`, every time | Note the time, to look at it |
| El registro ya tiene N direcciones, más de 800 | last address count in the server log | Capacity to review (reminded once a day) |
| El servidor no ha podido guardar su copia diaria de los buzones | log line `storage: snapshot to ... failed` | Read the server log (often a full disk) |
| La última copia de seguridad ha fallado / es de hace N horas / tiene más de 26 horas | last line of `backup.log`, or the newest daily folder older than 26 hours | Read `backup.log` |
| Queda poco espacio en el disco | less than 10 GB free on `C:`, or 5 GB on the backup disk | Free some space |

### W4. Stopping on purpose: the PAUSA file

Before stopping the server on purpose, create an empty file named `PAUSA` (no extension) in the watch folder. While it
exists no alert is shown (they are still written to `alerts.log`), only one reminder a day that the watch is paused.
Delete it once everything is started again:

```powershell
New-Item -ItemType File C:\nightmail-preprod\watch\PAUSA      # before stopping
Remove-Item C:\nightmail-preprod\watch\PAUSA                  # after starting again
```

Create it with this command rather than with Notepad, which would add `.txt` (and Windows hides the extension).

### W5. Weekly copy off this PC (by hand)

Once a week, copy the newest daily folder to the USB drive or to the Main PC's `D:\Respaldo-NightMail`, and check it
arrived intact. With the USB drive as `E:` (change the letter):

```powershell
$Last = Get-ChildItem D:\nightmail-backups -Directory | Sort-Object Name | Select-Object -Last 1
New-Item -ItemType Directory -Force E:\nightmail-backups | Out-Null
Copy-Item $Last.FullName "E:\nightmail-backups\$($Last.Name)" -Recurse
Get-FileHash "$($Last.FullName)\server\*.sqlite.age", "E:\nightmail-backups\$($Last.Name)\server\*.sqlite.age" | Format-Table Hash, Path
```

The hashes of the two lines must be equal. The copies are encrypted to the backup key; still keep them private.

### W6. Once only: the issuer's receipt key to the offline key backup

The server created `issuer-receipt-key` on its first start on this PC (step 5). It is a secret, so the daily backup
does not copy it, and it exists nowhere else. If it were lost, the app would need a new version. Copy it once, by
hand, to the same offline place as the other operator keys (the USB key backup), right after the first start:

```powershell
docker run --rm --network none --user root -v nightmail-preprod-server:/v:ro -v "C:\nightmail-secrets:/dst" --entrypoint sh nightmail-backend:preprod -c 'test ! -e /dst/issuer-receipt-key && cp /v/preprod/issuer/issuer-receipt-key /dst/ && sha256sum /v/preprod/issuer/issuer-receipt-key'
icacls "C:\nightmail-secrets\issuer-receipt-key" /reset
Copy-Item C:\nightmail-secrets\issuer-receipt-key E:\
Get-FileHash C:\nightmail-secrets\issuer-receipt-key, E:\issuer-receipt-key | Format-Table Hash, Path
Remove-Item C:\nightmail-secrets\issuer-receipt-key
```

`E:` is the USB key backup (change the letter, and put it in the folder where the other operator keys are). The two
hashes must be equal (and equal to the one the first command printed, ignoring capitals). Then put the USB drive away.
Nothing else needs to be done again.

### W7. Restore the mailboxes from a backup (by hand)

Only if the server's database is lost or damaged. Mail that arrived after the copy is lost (at most about a day); the
address index catches up with preprod by itself. The current database is set aside in the volume, never deleted.

The copy is encrypted: open it first where the backup key is (the Main PC, with the USB key backup). Bring the day's
folder there (for example to `D:\restaurar\2026-12-10`) and, in WSL from the repository:

```bash
node infra/preprod/watch/backup-key.cjs open /mnt/e/nightmail-backup-key.txt /mnt/d/restaurar/2026-12-10 /mnt/d/restaurar/2026-12-10-abierta
```

It checks the day's SHA256SUMS first and refuses a damaged copy (choose another day). The `-abierta` folder holds the
opened files and their own SHA256SUMS: carry it to the Server PC (for example to `D:\nightmail-backups\2026-12-10-abierta`)
and delete it from both PCs once restored. Then, on the Server PC:

```powershell
cd C:\nightmail-preprod
New-Item -ItemType File C:\nightmail-preprod\watch\PAUSA
docker compose stop server
$B = 'D:\nightmail-backups\2026-12-10-abierta'
docker run --rm --network none -v "${B}:/b:ro" --entrypoint sh nightmail-backend:preprod -c 'cd /b && sha256sum -c SHA256SUMS'
```

`$B` is the opened day to restore. Every line of the last command must end with `OK`; if not, open it again. Then:

```powershell
docker run --rm --network none --user root -v nightmail-preprod-server:/v -v "${B}:/b:ro" --entrypoint sh nightmail-backend:preprod -c 'set -e; cd /v/preprod; A=aside-$(date +%Y%m%d-%H%M%S); mkdir $A; for f in *.sqlite *.sqlite-wal *.sqlite-shm; do if [ -e $f ]; then mv $f $A/; fi; done; cp /b/server/*.sqlite .; chown -R 1001:1001 /v; chmod 700 /v/preprod; chmod 600 /v/preprod/*.sqlite; ls -la /v/preprod'
docker compose up -d server
docker compose logs --tail 50 server
Remove-Item C:\nightmail-preprod\watch\PAUSA
```

The old files stay in the volume in a folder `aside-<date and time>`. The server is started again by hand, as every
day (the payer keeps running). The issuer and payer files of the backup (`operator\`) are restored only if they are
lost: the issuer's database goes to `preprod/issuer/` of the server volume (with the server stopped), the payer's files
to the operator volume together with the keys from the offline backup (step 4), and never while the payer runs.

A restore drill on a throwaway volume, once after the setup, is a good idea (nothing running is touched). Create the
volume, run the second command with `nightmail-restore-test` in place of `nightmail-preprod-server` (skip the
`compose` lines), check that the `ls` output lists the `.sqlite` file, then delete the volume:

```powershell
docker run --rm --network none --user root -v nightmail-restore-test:/v --entrypoint sh nightmail-backend:preprod -c 'mkdir -p /v/preprod'
# here: the second restore command above, with nightmail-restore-test
docker volume rm nightmail-restore-test
```

### W8. Restore the .onion addresses from the key export (by hand)

Only if the volume `nightmail-preprod-onion` is lost or its keys changed (a new PC, a deleted volume, a backup ERROR
about the onion keys). Without this step the app would need an update with new addresses. `$K` is the export of step 5:
`C:\nightmail-secrets\onion-keys`, or the copy on the USB key backup (`E:\onion-keys`):

```powershell
cd C:\nightmail-preprod
docker compose stop tor
$K = 'C:\nightmail-secrets\onion-keys'
docker run --rm --network none --user root -v nightmail-preprod-onion:/var/lib/tor -v "${K}:/k:ro" --entrypoint onion nightmail-tor:preprod restore /k
docker compose up -d tor
```

The `restore` command checks the export against its `SHA256SUMS` (every line must end with `OK`), sets aside the keys
that were there (never deleted, in `aside-<date and time>` inside the volume) and prints the three addresses, which
must be the usual ones (the daily backups have them in `onion\<name>\hostname`). The server takes the address again
by itself within a minute. The next backup finds the usual keys again and is OK.

Only if the new keys were wanted (new .onion addresses, with an app update that has them), accept them with the script
(never delete the file by hand). It shows the addresses before and now, warns that an unwanted change must be restored
with the steps above instead, asks s/n and, on `s`, rewrites `onion-keys-expected.sha256` with the current fingerprints
and writes an `ACEPTADAS` line to `backup.log`: from the next backup on, the new keys are the usual ones.
`actualizar.ps1` only prints this hint when the keys differ; it never accepts them.

```powershell
powershell -ExecutionPolicy Bypass -File C:\nightmail-preprod\watch\aceptar-llaves-onion.ps1
```

Then export the new keys to the USB again (step 5):

```powershell
docker run --rm --network none --user root -v nightmail-preprod-onion:/var/lib/tor:ro -v "C:\nightmail-secrets:/dst" --entrypoint onion nightmail-tor:preprod export /dst
```

## Limits

The servers never read the address a client connects from: through the .onion addresses every client arrives as
127.0.0.1 (tor itself), and on the local network Docker Desktop may show every device with one same address. So the
limits are caps shared by all testers together, plus limits per mailbox (which only its owner, or mail sent to it,
can use up). When a shared cap is reached, everyone gets "too many requests" until its hour (or minute) ends, the
server log gets a line `limits: global cap reached, <name>` and the watch shows an alert (W3).

| What | Cap | Setting in `.env` |
|---|---|---|
| Issuer: plans | 100 an hour; of them at most 30 free and 30 paid | `NIGHTMAIL_ISSUER_GLOBAL_PER_HOUR`, `NIGHTMAIL_ISSUER_FREE_PER_HOUR`, `NIGHTMAIL_ISSUER_PAID_PER_HOUR` |
| Issuer: requests (real routes) | 3,000 a minute | none |
| Relayer: operations accepted | 300 an hour | `NIGHTMAIL_RELAYER_GLOBAL_PER_HOUR` |
| Relayer: attempts (valid or not) | 600 an hour, then each operation must bring the most proof of work (level 4) | `NIGHTMAIL_RELAYER_ATTEMPTS_PER_HOUR` |
| Relayer: refused by the network | 100 an hour, then each operation must bring the most proof of work (level 4) | `NIGHTMAIL_RELAYER_REJECTED_PER_HOUR` |
| Relayer: test-token requests | 20 an hour | `NIGHTMAIL_RELAYER_MINTS_PER_HOUR` |
| Relayer: requests (real routes) | 3,000 a minute | none |
| Mail: signed requests (mailbox downloads) | 6,000 a minute | none |
| Mail sent from the app | 1,200 attempts an hour and 1 GiB stored an hour | none |
| Mail sent from the app to an address that does not exist | 120 a minute | none |

Per mailbox, unchanged: 120 signed requests a minute, 120 messages and 40 MiB received an hour, 300 MiB in all.
Older `.env` files may still have `NIGHTMAIL_RELAYER_*_PER_IP_PER_HOUR` lines: they are no longer used (the server
does not even receive them) and can be deleted. When every upload slot of a size is taken the app gets "busy" and the
log gets `limits: global cap reached, deliver-slots` too.

### Proof of work

Before a shared cap runs out, the servers ask the apps to solve a small puzzle (Equi-X, the one Tor's onion services
use) before serving them. Someone flooding the server has to solve one per request; a tester sending a few messages
barely notices. It works on its own, per route (mail sent, free plans, paid plans, relayer operations, test-token
requests):

- It turns on (level 1) when a route's shared cap passes half of its hour.
- It goes up one level, at most every 5 minutes, when a cap refuses a request that had solved its puzzle (the flood
  is paying), and down one level per calm hour, never outside `NIGHTMAIL_POW_MIN_LEVEL` and `NIGHTMAIL_POW_MAX_LEVEL`
  (`.env`, defaults 0 and 4; levels 0 to 6).
- Raising it writes `limits: proof of work raised, <route> (level N, effort E)` to the server log and the watch shows
  an alert (W3); lowering it writes `... lowered ...` and `... off ...` (no alert).

| Level | 0 | 1 | 2 | 3 | 4 | 5 | 6 |
|---|---|---|---|---|---|---|---|
| Effort (solutions tried, on average) | none | 64 | 256 | 1,024 | 4,096 | 16,384 | 65,536 |
| Measured in the app (4 threads, average) | none | 0.1 s | 0.2 s | 1.2 s | 3.6 s | 11 s | 41 s |

To force a level (to test it, or under a long attack), add `NIGHTMAIL_POW_MIN_LEVEL=<level>` to `.env` and run
`docker compose up -d server` in `C:\nightmail-preprod`; remove the line and run it again to go back. **For a level
above 4, raise `NIGHTMAIL_POW_MAX_LEVEL` to at least the same number too**: the maximum is 4 when the line is not
there, and with the minimum above the maximum the server refuses to start (its log says
`NIGHTMAIL_POW_MIN_LEVEL is above NIGHTMAIL_POW_MAX_LEVEL`; the app then says it cannot read the server's time).
After it restarts, give it a minute before sending.

Each puzzle can be used once and for 10 minutes; the server keeps at most 200,000 used ones per service, and past
that refuses as "busy" (`limits: global cap reached, pow-<service>-seeds`). It does not protect the per-mailbox
limits (they only hurt their own mailbox) nor stop someone with many computers: it makes a flood cost CPU time. The
app does at most effort 65,536, two puzzles and 8 minutes per operation; past that it treats the server as busy.

### Send stamps

An app with a local proof server can send each envelope with a **stamp**: a zero-knowledge proof that it holds a
plan and has not used up its sends of the day (50 free, 500 paid), without telling which plan or who. A valid stamp
spares the proof of work. `NIGHTMAIL_STAMP` in `.env` sets the mode: `optional` (default: stamps accepted, mail
without one works as before), `off` (stamps ignored) or `required` (mail without a stamp is refused until the next
UTC day; only once every app sends them). The image builds the stamp verifier itself; the server log says
`stamp verifier: ready, checked itself` and `stamps: optional, for @<domain>, N checkpoint roots accepted, registry
period P` at start. If the verifier cannot start, or does not pass its own check, the log says `STAMPS ARE NOT
CHECKED` and stamps are ignored (in `required` the server does not start). Used stamps are kept in the server
database for two days (a few dozen bytes each).

Two things the operator does for stamps (details in `apps/server/README.md`):

- **Once a month, start the registry's next period**: `npm run advance-period -w apps/server -- P`, with `P` the
  period the log shows. Bonos issued two periods before then need renewing. Until it is run for the first time no
  bono expires.
- Nothing for new bonos: after an hour with a group of 16 bonos open, the server fills it with filler leaves so
  the newest bonos can stamp (`NIGHTMAIL_STAMP_GROUP_CLOSE_MIN`, 0 to switch it off). Each filler is one
  transaction paid by the operator.

A stamp is tied to its envelope, to this server's mail domain and to the registry's period, so the apps and the
server must be updated together when the stamp circuit changes (as on 2026-12-13): older apps' stamps are refused
and, in `optional`, their mail goes through the proof of work as if they had none.
