# Code from another project

From `webauthn-authenticator-rs` 0.6.3 (<https://github.com/kanidm/webauthn-rs>, commit
`cbceffac3226bef1099fb9b1b0862677c99c30b2`), under the MPL-2.0 (`LICENSE-MPL-2.0.md`). The three files below stay under
the MPL-2.0, and their source, with these changes, is in `apps/desktop/src-tauri/src/passkey/cable/` of
<https://github.com/Leyenda95/nightmail>.

| File | Original | Changes |
|---|---|---|
| `base10.rs` | `src/cable/base10.rs` | The decoder is only built for tests and no longer uses `unsafe` |
| `advert.rs` | `src/cable/discovery.rs`, `src/crypto.rs`, and `get_domain` of `src/cable/tunnel.rs` | One-block AES-CBC with a zero IV written as one-block AES; the HMAC is compared in constant time; no pairing |
| `noise.rs` | `src/cable/noise.rs` | Only the QR handshake (KNpsk0) from the computer's side; only the current message format; a short or malformed message is an error, never a panic; the 24-bit message counter limit |

In all of them: the RustCrypto crates the app already uses instead of `crypto-glue`, keys in `Zeroizing`, comments
rewritten, and no `tracing` (the original traces decrypted messages).
