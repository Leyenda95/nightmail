//! Delivery receipts between correspondents (kept by `crate::store::receipts`).
//!
//! **What one says.** «Your mails with these Message-IDs are stored on a device of mine.» Not that anybody read them.
//! A mail is owed one once it is stored and its sender checked out, never before, and once per profile: the
//! installations tell each other which ones were given (`mail::devices`).
//!
//! **How it goes.** In the room left over in the last box of the next mail to that correspondent
//! (`boxes::split_with`): no box more, no stamp more, nothing for the server to see. If no mail goes for days
//! ([`ChannelConfig::receipt_alone`]: 2 to 5, drawn at random when the first one is owed), in a box of its own, like any
//! other, which spends a stamp. What does not fit in a mail keeps that moment (a receipt
//! waits for the next mail rather than spend a stamp of its own), and one whose moment comes while a mail to that
//! correspondent waits for its turn waits for that mail (`Outbox::deliver_receipts`).
//! One on its own goes only to a correspondent we have written to: whoever writes to us for the first time learns
//! nothing until we answer. It is not a mail: no receipt is owed for it. With the setting off it still goes, for what
//! still comes by boxes: its writer, whose app was told to expect receipts, would be shown the mail as undelivered.
//!
//! **What it looks like:** `0x01 ‖ u8(n) ‖ address (n) ‖ u8(count) ‖ Message-ID (16) × count ‖ signature (64)`, the
//! signature by the auth key of the address that received them over `"nightmail:receipts-sig:v1" ‖ its addrKey ‖ the
//! writer's addrKey ‖ all before it`. The address is there for its key to be looked up in the registry. With no
//! Message-IDs it says that its writer sends receipts. An app from before receipts does not look at the rest of a
//! box, and drops a box that holds no mail.
//!
//! **What its absence says** (`LocalStore::end_waiting`): nothing until the boxes have expired and then the longest a
//! receipt may take and some days more ([`ChannelConfig::receipt_margin`]), by the server's time and with everything
//! the correspondent wrote read. Even then it is «undelivered» only if its app was known to send receipts when the
//! mail went. A receipt that comes later still counts.

use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroizing;

use super::super::devices::DeviceEvent;
use super::super::e2e::{MESSAGE_ID_LENGTH, SenderRecord};
use super::super::inbox::SenderDirectory;
use super::super::random_between;
use super::{Channels, MARGIN};
use crate::crypto::is_usable_auth_public_key;
use crate::store::{MAX_SENT_ADDRESS_LENGTH, StoreError};

const KIND: u8 = 0x01;
const DOMAIN: &[u8] = b"nightmail:receipts-sig:v1";
const SIGNATURE_LENGTH: usize = 64;
/// Most mails one receipt names.
const MAX_IDS: usize = 200;
/// Most that fit, with room to spare, in one message to the profile's other installations.
pub(crate) const IDS_PER_EVENT: usize = 100;
/// A receipt of its own this long (seconds) past its moment waited for an app that was closed: it does not go as soon
/// as the app opens.
const OVERDUE: i64 = 3600;
/// Times the wait of one the server does not take doubles: 32 minutes to 8 hours in the end.
const LATE_DOUBLINGS: u32 = 4;

/// Failed tries in a row, by conversation: our address and the correspondent.
pub(super) type Fails = HashMap<([u8; 32], [u8; 32]), u32>;
pub(crate) type MailId = [u8; MESSAGE_ID_LENGTH];

/// A receipt as read, its signature not checked yet.
struct Receipt<'a> {
    address: &'a str,
    ids: Vec<MailId>,
    signed: &'a [u8],
    signature: [u8; SIGNATURE_LENGTH],
}

fn overhead(address: &str) -> usize {
    1 + 1 + address.len() + 1 + SIGNATURE_LENGTH
}

/// The receipt of `from` (its address `address`) to `to` for the mails `ids`. `None`: too long for the format.
fn sign(
    auth_seed: &[u8; 32],
    (from, address): (&[u8; 32], &str),
    to: &[u8; 32],
    ids: &[MailId],
) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(Vec::with_capacity(overhead(address) + ids.len() * MESSAGE_ID_LENGTH));
    out.push(KIND);
    out.push(u8::try_from(address.len()).ok()?);
    out.extend_from_slice(address.as_bytes());
    out.push(u8::try_from(ids.len()).ok()?);
    out.extend_from_slice(ids.as_flattened());
    let message = Zeroizing::new([DOMAIN, from, to, out.as_slice()].concat());
    let signature = SigningKey::from_bytes(auth_seed).sign(&message);
    out.extend_from_slice(&signature.to_bytes());
    Some(out)
}

/// Whether a box's tail begins with a well-formed receipt.
pub(super) fn is_receipt(tail: &[u8]) -> bool {
    parse(tail).is_some()
}

/// The receipt at the start of a box's tail, if there is one; what follows it is not looked at.
fn parse(tail: &[u8]) -> Option<Receipt<'_>> {
    let (&kind, rest) = tail.split_first()?;
    if kind != KIND {
        return None;
    }
    let (&length, rest) = rest.split_first()?;
    let (address, rest) = rest.split_at_checked(usize::from(length))?;
    let (&count, rest) = rest.split_first()?;
    let (ids, rest) = rest.split_at_checked(usize::from(count) * MESSAGE_ID_LENGTH)?;
    let signature = rest.get(..SIGNATURE_LENGTH)?.try_into().ok()?;
    let signed = &tail[..tail.len() - rest.len()];
    let ids = ids.chunks_exact(MESSAGE_ID_LENGTH).filter_map(|id| id.try_into().ok()).collect();
    Some(Receipt { address: std::str::from_utf8(address).ok()?, ids, signed, signature })
}

impl Receipt<'_> {
    /// Whether `from`, whose auth key the registry has as `auth_public`, signed it for `to`.
    fn verified(&self, auth_public: &[u8; 32], from: &[u8; 32], to: &[u8; 32]) -> bool {
        if !is_usable_auth_public_key(auth_public) {
            return false;
        }
        let Ok(key) = VerifyingKey::from_bytes(auth_public) else { return false };
        let message = [DOMAIN, from, to, self.signed].concat();
        key.verify_strict(&message, &Signature::from_bytes(&self.signature)).is_ok()
    }
}

/// A receipt ready to go in a box, and the mails it names.
#[derive(Default)]
pub(crate) struct Ready {
    pub block: Zeroizing<Vec<u8>>,
    pub ids: Vec<MailId>,
}

pub(super) fn seconds(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

impl Channels {
    // ---------- What we received, told to its senders ----------

    /// The receipt our address `me` owes `peer`, in at most `room` bytes; with nothing owed, the one that says only
    /// that we send them. Empty if it does not fit.
    pub(crate) async fn receipt_for(&self, me: [u8; 32], auth_seed: &[u8; 32], peer: [u8; 32], room: usize) -> Ready {
        let found = self.store.with(move |s| Ok((s.get_address(&me)?, s.receipts_owed(&me, &peer, MAX_IDS)?))).await;
        let Ok((Some(address), mut ids)) = found else { return Ready::default() };
        let address = address.display;
        let Some(left) = room.checked_sub(overhead(&address)) else { return Ready::default() };
        ids.truncate(left / MESSAGE_ID_LENGTH);
        match sign(auth_seed, (&me, &address), &peer, &ids) {
            Some(block) => Ready { block, ids },
            None => Ready::default(),
        }
    }

    /// `peer` has been told of those mails: noted, and told to the profile's other installations.
    pub(crate) async fn receipt_given(&self, me: [u8; 32], peer: [u8; 32], ids: Vec<MailId>) {
        self.receipt_fails().remove(&(me, peer));
        if ids.is_empty() {
            return;
        }
        let now = self.now();
        let given = |ids: &[MailId]| DeviceEvent::Given { addr_key: me, peer_key: peer, ids: ids.to_vec() }.encode();
        let tell: Vec<_> =
            if self.enabled() { ids.chunks(IDS_PER_EVENT).filter_map(given).collect() } else { Vec::new() };
        let noted = self
            .store
            .with(move |s| {
                // What did not fit keeps its moment: it rides the next mail too, or goes alone at that moment.
                s.receipts_given(&me, &peer, &ids, None, now)?;
                s.queue_device_events(&tell)
            })
            .await;
        if noted.is_err() {
            // Told again with the next one: no harm.
            log::warn!("mail: a receipt given could not be noted");
        }
    }

    /// The conversations (our address, the correspondent) whose receipt goes on its own now. Those that have nothing
    /// drawn yet draw their moment, and those overdue because the app was closed draw another one soon.
    pub(crate) async fn receipts_alone(&self) -> Result<Vec<([u8; 32], [u8; 32])>, StoreError> {
        let now = self.now();
        let (alone, late) = (self.config.receipt_alone, self.config.receipt_late);
        self.store
            .with(move |s| {
                let mut go = Vec::new();
                for (me, peer, due) in s.receipts_waiting()? {
                    let window = match due {
                        None => alone,
                        Some(due) if now.saturating_sub(due) > OVERDUE => late,
                        Some(due) => {
                            if due <= now {
                                go.push((me, peer));
                            }
                            continue;
                        }
                    };
                    s.set_receipt_due(&me, &peer, now.saturating_add(seconds(random_between(window.0, window.1))))?;
                }
                Ok(go)
            })
            .await
    }

    /// That receipt could not go now: another moment, soon.
    pub(crate) async fn receipt_later(&self, me: [u8; 32], peer: [u8; 32]) {
        self.receipt_in(me, peer, 1).await;
    }

    /// The server did not take that receipt, alone: another moment, twice as far as the last time ([`LATE_DOUBLINGS`]).
    /// Each try may spend a stamp of the day, which mail needs, and a receipt is in no hurry: it has waited for days
    /// already, and the next mail to that correspondent takes it whatever its moment. Counted for the session only.
    pub(crate) async fn receipt_failed(&self, me: [u8; 32], peer: [u8; 32]) {
        let before = {
            let mut fails = self.receipt_fails();
            let fails = fails.entry((me, peer)).or_insert(0);
            std::mem::replace(fails, fails.saturating_add(1))
        };
        self.receipt_in(me, peer, 1 << before.min(LATE_DOUBLINGS)).await;
    }

    /// That receipt goes at a random moment of [`ChannelConfig::receipt_late`], `times` as long.
    async fn receipt_in(&self, me: [u8; 32], peer: [u8; 32], times: u32) {
        let (min, max) = self.config.receipt_late;
        let due = self.now().saturating_add(seconds(random_between(min * times, max * times)));
        let _ = self.store.with(move |s| s.set_receipt_due(&me, &peer, due)).await;
    }

    fn receipt_fails(&self) -> std::sync::MutexGuard<'_, Fails> {
        self.receipt_fails.lock().unwrap_or_else(|e| e.into_inner())
    }

    // ---------- What we sent ----------

    /// A mail of ours is whole in the boxes of `peer`'s channel since `boxed_at` (the server's time): noted, and told
    /// to the profile's other installations.
    pub(crate) async fn mail_boxed(&self, me: [u8; 32], peer: [u8; 32], message_id: MailId, boxed_at: i64) {
        let (now, tell) = (self.now(), self.enabled());
        let noted = self
            .store
            .with(move |s| {
                let boxed = s.sent_boxed(&me, &peer, &message_id, boxed_at, now)?;
                let event = tell.then(|| DeviceEvent::Boxed(boxed).encode()).flatten();
                s.queue_device_events(event.as_slice())
            })
            .await;
        if noted.is_err() {
            // It is shown as sent, which it is.
            log::warn!("mail: where a mail was left could not be noted");
        }
    }

    /// Keeps the receipt in a box's tail, if there is one that says something new, to be checked after the reading.
    pub(super) async fn keep_receipt(&self, me: [u8; 32], peer: [u8; 32], tail: &[u8]) -> Result<(), StoreError> {
        let Some(receipt) = parse(tail) else { return Ok(()) };
        let (empty, now) = (receipt.ids.is_empty(), self.now());
        let block = Zeroizing::new(tail[..receipt.signed.len() + SIGNATURE_LENGTH].to_vec());
        self.store
            .with(move |s| {
                if empty && s.peer_gives_receipts(&me, &peer)? {
                    return Ok(());
                }
                s.add_unchecked_receipt(&me, &peer, &block, now)
            })
            .await
    }

    /// Checks the receipts read against the registry's keys and takes the good ones. While the registry does not answer
    /// they wait for the next time; one from an address it does not have says nothing (whoever received a mail is there).
    pub(super) async fn check_receipts(&self, senders: &dyn SenderDirectory) -> Result<(), StoreError> {
        for unchecked in self.store.with(|s| s.unchecked_receipts()).await? {
            let (me, peer) = (unchecked.addr_key, unchecked.peer_key);
            let received = match parse(&unchecked.block) {
                Some(receipt) if receipt.address.len() <= MAX_SENT_ADDRESS_LENGTH => {
                    match senders.resolve_sender(&peer, receipt.address).await {
                        Ok(SenderRecord::Key(key)) => receipt.verified(&key, &peer, &me).then_some(receipt.ids),
                        Ok(SenderRecord::Refused | SenderRecord::NotYetRegistered) => None,
                        Err(_) => continue,
                    }
                }
                _ => None,
            };
            let now = self.now();
            let changed = self.store.with(move |s| s.settle_receipt(&unchecked, received.as_deref(), now)).await?;
            self.changed.fetch_add(changed, Ordering::SeqCst);
        }
        Ok(())
    }

    /// Everything that conversation holds has been read: what was left in `peer`'s boxes longer ago than a receipt may
    /// take has ended its wait (`server_now`: the server's time, never this device's clock). With the two far apart
    /// nothing is said: this device may have looked for receipts in the wrong week.
    pub(super) async fn end_waits(&self, me: [u8; 32], peer: [u8; 32], server_now: u64) -> Result<(), StoreError> {
        if self.now().abs_diff(i64::try_from(server_now).unwrap_or(0)) > MARGIN.unsigned_abs() {
            return Ok(());
        }
        let wait = self.config.look_back + self.config.receipt_alone.1 + self.config.receipt_margin;
        let until = i64::try_from(server_now).unwrap_or(0).saturating_sub(seconds(wait));
        let ended = self.store.with(move |s| s.end_waiting(&me, &peer, until)).await?;
        self.changed.fetch_add(ended, Ordering::SeqCst);
        Ok(())
    }

    /// Before noting that the conversation has been read until `now`: whether receipts may have expired unread.
    pub(super) async fn missed_receipts(&self, me: [u8; 32], peer: [u8; 32], now: i64) -> Result<(), StoreError> {
        let gap = seconds(self.config.look_back).saturating_sub(MARGIN);
        let ended = self.store.with(move |s| s.receipts_missed(&me, &peer, gap, now)).await?;
        self.changed.fetch_add(ended, Ordering::SeqCst);
        Ok(())
    }

    /// How many sent mails have changed what is shown of them since the last call.
    pub fn take_changed(&self) -> usize {
        self.changed.swap(0, Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_address_that_received_the_mails_can_say_so_and_only_to_their_writer() {
        let (seed, me, peer) = ([7; 32], [1; 32], [2; 32]);
        let public = SigningKey::from_bytes(&seed).verifying_key().to_bytes();
        let ids = [[3; 16], [4; 16]];
        let block = sign(&seed, (&me, "bob@nightmail.local"), &peer, &ids).unwrap();
        assert_eq!(block.len(), overhead("bob@nightmail.local") + 32);
        // With the zeros that fill the box after it.
        let tail = [&block[..], &[0; 50]].concat();
        let receipt = parse(&tail).unwrap();
        assert_eq!((receipt.address, &receipt.ids[..]), ("bob@nightmail.local", &ids[..]));
        assert!(receipt.verified(&public, &me, &peer));
        assert!(!receipt.verified(&public, &peer, &me));
        assert!(!receipt.verified(&public, &me, &[9; 32]));
        assert!(!receipt.verified(&SigningKey::from_bytes(&[8; 32]).verifying_key().to_bytes(), &me, &peer));
        assert!(!receipt.verified(&[0; 32], &me, &peer));
        let mut changed = tail.clone();
        changed[25] ^= 1;
        assert!(!parse(&changed).is_some_and(|r| r.verified(&public, &me, &peer)));
        // Nothing there, a kind of another version, cut short.
        assert!(parse(&[0; 100]).is_none() && parse(&[]).is_none());
        assert!(parse(&[&[2], &tail[1..]].concat()).is_none());
        assert!(parse(&block[..block.len() - 1]).is_none());
    }
}
