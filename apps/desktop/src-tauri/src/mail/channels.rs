//! Conversations through private boxes (always on; the boxes themselves are `crate::boxes`).
//!
//! **What changes.** The first mail between two NightMail addresses goes as always: to the
//! recipient's public mailbox, with its send stamp. But the envelope's plaintext is a *wrapper* around the signed
//! mail that also carries a note from the sender ([`Note`]): a channel for the recipient to write to the sender (its
//! «offer»). From then on whoever holds an offer writes its mails there: boxes the server cannot tell from any others,
//! nor link to an address or to each other. The server no longer sees that the conversation goes on.
//!
//! ```text
//! A → B   public mailbox of B                  wrapper(offer A)    B may write to A's channel
//! B → A   boxes of the channel A offered       wrapper(offer B)    A may write to B's channel
//! A → B   boxes of the channel B offered       …
//! ```
//!
//! **The reader makes the channel.** The channel one of our addresses reads from a correspondent comes from the
//! profile's seed and both `addrKey`s ([`Channels::inbound`]), always the same: every installation of the profile, and
//! one restored from the 24 words, works it out again. All it needs to know is that the conversation exists, which
//! the installations tell each other (`super::devices`) and a sealed list on the server remembers
//! (`super::conversations`).
//!
//! **By weeks.** Each week (UTC, [`PERIOD`]) the channel goes on in a stretch of its own
//! (`boxes::WriteCap::for_period`), so a reader without any state starts at the first box of each week the server may
//! still hold ([`ChannelConfig::look_back`]), however old the conversation. Which week it is, is the mail server's
//! word, for the writer always (without it nothing is written: `Placing::Later`) and for the reader whenever it was
//! heard: a computer's clock months off would otherwise write where nobody looks, or look where nobody writes.
//!
//! **Nothing is deleted by reading:** every installation of the reader finds the boxes, until they expire.
//!
//! **Two installations of the writer** may write to the same channel: the server takes each box once, and whoever
//! finds one taken starts its mail again at the next free one, so a message's boxes are always together.
//!
//! **A box that does not open** (`boxes::ReadCap::open`: its collect tag, which is its key commitment, its signature
//! or its content). If it is not what its writer signed, the server or the network changed it: nothing moves and it
//! is asked again. If it is, its writer made it so and it will never open: it is passed over like a box taken back,
//! the message it was part of is dropped, and the boxes after it are read. No writer of this app makes one.
//!
//! **Where an offer travels.** Only inside the envelope of `crate::envelope` (the first mail) or inside a box (every
//! mail after it, and the profile's own channel); the sealed list and the backpack carry the correspondents' offers
//! under keys that come from the 24 words. `tests::v2` fails if one is named anywhere else.
//!
//! **Wrapper** (the plaintext of an envelope, or of a message split over boxes):
//! `"nightmail:e2e" ‖ 0x06 ‖ flags (1) ‖ offer (64) ‖ signature (64) ‖ mail`, the mail exactly as `e2e::sign_mail`
//! writes it (so the stored mail, its copies and its retries are untouched). `flags`: bit 0, an offer is there;
//! absent, it is zeros, so the wrapper is always [`WRAPPER_OVERHEAD`] bytes. The signature is by the sender address's
//! auth key over `"nightmail:channel-note-sig:v2" ‖ sender addrKey ‖ recipient addrKey ‖ flags ‖ offer`: a note is
//! taken only from the verified sender of the mail it comes with, and only by the address it was written for.
//!
//! **Off** (only in tests, `App::set_private_boxes`) stops new conversations from moving to boxes, and our mail goes to public mailboxes again. The
//! conversations already open are still read: their correspondents go on writing there.
//!
//! A mail too long for [`MAX_BOXES`] boxes goes as a parcel ([`parcels`]): its pieces to a store of the server
//! made for them and only a ticket through the boxes. Where the server has no such store it waits, like any mail
//! of a conversation the server does not take (`super::send`). Mail from outside (SMTP) goes to the mailbox.
//!
//! **The writer learns** that its mail is stored on a device of its recipient's by a receipt ([`receipts`]), or that
//! it expired without one.
//!
//! **Boxes that leave the server** (behind its own setting, off unless set: `crate::store::held`). A message
//! read from a conversation and stored here, read back, is noted as held with its boxes and the secret that collects
//! each; so is a box that only brought a receipt, once the receipt is kept. When the profile's own channel says they
//! may go ([`Channels::set_holding`]: every installation holds them, or a week has passed since the first one read
//! them), they are handed over to be collected: each box at a moment of its own, hours to two days later, kept so
//! that it outlives the session ([`ChannelConfig::leave_after`]), and never more than one at a reading. A collect
//! names its box, so one sent right after the box was read would undo what reading by groups hides, and several
//! together would tie the boxes to each other. A collected box reads as gone, and whoever reads the channel
//! later goes past it. Anything this app could not store is never collected: its time on the server ends it.
//!
//! **Reading by the news of the boxes** ([`super::box_news`]; only while the cover traffic runs and the
//! server has them). Each week of a conversation keeps the server's time at which it had nothing left to read. A week
//! whose mark the news held reach back to asks nothing unless the tag of its next box is listed; then that box, and
//! the ones after it that are listed too, are read: from the file of their round, which every app downloads, or if it
//! is no longer kept each by the group of 20 boxes the server put it in, asked for
//! whole at a moment of its own (the request names a group, never a box; boxes that share a group
//! share one download; a group that cannot be had is asked again at the next round, and nothing is asked by id
//! instead). A week without a mark the news
//! reach (a conversation just learned or restored, an installation back after longer than the server lists, a week
//! nobody could write before the news held began excepted) is read box by box as before, once, and marked. The mark
//! moves only when the week has been read to its end and stored. For the week of now the news are taken back to its
//! start, so a conversation that has just begun asks for no box that is not there. A round whose news
//! could not be had reads nothing ([`super::cover`]).

pub(crate) mod parcels;
pub(crate) mod receipts;

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
#[cfg(test)]
use std::sync::atomic::AtomicI64;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use futures::StreamExt;
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use super::box_news::Coverage;
use super::client::{BoxAnswer, MailError, MailboxClient, local_now};
use super::e2e::{self, SenderRecord};
use super::inbox::{self, Arrival, SenderDirectory, Settled};
use super::random_between;
use crate::boxes::{self, OFFER_LENGTH, Partial, ReadCap, WriteCap};
use receipts::seconds;
use crate::crypto::is_usable_auth_public_key;
use crate::store::{BOXED, Conversation, E2eInsert, LocalStore, PendingE2e, Reading, StoreError, Unit, Writing};

/// The byte after the e2e magic of a wrapper: no mail version, copy or batch takes it.
pub const WRAPPED: u8 = 0x06;
const NOTE_LENGTH: usize = 1 + OFFER_LENGTH;
const SIGNATURE_LENGTH: usize = 64;
/// Bytes a wrapper adds to the mail it carries.
pub const WRAPPER_OVERHEAD: usize = e2e::MAGIC.len() + 1 + NOTE_LENGTH + SIGNATURE_LENGTH;
const NOTE_DOMAIN: &[u8] = b"nightmail:channel-note-sig:v2";
/// What the channel one of our addresses reads from a correspondent is derived under ([`Channels::inbound`]). `v2`:
/// its offer only ever travels inside the post-quantum envelope (`crate::envelope`) or inside a box; a channel made
/// under the label before it may have travelled in an envelope that will not last, and nothing reads or writes it.
const INBOUND_DOMAIN: &[u8] = b"nightmail/channel/inbound/v2";
const HAS_OFFER: u8 = 1;

/// Most boxes one mail takes in a channel (16 000 bytes of wrapper and mail): each box needs a send stamp or its
/// proof of work, like an envelope. A longer mail goes as a parcel.
pub const MAX_BOXES: usize = 4;

/// Seconds a stretch of a channel lasts: a week, counted from the Unix epoch.
pub const PERIOD: i64 = 7 * 24 * 3600;
/// The two parties' clocks, and a box on its way when the week changes: what was read is read again from this long
/// before.
const MARGIN: i64 = 24 * 3600;
/// Channels read at once.
const READS_AT_ONCE: usize = 16;
/// Boxes looked at together when searching for the next free one.
const PROBES: u32 = 8;
/// Messages whose boxes are handed over to be collected, and boxes looked at for their moment, in one reading of
/// the channels.
const COLLECTS: u32 = 8;
/// A box whose moment to be collected passed this long ago (seconds) missed it: the app was closed, or asleep.
const LEAVE_MISSED: i64 = 10 * 60;
/// Goes of [`ChannelConfig::max_reads`] boxes a week takes in one reading when the news of the boxes announce them
/// (they are asked at moments of their own, several at once).
const NEWS_GOES: usize = 8;
/// A week's boxes are written in the week the mail server says it is ([`Channels::writing_period`]): none is there
/// before the week begins by the server's clock, give or take this.
const WEEK_SLACK: u64 = 3600;
/// A box's id and its collect secret, as kept of a message's boxes.
const BOX_ENTRY: usize = 64;
/// Boxes whose unfinished write is remembered ([`Channels::shown`]).
const SHOWN_AT_MOST: usize = 256;
/// `meta` key: present once the mail server has had the news of the boxes. From then on a `404` to them is a round
/// in which nothing is read, not a server without them (`cover::Cover::expect_news`).
pub const NEWS_SEEN_KEY: &str = "boxes.news_seen";

fn period_of(at: i64) -> u32 {
    u32::try_from(at.div_euclid(PERIOD)).unwrap_or(0)
}

/// A kept `read_since` this far past the clock is not this clock's doing (it jumps a few seconds on some systems).
const CLOCK_SLACK: i64 = 3600;

/// The moment a conversation has been read until, as far as it can be believed at `now`. One kept from a clock that
/// was ahead and has been put right says nothing of what was written meanwhile: everything the server may still hold
/// is read again (stored mail is told apart by its first box, so nothing comes twice).
fn trusted_since(kept: i64, now: i64) -> i64 {
    if kept > now.saturating_add(CLOCK_SLACK) { 0 } else { kept.min(now) }
}

/// What a sender tells the recipient about their conversation, signed by the sender address's auth key.
///
/// **It depends on the offer being fixed**. What is signed is the two addresses, the flags and the
/// offer: not the mail it comes with, nor a date or a counter, and the last note taken replaces the one kept
/// ([`Channels::apply_note`]). That is sound only because the offer of a pair of addresses is always the same
/// ([`Channels::inbound`]): an old note played again says what the newest one says. The day channels are rotated,
/// a replayed note would send its reader back to an old channel: what is signed then needs a counter that only
/// grows, and a note with a lower one must be refused.
pub struct Note {
    /// The channel the recipient may write to the sender ([`WriteCap::offer`]).
    pub offer: Option<Zeroizing<[u8; OFFER_LENGTH]>>,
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
    offer: Option<&[u8; OFFER_LENGTH]>,
    mail: &[u8],
) -> Zeroizing<Vec<u8>> {
    let mut note = Zeroizing::new([0u8; NOTE_LENGTH]);
    if let Some(offer) = offer {
        note[0] = HAS_OFFER;
        note[1..].copy_from_slice(offer);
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
    let offer = match signed[0] {
        HAS_OFFER => Some(Zeroizing::new(signed[1..].try_into().ok()?)),
        0 if signed[1..].iter().all(|&b| b == 0) => None,
        _ => return None,
    };
    Some((Note { offer, signed, signature: signature.try_into().ok()? }, mail))
}

/// When channels are read. Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChannelConfig {
    /// The channels are read at a random moment in this window after the last time.
    pub poll: (Duration, Duration),
    /// Most boxes read from one week of a channel in one go.
    pub max_reads: usize,
    /// A conversation not read for long is read from this far back: what the server keeps a box
    /// (`apps/server/src/boxes/store.ts`).
    pub look_back: Duration,
    /// Boxes found taken by another installation of ours before a mail gives up until it is tried again (those the
    /// news of the boxes list are passed without trying them, [`Channels::skip_listed`], and do not count).
    pub max_conflicts: u32,
    /// A receipt no mail has taken goes on its own at a random moment in this window after it is owed ([`receipts`]).
    pub receipt_alone: (Duration, Duration),
    /// One whose moment passed with the app closed, or that could not go, at a random moment in this one from then;
    /// in one twice as long each time the server does not take it, up to `receipts::LATE_DOUBLINGS` times.
    pub receipt_late: (Duration, Duration),
    /// Waited for a receipt after the last moment it should have come at.
    pub receipt_margin: Duration,
    /// Each piece of a parcel is asked for, or sent, after a random wait in this window ([`parcels`]).
    pub parcel_gap: (Duration, Duration),
    /// A parcel whose pieces could not all be had is asked for again after this long, doubled at each try.
    pub parcel_again: Duration,
    /// A box that may leave the server is collected at a random moment in this window after its message may go, one
    /// drawn for each box and kept: far from the read of its group and from the other boxes'.
    pub leave_after: (Duration, Duration),
    /// One whose moment passed with the app closed, or that could not go, at a random moment in this one from then.
    pub leave_late: (Duration, Duration),
    /// Most boxes collected in one reading of the channels: one, so that no two collects go out together.
    pub leaves_a_reading: u32,
}

impl Default for ChannelConfig {
    fn default() -> Self {
        Self {
            poll: (Duration::from_secs(45), Duration::from_secs(90)),
            max_reads: 2 * MAX_BOXES,
            look_back: Duration::from_secs(67 * 24 * 3600),
            max_conflicts: 16,
            receipt_alone: (Duration::from_secs(2 * 24 * 3600), Duration::from_secs(5 * 24 * 3600)),
            receipt_late: (Duration::from_secs(2 * 60), Duration::from_secs(30 * 60)),
            receipt_margin: Duration::from_secs(7 * 24 * 3600),
            parcel_gap: (Duration::from_millis(300), Duration::from_secs(3)),
            parcel_again: Duration::from_secs(60),
            leave_after: (Duration::from_secs(3600), Duration::from_secs(48 * 3600)),
            leave_late: (Duration::from_secs(5 * 60), Duration::from_secs(3 * 3600)),
            leaves_a_reading: 1,
        }
    }
}

/// What a mail to one recipient goes out as with the setting on.
pub struct Prepared {
    /// The wrapper around the signed mail, with our offer for that correspondent.
    pub wrapped: Zeroizing<Vec<u8>>,
    /// It may go by the correspondent's channel: we were given one, and it is short enough.
    pub private: bool,
    /// We were given a channel and it is too long for its boxes: it may go as a parcel, its ticket by the channel.
    pub parcel: bool,
}

/// The next free box of a correspondent's channel.
pub(crate) struct Place {
    pub period: u32,
    pub cap: WriteCap,
}

/// The next free box we know of in the week `period`: after the last one written, or the week's first.
fn place_in(writing: &Writing, period: u32) -> Result<Place, StoreError> {
    let kept = writing.place.as_ref().filter(|(p, _)| *p == period).and_then(|(_, cap)| WriteCap::from_bytes(cap).ok());
    let cap = match kept {
        Some(cap) => cap,
        None => WriteCap::from_offer(&writing.peer_offer).map_err(|_| StoreError::Db)?.for_period(period),
    };
    Ok(Place { period, cap })
}

/// Where the next box to a correspondent goes ([`Channels::place`]).
pub(crate) enum Placing {
    /// No channel of theirs: the mail goes to the mailbox.
    Unknown,
    /// There is a channel, and no telling which week it is: nothing is written now, anywhere.
    Later,
    At(Place),
}

/// The conversations of the open profile through private boxes.
pub struct Channels {
    store: Arc<LocalStore>,
    client: MailboxClient,
    /// `KeyManager::channels_seed`.
    seed: Zeroizing<[u8; 32]>,
    config: ChannelConfig,
    enabled: AtomicBool,
    /// One mail is written to a channel at a time: a channel's position moves box by box.
    writing: tokio::sync::Mutex<()>,
    /// One reading of the channels at a time.
    polling: tokio::sync::Mutex<()>,
    /// Sent mails whose state has changed since the last [`Channels::take_changed`].
    changed: AtomicUsize,
    /// What nobody needs any more was forgotten in this session.
    pruned: AtomicBool,
    /// What each box the server has not taken yet was sent (its plaintext, by its id): see [`Self::shown`].
    shown: std::sync::Mutex<HashMap<[u8; 32], Zeroizing<Vec<u8>>>>,
    /// Times in a row the receipt of a conversation (our address, the correspondent) went alone and the server did not
    /// take it ([`Self::receipt_failed`]).
    receipt_fails: std::sync::Mutex<receipts::Fails>,
    /// That the server has the news of the boxes is kept for the next session ([`NEWS_SEEN_KEY`]).
    news_kept: AtomicBool,
    /// When boxes may be collected; unset: never.
    holding: std::sync::OnceLock<super::sync::Holding>,
    /// Tests: seconds added to the clock.
    #[cfg(test)]
    skew: AtomicI64,
    /// Tests: seconds added to the server's time as this installation hears it.
    #[cfg(test)]
    world: AtomicI64,
}

impl Channels {
    pub fn new(
        store: Arc<LocalStore>,
        client: MailboxClient,
        seed: Zeroizing<[u8; 32]>,
        config: ChannelConfig,
        enabled: bool,
    ) -> Self {
        Self {
            store,
            client,
            seed,
            config,
            enabled: AtomicBool::new(enabled),
            writing: Default::default(),
            polling: Default::default(),
            changed: Default::default(),
            pruned: Default::default(),
            shown: Default::default(),
            receipt_fails: Default::default(),
            news_kept: Default::default(),
            holding: Default::default(),
            #[cfg(test)]
            skew: Default::default(),
            #[cfg(test)]
            world: Default::default(),
        }
    }

    /// Whether the boxes are on (always in the app; off only in tests).
    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::SeqCst)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::SeqCst);
    }

    /// With a way to know when the boxes read may be collected (once: the profile's own channel).
    pub fn set_holding(&self, holding: super::sync::Holding) {
        let _ = self.holding.set(holding);
    }

    /// Whether what is read is noted as held (the setting, read each time).
    async fn holds(&self) -> bool {
        self.holding.get().is_some() && self.store.with(|s| s.holding_enabled()).await.unwrap_or(false)
    }

    /// The boxes of the messages that may leave the server now are handed over to be collected, each at a moment of
    /// its own drawn in [`ChannelConfig::leave_after`] and kept (`crate::store::held`); and one whose moment has
    /// come is collected ([`Self::collect_due`]).
    ///
    /// Never at once: a collect names its box. Right after the read of the group that box came in, it
    /// would tell the server which of the 20 was wanted; and the boxes of one message, or of everything read at an
    /// opening, collected together would be tied to each other again.
    async fn collect(&self, server_now: Option<u64>) {
        self.hand_over(server_now).await;
        self.collect_due().await;
    }

    async fn hand_over(&self, server_now: Option<u64>) {
        let Some(holding) = self.holding.get() else { return };
        if !self.holds().await {
            return;
        }
        if let Some(at) = server_now.and_then(|t| i64::try_from(t).ok()) {
            let _ = self.store.with(move |s| s.date_held(at)).await;
        }
        let Some(rule) = holding().await else { return };
        let Ok(due) = self.store.with(move |s| s.held_due(BOXED, None, &rule, COLLECTS)).await else { return };
        let (now, (soonest, latest)) = (self.now(), self.config.leave_after);
        for (unit, boxes) in due {
            // The pieces first: a box collected with its parcel still there would leave them to their time.
            if !self.erase_parcel_of(&unit).await {
                continue;
            }
            let leaves: Vec<([u8; 32], [u8; 32], i64)> = boxes
                .chunks_exact(BOX_ENTRY)
                .filter_map(|entry| {
                    let (id, secret) = entry.split_at(32);
                    let at = now.saturating_add(seconds(random_between(soonest, latest)));
                    Some((id.try_into().ok()?, secret.try_into().ok()?, at))
                })
                .collect();
            // Diagnosis (window.log): a message may leave the server, and how many boxes it takes.
            log::info!("boxes: a message may leave the server; its {} box(es) are collected later, one by one", leaves.len());
            let _ = self.store.with(move |s| s.leave_boxes(&unit, &leaves)).await;
        }
    }

    /// Collects the boxes whose moment has come: one a reading ([`ChannelConfig::leaves_a_reading`]), each a request
    /// on its own. A moment that
    /// passed long ago ([`LEAVE_MISSED`]: the app was closed, or the computer asleep) is not made up for now, with
    /// every other one missed and right as the session opens: it draws another in [`ChannelConfig::leave_late`], as
    /// does a collect that could not go. Whether the setting still holds what is read or not: these were handed over.
    async fn collect_due(&self) {
        let now = self.now();
        let most = self.config.leaves_a_reading;
        let Ok(due) = self.store.with(move |s| s.leaves_due(now, most.max(COLLECTS))).await else { return };
        let (soonest, latest) = self.config.leave_late;
        let later = || now.saturating_add(seconds(random_between(soonest, latest)));
        let mut asked = 0;
        for (id, secret, at) in due {
            if now.saturating_sub(at) > LEAVE_MISSED {
                let again = later();
                let _ = self.store.with(move |s| s.leave_at(&id, again)).await;
            } else if asked < most {
                asked += 1;
                // `false`: there is no such box any more, which is what was wanted.
                let collected = self.client.box_collect(&id, &secret).await.is_ok();
                log::info!("boxes: a box due to leave the server was asked to (done: {collected})");
                let again = later();
                let _ = match collected {
                    true => self.store.with(move |s| s.left(&id)).await,
                    false => self.store.with(move |s| s.leave_at(&id, again)).await,
                };
            }
        }
    }

    pub(crate) fn config(&self) -> &ChannelConfig {
        &self.config
    }

    /// Tests: time goes by, for this installation's clock and for the server it hears.
    #[cfg(test)]
    pub fn skew(&self, seconds: i64) {
        self.skew.fetch_add(seconds, Ordering::SeqCst);
        self.world.fetch_add(seconds, Ordering::SeqCst);
    }

    /// Tests: this installation's clock alone is set wrong by `seconds`; the server's time is what it was.
    #[cfg(test)]
    pub fn misset(&self, seconds: i64) {
        self.skew.fetch_add(seconds, Ordering::SeqCst);
    }

    /// Tests: the server's time is asked and heard.
    #[cfg(test)]
    pub async fn hear_server(&self) {
        self.client.unlinked_time().await.unwrap();
    }

    /// Tests: the server says it is `time` now.
    #[cfg(test)]
    pub fn server_at(&self, time: i64) {
        let heard = time.saturating_sub(self.world.load(Ordering::SeqCst));
        self.client.clock.heard(u64::try_from(heard).unwrap());
    }

    /// Tests: as if the server's time had not been heard in a long while.
    #[cfg(test)]
    pub fn forget_server(&self) {
        self.client.clock.forget();
    }

    fn now(&self) -> i64 {
        #[cfg(test)]
        return local_now().saturating_add(self.skew.load(Ordering::SeqCst));
        #[cfg(not(test))]
        local_now()
    }

    /// Held while a mail is written to a channel.
    pub(crate) async fn write_guard(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.writing.lock().await
    }

    /// What the box `id` was sent in a write the server has not taken: the plaintext of the record,
    /// which is what its nonce and so its ciphertext come from. Whatever goes to that box next must be this again,
    /// so that no id ever has two signed records with different contents (`send::Outbox::write_boxes`). Kept in
    /// memory, for this session.
    pub(crate) fn shown(&self, id: &[u8; 32]) -> Option<Zeroizing<Vec<u8>>> {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).get(id).cloned()
    }

    /// The box `id` is about to be sent `plaintext`.
    pub(crate) fn show(&self, id: [u8; 32], plaintext: &[u8]) {
        let mut shown = self.shown.lock().unwrap_or_else(|e| e.into_inner());
        // One box at most for each conversation with a write that failed: far below this unless something is wrong.
        if shown.len() >= SHOWN_AT_MOST {
            shown.clear();
        }
        shown.insert(id, Zeroizing::new(plaintext.to_vec()));
    }

    /// The server has a record for the box `id` (the one sent, or another writer's), by its answer or by its news
    /// ([`Self::skip_listed`]): nothing more goes there.
    pub(crate) fn settled(&self, id: &[u8; 32]) {
        self.shown.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    /// The channel our address `me` reads from `peer`: from the profile's seed, always the same.
    fn inbound(&self, me: &[u8; 32], peer: &[u8; 32]) -> WriteCap {
        let mut seed = Zeroizing::new([0u8; 32]);
        let info = [INBOUND_DOMAIN, me, peer].concat();
        Hkdf::<Sha256>::new(None, self.seed.as_ref()).expand(&info, seed.as_mut()).expect("32 bytes");
        WriteCap::from_seed(&seed)
    }

    /// The wrapper for the signed `mail` from our address `from` to `peer`, and whether it may go by `peer`'s channel.
    /// The conversation is kept from here on: we have to read what we offer. `None`: nothing to do with channels (a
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
        let now = self.now();
        let conversation = self.store.with(move |s| s.conversation_open(&from, &peer, now)).await?;
        let wrapped = wrap(auth_seed, (&from, &peer), Some(&*self.inbound(&from, &peer).offer()), mail);
        let short = boxes::boxes_for(wrapped.len()) <= MAX_BOXES;
        let (private, parcel) = (conversation.peer_offer.is_some() && short, conversation.peer_offer.is_some() && !short);
        Ok(Some(Prepared { wrapped, private, parcel }))
    }

    /// Takes a note that came with a verified mail from `peer` to our address `me`: its offer is the channel we write
    /// to `peer` from now on.
    pub async fn apply_note(&self, me: [u8; 32], peer: [u8; 32], note: &Note) -> Result<(), StoreError> {
        let offer = note.offer.as_ref().and_then(|bytes| WriteCap::from_offer(bytes.as_ref()).ok());
        let Some(offer) = offer.map(|cap| cap.offer()) else { return Ok(()) };
        let now = self.now();
        self.store.with(move |s| s.conversation_offered(&me, &peer, offer.as_ref(), now)).await
    }

    // ---------- Writing ----------

    /// The mail server's time, as heard lately.
    fn server_now(&self) -> Option<u64> {
        let heard = self.client.clock.now();
        #[cfg(test)]
        let heard = heard.map(|t| t.saturating_add_signed(self.world.load(Ordering::SeqCst)));
        heard
    }

    /// The week a box is written in: the mail server's, never this computer's clock's. A clock months off would put
    /// the box in a week the reader no longer looks at, or does not look at yet, and the mail would be lost with the
    /// server's `200` in hand. Heard lately, or asked now on a circuit of its own (as for dating a mail); `None`: the
    /// server did not say.
    ///
    /// A time heard lately is believed only if it is near this computer's clock. It is counted on a clock that stops
    /// while the computer sleeps, so after days asleep it is days behind and does not look old; and the two apart
    /// means one of them is wrong. Either way the server is asked again, and what it says now is the week.
    async fn writing_period(&self) -> Option<u32> {
        let world = |heard: u64| {
            #[cfg(test)]
            let heard = heard.saturating_add_signed(self.world.load(Ordering::SeqCst));
            i64::try_from(heard).ok()
        };
        let mut heard = world(self.client.unlinked_time().await.ok()?)?;
        if heard.abs_diff(self.now()) > MARGIN.unsigned_abs() {
            let asked = self.client.server_time(crate::transport::Isolation::Fresh).await.ok()?;
            self.client.clock.heard(asked);
            heard = world(asked)?;
        }
        Some(period_of(heard))
    }

    /// Where the next box to `peer` goes: after the last one we know of this week (the server's:
    /// [`Self::writing_period`]), or the week's first.
    pub(crate) async fn place(&self, me: [u8; 32], peer: [u8; 32]) -> Result<Placing, StoreError> {
        let Some(writing) = self.store.with(move |s| s.conversation_writing(&me, &peer)).await? else {
            return Ok(Placing::Unknown);
        };
        let Some(period) = self.writing_period().await else { return Ok(Placing::Later) };
        Ok(Placing::At(place_in(&writing, period)?))
    }

    /// The next box to `peer` goes at `place`.
    pub(crate) async fn keep_place(&self, me: [u8; 32], peer: [u8; 32], place: &Place) -> Result<(), StoreError> {
        let (period, cap) = (place.period, place.cap.to_bytes());
        self.store.with(move |s| s.conversation_wrote(&me, &peer, period, cap.as_ref())).await
    }

    /// Moves `place` past the boxes the news of the boxes already here list ([`MailboxClient::boxes_listed`]: nothing
    /// is asked of the server): another installation of ours wrote them, and a write there would only be told so.
    /// Returns how many it passed; without the news, none.
    ///
    /// A box passed is as taken as one the server said was. So the place is kept before anything is
    /// written after it: were it not, a server that lists a box it refused and then drops its news would have us
    /// back at that box with something else to send. If it cannot be kept, what the box was sent stays remembered
    /// ([`Self::shown`]).
    pub(crate) async fn skip_listed(&self, me: [u8; 32], peer: [u8; 32], place: &mut Place) -> usize {
        match self.client.boxes_listed() {
            Some(news) => self.skip_in(&news, me, peer, place).await,
            None => 0,
        }
    }

    /// [`Self::skip_listed`] with the news `news`.
    async fn skip_in(&self, news: &Coverage, me: [u8; 32], peer: [u8; 32], place: &mut Place) -> usize {
        let mut passed = Vec::new();
        loop {
            let id = place.cap.box_id();
            if !news.has(&id) {
                break;
            }
            passed.push(id);
            place.cap.advance();
        }
        if passed.is_empty() {
            return 0;
        }
        if self.keep_place(me, peer, place).await.is_ok() {
            passed.iter().for_each(|id| self.settled(id));
        } else {
            log::warn!("mail: a conversation's position could not be kept");
        }
        passed.len()
    }

    /// Moves our place in the week `period` of each conversation in `peers` past the boxes `news` list, at every
    /// reading of the channels and not only when a mail goes. A session's news begin at the last reading of the one
    /// before it: a box listed to a session that wrote nothing is not listed again to the next one, which would find
    /// it taken. While a mail is being written nothing moves; the news held then are looked at again in the next round.
    async fn skip_all_listed(&self, news: &Coverage, period: u32, peers: Vec<([u8; 32], [u8; 32])>) {
        let Ok(_writing) = self.writing.try_lock() else { return };
        let writings = self.store.with(move |s| {
            let each = peers.into_iter().map(|(me, peer)| Ok((me, peer, s.conversation_writing(&me, &peer)?)));
            each.collect::<Result<Vec<_>, StoreError>>()
        });
        for (me, peer, writing) in writings.await.unwrap_or_default() {
            let Some(writing) = writing else { continue };
            // A later week already written stays: the server's time was heard wrong now, or then.
            if writing.place.as_ref().is_some_and(|(kept, _)| *kept > period) {
                continue;
            }
            if let Ok(mut place) = place_in(&writing, period) {
                self.skip_in(news, me, peer, &mut place).await;
            }
        }
    }

    /// Moves `place`, whose box is taken, to the next free one. Boxes are written one after the other, so the free
    /// ones begin where the taken ones end: looked for in steps that double, and then inside the last step. `false`:
    /// the server answered, and there is no telling ([`Self::probe`]); `place` stays.
    pub(crate) async fn next_free(&self, place: &mut Place) -> Result<bool, MailError> {
        // `taken`: how far `place` is from the last box known taken. `free`: the first known free, from there.
        let first: Vec<u32> = (0..PROBES).map(|step| 1 << step).collect();
        let Some((mut taken, mut free)) = self.probe(&place.cap, &first).await? else { return Ok(false) };
        while let Some(end) = free.filter(|end| end - taken > 1) {
            let stride = (end - taken).div_ceil(PROBES).max(1);
            let inside: Vec<u32> = (taken + 1..end).step_by(stride as usize).collect();
            let Some((more, less)) = self.probe(&place.cap, &inside).await? else { return Ok(false) };
            (taken, free) = (taken.max(more), Some(less.unwrap_or(end)));
        }
        // None free among them: the next one to try is past the last, and it is searched again from there if taken.
        for _ in 0..free.unwrap_or(taken + 1) {
            place.cap.advance();
        }
        Ok(true)
    }

    /// Looks at the boxes `offsets` (ascending) after `from`: the last one taken before the first free one (0: none),
    /// and that free one. `None`: one of them is gone on the server's word alone.
    async fn probe(&self, from: &WriteCap, offsets: &[u32]) -> Result<Option<(u32, Option<u32>)>, MailError> {
        let mut cap = from.read_cap();
        let mut at = 0;
        let caps: Vec<ReadCap> = offsets
            .iter()
            .map(|&offset| {
                for _ in at..offset {
                    cap.advance();
                }
                at = offset;
                cap.clone()
            })
            .collect();
        let ids: Vec<[u8; 32]> = caps.iter().map(ReadCap::box_id).collect();
        let answers = futures::future::join_all(ids.iter().map(|id| self.client.box_read(id))).await;
        let mut taken = 0;
        for ((&offset, cap), answer) in offsets.iter().zip(&caps).zip(answers) {
            match answer? {
                BoxAnswer::Absent => return Ok(Some((taken, Some(offset)))),
                // Gone on the server's word alone: nothing is learnt of where the channel is.
                BoxAnswer::Gone(proof) if !cap.gone(&proof) => return Ok(None),
                BoxAnswer::Record(_) | BoxAnswer::Gone(_) => taken = offset,
            }
        }
        Ok(Some((taken, None)))
    }

    // ---------- Reading ----------

    /// Reads every conversation of our addresses, also with the setting off ([the module](self)); with none, nothing
    /// is asked of the server. Mail is dated with the mail server's time if the session heard it lately. Returns the
    /// new mails stored.
    pub async fn poll(&self, senders: &dyn SenderDirectory) -> usize {
        let server_now = self.server_now();
        let _one = self.polling.lock().await;
        // Kept for the sessions to come: this server has the news of the boxes ([`NEWS_SEEN_KEY`]).
        if self.client.had_box_news()
            && !self.news_kept.load(Ordering::SeqCst)
            && self.store.with(|s| s.set_meta(NEWS_SEEN_KEY, b"1")).await.is_ok()
        {
            self.news_kept.store(true, Ordering::SeqCst);
        }
        let now = self.now();
        // What has been read is never claimed past the mail server's time either: a clock of ours running ahead
        // would skip the end of every week.
        let until = server_now.and_then(|t| i64::try_from(t).ok()).map_or(now, |server| server.min(now));
        let oldest = until.saturating_sub(i64::try_from(self.config.look_back.as_secs()).unwrap_or(i64::MAX));
        let mut conversations = self.store.with(|s| s.conversations_to_read()).await.unwrap_or_default();
        for (_, since) in &mut conversations {
            *since = trusted_since(*since, until);
        }
        let first_period = move |since: i64| period_of(since.saturating_sub(MARGIN).max(oldest));
        // Boxes are written in the server's week ([`Self::writing_period`]): that is the last one to look at, whatever
        // this computer's clock says. Not heard: this clock's, as good a guess as there is.
        let last_period = period_of(server_now.and_then(|t| i64::try_from(t).ok()).unwrap_or(now));
        let weeks: Vec<(usize, u32)> = conversations
            .iter()
            .enumerate()
            .flat_map(|(i, (_, since))| (first_period(*since)..=last_period).map(move |period| (i, period)))
            .collect();
        // The news of the boxes, taken before anything is asked: what is published from here on shows in the next
        // tranche. Back to the oldest mark of the weeks to read, as far as the server's days go.
        let marks: HashMap<([u8; 32], [u8; 32], u32), u64> = match self.store.with(|s| s.conversation_news()).await {
            Ok(marks) => marks.into_iter().map(|(me, peer, period, until)| ((me, peer, period), until)).collect(),
            Err(_) => HashMap::new(),
        };
        let mark = |i: usize, period: u32| {
            let conversation: &Conversation = &conversations[i].0;
            marks.get(&(conversation.addr_key, conversation.peer_key, period)).copied()
        };
        // A week of now that has no mark yet (a conversation that has just begun, here or on another installation; a
        // new week) is asked of the news too, back to its start: nobody wrote it before that, so news that reach
        // there say whether its first box is on the server, and it is not asked for while it is not
        // (asked box by box, the first box of a new conversation was asked for right after its first mail was
        // downloaded or delivered, and whoever runs the server could tie the box to that address from then on). The
        // weeks before it, which nobody writes any more, are read box by box as ever.
        let week_start = |period: u32| u64::from(period).saturating_mul(PERIOD.unsigned_abs());
        let reach = |i: usize, period: u32| match mark(i, period) {
            Some(clean) => Some(clean),
            None if period == last_period => Some(week_start(period).saturating_sub(WEEK_SLACK).max(1)),
            None => None,
        };
        let need = weeks.iter().filter_map(|&(i, period)| reach(i, period)).min().unwrap_or(0);
        let mut coverage = if weeks.is_empty() { None } else { self.client.box_coverage(need).await };
        // Marks later than the news (the server's clock was set back) are no marks: those weeks are asked of the news
        // from their start, not box by box ([`Coverage::answers`]).
        let ahead = coverage.as_deref().and_then(|news| {
            let set_back = |&&(i, period): &&(usize, u32)| mark(i, period).is_some_and(|clean| news.ends_before(clean));
            weeks.iter().filter(set_back).map(|&(_, period)| week_start(period).saturating_sub(WEEK_SLACK).max(1)).min()
        });
        if let Some(need) = ahead {
            coverage = self.client.box_coverage(need).await;
        }
        // The news could not be had this round (the download failed, or a day of it): nothing is read, neither the
        // announced boxes nor box by box, and no conversation counts as read. The next round asks again.
        let weeks = if !weeks.is_empty() && self.client.box_news_down() {
            log::info!("mail: the news of the boxes could not be had; the conversations are read at a later round");
            Vec::new()
        } else {
            weeks
        };
        let coverage = coverage.as_deref();
        // Only in the server's own week: with this clock's, a place could be left in the wrong one.
        if let (Some(news), Some(_)) = (coverage, server_now) {
            let peers = conversations.iter().map(|(conversation, _)| (conversation.addr_key, conversation.peer_key));
            self.skip_all_listed(news, last_period, peers.collect()).await;
        }
        // Whether the news answer for a week: its mark is in them, or nobody could write it before they began.
        let announced = |i: usize, period: u32| {
            coverage.is_some_and(|news| news.answers(mark(i, period), week_start(period), WEEK_SLACK))
        };
        // Several at once: with the cover traffic running each read takes a moment of its own in
        // the round, at random among the decoys, instead of one after the other.
        let mut reads = futures::stream::iter(weeks)
            .map(|(i, period)| {
                let conversation = &conversations[i].0;
                let news = coverage.map(|news| (news, announced(i, period)));
                async move { (i, self.read_week(conversation, period, senders, server_now, news).await) }
            })
            .buffer_unordered(READS_AT_ONCE);
        let mut stored = 0;
        let mut unfinished: HashMap<usize, bool> = HashMap::new();
        while let Some((i, read)) = reads.next().await {
            let left = unfinished.entry(i).or_default();
            match read {
                Ok((new, whole)) => {
                    stored += new;
                    *left |= !whole;
                }
                Err(()) => {
                    *left = true;
                    log::warn!("mail: a conversation's boxes could not be read; tried again later");
                }
            }
        }
        drop(reads);
        // The parcels whose tickets were read, now or before: their mail is stored once every piece is here.
        stored += self.fetch_parcels(senders, server_now).await;
        self.erase_abandoned().await;
        if self.check_receipts(senders).await.is_err() {
            log::warn!("mail: the receipts read could not be checked; tried again later");
        }
        let mut read = Vec::new();
        for i in unfinished.into_iter().filter_map(|(i, left)| (!left).then_some(i)) {
            let (me, peer) = (conversations[i].0.addr_key, conversations[i].0.peer_key);
            if self.missed_receipts(me, peer, until).await.is_err() {
                continue;
            }
            if let Some(server_now) = server_now {
                let _ = self.end_waits(me, peer, server_now).await;
            }
            read.push((me, peer));
        }
        // All in one write: each would otherwise sync the disk, every round, for every conversation.
        let oldest = first_period(until);
        let _ = self.store.with(move |s| s.conversations_read_until(&read, until, oldest)).await;
        if !self.pruned.swap(true, Ordering::SeqCst) {
            let _ = self.store.with(move |s| s.prune_receipts(now)).await;
            let _ = self.store.with(move |s| s.prune_held(until)).await;
            let _ = self.store.with(move |s| s.prune_parcels(now)).await;
        }
        self.collect(server_now).await;
        stored
    }

    /// Reads one week of a conversation from where it was left, until a box is not there yet. Returns the new mails
    /// stored, and whether it got to the end.
    ///
    /// `news`: the news of the boxes held, and whether they answer for this week. If they do, a box is read only
    /// when its tag is listed (with the listed ones after it), from its round's file or by its group, and never by its id
    /// ([`MailboxClient::box_read_listed`]), and the week ends at the first box that is not. Either way a week read to its end is marked as clean at the news' last moment: they
    /// were taken before anything was asked.
    async fn read_week(
        &self,
        conversation: &Conversation,
        period: u32,
        senders: &dyn SenderDirectory,
        server_now: Option<u64>,
        news: Option<(&Coverage, bool)>,
    ) -> Result<(usize, bool), ()> {
        let (me, peer) = (conversation.addr_key, conversation.peer_key);
        let kept = self.store.with(move |s| s.conversation_reading(&me, &peer, period)).await.map_err(|_| ())?;
        let (mut cap, mut partial, mut first_box, mut run) = match kept {
            Some(kept) => {
                (ReadCap::from_bytes(&kept.read_cap).map_err(|_| ())?, Partial(kept.partial), kept.first_box, kept.run)
            }
            None => (self.inbound(&me, &peer).for_period(period).read_cap(), Partial::default(), None, Default::default()),
        };
        let held = self.holds().await;
        let mut stored = 0;
        let go = self.config.max_reads.max(1);
        let announced = news.and_then(|(news, answers)| answers.then_some(news));
        let mut asked: VecDeque<Result<BoxAnswer, MailError>> = VecDeque::new();
        let mut whole = false;
        for _ in 0..if announced.is_some() { go * NEWS_GOES } else { self.config.max_reads } {
            let id = cap.box_id();
            let answer = match announced {
                None => self.client.box_read(&id).await,
                Some(news) => {
                    if asked.is_empty() {
                        // The boxes from here on whose tags are listed: asked together, each at its own moment.
                        // Each by the group the server put it in, whole, and never by its id: boxes
                        // that share a group share its one download.
                        let mut ahead = cap.clone();
                        let mut caps = Vec::new();
                        while caps.len() < go && news.grouped(&ahead.box_id()) {
                            caps.push(ahead.clone());
                            ahead.advance();
                        }
                        let reads = caps.iter().map(|cap| self.client.box_read_listed(news, cap, false));
                        asked.extend(futures::future::join_all(reads).await);
                    }
                    // None listed: nothing of this week has been published since its mark.
                    let Some(answer) = asked.pop_front() else {
                        whole = true;
                        break;
                    };
                    answer
                }
            };
            let message = match answer.map_err(|_| ())? {
                // Not there yet. With its tag listed: expired meanwhile, or another box's tag (one chance in 2^64).
                BoxAnswer::Absent => {
                    whole = true;
                    break;
                }
                // Gone on the server's word alone, without the writer's tombstone or the box's collect secret:
                // nothing moves, and it is asked for again, as a box that could not be read.
                BoxAnswer::Gone(proof) if !cap.gone(&proof) => {
                    log::warn!("mail: a box of a conversation is said to be gone without proof; asked for again");
                    return Err(());
                }
                // Deleted by its writer, or collected by another of our devices: whatever was begun cannot end.
                BoxAnswer::Gone(_) => {
                    partial = Partial::default();
                    run.clear();
                    None
                }
                BoxAnswer::Record(record) => match cap.open(&record) {
                    Ok(opened) => {
                        if opened.plaintext.first() == Some(&boxes::FIRST) {
                            first_box = Some(id);
                            run.clear();
                        }
                        if held && run.len() < MAX_BOXES * BOX_ENTRY {
                            run.extend_from_slice(&id);
                            run.extend_from_slice(opened.collect_secret.as_ref());
                        }
                        partial.push_with_tail(&opened.plaintext, boxes::room_in(MAX_BOXES))
                    }
                    // What its writer signed, and it does not open (its collect tag is not this box's, or its
                    // content is no box's): asking again would bring the same bytes for as long as the server holds
                    // them, and the boxes after it would expire unread behind it. Like one its writer took back: the
                    // message it was part of cannot end, nothing of it is held, and the channel goes on.
                    Err(_) if cap.signed(&record) => {
                        log::warn!("mail: a box of a conversation does not open; skipped");
                        partial = Partial::default();
                        run.clear();
                        None
                    }
                    // Not what its writer wrote (the server, or the network, changed it): nothing moves.
                    Err(_) => return Err(()),
                },
            };
            let (message, tail) = message.unzip();
            // The first box of the message this box ends, if it ends one; nothing is left begun then.
            let first = first_box;
            if partial.0.is_empty() {
                first_box = None;
            }
            // The mail is stored before the channel moves past its last box: a crash in between reads the box again.
            // A box that brought nothing but a receipt: nothing to store but the receipt itself.
            let only_receipt = message.as_ref().is_some_and(|m| m.is_empty()) && tail.as_ref().is_some_and(|tail| receipts::is_receipt(tail));
            let whole = message.is_some();
            // A ticket: its mail is elsewhere, in pieces ([`parcels`]). Noted before the channel moves past it, and
            // nothing of it is held, nor any receipt owed, until the pieces have been had and opened.
            let ticket = message.as_ref().is_some_and(|message| parcels::is_ticket(message));
            if let (Some(message), Some(first)) = (message, first) {
                if ticket {
                    self.note_parcel(conversation, first, &message, &run, server_now).await.map_err(|_| ())?;
                } else {
                    stored += usize::from(self.take_message(conversation, first, message, senders, server_now).await?);
                }
            }
            if let Some(tail) = tail {
                self.keep_receipt(me, peer, &tail).await.map_err(|_| ())?;
            }
            // Held from here on, if it reads back as stored: after the mail and the receipt behind it are kept.
            if let (true, true, false, Some(first)) = (held, whole, ticket, first) {
                self.hold_boxes(me, first, &run, only_receipt, server_now).await.map_err(|_| ())?;
            }
            if partial.0.is_empty() {
                run.clear();
            }
            cap.advance();
            let step = Reading {
                read_cap: Zeroizing::new(cap.to_bytes().to_vec()),
                partial: partial.0.clone(),
                first_box,
                run: run.clone(),
            };
            self.store.with(move |s| s.conversation_read_step(&me, &peer, period, &step)).await.map_err(|_| ())?;
        }
        if let (true, Some((news, _))) = (whole, news) {
            // Only now, with everything read stored: an app closed half way finds the old mark and reads again.
            let (at, until) = (cap.to_bytes(), news.until);
            let _ = self.store.with(move |s| s.conversation_news_until(&me, &peer, period, at.as_ref(), until)).await;
        }
        Ok((stored, whole))
    }

    /// Notes as held the message that began at box `first` and takes the boxes `run`, if the mail it brought reads
    /// back as stored (`only_receipt`: it brought none, and its receipt is kept). Anything else stays on the server.
    async fn hold_boxes(
        &self,
        me: [u8; 32],
        first: [u8; 32],
        run: &[u8],
        only_receipt: bool,
        server_now: Option<u64>,
    ) -> Result<(), StoreError> {
        // All of its boxes, from the first one: one begun before the setting was on is left alone.
        if run.get(..32) != Some(&first[..]) {
            return Ok(());
        }
        let Ok(id) = <[u8; 16]>::try_from(&first[..16]) else { return Ok(()) };
        let unit = Unit { kind: BOXED, addr_key: me, id };
        let (run, at, now) = (run.to_vec(), server_now.and_then(|t| i64::try_from(t).ok()), self.now());
        self.store
            .with(move |s| {
                if only_receipt || s.verify_message(&me, &unit.name())? {
                    s.hold(&unit, Some(&run), at, now)?;
                }
                Ok(())
            })
            .await
    }

    /// A whole message read from a conversation: the wrapper of a mail from its correspondent. Stored like a
    /// mail downloaded from the mailbox (the sender looked up and its signature checked); its note is taken if the
    /// sender checks out. `true` if a new mail was stored. Anything else in a channel is dropped.
    async fn take_message(
        &self,
        conversation: &Conversation,
        first_box: [u8; 32],
        message: Zeroizing<Vec<u8>>,
        senders: &dyn SenderDirectory,
        server_now: Option<u64>,
    ) -> Result<bool, ()> {
        let Some((note, mail)) = unwrap(&message) else { return Ok(false) };
        let Some(declared) = inbox::declared_sender(mail) else { return Ok(false) };
        if declared.addr_key != conversation.peer_key {
            return Ok(false);
        }
        let (me, peer) = (conversation.addr_key, conversation.peer_key);
        let answer = senders.resolve_sender(&declared.addr_key, &declared.address).await;
        let now = local_now();
        let received_at = server_now.and_then(|t| i64::try_from(t).ok()).unwrap_or(now);
        let mail = Zeroizing::new(mail.to_vec());
        let settled = self
            .store
            .with(move |s| {
                // An address abandoned meanwhile takes no more mail.
                let Some(address) = s.get_address(&me)? else { return Ok(None) };
                // Only somebody an installation of ours wrote to has the channel this came by.
                s.conversation_both_ways(&me, &peer)?;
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
}

#[cfg(test)]
mod tests;
