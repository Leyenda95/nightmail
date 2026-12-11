// Stamps of tests/fixtures (make-fixtures.ts: proved on a local proof server for bonos of the registry simulator)
// against the fixed SendStamp deployment.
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
