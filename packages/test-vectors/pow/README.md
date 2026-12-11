# Proof of work, version 1

Format of the proof of work a NightMail server can ask before an expensive or limited request (plan request, relay,
mail delivery) when it is under heavy use. `pow-v1.json` has known answers: written by `npm run vectors:pow -w
packages/core-ts`, checked by `packages/core-ts` (Equi-X compiled to WebAssembly, the server's) and `packages/pow-wasm`
(the same Equi-X compiled natively, the app's).

## Calculation

- **Equi-X**: the proof of work of Tor, from the `equix` crate (0.8.2). A solution is 16 bytes: 8 items of 16 bits,
  little endian, in the canonical order Equi-X defines. A challenge has 0 to 8 solutions.
- **Challenge** (68 bytes): `"NightMail pow v1"` (16 ASCII bytes) ‖ `seed` (32) ‖ `nonce` (16) ‖ `effort` (u32 big
  endian). The domain makes a solution useless for anything but NightMail, Tor onion services included.
- **Valid** if Equi-X accepts the solution for the challenge **and**
  `u32BE(SHA-256(challenge ‖ solution)[0..4]) × effort ≤ 2^32 − 1`. On average a solution meets effort `E` once in `E`
  tries, and one Equi-X attempt gives about 2 solutions.
- `effort` is 1 to 2^32 − 1. The seed is chosen by the server and opaque to the app; the nonce by the app.

Checking costs one SHA-256 and, if that passes, one Equi-X verification (about 35 µs in Node, WebAssembly).

## The WebAssembly module

`packages/core-ts/wasm/equix.wasm` is built from `packages/pow-wasm` by `bash packages/pow-wasm/build.sh`:
pinned toolchain, `Cargo.lock`, local paths removed, so the same sources give the same bytes. CI rebuilds it and fails
if it differs (`build.sh --check`); its SHA-256 is also pinned in `packages/core-ts/test/pow.test.ts`. It has no
imports and exports `memory`, `challenge_ptr`, `solutions_ptr`, `verify(len)` and `solve(len)` (see its `src/lib.rs`).

## Protocol

The server asks for work only under heavy use (`apps/server/src/pow.ts`). Routes: `POST /v1/bono/free` and
`POST /v1/bono/fiat` (issuer), `POST /v1/relay` (relayer; a test-token mint can ask a higher effort than other
relays), `POST /v1/box/<addrKey>/deliver` (mail). Status queries, signed mailbox requests and `GET /v1/time` never ask.

- **Challenge**: `{"v":1,"seed":"<64 hex>","effort":<integer>,"ttlS":600}`. It comes in a `428` answer,
  `{"error":"pow_required","pow":{…}}`, or, for mail delivery, from `GET /v1/pow` on the mail server:
  `{"pow":null}` (nothing asked) or `{"pow":{…}}`. A server without that route answers 404: treat it as nothing asked.
- **Answer**: the same request again with the header
  `NightMail-PoW: v1.<seed hex>.<effort decimal>.<nonce 32 hex>.<solution 32 hex>` (lower-case hex, the effort as
  given, no leading zeros).
- The seed is valid for `ttlS` seconds from when it was given, by the server's clock, and pays for **one** admitted
  request. The effort that counts is the one asked **now**: if it went up meanwhile, the server answers `428` with a
  new challenge. Anything wrong (expired, used, another service's, too little effort, a bad solution) gets the same
  `428` with a new challenge, without saying which.
- If the request is refused for a reason that is not the client's (busy, a full byte budget), the seed is given back
  and the same header can be sent again.
- Privacy: a challenge goes back only on the Tor path it came from, within the same operation, and is never stored or
  reused; for a delivery, `GET /v1/pow` and the `POST` go on the same path.
