//! The news of the private boxes (the server's half is `apps/server/src/boxes/news.ts`,
//! whose header has the format): a list, the same for everybody and unsigned, of which boxes the server holds, told
//! so that only whoever already knows a box's id recognises it.
//!
//! **Why.** Without it an app that waits for mail asks for the next box of each of its conversations round after
//! round, among decoys ([`super::cover`]): the server sees, per id, that somebody waits for it and since when. With
//! it the app downloads the same bytes as everybody and only asks for a box whose tag is in them: the server sees
//! reads of boxes it already held, some time after their round, not waits.
//!
//! **What is kept here** ([`News`], in memory, one per session): the tags of a stretch of the server's time with no
//! hole in it ([`Coverage`]): every box made readable from `from` to `until` has its tag there. Each round the recent
//! tranche is added to it if it continues it (its `from` is not later than the `until` held); if it does not (the app
//! slept, or the list was cut for size) the stretch starts again at that tranche. Whoever needs to go further back
//! ([`News::coverage`]) gets the days before, one by one, while each continues the next; a day the server does not
//! have, one that starts later than it should, or a download that fails, ends the stretch there.
//!
//! **What it is good for.** A reader keeps, for each chain of boxes it follows, the server's time at which that chain
//! had nothing left to read (`conversation_reads.news_until`, the profile's own channel in its state). A chain whose
//! mark falls inside the stretch ([`Coverage::covers`]) needs no request unless the tag of its next box is in it. Any
//! other chain (a new one, one restored, one whose mark is older than what the server still lists, a mark from the
//! future) is asked box by box, as before the news, and marked then. The times are all the server's, read from the
//! tranches: this computer's clock decides nothing here.
//!
//! **Never lose mail.** The stretch is taken before anything is asked, so a box published between the download and
//! the request shows in the next tranche, which must continue this one. A mark only moves once everything the stretch
//! announced for its chain has been read and stored: an app closed half way reads it again. A tag that matches and a
//! box that is not there (expired meanwhile, or one chance in 2^64) is the chain's end, as before; a tag that does not
//! match is never a box of ours.

use std::collections::HashSet;
use std::sync::Arc;

use sha2::{Digest, Sha256};

use super::client::{MailError, MailboxClient};

const MAGIC: &[u8; 4] = b"NMC1";
const HEADER: usize = 32;
const TAG_LABEL: &[u8] = b"nightmail/box-news/v1";
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// Room for a tranche in an answer: the most tags the server keeps (2,000,000) and its header.
pub(crate) const BODY_LIMIT: usize = HEADER + 8 * 2_000_000;
/// Days asked for to go back: what the server keeps a box (67 days), and the edges.
const MAX_DAYS: usize = 69;
/// Past this many tags a stretch is not added to: it starts again at the recent tranche (a few MB of memory).
const KEEP_TAGS: usize = 300_000;

/// The tag of the box `id`, as the server lists it.
pub fn tag(id: &[u8; 32]) -> u64 {
    let digest = Sha256::new().chain_update(TAG_LABEL).chain_update(id).finalize();
    u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"))
}

/// One download: the tags of every box made readable from `from` to `until` that the server still holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tranche {
    pub from: u64,
    pub until: u64,
    pub tags: Vec<u64>,
}

impl Tranche {
    /// `None` for anything that is not a whole, well-formed tranche (one cut on the way included).
    pub fn parse(body: &[u8]) -> Option<Self> {
        let (header, tags) = body.split_at_checked(HEADER)?;
        let number = |at: usize| u64::from_be_bytes(header[at..at + 8].try_into().expect("8 bytes"));
        let (now, from, until) = (number(4), number(12), number(20));
        let count = usize::try_from(u32::from_be_bytes(header[28..32].try_into().expect("4 bytes"))).ok()?;
        let whole = header.starts_with(MAGIC) && tags.len() == count.checked_mul(8)?;
        if !whole || from % HOUR != 0 || from > until || until > now {
            return None;
        }
        let tags = tags.chunks_exact(8).map(|tag| u64::from_be_bytes(tag.try_into().expect("8 bytes"))).collect();
        Some(Self { from, until, tags })
    }
}

/// A stretch of the server's time with no hole in it, and the tags of every box made readable in it.
#[derive(Debug, Clone)]
pub struct Coverage {
    /// A whole hour, in Unix seconds.
    pub from: u64,
    pub until: u64,
    tags: HashSet<u64>,
}

impl Coverage {
    fn of(tranche: Tranche) -> Self {
        Self { from: tranche.from, until: tranche.until, tags: tranche.tags.into_iter().collect() }
    }

    /// Whether the box `id` may be on the server: its tag was listed.
    pub fn has(&self, id: &[u8; 32]) -> bool {
        self.tags.contains(&tag(id))
    }

    /// Whether everything made readable since `clean_at` (the server's time, as a tranche told it) is in the stretch.
    /// Not for a time never set, nor for one later than the stretch's end, which is no time of this server's.
    pub fn covers(&self, clean_at: u64) -> bool {
        clean_at > 0 && self.from <= clean_at && clean_at <= self.until
    }

    /// Whether a chain that nobody could write before `start` is all in the stretch, with `slack` for the clocks.
    pub fn began_before(&self, start: u64, slack: u64) -> bool {
        self.from.saturating_add(slack) <= start
    }

    /// Adds a later tranche that continues the stretch; `false`, and nothing changes, if it leaves a hole.
    fn extend(&mut self, tranche: Tranche) -> bool {
        if tranche.from > self.until || tranche.until < self.until {
            return false;
        }
        self.from = self.from.min(tranche.from);
        self.until = tranche.until;
        self.tags.extend(tranche.tags);
        true
    }

    /// Adds an earlier tranche that the stretch continues; `false` if it leaves a hole or goes no further back.
    fn extend_back(&mut self, tranche: Tranche) -> bool {
        if tranche.until < self.from || tranche.from >= self.from {
            return false;
        }
        self.from = tranche.from;
        self.tags.extend(tranche.tags);
        true
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.tags.len()
    }
}

/// What a download of the recent tranche came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refreshed {
    /// The stretch reaches now.
    Here,
    /// The server has no news of the boxes (`404`: an older one, or one without rounds).
    Missing,
    /// It could not be downloaded, or was not a tranche: nothing is known this round.
    Failed,
}

/// The news of the boxes as this session holds them.
#[derive(Default)]
pub struct News {
    held: tokio::sync::Mutex<Option<Arc<Coverage>>>,
}

impl News {
    /// Downloads the recent tranche and adds it to the stretch held, or starts the stretch again at it. After anything
    /// but [`Refreshed::Here`] nothing is held: whoever reads does it box by box.
    pub async fn refresh(&self, client: &MailboxClient) -> Refreshed {
        let mut held = self.held.lock().await;
        let (tranche, outcome) = match client.box_news(None).await {
            Ok(Some(tranche)) => (Some(tranche), Refreshed::Here),
            Ok(None) => (None, Refreshed::Missing),
            Err(_) => (None, Refreshed::Failed),
        };
        *held = tranche.map(|tranche| {
            let fresh = Coverage::of(tranche.clone());
            let mut longer = held.as_deref().filter(|kept| kept.tags.len() <= KEEP_TAGS).cloned();
            match longer.as_mut().map(|kept| kept.extend(tranche)) {
                Some(true) => Arc::new(longer.unwrap_or(fresh)),
                _ => Arc::new(fresh),
            }
        });
        outcome
    }

    /// The stretch held, taken back to `need` (the oldest mark of whoever asks; 0: no further than it is) as far as
    /// the server's days allow. `None`: nothing is held this round.
    pub async fn coverage(&self, client: &MailboxClient, need: u64) -> Option<Arc<Coverage>> {
        let mut held = self.held.lock().await;
        let kept = held.as_ref()?;
        if need == 0 || kept.from <= need || need > kept.until {
            return Some(Arc::clone(kept));
        }
        let mut longer = Coverage::clone(kept);
        for _ in 0..MAX_DAYS {
            if longer.from <= need {
                break;
            }
            // The day of the second before the stretch: the one it begins in, or the one before at a day's start.
            let day = (longer.from - 1) / DAY;
            let Some(tranche) = day_of(client, day).await else { break };
            if !longer.extend_back(tranche) {
                break;
            }
        }
        let longer = Arc::new(longer);
        *held = Some(Arc::clone(&longer));
        Some(longer)
    }
}

async fn day_of(client: &MailboxClient, day: u64) -> Option<Tranche> {
    let tranche: Result<Option<Tranche>, MailError> = client.box_news(Some(day)).await;
    tranche.ok().flatten()
}

#[cfg(test)]
mod tests;
