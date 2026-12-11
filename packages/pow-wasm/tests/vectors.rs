//! The proof-of-work vectors (packages/test-vectors/pow/pow-v1.json, written with this crate compiled to wasm) checked
//! with the same crate compiled natively and an independent SHA-256: the wasm build and the native one agree, which
//! is what the app (native) and the server (wasm) need.

use sha2::{Digest, Sha256};

fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

fn vectors() -> serde_json::Value {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../test-vectors/pow/pow-v1.json");
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn verify(domain: &[u8], seed: &[u8], nonce: &[u8], effort: u64, solution: &[u8]) -> bool {
    let Ok(effort) = u32::try_from(effort) else { return false };
    if effort == 0 || seed.len() != 32 || nonce.len() != 16 || solution.len() != 16 {
        return false;
    }
    let challenge = [domain, seed, nonce, &effort.to_be_bytes()].concat();
    let hash = Sha256::new().chain_update(&challenge).chain_update(solution).finalize();
    let value = u32::from_be_bytes(hash[..4].try_into().unwrap());
    let solution: [u8; 16] = solution.try_into().unwrap();
    u64::from(value) * u64::from(effort) <= u64::from(u32::MAX) && equix::verify_bytes(&challenge, &solution).is_ok()
}

#[test]
fn native_equix_agrees_with_the_vectors() {
    let v = vectors();
    let domain = hex(v["domain"].as_str().unwrap());
    assert_eq!(domain, b"NightMail pow v1");
    let field = |c: &serde_json::Value, k: &str| hex(c[k].as_str().unwrap());
    for c in v["valid"].as_array().unwrap() {
        let (seed, nonce, sol) = (field(c, "seed"), field(c, "nonce"), field(c, "solution"));
        let effort = c["effort"].as_u64().unwrap();
        let challenge = [&domain[..], &seed, &nonce, &u32::try_from(effort).unwrap().to_be_bytes()].concat();
        assert_eq!(challenge, field(c, "challenge"), "{}", c["name"]);
        assert!(verify(&domain, &seed, &nonce, effort, &sol), "{}", c["name"]);
    }
    for c in v["invalid"].as_array().unwrap() {
        let effort = c["effort"].as_u64().unwrap();
        assert!(!verify(&domain, &field(c, "seed"), &field(c, "nonce"), effort, &field(c, "solution")), "{}", c["name"]);
    }
    for c in v["equix"].as_array().unwrap() {
        let found: Vec<String> = equix::solve(&field(c, "challenge"))
            .unwrap()
            .iter()
            .map(|s| s.to_bytes().iter().map(|b| format!("{b:02x}")).collect())
            .collect();
        let expected: Vec<&str> = c["solutions"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect();
        assert_eq!(found, expected, "challenge {}", c["challenge"]);
    }
}

#[test]
fn the_exported_functions_work_natively() {
    let challenge = b"abc";
    // SAFETY: tests in this file do not call the exports concurrently except here, and this test is the only user.
    unsafe {
        std::ptr::copy_nonoverlapping(challenge.as_ptr(), nightmail_pow_wasm::challenge_ptr(), challenge.len());
    }
    assert_eq!(nightmail_pow_wasm::solve(3), 2);
    assert_eq!(nightmail_pow_wasm::verify(3), 1);
    unsafe { *nightmail_pow_wasm::solutions_ptr() ^= 1 };
    assert_eq!(nightmail_pow_wasm::verify(3), 0);
    assert_eq!(nightmail_pow_wasm::verify(257), 0);
    assert_eq!(nightmail_pow_wasm::solve(257), u32::MAX);
}
