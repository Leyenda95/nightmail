use super::*;
use serde_json::json;

fn vectors() -> Value {
    let path = format!("{}/../../../packages/test-vectors/pow/pow-v1.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn bytes<const N: usize>(value: &Value) -> [u8; N] {
    hex::decode(value.as_str().unwrap()).unwrap().try_into().unwrap()
}

#[test]
fn the_shared_vectors_pass_and_fail_as_written() {
    let v = vectors();
    assert_eq!(hex::decode(v["domain"].as_str().unwrap()).unwrap(), DOMAIN);
    for case in v["valid"].as_array().unwrap() {
        let effort = u32::try_from(case["effort"].as_u64().unwrap()).unwrap();
        let (seed, nonce) = (bytes::<32>(&case["seed"]), bytes::<16>(&case["nonce"]));
        assert_eq!(hex::encode(challenge_bytes(&seed, &nonce, effort)), case["challenge"], "{}", case["name"]);
        assert!(verify(&seed, &nonce, effort, &bytes::<16>(&case["solution"])), "{}", case["name"]);
    }
    for case in v["invalid"].as_array().unwrap() {
        let solution = hex::decode(case["solution"].as_str().unwrap()).unwrap();
        let Ok(solution) = <[u8; 16]>::try_from(solution) else { continue }; // a short one cannot even be built
        let effort = u32::try_from(case["effort"].as_u64().unwrap()).unwrap();
        let ok = verify(&bytes::<32>(&case["seed"]), &bytes::<16>(&case["nonce"]), effort, &solution);
        assert!(!ok, "{}", case["name"]);
    }
}

#[test]
fn parsing_takes_only_challenges_we_can_do() {
    let seed = "ab".repeat(32);
    let ok = json!({ "v": 1, "seed": seed, "effort": 64, "ttlS": 600 });
    assert_eq!(Challenge::parse(&ok).unwrap().effort(), 64);
    for bad in [
        json!({ "v": 2, "seed": seed, "effort": 64, "ttlS": 600 }),
        json!({ "v": 1, "seed": "AB".repeat(32), "effort": 64, "ttlS": 600 }),
        json!({ "v": 1, "seed": "ab".repeat(31), "effort": 64, "ttlS": 600 }),
        json!({ "v": 1, "seed": seed, "effort": 0, "ttlS": 600 }),
        json!({ "v": 1, "seed": seed, "effort": 1u64 << 32, "ttlS": 600 }),
        json!({ "v": 1, "seed": seed, "effort": 64 }),
        json!(null),
    ] {
        assert!(Challenge::parse(&bad).is_none(), "{bad}");
    }
    let required = json!({ "error": "pow_required", "pow": ok }).to_string();
    assert!(Challenge::from_required(required.as_bytes()).is_some());
    assert!(Challenge::from_required(br#"{"error":"busy","pow":{}}"#).is_none());
    assert!(matches!(Challenge::from_query(br#"{"pow":null}"#), Ok(None)));
    assert!(matches!(Challenge::from_query(json!({ "pow": ok }).to_string().as_bytes()), Ok(Some(_))));
    assert!(Challenge::from_query(b"{}").is_err(), "no pow field: not this API");
    assert!(Challenge::from_query(b"not json").is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_solved_challenge_verifies_and_the_header_has_the_spec_shape() {
    let seed = "07".repeat(32);
    let challenge = Challenge::parse(&json!({ "v": 1, "seed": seed, "effort": 8, "ttlS": 600 })).unwrap();
    let header = solve(challenge, Instant::now() + Duration::from_secs(60)).await.unwrap();
    let parts: Vec<&str> = header.as_str().split('.').collect();
    assert_eq!(parts.len(), 5);
    assert_eq!((parts[0], parts[1], parts[2]), ("v1", seed.as_str(), "8"));
    let nonce: [u8; 16] = hex::decode(parts[3]).unwrap().try_into().unwrap();
    let solution: [u8; 16] = hex::decode(parts[4]).unwrap().try_into().unwrap();
    assert!(verify(&hex::decode(&seed).unwrap().try_into().unwrap(), &nonce, 8, &solution));
    assert_eq!(format!("{header:?}"), "PowHeader(…)", "Debug never shows the seed");
}

#[tokio::test(flavor = "multi_thread")]
async fn no_time_no_work_and_a_budget_of_two_challenges() {
    let ask = |effort: u32, ttl: u64| {
        Challenge::parse(&json!({ "v": 1, "seed": "09".repeat(32), "effort": effort, "ttlS": ttl })).unwrap()
    };
    // Expires within the margin: nothing is even tried.
    let started = Instant::now();
    assert!(solve(ask(1, 5), Instant::now() + Duration::from_secs(60)).await.is_none());
    // The most effort with a very short time: gives up at the deadline.
    assert!(solve(ask(MAX_EFFORT, 600), Instant::now() + Duration::from_millis(300)).await.is_none());
    assert!(started.elapsed() < Duration::from_secs(5));

    let mut budget = PowBudget::default();
    assert!(budget.pay(ask(1, 600)).await.is_some());
    assert!(budget.pay(ask(1, 600)).await.is_some());
    assert!(budget.pay(ask(1, 600)).await.is_none(), "a third challenge in one operation");
    let mut fresh = PowBudget::default();
    assert!(fresh.pay(ask(MAX_EFFORT + 1, 600)).await.is_none(), "more than the app does: busy");
    let mut late = PowBudget { challenges_left: 2, until: Instant::now(), notice: true };
    assert!(late.pay(ask(1, 600)).await.is_none(), "no time left");
}

#[tokio::test(flavor = "multi_thread")]
async fn dropping_the_future_stops_the_threads() {
    let challenge =
        Challenge::parse(&json!({ "v": 1, "seed": "0a".repeat(32), "effort": MAX_EFFORT, "ttlS": 600 })).unwrap();
    let solving = tokio::spawn(solve(challenge, Instant::now() + Duration::from_secs(300)));
    tokio::time::sleep(Duration::from_millis(100)).await;
    solving.abort();
    let _ = solving.await;
    // The blocking threads see the flag within one attempt (a few ms compiled): the runtime can shut down at once.
    tokio::time::sleep(Duration::from_millis(200)).await;
}

#[test]
fn the_nonce_counts_up_little_endian() {
    let mut nonce = [0xff; 16];
    nonce[2] = 7;
    next_nonce(&mut nonce);
    assert_eq!(&nonce[..3], &[0, 0, 8]);
}

#[test]
fn logs_name_a_level_never_the_number() {
    assert_eq!((level(64).as_str(), level(65_536).as_str()), ("1", "6"));
    assert_eq!(level(0x1234_5678), "other", "a value the server picked as a mark");
}

#[tokio::test(flavor = "multi_thread")]
async fn one_solve_at_a_time_and_a_wait_counts_against_the_time() {
    let ask = |effort: u32| {
        Challenge::parse(&json!({ "v": 1, "seed": "0b".repeat(32), "effort": effort, "ttlS": 600 })).unwrap()
    };
    let long = tokio::spawn(solve(ask(MAX_EFFORT), Instant::now() + Duration::from_secs(2)));
    tokio::time::sleep(Duration::from_millis(50)).await;
    let started = Instant::now();
    assert!(solve(ask(1), Instant::now() + Duration::from_millis(200)).await.is_none(), "waited, out of time");
    assert!(started.elapsed() < Duration::from_secs(1));
    long.abort();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_long_solve_is_told_once_and_its_end_too() {
    let told = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&told);
    on_slow_solve(move |solving| seen.lock().unwrap().push(solving));
    // Other tests solve meanwhile, one at a time: this solve may wait for its turn, and the notice is a timer that a
    // loaded machine runs late. So it has time to spare, and is cut (dropped, as the app drops one) once told. The
    // search is luck: a solve that ends before the notice is told nothing, and another seed is tried.
    for _ in 0..10 {
        let seed = hex::encode(random_bytes::<32>());
        let challenge = Challenge::parse(&json!({ "v": 1, "seed": seed, "effort": MAX_EFFORT, "ttlS": 600 })).unwrap();
        let solving = solve(challenge, Instant::now() + SLOW_SOLVE + Duration::from_secs(20));
        let was_told = async {
            while !told.lock().unwrap().contains(&true) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            _ = solving => {}
            () = was_told => break,
        }
    }
    // Another test's solve that took the turn meanwhile tells its end before the next can begin.
    while super::solving() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let told = told.lock().unwrap().clone();
    // Whatever other tests add alternates too, starting with «solving».
    assert!(!told.is_empty(), "a solve longer than SLOW_SOLVE is told");
    assert!(told.iter().enumerate().all(|(i, solving)| *solving == (i % 2 == 0)), "{told:?}");
    assert_eq!(told.last(), Some(&false), "and its end");
}

/// Measures how long the app takes per level on this computer. Not part of the suite:
/// `cargo test --release --lib pow::tests::measure_levels -- --ignored --nocapture` (or without --release for the dev
/// build). Prints, per level, the mean, median and slowest of `samples` solves; the mean grows with the effort, and
/// any one solve can take several times it (the search is luck).
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement, minutes long"]
async fn measure_levels() {
    let samples: usize = std::env::var("POW_SAMPLES").ok().and_then(|s| s.parse().ok()).unwrap_or(8);
    let top: usize = std::env::var("POW_TOP_LEVEL").ok().and_then(|s| s.parse().ok()).unwrap_or(5);
    println!("threads: {}", threads());
    for (level, &effort) in LEVEL_EFFORTS.iter().enumerate().skip(1).take(top) {
        let mut ms: Vec<u128> = Vec::new();
        for _ in 0..samples {
            let seed = hex::encode(random_bytes::<32>());
            let challenge = Challenge::parse(&json!({ "v": 1, "seed": seed, "effort": effort, "ttlS": 3600 })).unwrap();
            let started = Instant::now();
            assert!(solve(challenge, Instant::now() + Duration::from_secs(3000)).await.is_some());
            ms.push(started.elapsed().as_millis());
        }
        ms.sort_unstable();
        let mean = ms.iter().sum::<u128>() / ms.len() as u128;
        println!("level {level} (effort {effort}): mean {mean} ms, median {} ms, slowest {} ms", ms[ms.len() / 2], ms[ms.len() - 1]);
    }
}
