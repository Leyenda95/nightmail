// stamp-verifier <deploy.json>: a long-lived child of the mail server (apps/server/src/stamp/verifier.ts).
//
// Loads the fixed SendStamp deployment, which must be the one pinned in the binary, checks itself (a real stamp
// verifies, a tampered one does not) and only then writes
// `{"ready":true,"address":"<64 hex>","state":"<sha256 of the ledger state>"}`; on any failure it exits with status 1
// and never says ready. Then it answers one JSON line on stdout per JSON line on stdin, in order:
//   request   {"id":<n>,"op":"inspect"|"verify","tx":"<base64url, no padding, of the stamp>"}
//   answer    {"id":<n>,"ok":true,"ctx":"<64 hex>","root":"<64 hex>","day":<n>,"nul":"<64 hex>","period":<n>,
//              "eph":"<64 hex>","server":"<64 hex>"}
//             {"id":<n>,"ok":false,"reason":"size"|"encoding"|"deserialize"|"shape"|"transcript"|"ttl"|"proof"|"panic"|"request"}
// `inspect` runs every check but the proof (cheap: the caller filters on day, root and nullifier first); `verify`
// runs them all. A line longer than MAX_LINE_BYTES is answered `request` (id 0) and skipped. Exits when stdin closes.
use std::io::{self, BufRead, Read, Write};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use stamp_verifier::{MAX_STAMP_BYTES, PINNED_ADDRESS, PINNED_STATE_SHA256, Refusal, Verifier};

const MAX_LINE_BYTES: usize = 2 * MAX_STAMP_BYTES;

#[derive(serde::Deserialize)]
struct Request {
    id: u64,
    op: String,
    tx: String,
}

fn answer(verifier: &Verifier, line: &[u8]) -> serde_json::Value {
    let Ok(request) = serde_json::from_slice::<Request>(line) else {
        return serde_json::json!({ "id": 0, "ok": false, "reason": "request" });
    };
    let id = request.id;
    let refused = |reason: &str| serde_json::json!({ "id": id, "ok": false, "reason": reason });
    if request.tx.len() > MAX_STAMP_BYTES.div_ceil(3) * 4 {
        return refused(Refusal::Size.code());
    }
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(request.tx.as_bytes()) else { return refused("encoding") };
    let check = match request.op.as_str() {
        "inspect" => Verifier::inspect,
        "verify" => Verifier::verify,
        _ => return refused("request"),
    };
    // A stamp that makes the ledger crates panic is refused, and the process goes on serving the others.
    let Ok(result) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| check(verifier, &bytes))) else {
        return refused("panic");
    };
    match result {
        Ok(public) => serde_json::json!({
            "id": id, "ok": true, "ctx": public.ctx, "root": public.root, "day": public.day, "nul": public.nul,
            "period": public.period, "eph": public.eph, "server": public.server,
        }),
        Err(refusal) => refused(refusal.code()),
    }
}

fn main() {
    let Some(file) = std::env::args().nth(1) else {
        eprintln!("usage: stamp-verifier <deploy.json>");
        std::process::exit(2);
    };
    let loaded = std::fs::read_to_string(&file)
        .map_err(|e| format!("{file}: {e}"))
        .and_then(|json| Verifier::from_deploy_json(&json))
        .and_then(|verifier| verifier.self_test().map(|()| verifier));
    let verifier = match loaded {
        Ok(verifier) => verifier,
        Err(error) => {
            eprintln!("stamp-verifier: {error}");
            std::process::exit(1);
        }
    };
    // Panics are answered (`panic`), not printed: stderr goes to the server's log.
    std::panic::set_hook(Box::new(|_| {}));
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let write = |out: &mut io::StdoutLock, value: serde_json::Value| -> io::Result<()> {
        writeln!(out, "{value}")?;
        out.flush()
    };
    if write(&mut out, serde_json::json!({ "ready": true, "address": PINNED_ADDRESS, "state": PINNED_STATE_SHA256 })).is_err() {
        return;
    }
    let stdin = io::stdin();
    let mut input = stdin.lock();
    let mut line = Vec::with_capacity(MAX_LINE_BYTES);
    loop {
        line.clear();
        let read = match (&mut input).take(MAX_LINE_BYTES as u64 + 1).read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => return,
            Ok(n) => n,
        };
        let reply = if line.last() != Some(&b'\n') && read > MAX_LINE_BYTES {
            // Too long: skip the rest of the line without keeping it.
            loop {
                let Ok(buf) = input.fill_buf() else { return };
                if buf.is_empty() {
                    return;
                }
                match buf.iter().position(|&b| b == b'\n') {
                    Some(at) => {
                        input.consume(at + 1);
                        break;
                    }
                    None => {
                        let n = buf.len();
                        input.consume(n);
                    }
                }
            }
            serde_json::json!({ "id": 0, "ok": false, "reason": "request" })
        } else {
            answer(&verifier, line.strip_suffix(b"\n").unwrap_or(&line))
        };
        if write(&mut out, reply).is_err() {
            return;
        }
    }
}
