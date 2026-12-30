# Development and reference

How NightMail works inside, and how to build, test and configure it. To try the app, start with the [README](README.md).

- [How it works](#how-it-works): [components](#components), [how a plan is obtained](#how-a-plan-is-obtained), [how an address is created](#how-an-address-is-created), [mail between NightMail addresses](#mail-between-nightmail-addresses)
- [Features in detail](#features-in-detail)
- [Repository layout](#repository-layout)
- [Run the tests](#run-the-tests)
- [Manual setup](#manual-setup)
- [Windows demo: more options](#windows-demo-more-options)
- [Configuration](#configuration)
- [Local network and preprod](#local-network-and-preprod)
- [Glossary](#glossary)

## How it works

### Components

| Piece | Where | What it does |
|---|---|---|
| **`NightMailRegistry` contract** | `contracts/src/NightMailRegistry.compact` (Compact, on Midnight) | The registry of plans and addresses. It stores the issued plans, the slots already spent and, for each address, its signing key and the fingerprint (hash) of its encryption key. Its header summarizes what is public and what stays private. |
| **`SendStamp` contract** | `contracts/src/SendStamp.compact` | The circuit of the anonymous send stamp. It is never deployed: the app proves it on your computer and the mail server checks the proof off the chain. |
| **`TestToken` contract** | `contracts/src/TestToken.compact` | The test NightMail token, with a faucet. Only for test networks: it never backs a real payment. |
| **Mail server** | `apps/server` (Node and TypeScript) | Receives mail over SMTP, stores it encrypted for each address, serves the API the app downloads mail from and the delivery API between NightMail addresses, keeps the private boxes, checks the send stamps, issues plans and forwards the app's transactions to the chain (relayer): address proofs, sealed plan purchases and test-token requests. You pay no network fees. It keeps its own copy of the registry, read from the chain. |
| **Payer** | `apps/server/src/bin/operator-wallet.ts` | A separate process, the only one holding the operator wallet and paying the network fees. The server asks it for payments over a local channel. For a purchase or a token request it adds only the DUST fee: it never signs what the user sealed, and it refuses anything outside a strict shape. This way the wallet seed is not in the process that faces the internet. |
| **Desktop app** | `apps/desktop` ([Tauri](https://tauri.app): Rust core and React interface) | The core stores your keys encrypted with your password, downloads and decrypts mail, keeps it in an encrypted database, and signs and encrypts what you send. The interface only displays and has no access to the network or to files. |
| **Midnight helper process** | `apps/midnight-sidecar` (Node and TypeScript) | Launched by the app, it talks to it over standard input and output, opening no ports. It reads the contract state, builds the zero-knowledge proofs with the local proof server and runs the wallet used to pay for the plan. That wallet holds only the shielded token: it uses the indexer but opens no connection to a node. It stores nothing in the clear: the app gives it the wallet seed and the key that encrypts the wallet state it saves. While the wallet is open, its keys are in the helper's memory. |
| **Shared packages** | `packages/core-ts`, `packages/midnight`, `packages/test-vectors` | Server-side cryptography (mailbox encryption, signatures, the mail format between addresses), contract utilities (the same calculations as the chain) and test vectors shared by Rust and TypeScript so both implementations match byte for byte. |
| **Tools** | `tools/dev`, `tools/demo-mailer`, `tools/demo-seed`, `infra/devnet`, `infra/backend` | Scripts to start, build and open the app, sample mail over SMTP, demo network setup, the local Midnight network in Docker (node, indexer and proof server) and the demo backend in Docker (mail server, payer and contract deployment) used by `npm run demo:windows`. |
| **Preprod server** | `infra/preprod` | The server that runs on preprod, in Docker: mail server, payer, proof server, HTTPS and the onion addresses, with its update, backup and watch scripts. |

```
 Your computer                                      NightMail operator
┌───────────────────────────────────┐             ┌──────────────────────────────────┐
│ Desktop app (Tauri)               │  HTTP/Tor   │ Mail server                      │
│  React interface                  │◄───────────►│  Incoming SMTP                   │
│  Rust core: keys, encryption,     │             │  Mailbox and delivery API        │
│  encrypted database               │             │  Plan issuer                     │
│        │ stdio                    │             │  Relayer ──► Payer (operator     │
│  Midnight helper process          │             │              wallet)             │
│  (state, proofs, wallet)          │             └───────────────┬──────────────────┘
│        │                          │                             │
│  Local proof server               │                             │
└────────┼──────────────────────────┘                             │
         │ reads state                                            │ sends transactions
         ▼                                                        ▼
┌───────────────────────────────────────────────────────────────────────────────────┐
│ Midnight: NightMailRegistry (plans and addresses) and TestToken (test currency)   │
└───────────────────────────────────────────────────────────────────────────────────┘
```

### How a plan is obtained

1. NightMail derives a new plan identifier from your 24 words.
2. **Free plan or simulated payment:** the app asks the server for the plan with that identifier, and the operator registers it in the contract. The server returns a signed receipt.
3. **Payment with the NightMail token:** the app builds the purchase on your computer, proves it, pays the exact price from your shielded wallet and seals it, so nobody can change it afterwards. It sends it to the operator's relayer. The payer checks that it has the exact expected shape (one output to the registry, at most one change back to you, nothing else), adds only the DUST fee and sends it. The contract registers the plan in the same operation, and the operator is paid without knowing who pays. Your wallet needs no NIGHT or DUST. The test-token request on test networks follows the same path.
4. In both cases only a fingerprint of the plan is left on the chain, and it does not say whose it is.
5. The plan expires by period. Renewing it follows the same steps and adds a new fingerprint for the same secret, so it gives no extra addresses or sends.

### How an address is created

1. The app proves with a zero-knowledge proof, generated on your computer, that it holds a plan with free slots, without saying which one.
2. It sends the proof to the operator's relayer, which pays the fee (the payer, with the operator's DUST) and sends it to the chain.
3. Each address is created in a single operation, which spends the slot and registers the address together. For a mailbox, the chain receives a fingerprint of the name and a copy encrypted with a key derived from your 24 words (so that restoring can recover it), never the name in the clear. If someone registers the same name first, the whole operation is rejected: nothing is charged, the slot is not spent and you can choose another name. An alias cannot clash with anyone, because its name comes from its own keys.
4. Each address has its own keys, derived from your 24 words, which is why restoring recovers all of them.

### Mail between NightMail addresses

1. To encrypt the message, the recipient's public key is needed. The chain's public registry, which the app reads whole on your computer, holds only its fingerprint, because the key itself is too large for the contract today. The app asks the NightMail server for the keys of a group of at least 50 addresses (all of them, while there are fewer), so the request does not say which one you are going to write to, and uses a key only if it matches the fingerprint. If the server does not hand the key out, the message is not sent: it never falls back to weaker encryption.
2. It signs the message with your address's private key and encrypts it, signature included, with the recipient's public key. The encryption is hybrid: someone has to break both ML-KEM-768 (post-quantum) and X25519 to read it. The date is the server's time, never your clock's, so that an offset in your clock cannot link your addresses.
3. It delivers it to the server anonymously: the delivery carries no signature and does not say who sends it, only a send stamp made for that envelope and that server. The server only sees an encrypted envelope padded to one of a few standard sizes, and stores it the same way as mail arriving over SMTP.
4. The recipient's app decrypts it, looks up the sender in the registry and checks the signature. If it matches, only someone holding that address's private key could have signed it, and the message carries the "verified sender" badge.
5. The first message also carries, inside the encryption, what the other side needs to find the sender's private boxes. Once each side has it, the conversation goes through those boxes and no longer touches either mailbox. If the boxes fail, mail waits: it does not go back to the mailbox by itself. Only a notice signed by the operator, good for 24 hours at most, can open that way, and the app shows it.

## Features in detail

The [README](README.md#project-status) lists what works. These are the details.

- **A profile made with a passkey** also has a password for the computer.
- **Restoring a profile** on a clean computer recovers your mailboxes, your aliases and the mail still on the server. Your history comes from another of your devices or from a copy (Settings, "Copy of your history").
- **Plans expire and are renewed.** A plan is good for the period in which you get it, about a month, and the next one. Renewing the free plan is free. With an expired plan you keep your addresses and still receive mail, but the server may limit or reject what you send. The free plan sends up to 50 messages a day and Night Plus up to 500.
- **Receive mail:** it is downloaded per address and read safely (sanitized and isolated HTML, remote images blocked, links checked before they are opened).
- **Send mail** to up to 10 recipients per message. A message waits in a queue saved on your computer, so closing or locking the app does not lose it.
- **Private boxes.** Once the recipient replies, a conversation between NightMail addresses leaves the mailbox and goes through boxes of one size that carry no name. Only the two ends can tell which boxes are theirs. The server publishes what it receives in rounds of 30 seconds and in random order, and a few seconds after each round every open app downloads that whole round, with mail in it for them or not. Boxes older than that are read in groups of 20. Either way the server does not see which box was wanted.
- **Without a send stamp,** the server can ask your computer for a proof of work instead.
- **Mail shown by conversation,** with an archive.
- **Several profiles on the same computer,** in English or Spanish.
- **Your devices.** Open the same profile on several computers: they tell each other what you read, delete, star, archive and send. You can pass your history to a new device by comparing a code on both screens, and sign a device out from another one.
- **Copies of your history,** encrypted and opened only with your 24 words: in a file, or on the server for up to 7 days.
- **A protected app.** Locking drops the keys at once, sensitive actions are confirmed in a system dialog, and the window is kept out of screenshots. The app remembers the keys of every address it has seen and raises an alarm if one changes.
- **Built-in Tor.** [Arti](https://arti.torproject.org), the Tor Project's Rust implementation, runs inside the NightMail Rust core. The app connects to Tor by itself, reaches the NightMail servers at their onion addresses and gives each address a separate circuit. Each mailbox is checked at its own random moment, never all at once.
- **Sent mail and read state stay between your devices.** Which messages you have read never goes to the server: your devices tell each other. With more than one device, a copy of each sent message goes to your own address, encrypted, so the others get it. The copies leave in batches at random moments, and two privacy modes (Private and Maximum privacy) set how long those batches wait. With a single device, no copy goes up.
- **Mail does not stay on the server.** It is deleted once all your devices have it, or a week after the first one downloaded it; with a single device, at once.
- **Delete mail on the server:** deleted messages are removed from the server, not only hidden in your app.
- **The NightMail token** is a shielded test currency with no real value for now. Anyone can request it to simulate a private payment. The request is built and sealed on your computer, and the sponsor sends it.
- **Preprod.** Creating addresses, sending, replying and restoring a profile work there. The registry contract on preprod was updated in place on 27 December 2026 so that plans expire.
- **Timing correlation.** Random waits, rounds and a paced queue already work, and there is an experimental option that adds decoy writes (Settings, "Cover writes", off by default).
- **Prover.** We do not plan a prover in the cloud: whoever builds your proofs sees the secret of your plan, and with it could list all your addresses.

## Repository layout

| Folder | What it holds |
|---|---|
| [`apps/desktop`](apps/desktop/README.md) | The desktop app: Rust core and React interface (Tauri). |
| [`apps/server`](apps/server/README.md) | The mail server and the payer, plus the `deploy-contracts`, `fund-night` and `send-night` commands. |
| [`apps/midnight-sidecar`](apps/midnight-sidecar/README.md) | The Midnight helper process: registry state, proofs and the payment wallet. |
| [`contracts`](contracts/README.md) | The `NightMailRegistry`, `SendStamp` and `TestToken` Compact contracts, and how a deployed one is updated. |
| [`packages/core-ts`](packages/core-ts/README.md) | Server-side cryptography and the mail format between addresses. |
| [`packages/midnight`](packages/midnight/README.md) | Registry utilities shared by the server and the helper process. |
| [`packages/pow-wasm`](packages/test-vectors/pow/README.md) | Equi-X (the proof of work of Tor) compiled to WebAssembly for the server, rebuilt identically by its `build.sh`. |
| [`packages/test-vectors`](packages/test-vectors/README.md) | Test vectors shared by Rust and TypeScript, and the protocol spec. |
| [`infra/devnet`](infra/devnet/README.md) | The local Midnight network in Docker. |
| [`infra/backend`](infra/backend/docker-compose.yml) | The demo backend in Docker (mail server, payer and contract deployment), used by `npm run demo:windows`. |
| [`infra/preprod`](infra/preprod/README.md) | The preprod server in Docker: installation, updates, backups and alerts. |
| [`tools/dev`](tools/dev) | Scripts to set up, start, build, open and stop everything. |
| [`tools/demo-mailer`](tools/demo-mailer/README.md) | Sends sample mail over SMTP. |
| [`tools/demo-seed`](tools/demo-seed/README.md) | Prepares the demo network (filler bonos). |
| [`design`](design) | Logo, fonts, icons, sounds and the color tokens of the app. |
| [`vendor/mail-parser-0.11.9`](vendor/mail-parser-0.11.9/README-NIGHTMAIL.md) | The mail parser used by the app, patched against hostile mail. |

## Run the tests

```bash
npm test               # unit tests of every package and the Rust core (cargo test)
npm run typecheck      # TypeScript in every package
npm run lint:rust      # clippy on the Rust core, warnings are errors
```

Run them after `npm run demo` (or the manual setup below): some packages need the compiled contracts. The slower suites need the local network running: `npm run test:devnet -w apps/server`, `npm run test:devnet -w apps/midnight-sidecar` and `npm run test:e2e -w apps/server` (the last one also needs the payer and the mail server).

The workflows in `.github` use only actions pinned to a commit, and CI fails if one is not.

## Manual setup

<details>
<summary>The steps <code>npm run demo</code> runs, one by one</summary>

The first time, on Linux or WSL:

```bash
npm ci --ignore-scripts                  # dependencies of all packages, without running their install scripts
bash tools/vendor-base-styles.sh         # base stylesheet
npm run compile -w contracts             # contracts with ZK keys
npm run compile:sim -w contracts         # simulator version
npm run devnet:up                        # node, indexer and proof server in Docker; waits until healthy
NIGHTMAIL_NETWORK=undeployed npm run deploy-contracts -w apps/server -- --price 100
bash tools/dev/build.sh                  # builds the desktop app (debug version)
```

On the local network the operator wallet uses the public seed of the development network, which already has funds. The deployment saves the contract addresses in `.data/operator/undeployed/contracts.json`.

When the contracts change (for example after a `git pull`), `up.sh` refuses to start. Run `npm run demo` once: it compiles the contracts again, keeps the old deployment in `.data/operator/undeployed.old-<date>` and deploys them again. Addresses created before that no longer work, so close the app, open it again and create new ones.

Every day:

```bash
bash tools/dev/up.sh                     # local network, payer and mail server
bash tools/dev/window.sh                 # opens the app with your profiles in .data/dev/perfiles
bash tools/dev/mail.sh name@nightmail.local   # sends sample mail to one of your addresses
bash tools/dev/down.sh                   # stops the payer and the server (add --devnet to also stop the network)
```

- `window.sh` keeps all your profiles in one folder, `.data/dev/perfiles` (the app adds and switches between them). `window.sh other-folder` opens the app with an empty folder in `.data/dev/profiles/other-folder`, for example to test restoring with the 24 words on a clean computer or to open two windows at once. Do not open two windows on the same folder at once.
- Logs are kept in `.data/dev/` (`payer.log`, `server.log`, `window.log` and `window-<folder>.log`).
- Mail on the local network uses the domain `nightmail.local` and enters over SMTP at `127.0.0.1:2525`.

Native Windows app by hand, only if you do not use `npm run demo:windows`. It expects a WSL copy at `~/nightmail` in the default WSL distribution, already set up as above.

1. Set up mirrored networking, so that the WSL ports answer on Windows: add `networkingMode=mirrored` under `[wsl2]` in `%UserProfile%\.wslconfig` and run `wsl --shutdown`. Install on Windows Node.js 24.12.0 or later, Rust (MSVC) 1.92 or later, Visual Studio Build Tools, WebView2 and [Strawberry Perl](https://strawberryperl.com).
2. In the Windows copy, run `npm ci --ignore-scripts` and copy `vendor/base-styles` and `contracts/managed` into it from the WSL copy. In WSL, run `bash tools/dev/up.sh`.
3. On Windows, with the app closed:

```powershell
powershell -ExecutionPolicy Bypass -File tools\dev\build.ps1
powershell -ExecutionPolicy Bypass -File tools\dev\window.ps1
```

`window.ps1` reads the receipt key and the contracts from `~/nightmail` in the default WSL distribution (`-WslRepo` or `-Distro` to change it). Options: `-ProfilesDir` for the named folders, `-TargetDir` for the build folder.

</details>

## Windows demo: more options

The first run of `npm run demo:windows` builds the backend image, compiles the contracts and deploys them. Later runs reuse everything and do not open a second window. The app is downloaded prebuilt, and checked against `SHA256SUMS.txt` before it runs, or built locally with `npm run demo:windows -- -Build`.

To start the local demo from scratch, first back up the backend data. It holds the operator wallet seed and the contract keys, so keep the copy in a private place: `docker cp nightmail-backend-deploy:/app/.data/operator nightmail-operator-backup`. Then run `docker compose -f infra/backend/docker-compose.yml down -v` and `npm run demo:windows` again. It deletes the backend's keys and mailboxes of the local demo, and the next run deploys new contracts.

Alternative with WSL (Ubuntu) instead of the backend in Docker: clone to `C:\nightmail`, run `bash /mnt/c/nightmail/tools/dev/demo-wsl.sh` in an Ubuntu terminal and keep it open, then run `npm run demo:windows -- -Wsl` on Windows.

## Configuration

Copy the template and fill in what you need:

```bash
cp .env.example .env
```

- `.env` only holds secrets and is not versioned. There are two, both for preprod: `BLOCKFROST_PROJECT_ID`, which the server reads at startup, and `NIGHTMAIL_APP_BLOCKFROST_PROJECT_ID`, which is embedded in the desktop app when it is built (without it the app still builds, and preprod stays offline). Anyone can extract the second one from the app, so use a separate Blockfrost project for it.
- The remaining options (ports, domain, relayer and payer limits, plan issuer and app options) are read from the shell environment. `.env.example` lists them with their default values (the purchase and mint caps of the payer are in `infra/preprod/.env.example`).
- The payer limits the DUST it spends on each kind of operation: `NIGHTMAIL_PAYER_{RELAY,PURCHASE,MINT,ISSUE}_DUST_PER_HOUR` per hour, `NIGHTMAIL_PAYER_DUST_PER_DAY` in the last 24 hours for all of them together (kept on disk, so a restart does not reset it) and `NIGHTMAIL_PAYER_{CALL,PURCHASE,MINT}_MAX_FEE` (in DUST) per transaction. A purchase or request that would cost more than its limit is not sent.
- The desktop app needs `NIGHTMAIL_ISSUER_RECEIPT_KEY`, the fingerprint of the key the server signs receipts with. The server prints it on startup and the `tools/dev` scripts pass it automatically.

## Local network and preprod

| | Local network (`undeployed`) | Preprod |
|---|---|---|
| Purpose | Development, tests and demo | Pre-production network of Midnight |
| How it is chosen | `NIGHTMAIL_NETWORK=undeployed` | `NIGHTMAIL_NETWORK=preprod` (default value) |
| Node and indexer | Docker, `infra/devnet` | [Blockfrost](https://blockfrost.io), with the two keys in `.env` (see [Configuration](#configuration)) |
| Operator wallet | Public development seed, with funds | New random seed in `.data/operator/preprod/`, which must be funded with test NIGHT from the preprod faucet (the operator only: users need none) |
| Contracts | Deployed with `deploy-contracts` | Already deployed. The registry was updated in place once ([contracts/README.md](contracts/README.md)) |
| Desktop app | Yes | Yes (a Preprod profile) |

The operator data of each network (wallet seed, keys and state) is kept in `.data/operator/<network>/`, outside git. **Back up** from that folder `seed` (the operator wallet), `maintenance-key-registry` (without it, circuits cannot be added to the contract later; on a public network it is replaced by a committee of keys kept off the server, see [contracts/README.md](contracts/README.md), "Maintenance") and `operator-sk` (without it, plans cannot be issued).

## Glossary

- **Plan:** how many addresses you can have. Free: 1 mailbox and 2 aliases. Night Plus: 5 mailboxes and 20 aliases.
- **Bono (voucher):** the record of one plan in the registry. The code and tools call it a bono; the app calls it a voucher. It does not say whose it is.
- **Slot:** one place in a plan's quota. Each address spends one.
- **Period:** the unit in which plans expire, about a month. The operator starts each one in the contract.
- **Nullifier:** a public value that marks a slot as spent. It comes from your secret, so nobody can tell which plan it belongs to, and the same slot cannot be spent twice.
- **Address:** a **mailbox** (a name you choose) or an **alias** (a random name that comes from its own keys). Each one has its own keys. The registry holds its public signing key and the fingerprint of its public encryption key.
- **Send stamp:** a zero-knowledge proof that goes with a delivery and shows that its sender has a plan and sends left today, without saying who it is. It is good once, for one envelope and one server.
- **Private box:** a block of about 4 KB that the server stores under an id only the two ends of a conversation, or the devices of one profile, can work out.
- **Relayer:** the part of the server that sends the app's transactions to the chain: address proofs and sealed purchases or test-token requests. The operator pays the fee.
- **Payer:** the separate process that holds the operator wallet and pays the network fees. It only adds the DUST fee and never signs what the user sealed.
- **Sponsor:** the relayer and the payer together, when they pay the fee of a plan purchase or a test-token request.
- **Sidecar:** the Midnight helper process the app launches (`apps/midnight-sidecar`).
- **Proof server:** the Midnight service that builds the zero-knowledge proofs. Here it runs on your computer, in Docker. It sees the secret of your plan, so it must stay on your computer.
- **NIGHT and DUST:** NIGHT is Midnight's token. DUST is the resource that pays Midnight fees, generated by the NIGHT a wallet holds. Only the operator's wallet holds them: a user's wallet has neither. On test networks both have no value.
- **NightMail token:** the test token (`TestToken`) used to pay for Night Plus. It has no value.
