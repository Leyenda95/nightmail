//! A conversation that goes by its channel while the server does not take its mail (`send::held`): it
//! waits, and only the operator's signed notice (`crate::mail::detour`) sends it to the mailbox.

use std::sync::atomic::AtomicU64;

use ed25519_dalek::SigningKey;

use super::paced::{Paced, every, paced};
use super::parcels::{parcel_world, text};
use super::*;
use crate::mail::client::{ServerClock, local_now};
use crate::mail::detour::{Detour, signed};
use crate::store::SendFailure;

const HOUR: u64 = 3600;
/// Serials of the notices of these tests: each above the one before.
static SERIAL: AtomicU64 = AtomicU64::new(1);

fn operator() -> SigningKey {
    SigningKey::from_bytes(&[7; 32])
}

/// Gives `peer` the operator's switch, as the app does.
async fn with_switch(peer: Peer) -> Peer {
    let clock = Arc::new(ServerClock::default());
    let detour = Detour::open(Some(operator().verifying_key()), DOMAIN, peer.store.clone(), clock).await;
    Peer { outbox: peer.outbox.with_detour(Arc::new(detour)), ..peer }
}

/// The next bulletin brings a good notice: for six hours, or that it is over.
async fn told(peer: &Peer, on: bool) {
    let (serial, now) = (SERIAL.fetch_add(1, Ordering::SeqCst), u64::try_from(local_now()).unwrap());
    let until = if on { now + 6 * HOUR } else { now };
    peer.outbox.detour_heard(Some(&signed(&operator(), DOMAIN, (on, serial, now, until)))).await;
    assert_eq!(peer.outbox.detoured(), on);
}

fn due(peer: &Peer, id: i64) -> i64 {
    peer.store.sent_recipients(id).unwrap()[0].due_at.expect("it waits for a moment")
}

/// A body that takes four boxes.
fn four_boxes() -> String {
    text(14_000)
}

#[tokio::test]
async fn whatever_the_server_answers_to_a_box_nothing_goes_to_the_mailbox_and_the_mail_goes_once_it_is_back() {
    for status in [404, 405, 400, 413, 429, 502, 507] {
        for taken in [0, 2] {
            let w = world(CONFIG, (true, true)).await;
            let World { fake, boxes, book, alice, bob, .. } = &w;
            w.introduce().await;
            let mailbox = fake.delivered_to(&bob.me);
            *boxes.outage.lock().unwrap() = Some((taken, status));
            let sent = alice.try_send(book, bob, "espera", &four_boxes()).await;
            // More tries than any limit there is elsewhere (`STORE_TRIES`, `KEY_NETWORK_TRIES`).
            for _ in 0..7 {
                assert_eq!(alice.state(sent), SentState::Queued, "{status} after {taken}");
                assert!(alice.outbox.waits_for_server(sent));
                let wait = due(alice, sent) - local_now();
                assert!((55..=30 * 60).contains(&wait), "{status}: again in {wait} s");
                alice.its_moment(book, sent).await;
            }
            assert_eq!(fake.delivered_to(&bob.me), mailbox, "{status} after {taken}");
            *boxes.outage.lock().unwrap() = None;
            alice.its_moment(book, sent).await;
            assert_eq!(alice.state(sent), SentState::Sent, "{status} after {taken}");
            assert!(!alice.outbox.waits_for_server(sent));
            alice.send(book, bob, "después", "corto").await;
            assert_eq!(fake.delivered_to(&bob.me), mailbox);
            while bob.channels.poll(book).await > 0 {}
            assert_eq!(bob.subjects(), ["hola", "espera", "después"], "{status} after {taken}: once, and nothing stuck");
        }
    }
}

#[tokio::test]
async fn while_the_server_is_down_one_mail_asks_for_all_and_when_it_answers_the_rest_go_spread_out() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    *boxes.outage.lock().unwrap() = Some((0, 503));
    let writes = || w.server.requests().iter().filter(|r| r.method == "POST" && r.target.starts_with("/v1/boxes/")).count();
    let before = writes();
    let mut waiting = Vec::new();
    for subject in ["uno", "dos", "tres", "cuatro"] {
        waiting.push(alice.try_send(book, bob, subject, "corto").await);
    }
    assert_eq!(writes() - before, 1, "the others did not ask");
    assert!(waiting.iter().all(|&id| alice.state(id) == SentState::Queued && alice.outbox.waits_for_server(id)));
    *boxes.outage.lock().unwrap() = None;
    // Far away, as after hours of it.
    for &id in &waiting[1..] {
        alice.store.set_recipient_due(id, 0, local_now() + 1700).unwrap();
    }
    alice.its_moment(book, waiting[0]).await;
    assert_eq!(alice.state(waiting[0]), SentState::Sent);
    for &id in &waiting[1..] {
        let wait = due(alice, id) - local_now();
        assert!((0..=301).contains(&wait), "brought forward, each to a moment of its own: {wait} s");
    }
}

/// A box refused for what it is holds only its own mail; what is about the way holds them all.
#[tokio::test]
async fn a_mail_refused_for_what_it_is_does_not_hold_the_others() {
    for (status, closes) in [(400, false), (413, false), (404, true), (405, true), (503, true), (507, true)] {
        let w = world(CONFIG, (true, true)).await;
        let World { boxes, book, alice, bob, .. } = &w;
        w.introduce().await;
        *boxes.outage.lock().unwrap() = Some((0, status));
        let refused = alice.try_send(book, bob, "rechazado", "corto").await;
        assert_eq!(alice.state(refused), SentState::Queued, "{status}");
        *boxes.outage.lock().unwrap() = None;
        let other = alice.try_send(book, bob, "otro", "corto").await;
        assert_eq!(alice.state(other), if closes { SentState::Queued } else { SentState::Sent }, "{status}");
        // The refused one has not been forgotten, nor does it try without rest.
        assert!((55..=30 * 60).contains(&(due(alice, refused) - local_now())), "{status}");
        alice.its_moment(book, refused).await;
        assert_eq!(alice.state(refused), SentState::Sent, "{status}");
    }
}

/// A conversation with no free box to be told (the server says one is gone and shows nothing for it, or every one it
/// tries is taken) waits by itself: the mail to anyone else goes.
#[tokio::test]
async fn a_conversation_without_a_free_box_does_not_hold_the_mail_of_the_others() {
    const CAROL: &str = "carol@nightmail.local";
    for config in [CONFIG, ChannelConfig { max_conflicts: 0, ..CONFIG }] {
        let mut w = world(config, (true, true)).await;
        w.introduce().await;
        let carol_box = TestBox::new(0xc0);
        w.fake.add_box(&carol_box);
        w.book.0.push(entry(&carol_box, CAROL));
        let carol = peer(&w.server.base, carol_box, CAROL, CONFIG, true);
        let World { fake, boxes, book, alice, bob, .. } = &w;
        alice.send(book, &carol, "hola", "primera").await;
        assert_eq!(carol.fetch(book).await, 1);
        carol.send(book, alice, "re: hola", "respuesta").await;
        assert_eq!(alice.channels.poll(book).await, 1);
        let mailbox = fake.delivered_to(&bob.me);

        let Placing::At(mut place) = alice.channels.place(alice.me.addr_key, bob.me.addr_key).await.unwrap() else {
            panic!("a conversation with a channel");
        };
        let mut taken = Vec::new();
        for _ in 0..3 {
            taken.push(place.cap.box_id());
            place.cap.advance();
        }
        boxes.boxes.lock().unwrap().extend(taken.iter().map(|id| (*id, None)));
        let stuck = alice.try_send(book, bob, "atascado", "corto").await;
        assert_eq!(alice.state(stuck), SentState::Queued);
        assert!(alice.outbox.waits_for_server(stuck));
        alice.send(book, &carol, "sigue", "corto").await;
        // It is still to go, by its channel.
        for id in &taken {
            boxes.boxes.lock().unwrap().remove(id);
        }
        alice.its_moment(book, stuck).await;
        assert_eq!((alice.state(stuck), fake.delivered_to(&bob.me)), (SentState::Sent, mailbox));
    }
}

#[tokio::test]
async fn the_day_without_stamps_is_told_and_not_waited_for() {
    let p = paced(every(20), true).await;
    let Paced { w, .. } = &p;
    let World { fake, boxes, book, alice, bob, .. } = w;
    w.introduce().await;
    boxes.stamps_only.store(true, Ordering::SeqCst);
    let mailbox = fake.delivered_to(&bob.me);
    let sent = alice.try_send(book, bob, "sin cuota", "corto").await;
    assert_eq!(alice.state(sent), SentState::Failed(SendFailure::DailyLimit));
    assert_eq!(fake.delivered_to(&bob.me), mailbox);
}

#[tokio::test]
async fn with_the_operators_notice_the_mail_goes_by_the_mailbox_once_and_back_to_the_boxes_when_it_is_over() {
    // Refused at its first box, and half written: two of its four boxes are there.
    for taken in [0, 2] {
        let w = world(CONFIG, (true, true)).await;
        w.introduce().await;
        let World { fake, server: _server, boxes, book, alice, bob } = w;
        let alice = with_switch(alice).await;
        let (mailbox, written) = (fake.delivered_to(&bob.me), boxes.counts().0);
        *boxes.outage.lock().unwrap() = Some((taken, 404));
        let waited = alice.try_send(&book, &bob, "espera", &four_boxes()).await;
        assert_eq!((alice.state(waited), fake.delivered_to(&bob.me)), (SentState::Queued, mailbox));
        told(&alice, true).await;
        // Not the moment the notice comes: at a random one of the next minutes.
        assert!((1..=301).contains(&(due(&alice, waited) - local_now())));
        alice.its_moment(&book, waited).await;
        assert_eq!((alice.state(waited), fake.delivered_to(&bob.me)), (SentState::Sent, mailbox + 1));
        let during = alice.send(&book, &bob, "durante", "corto").await;
        assert_eq!((alice.state(during), fake.delivered_to(&bob.me)), (SentState::Sent, mailbox + 2));
        assert_eq!(boxes.counts().0, written + taken, "no box is written meanwhile");
        // Bob looks at both, as always.
        bob.channels.poll(&book).await;
        assert_eq!(bob.fetch(&book).await, 2);

        *boxes.outage.lock().unwrap() = None;
        told(&alice, false).await;
        alice.send(&book, &bob, "vuelta", "por el canal").await;
        alice.send(&book, &bob, "largo", &four_boxes()).await;
        assert_eq!(fake.delivered_to(&bob.me), mailbox + 2, "back to the boxes");
        while bob.channels.poll(&book).await > 0 {}
        assert_eq!(bob.fetch(&book).await, 0);
        assert_eq!(bob.subjects(), ["hola", "espera", "durante", "vuelta", "largo"], "each once, after {taken}");
        // No place was skipped: another installation of Bob's, which reads only the boxes, finds what went by them.
        bob.send(&book, &alice, "re: largo", "sigue").await;
        assert_eq!(alice.channels.poll(&book).await, 1);
    }
}

#[tokio::test]
async fn a_mail_whose_box_was_taken_and_its_answer_lost_shows_once_after_going_by_the_mailbox() {
    let w = world(CONFIG, (true, true)).await;
    w.introduce().await;
    let World { fake, server: _server, boxes, book, alice, bob } = w;
    let alice = with_switch(alice).await;
    // The record gets there and the app hears an error: the server's word is all it has.
    boxes.refusing.lock().unwrap().0 = 1;
    let sent = alice.try_send(&book, &bob, "dudoso", "corto").await;
    let (id, record) = boxes.refusing.lock().unwrap().1[0].clone();
    boxes.boxes.lock().unwrap().insert(id, Some(record));
    told(&alice, true).await;
    alice.its_moment(&book, sent).await;
    assert_eq!((alice.state(sent), fake.delivered_to(&bob.me)), (SentState::Sent, 2));
    assert_eq!(bob.channels.poll(&book).await + bob.fetch(&book).await, 1);
    told(&alice, false).await;
    alice.send(&book, &bob, "después", "corto").await;
    while bob.channels.poll(&book).await > 0 {}
    assert_eq!(bob.subjects(), ["hola", "dudoso", "después"]);
}

#[tokio::test]
async fn a_long_mail_half_uploaded_goes_by_the_mailbox_with_the_notice_and_its_pieces_are_erased() {
    let w = parcel_world().await;
    let World { fake, server: _server, boxes, book, alice, bob } = w;
    let alice = with_switch(alice).await;
    let (mailbox, written) = (fake.delivered_to(&bob.me), boxes.counts().0);
    boxes.parcels.lock().unwrap().writes_left = Some(1);
    let body = text(3 << 20);
    let sent = alice.try_send(&book, &bob, "largo", &body).await;
    assert_eq!((alice.state(sent), fake.delivered_to(&bob.me)), (SentState::Queued, mailbox));
    told(&alice, true).await;
    alice.its_moment(&book, sent).await;
    assert_eq!((alice.state(sent), fake.delivered_to(&bob.me), boxes.counts().0), (SentState::Sent, mailbox + 1, written));
    alice.channels.poll(&book).await;
    assert_eq!(boxes.parcels.lock().unwrap().counts(), (1, 0), "the piece that went up is nobody's");
    assert_eq!(bob.fetch(&book).await, 1);
}

#[tokio::test]
async fn a_notice_that_is_not_good_moves_nothing() {
    let w = world(CONFIG, (true, true)).await;
    w.introduce().await;
    let World { fake, server: _server, boxes, book, alice, bob } = w;
    let alice = with_switch(alice).await;
    let now = u64::try_from(local_now()).unwrap();
    let mailbox = fake.delivered_to(&bob.me);
    *boxes.outage.lock().unwrap() = Some((0, 404));
    let sent = alice.try_send(&book, &bob, "espera", "corto").await;
    let bad = [
        signed(&SigningKey::from_bytes(&[8; 32]), DOMAIN, (true, u64::MAX, now, now + HOUR)),
        signed(&operator(), "other.example", (true, u64::MAX, now, now + HOUR)),
        signed(&operator(), DOMAIN, (true, u64::MAX, now - 2 * HOUR, now - 1)),
        signed(&operator(), DOMAIN, (true, u64::MAX, now, now + 25 * HOUR)),
    ];
    for raw in &bad {
        alice.outbox.detour_heard(Some(raw)).await;
        alice.its_moment(&book, sent).await;
        assert_eq!((alice.state(sent), fake.delivered_to(&bob.me)), (SentState::Queued, mailbox));
    }
    // An old one, after «it is over».
    let old = SERIAL.fetch_add(1, Ordering::SeqCst);
    told(&alice, true).await;
    told(&alice, false).await;
    alice.outbox.detour_heard(Some(&signed(&operator(), DOMAIN, (true, old, now, now + HOUR)))).await;
    alice.its_moment(&book, sent).await;
    assert_eq!((alice.state(sent), fake.delivered_to(&bob.me)), (SentState::Queued, mailbox));
}

#[tokio::test]
async fn with_the_notice_what_waited_takes_the_turns_of_the_pace_one_by_one() {
    let mut p = paced(every(25), true).await;
    p.w.introduce().await;
    p.w.alice = with_switch(p.w.alice).await;
    let Paced { w, cover, .. } = &p;
    let World { fake, boxes, book, alice, bob, .. } = w;
    *boxes.outage.lock().unwrap() = Some((0, 503));
    let mut waiting = Vec::new();
    for subject in ["uno", "dos", "tres"] {
        waiting.push(alice.try_send(book, bob, subject, "corto").await);
    }
    let mailbox = fake.delivered_to(&bob.me);
    told(alice, true).await;
    let moments: Vec<i64> = waiting.iter().map(|&id| due(alice, id)).collect();
    assert!(moments.iter().all(|&at| at > local_now()), "none of them at once: {moments:?}");
    alice.by_turns(book).await;
    assert_eq!(fake.delivered_to(&bob.me), mailbox);
    let before = cover.counts().real_writes;
    for &id in &waiting {
        alice.store.set_recipient_due(id, 0, 0).unwrap();
    }
    alice.by_turns(book).await;
    assert_eq!((fake.delivered_to(&bob.me) - mailbox, cover.counts().real_writes - before), (3, 3), "a moment each");
    assert_eq!(bob.fetch(book).await, 3);
}
