//! «Subir todo ahora», in the «Privacidad» card: everything this
//! profile still has waiting to go up, uploaded within about a minute, for a user about to move to another computer.
//! In both privacy modes.
//!
//! - Not all at once: each mailbox with anything a restore would miss gets a moment of its own, at random between 10
//!   seconds and 1 minute after the press ([`UploadWindow`]), whole seconds and never two the same
//!   ([`upload_moments`]), so no two deliveries go at the same instant.
//! - At its moment a mailbox uploads its batch of sent copies, every copy however young and even one waiting after a
//!   failure (`Outbox::deliver_whole_batch`, piece after piece, a few at most), then its read and delete marks, those
//!   set ahead too (`push_marks` with no age limit, again while some are left, a few times at most). After it the
//!   session's copies keep their usual gap.
//! - The moments are kept in the store (`LocalStore::upload_plan`), and each mailbox leaves the plan once its turn is
//!   over, with whether it left anything behind and whether the server asked to wait: the card says how the run ended
//!   from that, not from what else waits meanwhile.
//! - A lock does not stop it: it goes on behind the lock screen like the lock's own work, and the lock waits for it
//!   before the session closes. In «Máxima privacidad» no turn starts later than the lock's limit after the lock
//!   (`ModeTimings::lock_work_max`); the rest stays in the plan. An exit or a profile switch stops it. The next opening
//!   or unlock takes the rest up again, with new moments in the same window, after the mailboxes were fetched; so does
//!   a press, if nothing runs it.
//! - Meanwhile the plan's mailboxes are its own: the session's copies loop and its marks timer, and the lock's copies
//!   and marks, leave them alone, so nothing goes twice.
//! - Refused while the profile is locked; pressed again while it runs, nothing new starts.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use super::{COPIES_WAIT_FOR_MAIL_MAX, LockMarks, Result, Session, UploadStatus, local_now, log_copy, schedule};
use crate::mail::client::MailError;
use crate::mail::send::BatchDelivery;
use crate::store::{LocalStore, UploadPlan};

/// When each mailbox goes after the press.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UploadWindow {
    pub min: Duration,
    pub max: Duration,
}

impl UploadWindow {
    /// 10 seconds to 1 minute, so all is done within about a minute.
    pub const DEFAULT: Self = Self { min: Duration::from_secs(10), max: Duration::from_secs(60) };
}

/// At most this many pieces of a mailbox's batch in its turn (one piece is all a text mailbox ever needs); what is
/// left goes at the session's usual moments.
const TURN_PIECES: usize = 8;

/// At most this many `push_marks` in a mailbox's turn (each sends up to its own limit of requests).
const TURN_MARK_ROUNDS: usize = 8;

/// `count` moments (local Unix seconds) after `now`, one per mailbox: whole seconds drawn at random in the window and
/// never two the same. More mailboxes than seconds in the window: the rest one second apart after it.
pub(crate) fn upload_moments(count: usize, now: i64, window: UploadWindow) -> Vec<i64> {
    let min = i64::try_from(window.min.as_secs()).unwrap_or(i64::MAX);
    let max = i64::try_from(window.max.as_secs()).unwrap_or(i64::MAX).max(min);
    let mut seconds: Vec<i64> = (min..=max).collect();
    schedule::shuffle(&mut seconds);
    seconds.truncate(count);
    let beyond = count - seconds.len();
    seconds.extend((1..).take(beyond).map(|after| max.saturating_add(after)));
    seconds.into_iter().map(|after| now.saturating_add(after)).collect()
}

/// An «upload everything now» running in this session; dropped (also when its task is aborted), it is not.
struct Uploading(Arc<Session>);

impl Drop for Uploading {
    fn drop(&mut self) {
        self.0.uploading.store(false, Ordering::SeqCst);
    }
}

impl Session {
    /// «Subir todo ahora»: each mailbox with anything a restore would miss gets its moment ([`upload_moments`]), kept
    /// in the store, and the upload starts in the background (see the module docs). Already running: nothing new. A
    /// plan left with nothing running it goes on. Locked: `NotUnlocked`. Returns the card's state.
    pub async fn upload_all(self: &Arc<Self>) -> Result<UploadStatus> {
        let _op = self.enter("upload_all")?;
        if !self.uploading.swap(true, Ordering::SeqCst) {
            let running = Uploading(Arc::clone(self));
            let window = self.config.upload_all;
            let now = local_now();
            let (read_marks, deletes) = self.marks_taken();
            let planned = self
                .store
                .with(move |s| {
                    if s.upload_plan()?.is_some() {
                        // Left from before with nothing running it: it goes on, with new moments.
                        return Ok(Some(true));
                    }
                    let mailboxes = s.mailboxes_to_upload(read_marks, deletes)?;
                    if mailboxes.is_empty() {
                        s.clear_upload_plan()?;
                        return Ok(None);
                    }
                    let moments = upload_moments(mailboxes.len(), now, window);
                    let total = u32::try_from(mailboxes.len()).unwrap_or(u32::MAX);
                    let moments = mailboxes.into_iter().zip(moments).collect();
                    s.set_upload_plan(&UploadPlan { total, moments, ..UploadPlan::default() })?;
                    Ok(Some(false))
                })
                .await?;
            if let Some(resumed) = planned {
                self.spawn_upload(running, resumed);
            }
        }
        self.status_now().await
    }

    /// The card's state: what is still waiting to go up, and the last «upload everything now».
    pub async fn upload_status(&self) -> Result<UploadStatus> {
        let _op = self.enter("upload_status")?;
        self.status_now().await
    }

    /// Whether read marks and delete marks can go this session (the server took them, or has not been asked yet).
    fn marks_taken(&self) -> (bool, bool) {
        let read_marks = !self.marks_refused.load(Ordering::SeqCst);
        (read_marks, read_marks && !self.sync.deletes_refused())
    }

    async fn status_now(&self) -> Result<UploadStatus> {
        let (read_marks, deletes) = self.marks_taken();
        let read = move |s: &LocalStore| Ok((s.backup_counts_of(read_marks, deletes)?, s.last_upload()?));
        let (counts, last) = self.store.with(read).await?;
        let last = last.unwrap_or_default();
        let running = self.uploading.load(Ordering::SeqCst);
        let to_go = u32::try_from(last.moments.len()).unwrap_or(u32::MAX);
        let done = last.total.saturating_sub(to_go);
        let first = last.moments.iter().map(|&(_, at)| at).min();
        Ok(UploadStatus {
            sent: counts.sent,
            changes: counts.marks.saturating_add(counts.repacks),
            addresses: counts.addresses,
            running,
            done,
            total: last.total.max(to_go),
            preparing: running && done == 0 && first.is_some_and(|at| at > local_now()),
            left: last.left,
            server_wait: last.waited,
        })
    }

    /// At an opening or unlock: an «upload everything now» left from before (an exit or a profile switch stopped it)
    /// goes on, unless it is still running (an unlock during the lock's work).
    pub(super) async fn resume_upload(self: Arc<Self>) {
        if self.uploading.swap(true, Ordering::SeqCst) {
            return;
        }
        let running = Uploading(Arc::clone(&self));
        if matches!(self.store.with(|s| s.upload_plan()).await, Ok(Some(_))) {
            self.spawn_upload(running, true);
        }
    }

    /// Runs the plan in a task that a lock does not stop ([`LockMarks`]: the lock waits for it), only the close.
    fn spawn_upload(self: &Arc<Self>, running: Uploading, resumed: bool) {
        let held = LockMarks::new(self);
        self.spawn_kept(upload_work(Arc::clone(self), resumed, running, held));
    }

    /// The mailboxes of the «upload everything now» under way still waiting for their turn: the session's copies loop
    /// and marks timer and the lock's work leave them alone.
    pub(super) async fn uploading_mailboxes(&self) -> Vec<[u8; 32]> {
        let plan = self.store.with(|s| s.upload_plan()).await.ok().flatten();
        plan.map(|plan| plan.moments.into_iter().map(|(key, _)| key).collect()).unwrap_or_default()
    }

    /// The batches of sent copies waiting, but those of the mailboxes of the «upload everything now» under way: what
    /// the session's copies loop and the lock's work may send. The plan is read before and after the batches, so
    /// neither a press meanwhile (a plan made, its mailbox's batch due already) nor a turn over meanwhile (its batch
    /// read while it went) leaves a plan mailbox's batch among them.
    pub(super) async fn batches_outside_plan(&self) -> crate::store::Result<Vec<crate::store::CopyBatch>> {
        let in_plan = |s: &LocalStore| -> crate::store::Result<Vec<[u8; 32]>> {
            Ok(s.upload_plan()?.map(|plan| plan.moments.into_iter().map(|(key, _)| key).collect()).unwrap_or_default())
        };
        self.store
            .with(move |s| {
                let before = in_plan(s)?;
                let batches = s.copy_batches()?;
                let after = in_plan(s)?;
                let planned = |key: &[u8; 32]| before.contains(key) || after.contains(key);
                Ok(batches.into_iter().filter(|b| !planned(&b.addr_key)).collect())
            })
            .await
    }

    /// While locked: no turn starts after this (local Unix seconds), the lock's limit in the privacy mode, if any.
    fn upload_deadline(&self) -> Option<i64> {
        if !self.locked() {
            return None;
        }
        let max = self.privacy.timings().lock_work_max?;
        let max = i64::try_from(max.as_secs()).unwrap_or(i64::MAX);
        Some(self.locked_at.load(Ordering::SeqCst).saturating_add(max))
    }
}

/// The plan could not be kept: it is forgotten rather than left with nothing running it. What it did not send goes at
/// the session's usual moments, and the card says what is left.
async fn drop_plan(session: &Session) {
    log::warn!("mail: the upload of everything could not be kept; what is left goes at its usual moments");
    if session.store.with(|s| s.clear_upload_plan()).await.is_err() {
        log::warn!("mail: the upload of everything could not be forgotten either; a press takes it up again");
    }
}

/// The plan, one mailbox at a time at its moment. `resumed` (left from before): once the mailboxes were fetched (at most [`COPIES_WAIT_FOR_MAIL_MAX`], as at an
/// opening), every mailbox left draws a new moment.
async fn upload_work(session: Arc<Session>, resumed: bool, _running: Uploading, _held: LockMarks) {
    if resumed {
        let opened = session.opened.load(Ordering::SeqCst);
        let mut fetched = session.mail_first.subscribe();
        let mut stop = session.stop.subscribe();
        tokio::select! {
            _ = tokio::time::timeout(COPIES_WAIT_FOR_MAIL_MAX, fetched.wait_for(|done| *done == Some(opened))) => {}
            // Locked meanwhile: nothing more is fetched, the upload goes on behind the lock screen.
            _ = stop.wait_for(|stopped| *stopped) => {}
        }
        let window = session.config.upload_all;
        let redraw = move |s: &LocalStore| {
            let Some(mut plan) = s.upload_plan()? else { return Ok(()) };
            let moments = upload_moments(plan.moments.len(), local_now(), window);
            plan.moments.iter_mut().zip(moments).for_each(|((_, at), moment)| *at = moment);
            s.set_upload_plan(&plan)
        };
        if session.store.with(redraw).await.is_err() {
            return drop_plan(&session).await;
        }
    }
    loop {
        let plan = match session.store.with(|s| s.upload_plan()).await {
            Ok(Some(plan)) => plan,
            Ok(None) => return,
            Err(_) => return drop_plan(&session).await,
        };
        let Some(&(addr_key, at)) = plan.moments.iter().min_by_key(|(key, at)| (*at, *key)) else { return };
        if session.upload_deadline().is_some_and(|deadline| at > deadline) {
            log::info!("mail: the lock's work stops here; the rest of the upload goes at the next opening");
            return;
        }
        let now = local_now();
        if at > now {
            // A second at a time, so a lock meanwhile is seen (its limit) before the turn starts.
            let wait = u64::try_from(at - now).unwrap_or(0).min(1);
            tokio::time::sleep(Duration::from_secs(wait)).await;
            continue;
        }
        let (complete, waited) = upload_mailbox(&session, addr_key).await;
        if session.store.with(move |s| s.upload_done(&addr_key, complete, waited)).await.is_err() {
            return drop_plan(&session).await;
        }
    }
}

/// Everything mailbox `addr_key` has waiting at the start of its turn: its batch of sent copies, whatever their age,
/// piece after piece, then its read and delete marks, those set ahead too. What does not go stays for the session's
/// own work. Returns whether nothing was left behind, and whether the server asked to wait.
async fn upload_mailbox(session: &Session, addr_key: [u8; 32]) -> (bool, bool) {
    let turn = local_now();
    let targets = session.targets().await.unwrap_or_default();
    let Some(target) = targets.iter().find(|t| t.addr_key == addr_key) else { return (true, false) };
    let (complete, waited) = upload_copies(session, target, turn).await;
    let (complete_marks, waited_marks) = upload_marks(session, target).await;
    (complete && complete_marks, waited || waited_marks)
}

/// The batch of sent copies of `target` queued by `turn`, whatever their age and even one waiting after a failure,
/// piece after piece (a few at most); after it the session's copies keep their usual gap. Also «Enviar ahora y
/// cerrar» ([`Session::send_all_now`]). Returns whether none was left behind, and whether the server asked to wait.
pub(super) async fn upload_copies(session: &Session, target: &crate::mail::sync::SyncTarget, turn: i64) -> (bool, bool) {
    let addr_key = target.addr_key;
    let (mut complete, mut waited) = (true, false);
    let waiting = move |s: &LocalStore| s.batch_copies(&addr_key, turn);
    let mut sent_any = false;
    for _ in 0..TURN_PIECES {
        let copies = session.store.with(waiting).await.unwrap_or_default();
        let Some(attempts) = copies.iter().map(|copy| copy.attempts).max() else { break };
        let done = session.outbox.deliver_whole_batch(target, turn).await;
        sent_any = true;
        let again = matches!(done, Ok(BatchDelivery::Delivered | BatchDelivery::Split | BatchDelivery::GaveUp));
        match done {
            Ok(BatchDelivery::Later) => {
                complete = false;
                waited |= session.outbox.take_asked_to_wait(&addr_key);
            }
            Ok(BatchDelivery::GaveUp) => complete = false,
            Err(_) => {
                complete = false;
                let _ = session.outbox.postpone_batch(addr_key, attempts).await;
            }
            Ok(_) => {}
        }
        log_copy(done);
        if !again {
            break;
        }
    }
    if sent_any {
        // The session's copies keep their usual gap after it.
        let config = session.privacy.sent_copies();
        let gap = crate::mail::random_between(config.gap_min, config.gap_max).as_secs();
        let after = local_now().saturating_add(i64::try_from(gap).unwrap_or(i64::MAX));
        session.copies_not_before.fetch_max(after, Ordering::SeqCst);
        if !session.store.with(waiting).await.unwrap_or_default().is_empty() {
            complete = false;
        }
    }
    (complete, waited)
}

/// The marks of `target`, those set ahead too, while some are left and the server takes them (a few rounds at most).
/// Returns whether none was left behind, and whether the server asked to wait.
async fn upload_marks(session: &Session, target: &crate::mail::sync::SyncTarget) -> (bool, bool) {
    let addr_key = target.addr_key;
    let left = |deletes| move |s: &LocalStore| s.has_marks(&addr_key, i64::MAX, deletes);
    for _ in 0..TURN_MARK_ROUNDS {
        let (read_marks, deletes) = session.marks_taken();
        if !read_marks || !session.store.with(left(deletes)).await.unwrap_or(false) {
            return (true, false);
        }
        // The generation of now: a lock before this point does not cut it (it goes on behind the lock screen).
        match session.sync.push_marks(target, session.sync.generation(), i64::MAX).await {
            Ok(0) => break,
            Ok(_) => {}
            Err(MailError::NotFound) => {
                session.marks_refused.store(true, Ordering::SeqCst);
                log::warn!("mail: the server does not take read marks yet; they stay on this device");
                return (true, false);
            }
            Err(MailError::Busy { .. }) => return (false, true),
            Err(error) => {
                log::warn!("mail: marks not sent in the upload of everything ({error}); they go later");
                return (false, false);
            }
        }
    }
    let (read_marks, deletes) = session.marks_taken();
    (!read_marks || !session.store.with(left(deletes)).await.unwrap_or(true), false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_mailbox_gets_its_own_whole_second_between_ten_seconds_and_a_minute_never_two_the_same() {
        let now = 1_900_000_000;
        for count in [0, 1, 3, 10, 51] {
            for _ in 0..50 {
                let mut moments = upload_moments(count, now, UploadWindow::DEFAULT);
                assert_eq!(moments.len(), count);
                assert!(moments.iter().all(|at| (now + 10..=now + 60).contains(at)), "{moments:?}");
                moments.sort_unstable();
                moments.dedup();
                assert_eq!(moments.len(), count, "never two at the same instant");
            }
        }
        let mut many = upload_moments(53, now, UploadWindow::DEFAULT);
        many.sort_unstable();
        many.dedup();
        assert_eq!(many.len(), 53, "more mailboxes than seconds: still one each");
        assert_eq!(many.last(), Some(&(now + 62)), "the rest one second apart after the window");
    }
}
