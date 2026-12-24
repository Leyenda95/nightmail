//! The operator's notice «use the mailboxes for now».
//!
//! Mail of a conversation that goes by its channel never goes to the recipient's mailbox because of what the server
//! answers: it waits ([`super::send`]). If the boxes stay down for hours, the operator can send every app's mail to the
//! mailboxes at the same time with a notice signed by a key that is **not on the server**; when they work again it signs
//! that it is over, and everything goes back to the boxes. Reading does not change: the app always looks at both.
//!
//! - **Where it comes from**: at the end of the bulletin of news ([`super::bulletin`]), which every app downloads all
//!   the time, unsigned, the same bytes for everybody, and which does not need the store of the boxes. So asking for it
//!   says nothing of who has mail waiting, and costs no request.
//! - **The notice** ([`NOTICE_LENGTH`] bytes, numbers big-endian):
//!   `version (1) ‖ kind (1) ‖ serial (8) ‖ from (8) ‖ until (8) ‖ Ed25519 signature (64)`; the signature is over
//!   `"nightmail/detour/v1" ‖ the 26 bytes before it ‖ the server's mail domain`. The domain is not carried: another
//!   server's notice simply does not verify. `kind`: 1, use the mailboxes from `from` until `until`; 0, it is over.
//! - **What the app takes**: only what the key it was built with signed ([`crate::network::NetworkSpec::detour_key`];
//!   without one there is no switch), for at most [`MAX_WINDOW_S`], and with a serial above the last one taken (kept in
//!   the store). It lasts longer only by signing another.
//! - **When it is on**: from `from` to `until`, both by this computer's clock and by the server's, whichever says worse.
//!   So a server that lies about the time cannot bring back one that ended, and a computer with a wrong clock keeps its
//!   mail waiting, which gives nothing away.
//! - **What the server can still do**: not deliver the notice (the mail waits), or hide its end from an app (the signed
//!   `until` ends it, a day later at most). It cannot make one.

use std::sync::{Arc, Mutex};

use ed25519_dalek::{Signature, VerifyingKey};

use super::client::{ServerClock, local_now};
use crate::store::LocalStore;

/// Length of a notice, always the same.
pub const NOTICE_LENGTH: usize = 90;
const SIGNED_LENGTH: usize = NOTICE_LENGTH - 64;
const LABEL: &[u8] = b"nightmail/detour/v1";
const VERSION: u8 = 1;
/// The longest a notice can last.
pub const MAX_WINDOW_S: u64 = 24 * 3600;
/// How far apart the signer's clock and this one may be for a notice to begin.
const EARLY_S: u64 = 15 * 60;
/// The last notice taken, as it came (`store::set_meta`).
const KEPT: &str = "detour.notice";

pub type RawNotice = [u8; NOTICE_LENGTH];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Notice {
    on: bool,
    serial: u64,
    from: u64,
    until: u64,
}

impl Notice {
    /// `None`: not this format, not signed by `key` for `domain`, or longer than a notice can last.
    fn read(raw: &RawNotice, key: &VerifyingKey, domain: &str) -> Option<Self> {
        let (signed, signature) = raw.split_at(SIGNED_LENGTH);
        let signature = Signature::from_bytes(signature.try_into().ok()?);
        key.verify_strict(&[LABEL, signed, domain.to_ascii_lowercase().as_bytes()].concat(), &signature).ok()?;
        let number = |at: usize| signed[at..at + 8].try_into().ok().map(u64::from_be_bytes);
        let (serial, from, until) = (number(2)?, number(10)?, number(18)?);
        let on = match (signed[0], signed[1]) {
            (VERSION, 1) => true,
            (VERSION, 0) => false,
            _ => return None,
        };
        let lasts = until.checked_sub(from)?;
        (!on || (1..=MAX_WINDOW_S).contains(&lasts)).then_some(Self { on, serial, from, until })
    }

    /// `earliest` and `latest`: what the clocks at hand say it is.
    fn is_on(&self, earliest: u64, latest: u64) -> bool {
        self.on && latest < self.until && earliest.saturating_add(EARLY_S) >= self.from
    }
}

/// Whether mail goes to the mailboxes for now, for one open profile.
pub struct Detour {
    /// `None`: the app was built without the operator's key, so there is no switch.
    key: Option<VerifyingKey>,
    domain: String,
    store: Arc<LocalStore>,
    clock: Arc<ServerClock>,
    last: Mutex<Option<Notice>>,
}

impl Detour {
    /// With what this profile was told before (an app opened during a notice goes on with it).
    pub async fn open(key: Option<VerifyingKey>, domain: &str, store: Arc<LocalStore>, clock: Arc<ServerClock>) -> Self {
        let kept = match key {
            Some(_) => store.with(|s| s.get_meta(KEPT)).await.ok().flatten(),
            None => None,
        };
        let last = key.and_then(|key| Notice::read(kept?.as_slice().try_into().ok()?, &key, domain));
        Self { key, domain: domain.to_owned(), store, clock, last: Mutex::new(last) }
    }

    fn last(&self) -> std::sync::MutexGuard<'_, Option<Notice>> {
        self.last.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the mail of the conversations goes to the mailboxes now.
    pub fn active(&self) -> bool {
        let Some(last) = *self.last() else { return false };
        let local = u64::try_from(local_now()).unwrap_or(0);
        let server = self.clock.now().unwrap_or(local);
        last.is_on(local.min(server), local.max(server))
    }

    /// The notice that came with a bulletin, if any. One that is not good, or not newer than the last, changes nothing;
    /// nor does its absence: the last one's signed end holds.
    pub async fn heard(&self, raw: Option<&RawNotice>) {
        let (Some(key), Some(raw)) = (&self.key, raw) else { return };
        let Some(notice) = Notice::read(raw, key, &self.domain) else { return };
        let local = u64::try_from(local_now()).unwrap_or(0);
        if notice.on && notice.until <= local {
            return;
        }
        if self.last().is_some_and(|last| notice.serial <= last.serial) {
            return;
        }
        // Kept first: a restart must not take an older one again.
        let kept = *raw;
        if self.store.with(move |s| s.set_meta(KEPT, &kept)).await.is_err() {
            log::warn!("detour: a notice could not be kept; it is looked at again with the next bulletin");
            return;
        }
        *self.last() = Some(notice);
        match notice.on {
            true => log::info!("detour: notice {} taken, on until {}", notice.serial, notice.until),
            false => log::info!("detour: notice {} taken, it is over", notice.serial),
        }
    }
}

/// Tests: a signed notice.
#[cfg(test)]
pub(crate) fn signed(
    key: &ed25519_dalek::SigningKey,
    domain: &str,
    (on, serial, from, until): (bool, u64, u64, u64),
) -> RawNotice {
    use ed25519_dalek::Signer as _;
    let mut raw = vec![VERSION, u8::from(on)];
    [serial, from, until].iter().for_each(|n| raw.extend_from_slice(&n.to_be_bytes()));
    let signature = key.sign(&[LABEL, &raw, domain.as_bytes()].concat());
    raw.extend_from_slice(&signature.to_bytes());
    raw.try_into().unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::SigningKey;

    const DOMAIN: &str = "nightmail.local";
    const HOUR: u64 = 3600;

    fn key() -> SigningKey {
        SigningKey::from_bytes(&[7; 32])
    }

    fn now() -> u64 {
        u64::try_from(local_now()).unwrap()
    }

    async fn with(key: Option<VerifyingKey>, store: &Arc<LocalStore>) -> Detour {
        Detour::open(key, DOMAIN, Arc::clone(store), Arc::default()).await
    }

    /// A store in a folder of its own, deleted with the value.
    fn new_store() -> (tempfile::TempDir, Arc<LocalStore>) {
        let dir = tempfile::tempdir().unwrap();
        let scope = crate::store::StoreScope::new("undeployed", "c0").unwrap();
        let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap());
        (dir, store)
    }

    /// The bytes `tools/detour.ts` signs with this key (seed 07…07); the same vector is in the server's
    /// `test/mailbox-detour.test.ts`, which signs it.
    const VECTOR: &str = "0101000000006b49d200000000006b49d200000000006b4a2660\
        6fdca24f89d962ef30fcfe04a3641f1f41b6ced0df21a51a6c473977d2d8874414d3d254dea9559df399e083679dd628aef731cf6fa1ea25d32ccd3ed3d0110b";

    #[test]
    fn it_reads_what_the_operators_tool_signs() {
        let raw: RawNotice = hex::decode(VECTOR).unwrap().try_into().unwrap();
        let notice = Notice::read(&raw, &key().verifying_key(), DOMAIN);
        assert_eq!(notice, Some(Notice { on: true, serial: 1_800_000_000, from: 1_800_000_000, until: 1_800_021_600 }));
        assert_eq!(raw, signed(&key(), DOMAIN, (true, 1_800_000_000, 1_800_000_000, 1_800_021_600)));
    }

    #[tokio::test]
    async fn a_good_notice_is_on_until_its_end_and_a_later_one_ends_it_before() {
        let ((_dir, store), public) = (new_store(), key().verifying_key());
        let detour = with(Some(public), &store).await;
        assert!(!detour.active());
        let t = now();
        detour.heard(Some(&signed(&key(), DOMAIN, (true, 5, t, t + 6 * HOUR)))).await;
        assert!(detour.active());
        detour.heard(None).await;
        assert!(detour.active(), "a bulletin without it does not end it: the signed end does");
        assert!(with(Some(public), &store).await.active(), "nor does a restart");
        // An older «it is over», and one of the same serial: nothing.
        detour.heard(Some(&signed(&key(), DOMAIN, (false, 4, t, t)))).await;
        detour.heard(Some(&signed(&key(), DOMAIN, (false, 5, t, t)))).await;
        assert!(detour.active());
        detour.heard(Some(&signed(&key(), DOMAIN, (false, 6, t, t)))).await;
        assert!(!detour.active());
        // The one before, served again: still over, after a restart too.
        let old = signed(&key(), DOMAIN, (true, 5, t, t + 6 * HOUR));
        detour.heard(Some(&old)).await;
        let again = with(Some(public), &store).await;
        again.heard(Some(&old)).await;
        assert!(!detour.active() && !again.active());
        // And on again with a new one.
        again.heard(Some(&signed(&key(), DOMAIN, (true, 7, t, t + HOUR)))).await;
        assert!(again.active());
    }

    #[tokio::test]
    async fn a_notice_that_is_not_good_does_nothing() {
        let ((_dir, store), public) = (new_store(), key().verifying_key());
        let detour = with(Some(public), &store).await;
        let t = now();
        let other = SigningKey::from_bytes(&[8; 32]);
        let mut touched = signed(&key(), DOMAIN, (true, 9, t, t + HOUR));
        touched[25] ^= 1;
        let bad = [
            ("another key's", signed(&other, DOMAIN, (true, 9, t, t + HOUR))),
            ("changed on the way", touched),
            ("another server's", signed(&key(), "other.example", (true, 9, t, t + HOUR))),
            ("ended", signed(&key(), DOMAIN, (true, 9, t - 2 * HOUR, t - 1))),
            ("longer than a day", signed(&key(), DOMAIN, (true, 9, t, t + MAX_WINDOW_S + 1))),
            ("ending before it begins", signed(&key(), DOMAIN, (true, 9, t + HOUR, t))),
            ("nothing", [0; NOTICE_LENGTH]),
        ];
        for (what, raw) in bad {
            detour.heard(Some(&raw)).await;
            assert!(!detour.active() && detour.last().is_none(), "{what}");
        }
        // Not begun yet: taken, and off until then.
        detour.heard(Some(&signed(&key(), DOMAIN, (true, 9, t + 2 * HOUR, t + 3 * HOUR)))).await;
        assert!(!detour.active() && detour.last().is_some());
        // Without the operator's key there is no switch.
        let none = with(None, &store).await;
        none.heard(Some(&signed(&key(), DOMAIN, (true, 10, t, t + HOUR)))).await;
        assert!(!none.active());
    }

    #[tokio::test]
    async fn a_server_that_lies_about_the_time_cannot_bring_it_back() {
        let notice = Notice { on: true, serial: 1, from: 1000 * HOUR, until: 1006 * HOUR };
        assert!(notice.is_on(1001 * HOUR, 1001 * HOUR));
        assert!(!notice.is_on(1001 * HOUR, 1006 * HOUR), "one of the clocks says it ended");
        assert!(!notice.is_on(999 * HOUR, 1001 * HOUR), "one of them says it has not begun");
        assert!(notice.is_on(1000 * HOUR - 600, 1000 * HOUR), "a clock ten minutes behind");
        // The server's clock counts too.
        let ((_dir, store), clock) = (new_store(), Arc::new(ServerClock::default()));
        let detour = Detour::open(Some(key().verifying_key()), DOMAIN, store, Arc::clone(&clock)).await;
        let t = now();
        detour.heard(Some(&signed(&key(), DOMAIN, (true, 1, t, t + HOUR)))).await;
        clock.heard(t + 2 * HOUR);
        assert!(!detour.active());
        clock.heard(t);
        assert!(detour.active());
    }
}
