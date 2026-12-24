//! Long mail as parcels, on the sending side (only while «Casilleros privados» is on, to
//! a correspondent whose channel we hold, on a server that has the store). The format is `crate::parcel`; what the
//! reader does, `crate::mail::channels::parcels`.
//!
//! A mail too long for the boxes of its conversation is sealed with a key made for it, cut in pieces, and the pieces
//! are left in the server's store; then a ticket goes through the conversation's boxes, as a mail of one box.
//!
//! - **One parcel per recipient**, each with its own seed: two recipients of one mail fetch nothing in common, and
//!   one of them erasing its parcel takes nothing from the other. It costs what today's envelopes cost: the mail goes
//!   up once for each.
//! - **One stamp per mail and recipient**: the one the ticket's box spends. The pieces bring the proof of work.
//! - **The pieces first, the ticket last.** A reader never holds a ticket whose pieces were not all taken by the
//!   server. The ticket's box is a write like any other: it waits for a moment of the cover traffic's pace and for its
//!   round.
//! - **The pieces do not wait for the pace.** A moment of the pace is a request of a box's size, 20 seconds apart
//!   on average: thirteen pieces of 2 MiB would take some five minutes of everybody's moments and look like nothing
//!   else there. They go [`PIECES_AT_ONCE`] at a time, in random order, each after a short random wait and on a Tor
//!   circuit of its own, while the boxes of other mails keep their moments (up to `paced::AT_ONCE` mails go at once).
//!   Whoever watches the connection sees a large upload, as it does today when a long mail goes to a mailbox.
//! - **Cut and gone on with.** The seed and the pieces the server already has are kept (`crate::store::parcels`). The
//!   mail is signed again with the same bytes at each try, so the same seed makes the same pieces under the same
//!   names: a try after a failure, or after the app was closed or locked, sends only what is missing. If what would
//!   be sealed is not the same bytes, or the upload began longer ago than [`BEGIN_AGAIN`], it starts again with a new
//!   seed and the old pieces are erased.
//! - **No store, or a full one**: the mail waits, with what went up, and goes on from there ([`super::held`]); it never
//!   goes to the recipient's mailbox for that. Only the operator's notice sends it there
//!   (`crate::mail::detour`), and then what went up is erased. The copy for our own address does go whole in its batch.
//! - **Nothing is erased once the ticket is delivered**: from then on the parcel is its reader's to erase.

use futures::StreamExt;
use sha2::{Digest, Sha256};

use super::super::channels::parcels::{PIECES_AT_ONCE, shuffled, ticket_message};
use super::super::random_between;
use super::*;
use crate::parcel::Ticket;
use zeroize::Zeroizing;

/// An upload begun longer ago than this starts again: the pieces are kept a day longer than the box of their ticket,
/// and must not be much older than it.
const BEGIN_AGAIN: i64 = 12 * 3600;
/// One that seems to begin later than now, by this much at most, goes on: the clock was set back a little meanwhile.
const CLOCK_BACK: i64 = 3600;

/// The place of a sent mail's own copy among its parcels going up (`store::parcels`): recipients are 0 to 9.
pub(super) const COPY_POSITION: u8 = u8::MAX;

/// What came of the parcel of a long mail's copy ([`Outbox::copy_parcel`]).
pub(super) enum CopyParcelUp {
    /// The server has every piece: its row in `parcel_out` and its ticket, for the batch.
    Ready(i64, Zeroizing<[u8; crate::parcel::TICKET_LENGTH]>),
    /// No store for parcels on the server, or no room in it: the copy goes in the batch, whole, as before.
    NoStore,
    /// Something failed: what went up is kept for the next try.
    Failed,
}

/// What came of sending the pieces.
enum Uploaded {
    /// The server has them all.
    Whole,
    /// It has no store for them, or no room, as it answered: a mail waits, a copy goes whole.
    NoStore(HttpResponse),
    /// Something failed: the answer that says so. What went is kept for the next try.
    Failed(std::result::Result<HttpResponse, TransportError>),
}

impl Outbox {
    /// Sends `wrapped` to `peer` as a parcel: its pieces to the server's store, then its ticket through the boxes of
    /// the channel `peer` gave `from`. `None`: nothing went out (no channel, or it could not be noted here). Otherwise
    /// what the server answered and to which of the two: the `200` of the ticket's box, or what failed (a retry goes
    /// on from there).
    pub(super) async fn send_parcel(
        &self,
        channels: &Channels,
        key: (i64, u8),
        (from, peer): (&[u8; 32], &[u8; 32]),
        auth_seed: &[u8; 32],
        wrapped: &[u8],
        turn: &mut Turn,
    ) -> Option<(Lane, std::result::Result<HttpResponse, TransportError>)> {
        // Before anything goes up: is there a box to put the ticket in.
        match channels.place(*from, *peer).await.ok()? {
            Placing::At(_) => {}
            Placing::Unknown => return None,
            Placing::Later => return Some((Lane::Boxes, Err(TransportError::Interrupted))),
        }
        let (row, ticket, done) = self.parcel_begun(key, wrapped).await?;
        match self.upload(channels, row, &ticket, &done, wrapped).await {
            Uploaded::Whole => {}
            Uploaded::NoStore(answer) => return Some((Lane::Parcels, Ok(answer))),
            Uploaded::Failed(answer) => return Some((Lane::Parcels, answer)),
        }
        if done.contains(&0) {
            // The store answers: the long mail that waited for it goes, whatever comes of this one's ticket.
            self.bring_forward(self.held.taken(Lane::Parcels, key)).await;
        }
        let answer = self.write_boxes(channels, (from, peer), auth_seed, &ticket_message(&ticket), turn).await?;
        if answer.as_ref().is_ok_and(|taken| taken.status == 200) {
            let _ = self.store.with(move |s| s.parcel_out_finish(row)).await;
        }
        Some((Lane::Boxes, answer))
    }

    /// The copy of the long mail `sent_id` to our own address, `mail` as it was signed: its pieces to the
    /// server's store, as a mail's parcel, so the batch of copies carries only its ticket and the copy costs no stamp
    /// of its own (the batch's one). Resumed with the same seed after a failure, like any parcel. Only the pieces go
    /// here: the ticket rides the batch, at the batch's moment.
    pub(super) async fn copy_parcel(&self, channels: &Channels, sent_id: i64, mail: &[u8]) -> CopyParcelUp {
        let key = (sent_id, COPY_POSITION);
        let Some((row, ticket, done)) = self.parcel_begun(key, mail).await else { return CopyParcelUp::Failed };
        match self.upload(channels, row, &ticket, &done, mail).await {
            Uploaded::Whole => CopyParcelUp::Ready(row, ticket.to_bytes()),
            Uploaded::NoStore(_) => {
                let _ = self.store.with(move |s| s.parcel_out_abandon(key.0, key.1)).await;
                CopyParcelUp::NoStore
            }
            Uploaded::Failed(_) => CopyParcelUp::Failed,
        }
    }

    /// The parcel of that recipient: the one begun before, if it is for these very bytes and not too old, or a new
    /// one. Its row, its ticket and which pieces the server already has.
    async fn parcel_begun(&self, key: (i64, u8), wrapped: &[u8]) -> Option<(i64, Ticket, Vec<u8>)> {
        let digest: [u8; 32] = Sha256::digest(wrapped).into();
        let (now, length) = (local_now(), wrapped.len());
        let kept = self.store.with(move |s| s.parcel_out(key.0, key.1)).await.ok()?;
        if let Some(kept) = kept
            && kept.digest == digest
            && kept.length == length
            && (-CLOCK_BACK..BEGIN_AGAIN).contains(&now.saturating_sub(kept.begun_at))
            && let Some(ticket) = Ticket::with_seed(*kept.seed, length)
            && kept.done.len() == ticket.pieces() as usize
        {
            return Some((kept.id, ticket, kept.done));
        }
        let ticket = Ticket::new(length)?;
        let (seed, pieces) = (zeroize::Zeroizing::new(*ticket.seed()), ticket.pieces());
        let row = self.store.with(move |s| s.parcel_out_begin(key, &seed, length, &digest, pieces, now)).await.ok()?;
        Some((row, ticket, vec![0; pieces as usize]))
    }

    /// Sends the pieces the server does not have yet.
    async fn upload(&self, channels: &Channels, row: i64, ticket: &Ticket, done: &[u8], wrapped: &[u8]) -> Uploaded {
        let missing = shuffled((0..ticket.pieces()).filter(|&index| done.get(index as usize) != Some(&1)).collect());
        let gap = channels.config().parcel_gap;
        let mut sent = futures::stream::iter(missing)
            .map(|index| async move {
                tokio::time::sleep(random_between(gap.0, gap.1)).await;
                // Sealed when its turn comes: only the pieces on their way are in memory, not the parcel twice.
                let answer = match ticket.seal_piece(index, wrapped) {
                    Some(piece) => self.client.parcel_put(&ticket.name(index), bytes::Bytes::from(piece)).await,
                    None => Err(TransportError::Interrupted),
                };
                (index, answer)
            })
            .buffer_unordered(PIECES_AT_ONCE);
        let mut outcome = Uploaded::Whole;
        while let Some((index, answer)) = sent.next().await {
            match answer {
                // Taken now, or before (a try whose answer was lost): the server has it.
                Ok(HttpResponse { status: 200 | 409, .. }) => {
                    if self.store.with(move |s| s.parcel_out_done(row, index)).await.is_err() {
                        log::warn!("mail: a piece sent could not be noted; it goes again at the next try");
                    }
                }
                // No such store (a server from before parcels), no room in it, or pieces it does not take.
                Ok(answer @ HttpResponse { status: 404 | 405 | 507 | 400 | 413, .. }) => {
                    outcome = Uploaded::NoStore(answer);
                    break;
                }
                other => {
                    if matches!(outcome, Uploaded::Whole) {
                        outcome = Uploaded::Failed(other);
                    }
                }
            }
        }
        outcome
    }
}
