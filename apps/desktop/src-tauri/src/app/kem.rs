//! The X-Wing keys of our own addresses, handed in to the mail server in the background (`crate::mail::kem`).
//!
//! [`kem_loop`] treats an address in one of two ways:
//! - one created a moment ago in this session ([`NEW_FOR_S`], noted by `Orchestrator` when the address lands) has its
//!   key handed in at once, and again every few seconds while the server does not know the address yet. It waits for
//!   no other address, new or old: its registration is public, with its moment, so the key that follows it tells the
//!   server nothing, while a key that came late would tell it that its owner had just created another address;
//! - any other (a profile restored from its 24 words, another installation of the profile, a server that lost its
//!   keys) is first looked for as anybody writing to it would: its group is asked for, and the key is handed in only
//!   if the answer does not have it. That look comes about once a day for each address. One created before the app was
//!   closed, whose key was left pending, is handed in without looking. These go one at a time and never one right
//!   after another: no registration explains several of them at once, which would say that they are one person's.
//!
//! Each request is on a Tor circuit of its own. An address created with the encryption used before (`outdated`) has no
//! key the registry names, so it is left alone.
//!
//! Nothing goes to the UI; the log never names an address.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use futures::stream::{FuturesUnordered, StreamExt as _};

use super::Session;
use crate::mail::client::{MailboxClient, local_now};
use crate::mail::kem::{Published, publish_step};
use crate::mail::random_between;
use crate::mail::sync::SyncTarget;
use crate::store::KemPublished;

/// How often the loop looks at the addresses again when nothing is due and nobody wakes it.
const POLL: Duration = Duration::from_secs(60);

/// How long after it was created an address counts as new (seconds). The server knows it within half a minute; the
/// rest leaves room for a try that the network loses (`PublishTimes::retry`). After that, its key no longer follows
/// its registration.
const NEW_FOR_S: i64 = 10 * 60;

/// One of our addresses, as the loop sees it.
struct KeyTurn {
    target: SyncTarget,
    /// What is known of its key at the server.
    state: Option<KemPublished>,
    /// When it is to be looked at (local Unix seconds).
    at: i64,
    /// Created a moment ago in this session, its key not at the server yet.
    new: bool,
}

/// From `now` to `at`, none if it has come.
fn until(at: i64, now: i64) -> Duration {
    Duration::from_secs(u64::try_from(at.saturating_sub(now)).unwrap_or(0))
}

fn after(now: i64, wait: Duration) -> i64 {
    now.saturating_add(i64::try_from(wait.as_secs()).unwrap_or(i64::MAX))
}

impl Session {
    /// Our addresses with a key the registry names, in a session open since `opened`. An address this installation
    /// never dealt with is due now.
    async fn key_turns(&self, opened: i64) -> Vec<KeyTurn> {
        let Ok(targets) = self.targets().await else { return Vec::new() };
        let keys: Vec<[u8; 32]> = targets.iter().map(|target| target.addr_key).collect();
        let known = move |s: &crate::store::LocalStore| {
            let one = |key| Ok((s.kem_published(key)?, s.get_address(key)?.map(|address| address.created_at)));
            keys.iter().map(one).collect::<crate::store::Result<Vec<_>>>()
        };
        let Ok(known) = self.store.with(known).await else { return Vec::new() };
        let now = local_now();
        let turn = |(target, (state, created_at)): (SyncTarget, (Option<KemPublished>, Option<i64>))| {
            let pending = state.is_some_and(|state| !state.confirmed);
            let recent = |at: i64| at >= opened && (0..NEW_FOR_S).contains(&now.saturating_sub(at));
            let new = pending && created_at.is_some_and(recent);
            KeyTurn { target, state, at: state.map_or(i64::MIN, |state| state.check_at), new }
        };
        targets.into_iter().zip(known).map(turn).collect()
    }

    /// [`Self::publish_key`] after `pause`. Gives the address back.
    async fn key_step(&self, client: &MailboxClient, turn: KeyTurn, pause: Duration) -> [u8; 32] {
        tokio::time::sleep(pause).await;
        self.publish_key(client, &turn.target, turn.state).await;
        turn.target.addr_key
    }

    /// One step for the key of `target`, and what is known of it stored with the next moment to look.
    async fn publish_key(&self, client: &MailboxClient, target: &SyncTarget, state: Option<KemPublished>) {
        let times = self.config.kem;
        // Created here and never handed in: the server cannot have it. Otherwise asked for first, like anybody would,
        // which needs the registry: without it (Midnight not started) nothing is asked now.
        let fresh = state.is_some_and(|state| !state.confirmed);
        let group = match (fresh, self.orch.get()) {
            (true, _) => None,
            (false, Some(orchestrator)) => match orchestrator.kem_group(&target.addr_key).await {
                Ok(group) => Some(group),
                Err(_) => return self.key_looked(target, state, random_between(times.retry.0, times.retry.1)).await,
            },
            (false, None) => return self.key_looked(target, state, random_between(times.retry.0, times.retry.1)).await,
        };
        let keys = &target.keys;
        let done = publish_step(client, &target.addr_key, keys.kem_public.as_slice(), &keys.enc_pk, group.as_deref()).await;
        let (confirmed, wait) = match done {
            Published::Confirmed => (true, random_between(times.confirmed.0, times.confirmed.1)),
            Published::Soon(wait) => (false, wait),
            Published::Later => return self.key_looked(target, state, random_between(times.retry.0, times.retry.1)).await,
            Published::Refused => (false, random_between(times.refused.0, times.refused.1)),
        };
        let (addr_key, at) = (target.addr_key, after(local_now(), wait));
        if self.store.with(move |s| s.set_kem_published(&addr_key, confirmed, at)).await.is_err() {
            log::warn!("mail: what the server has of an address's key could not be noted");
        }
    }

    /// Nothing was learnt: what was known stays, and the address is looked at again after `wait`.
    async fn key_looked(&self, target: &SyncTarget, state: Option<KemPublished>, wait: Duration) {
        let (addr_key, at) = (target.addr_key, after(local_now(), wait));
        // Not known to be missing: the next step looks first.
        let confirmed = state.is_none_or(|state| state.confirmed);
        let _ = self.store.with(move |s| s.set_kem_published(&addr_key, confirmed, at)).await;
    }
}

/// Hands in the keys of our addresses and looks, now and then, whether the server still has them.
pub(super) async fn kem_loop(session: Arc<Session>) {
    let mut stop = session.stop.subscribe();
    let client = MailboxClient::new(
        Arc::clone(&session.transport),
        session.config.mail_api.clone(),
        session.config.mail_client,
    );
    let times = session.config.kem;
    let opened = local_now();
    let run = async {
        let mut going = FuturesUnordered::new();
        let mut busy: HashSet<[u8; 32]> = HashSet::new();
        // Of the addresses that are not new: the one whose turn it is, and the one that had it last. Another one never
        // follows it at once.
        let (mut turn, mut last): (Option<[u8; 32]>, Option<[u8; 32]>) = (None, None);
        loop {
            let turns = session.key_turns(opened).await;
            let now = local_now();
            let (new, others): (Vec<_>, Vec<_>) =
                turns.into_iter().filter(|key| !busy.contains(&key.target.addr_key)).partition(|key| key.new);
            let mut wait = POLL;
            for key in new {
                if key.at > now {
                    wait = wait.min(until(key.at, now));
                    continue;
                }
                busy.insert(key.target.addr_key);
                going.push(session.key_step(&client, key, random_between(times.new.0, times.new.1)));
            }
            let soonest = others.into_iter().min_by_key(|key| key.at).filter(|_| turn.is_none());
            match soonest {
                Some(key) if key.at > now => wait = wait.min(until(key.at, now)),
                Some(key) => {
                    let addr_key = key.target.addr_key;
                    let pending = key.state.is_some_and(|state| !state.confirmed);
                    // A moment of its own, away from the unlock and from the other addresses' requests.
                    let apart = last.map_or(!pending, |last| last != addr_key);
                    let pause = if apart { random_between(times.between.0, times.between.1) } else { Duration::ZERO };
                    turn = Some(addr_key);
                    busy.insert(addr_key);
                    going.push(session.key_step(&client, key, pause));
                }
                None => {}
            }
            tokio::select! {
                Some(done) = going.next() => {
                    busy.remove(&done);
                    if turn == Some(done) {
                        (turn, last) = (None, Some(done));
                    }
                }
                () = tokio::time::sleep(wait) => {}
                () = session.kem_wake.notified() => {}
            }
        }
    };
    tokio::select! {
        () = run => {}
        _ = stop.wait_for(|stopped| *stopped) => {}
    }
}

#[cfg(test)]
mod tests;
