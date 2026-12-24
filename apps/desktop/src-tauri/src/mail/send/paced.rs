//! Sending at the pace of the cover traffic.
//!
//! With the setting off a mail goes as `super` says: the first envelope after a short wait, the others 5-60 s later.
//! With it on, an envelope to a public mailbox waits for a moment of the same pace as the writes to the boxes
//! ([`crate::mail::cover`]: 20 seconds apart on average, 1 s to 100 s), in the same queue, so that the moment it
//! goes at says nothing of when the user pressed «Enviar». **That moment takes the place of the waits above**, it is
//! not added to them: no wait before the first one, no 5-60 s between the others. The copies of sent mail keep their
//! own moment, hours away at most and drawn for another reason, and then take one of the pace as well.
//!
//! - **The store is the queue.** [`Outbox::send`] stores the mail with every recipient due now and returns at once
//!   (`queued`: nothing has gone out); so does [`Outbox::retry`]. The session's loop then takes a moment
//!   ([`Outbox::turn`]), and only then looks for who goes ([`Outbox::claim`]) and delivers it
//!   ([`Outbox::deliver_claimed`]). A recipient keeps its place until the server's answer is stored, so an app closed
//!   at any point sends it at the next opening: the same mail, with the same `Message-ID`, which its recipient's app
//!   keeps once even if an answer was lost.
//! - **Everything is made when the moment comes**: the recipient is looked up, the mail is sealed, the stamp is taken
//!   and the proof of work is asked for then, so none of them grows old in the queue. A box's write does the same.
//! - **A large envelope holds nobody back.** The pace gives its moments whatever is still going up, and up to
//!   [`AT_ONCE`] messages go at once. Of one message, one recipient at a time.
//! - **How long it takes**: 20 seconds on average for one recipient, some three minutes for ten, and as many more as writes wait
//!   before it (a mail in four boxes takes four moments).
//!
//! What is still seen of an envelope: its size (a box is always 4 KiB, an envelope is as large as its mail), and, by
//! the server, the mailbox it is for.

use futures::stream::{FuturesUnordered, StreamExt as _};

use super::*;

/// Messages delivered at the same time at most: each holds its mail in memory.
const AT_ONCE: usize = 4;
/// A recipient whose delivery could not even begin (no Tor, the registry not read yet) goes again after this long.
const AGAIN: (std::time::Duration, std::time::Duration) =
    (std::time::Duration::from_secs(60), std::time::Duration::from_secs(180));

/// The messages being delivered, and who is told when there may be something new to deliver.
#[derive(Default)]
pub(super) struct Deliveries {
    pub(super) changed: tokio::sync::Notify,
    busy: Mutex<std::collections::HashSet<i64>>,
}

impl Deliveries {
    fn busy(&self) -> std::sync::MutexGuard<'_, std::collections::HashSet<i64>> {
        self.busy.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A recipient whose turn has come. Until it is dropped, no other recipient of its message is taken.
pub struct Claim {
    sent_id: i64,
    position: u8,
    turn: Turn,
    deliveries: Arc<Deliveries>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.deliveries.busy().remove(&self.sent_id);
        self.deliveries.changed.notify_one();
    }
}

/// What there is to deliver ([`Outbox::waiting`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Waiting {
    /// A recipient can take the next moment.
    Now,
    /// Nobody now; the soonest one after, if it is known (local Unix seconds).
    Later(Option<i64>),
}

impl Outbox {
    /// Whether mail waits for the moments of the cover traffic: the boxes on (always, in the app).
    pub fn paced(&self) -> bool {
        self.channels.as_ref().is_some_and(|channels| channels.enabled()) && self.client.has_pace()
    }

    /// Whether something could go out now: the pace gives moments, and the server can be reached (Tor is ready).
    pub async fn can_go(&self) -> bool {
        self.client.pace_runs() && self.client.reachable().await
    }

    /// The next moment of the pace. Not granted if the pace stops meanwhile (a lock, the setting turned off).
    pub async fn turn(&self) -> Turn {
        self.client.turn().await
    }

    /// Whether a recipient is due at `now` and can go: none of its message is going, nor [`AT_ONCE`] messages.
    pub async fn waiting(&self, now: i64) -> Result<Waiting> {
        let (due, next) = self.due(now).await?;
        let busy = self.deliveries.busy();
        let free = busy.len() < AT_ONCE && due.iter().any(|d| !busy.contains(&d.sent_id));
        Ok(if free { Waiting::Now } else { Waiting::Later(next.filter(|&at| at > now)) })
    }

    /// Who goes with the moment `turn`: the recipient due for longest, of a message none of whose recipients is
    /// going. None: it was deleted meanwhile, or somebody else took it.
    pub async fn claim(&self, turn: Turn) -> Result<Option<Claim>> {
        let (due, _) = self.due(local_now()).await?;
        let mut busy = self.deliveries.busy();
        let Some(next) = due.iter().find(|d| !busy.contains(&d.sent_id)) else { return Ok(None) };
        busy.insert(next.sent_id);
        let (sent_id, position) = (next.sent_id, next.position);
        Ok(Some(Claim { sent_id, position, turn, deliveries: Arc::clone(&self.deliveries) }))
    }

    /// Delivers `claim`. Its recipient stays `queued` and due until the server's answer is stored; one whose
    /// delivery could not begin goes again a little later.
    pub async fn deliver_claimed(&self, ctx: &impl SendContext, mut claim: Claim) {
        let (id, position) = (claim.sent_id, claim.position);
        let mut way = Way { turn: std::mem::take(&mut claim.turn), keeps_place: true };
        if self.deliver_at(ctx, id, position, &mut way).await.is_err() {
            log::warn!("mail: an envelope did not go at its moment; it goes a little later");
            let _ = self.again_later(id, position, "its delivery could not begin").await;
        }
    }

    /// Nothing of recipient `position` went out, because of `why` (for the log): it keeps waiting, for a later moment.
    pub(super) async fn again_later(&self, id: i64, position: u8, why: &str) -> Result<()> {
        let after = crate::mail::random_between(AGAIN.0, AGAIN.1).as_secs();
        log::info!("send: mail {id} recipient {position} tried again in {after} s ({why})");
        let at = local_now().saturating_add(i64::try_from(after).unwrap_or(i64::MAX));
        Ok(self.store.with(move |s| s.set_recipient_due(id, position, at)).await?)
    }

    /// «Enviar ahora y cerrar»: every recipient still waiting goes now, its moment come or not (also one put off a
    /// little after a try that could not begin, or while its key is not published yet), a few messages at a time
    /// ([`AT_ONCE`]) and each recipient tried once: one that fails again keeps its place for the next opening. Without
    /// waits only where the pace does not run (behind the lock screen, where the app calls it).
    pub async fn deliver_all_now(&self, ctx: &impl SendContext) {
        let now = local_now();
        // Also what waits for the server: one mail of each way asks again, and if it is still down the rest wait on.
        self.held.reopen();
        let Ok(waiting) = self.store.with(|s| s.due_deliveries(i64::MAX)).await else { return };
        let later: Vec<(i64, u8)> = waiting.iter().filter(|d| d.due_at > now).map(|d| (d.sent_id, d.position)).collect();
        let moved = move |s: &crate::store::LocalStore| later.iter().try_for_each(|&(id, p)| s.set_recipient_due(id, p, now));
        if self.store.with(moved).await.is_err() {
            log::warn!("mail: the mail waiting could not be moved up; it goes at its moment");
        }
        let mut tries = waiting.len();
        let mut going = FuturesUnordered::new();
        loop {
            while going.len() < AT_ONCE && tries > 0 {
                let Ok(Some(claim)) = self.claim(Turn::default()).await else { break };
                tries -= 1;
                going.push(self.deliver_claimed(ctx, claim));
            }
            if going.next().await.is_none() {
                break;
            }
        }
    }

    /// Behind the lock screen, where the pace does not run: what was already waiting for its turn goes at random
    /// moments of about `within`, instead of all at once or not at all. Ends when nothing is due or `locked` says no
    /// (an unlock: the session's loop goes on); what was already going is waited for.
    pub async fn deliver_behind_lock(
        &self,
        ctx: &impl SendContext,
        within: std::time::Duration,
        locked: impl Fn() -> bool,
    ) {
        let count = self.due(local_now()).await.map_or(0, |(due, _)| due.len());
        let gap = within * 2 / u32::try_from(count.max(1)).unwrap_or(u32::MAX).saturating_add(1);
        let mut going = FuturesUnordered::new();
        while locked() && self.due(local_now()).await.is_ok_and(|(due, _)| !due.is_empty()) {
            let pause = tokio::time::sleep(crate::mail::random_between(std::time::Duration::ZERO, gap));
            tokio::pin!(pause);
            loop {
                tokio::select! {
                    () = &mut pause => break,
                    Some(()) = going.next() => {}
                }
            }
            if locked()
                && self.waiting(local_now()).await == Ok(Waiting::Now)
                && let Ok(Some(claim)) = self.claim(Turn::default()).await
            {
                going.push(self.deliver_claimed(ctx, claim));
            }
        }
        while going.next().await.is_some() {}
    }
}
