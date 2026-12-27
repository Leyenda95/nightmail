//! The news of the private boxes (the server's half is `apps/server/src/boxes/news.ts`,
//! whose header has the format): a list, the same for everybody and unsigned, of which boxes the server holds, told
//! so that only whoever already knows a box's id recognises it.
//!
//! **Why.** Without it an app that waits for mail asks for the next box of each of its conversations round after
//! round, among decoys ([`super::cover`]): the server sees, per id, that somebody waits for it and since when. With
//! it the app downloads the same bytes as everybody and only reads a box whose tag is in them: the server sees
//! reads of what it already held, some time after its round, not waits.
//!
//! **And which group to ask for**. Beside each tag the list gives, masked so that only whoever knows
//! the id reads it, the number of the group of 20 boxes the server put that box in ([`Place`]). The app asks for
//! that group, whole (`crate::boxes::Group`), instead of for the box: at an opening the server no longer sees the
//! ids of one person's boxes arrive together, only that somebody wanted something of each of those groups.
//!
//! **What is kept here** ([`News`], in memory, one per session): the tags of a stretch of the server's time with no
//! hole in it ([`Coverage`]): every box made readable from `from` to `until` has its tag there. Each round the recent
//! tranche is added to it if it continues it (its `from` is not later than the `until` held); if it does not (the app
//! slept, or the list was cut for size) the stretch starts again at that tranche. Whoever needs to go further back
//! ([`News::coverage`]) gets the days before, one by one, while each continues the next; a day the server does not
//! have, or one that starts later than it should, ends the stretch there. A download that fails ends nothing: what
//! is held stays, nothing is read by it that round ([`super::cover`]: nor box by box, since whoever runs
//! the server could fail a download on purpose to see every conversation's next box asked for), and the next one
//! goes on from it.
//!
//! **What it is good for.** A reader keeps, for each chain of boxes it follows, the server's time at which that chain
//! had nothing left to read (`conversation_reads.news_until`, the profile's own channel in its state). A chain whose
//! mark falls inside the stretch ([`Coverage::covers`]) needs no request unless the tag of its next box is in it. Any
//! other chain (a new one, one restored, one whose mark is older than what the server still lists) is asked box by
//! box, as before the news, and marked then. A mark later than the stretch's end (the server's clock was set back)
//! says nothing of what was written since: the news are taken back to where the chain could begin, as if it had no
//! mark ([`Coverage::answers`]), or whoever runs the server could have every chain's next box asked for by telling an
//! earlier time. The times are all the server's, read from the tranches: this computer's clock decides nothing here.
//!
//! **Never lose mail.** The stretch is taken before anything is asked, so a box published between the download and
//! the request shows in the next tranche, which must continue this one. A mark only moves once everything the stretch
//! announced for its chain has been read and stored: an app closed half way reads it again. A tag that matches and a
//! box that is not there (expired meanwhile, or one chance in 2^64) is the chain's end, as before; a tag that does not
//! match is never a box of ours.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

use super::client::MailboxClient;
use crate::transport::OwnPath;

const MAGIC: &[u8; 4] = b"NMC2";
const HEADER: usize = 32;
/// A tag (8) and the masked group of its box (3).
const ENTRY: usize = 11;
/// What 3 bytes hold: the group numbers go from 1 to this.
const GROUP_MASK: u32 = 0x00ff_ffff;
const TAG_LABEL: &[u8] = b"nightmail/box-news/v1";
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// Room for a tranche in an answer: the most tags the server keeps (2,000,000) and its header.
pub(crate) const BODY_LIMIT: usize = HEADER + ENTRY * 2_000_000;
/// Days asked for to go back: what the server keeps a box (67 days), and the edges.
const MAX_DAYS: usize = 69;
/// Past this many tags a stretch is not added to: it starts again at the recent tranche (a few MB of memory).
const KEEP_TAGS: usize = 300_000;

/// The tag of the box `id`, as the server lists it, and what its group is masked with there.
fn listing(id: &[u8; 32]) -> (u64, u32) {
    let digest = Sha256::new().chain_update(TAG_LABEL).chain_update(id).finalize();
    let tag = u64::from_be_bytes(digest[..8].try_into().expect("8 bytes"));
    (tag, u32::from_be_bytes([0, digest[8], digest[9], digest[10]]))
}

/// The tag of the box `id`, as the server lists it.
pub fn tag(id: &[u8; 32]) -> u64 {
    listing(id).0
}

/// Where the server says a listed box is ([`Coverage::place`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// In the group of this number: read with it, whole (`GET /v1/boxes/group/<n>`).
    Group(u32),
    /// In no group yet: a box readable before its round (a step of a pairing), which only its own path gives.
    Early,
}

/// One download: the tag of every box made readable from `from` to `until` that the server still holds, each with
/// its group as listed (masked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tranche {
    pub from: u64,
    pub until: u64,
    pub tags: Vec<(u64, u32)>,
}

impl Tranche {
    /// `None` for anything that is not a whole, well-formed tranche (one cut on the way included).
    pub fn parse(body: &[u8]) -> Option<Self> {
        let (header, tags) = body.split_at_checked(HEADER)?;
        let number = |at: usize| u64::from_be_bytes(header[at..at + 8].try_into().expect("8 bytes"));
        let (now, from, until) = (number(4), number(12), number(20));
        let count = usize::try_from(u32::from_be_bytes(header[28..32].try_into().expect("4 bytes"))).ok()?;
        let whole = header.starts_with(MAGIC) && tags.len() == count.checked_mul(ENTRY)?;
        if !whole || from % HOUR != 0 || from > until || until > now {
            return None;
        }
        let entry = |entry: &[u8]| {
            let tag = u64::from_be_bytes(entry[..8].try_into().expect("8 bytes"));
            (tag, u32::from_be_bytes([0, entry[8], entry[9], entry[10]]))
        };
        Some(Self { from, until, tags: tags.chunks_exact(ENTRY).map(entry).collect() })
    }

    /// Tests: the body of a tranche as a server writes it, listing each box of `boxes` with its group (0: none yet,
    /// readable before its round).
    #[cfg(test)]
    pub(crate) fn body(now: u64, from: u64, until: u64, boxes: &[([u8; 32], u32)]) -> Vec<u8> {
        let mut entries: Vec<(u64, u32)> = boxes.iter().map(|(id, group)| (listing(id).0, listing(id).1 ^ group)).collect();
        entries.sort_unstable();
        Self::body_of(now, from, until, &entries)
    }

    /// Tests: [`Self::body`] from the entries themselves (a tag, and what follows it).
    #[cfg(test)]
    pub(crate) fn body_of(now: u64, from: u64, until: u64, entries: &[(u64, u32)]) -> Vec<u8> {
        let mut body = MAGIC.to_vec();
        for number in [now, from, until] {
            body.extend_from_slice(&number.to_be_bytes());
        }
        body.extend_from_slice(&u32::try_from(entries.len()).expect("a test's tranche").to_be_bytes());
        for (tag, group) in entries {
            body.extend_from_slice(&tag.to_be_bytes());
            body.extend_from_slice(&group.to_be_bytes()[1..]);
        }
        body
    }
}

/// A stretch of the server's time with no hole in it, and the tags of every box made readable in it.
#[derive(Debug, Clone)]
pub struct Coverage {
    /// A whole hour, in Unix seconds.
    pub from: u64,
    pub until: u64,
    /// Each tag with the group listed beside it, still masked.
    tags: HashMap<u64, u32>,
}

impl Coverage {
    fn of(tranche: Tranche) -> Self {
        Self { from: tranche.from, until: tranche.until, tags: tranche.tags.into_iter().collect() }
    }

    /// Whether the box `id` may be on the server: its tag was listed.
    pub fn has(&self, id: &[u8; 32]) -> bool {
        self.tags.contains_key(&tag(id))
    }

    /// Whether the box `id` is listed in a group: it can be read with it ([`Self::place`]).
    pub fn grouped(&self, id: &[u8; 32]) -> bool {
        matches!(self.place(id), Some(Place::Group(_)))
    }

    /// Where the box `id` is, if its tag was listed: the group to ask for. Only whoever knows the id reads it. A tag
    /// listed for another box (one chance in 2^64) gives a group that does not hold this one.
    pub fn place(&self, id: &[u8; 32]) -> Option<Place> {
        let (tag, mask) = listing(id);
        let group = (self.tags.get(&tag)? ^ mask) & GROUP_MASK;
        Some(if group == 0 { Place::Early } else { Place::Group(group) })
    }

    /// Whether everything made readable since `clean_at` (the server's time, as a tranche told it) is in the stretch.
    /// Not for a time never set, nor for one later than the stretch's end, which is no time of this server's.
    pub fn covers(&self, clean_at: u64) -> bool {
        clean_at > 0 && self.from <= clean_at && clean_at <= self.until
    }

    /// Whether the news answer for a chain with nothing left to read at `clean_at` (`None`: never marked) that nobody
    /// could write before `start`, give or take `slack`. A mark later than the stretch's end counts as none.
    pub fn answers(&self, clean_at: Option<u64>, start: u64, slack: u64) -> bool {
        match clean_at {
            Some(clean) if !self.ends_before(clean) => self.covers(clean),
            _ => self.began_before(start, slack),
        }
    }

    /// Whether the stretch ends before `clean_at`: the server's clock was set back since that mark.
    pub fn ends_before(&self, clean_at: u64) -> bool {
        self.until < clean_at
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
        // The later word stands: a box listed before its round is in a group from its round on.
        self.tags.extend(tranche.tags);
        true
    }

    /// Adds an earlier tranche that the stretch continues; `false` if it leaves a hole or goes no further back.
    fn extend_back(&mut self, tranche: Tranche) -> bool {
        if tranche.until < self.from || tranche.from >= self.from {
            return false;
        }
        self.from = tranche.from;
        for (tag, group) in tranche.tags {
            self.tags.entry(tag).or_insert(group);
        }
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
    /// It could not be downloaded, or was not a tranche: nothing is known this round, and nothing is read by it.
    Failed,
}

/// The news of the boxes as this session holds them.
#[derive(Default)]
pub struct News {
    /// Held through each download: one at a time, each going on from what the one before left.
    downloading: tokio::sync::Mutex<()>,
    held: Mutex<Option<Arc<Coverage>>>,
}

impl News {
    /// The stretch as it is now: nothing is downloaded, and a download under way is not waited for.
    pub fn held(&self) -> Option<Arc<Coverage>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn keep(&self, stretch: Option<Arc<Coverage>>) {
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = stretch;
    }

    /// Downloads the recent tranche and adds it to the stretch held, or starts the stretch again at it. After
    /// [`Refreshed::Missing`] nothing is held. After [`Refreshed::Failed`] what was held stays, for the next download
    /// to go on from: whoever calls must not read by it meanwhile ([`super::cover::Cover::coverage`] gives none).
    pub async fn refresh(&self, client: &MailboxClient) -> Refreshed {
        self.refresh_on(client, None).await
    }

    /// [`Self::refresh`] on the circuit `on` (`None`: one of its own).
    pub async fn refresh_on(&self, client: &MailboxClient, on: Option<&OwnPath>) -> Refreshed {
        let _one = self.downloading.lock().await;
        let tranche = match client.box_news_on(None, on).await {
            Ok(Some(tranche)) => tranche,
            Ok(None) => {
                self.keep(None);
                return Refreshed::Missing;
            }
            Err(_) => return Refreshed::Failed,
        };
        let fresh = Coverage::of(tranche.clone());
        let mut longer = self.held().as_deref().filter(|kept| kept.tags.len() <= KEEP_TAGS).cloned();
        self.keep(Some(match longer.as_mut().map(|kept| kept.extend(tranche)) {
            Some(true) => Arc::new(longer.unwrap_or(fresh)),
            _ => Arc::new(fresh),
        }));
        Refreshed::Here
    }

    /// The stretch held, taken back to `need` (the oldest mark of whoever asks; 0: no further than it is) as far as
    /// the server's days allow. `Ok(None)`: nothing is held. `Err`: a day could not be downloaded (which is not the
    /// server saying it has none of that day): how far back the stretch goes is not known this round, and what was
    /// had of it is kept for the next.
    pub async fn coverage(&self, client: &MailboxClient, need: u64) -> Result<Option<Arc<Coverage>>, DayFailed> {
        let _one = self.downloading.lock().await;
        let Some(kept) = self.held() else { return Ok(None) };
        if need == 0 || kept.from <= need || need > kept.until {
            return Ok(Some(kept));
        }
        let mut longer = Coverage::clone(&kept);
        let mut failed = false;
        for _ in 0..MAX_DAYS {
            if longer.from <= need {
                break;
            }
            // The day of the second before the stretch: the one it begins in, or the one before at a day's start.
            let day = (longer.from - 1) / DAY;
            let tranche = match client.box_news(Some(day)).await {
                Ok(Some(tranche)) => tranche,
                Ok(None) => break,
                Err(_) => {
                    failed = true;
                    break;
                }
            };
            if !longer.extend_back(tranche) {
                break;
            }
        }
        let longer = Arc::new(longer);
        self.keep(Some(Arc::clone(&longer)));
        if failed { Err(DayFailed) } else { Ok(Some(longer)) }
    }
}

/// A day of the news could not be downloaded ([`News::coverage`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DayFailed;

#[cfg(test)]
mod tests;
