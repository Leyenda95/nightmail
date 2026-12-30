<h1 align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="design/brand/logo-lockup-horizontal-dark.svg">
    <img src="design/brand/logo-lockup-horizontal.svg" alt="NightMail" width="360">
  </picture>
</h1>

<p align="center"><b>Built so even we can't connect the dots.</b></p>

## What NightMail is

NightMail is a private email provider.

- **No account:** your profile is a 24-word phrase that never leaves your device.
- **Independent addresses:** each address (a personal mailbox or a random alias) is a separate mailbox.
- **Anonymous credential:** the right to have addresses is a credential on the blockchain and is proven with a zero-knowledge proof.
- **Little metadata:** between NightMail addresses, the server does not see who wrote a message, and once the recipient replies the conversation goes through boxes that carry no name.
- **Private payment:** a plan can be paid with a shielded token, so the chain does not show who paid.
- **End-to-end encrypted mail:** between NightMail addresses, every message is encrypted on your device before it leaves and only its recipient can open it.

## NightMail compared with other private providers

Proton and Tuta also encrypt mail end to end between their own users. The difference is everything around the message: their servers see its metadata, and you have to trust them not to use it. They also keep your keys on their server, and your addresses and payments hang from one account. With NightMail your keys stay on your device, there is no account and, between its addresses, the server does not see who wrote a message.

| | **NightMail** | Proton Mail | Tuta |
|---|---|---|---|
| **Your keys** | **Your device** | Their server, encrypted | Their server, encrypted |
| **Getting started** | **24 words. No account** | Create an account | Create an account |
| **Your addresses** | **Independent: no key, record or payment links them** | Extra addresses share one account | Extra addresses share one account |
| **Server sees** | **A mailbox code, nothing more** | Sender, recipient, subject, attachment names and your IP | Sender, recipient and your IP |
| **Paying** | **No account. With the shielded token, the chain shows that a plan was bought, not who bought it** | Tied to your account, even with cash or Bitcoin | Tied to your account, even with gift cards |
| **Hidden IP** | **By default: built-in Tor, one circuit per address** | Optional: onion site, with your own Tor | Optional: with your own Tor |

\* Until the recipient replies, mail goes to a mailbox the server knows by a code, not by a name. After that, the whole conversation goes through boxes with no name. All three also see when mail arrives and roughly how big it is, and ordinary mail from outside reaches them readable.

The server cannot join your addresses by what is stored, but it can still **guess** at it from habits: mailboxes that are checked in the same sessions look like one person's (see [what we see and what we don't](SECURITY.md#what-we-see-and-what-we-dont)).

The row on what the server sees is about mail between each provider's own users. Proton and Tuta both say they keep no permanent IP logs by default. Their server code is not public, so this cannot be checked. Based on their public app code and official pages, 30 December 2026.

## What Midnight makes possible

Private providers protect what your mail says. Midnight lets NightMail also protect who is behind it: each address is created with a zero-knowledge proof that you are allowed to have it, and the chain never learns which addresses belong together.

- **Paying with no account behind it.** A plan can be paid with a Midnight shielded token that hides which wallet paid.
- **Sending without saying who you are.** An anonymous stamp proves that the sender has a plan and sends left today, so the server can stop abuse without learning who it was.
- **Keys you can check.** Midnight holds the signing key of each address and a fingerprint of its encryption key, and the app checks every key against them.

## Project status

### Working today

- **Profile:** create it with 24 words or a passkey, and restore it on another computer.
- **Plans:** free (1 mailbox and 2 aliases) or Night Plus (5 mailboxes and 20 aliases). A plan expires, and you renew it about once a month.
- **Addresses:** mailboxes with a name you choose, and random aliases.
- **Mail between NightMail addresses:** end-to-end encrypted, with a badge when the sender is verified.
- **Mail from outside:** received and marked as external and not end-to-end encrypted.
- **Conversations without names:** private boxes that carry no name, and anonymous send stamps.
- **Built-in Tor:** on by default, with nothing to set up.
- **Several devices:** they stay in step, and you can keep encrypted copies of your history.

More about each one in [Features in detail](DEVELOPMENT.md#features-in-detail).

### In progress

- **Preprod deployment:** the server, the payer and the app already run there. We are still measuring the real fees and times.

### Planned

- Stronger protection against timing correlation, so that addresses used or created close together cannot be grouped.
- Sending to outside addresses and with attachments, and saving the attachments you receive (today they are only listed).
- Deleting an abandoned address from the server (today it is only hidden in your app).
- A local prover that needs no Docker, and a redesign of aliases.
- Post-quantum signatures (the encryption of mail is already post-quantum).

## Get started

Try it on **preprod**, Midnight's public test network, or on a **local network** on your own computer, for development.

Coming from an earlier version: addresses created before 0.5.0 can no longer send or receive (their mail can still be read), and the app and the server must both be 0.6.0.

### Preprod: portable kit for Windows

You need 64-bit Windows, Docker Desktop (for the local proof server) and Microsoft Edge WebView2.

1. Download `NightMail-<version>-preprod.zip` from [Releases](https://github.com/Leyenda95/nightmail/releases) and [check it](#check-a-download).
2. Unzip the whole folder and open `Iniciar NightMail.cmd`. It checks what is missing (its messages are in Spanish), starts the proof server on your computer and opens the app. The first time it downloads about 130 MB.
3. Create a profile and follow the [first steps](#first-steps-in-the-app). The app reaches our test server through Tor.

**It is a test server: it may be stopped or wiped at any time.** You need no NIGHT and no DUST.

### Local network: Windows

You need Git, Node.js 24.12.0 or later (tested on Node 24 and Node 26) and Docker Desktop (running, or it is started for you).

```powershell
git clone https://github.com/Leyenda95/nightmail.git
cd nightmail
npm run demo:windows
```

It tells you if something is missing, starts the network and the backend in Docker and opens the app. The first run takes several minutes; run it again any time. To stop it, run `docker compose -f infra/backend/docker-compose.yml stop` and then `docker compose -f infra/devnet/docker-compose.yml stop`. To reset the demo, build the app yourself or use WSL for the backend, see [more options](DEVELOPMENT.md#windows-demo-more-options).

### Local network: Linux or WSL

You need Git, Node.js 24.12.0 or later and Docker.

```bash
git clone https://github.com/Leyenda95/nightmail.git
cd nightmail
npm run demo
```

It works the same way. To stop it, run `bash tools/dev/down.sh`.

### First steps in the app

1. **Create a profile.** Click **Create a new profile**, choose **Mnemonic**, pick a name and a password, and write the 24 words down on paper. On Windows you can choose **Passkey** instead (iPhone, iPad, Android or a security key). The passkey domain is a test one: if it changes, those passkeys stop working, so keep the 24 words too (**Settings**).
2. **Get the free plan.** In **Plan & wallet**, click **Request the free plan**.
3. **Create an address.** In **Addresses**, choose a **Mailbox name** and click **Create mailbox**, or click **Create alias**. The proof is made on your computer, so it may take a while.
4. **Send a message.** Create a second address, click **New message**, write to it and click **Send**. It arrives marked **End-to-end encrypted · sender verified**.

<img src="assets/screenshots/reader-verified.png" alt="A received message marked End-to-end encrypted, sender verified" width="640">

### Check a download

Each release has a `SHA256SUMS.txt` with the SHA-256 of every file (the portable kit has its own inside). Put it in the same folder as your download and compare. The hashes must match; capitals do not matter.

```powershell
Get-FileHash .\nightmail-desktop-windows-x64.exe -Algorithm SHA256
Get-Content .\SHA256SUMS.txt
```

On Linux or WSL, `sha256sum -c --ignore-missing SHA256SUMS.txt` must print `OK`.

## Limitations

- **NightMail is alpha software. Do not use it for important mail.** See [SECURITY.md](SECURITY.md).
- For now, you can only send to NightMail addresses, and without attachments.
- It runs on the local network and preprod. Mainnet is not available yet. There is no installer yet (the portable kit is a ZIP you unzip), and the builds are not signed for Windows. The app the demo downloads is a debug build; the portable kit carries an optimized one.
- The NightMail token, NIGHT and DUST are test currencies here, with no real value. The card payment is simulated, and no CAPTCHA is shown yet.

## How it works

The desktop app keeps your keys, encrypts and decrypts your mail, and builds the zero-knowledge proofs on your computer. The mail server stores encrypted mail and forwards the app's transactions to Midnight, where a separate process, the payer, covers the network fees. The contract on Midnight keeps the registry of plans and addresses.

More detail: [components and diagram](DEVELOPMENT.md#components), [how a plan is obtained](DEVELOPMENT.md#how-a-plan-is-obtained), [how an address is created](DEVELOPMENT.md#how-an-address-is-created), [how mail travels](DEVELOPMENT.md#mail-between-nightmail-addresses) and the [glossary](DEVELOPMENT.md#glossary).

## Project resources

- [DEVELOPMENT.md](DEVELOPMENT.md): repository layout, tests, manual setup and configuration.
- [SECURITY.md](SECURITY.md): what the server sees, and how to report a vulnerability privately.
- [Protocol spec](packages/test-vectors/crypto/README.md), with test vectors.
- [Report a bug](https://github.com/Leyenda95/nightmail/issues/new/choose) through Issues, with the bug report template. Security problems go to the Security tab, never to a public issue.
