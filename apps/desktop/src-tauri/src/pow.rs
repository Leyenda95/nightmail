//! The proof of work a NightMail server can ask under heavy use, solved here.
//!
//! The server answers `428` with a challenge (or, before a delivery, `GET /v1/pow` gives it); the app solves it and
//! repeats the same request with the [`POW_HEADER`] header. Spec: `packages/test-vectors/pow/README.md`.
//!
//! ```text
//! challenge = "NightMail pow v1" (16) ‖ seed (32) ‖ nonce (16) ‖ effort (u32 BE)      68 bytes
//! valid if Equi-X accepts the 16-byte solution and u32BE(SHA-256(challenge ‖ solution)[0..4]) × effort ≤ 2^32 − 1
//! header: v1.<seed hex>.<effort>.<nonce hex>.<solution hex>
//! ```
//!
//! Privacy: a challenge is only ever paid back on the Tor path it came from, within the same operation, and never kept
//! (the callers hold it in a local only; [`Challenge`] is neither `Clone` nor stored). Otherwise a server could give a
//! seed on one path and recognise it on another. The header carries only the server's seed, a random nonce and the
//! solution: nothing about the user, the mailbox or the computer.
//!
//! Solving runs on threads of its own (half the cores, 1 to 4), each from a random nonce, and stops as soon as one
//! finds a solution, the time is up, or the future is dropped (the profile locks). One solve at a time in the app; one
//! that takes longer than [`SLOW_SOLVE`] is told to the UI ([`on_slow_solve`]), and its end too.

use std::fmt;
use std::sync::{Arc, Mutex, RwLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::crypto::random_bytes;

/// The request header with the solution.
pub const POW_HEADER: &str = "NightMail-PoW";
/// The 16 bytes at the start of every challenge.
pub const DOMAIN: &[u8; 16] = b"NightMail pow v1";
/// The most effort the app does for anyone: a server asking more (hours of work) is refused, as busy.
pub const MAX_EFFORT: u32 = 65_536;
/// Most challenges solved for one operation (the first, and one more if the level went up meanwhile).
pub const MAX_CHALLENGES: u8 = 2;
/// Most time spent solving for one operation: below the 10 minutes of margin of a proved transaction's ttl.
pub const SOLVE_BUDGET: Duration = Duration::from_secs(8 * 60);
/// Solving stops this long before the challenge expires (by the server's clock, told as a relative ttl).
pub const TTL_MARGIN: Duration = Duration::from_secs(10);
/// Wait the callers report when the work could not be done (budget spent, effort too high): «the server is busy».
pub const BUSY_RETRY_S: u64 = 60;

const SEED_LEN: usize = 32;
const NONCE_LEN: usize = 16;
const SOLUTION_LEN: usize = 16;
const CHALLENGE_LEN: usize = DOMAIN.len() + SEED_LEN + NONCE_LEN + 4;

/// A challenge as the server sends it: `{"v":1,"seed":"<64 hex>","effort":n,"ttlS":n}`.
pub struct Challenge {
    seed: [u8; SEED_LEN],
    effort: u32,
    /// How long it stays valid, from when it arrived.
    expires: Instant,
}

impl Challenge {
    /// The challenge in `value` (the `pow` object), received now; `None` if it is not one: another version, a malformed
    /// seed or an effort of 0. Too much effort is a challenge all the same: [`PowBudget::pay`] refuses it (busy).
    pub fn parse(value: &Value) -> Option<Self> {
        if value["v"].as_u64() != Some(1) {
            return None;
        }
        let seed_hex = value["seed"].as_str()?;
        if seed_hex.len() != SEED_LEN * 2 || !seed_hex.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        let seed: [u8; SEED_LEN] = hex::decode(seed_hex).ok()?.try_into().ok()?;
        let effort = u32::try_from(value["effort"].as_u64()?).ok().filter(|&e| e >= 1)?;
        let ttl = Duration::from_secs(value["ttlS"].as_u64()?.min(3600));
        let expires = Instant::now().checked_add(ttl)?;
        Some(Self { seed, effort, expires })
    }

    /// The challenge of a `428` body (`{"error":"pow_required","pow":{…}}`).
    pub fn from_required(body: &[u8]) -> Option<Self> {
        let value: Value = serde_json::from_slice(body).ok()?;
        if value["error"] != "pow_required" {
            return None;
        }
        Self::parse(&value["pow"])
    }

    /// The challenge of a `GET /v1/pow` body: `Ok(None)` for `{"pow":null}` (nothing asked), `Err` for anything else.
    pub fn from_query(body: &[u8]) -> Result<Option<Self>, ()> {
        let value: Value = serde_json::from_slice(body).map_err(|_| ())?;
        match &value["pow"] {
            Value::Null if value.get("pow").is_some() => Ok(None),
            pow => Self::parse(pow).map(Some).ok_or(()),
        }
    }

    /// The effort asked: to compare with the one asked a moment ago (`mail::client::AskedWork`), never for a log.
    pub fn effort(&self) -> u32 {
        self.effort
    }

    /// How the logs name its effort ([`level`]): never the number itself.
    pub fn level(&self) -> String {
        level(self.effort)
    }
}

/// The value of the [`POW_HEADER`] header. Only made by solving: a caller cannot put anything else in it.
pub struct PowHeader(String);

impl PowHeader {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The seed in it ties requests together: never shown whole.
impl fmt::Debug for PowHeader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PowHeader(…)")
    }
}

/// The 68-byte challenge for a seed, a nonce and an effort.
pub fn challenge_bytes(seed: &[u8; SEED_LEN], nonce: &[u8; NONCE_LEN], effort: u32) -> [u8; CHALLENGE_LEN] {
    let mut out = [0u8; CHALLENGE_LEN];
    out[..16].copy_from_slice(DOMAIN);
    out[16..48].copy_from_slice(seed);
    out[48..64].copy_from_slice(nonce);
    out[64..].copy_from_slice(&effort.to_be_bytes());
    out
}

/// The effort rule alone.
pub fn meets_effort(challenge: &[u8], solution: &[u8; SOLUTION_LEN], effort: u32) -> bool {
    let hash = Sha256::new().chain_update(challenge).chain_update(solution).finalize();
    let value = u32::from_be_bytes([hash[0], hash[1], hash[2], hash[3]]);
    u64::from(value) * u64::from(effort) <= u64::from(u32::MAX)
}

/// Whether a solution is valid (the server's check; the tests use it).
#[cfg(test)]
pub fn verify(seed: &[u8; SEED_LEN], nonce: &[u8; NONCE_LEN], effort: u32, solution: &[u8; SOLUTION_LEN]) -> bool {
    if effort == 0 {
        return false;
    }
    let challenge = challenge_bytes(seed, nonce, effort);
    meets_effort(&challenge, solution, effort) && equix::verify_bytes(&challenge, solution).is_ok()
}

/// Whether a [`POW_HEADER`] value pays a challenge of this seed at this effort (what a test server checks).
#[cfg(test)]
pub fn header_pays(header: &str, seed_hex: &str, effort: u32) -> bool {
    let parts: Vec<&str> = header.split('.').collect();
    let [version, seed, declared, nonce, solution] = parts[..] else { return false };
    let decode = |text: &str| hex::decode(text).ok();
    let (Some(nonce), Some(solution), Some(seed_bytes)) = (decode(nonce), decode(solution), decode(seed)) else {
        return false;
    };
    let (Ok(nonce), Ok(solution), Ok(seed_bytes)) =
        (<[u8; 16]>::try_from(nonce), <[u8; 16]>::try_from(solution), <[u8; 32]>::try_from(seed_bytes))
    else {
        return false;
    };
    version == "v1"
        && seed == seed_hex
        && declared.parse::<u32>().is_ok_and(|d| d >= effort)
        && verify(&seed_bytes, &nonce, declared.parse().unwrap_or(0), &solution)
}

/// Adds 1 to the nonce, read as a little-endian number.
fn next_nonce(nonce: &mut [u8; NONCE_LEN]) {
    for byte in nonce.iter_mut() {
        *byte = byte.wrapping_add(1);
        if *byte != 0 {
            return;
        }
    }
}

/// One thread's search from `nonce` until `stop`, `until` or a solution.
fn search(
    seed: &[u8; SEED_LEN],
    effort: u32,
    mut nonce: [u8; NONCE_LEN],
    stop: &AtomicBool,
    until: Instant,
) -> Option<([u8; NONCE_LEN], [u8; SOLUTION_LEN])> {
    let mut memory = equix::SolverMemory::new();
    while !stop.load(Ordering::Relaxed) && Instant::now() < until {
        let challenge = challenge_bytes(seed, &nonce, effort);
        // A few challenges give HashX a program it rejects: just the next nonce.
        if let Ok(equix) = equix::EquiX::new(&challenge) {
            for solution in equix.solve_with_memory(&mut memory) {
                let bytes = solution.to_bytes();
                if meets_effort(&challenge, &bytes, effort) {
                    return Some((nonce, bytes));
                }
            }
        }
        next_nonce(&mut nonce);
    }
    None
}

/// One solve at a time in the whole app: operations asked for work at once wait their turn (within their own time)
/// rather than take 4 threads each, and their solving times say nothing about each other.
static SOLVING: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// Whether a solve is running now: background work that also takes the CPU (send stamps) waits for it to end.
pub fn solving() -> bool {
    SOLVING.available_permits() == 0
}

/// The effort levels the servers use (`apps/server/src/pow.ts`): what the logs say instead of the number itself.
const LEVEL_EFFORTS: [u32; 7] = [0, 64, 256, 1024, 4096, 16384, 65536];

/// How the logs name an effort: its level, or «other». Never the number: the server chooses it, and could make it a
/// mark of the mailbox or bono the request was for, written to the log on disk.
fn level(effort: u32) -> String {
    LEVEL_EFFORTS.iter().position(|&e| e == effort).map_or_else(|| "other".to_owned(), |level| level.to_string())
}

/// How long a solve runs before the UI is told («the server is very busy, this computer is working»).
pub const SLOW_SOLVE: Duration = Duration::from_secs(2);

type SlowSolveHook = Arc<dyn Fn(bool) + Send + Sync>;

/// What is told when a solve passes [`SLOW_SOLVE`] (`true`) and when that solve ends (`false`).
static SLOW_SOLVE_HOOK: RwLock<Option<SlowSolveHook>> = RwLock::new(None);

/// Sets what [`SLOW_SOLVE_HOOK`] calls (the app sends it to the UI as an event). Solves are one at a time, so the
/// calls alternate: `true`, `false`, `true`…, never two `true` in a row.
pub fn on_slow_solve(hook: impl Fn(bool) + Send + Sync + 'static) {
    *SLOW_SOLVE_HOOK.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(hook));
}

fn tell_slow(solving: bool) {
    let hook = SLOW_SOLVE_HOOK.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
    if let Some(hook) = hook {
        hook(solving);
    }
}

/// One solve's notice: told after [`SLOW_SOLVE`] if still running, and its end told on drop if it was. The lock keeps
/// the two in order.
struct SlowNotice(Arc<Mutex<(bool, bool)>>);

impl SlowNotice {
    fn start() -> Self {
        // (ended, told)
        let state = Arc::new(Mutex::new((false, false)));
        let timer = Arc::clone(&state);
        tokio::spawn(async move {
            tokio::time::sleep(SLOW_SOLVE).await;
            let mut state = timer.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.0 {
                state.1 = true;
                tell_slow(true);
            }
        });
        Self(state)
    }
}

impl Drop for SlowNotice {
    fn drop(&mut self) {
        let mut state = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.0 = true;
        if state.1 {
            tell_slow(false);
        }
    }
}

/// Threads to solve with: half the cores, 1 to 4 (the app stays usable meanwhile).
fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4))
}

/// Sets the flag when dropped: the threads stop when the caller's future is dropped.
struct StopOnDrop(Arc<AtomicBool>);

impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Solves `challenge` before `until` (and before it expires, less [`TTL_MARGIN`]); `None` if there was no time. The
/// app solves through [`PowBudget::pay`]; the tests, directly.
#[cfg(test)]
pub async fn solve(challenge: Challenge, until: Instant) -> Option<PowHeader> {
    solve_told(challenge, until, true).await
}

/// Solves `challenge` before `until`, telling the UI of a slow solve ([`SLOW_SOLVE`]) only if `notice`: a read in the
/// background is not something the user waits for, and its notice would only flicker.
async fn solve_told(challenge: Challenge, until: Instant, notice: bool) -> Option<PowHeader> {
    let until = until.min(challenge.expires.checked_sub(TTL_MARGIN)?);
    let Challenge { seed, effort, .. } = challenge;
    let level = level(effort);
    let Ok(Ok(_turn)) = tokio::time::timeout_at(until.into(), SOLVING.acquire()).await else {
        log::warn!("pow: level {level} not started in time (another solve was running)");
        return None;
    };
    let stop = Arc::new(AtomicBool::new(false));
    let _guard = StopOnDrop(stop.clone());
    // Dropped before the turn: the end is told before the next solve can start.
    let _notice = notice.then(SlowNotice::start);
    let started = Instant::now();
    let count = threads();
    let (found, mut results) = tokio::sync::mpsc::channel(count);
    for _ in 0..count {
        let (stop, found) = (stop.clone(), found.clone());
        let nonce = random_bytes::<NONCE_LEN>();
        tokio::task::spawn_blocking(move || {
            let result = search(&seed, effort, nonce, &stop, until);
            stop.store(true, Ordering::Relaxed);
            let _ = found.blocking_send(result);
        });
    }
    drop(found);
    let mut solved = None;
    while let Some(result) = results.recv().await {
        if result.is_some() {
            solved = result;
            break;
        }
    }
    let ms = started.elapsed().as_millis();
    // Effort, threads and time only: it calibrates the levels and says nothing about the user.
    match solved {
        Some((nonce, solution)) => {
            log::info!("pow: level {level} solved with {count} threads in {ms} ms");
            Some(PowHeader(format!(
                "v1.{}.{effort}.{}.{}",
                hex::encode(seed),
                hex::encode(nonce),
                hex::encode(solution)
            )))
        }
        None => {
            log::warn!("pow: level {level} not solved in time ({count} threads, {ms} ms)");
            None
        }
    }
}

/// What one operation may still spend on work: [`MAX_CHALLENGES`] challenges within [`SOLVE_BUDGET`].
pub struct PowBudget {
    challenges_left: u8,
    until: Instant,
    /// Whether a slow solve is told to the UI ([`on_slow_solve`]).
    notice: bool,
}

impl Default for PowBudget {
    fn default() -> Self {
        Self { challenges_left: MAX_CHALLENGES, until: Instant::now() + SOLVE_BUDGET, notice: true }
    }
}

impl PowBudget {
    /// A budget of `within` for a read (the reads past the server's free cap): the waiting turn included, and never
    /// told to the UI, since reads run in the background and a skipped one goes again in the next round.
    pub fn quiet(within: Duration) -> Self {
        Self { challenges_left: MAX_CHALLENGES, until: Instant::now() + within, notice: false }
    }

    /// The header for `challenge`, or `None` if this operation cannot do it (no challenge or time left): the caller
    /// then reports the server as busy ([`BUSY_RETRY_S`]).
    pub async fn pay(&mut self, challenge: Challenge) -> Option<PowHeader> {
        if self.challenges_left == 0 || Instant::now() >= self.until {
            return None;
        }
        if challenge.effort > MAX_EFFORT {
            log::warn!("pow: the server asks more work than this app does");
            return None;
        }
        self.challenges_left -= 1;
        solve_told(challenge, self.until, self.notice).await
    }
}

#[cfg(test)]
mod tests;
