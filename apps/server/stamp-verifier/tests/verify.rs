// Stamps of tests/fixtures (make-fixtures.ts: proved for bonos of the registry simulator) against the fixed
// SendStamp deployment.
use std::sync::OnceLock;

use stamp_verifier::{MAX_STAMP_BYTES, Refusal, StampPublic, Verifier};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/");
const DEPLOY: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../packages/midnight/stamp/deploy.json");

fn verifier() -> &'static Verifier {
    static VERIFIER: OnceLock<Verifier> = OnceLock::new();
    VERIFIER.get_or_init(|| Verifier::from_deploy_json(&std::fs::read_to_string(DEPLOY).unwrap()).unwrap())
}

fn stamp(name: &str) -> Vec<u8> {
    std::fs::read(format!("{FIXTURES}{name}")).unwrap()
}

fn expected(name: &str) -> StampPublic {
    let all: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(format!("{FIXTURES}fixtures.json")).unwrap()).unwrap();
    let e = &all["stamps"][name];
    StampPublic {
        ctx: e["ctx"].as_str().unwrap().into(),
        root: e["root"].as_str().unwrap().into(),
        day: e["day"].as_u64().unwrap() as u32,
        nul: e["nul"].as_str().unwrap().into(),
        period: e["period"].as_u64().unwrap() as u32,
        eph: e["eph"].as_str().unwrap().into(),
        server: e["server"].as_str().unwrap().into(),
    }
}

fn flip(bytes: &[u8], at: usize) -> Vec<u8> {
    let mut out = bytes.to_vec();
    out[at] ^= 1;
    out
}

fn find(haystack: &[u8], needle: &[u8]) -> usize {
    haystack.windows(needle.len()).position(|w| w == needle).expect("bytes in the stamp")
}

#[test]
fn valid_stamps_are_accepted_with_their_public_values() {
    for name in ["valid-0.bin", "valid-1.bin"] {
        let bytes = stamp(name);
        assert_eq!(verifier().verify(&bytes), Ok(expected(name)), "{name}");
        assert_eq!(verifier().inspect(&bytes), Ok(expected(name)), "{name}");
    }
    assert_ne!(expected("valid-0.bin").nul, expected("valid-1.bin").nul);
}

#[test]
fn a_changed_proof_byte_is_refused() {
    let bytes = stamp("valid-0.bin");
    for at in [1000, 2000, 4000] {
        let forged = flip(&bytes, at);
        assert_eq!(verifier().verify(&forged), Err(Refusal::Proof), "byte {at}");
    }
}

#[test]
fn a_changed_nullifier_in_the_transcript_is_refused() {
    let bytes = stamp("valid-0.bin");
    let nul = hex::decode(expected("valid-0.bin").nul).unwrap();
    let forged = flip(&bytes, find(&bytes, &nul) + 5);
    // The shape is fine and carries another nullifier; only the proof tells.
    let inspected = verifier().inspect(&forged).unwrap();
    assert_ne!(inspected.nul, expected("valid-0.bin").nul);
    assert_eq!(verifier().verify(&forged), Err(Refusal::Proof));
}

#[test]
fn a_changed_root_or_ctx_is_refused() {
    let bytes = stamp("valid-1.bin");
    let ctx = hex::decode(expected("valid-1.bin").ctx).unwrap();
    assert_eq!(verifier().verify(&flip(&bytes, find(&bytes, &ctx) + 3)), Err(Refusal::Proof));
    let mut root = hex::decode(expected("valid-1.bin").root).unwrap();
    root.reverse(); // little endian in the transcript
    assert_eq!(verifier().verify(&flip(&bytes, find(&bytes, &root[..31]) + 7)), Err(Refusal::Proof));
}

#[test]
fn another_address_is_refused() {
    // Proved on another local deployment of the same contract (same verifier key).
    assert_eq!(verifier().inspect(&stamp("other-address.bin")), Err(Refusal::Shape));
    assert_eq!(verifier().verify(&stamp("other-address.bin")), Err(Refusal::Shape));
    // The fixed address written over another deployment's: the proof is bound to the address it was made for.
    let all: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(format!("{FIXTURES}fixtures.json")).unwrap()).unwrap();
    let fixed = hex::decode(all["address"].as_str().unwrap()).unwrap();
    let other = hex::decode(all["otherAddress"].as_str().unwrap()).unwrap();
    let moved = replace_all(&stamp("other-address.bin"), &other, &fixed);
    assert_eq!(verifier().verify(&moved), Err(Refusal::Proof));
    // And a valid stamp moved to another address no longer has the fixed one.
    assert_eq!(verifier().inspect(&replace_all(&stamp("valid-0.bin"), &fixed, &other)), Err(Refusal::Shape));
}

fn replace_all(bytes: &[u8], from: &[u8], to: &[u8]) -> Vec<u8> {
    let mut out = bytes.to_vec();
    let mut count = 0;
    let mut i = 0;
    while let Some(p) = out[i..].windows(from.len()).position(|w| w == from) {
        out[i + p..i + p + from.len()].copy_from_slice(to);
        i += p + from.len();
        count += 1;
    }
    assert!(count > 0, "address not found in the stamp");
    out
}

#[test]
fn a_ttl_other_than_the_end_of_the_day_is_refused() {
    // A valid proof whose TTL is one hour before the end of its day.
    assert_eq!(verifier().inspect(&stamp("wrong-ttl.bin")), Err(Refusal::Ttl));
    assert_eq!(verifier().verify(&stamp("wrong-ttl.bin")), Err(Refusal::Ttl));
}

#[test]
fn malformed_input_is_refused() {
    let bytes = stamp("valid-0.bin");
    assert_eq!(verifier().verify(&[]), Err(Refusal::Size));
    assert_eq!(verifier().verify(&vec![0u8; MAX_STAMP_BYTES + 1]), Err(Refusal::Size));
    assert_eq!(verifier().verify(&bytes[..bytes.len() - 1]), Err(Refusal::Deserialize));
    assert_eq!(verifier().verify(&[&bytes[..], &[0]].concat()), Err(Refusal::Deserialize));
    assert_eq!(verifier().verify(b"not a stamp at all"), Err(Refusal::Deserialize));
}

#[test]
fn a_changed_envelope_key_server_or_period_is_refused() {
    // The stamp is for one envelope, one server and one period: only the proof tells.
    let bytes = stamp("valid-0.bin");
    let want = expected("valid-0.bin");
    let eph = hex::decode(&want.eph).unwrap();
    let forged = flip(&bytes, find(&bytes, &eph) + 9);
    assert_ne!(verifier().inspect(&forged).unwrap().eph, want.eph);
    assert_eq!(verifier().verify(&forged), Err(Refusal::Proof));
    let server = hex::decode(&want.server).unwrap();
    let forged = flip(&bytes, find(&bytes, &server) + 9);
    assert_ne!(verifier().inspect(&forged).unwrap().server, want.server);
    assert_eq!(verifier().verify(&forged), Err(Refusal::Proof));
    // The period: every single-byte change that leaves a well-shaped stamp of another period.
    let mut changed = 0;
    for at in 0..bytes.len() {
        // Bit 1, not bit 0: period 1 with bit 0 cleared is a non-canonical zero, refused by its shape.
        let mut forged = bytes.clone();
        forged[at] ^= 2;
        if matches!(verifier().inspect(&forged), Ok(p) if p.period != want.period) {
            assert_eq!(verifier().verify(&forged), Err(Refusal::Proof), "byte {at}");
            changed += 1;
        }
    }
    assert!(changed > 0, "no byte of the stamp changes its period");
}

#[test]
fn the_envelope_keys_differ_per_stamp_and_the_server_is_the_same() {
    assert_ne!(expected("valid-0.bin").eph, expected("valid-1.bin").eph);
    assert_eq!(expected("valid-0.bin").server, expected("valid-1.bin").server);
}

#[test]
fn the_verifier_checks_itself_and_refuses_a_deployment_that_is_not_the_pinned_one() {
    verifier().self_test().unwrap();
    assert_eq!(std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/src/selftest.bin")).unwrap(), stamp("valid-0.bin"));
    let json = std::fs::read_to_string(DEPLOY).unwrap();
    let mut file: serde_json::Value = serde_json::from_str(&json).unwrap();
    // Another address: refused before anything is loaded.
    let pinned = file["address"].as_str().unwrap().to_string();
    file["address"] = serde_json::json!("00".repeat(32));
    assert!(Verifier::from_deploy_json(&file.to_string()).is_err_and(|e| e.contains("pinned")));
    // Another ledger state (so possibly another verifier key): refused by its hash.
    file["address"] = serde_json::json!(pinned);
    let state = file["ledgerState"].as_str().unwrap().to_string();
    let last = if state.ends_with('0') { "1" } else { "0" };
    file["ledgerState"] = serde_json::json!(format!("{}{last}", &state[..state.len() - 1]));
    assert!(Verifier::from_deploy_json(&file.to_string()).is_err_and(|e| e.contains("pinned")));
}
