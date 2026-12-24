//! Long mail as parcels (`crate::parcel`, `crate::mail::send::parcels`,
//! `crate::mail::channels::parcels`): its pieces in the server's store, its ticket through the boxes.

use base64::Engine as _;

use super::held::{OTHERS, SOLE};
use super::paced::{Paced, every, paced};
use super::*;
use crate::parcel::{MAX_PIECE, PIECE_OVERHEAD};
use crate::mail::send::BatchDelivery;
use crate::store::{DeleteRule, Delivery};

const CAROL: &str = "carol@nightmail.local";
const MIB: usize = 1024 * 1024;

/// A text of `bytes` bytes whose every line is different, so that a part lost, repeated or moved shows.
pub(super) fn text(bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 16);
    let mut line = 0u64;
    while text.len() < bytes {
        text.push_str(&format!("{line:015}\n"));
        line += 1;
    }
    text.truncate(bytes);
    text
}

/// How many pieces a mail of about `bytes` bytes goes in.
fn pieces_for(bytes: usize) -> usize {
    bytes.div_ceil(MAX_PIECE - PIECE_OVERHEAD)
}

/// Alice and Bob, already writing to each other by boxes, on a server with the parcels' store.
pub(super) async fn parcel_world() -> World {
    let w = world(CONFIG, (true, true)).await;
    w.boxes.parcels.lock().unwrap().on = true;
    w.introduce().await;
    w
}

impl World {
    fn desk(&self) -> std::sync::MutexGuard<'_, ParcelDesk> {
        self.boxes.parcels.lock().unwrap()
    }

    /// Pieces ever written, and those still held.
    fn pieces(&self) -> (usize, usize) {
        self.desk().counts()
    }

    /// Requests of that method and kind (`""`: the piece itself, `"/erase"`) the store got.
    fn piece_asks(&self, method: &str, what: &str) -> usize {
        self.desk().asked(method, what)
    }

    /// Every request about a piece the store got.
    fn asks(&self) -> usize {
        self.desk().asked.len()
    }

    /// Pieces ever written and still held, and boxes ever written and still held.
    fn held(&self) -> ((usize, usize), (usize, usize)) {
        (self.desk().counts(), self.boxes.counts())
    }

    /// Another session of `of`'s profile over the same store: the app closed and opened again.
    fn reopened(&self, of: &Peer) -> Peer {
        over(&self.server.base, clone_box(&of.me), of.address, CONFIG, (of._dir.clone(), of.store.clone()), None)
    }

    /// Another installation of `of`'s profile, which knows its conversations.
    fn installation(&self, of: &Peer) -> Peer {
        let other = peer(&self.server.base, clone_box(&of.me), of.address, CONFIG, true);
        other.store.conversations_learned(&of.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
        other
    }
}

impl Peer {
    /// The text of the mail with that subject, as stored.
    fn body(&self, subject: &str) -> String {
        let list = self.store.list_messages(&MessageFilter::default()).unwrap();
        let found = list.iter().find(|m| m.parsed.subject.as_deref() == Some(subject)).expect("the mail is stored");
        let raw = self.store.get_message(found.id).unwrap().unwrap().raw;
        // Not through the parser, which shows only so much of a text: straight from the stored mail.
        let from = raw.windows(4).position(|window| window == b"\r\n\r\n").expect("a body") + 4;
        let headers = String::from_utf8_lossy(&raw[..from]).to_ascii_lowercase();
        let body = if headers.contains("content-transfer-encoding: base64") {
            let encoded: Vec<u8> = raw[from..].iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect();
            base64::engine::general_purpose::STANDARD.decode(encoded).unwrap()
        } else {
            raw[from..].to_vec()
        };
        String::from_utf8(body).unwrap().replace("\r\n", "\n")
    }

    fn has(&self, subject: &str) -> bool {
        self.store.list_messages(&MessageFilter::default()).unwrap().iter().any(|m| m.parsed.subject.as_deref() == Some(subject))
    }

    async fn again(&self, book: &Book, id: i64) {
        self.outbox.retry(book, id).await.unwrap();
        self.by_turns(book).await;
    }
}

// ---------- Which way a mail goes ----------

#[tokio::test]
async fn a_parcel_is_for_what_does_not_fit_in_four_boxes_to_somebody_whose_channel_we_hold() {
    let w = parcel_world().await;
    let World { alice, bob, .. } = &w;
    let (from, to, seed) = (alice.me.addr_key, bob.me.addr_key, alice.me.auth_seed);
    let most = boxes::room_in(MAX_BOXES) - WRAPPER_OVERHEAD;
    let way = |length: usize| async move {
        let prepared = alice.channels.prepare(from, &seed, to, &vec![0; length]).await.unwrap().unwrap();
        (prepared.private, prepared.parcel)
    };
    assert_eq!(way(most).await, (true, false), "exactly four boxes");
    assert_eq!(way(most + 1).await, (false, true), "one byte more");
    assert_eq!(way(e2e::MAX_MAIL_LENGTH).await, (false, true));
    // To somebody who gave us no channel, neither way: the public mailbox, as always.
    let stranger = alice.channels.prepare(from, &seed, [9; 32], &vec![0; most + 1]).await.unwrap().unwrap();
    assert!(!stranger.private && !stranger.parcel);
}

#[tokio::test]
async fn at_the_edge_four_boxes_take_the_whole_mail_and_one_byte_more_makes_a_parcel_of_one_small_piece() {
    let w = parcel_world().await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    let mailbox = fake.delivered_to(&bob.me);
    // The longest body that still goes by boxes, found by trying (every subject here is as long as the others): the
    // mail around it has a few hundred bytes.
    let (mut fits, mut too_long) = (14_000, 16_400);
    while too_long - fits > 1 {
        let middle = (fits + too_long) / 2;
        let before = w.pieces().0;
        alice.send(book, bob, "tanteo", &text(middle)).await;
        if w.pieces().0 == before { fits = middle } else { too_long = middle }
    }
    let (pieces, written) = (w.pieces().0, boxes.counts().0);
    alice.send(book, bob, "cuatro", &text(fits)).await;
    assert_eq!((w.pieces().0 - pieces, boxes.counts().0 - written), (0, 4));
    alice.send(book, bob, "unomas", &text(fits + 1)).await;
    assert_eq!((w.pieces().0 - pieces, boxes.counts().0 - written), (1, 4 + 1), "one piece, and one box for its ticket");
    let last = w.desk().asked.iter().rev().find(|(method, _)| method == "POST").cloned().unwrap();
    let name: [u8; 32] = hex::decode(&last.1).unwrap().try_into().unwrap();
    assert_eq!(w.desk().pieces[&name].as_ref().unwrap().len(), 32_768, "the smallest size");
    assert_eq!(fake.delivered_to(&bob.me), mailbox, "nothing went to the public mailbox");
    // Two parcels at each reading: the ones of the trying come first.
    while bob.channels.poll(book).await > 0 {}
    assert!(bob.body("cuatro") == text(fits) && bob.body("unomas") == text(fits + 1));
}

#[tokio::test]
async fn a_long_mail_goes_in_pieces_and_only_its_ticket_through_a_box() {
    let w = parcel_world().await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    let (mailbox, written) = (fake.delivered_to(&bob.me), boxes.counts().0);
    // Just under five megabytes: two whole pieces and what is left in one of 1 MiB.
    let body = text(5 * MIB - 4096);
    let sent = alice.send(book, bob, "largo", &body).await;
    assert_eq!(w.pieces(), (3, 3));
    let mut sizes: Vec<usize> = w.desk().pieces.values().flatten().map(Vec::len).collect();
    sizes.sort_unstable();
    assert_eq!(sizes, [MIB, MAX_PIECE, MAX_PIECE]);
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0 - written), (mailbox, 1));
    assert_eq!(alice.store.sent_recipients(sent).unwrap()[0].delivery, Delivery::Boxed);
    assert_eq!(alice.store.parcel_out_counts().unwrap(), (0, 0), "nothing more to remember of it");
    assert!(alice.store.sent_copy(sent).unwrap().is_some(), "its copy for «Sent» is queued like any mail's");
    // The ticket's box is a box like any other, and says nothing of the pieces: no name, no size.
    let names: Vec<[u8; 32]> = w.desk().pieces.keys().copied().collect();
    for record in boxes.records() {
        assert_eq!(record.len(), boxes::RECORD_LENGTH);
        assert!(names.iter().all(|name| !record.windows(32).any(|window| window == name)));
    }
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.body("largo") == body);
    assert_eq!(bob.store.parcel_in_counts().unwrap(), (0, 1, 0, 0), "handed on, and no piece kept twice");
    // Read again, nothing comes twice and nothing is asked of the store again.
    let asked = w.asks();
    assert_eq!((bob.channels.poll(book).await, w.asks()), (0, asked));
    // Reading deletes nothing, and Bob's answer tells Alice that he has it.
    assert_eq!(w.pieces(), (3, 3));
    bob.send(book, alice, "re: largo", "recibido").await;
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.store.sent_recipients(sent).unwrap()[0].delivery, Delivery::Received);
}

/// The longest mail there is. Run alone, it also says how much memory the whole test took:
/// `cargo test --lib the_longest_mail -- --nocapture`.
#[tokio::test]
async fn the_longest_mail_of_25_mib_goes_and_comes_whole_in_thirteen_pieces() {
    let w = parcel_world().await;
    let World { fake, book, alice, bob, .. } = &w;
    let mailbox = fake.delivered_to(&bob.me);
    // What the mail's own fields take is some hundreds of bytes.
    let body = text(e2e::MAX_MAIL_LENGTH - 1024);
    let started = std::time::Instant::now();
    alice.send(book, bob, "veinticinco", &body).await;
    let up = started.elapsed();
    assert_eq!(w.pieces(), (13, 13));
    assert!(w.desk().pieces.values().flatten().all(|piece| piece.len() == MAX_PIECE));
    assert_eq!(fake.delivered_to(&bob.me), mailbox);
    let started = std::time::Instant::now();
    assert_eq!(bob.channels.poll(book).await, 1);
    let down = started.elapsed();
    assert!(bob.body("veinticinco") == body);
    let peak = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| status.lines().find(|line| line.starts_with("VmHWM:")).map(str::to_owned))
        .unwrap_or_default();
    eprintln!("25 MiB: up in {up:?}, down in {down:?}; {peak} (the whole test process, the fake server's copies included)");
    // One byte more than a mail may be is refused before anything goes anywhere.
    let too_long = Zeroizing::new(text(e2e::MAX_MAIL_LENGTH));
    assert!(alice.outbox.send(book, &alice.me.addr_key, &[BOB.into()], "demasiado", too_long, None).await.is_err());
    assert_eq!(w.pieces(), (13, 13));
}

// ---------- Cut half way ----------

#[tokio::test]
async fn an_upload_cut_half_way_goes_on_with_what_is_missing_and_no_ticket_goes_before_the_last_piece() {
    let w = parcel_world().await;
    let World { boxes, book, alice, bob, .. } = &w;
    let body = text(9 * MIB);
    let total = pieces_for(9 * MIB);
    let written = boxes.counts().0;
    w.desk().writes_left = Some(2);
    let sent = alice.try_send(book, bob, "a trozos", &body).await;
    // A `503` on a piece is the server unable to keep it now (`cannot-store`): it waits for its turn again by
    // itself, «En cola», a few minutes.
    assert_eq!(alice.state(sent), SentState::Queued);
    assert!(alice.store.sent_recipients(sent).unwrap()[0].due_at.is_some_and(|due| due > local_now()));
    assert_eq!((w.pieces().0, boxes.counts().0 - written), (2, 0), "no ticket for a parcel that is not whole");
    assert_eq!(alice.store.parcel_out_counts().unwrap(), (1, 0));
    assert_eq!(bob.channels.poll(book).await, 0);
    // The server is back: only the missing pieces go, under the names they would have had.
    w.desk().writes_left = None;
    let before = w.piece_asks("POST", "");
    alice.its_moment(book, sent).await;
    assert_eq!(alice.state(sent), SentState::Sent);
    assert_eq!((w.piece_asks("POST", "") - before, w.pieces().0), (total - 2, total));
    assert_eq!(boxes.counts().0 - written, 1);
    assert_eq!(alice.store.parcel_out_counts().unwrap(), (0, 0));
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.body("a trozos") == body);
}

#[tokio::test]
async fn an_app_closed_or_locked_in_the_middle_of_an_upload_goes_on_when_it_is_back() {
    let w = parcel_world().await;
    let World { boxes, book, alice, bob, .. } = &w;
    let body = text(9 * MIB);
    let total = pieces_for(9 * MIB);
    let written = boxes.counts().0;
    // Locked: one piece never gets its answer, and the delivery is dropped while it waits, as a lock drops it.
    w.desk().hang_write = true;
    // Dropped once the piece that hangs was asked for (and not before 1.5 s): a loaded machine may take longer than
    // that to seal the first pieces, and the write left to hang would then hang the session opened later instead.
    let started = tokio::time::Instant::now();
    let hung = async {
        while w.desk().hang_write {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep_until(started + Duration::from_millis(1500)).await;
    };
    let still_going = tokio::select! {
        _ = alice.try_send(book, bob, "con cierre", &body) => false,
        () = hung => true,
    };
    assert!(still_going, "it was still going");
    let there = w.pieces().0;
    assert!(there < total && boxes.counts().0 == written);
    let sent = alice.store.list_sent(&Default::default()).unwrap().iter().find(|m| m.subject == "con cierre").unwrap().id;
    // Closed and opened again: another session over the same store finds the upload and ends it.
    let reopened = w.reopened(alice);
    let before = w.piece_asks("POST", "");
    reopened.again(book, sent).await;
    assert_eq!(reopened.state(sent), SentState::Sent);
    assert_eq!(w.pieces().0, total, "the same parcel: no piece under another name");
    // What the first session did not get noted as sent goes again (at most the ones that were on their way).
    let again = w.piece_asks("POST", "") - before;
    assert!((total - there..=total - there + crate::mail::channels::parcels::PIECES_AT_ONCE).contains(&again), "{again} pieces went again");
    assert_eq!(boxes.counts().0 - written, 1);
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.body("con cierre") == body);
}

#[tokio::test]
async fn a_download_cut_half_way_or_an_app_closed_meanwhile_goes_on_with_what_is_missing() {
    let w = parcel_world().await;
    let World { book, alice, bob, .. } = &w;
    let body = text(9 * MIB);
    let total = pieces_for(9 * MIB);
    alice.send(book, bob, "a medias", &body).await;
    let owed = || bob.store.receipts_owed(&bob.me.addr_key, &alice.me.addr_key, 100).unwrap().len();
    let owed_before = owed();
    // The server gives two pieces and then fails.
    w.desk().reads_left = Some(2);
    assert_eq!(bob.channels.poll(book).await, 0);
    assert_eq!(bob.store.parcel_in_counts().unwrap(), (1, 0, 0, 2), "the ticket is noted, two pieces are kept");
    assert!(!bob.has("a medias") && owed() == owed_before, "no mail and no receipt for a parcel that is not whole");
    // One more piece, and the app is closed.
    w.desk().reads_left = Some(1);
    assert_eq!(bob.channels.poll(book).await, 0);
    let reopened = w.reopened(bob);
    assert_eq!(reopened.store.parcel_in_counts().unwrap(), (1, 0, 0, 3));
    w.desk().reads_left = None;
    let before = w.piece_asks("GET", "");
    assert_eq!(reopened.channels.poll(book).await, 1);
    assert_eq!(w.piece_asks("GET", "") - before, total - 3, "only what was missing is asked for");
    assert!(reopened.body("a medias") == body);
    assert_eq!(owed(), owed_before + 1);
}

// ---------- A parcel that is not as it was sealed ----------

#[tokio::test]
async fn a_ticket_whose_pieces_are_not_there_yet_waits_for_them() {
    let w = parcel_world().await;
    let World { boxes, book, alice, bob, .. } = &w;
    bob.held(Some(SOLE));
    let body = text(3 * MIB);
    alice.send(book, bob, "antes de tiempo", &body).await;
    // The ticket is read and no piece is there (they should have come first: a server that lost them, or lies).
    let pieces = std::mem::take(&mut w.desk().pieces);
    let boxes_held = boxes.counts().1;
    assert_eq!(bob.channels.poll(book).await, 0);
    assert_eq!(bob.channels.poll(book).await, 0);
    assert_eq!(bob.store.parcel_in_counts().unwrap(), (1, 0, 0, 0));
    assert_eq!(boxes.counts().1, boxes_held, "the ticket's box is not collected");
    assert_eq!(w.piece_asks("POST", "/erase"), 0);
    w.desk().pieces = pieces;
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.body("antes de tiempo") == body);
}

#[tokio::test]
async fn a_piece_damaged_swapped_or_missing_is_never_acknowledged_and_never_erased() {
    let w = parcel_world().await;
    let World { boxes, book, alice, bob, .. } = &w;
    // The only installation, with deletion on: whatever it took as received it would erase at once.
    bob.held(Some(SOLE));
    let body = text(5 * MIB);
    let sent = alice.send(book, bob, "en mal estado", &body).await;
    let good = w.desk().pieces.clone();
    let whole: Vec<[u8; 32]> = good.iter().filter(|(_, piece)| piece.as_ref().unwrap().len() == MAX_PIECE).map(|(name, _)| *name).collect();
    let boxes_held = boxes.counts().1;
    let nothing_taken = |why: &str| {
        assert!(!bob.has("en mal estado"), "{why}: no mail");
        assert_eq!(bob.store.receipts_owed(&bob.me.addr_key, &alice.me.addr_key, 100).unwrap().len(), 0, "{why}: no receipt");
        assert_eq!((w.piece_asks("POST", "/erase"), boxes.counts().1), (0, boxes_held), "{why}: nothing erased");
    };
    // One byte changed in a piece.
    w.desk().pieces.get_mut(&whole[0]).unwrap().as_mut().unwrap()[1000] ^= 1;
    assert_eq!(bob.channels.poll(book).await, 0);
    nothing_taken("damaged");
    // Two pieces of the same size, each in the other's place.
    w.desk().pieces = good.clone();
    let (first, second) = (good[&whole[0]].clone(), good[&whole[1]].clone());
    w.desk().pieces.insert(whole[0], second);
    w.desk().pieces.insert(whole[1], first);
    assert_eq!(bob.channels.poll(book).await, 0);
    nothing_taken("swapped");
    // A piece that is not there, and one cut to another size.
    w.desk().pieces = good.clone();
    w.desk().pieces.remove(&whole[1]);
    w.desk().pieces.get_mut(&whole[0]).unwrap().as_mut().unwrap().truncate(MIB);
    assert_eq!(bob.channels.poll(book).await, 0);
    nothing_taken("missing");
    // Bob writes meanwhile: his mail brings no receipt for it, and Alice goes on seeing it as left in the boxes.
    bob.send(book, alice, "otra cosa", "sin acuse").await;
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.store.sent_recipients(sent).unwrap()[0].delivery, Delivery::Boxed);
    // As it was sealed again: stored, acknowledged, and only now erased, with its box.
    w.desk().pieces = good;
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.body("en mal estado") == body);
    assert_eq!((w.pieces(), boxes.counts().1), ((3, 0), boxes_held), "the ticket's box went; Bob's own is there");
    bob.send(book, alice, "ahora sí", "con acuse").await;
    alice.channels.poll(book).await;
    assert_eq!(alice.store.sent_recipients(sent).unwrap()[0].delivery, Delivery::Received);
}

// ---------- Who erases, and when ----------

#[tokio::test]
async fn with_deletion_off_every_installation_finds_the_parcel_and_nothing_is_ever_erased() {
    let w = parcel_world().await;
    let World { book, alice, bob, .. } = &w;
    let body = text(3 * MIB);
    alice.send(book, bob, "para los dos", &body).await;
    let held = w.held();
    assert_eq!(bob.channels.poll(book).await, 1);
    let other = w.installation(bob);
    assert_eq!(other.channels.poll(book).await, 1);
    assert!(bob.body("para los dos") == body && other.body("para los dos") == body);
    bob.channels.poll(book).await;
    other.channels.poll(book).await;
    assert_eq!((w.held(), w.piece_asks("POST", "/erase")), (held, 0));
    assert_eq!((bob.store.held_counts().unwrap(), other.store.held_counts().unwrap()), ((0, 0), (0, 0)));
}

#[tokio::test]
async fn with_deletion_on_a_parcel_goes_with_its_box_when_every_installation_has_it_or_after_the_week() {
    let w = parcel_world().await;
    let World { boxes, book, alice, bob, .. } = &w;
    let said = bob.held(Some(OTHERS));
    let body = text(3 * MIB);
    alice.send(book, bob, "uno", &body).await;
    let ((pieces, _), (_, boxes_held)) = w.held();
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.channels.poll(book).await;
    assert_eq!((w.pieces(), boxes.counts().1), ((pieces, pieces), boxes_held), "held and noted, not erased");
    // The other installation still finds it, whole.
    let other = w.installation(bob);
    assert_eq!(other.channels.poll(book).await, 1);
    assert!(other.body("uno") == body);
    // Nothing can be said now (a clock far from the server's, the channel unread): nothing goes.
    *said.lock().unwrap() = None;
    bob.channels.poll(book).await;
    assert_eq!(w.pieces(), (pieces, pieces));
    // The other one says it has it: the pieces are erased and the ticket's box collected.
    let device = [7; 16];
    let unit = bob.store.held_untold(10).unwrap().into_iter().find(|unit| unit.kind == crate::store::BOXED).unwrap();
    bob.store.held_by(unit.kind, &unit.addr_key, &[unit.id], &device, None, 0).unwrap();
    *said.lock().unwrap() = Some(DeleteRule { everyone: Some(vec![device]), before: i64::MIN });
    bob.channels.poll(book).await;
    assert_eq!((w.pieces(), boxes.counts().1), ((pieces, 0), boxes_held - 1));
    assert_eq!(w.piece_asks("POST", "/erase"), pieces);
    assert!(bob.body("uno") == body, "the mail stays where it is kept");
    // Or nobody says anything, and a week after the first download it goes.
    alice.send(book, bob, "dos", &body).await;
    *said.lock().unwrap() = Some(DeleteRule { everyone: None, before: local_now() - 7 * DAY });
    bob.channels.server_at(local_now());
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.store.age_held(6 * DAY).unwrap();
    bob.channels.poll(book).await;
    assert_eq!(w.pieces(), (2 * pieces, pieces));
    bob.store.age_held(2 * DAY).unwrap();
    bob.channels.poll(book).await;
    assert_eq!(w.pieces(), (2 * pieces, 0));
}

#[tokio::test]
async fn an_installation_that_reads_the_ticket_after_the_parcel_was_erased_stops_asking() {
    let w = parcel_world().await;
    let World { book, alice, bob, .. } = &w;
    alice.send(book, bob, "tarde", &text(3 * MIB)).await;
    // The other installation reads the ticket and cannot get the pieces yet.
    let other = w.installation(bob);
    w.desk().reads_left = Some(0);
    assert_eq!(other.channels.poll(book).await, 0);
    assert_eq!(other.store.parcel_in_counts().unwrap(), (1, 0, 0, 0));
    // Meanwhile this one, which believes it is alone, stores the mail and erases the parcel.
    w.desk().reads_left = None;
    bob.held(Some(SOLE));
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(w.pieces().1, 0);
    assert_eq!(other.channels.poll(book).await, 0);
    assert_eq!(other.store.parcel_in_counts().unwrap(), (0, 0, 1, 0), "gone for good: not asked for again");
    let asked = w.asks();
    other.channels.poll(book).await;
    assert_eq!(w.asks(), asked);
}

/// A piece said to be gone without the secret that erased it is asked for again, and its mail is not lost.
#[tokio::test]
async fn a_piece_said_to_be_gone_without_proof_does_not_lose_the_parcel() {
    let w = parcel_world().await;
    let World { book, alice, bob, .. } = &w;
    alice.send(book, bob, "largo", &text(3 * MIB)).await;
    w.desk().lying = true;
    assert_eq!(bob.channels.poll(book).await, 0);
    assert_eq!(bob.store.parcel_in_counts().unwrap(), (1, 0, 0, 0), "still wanted, not lost");
    w.desk().lying = false;
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(bob.store.parcel_in_counts().unwrap().2, 0);
}

#[tokio::test]
async fn the_writer_erases_only_what_never_got_a_ticket() {
    let w = parcel_world().await;
    let World { boxes, book, alice, bob, .. } = &w;
    // Deleted from «Sent» while its pieces were going up: they are erased, and no ticket ever goes.
    w.desk().writes_left = Some(2);
    let written = boxes.counts().0;
    let cut = alice.try_send(book, bob, "me arrepiento", &text(9 * MIB)).await;
    assert_eq!(w.pieces(), (2, 2));
    alice.outbox.delete(cut).await.unwrap();
    assert_eq!(alice.store.parcel_out_counts().unwrap(), (0, 1));
    w.desk().writes_left = None;
    alice.channels.poll(book).await;
    assert_eq!((w.pieces(), alice.store.parcel_out_counts().unwrap()), ((2, 0), (0, 0)));
    assert_eq!(boxes.counts().0, written);
    // An upload left for longer than the pieces should wait starts again, and the old pieces are erased.
    w.desk().writes_left = Some(1);
    alice.outbox.ask_again();
    let stale = alice.try_send(book, bob, "de ayer", &text(3 * MIB)).await;
    assert_eq!(w.pieces(), (3, 1));
    alice.store.age_parcels_out(13 * 3600).unwrap();
    w.desk().writes_left = None;
    alice.its_moment(book, stale).await;
    assert_eq!((alice.state(stale), w.pieces()), (SentState::Sent, (3 + 2, 1 + 2)));
    alice.channels.poll(book).await;
    assert_eq!(w.pieces(), (5, 2), "the piece of the first try is gone");
    // Delivered, a parcel is its reader's: deleting the mail from «Sent» erases nothing.
    alice.outbox.delete(stale).await.unwrap();
    alice.channels.poll(book).await;
    assert_eq!(w.pieces(), (5, 2));
    assert_eq!(bob.channels.poll(book).await, 1);
}

// ---------- Its time on the server ----------

#[tokio::test]
async fn a_parcel_that_expires_unread_is_told_to_its_writer_as_undelivered_and_forgotten_by_the_reader() {
    let w = parcel_world().await;
    let World { boxes, book, alice, bob, .. } = &w;
    let sent = alice.send(book, bob, "caduca", &text(3 * MIB)).await;
    // Bob reads the ticket while the store does not answer, and then is away past everything's time.
    w.desk().reads_left = Some(0);
    assert_eq!(bob.channels.poll(book).await, 0);
    w.desk().pieces.clear();
    boxes.boxes.lock().unwrap().clear();
    w.desk().reads_left = None;
    assert_eq!(bob.channels.poll(book).await, 0, "not there any more: asked for again, to no avail");
    assert_eq!(bob.store.parcel_in_counts().unwrap(), (1, 0, 0, 0));
    bob.channels.skew(76 * DAY);
    let back = w.reopened(bob);
    back.channels.skew(76 * DAY);
    back.channels.poll(book).await;
    assert_eq!(back.store.parcel_in_counts().unwrap(), (0, 0, 0, 0), "forgotten with the server's time for it");
    // And Alice, who never got a receipt, is told so once the whole wait is over.
    assert_eq!(alice.delivery(sent), Delivery::Boxed);
    alice.days_go_by(book, 80).await;
    alice.server_in(80);
    alice.channels.poll(book).await;
    assert_eq!(alice.delivery(sent), Delivery::Undelivered);
}

// ---------- Several recipients ----------

#[tokio::test]
async fn each_recipient_gets_a_parcel_of_its_own_and_one_erasing_its_own_takes_nothing_from_the_other() {
    let w = parcel_world().await;
    let World { fake, book: _, alice, bob, server, .. } = &w;
    let carol_box = TestBox::new(0xc0);
    fake.add_box(&carol_box);
    let book = &Book(vec![entry(&alice.me, ALICE), entry(&bob.me, BOB), entry(&carol_box, CAROL)]);
    let carol = peer(&server.base, carol_box, CAROL, CONFIG, true);
    alice.send(book, &carol, "hola", "primera").await;
    assert_eq!(carol.fetch(book).await, 1);
    carol.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!(alice.channels.poll(book).await, 1);
    let mailboxes = (fake.delivered_to(&bob.me), fake.delivered_to(&carol.me));

    let body = Zeroizing::new(text(3 * MIB));
    let to = [BOB.to_owned(), CAROL.to_owned()];
    let sent = alice.outbox.send(book, &alice.me.addr_key, &to, "a los dos", body.clone(), None).await.unwrap();
    // The first one went before `send` returned; the other has a moment of its own, later: here it goes now.
    alice.store.set_recipient_due(sent, 1, 0).unwrap();
    alice.outbox.deliver_due(book, sent, 1).await.unwrap();
    let states: Vec<SentState> = alice.store.sent_recipients(sent).unwrap().iter().map(|r| r.state).collect();
    assert_eq!(states, [SentState::Sent; 2]);
    let each = pieces_for(3 * MIB);
    assert_eq!(w.pieces(), (2 * each, 2 * each), "the same mail, sealed apart for each: no name in common");
    assert_eq!((fake.delivered_to(&bob.me), fake.delivered_to(&carol.me)), mailboxes);
    assert!(alice.store.sent_copy(sent).unwrap().is_some());
    // Bob, alone and with deletion on, erases his own. Carol's is whole.
    bob.held(Some(SOLE));
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(w.pieces(), (2 * each, each));
    assert_eq!(carol.channels.poll(book).await, 1);
    assert!(bob.body("a los dos") == *body && carol.body("a los dos") == *body);
    // And each one's answer acknowledges it for itself.
    bob.send(book, alice, "re: bob", "recibido").await;
    alice.channels.poll(book).await;
    let delivery: Vec<Delivery> = alice.store.sent_recipients(sent).unwrap().iter().map(|r| r.delivery).collect();
    assert_eq!(delivery, [Delivery::Received, Delivery::Boxed]);
}

// ---------- Where there is no store, or no room ----------

#[tokio::test]
async fn without_the_store_the_long_mail_waits_and_goes_once_there_is_one() {
    let w = world(CONFIG, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    let (mailbox, written) = (fake.delivered_to(&bob.me), boxes.counts().0);
    let body = text(3 * MIB);
    let sent = alice.try_send(book, bob, "sin almacén", &body).await;
    assert_eq!(alice.state(sent), SentState::Queued);
    assert!(alice.outbox.waits_for_server(sent));
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (mailbox, written), "neither the mailbox nor a ticket");
    // Not one piece was sent to be refused: the question that comes first said there is no store.
    assert!(!w.server.requests().iter().any(|r| r.method == "POST" && r.target.starts_with("/v1/parcels/")));
    // Short mail goes on by boxes meanwhile.
    alice.send(book, bob, "corto", "por el canal").await;
    assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0 - written), (mailbox, 1));
    w.desk().on = true;
    alice.its_moment(book, sent).await;
    assert_eq!((alice.state(sent), fake.delivered_to(&bob.me)), (SentState::Sent, mailbox));
    assert_eq!(bob.channels.poll(book).await, 2);
    assert!(bob.body("sin almacén") == body);
}

/// A clock put right by a second or two between two tries does not send again what the server has.
#[tokio::test]
async fn a_clock_set_back_a_little_does_not_begin_the_parcel_again() {
    for (back, pieces) in [(60, (2, 2)), (2 * 3600, (3, 3))] {
        let w = parcel_world().await;
        let World { book, alice, bob, .. } = &w;
        *w.desk() = ParcelDesk { on: true, writes_left: Some(1), refuse_with: Some(503), ..ParcelDesk::default() };
        let sent = alice.try_send(book, bob, "reloj", &text(3 * MIB)).await;
        assert_eq!((alice.state(sent), w.pieces().0), (SentState::Queued, 1));
        alice.store.age_parcels_out(-back).unwrap();
        w.desk().writes_left = None;
        alice.its_moment(book, sent).await;
        assert_eq!((alice.state(sent), w.pieces()), (SentState::Sent, pieces), "{back} s");
    }
}

#[tokio::test]
async fn whatever_the_store_refuses_the_long_mail_waits_with_what_went_up() {
    for status in [404, 405, 507, 400, 413, 503] {
        let w = parcel_world().await;
        let World { fake, boxes, book, alice, bob, .. } = &w;
        let (mailbox, written) = (fake.delivered_to(&bob.me), boxes.counts().0);
        // One piece of a mail of two is taken.
        *w.desk() = ParcelDesk { on: true, writes_left: Some(1), refuse_with: Some(status), ..ParcelDesk::default() };
        let body = text(3 * MIB);
        let sent = alice.try_send(book, bob, "sin sitio", &body).await;
        for _ in 0..3 {
            assert_eq!(alice.state(sent), SentState::Queued, "{status}");
            assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (mailbox, written), "{status}");
            alice.its_moment(book, sent).await;
        }
        w.desk().writes_left = None;
        let before = w.pieces().0;
        alice.its_moment(book, sent).await;
        assert_eq!((alice.state(sent), fake.delivered_to(&bob.me)), (SentState::Sent, mailbox), "{status}");
        assert_eq!((before, w.pieces()), (1, (2, 2)), "{status}: only what was missing went, under the same names");
        assert_eq!(bob.channels.poll(book).await, 1);
        assert!(bob.body("sin sitio") == body);
    }
}

#[tokio::test]
async fn with_the_boxes_off_long_mail_goes_exactly_as_without_them() {
    for on in [(false, false), (true, false), (false, true)] {
        let w = world(CONFIG, on).await;
        w.boxes.parcels.lock().unwrap().on = true;
        let World { fake, boxes, book, alice, bob, .. } = &w;
        alice.send(book, bob, "hola", "primera").await;
        assert_eq!(bob.fetch(book).await, 1);
        bob.send(book, alice, "re: hola", "respuesta").await;
        alice.fetch(book).await;
        alice.channels.poll(book).await;
        let body = text(3 * MIB);
        alice.send(book, bob, "largo", &body).await;
        assert_eq!((fake.delivered_to(&bob.me), boxes.counts().0), (2, 0), "{on:?}");
        assert_eq!(is_wrapped(&w.last_envelope(bob).await), on.0, "{on:?}");
        assert!(!w.server.requests().iter().any(|r| r.target.starts_with("/v1/parcels/")), "{on:?}: the store is never asked");
        assert_eq!(bob.fetch(book).await, 1);
        assert!(bob.body("largo") == body);
        assert_eq!((alice.store.parcel_out_counts().unwrap(), bob.store.parcel_in_counts().unwrap()), ((0, 0), (0, 0, 0, 0)));
    }
}

// ---------- The pace ----------

/// Alice's cover traffic runs; she and Bob already write to each other by boxes, on a server with the store.
async fn paced_world() -> Paced {
    let p = paced(every(25), true).await;
    {
        let World { book, alice, bob, .. } = &p.w;
        alice.send(book, bob, "hola", "primera").await;
        assert_eq!(bob.fetch(book).await, 1);
        bob.send(book, alice, "re: hola", "respuesta").await;
        assert_eq!(alice.channels.poll(book).await, 1);
        p.w.desk().on = true;
    }
    p
}

#[tokio::test]
async fn the_pieces_take_no_moment_of_the_pace_and_the_ticket_takes_one() {
    let p = paced_world().await;
    let Paced { w, cover, .. } = &p;
    let World { book, alice, bob, .. } = w;
    let before = cover.counts().real_writes;
    let body = text(9 * MIB);
    let sent = alice.send(book, bob, "al ritmo", &body).await;
    assert_eq!(alice.state(sent), SentState::Sent);
    assert_eq!(w.pieces().0, pieces_for(9 * MIB));
    assert_eq!(cover.counts().real_writes - before, 1, "five pieces and one box: one moment");
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.body("al ritmo") == body);
}

#[tokio::test]
async fn a_parcel_still_going_up_holds_back_no_box_of_another_mail() {
    let p = paced_world().await;
    let World { boxes, book, alice, bob, .. } = &p.w;
    let written = boxes.counts().0;
    let send = |subject: &'static str, body: String| async move {
        let body = Zeroizing::new(body);
        alice.outbox.send(book, &alice.me.addr_key, &[BOB.into()], subject, body, None).await.unwrap()
    };
    // One piece of the long mail never gets its answer.
    p.w.desk().hang_write = true;
    let long = send("largo", text(9 * MIB)).await;
    let short = send("corto", "mientras tanto".into()).await;
    let first = alice.outbox.claim(alice.outbox.turn().await).await.unwrap().unwrap();
    let second = alice.outbox.claim(alice.outbox.turn().await).await.unwrap().unwrap();
    let going = alice.outbox.deliver_claimed(book, first);
    tokio::pin!(going);
    tokio::select! {
        () = &mut going => panic!("the long mail cannot have gone: a piece of it hangs"),
        () = alice.outbox.deliver_claimed(book, second) => {}
    }
    assert_eq!((alice.state(short), alice.state(long)), (SentState::Sent, SentState::Queued));
    assert_eq!(boxes.counts().0 - written, 1, "the short mail's box went; no ticket yet");
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.has("corto") && !bob.has("largo"));
}

// ---------- The real server ----------

/// The real Mailbox API with the private boxes and whatever `env` adds
/// (`apps/server/test/serve-mailbox-api.ts`), for Alice and Bob.
async fn real_server(alice: &TestBox, bob: &TestBox, env: &[(&str, &str)]) -> (Child, BaseUrl) {
    use std::io::BufRead;
    let listed = |tb: &TestBox| {
        serde_json::json!({
            "addrKey": hex::encode(tb.addr_key),
            "encPk": hex::encode(tb.enc_pk()),
            "authPk": hex::encode(tb.auth_public()),
        })
    };
    let script = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/test/serve-mailbox-api.ts");
    let mut child = std::process::Command::new("node")
        .arg(script)
        .arg(serde_json::json!([listed(alice), listed(bob)]).to_string())
        .env("NIGHTMAIL_BOXES", "on")
        .envs(env.iter().copied())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node");
    let stdout = child.stdout.take().unwrap();
    let child = Child(child);
    let line = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::BufReader::new(stdout).read_line(&mut line).map(|_| line)
    })
    .await
    .unwrap()
    .unwrap();
    let base = BaseUrl::parse(line.trim()).expect("the server's base URL");
    crate::mail::fake_mailbox::hand_in_keys(&base, &[alice, bob]).await;
    (child, base)
}

/// The first mail and its answer: from then on the two write to each other by boxes.
async fn introduce(book: &Book, alice: &Peer, bob: &Peer) {
    alice.send(book, bob, "hola", "primera").await;
    assert_eq!(bob.fetch(book).await, 1);
    bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!(alice.channels.poll(book).await, 1);
}

/// Long mail against the real Mailbox API (`apps/server/test/serve-mailbox-api.ts`: the real routes, store and checks
/// of the boxes and of the parcels): a mail of 25 MiB by parcel, read by two installations and erased with its box;
/// then a store with no room, and a server without the store, where it waits. Needs `node` 24 on the PATH (nvm) and the repo's
/// `node_modules`. Run: `cargo test --lib mail::channels::tests::parcels -- --ignored --nocapture`.
#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn a_long_mail_goes_through_the_real_server_as_a_parcel() {
    let (a, b) = (TestBox::new(0xa1), TestBox::new(0xb0));
    let book = Book(vec![entry(&a, ALICE), entry(&b, BOB)]);

    // A server with the store.
    let (child, base) = real_server(&a, &b, &[("NIGHTMAIL_PARCELS", "on")]).await;
    let alice = peer(&base, clone_box(&a), ALICE, CONFIG, true);
    let bob = peer(&base, clone_box(&b), BOB, CONFIG, true);
    introduce(&book, &alice, &bob).await;
    let body = text(e2e::MAX_MAIL_LENGTH - 1024);
    let started = std::time::Instant::now();
    let sent = alice.send(&book, &bob, "veinticinco", &body).await;
    let up = started.elapsed();
    assert_eq!((alice.fetch(&book).await, bob.fetch(&book).await), (0, 0), "nothing in the public mailboxes");
    assert_eq!(alice.store.sent_recipients(sent).unwrap()[0].delivery, Delivery::Boxed);
    // Two installations of Bob read it, with deletion on and another installation known: nothing is erased yet.
    let said = bob.held(Some(OTHERS));
    let started = std::time::Instant::now();
    assert_eq!(bob.channels.poll(&book).await, 1);
    let down = started.elapsed();
    assert!(bob.body("veinticinco") == body);
    eprintln!("25 MiB against the real server on this machine: up in {up:?}, down in {down:?}");
    let other = peer(&base, clone_box(&b), BOB, CONFIG, true);
    other.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
    assert_eq!(other.channels.poll(&book).await, 1);
    assert!(other.body("veinticinco") == body);
    // Once the rule lets it go, the parcel and its box leave the server: a third installation finds nothing.
    *said.lock().unwrap() = Some(SOLE);
    bob.channels.poll(&book).await;
    let late = peer(&base, clone_box(&b), BOB, CONFIG, true);
    late.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
    assert_eq!(late.channels.poll(&book).await, 0);
    assert_eq!(late.store.parcel_in_counts().unwrap(), (0, 0, 0, 0));
    // And Bob's answer tells Alice.
    bob.send(&book, &alice, "re: veinticinco", "recibido").await;
    assert_eq!(alice.channels.poll(&book).await, 1);
    assert_eq!(alice.store.sent_recipients(sent).unwrap()[0].delivery, Delivery::Received);
    // A medium one, and one just past four boxes.
    for (subject, bytes) in [("nueve", 9 * MIB), ("corto", 17_000)] {
        alice.send(&book, &bob, subject, &text(bytes)).await;
        assert_eq!(bob.channels.poll(&book).await, 1);
        assert!(bob.body(subject) == text(bytes));
    }
    drop(child);

    // A store with room for three megabytes: the mail waits, in no mailbox, and a mail that fits does go.
    let (child, base) = real_server(&a, &b, &[("NIGHTMAIL_PARCELS", "on"), ("NIGHTMAIL_PARCELS_MB", "3")]).await;
    let alice = peer(&base, clone_box(&a), ALICE, CONFIG, true);
    let bob = peer(&base, clone_box(&b), BOB, CONFIG, true);
    introduce(&book, &alice, &bob).await;
    let waits = alice.try_send(&book, &bob, "sin sitio", &text(9 * MIB)).await;
    assert_eq!(alice.state(waits), SentState::Queued);
    assert_eq!((bob.channels.poll(&book).await, bob.fetch(&book).await), (0, 0));
    // Deleted, what went up is erased and leaves its room.
    alice.outbox.delete(waits).await.unwrap();
    alice.channels.poll(&book).await;
    assert_eq!(alice.store.parcel_out_counts().unwrap(), (0, 0));
    alice.outbox.ask_again();
    alice.send(&book, &bob, "cabe", &text(2 * MIB)).await;
    assert_eq!((bob.channels.poll(&book).await, bob.fetch(&book).await), (1, 0));
    drop(child);

    // A server without the store.
    let (child, base) = real_server(&a, &b, &[]).await;
    let alice = peer(&base, clone_box(&a), ALICE, CONFIG, true);
    let bob = peer(&base, clone_box(&b), BOB, CONFIG, true);
    introduce(&book, &alice, &bob).await;
    let waits = alice.try_send(&book, &bob, "sin almacén", &text(9 * MIB)).await;
    assert_eq!(alice.state(waits), SentState::Queued);
    assert_eq!((bob.channels.poll(&book).await, bob.fetch(&book).await), (0, 0));
    drop(child);
}

// ---------- The copy of a long mail in «Enviados» ----------

impl Peer {
    fn target(&self) -> SyncTarget {
        SyncTarget { addr_key: self.me.addr_key, address: self.address.into(), keys: self.me.keys() }
    }

    /// Subject and body of each mail in «Enviados», oldest first.
    fn sent_mails(&self) -> Vec<(String, String)> {
        let mut list = self.store.list_sent(&Default::default()).unwrap();
        list.sort_by_key(|m| m.id);
        list.into_iter().map(|m| (m.subject, self.store.get_sent(m.id).unwrap().unwrap().body.to_string())).collect()
    }
}

/// Long mail goes in parcels with one stamp, and so does the copy of «Enviados»: a
/// long mail's copy goes up as a parcel and the batch to our own mailbox carries only its ticket, so the copy costs
/// the batch's envelope and nothing more. Another installation fetches the parcel and gets the mail back in
/// «Enviados»; until then its copy envelope is not «kept» there (never held, so never deleted for lack of it). Once
/// the envelope has left the server, the parcel is erased.
#[tokio::test]
async fn the_copy_of_a_long_mail_goes_as_a_parcel_and_another_installation_fetches_it() {
    let w = parcel_world().await;
    let World { fake, book, alice, bob, .. } = &w;
    let long = text(40 * 1024);
    alice.send(book, bob, "largo", &long).await;
    let (written, _) = w.pieces();
    assert_eq!(written, pieces_for(long.len()), "the mail's own parcel");
    // The batch of copies: the copy's pieces to the store, the ticket in an envelope of the smallest size.
    let before = fake.delivered_to(&alice.me);
    assert_eq!(alice.outbox.deliver_whole_batch(&alice.target(), local_now()).await.unwrap(), BatchDelivery::Delivered);
    assert_eq!(fake.delivered_to(&alice.me), before + 1, "one envelope, one stamp");
    assert_eq!(w.pieces().0, 2 * pieces_for(long.len()), "and the copy's parcel");
    let envelope = w.last_envelope(alice).await;
    assert!(envelope.len() < 4096 && !String::from_utf8_lossy(&envelope).contains("000000000000001"), "only a ticket");

    // The installation that sent it reads its batch back: nothing to fetch, it has the mail.
    alice.fetch(book).await;
    let copy_id = fake.listed_ids(&alice.me).into_iter().last().unwrap();
    assert_eq!(alice.store.copy_parcels(&alice.me.addr_key, &copy_id).unwrap().len(), 1);
    assert_eq!(alice.store.copy_parcels(&alice.me.addr_key, &copy_id).unwrap()[0].1, 1, "handed on: nothing to fetch");
    assert!(alice.store.copy_envelope_kept(&alice.me.addr_key, &copy_id).unwrap());

    // Another installation: the envelope first, the mail when its parcel is whole.
    let desk = w.installation(alice);
    desk.fetch(book).await;
    assert!(desk.sent_mails().iter().all(|(subject, _)| subject != "largo"));
    assert!(!desk.store.copy_envelope_kept(&alice.me.addr_key, &copy_id).unwrap(), "not kept before the parcel");
    desk.channels.poll(book).await;
    let mails = desk.sent_mails();
    let (_, body) = mails.iter().find(|(subject, _)| subject == "largo").expect("back in «Enviados»");
    assert_eq!(body, &long);
    assert!(desk.store.copy_envelope_kept(&alice.me.addr_key, &copy_id).unwrap());
    // Fetched once: the next readings ask nothing more.
    let asked = w.piece_asks("GET", "");
    desk.channels.poll(book).await;
    assert_eq!(w.piece_asks("GET", ""), asked);

    // The envelope leaves the server: its parcel's pieces are erased by the installation that deleted it.
    let held = w.pieces().1;
    desk.store.deleted_on_server(&alice.me.addr_key, std::slice::from_ref(&copy_id)).unwrap();
    desk.channels.poll(book).await;
    assert_eq!(w.pieces().1, held - pieces_for(long.len()));
    assert!(desk.store.copy_parcels(&alice.me.addr_key, &copy_id).unwrap().is_empty(), "nothing left to remember");
    assert_eq!(desk.sent_mails().iter().filter(|(subject, _)| subject == "largo").count(), 1, "the mail stays");
}

/// A server without the store of parcels: the copy goes whole in its batch, as before.
#[tokio::test]
async fn without_a_store_for_parcels_the_long_copy_goes_whole_in_its_batch() {
    let w = parcel_world().await;
    let World { book, alice, bob, .. } = &w;
    let long = text(40 * 1024);
    alice.send(book, bob, "largo", &long).await;
    w.desk().on = false;
    for _ in 0..3 {
        let went = alice.outbox.deliver_whole_batch(&alice.target(), local_now()).await.unwrap();
        assert!(!matches!(went, BatchDelivery::GaveUp), "{went:?}");
        if alice.store.copy_batches().unwrap().is_empty() {
            break;
        }
    }
    assert!(alice.store.copy_batches().unwrap().is_empty(), "every copy went");
    let envelope = w.last_envelope(alice).await;
    assert!(envelope.len() > long.len(), "the whole mail");
    let desk = w.installation(alice);
    desk.fetch(book).await;
    assert!(desk.sent_mails().iter().any(|(subject, body)| subject == "largo" && body == &long));
}
