//! Long mail as parcels, on the reading side (the format is `crate::parcel`, the store on
//! the server `apps/server/src/boxes/parcels.ts`, the sending side `crate::mail::send::parcels`).
//!
//! **What comes by the channel** is a ticket, in a box like any short mail: `"nightmail:e2e" ‖ 0x07 ‖ ticket`. The
//! mail itself (the wrapper a channel always carries, with its note) is in the parcel.
//!
//! - **Noted first.** The ticket is kept, with the boxes it came in, before the channel moves past them: an app
//!   closed right after still knows it has a parcel to fetch.
//! - **Fetched apart from the channel**, at each reading: the pieces still missing, a few at a time, in random order,
//!   each after a short random wait and on a Tor circuit of its own; not at the moments of the cover traffic, whose
//!   requests are all of a box's size. Each piece is opened as it comes and kept, so a download cut half way (the
//!   network, the app closed or locked) goes on with what is missing.
//! - **Whole or nothing.** The mail is handed on, exactly as one read from boxes, only when every piece has opened
//!   under the ticket. Until then no receipt is owed for it and nothing of it is noted as held: a parcel damaged, cut,
//!   out of order or not there yet is never acknowledged and never erased. It is asked for again, less and less often,
//!   until the server's time for it is over; its writer is then told it was not delivered, as for any mail.
//! - **Erased with its box.** When the box of the ticket may leave the server (every installation of ours holds the
//!   mail, or a week has passed since the first download: `crate::store::held`), the pieces are erased first and then
//!   the box is collected. With that setting off nothing is erased, and every installation finds the parcel until it
//!   expires. An installation that reads the ticket after another erased the parcel finds its pieces gone, and stops.
//! - **Copies of long sent mail**: a batch of sent copies to our own address carries a ticket for each long
//!   mail (`store::parcels`, `copy_of`). Its parcel is fetched here like any other, and its mail goes back to
//!   «Enviados» as a member of its copy envelope ([`Channels::take_copy`]). Its pieces are erased once the envelope
//!   has left the server (by the rule of `crate::store::held`), by the installation that deleted it.
//! - **What a writer left behind**: the pieces of a parcel whose ticket never went (its mail was deleted, the server
//!   filled up half way, the upload was begun again) are erased by the app that sent them, here, a few at each reading.

use futures::StreamExt;
use zeroize::Zeroizing;

use super::super::client::PieceAnswer;
use super::super::e2e::{self, SenderRecord};
use super::super::inbox::SenderDirectory;
use super::super::{random_below, random_between};
use super::Channels;
use crate::parcel::Ticket;
use crate::store::{Conversation, ParcelIn, StoreError, Unit};

/// The byte after the e2e magic of a ticket: no mail version, copy, batch or wrapper takes it.
pub const TICKET: u8 = 0x07;
/// Parcels fetched in one reading of the channels.
const PARCELS_PER_READING: u32 = 2;
/// Pieces of one parcel asked for, or sent, at once: each is held in memory while it goes.
pub(crate) const PIECES_AT_ONCE: usize = 3;
/// A parcel that could not be had is not left unasked for longer than this.
const LONGEST_WAIT: i64 = 6 * 3600;
/// Abandoned parcels of ours erased in one reading (and as many of copy envelopes that left the server).
const ERASED_PER_READING: u32 = 2;
/// When a repack that the copy of a long mail fetched from its parcel makes due goes, if its mailbox has no batch
/// waiting: the window of «Privado» (`mail::sent_copies`).
const COPY_REPACK: (std::time::Duration, std::time::Duration) =
    (std::time::Duration::from_secs(60), std::time::Duration::from_secs(10 * 60));

/// The message a ticket travels as.
pub fn ticket_message(ticket: &Ticket) -> Zeroizing<Vec<u8>> {
    let mut message = Zeroizing::new(Vec::with_capacity(e2e::MAGIC.len() + 1 + crate::parcel::TICKET_LENGTH));
    message.extend_from_slice(e2e::MAGIC);
    message.push(TICKET);
    message.extend_from_slice(ticket.to_bytes().as_ref());
    message
}

/// Whether a message read from a channel is a ticket, of whatever version.
pub fn is_ticket(message: &[u8]) -> bool {
    message.starts_with(e2e::MAGIC) && message.get(e2e::MAGIC.len()) == Some(&TICKET)
}

/// The ticket of a message ([`is_ticket`]); `None` for one this app cannot use (a later version).
pub fn ticket_of(message: &[u8]) -> Option<Ticket> {
    is_ticket(message).then(|| Ticket::from_bytes(&message[e2e::MAGIC.len() + 1..])).flatten()
}

/// `0..count` in a random order.
pub(crate) fn shuffled(mut items: Vec<u32>) -> Vec<u32> {
    for i in (1..items.len()).rev() {
        let j = usize::try_from(random_below(i as u64 + 1)).unwrap_or(0);
        items.swap(i, j);
    }
    items
}

enum Fetched {
    /// Every piece opened and the mail was handed on; `true` if it was stored as a new one.
    Whole(bool),
    /// Its pieces are gone from the server.
    Lost,
    /// Not all of it could be had now.
    Later,
}

impl Channels {
    /// Keeps the ticket read at the box `first_box` of `conversation`, which came in the boxes `run`.
    pub(super) async fn note_parcel(
        &self,
        conversation: &Conversation,
        first_box: [u8; 32],
        message: &[u8],
        run: &[u8],
        server_now: Option<u64>,
    ) -> Result<(), StoreError> {
        // A version this app does not know: the box is left as it is, for one that does.
        let Some(ticket) = ticket_of(message) else {
            log::warn!("mail: a parcel's ticket of a version this app does not know was left alone");
            return Ok(());
        };
        let (me, peer, now) = (conversation.addr_key, conversation.peer_key, self.now());
        let (ticket, run) = (ticket.to_bytes(), Zeroizing::new(run.to_vec()));
        let at = server_now.and_then(|t| i64::try_from(t).ok());
        self.store.with(move |s| s.parcel_note((&me, &peer), &first_box, ticket.as_ref(), &run, at, now)).await.map(drop)
    }

    /// Fetches the parcels whose tickets were read, a few at each reading. Returns the new mails stored.
    pub(super) async fn fetch_parcels(&self, senders: &dyn SenderDirectory, server_now: Option<u64>) -> usize {
        let now = self.now();
        let wanted = self.store.with(move |s| s.parcels_wanted(now, PARCELS_PER_READING)).await.unwrap_or_default();
        let mut stored = 0;
        for parcel in wanted {
            let (id, tries) = (parcel.id, parcel.tries);
            match self.fetch_parcel(parcel, senders, server_now).await {
                Fetched::Whole(new) => stored += usize::from(new),
                Fetched::Lost => log::warn!("mail: a parcel's pieces are gone from the server; its mail cannot be had"),
                Fetched::Later => {
                    let base = i64::try_from(self.config.parcel_again.as_secs()).unwrap_or(i64::MAX);
                    let wait = base.saturating_mul(1 << tries.min(20)).min(LONGEST_WAIT);
                    let next = self.now().saturating_add(wait);
                    let _ = self.store.with(move |s| s.parcel_later(id, next)).await;
                    log::info!("mail: a parcel could not be had whole now; asked for again later");
                }
            }
        }
        stored
    }

    async fn fetch_parcel(&self, parcel: ParcelIn, senders: &dyn SenderDirectory, server_now: Option<u64>) -> Fetched {
        let id = parcel.id;
        let Some(ticket) = Ticket::from_bytes(&parcel.ticket) else {
            let _ = self.store.with(move |s| s.parcel_lost(id)).await;
            return Fetched::Lost;
        };
        let missing = shuffled((0..ticket.pieces()).filter(|index| !parcel.have.contains(index)).collect());
        let (gap, ticket) = (self.config.parcel_gap, &ticket);
        let mut asked = futures::stream::iter(missing)
            .map(|index| async move {
                tokio::time::sleep(random_between(gap.0, gap.1)).await;
                (index, self.client.parcel_get(&ticket.name(index), ticket.piece_size(index)).await)
            })
            .buffer_unordered(PIECES_AT_ONCE);
        let (mut gone, mut whole) = (false, true);
        while let Some((index, answer)) = asked.next().await {
            let opened = match answer {
                Ok(PieceAnswer::Piece(piece)) => ticket.open_piece(index, &piece).ok(),
                Ok(PieceAnswer::Gone) => {
                    gone = true;
                    None
                }
                // Not there (yet, or any more), or the server could not be asked.
                Ok(PieceAnswer::Absent) | Err(_) => None,
            };
            // Not what its writer sealed for this place (changed, or another piece's bytes): not kept.
            let kept = match opened {
                Some(plain) => self.store.with(move |s| s.parcel_piece_keep(id, index, &plain)).await.is_ok(),
                None => false,
            };
            whole &= kept;
        }
        drop(asked);
        if gone {
            let _ = self.store.with(move |s| s.parcel_lost(id)).await;
            return Fetched::Lost;
        }
        if !whole {
            return Fetched::Later;
        }
        let length = ticket.length();
        let Ok(message) = self.store.with(move |s| s.parcel_whole(id, length)).await else { return Fetched::Later };
        if message.len() != length {
            return Fetched::Later;
        }
        if let Some(server_id) = parcel.copy_of.clone() {
            return self.take_copy(&parcel, server_id, message, senders, server_now).await;
        }
        let (me, first) = (parcel.addr_key, parcel.first_box);
        let conversation = Conversation { addr_key: me, peer_key: parcel.peer_key, peer_offer: None };
        let Ok(new) = self.take_message(&conversation, first, message, senders, server_now).await else {
            return Fetched::Later;
        };
        // Held from here on, if the mail reads back as stored: only then may its box, and its pieces, ever be deleted.
        if !parcel.run.is_empty() && self.holds().await && self.hold_boxes(me, first, &parcel.run, false, server_now).await.is_err() {
            return Fetched::Later;
        }
        if self.store.with(move |s| s.parcel_handed_on(id)).await.is_err() {
            return Fetched::Later;
        }
        Fetched::Whole(new)
    }

    /// The long mail of a copy envelope of ours, fetched whole from its parcel: checked against our own key
    /// in the registry, as any mail, and back in «Enviados» as a member of its envelope, which may then be held.
    async fn take_copy(
        &self,
        parcel: &ParcelIn,
        server_id: String,
        message: Zeroizing<Vec<u8>>,
        senders: &dyn SenderDirectory,
        server_now: Option<u64>,
    ) -> Fetched {
        let (id, me) = (parcel.id, parcel.addr_key);
        let lost = || async move {
            log::warn!("sent copies: the parcel of a long mail's copy holds something else; it cannot be had");
            let _ = self.store.with(move |s| s.parcel_lost(id)).await;
            Fetched::Lost
        };
        let Some(message_id) = parcel.copy_message_id() else { return lost().await };
        let Ok(Some(address)) = self.store.with(move |s| s.get_address(&me)).await else { return Fetched::Later };
        let auth_public = match senders.resolve_sender(&me, &address.display).await {
            Ok(SenderRecord::Key(key)) => key,
            Ok(SenderRecord::Refused) => return lost().await,
            Ok(SenderRecord::NotYetRegistered) | Err(_) => return Fetched::Later,
        };
        let mail = e2e::open_own_mail(&message, &me, &auth_public).filter(|mail| mail.message_id == message_id);
        let Some(entry) = mail.as_ref().and_then(|mail| crate::mail::sync::copy_entry(mail, me)) else {
            return lost().await;
        };
        drop(mail);
        let now = self.now();
        // A repack it may need goes in the window of «Privado»: this side does not know the privacy mode.
        let due = now.saturating_add(i64::try_from(random_between(COPY_REPACK.0, COPY_REPACK.1).as_secs()).unwrap_or(0));
        let envelope = server_id.clone();
        let Ok(restored) = self.store.with(move |s| s.copy_parcel_arrived(&me, &envelope, &entry, now, due)).await else {
            return Fetched::Later;
        };
        if self.holds().await {
            let at = server_now.and_then(|t| i64::try_from(t).ok());
            let held = self.store.with(move |s| s.hold_copy_envelope(&me, &server_id, at, now)).await;
            log::info!(
                "sent copies: a long mail's copy fetched from its parcel; its envelope {}",
                if matches!(held, Ok(true)) { "is held here" } else { "is not held yet" }
            );
        }
        if self.store.with(move |s| s.parcel_handed_on(id)).await.is_err() {
            return Fetched::Later;
        }
        if restored.is_some() {
            self.changed.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        Fetched::Whole(false)
    }

    /// Erases from the server the pieces of the parcel whose ticket came in the held unit `unit`, if it is one.
    /// `false`: some piece could not be erased now, and its box is left for the next time too.
    pub(super) async fn erase_parcel_of(&self, unit: &Unit) -> bool {
        let (addr_key, name) = (unit.addr_key, unit.id);
        let ticket = match self.store.with(move |s| s.parcel_of_unit(&addr_key, &name)).await {
            Ok(Some(ticket)) => ticket,
            Ok(None) => return true,
            Err(_) => return false,
        };
        let Some(ticket) = Ticket::from_bytes(&ticket) else { return true };
        self.erase(&ticket).await
    }

    /// Erases every piece of `ticket`'s parcel; one that is not there counts as erased.
    async fn erase(&self, ticket: &Ticket) -> bool {
        let mut gone = true;
        for index in shuffled((0..ticket.pieces()).collect()) {
            gone &= self.client.parcel_erase(&ticket.name(index), &ticket.erase_secret(index)).await.unwrap_or(false);
        }
        gone
    }

    /// Erases what the server has of the parcels this app began and will not go on with. All of their pieces are
    /// asked for, not only the ones known to be there: one may have got there just before the app was closed.
    pub(super) async fn erase_abandoned(&self) {
        // The parcels of copy envelopes that left the server: nobody fetches them any more.
        let gone = self.store.with(|s| s.copy_parcels_to_erase(ERASED_PER_READING)).await.unwrap_or_default();
        for (id, ticket) in gone {
            let erased = match Ticket::from_bytes(&ticket) {
                Some(ticket) => self.erase(&ticket).await,
                None => true,
            };
            if erased {
                let _ = self.store.with(move |s| s.copy_parcel_erased(id)).await;
            }
        }
        let Ok(abandoned) = self.store.with(|s| s.parcels_abandoned(ERASED_PER_READING)).await else { return };
        for parcel in abandoned {
            let id = parcel.id;
            let erased = match Ticket::with_seed(*parcel.seed, parcel.length) {
                Some(ticket) => self.erase(&ticket).await,
                None => true,
            };
            if erased {
                let _ = self.store.with(move |s| s.parcel_out_finish(id)).await;
            }
        }
    }
}
