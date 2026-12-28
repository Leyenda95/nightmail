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
//! **And the boxes themselves, round by round** ([`RoundFile`], `GET /v1/boxes/round/<n>`). An app that asked for a
//! group whenever something came for it showed, to whoever watches its connection, when it receives. So a few seconds
//! after each round every app downloads the file of that round, the same bytes for all: the tags of the round and,
//! beside each, its box sealed under its own id. What is listed there is read from memory ([`News::find`]) and asks
//! for nothing. The files of the last rounds are kept (at most [`FILES_KEPT`] and [`FILES_BYTES`], never on disk); a
//! box listed before them is read by its group.
//!
//! The files continue the stretch ([`Chain`]): the recent tranche says which round is the last it holds whole, and the
//! file of the next one brings everything published since. Only the very next number of the same run of the server is
//! taken; anything else (a round without a file, one of another run, a malformed one) ends the chain and the recent
//! tranche begins it anew ([`News::follow`]). The numbers asked for follow the server's clock, within
//! [`MAX_FILES`] of the round closed last, and never what a list says alone.
//!
//! **What is kept here** ([`News`], in memory, one per session): the tags of a stretch of the server's time with no
//! hole in it ([`Coverage`]): every box made readable from `from` to `until` has its tag there. Each round its file, or
//! the recent tranche, is added to it if it continues it (its `from` is not later than the `until` held); if it does not (the app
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

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

use super::client::{MailError, MailboxClient};
use super::round_clock::RoundClock;
use crate::boxes::{Found, GROUP_NONCE_LENGTH, GROUP_SLOT_LENGTH, ReadCap};
use crate::transport::OwnPath;

const MAGIC: &[u8; 4] = b"NMC3";
const HEADER: usize = 48;
/// A tag (8) and the masked group of its box (3).
const ENTRY: usize = 11;
/// What 3 bytes hold: the group numbers go from 1 to this.
const GROUP_MASK: u32 = 0x00ff_ffff;
const TAG_LABEL: &[u8] = b"nightmail/box-news/v1";
const HOUR: u64 = 3600;
const DAY: u64 = 24 * HOUR;
/// Room for a tranche in an answer: the most tags the server keeps (2,000,000) and its header.
pub(crate) const BODY_LIMIT: usize = HEADER + ENTRY * 2_000_000;
const ROUND_MAGIC: &[u8; 4] = b"NMR1";
const ROUND_HEADER: usize = 48;
/// An entry of the list, and the box itself.
const ROUND_ENTRY: usize = ENTRY + GROUP_SLOT_LENGTH;
/// Room for the file of a round in an answer: the largest the server serves.
pub(crate) const ROUND_BODY_LIMIT: usize = 8 << 20;
/// Files asked for in one turn at most: further behind, the recent tranche is one request and says it all.
pub(crate) const MAX_FILES: u64 = 5;
/// Files of rounds kept, and their bytes: ten minutes of the server's default rounds.
const FILES_KEPT: usize = 20;
const FILES_BYTES: usize = 32 << 20;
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

/// Where a list or a file stands among the server's rounds: the number of the round, and the run of the server it
/// belongs to (drawn at each of its starts). Numbers follow each other only within a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chain {
    pub run: u64,
    pub round: u64,
}

fn number(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().expect("8 bytes"))
}

/// A tag and what follows it.
fn listed(entry: &[u8]) -> (u64, u32) {
    (number(entry, 0), u32::from_be_bytes([0, entry[8], entry[9], entry[10]]))
}

/// The boxes of one round, whole, as the server gave them (the format: `apps/server/src/boxes/format.ts`).
pub struct RoundFile {
    chain: Chain,
    until: u64,
    nonce: [u8; GROUP_NONCE_LENGTH],
    entries: Vec<u8>,
    /// Where each tag's entry is.
    places: HashMap<u64, usize>,
}

/// Leaves its bytes out of logs.
impl std::fmt::Debug for RoundFile {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "RoundFile({}, {} entries)", self.chain.round, self.places.len())
    }
}

impl RoundFile {
    /// `None` for anything that is not the whole file of round `round`, of rounds of `length` seconds.
    pub fn parse(body: &[u8], round: u64, length: u64) -> Option<Self> {
        let (header, entries) = body.split_at_checked(ROUND_HEADER)?;
        let chain = Chain { run: number(header, 4), round: number(header, 12) };
        let until = number(header, 20);
        let count = usize::try_from(u32::from_be_bytes(header[44..48].try_into().expect("4 bytes"))).ok()?;
        let whole = header.starts_with(ROUND_MAGIC) && entries.len() == count.checked_mul(ROUND_ENTRY)?;
        if !whole || chain.round != round || until.checked_div(length) != Some(round) {
            return None;
        }
        let places = entries.chunks_exact(ROUND_ENTRY).enumerate().map(|(i, entry)| (number(entry, 0), i * ROUND_ENTRY)).collect();
        let nonce = header[28..44].try_into().expect("16 bytes");
        Some(Self { chain, until, nonce, entries: entries.to_vec(), places })
    }

    fn tags(&self) -> impl Iterator<Item = (u64, u32)> {
        self.entries.chunks_exact(ROUND_ENTRY).map(listed)
    }

    /// What it holds for the box at `cap`'s position. `None`: nothing, or nothing its id opens.
    fn find(&self, cap: &ReadCap) -> Option<Found> {
        let at = *self.places.get(&tag(&cap.box_id()))?;
        let found = cap.find_in_round(&self.nonce, &self.entries[at + ENTRY..at + ROUND_ENTRY])?;
        (found != Found::Absent).then_some(found)
    }

    /// Tests: the body of a round's file as a server writes it, with what it has of each box and the box's group.
    #[cfg(test)]
    pub(crate) fn body(chain: Chain, until: u64, boxes: &[([u8; 32], u32, Found)]) -> Vec<u8> {
        let nonce: [u8; GROUP_NONCE_LENGTH] = crate::crypto::random_bytes();
        let mut entries: Vec<(u64, Vec<u8>)> = boxes
            .iter()
            .map(|(id, group, held)| {
                let (tag, mask) = listing(id);
                let slot = crate::boxes::round_slot(id, &nonce, held);
                (tag, [&tag.to_be_bytes()[..], &(mask ^ group).to_be_bytes()[1..], &slot].concat())
            })
            .collect();
        entries.sort_unstable_by_key(|(tag, _)| *tag);
        let mut body = ROUND_MAGIC.to_vec();
        for number in [chain.run, chain.round, until] {
            body.extend_from_slice(&number.to_be_bytes());
        }
        body.extend_from_slice(&nonce);
        body.extend_from_slice(&u32::try_from(entries.len()).expect("a test's round").to_be_bytes());
        entries.iter().for_each(|(_, entry)| body.extend_from_slice(entry));
        body
    }
}

/// One download: the tag of every box made readable from `from` to `until` that the server still holds, each with
/// its group as listed (masked).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tranche {
    /// The server's time as it answered.
    pub now: u64,
    pub from: u64,
    pub until: u64,
    /// The last round it holds whole, as it says (`None` in a day's): checked by whoever takes it ([`RoundClock::fits`]).
    pub chain: Option<Chain>,
    pub tags: Vec<(u64, u32)>,
}

impl Tranche {
    /// `None` for anything that is not a whole, well-formed tranche (one cut on the way included).
    pub fn parse(body: &[u8]) -> Option<Self> {
        let (header, tags) = body.split_at_checked(HEADER)?;
        let (now, from, until) = (number(header, 4), number(header, 12), number(header, 20));
        let chain = Chain { run: number(header, 28), round: number(header, 36) };
        let count = usize::try_from(u32::from_be_bytes(header[44..48].try_into().expect("4 bytes"))).ok()?;
        let whole = header.starts_with(MAGIC) && tags.len() == count.checked_mul(ENTRY)?;
        if !whole || from % HOUR != 0 || from > until || until > now {
            return None;
        }
        let chain = (chain.round > 0).then_some(chain);
        Some(Self { now, from, until, chain, tags: tags.chunks_exact(ENTRY).map(listed).collect() })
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
        body.extend_from_slice(&[0; 16]);
        body.extend_from_slice(&u32::try_from(entries.len()).expect("a test's tranche").to_be_bytes());
        for (tag, group) in entries {
            body.extend_from_slice(&tag.to_be_bytes());
            body.extend_from_slice(&group.to_be_bytes()[1..]);
        }
        body
    }

    /// Tests: `body` with `chain` as the last round it holds whole.
    #[cfg(test)]
    pub(crate) fn told(mut body: Vec<u8>, chain: Chain) -> Vec<u8> {
        body[28..36].copy_from_slice(&chain.run.to_be_bytes());
        body[36..44].copy_from_slice(&chain.round.to_be_bytes());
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
    /// The last round whose file is in the stretch: the next file must be the one after it. `None`: no file can
    /// continue it, and the recent tranche does.
    chain: Option<Chain>,
}

impl Coverage {
    fn of(tranche: Tranche) -> Self {
        Self { from: tranche.from, until: tranche.until, tags: tranche.tags.into_iter().collect(), chain: tranche.chain }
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
        // The files of the rounds it lists are still to be downloaded, for the boxes in them: unless they are too many.
        let behind = |held: &Chain, told: &Chain| {
            held.run == told.run && told.round.checked_sub(held.round).is_some_and(|behind| behind <= MAX_FILES)
        };
        if !matches!((&self.chain, &tranche.chain), (Some(held), Some(told)) if behind(held, told)) {
            self.chain = tranche.chain;
        }
        true
    }

    /// Adds the file of a round, if it is the next one of the same run; `false`, and nothing changes, if it is not.
    fn extend_by(&mut self, file: &RoundFile) -> bool {
        let next = self.chain.map(|chain| Chain { round: chain.round + 1, ..chain });
        if next != Some(file.chain) {
            return false;
        }
        self.chain = next;
        self.until = self.until.max(file.until);
        self.tags.extend(file.tags());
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

/// What the files of the rounds came to ([`News::follow`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Followed {
    /// The stretch has every round closed.
    Here,
    /// The round that has just closed has no file yet.
    Late,
    /// One could not be downloaded: the next turn goes on from the last one taken.
    Failed,
    /// They do not continue the stretch: the recent tranche says where to go on from.
    Cut,
}

/// The news of the boxes as this session holds them.
#[derive(Default)]
pub struct News {
    /// Held through each download: one at a time, each going on from what the one before left.
    downloading: tokio::sync::Mutex<()>,
    held: Mutex<Option<Arc<Coverage>>>,
    /// The server's rounds, as the lists and the times it tells give them.
    pub clock: RoundClock,
    /// The files of the last rounds, oldest first.
    files: Mutex<VecDeque<RoundFile>>,
}

impl News {
    /// The stretch as it is now: nothing is downloaded, and a download under way is not waited for.
    pub fn held(&self) -> Option<Arc<Coverage>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn keep(&self, stretch: Option<Arc<Coverage>>) {
        *self.held.lock().unwrap_or_else(|e| e.into_inner()) = stretch;
    }

    /// What the files of the last rounds hold for the box at `cap`'s position: nothing is asked of the server.
    pub fn find(&self, cap: &ReadCap) -> Option<Found> {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).iter().rev().find_map(|file| file.find(cap))
    }

    /// Forgets the files of the rounds.
    pub fn forget_files(&self) {
        self.files.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn keep_file(&self, file: RoundFile) {
        let mut files = self.files.lock().unwrap_or_else(|e| e.into_inner());
        files.push_back(file);
        while files.len() > FILES_KEPT || files.iter().map(|file| file.entries.len()).sum::<usize>() > FILES_BYTES {
            files.pop_front();
        }
    }

    /// Whether the files of the rounds can continue the stretch held.
    pub fn follows(&self) -> bool {
        self.held().is_some_and(|held| held.chain.is_some())
    }

    /// The stretch held is no longer continued by files: the next tranche says where they go on from.
    pub fn unfollow(&self) {
        let _ = self.held.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|held| Arc::make_mut(held).chain = None);
    }

    /// Downloads the file of each round closed since the last one in the stretch, in order, and adds them to it. What
    /// was had before one that fails is kept.
    pub async fn follow(&self, client: &MailboxClient) -> Followed {
        let _one = self.downloading.lock().await;
        let (Some(held), Some(closed), Some(length)) = (self.held(), self.clock.closed(), self.clock.length()) else {
            return Followed::Cut;
        };
        // The time held stopped with the computer: no round is known to have closed, and the list tells the time too.
        if self.clock.slept() {
            return Followed::Cut;
        }
        let Some(chain) = held.chain.filter(|_| held.tags.len() <= KEEP_TAGS) else { return Followed::Cut };
        // Too far behind; or ahead of the server's clock, which was set back (one ahead is a list taken as it closed).
        if closed.saturating_sub(chain.round) > MAX_FILES || chain.round > closed + 1 {
            self.unfollow();
            return Followed::Cut;
        }
        let mut longer = Coverage::clone(&held);
        let mut came = Followed::Here;
        for round in chain.round + 1..=closed {
            came = match client.box_round(round, length).await {
                Ok(Some((file, date))) => {
                    if let Some(date) = date {
                        self.clock.heard(date);
                    }
                    if longer.extend_by(&file) {
                        self.keep_file(file);
                        continue;
                    }
                    Followed::Cut
                }
                Ok(None) if round == closed => Followed::Late,
                Ok(None) | Err(MailError::Protocol) => Followed::Cut,
                Err(_) => Followed::Failed,
            };
            break;
        }
        if came == Followed::Cut {
            longer.chain = None;
        }
        self.keep(Some(Arc::new(longer)));
        came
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
        let mut tranche = match client.box_news_on(None, on).await {
            Ok(Some(tranche)) => tranche,
            Ok(None) => {
                self.keep(None);
                return Refreshed::Missing;
            }
            Err(_) => return Refreshed::Failed,
        };
        self.clock.heard(tranche.now);
        tranche.chain = tranche.chain.filter(|chain| self.clock.fits(chain.round, tranche.now));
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
