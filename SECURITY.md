# Security

## Important notice

NightMail is hackathon software under active development. It runs on a local test network (devnet) and on Midnight's **preprod** test network. It is provided as is, without any warranty. **Do not use it with real funds or for important mail.** The tokens it uses (test NIGHT and DUST, and the demo's TestToken) have no value.

## Supported versions

Only the latest version of the `main` branch is supported. NightMail is alpha software built for a hackathon, so there are no older releases that receive fixes.

## How to report a vulnerability

Report it **privately**, never in a public issue:

1. Open the **Security** tab of this repository on GitHub.
2. Click **Report a vulnerability** (GitHub Security Advisories).
3. Describe the problem, the affected version or commit and, if you can, the steps to reproduce it.

We will answer in that same private advisory. Please do not publish the details until there is a fix or we have agreed on a date with you.

## Scope

In scope:

- **Desktop app** (`apps/desktop`): the Rust core, the interface and the Midnight helper process (`apps/midnight-sidecar`). For example: leaks of the seed phrase or of keys, mail that is decrypted or shown where it should not be, and links or content of an email that escape the reader.
- **Mail server** (`apps/server`): SMTP reception, the mailbox API, the plan issuer and the relayer.
- **Payer** (`apps/server/src/bin/operator-wallet.ts`): the process that holds the operator's wallet.
- **Contracts** (`contracts/`): the address registry and the test token.
- The project's own libraries in `packages/`.

Out of scope:

- Limits the project already states (for example, that the operator sees the plans it issues, or that without Tor the operator can see the IP address of connections).
- Vulnerabilities in third-party dependencies that do not affect NightMail in a concrete way. Report those to their project.
- Volume-based denial-of-service attacks against the test network.

## What we see and what we don't

NightMail is built so that the operator cannot join your addresses and cannot read your mail. That is a design goal, and this section says where it holds and where it does not today. It is alpha software: this list will change.

### What the server sees

- **Between NightMail addresses:** per mailbox, how many messages it holds, their size band, the minute each arrived, and when the mailbox is checked and when mail is deleted (once all your devices have it, or a week after the first download). It does not see the content (encrypted on your device) nor who wrote it. It knows each mailbox by a code, not by its address: an alias can be read back from that code, and a chosen name can be guessed. Which messages you have read never goes to the server: only your devices tell each other.
- **Which mailboxes are checked in the same sessions.** Each mailbox is checked on its own Tor circuit, but the app starts and stops checking all of them together. Over days, the server could notice that several mailboxes are always active at the same hours and infer that they belong to one person. This is a known limit and it is not fixed yet.
- **That someone is about to write to one address of a group.** The first time the app writes to an address it asks the server for the encryption keys of at least 50 addresses at once, on a Tor circuit of its own and without a signature. While fewer than 50 addresses are registered, the group is all of them. The server can refuse to hand a key out, and then the message is not sent, but it cannot put another key in its place: the app checks it against the fingerprint on the chain.
- **Sent copies, only with more than one device.** Then the delivery to the recipient and, some minutes or hours later, your own copy of the sent mail arrive at the server, so your other devices get it. A server that looks at times could tie sender and recipient. The copy goes to your own address, is encrypted, and is deleted once all your devices have it or a week after the first download. With a single device no copy goes up.
- **Private boxes.** When the server has them, the mail of a conversation between NightMail addresses once the recipient has replied (until then it goes to the recipient's mailbox), and what your devices tell each other (what you read, delete, star and send, and which mail each one holds), go through private boxes: blocks of one size (about 4 KB) written over Tor under ids that only the two ends can work out. The server sees each write of a box, and when. An open app downloads every round of new boxes whole, the same for everyone, so receiving one does not show. If the download of a round fails, the app reads nothing and tries again at the next one. After three failures in a row, or if the server does not have that round or the app is more than five behind, it takes a list of the new boxes, also the same for everyone, and asks for the ones it wants in groups of 20: that does show that something came, and the server could cause it on purpose. Boxes from before (written while the app was closed, for example) are asked for in groups of 20, or one by one when the app starts following a conversation without knowing where it was, and the server sees those requests and when they come. The server keeps a box up to 67 days, or until its reader collects it. It does not see whose a box is, nor which boxes go together, nor whether a box is mail or a note between your devices. Long mail (a long text or attachments) is different: its box holds only a ticket, and the mail itself goes up in pieces that the recipient's app downloads apart, each on a Tor circuit of its own. The server sees the upload and later the download of the same pieces, though not whose they are, and whoever watches either connection sees the extra traffic. The server also sees when a box is collected, and the cover writes the app can add go to a reserved box that the server recognises and drops.
- **The channel between your devices** is one more chain of private boxes, a new one each day, that only your profile's devices can find. To the server those boxes look like any others. A device that is signed out deletes its profile and the mail it held.
- **Your history copy.** When you keep a copy on the server, or pass your history to a new device, the server sees that a copy is uploaded and downloaded, when, and its size in steps of 256 KiB. It is encrypted and only opens with your profile. It is kept under a name that only your 24 words give, so the server can tell that two copies come from the same profile, though not which addresses that profile has. It stays up to 7 days, until you delete it or a new copy replaces it.
- **Mail from outside NightMail** (SMTP) reaches the server in plain text before it is encrypted for you. We see and could copy it at that moment. Only end-to-end mail between NightMail addresses is protected from us.
- **A passkey on a phone or tablet** is asked through a tunnel service of Apple or Google, only when a profile is created or restored. NightMail's server takes no part in it. That service sees that a passkey is being used, when, and the address of the phone, which connects by itself, without Tor; this computer goes through Tor, unless you chose to connect without it. It does not see the secret, which is encrypted between the two. Whoever sees the QR code and is near you could answer in place of your phone: do not show it to anyone.
- **Your IP address**, only if you connect without Tor. With the built-in Tor, the server sees Tor, not you. The app has a "no Tor this time" button, and a free plan requested without Tor is rate limited by IP.

### What the indexer (Blockfrost or the operator's) sees

When each Tor circuit reads the chain, the indexer sees that something connects at that moment. The app reads the whole state, so it does not reveal which mailbox it is looking for. But the app trusts what the indexer answers: a dishonest indexer could serve stale or false data, and there is no second source yet.

### What the operator sees and keeps

- Their database and logs: everything in the server list above.
- The issuer: it sees the IP of a free-plan request made without Tor (for the per-IP limit) and, once payments are real, who paid. That ties a person to "has a plan", never to any address. The requests it stores carry no IP and are purged after 7 days.
- Backups: a deleted message can survive for up to 4 days, in the server's daily snapshot (up to 1 day) and in the daily backups (the last 3 days), and in the database journal until the daily compaction [these periods may change]. The backups are encrypted to a key kept off the server PC; whoever holds that key and a backup can still see the envelopes and per-mailbox figures of those days.
- Spent-stamp nullifiers for 2 days. They identify nobody.

### What nobody sees

- The content of a mail between NightMail addresses (the operator, the indexer and Midnight's validators only see an encrypted envelope).
- Who sent it: the sender is inside the encrypted message, and its signature is checked by the recipient.
- Which addresses belong together, from the chain alone. Each address spends a slot with a zero-knowledge proof and the contract never learns which plan it was.

### What we could be forced to hand over today

- The encrypted envelopes and the per-mailbox figures above, and backups up to 3 days old (encrypted to a key that is not on the server PC).
- What the issuer and the relayer hold (see above), and the relayer's transactions.
- We could be ordered, for the future, to copy outside mail before it is encrypted, or to log IP addresses (with Tor we would only see Tor nodes).
- We **cannot** hand over the content of end-to-end mail, nor a list of the addresses of a person, except by the timing inference described above.

### Powers the operator keeps

- The operator issues the free plans, is the only relayer, sets prices and rounds, and holds the maintenance authority of the contract, which lets it change the contract's circuits. That is more than quotas: a circuit added that way could replace the keys of an address, so that new mail to it is sealed for someone else. It cannot read old mail or recover past secrets with it. On the test networks that authority is a single key kept in the operator folder; for mainnet it is a committee (2 of 3) whose keys are not on the server, and every change is announced before it is signed (`contracts/README.md`, "Maintenance"). The chain enforces the signatures but not the wait, so the app checks it: it knows every circuit and verifier key of the contract and how many times the contract was maintained, and refuses to use a contract with anything it was not told about.
- It can refuse or delay delivery, keep what it says it deletes, and issue a plan only to one person to isolate them.
- It publishes the app: a modified app would be able to read your keys. Releases are not signed yet and the prebuilt app is a debug build. Check `SHA256SUMS.txt`.

### Other limits

- Chosen mailbox names can be tested against the chain with a dictionary, and the chain cannot be erased. Random aliases do not have this problem.
- There is no forward secrecy: someone who stored encrypted mail and later gets your 24 words could read it.
- The encryption of mail between NightMail addresses is hybrid post-quantum (ML-KEM-768 and X25519). The signatures are not post-quantum (Ed25519), so a future quantum computer could forge them, though not read past mail with that. The libraries used for ML-KEM and X-Wing have not been independently audited, and neither has our own code around them.
- The signature of a mail proves who wrote it to the recipient, who can show it to others.
- The zk prover must run on your computer. A remote prover would see the secret of your plan and so could list your addresses.
- No external audit has been done. Do not trust the word "private" more than this page.
