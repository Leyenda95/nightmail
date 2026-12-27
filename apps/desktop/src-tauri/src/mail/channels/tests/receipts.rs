//! What the writer of a mail through private boxes learns of it, and when.

use super::*;
use crate::mail::devices::DeviceEvent;
use crate::store::Delivery;

/// The registry does not answer.
struct Down;

impl SenderDirectory for Down {
    fn resolve_sender<'a>(&'a self, _: &'a [u8; 32], _: &'a str) -> BoxFuture<'a, SenderAnswer> {
        Box::pin(async { Err(DirectoryError::RegistryUnavailable) })
    }
}

impl Peer {
    pub(super) fn delivery(&self, id: i64) -> Delivery {
        self.store.sent_recipients(id).unwrap()[0].delivery
    }

    /// The server's time is `days` from now.
    pub(super) fn server_in(&self, days: i64) {
        self.channels.server_at(local_now() + days * DAY);
    }

    pub(super) fn owed(&self, to: &Peer) -> usize {
        self.store.receipts_owed(&self.me.addr_key, &to.me.addr_key, 100).unwrap().len()
    }

    /// The app works for `days`, looking once a day.
    pub(super) async fn days_go_by(&self, book: &Book, days: i64) {
        for _ in 0..days {
            self.channels.skew(DAY);
            self.channels.poll(book).await;
            self.outbox.deliver_receipts(book).await;
            self.outbox.deliver_receipts(book).await;
        }
    }
}

#[tokio::test]
async fn the_receipt_goes_with_the_next_mail_and_takes_no_box() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    let first = alice.send(book, bob, "hola", "primera").await;
    // To a public mailbox: sent, and nothing more is known.
    assert_eq!(alice.delivery(first), Delivery::Unknown);
    assert_eq!(bob.fetch(book).await, 1);
    let answer = bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!(bob.delivery(answer), Delivery::Boxed);
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!((alice.delivery(first), alice.channels.take_changed()), (Delivery::Received, 1));
    // Alice's next mail tells Bob of his, and so on. One box per mail.
    let next = alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!((alice.delivery(next), bob.delivery(answer)), (Delivery::Boxed, Delivery::Boxed));
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!((bob.delivery(answer), boxes.counts().0), (Delivery::Received, 2));
    // Gone from «Sent», nothing is kept of it, whatever comes later.
    let id = alice.store.get_sent(next).unwrap().unwrap().summary.message_id;
    alice.outbox.delete(next).await.unwrap();
    bob.send(book, alice, "otra", "con el acuse").await;
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.channels.take_changed(), 0);
    assert!(alice.store.find_sent(&id).unwrap().is_none());
}

#[tokio::test]
async fn with_no_mail_for_days_it_goes_alone_once_and_is_never_answered() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    assert_eq!(alice.channels.take_changed(), 1, "the first mail");
    let sent = alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    // Not at once, nor the next day.
    bob.outbox.deliver_receipts(book).await;
    bob.days_go_by(book, 1).await;
    assert_eq!((boxes.counts().0, bob.owed(alice)), (2, 1));
    bob.days_go_by(book, 5).await;
    assert_eq!((boxes.counts().0, bob.owed(alice)), (3, 0));
    alice.channels.skew(6 * DAY);
    assert_eq!(alice.channels.poll(book).await, 0, "it is not a mail");
    assert_eq!((alice.delivery(sent), alice.channels.take_changed()), (Delivery::Received, 1));
    assert_eq!(alice.subjects(), ["re: hola"]);
    // Nobody answers it, and the conversation goes on after it.
    alice.days_go_by(book, 12).await;
    bob.days_go_by(book, 12).await;
    assert_eq!(boxes.counts().0, 3);
    bob.send(book, alice, "de nuevo", "hola").await;
    assert_eq!(alice.channels.poll(book).await, 1);
}

#[tokio::test]
async fn one_overdue_because_the_app_was_closed_does_not_go_as_it_opens() {
    let late = (Duration::from_secs(600), Duration::from_secs(600));
    let w = world(ChannelConfig { receipt_late: late, ..CONFIG }, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.outbox.deliver_receipts(book).await;
    bob.channels.skew(20 * DAY);
    bob.outbox.deliver_receipts(book).await;
    bob.outbox.deliver_receipts(book).await;
    assert_eq!(boxes.counts().0, 2);
    bob.channels.skew(601);
    bob.outbox.deliver_receipts(book).await;
    assert_eq!(boxes.counts().0, 3);
}

/// Each try of a receipt may spend a stamp: while the server does not take it, it waits twice as long each time, and
/// neither that nor its failures hold a mail, which takes the receipt with it.
#[tokio::test]
async fn one_the_server_does_not_take_waits_longer_each_time_and_holds_no_mail() {
    let late = (Duration::from_secs(600), Duration::from_secs(600));
    let w = world(ChannelConfig { receipt_late: late, ..CONFIG }, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    let writes = || w.server.requests().iter().filter(|r| r.method == "POST" && r.target.starts_with("/v1/boxes/")).count();
    // Its moment comes, and every ten minutes, for two days, the app looks.
    let tries_in_two_days = async || {
        alice.send(book, bob, "sigue", "por el canal").await;
        assert_eq!(bob.channels.poll(book).await, 1);
        bob.outbox.deliver_receipts(book).await;
        bob.channels.skew(20 * DAY);
        *boxes.outage.lock().unwrap() = Some((0, 503));
        let mut tried = Vec::new();
        for turn in 0..2 * DAY / 600 {
            let before = writes();
            bob.outbox.deliver_receipts(book).await;
            if writes() > before {
                tried.push(turn);
            }
            bob.channels.skew(601);
        }
        *boxes.outage.lock().unwrap() = None;
        tried
    };
    let tried = tries_in_two_days().await;
    let apart: Vec<i64> = tried.windows(2).map(|two| two[1] - two[0]).collect();
    assert_eq!(apart[..5], [1, 2, 4, 8, 16], "in tens of minutes");
    assert!(apart[5..].iter().all(|&turns| turns == 16), "{apart:?}");
    assert!(tried.len() <= 22, "{} stamps instead of {}", tried.len(), 2 * DAY / 600);
    // The first mail after it goes at once, with the receipt.
    let answer = bob.send(book, alice, "re: sigue", "respuesta").await;
    assert_eq!((bob.state(answer), bob.owed(alice)), (SentState::Sent, 0));
    alice.channels.poll(book).await;
    // Once one has gone, the next that fails begins again.
    let again = tries_in_two_days().await;
    assert_eq!(again[1] - again[0], 1);
}

#[tokio::test]
async fn who_writes_for_the_first_time_learns_nothing_until_answered() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    let first = alice.send(book, bob, "hola", "¿existes?").await;
    assert_eq!(bob.fetch(book).await, 1);
    bob.days_go_by(book, 30).await;
    assert_eq!(boxes.counts().0, 0);
    alice.channels.skew(30 * DAY);
    alice.channels.poll(book).await;
    assert_eq!(alice.delivery(first), Delivery::Unknown);
}

#[tokio::test]
async fn it_waits_for_the_mail_to_be_stored_and_checked() {
    let w = world(CONFIG, (true, true)).await;
    let World { book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "sigue", "por el canal").await;
    // The sender cannot be looked up: the mail waits, and nothing is said of it.
    assert_eq!(bob.channels.poll(&Down).await, 0);
    assert_eq!(bob.owed(alice), 0);
    // The same of a receipt: kept until it can be checked.
    let answer = bob.store.list_sent(&Default::default()).unwrap()[0].id;
    assert_eq!(bob.delivery(answer), Delivery::Boxed);
    bob.channels.poll(book).await;
    assert_eq!(bob.delivery(answer), Delivery::Received);
}

#[tokio::test]
async fn undelivered_only_past_the_whole_wait_by_the_servers_clock_and_a_late_receipt_still_counts() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    let sent = alice.send(book, bob, "¿llega?", "Bob se va de viaje").await;
    let written = boxes.counts().0;
    // Bob gets it, but his computer goes off before he says so.
    assert_eq!(bob.channels.poll(book).await, 1);
    // One of the two clocks is months ahead: nothing is said.
    alice.server_in(90);
    alice.channels.poll(book).await;
    assert_eq!(alice.delivery(sent), Delivery::Boxed);
    alice.channels.forget_server();
    alice.days_go_by(book, 78).await;
    assert_eq!(alice.delivery(sent), Delivery::Boxed, "not without the server's time");
    // The boxes have expired; a receipt may still be on its way.
    alice.server_in(78);
    alice.channels.poll(book).await;
    assert_eq!(alice.delivery(sent), Delivery::Boxed);
    // Two days more, for this computer and for the server it hears.
    alice.channels.take_changed();
    alice.days_go_by(book, 2).await;
    alice.server_in(80);
    alice.channels.poll(book).await;
    assert_eq!((alice.delivery(sent), alice.channels.take_changed()), (Delivery::Undelivered, 1));
    // Nothing is sent again by itself.
    alice.outbox.retry(book, sent).await.unwrap();
    assert_eq!(boxes.counts().0, written);
    // Bob is back: he had it after all.
    bob.channels.skew(80 * DAY);
    bob.send(book, alice, "he vuelto", "aquí estoy").await;
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.delivery(sent), Delivery::Received);
}

#[tokio::test]
async fn away_so_long_that_a_receipt_may_have_expired_nothing_is_claimed() {
    let w = world(CONFIG, (true, true)).await;
    let World { book, alice, bob, .. } = &w;
    w.introduce().await;
    let sent = alice.send(book, bob, "sigue", "por el canal").await;
    alice.channels.poll(book).await;
    alice.channels.skew(80 * DAY);
    alice.server_in(80);
    alice.channels.poll(book).await;
    assert_eq!(alice.delivery(sent), Delivery::Unconfirmed);
}

#[tokio::test]
async fn several_installations_of_the_reader_give_one_receipt() {
    let w = world(CONFIG, (true, true)).await;
    let World { server, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    let other = peer(&server.base, clone_box(&bob.me), BOB, CONFIG, true);
    other.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
    alice.send(book, bob, "para los dos", "equipos").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.days_go_by(book, 6).await;
    assert_eq!(boxes.counts().0, 3);
    // Told by the profile's own channel (`mail::devices`), even before the mail is there.
    let tell = |from: &Peer, to: &Peer| {
        for (_, event) in from.store.device_queue(100).unwrap() {
            match DeviceEvent::decode_all(&event).unwrap().remove(0) {
                DeviceEvent::Given { addr_key, peer_key, ids } => {
                    to.store.receipts_given(&addr_key, &peer_key, &ids, None, local_now()).unwrap();
                }
                DeviceEvent::Boxed(boxed) => {
                    assert!(to.store.learn_boxed(&boxed, local_now()).unwrap());
                }
                other => panic!("{other:?}"),
            }
        }
    };
    tell(bob, &other);
    assert_eq!(other.channels.poll(book).await, 1);
    assert_eq!(other.owed(alice), 0);
    other.days_go_by(book, 12).await;
    assert_eq!(boxes.counts().0, 3);
}

#[tokio::test]
async fn with_the_setting_turned_off_what_still_comes_by_boxes_gets_its_receipt() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    bob.channels.set_enabled(false);
    let sent = alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.send(book, alice, "apagado", "al buzón, sin envoltorio").await;
    bob.days_go_by(book, 6).await;
    assert_eq!(boxes.counts().0, 3);
    alice.channels.skew(6 * DAY);
    alice.channels.poll(book).await;
    assert_eq!(alice.delivery(sent), Delivery::Received);
}

#[tokio::test]
async fn a_server_without_room_for_it_leaves_it_for_later() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.outbox.deliver_receipts(book).await;
    boxes.off.store(true, Ordering::SeqCst);
    bob.channels.skew(6 * DAY);
    bob.outbox.deliver_receipts(book).await;
    bob.outbox.deliver_receipts(book).await;
    assert_eq!((boxes.counts().0, bob.owed(alice)), (2, 1));
    boxes.off.store(false, Ordering::SeqCst);
    bob.outbox.deliver_receipts(book).await;
    assert_eq!((boxes.counts().0, bob.owed(alice)), (3, 0));
}

#[test]
fn an_app_from_before_receipts_reads_the_same_mail_and_drops_a_receipt_alone() {
    let mail = wrap(&[7; 32], (&[1; 32], &[2; 32]), None, b"the signed mail");
    let receipt = vec![1u8; 300];
    // As it read boxes: `push`, without looking at what comes after.
    let read = |message: &[u8]| {
        let boxes = boxes::split_with(message, &receipt);
        assert_eq!(boxes.len(), boxes::boxes_for(message.len()));
        let mut partial = Partial::default();
        let whole = boxes.iter().find_map(|b| partial.push(b, boxes::room_in(MAX_BOXES))).unwrap();
        assert!(partial.0.is_empty());
        whole
    };
    assert_eq!(read(&mail), mail);
    assert!(unwrap(&read(&[])).is_none());
    // With no room left, the mail goes as it is.
    let full = vec![9u8; boxes::room_in(2) - 299];
    assert_eq!(boxes::split_with(&full, &receipt), boxes::split(&full));
    assert_eq!(boxes::tail_room(full.len()), 299);
}

/// A receipt whose moment to go alone comes while a mail to that correspondent
/// waits for its turn does not spend a box and a stamp of its own: it waits, and rides the mail.
#[tokio::test]
async fn a_receipt_due_while_a_mail_waits_for_its_turn_waits_for_that_mail() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    let sent = alice.send(book, bob, "sigue", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!((boxes.counts().0, bob.owed(alice)), (2, 1));
    // A mail of Bob's to Alice waits for its turn, and the receipt's moment comes.
    let waiting = crate::store::NewSentMessage {
        message_id: [0x5e; 16],
        addr_key: bob.me.addr_key,
        from_addr: BOB.into(),
        to_addr: ALICE.into(),
        subject: "luego".into(),
        body: Zeroizing::new("en cola".into()),
        sent_at: local_now(),
        in_reply_to: None,
    };
    let to = crate::store::NewRecipient {
        address: ALICE.into(),
        addr_key: alice.me.addr_key,
        due_at: Some(local_now() + 3600),
        reply_hidden: false,
    };
    let queued = bob.store.insert_sent_many(&waiting, &[to]).unwrap().id();
    let (me, peer) = (bob.me.addr_key, alice.me.addr_key);
    bob.store.set_receipt_due(&me, &peer, local_now() - 1).unwrap();
    bob.outbox.deliver_receipts(book).await;
    assert_eq!((boxes.counts().0, bob.owed(alice)), (2, 1), "no box of its own");
    // The mail goes: the receipt with it, in no box more than the mail's.
    bob.store.set_recipient_due(queued, 0, 0).unwrap();
    bob.outbox.deliver_due(book, queued, 0).await.unwrap();
    assert_eq!((boxes.counts().0, bob.owed(alice)), (3, 0));
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.delivery(sent), Delivery::Received);
    // With no mail waiting, its moment sends it alone, as before.
    alice.send(book, bob, "otra", "más").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.store.set_receipt_due(&me, &peer, local_now() - 1).unwrap();
    bob.outbox.deliver_receipts(book).await;
    assert_eq!((boxes.counts().0, bob.owed(alice)), (5, 0));
}

/// The registry has no such address.
struct Unknown;

impl SenderDirectory for Unknown {
    fn resolve_sender<'a>(&'a self, _: &'a [u8; 32], _: &'a str) -> BoxFuture<'a, SenderAnswer> {
        Box::pin(async { Ok(SenderRecord::NotYetRegistered) })
    }
}

#[tokio::test]
async fn one_from_an_address_the_registry_does_not_have_is_not_checked_for_ever() {
    let w = world(CONFIG, (true, true)).await;
    let World { alice, bob, .. } = &w;
    let kept = || alice.store.unchecked_receipts().unwrap().len();
    let (me, peer) = (&alice.me.addr_key, &bob.me.addr_key);
    let receipt = bob.channels.receipt_for(*peer, &bob.me.auth_seed, *me, 500).await;
    alice.store.add_unchecked_receipt(me, peer, &receipt.block, local_now()).unwrap();
    alice.channels.poll(&Down).await;
    assert_eq!(kept(), 1, "while the registry does not answer it waits");
    alice.channels.poll(&Unknown).await;
    assert_eq!(kept(), 0);
}
