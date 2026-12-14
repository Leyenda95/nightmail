//! Conversations through private boxes (behind the experimental setting «Casilleros privados»;
//! the boxes themselves are `crate::boxes`).
//!
//! **What changes with the setting on.** The first mail between two NightMail addresses goes as always: to the
//! recipient's public mailbox, with its send stamp. But the envelope's plaintext is a *wrapper* around the signed
//! mail that also carries a note from the sender ([`Note`]): the read capability of a channel only the sender can
//! write (its «offer»), and the name of the capability it holds from the recipient, if any (its «ack»). Whoever
//! answers does the same. Once an address knows its correspondent holds its offer (it got the ack), its next mails
//! to that correspondent are written to its channel instead: boxes the server cannot tell from any others, nor link
//! to an address or to each other. The server no longer sees that the conversation goes on.
//!
//! ```text
//! A → B   public mailbox of B     wrapper(offer A)            B starts reading A's channel
//! B → A   public mailbox of A     wrapper(offer B, ack A)     A starts reading B's channel; A's is acked
//! A → B   boxes of A's channel    wrapper(offer A, ack B)     B's is acked
//! B → A   boxes of B's channel    …
//! ```
//!
//! **Wrapper** (the plaintext of an envelope, or of a message split over boxes):
//! `"nightmail:e2e" ‖ 0x06 ‖ flags (1) ‖ offer (64) ‖ ack (32) ‖ signature (64) ‖ mail`, the mail exactly as
//! `e2e::sign_mail` writes it (so the stored mail, its copies and its retries are untouched). `flags`: bit 0, an offer
//! is there; bit 1, an ack is there; absent fields are zeros, so the wrapper is always [`WRAPPER_OVERHEAD`] bytes.
//! The signature is by the sender address's auth key over
//! `"nightmail:channel-note-sig:v1" ‖ sender addrKey ‖ recipient addrKey ‖ flags ‖ offer ‖ ack`: a note is taken only
//! from the verified sender of the mail it comes with, and only by the address it was written for.
//!
//! **Rules that keep mail from being lost** (a channel is state on two devices; either can lose it):
//! - A channel is written only while acked. A note without the right ack (the correspondent restored its profile, or
//!   never had the offer) un-acks it, and a channel already written is replaced by a new one, offered again.
//! - The last box of each mail is watched ([`crate::store::BoxReceipt`]): the reader tells the server it has a box
//!   (the server then deletes it), and the writer sees it gone. A box still there after
//!   [`ChannelConfig::fallback_after`], or expired uncollected, means the correspondent is not reading the channel:
//!   the box is deleted with its tombstone, the mail goes again to the public mailbox and the channel is replaced.
//!   The recipient keeps one mail per sender and `messageId`, so a mail that arrives both ways shows once.
//! - A mail too long for [`MAX_BOXES`] boxes goes to the public mailbox, as do sent copies, mail from outside (SMTP)
//!   and everything while the setting is off.
//!
//! **Not covered:** a restored profile starts every conversation again (the channels live in this
//! device's store only, and mail read from a channel is deleted on the server); two devices of one profile each see
//! only what they read first.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use zeroize::Zeroizing;

use super::client::{BoxAnswer, MailboxClient, local_now};
use super::e2e::{self, SenderRecord};
use super::inbox::{self, Arrival, SenderDirectory, Settled};
use crate::boxes::{self, Partial, READ_CAP_LENGTH, ReadCap, WriteCap};
use crate::crypto::is_usable_auth_public_key;
use crate::store::{BoxReceipt, E2eInsert, InChannel, InStep, LocalStore, OutChannel, PendingE2e, StoreError};

/// The byte after the e2e magic of a wrapper: no mail version, copy or batch takes it.
pub const WRAPPED: u8 = 0x06;
const NOTE_LENGTH: usize = 1 + READ_CAP_LENGTH + 32;
const SIGNATURE_LENGTH: usize = 64;
/// Bytes a wrapper adds to the mail it carries.
pub const WRAPPER_OVERHEAD: usize = e2e::MAGIC.len() + 1 + NOTE_LENGTH + SIGNATURE_LENGTH;
const NOTE_DOMAIN: &[u8] = b"nightmail:channel-note-sig:v1";
const HAS_OFFER: u8 = 1;
const HAS_ACK: u8 = 2;

/// Most boxes one mail takes in a channel (16 000 bytes of wrapper and mail): each box needs a send stamp or its
/// proof of work, like an envelope. A longer mail goes to the public mailbox.
pub const MAX_BOXES: usize = 4;

/// What a sender tells the recipient about their channels, signed by the sender address's auth key.
pub struct Note {
    /// The read capability of the channel the sender writes for the recipient.
    pub offer: Option<Zeroizing<[u8; READ_CAP_LENGTH]>>,
    /// The name of the recipient's capability the sender holds ([`ReadCap::id`]).
    pub ack: Option<[u8; 32]>,
    signed: Zeroizing<[u8; NOTE_LENGTH]>,
    signature: [u8; SIGNATURE_LENGTH],
}

impl Note {
    /// Whether the address `from`, whose auth key the registry has as `auth_public`, wrote this note for `to`.
    pub fn verified(&self, auth_public: &[u8; 32], from: &[u8; 32], to: &[u8; 32]) -> bool {
        if !is_usable_auth_public_key(auth_public) {
            return false;
        }
        let Ok(key) = VerifyingKey::from_bytes(auth_public) else { return false };
        let message = Zeroizing::new([NOTE_DOMAIN, from, to, self.signed.as_ref()].concat());
        key.verify_strict(&message, &Signature::from_bytes(&self.signature)).is_ok()
    }
}

/// Whether a decrypted envelope holds a wrapper.
pub fn is_wrapped(plaintext: &[u8]) -> bool {
    plaintext.starts_with(e2e::MAGIC) && plaintext.get(e2e::MAGIC.len()) == Some(&WRAPPED)
}

/// The wrapper around `mail` (as `e2e::sign_mail` wrote it) from `from` to `to`, with the note signed by `auth_seed`.
pub fn wrap(
    auth_seed: &[u8; 32],
    (from, to): (&[u8; 32], &[u8; 32]),
    offer: Option<&[u8; READ_CAP_LENGTH]>,
    ack: Option<&[u8; 32]>,
    mail: &[u8],
) -> Zeroizing<Vec<u8>> {
    let mut note = Zeroizing::new([0u8; NOTE_LENGTH]);
    note[0] = if offer.is_some() { HAS_OFFER } else { 0 } | if ack.is_some() { HAS_ACK } else { 0 };
    if let Some(offer) = offer {
        note[1..1 + READ_CAP_LENGTH].copy_from_slice(offer);
    }
    if let Some(ack) = ack {
        note[1 + READ_CAP_LENGTH..].copy_from_slice(ack);
    }
    let message = Zeroizing::new([NOTE_DOMAIN, from, to, note.as_ref()].concat());
    let signature = SigningKey::from_bytes(auth_seed).sign(&message);
    let mut wrapped = Zeroizing::new(Vec::with_capacity(WRAPPER_OVERHEAD + mail.len()));
    wrapped.extend_from_slice(e2e::MAGIC);
    wrapped.push(WRAPPED);
    wrapped.extend_from_slice(note.as_ref());
    wrapped.extend_from_slice(&signature.to_bytes());
    wrapped.extend_from_slice(mail);
    wrapped
}

/// The note and the mail of a wrapper ([`is_wrapped`]); `None` if it is not a well-formed one.
pub fn unwrap(plaintext: &[u8]) -> Option<(Note, &[u8])> {
    if !is_wrapped(plaintext) {
        return None;
    }
    let rest = plaintext.get(e2e::MAGIC.len() + 1..)?;
    let (note, rest) = rest.split_at_checked(NOTE_LENGTH)?;
    let (signature, mail) = rest.split_at_checked(SIGNATURE_LENGTH)?;
    let signed: Zeroizing<[u8; NOTE_LENGTH]> = Zeroizing::new(note.try_into().ok()?);
    let flags = signed[0];
    let (offer, ack) = signed[1..].split_at(READ_CAP_LENGTH);
    let present = |bit: u8, field: &[u8]| (flags & bit != 0) || field.iter().all(|&b| b == 0);
    if flags & !(HAS_OFFER | HAS_ACK) != 0 || !present(HAS_OFFER, offer) || !present(HAS_ACK, ack) {
        return None;
    }
    let offer = (flags & HAS_OFFER != 0).then(|| offer.try_into().ok().map(Zeroizing::new)).flatten();
    let ack = (flags & HAS_ACK != 0).then(|| ack.try_into().ok()).flatten();
    Some((Note { offer, ack, signed, signature: signature.try_into().ok()? }, mail))
}

/// When channels are read and watched. Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelConfig {
    /// The channels are read at a random moment in this window after the last time.
    pub poll: (Duration, Duration),
    /// Most boxes read from one channel in one go.
    pub max_reads: usize,
    /// A channel replaced by a newer offer is still read for this long (what the server keeps a box).
    pub retired_keep: Duration,
    /// A written mail's last box is looked at again after this long, until it is gone.
    pub receipt_check: Duration,
    /// A box still uncollected after this long sends its mail to the public mailbox instead.
    pub fallback_after: Duration,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            poll: (Duration::from_secs(45), Duration::from_secs(90)),
            max_reads: 2 * MAX_BOXES,
            retired_keep: Duration::from_secs(7 * 24 * 3600),
            receipt_check: Duration::from_secs(3600),
            fallback_after: Duration::from_secs(48 * 3600),
        }
    }
}

/// What a mail to one recipient goes out as with the setting on.
pub struct Prepared {
    /// The wrapper around the signed mail, with our offer and ack for that correspondent.
    pub wrapped: Zeroizing<Vec<u8>>,
    /// The channel to write it to, if it may go that way: acked, and short enough.
    pub channel: Option<OutChannel>,
}

/// What reading the channels brought.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Polled {
    /// New mails stored.
    pub stored: usize,
    /// Mails written to a channel that were not collected in time: to be delivered to the public mailbox.
    pub fallbacks: Vec<BoxReceipt>,
}

fn secs(duration: Duration) -> i64 {
    i64::try_from(duration.as_secs()).unwrap_or(i64::MAX)
}

/// The conversations of the open profile through private boxes.
pub struct Channels {
    store: Arc<LocalStore>,
    client: MailboxClient,
    config: ChannelConfig,
    enabled: AtomicBool,
    /// One mail is written to a channel at a time: a channel's position moves box by box.
    writing: tokio::sync::Mutex<()>,
    /// One reading of the channels at a time.
    polling: tokio::sync::Mutex<()>,
    /// When each open receipt was last looked at (local Unix seconds; this session only).
    receipts_seen: Mutex<HashMap<[u8; 32], i64>>,
}

impl Channels {
    pub fn new(store: Arc<LocalStore>, client: MailboxClient, config: ChannelConfig, enabled: bool) -> Self {
        Self {
            store,
            client,
            config,
            enabled: AtomicBool::new(enabled),
            writing: Default::default(),
            polling: Default::default(),
            receipts_seen: Default::default(),
        }
    }

    /// Whether the experimental setting is on.
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
    }

    pub fn config(&self) -> &ChannelConfig {
        &self.config
    }

    pub(crate) fn client(&self) -> &MailboxClient {
        &self.client
    }

    /// Held while a mail is written to a channel.
    pub(crate) async fn write_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.writing.lock().await
    }

    /// The wrapper for the signed `mail` from our address `from` to `peer`, and the channel it may be written to.
    /// The channel `from` writes to `peer` is created here if there is none. `None`: nothing to do with channels (a
    /// mail to the sending address itself): it goes as without the setting.
    pub async fn prepare(
        &self,
        from: [u8; 32],
        auth_seed: &[u8; 32],
        peer: [u8; 32],
        mail: &[u8],
    ) -> Result<Option<Prepared>, StoreError> {
        if from == peer {
            return Ok(None);
        }
        let now = local_now();
        let (out, ack) = self
            .store
            .with(move |s| {
                let new = WriteCap::generate();
                let (cap, offer) = (new.to_bytes(), new.read_cap().to_bytes());
                let out = s.channel_out_or(&from, &peer, (cap.as_ref(), offer.as_ref()), now)?;
                Ok((out, s.channel_in_cap_id(&from, &peer)?))
            })
            .await?;
        let offer: [u8; READ_CAP_LENGTH] = out.offer[..].try_into().map_err(|_| StoreError::Db)?;
        let wrapped = wrap(auth_seed, (&from, &peer), Some(&offer), ack.as_ref(), mail);
        let fits = boxes::boxes_for(wrapped.len()) <= MAX_BOXES;
        Ok(Some(Prepared { wrapped, channel: (out.acked && fits).then_some(out) }))
    }

    /// Takes a note that came with a verified mail from `peer` to our address `me`: its offer becomes the channel we
    /// read from `peer`, and its ack says whether `peer` holds our offer (see the module's rules).
    pub async fn apply_note(&self, me: [u8; 32], peer: [u8; 32], note: &Note) -> Result<(), StoreError> {
        let offer = note.offer.as_ref().and_then(|bytes| ReadCap::from_bytes(bytes.as_ref()).ok());
        let ack = note.ack;
        let now = local_now();
        self.store
            .with(move |s| {
                if let Some(cap) = offer {
                    s.channel_in_offered(&me, &peer, (cap.to_bytes().as_ref(), &cap.id()), now)?;
                }
                let Some(out) = s.channel_out(&me, &peer)? else { return Ok(()) };
                let ours = ReadCap::from_bytes(&out.offer).map(|cap| cap.id()).ok();
                let acked = ack.is_some() && ack == ours;
                if !acked && out.written() {
                    // It does not hold the channel we have been writing: a new one is offered with the next mail.
                    s.drop_channel_out(&me, &peer)
                } else if acked != out.acked {
                    s.set_channel_out_acked(&me, &peer, acked)
                } else {
                    Ok(())
                }
            })
            .await
    }

    /// Reads every channel offered to our addresses, tells the server what was read, and looks at the receipts of
    /// what we wrote. Mail is dated with the mail server's time if the session heard it lately.
    pub async fn poll(&self, senders: &dyn SenderDirectory) -> Polled {
        let server_now = self.client.clock.now();
        let mut polled = Polled::default();
        if !self.enabled() {
            return polled;
        }
        let _one = self.polling.lock().await;
        let since = local_now().saturating_sub(secs(self.config.retired_keep));
        let channels = self.store.with(move |s| s.channels_in(since)).await.unwrap_or_default();
        // All at once: with the cover traffic running each read takes a moment of its own in the
        // round, at random among the decoys, instead of one after the other; without it they go side by side.
        let reads = channels.into_iter().map(|channel| self.read_channel(channel, senders, server_now));
        for read in futures::future::join_all(reads).await {
            match read {
                Ok(stored) => polled.stored += stored,
                Err(()) => log::warn!("mail: a conversation's boxes could not be read; tried again later"),
            }
        }
        self.send_collects().await;
        polled.fallbacks = self.check_receipts().await;
        polled
    }

    /// Reads the boxes of one channel from its position on, until one is not there yet.
    async fn read_channel(
        &self,
        mut channel: InChannel,
        senders: &dyn SenderDirectory,
        server_now: Option<u64>,
    ) -> Result<usize, ()> {
        let mut cap = ReadCap::from_bytes(&channel.read_cap).map_err(|_| ())?;
        let mut partial = Partial(std::mem::take(&mut channel.partial));
        let mut stored = 0;
        for _ in 0..self.config.max_reads {
            let id = cap.box_id();
            let (message, collect) = match self.client.box_read(&id).await.map_err(|_| ())? {
                BoxAnswer::Absent => break,
                // Collected (by another device of ours) or deleted by its writer: whatever was begun cannot end.
                BoxAnswer::Gone => {
                    partial = Partial::default();
                    channel.first_box = None;
                    (None, None)
                }
                BoxAnswer::Record(record) => {
                    // Not what its writer wrote (the server, or the network, changed it): nothing moves.
                    let opened = cap.open(&record).map_err(|_| ())?;
                    if opened.plaintext.first() == Some(&boxes::FIRST) {
                        channel.first_box = Some(id);
                    }
                    (partial.push(&opened.plaintext, boxes::room_in(MAX_BOXES)), Some((id, opened.collect_secret)))
                }
            };
            // The first box of the message this box ends, if it ends one; nothing is left begun then.
            let first_box = channel.first_box;
            if partial.0.is_empty() {
                channel.first_box = None;
            }
            // The mail is stored before the channel moves past its last box: a crash in between reads the box again.
            if let (Some(message), Some(first)) = (message, first_box) {
                stored += usize::from(self.take_message(&channel, first, message, senders, server_now).await?);
            }
            cap.advance();
            let (id_in, cap_bytes, rest, first) = (channel.id, cap.to_bytes(), partial.0.clone(), channel.first_box);
            let now = local_now();
            self.store
                .with(move |s| {
                    let step = InStep { read_cap: cap_bytes.as_ref(), partial: &rest, first_box: first, collect };
                    s.channel_in_step(id_in, &step, now)
                })
                .await
                .map_err(|_| ())?;
        }
        Ok(stored)
    }

    /// A whole message read from `channel`: the wrapper of a mail from the channel's correspondent. Stored like a
    /// mail downloaded from the mailbox (the sender looked up and its signature checked); its note is taken if the
    /// sender checks out. `true` if a new mail was stored. Anything else in a channel is dropped.
    async fn take_message(
        &self,
        channel: &InChannel,
        first_box: [u8; 32],
        message: Zeroizing<Vec<u8>>,
        senders: &dyn SenderDirectory,
        server_now: Option<u64>,
    ) -> Result<bool, ()> {
        let Some((note, mail)) = unwrap(&message) else { return Ok(false) };
        let Some(declared) = inbox::declared_sender(mail) else { return Ok(false) };
        if declared.addr_key != channel.peer_key {
            return Ok(false);
        }
        let (me, peer) = (channel.addr_key, channel.peer_key);
        let answer = senders.resolve_sender(&declared.addr_key, &declared.address).await;
        let now = local_now();
        let received_at = server_now.and_then(|t| i64::try_from(t).ok()).unwrap_or(now);
        let mail = Zeroizing::new(mail.to_vec());
        let settled = self
            .store
            .with(move |s| {
                // An address abandoned meanwhile takes no more mail.
                let Some(address) = s.get_address(&me)? else { return Ok(None) };
                let arrival = Arrival {
                    addr_key: me,
                    address: address.display,
                    // Where a mailbox message has the server's id: the start of its first box's id, as unique.
                    server_id: hex::encode(&first_box[..16]),
                    received_at: received_at - received_at.rem_euclid(60),
                    size_bucket: 4096,
                };
                match inbox::settle(s, &arrival, &mail, &declared, answer, now.saturating_add(10))? {
                    Settled::Stored(inserted) => Ok(Some(matches!(inserted, E2eInsert::Stored { .. }))),
                    Settled::SenderUnavailable => {
                        let pending = PendingE2e {
                            addr_key: arrival.addr_key,
                            server_id: arrival.server_id,
                            received_at: arrival.received_at,
                            size_bucket: arrival.size_bucket,
                            plaintext: mail,
                        };
                        // The mailbox's next round looks its sender up again, like a downloaded mail's.
                        s.add_e2e_pending(&pending, now.saturating_add(60)).map(|()| Some(false))
                    }
                    Settled::NotE2e => Ok(Some(false)),
                }
            })
            .await
            .map_err(|_| ())?;
        if let Ok(SenderRecord::Key(key)) = answer
            && note.verified(&key, &peer, &me)
        {
            self.apply_note(me, peer, &note).await.map_err(|_| ())?;
        }
        Ok(settled.unwrap_or(false))
    }

    /// Tells the server which boxes this device has read and stored, so it deletes them.
    async fn send_collects(&self) {
        let Ok(owed) = self.store.with(|s| s.box_collects()).await else { return };
        // All at once, like the reads: each takes its own moment of the round while the cover traffic runs.
        let told = futures::future::join_all(owed.into_iter().map(|(id, secret)| async move {
            matches!(self.client.box_collect(&id, &secret).await, Ok(true)).then_some(id)
        }))
        .await;
        for id in told.into_iter().flatten() {
            let _ = self.store.with(move |s| s.box_collected(&id)).await;
        }
    }

    /// Looks at the last box of each mail written to a channel: gone, the correspondent has it; still there (or
    /// expired) past the wait, the mail is handed back for the public mailbox and the box deleted.
    async fn check_receipts(&self) -> Vec<BoxReceipt> {
        let Ok(open) = self.store.with(|s| s.box_receipts()).await else { return Vec::new() };
        let now = local_now();
        let mut fallbacks = Vec::new();
        for receipt in open {
            let due = {
                let mut seen = self.receipts_seen.lock().unwrap_or_else(|e| e.into_inner());
                let last = seen.get(&receipt.box_id).copied().unwrap_or(receipt.written_at);
                let due = now.saturating_sub(last) >= secs(self.config.receipt_check);
                if due {
                    seen.insert(receipt.box_id, now);
                }
                due
            };
            if !due {
                continue;
            }
            let late = now.saturating_sub(receipt.written_at) >= secs(self.config.fallback_after);
            match self.client.box_read(&receipt.box_id).await {
                Ok(BoxAnswer::Gone) => {
                    let _ = self.store.with(move |s| s.box_receipt_done(&receipt.box_id)).await;
                }
                Ok(BoxAnswer::Record(_)) if !late => {}
                Ok(BoxAnswer::Record(_) | BoxAnswer::Absent) => fallbacks.push(receipt),
                Err(_) => break,
            }
        }
        fallbacks
    }

    /// The channel `receipt` was written to is not being read: it is forgotten (the next mail offers a new one).
    pub async fn give_up(&self, receipt: BoxReceipt) -> Result<(), StoreError> {
        self.receipts_seen.lock().unwrap_or_else(|e| e.into_inner()).remove(&receipt.box_id);
        self.store.with(move |s| s.drop_channel_out(&receipt.addr_key, &receipt.peer_key)).await
    }
}

#[cfg(test)]
mod tests;
