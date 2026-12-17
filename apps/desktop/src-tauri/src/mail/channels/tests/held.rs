//! Boxes that leave the server once the reader's installations hold what they brought.

use super::*;
use crate::mail::sync::Holding;
use crate::store::{DeleteRule, Delivery};

pub(super) const SOLE: DeleteRule = DeleteRule { everyone: Some(Vec::new()), before: i64::MIN };
/// Other installations there, none of which has said anything, and the week not over.
pub(super) const OTHERS: DeleteRule = DeleteRule { everyone: None, before: i64::MIN };

impl Peer {
    /// The setting on, with the profile's channel saying `rule` (changed through what is returned).
    pub(super) fn held(&self, rule: Option<DeleteRule>) -> Arc<Mutex<Option<DeleteRule>>> {
        self.store.set_holding_enabled(true).unwrap();
        let said = Arc::new(Mutex::new(rule));
        let asked = said.clone();
        let holding: Holding = Arc::new(move || {
            let rule = asked.lock().unwrap().clone();
            Box::pin(async move { rule })
        });
        self.channels.set_holding(holding);
        said
    }
}

#[tokio::test]
async fn with_the_setting_off_no_box_is_ever_collected() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    alice.send(book, bob, "uno", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.channels.poll(book).await;
    assert_eq!(boxes.counts(), (2, 2));
    assert_eq!((alice.store.held_counts().unwrap(), bob.store.held_counts().unwrap()), ((0, 0), (0, 0)));
}

#[tokio::test]
async fn the_only_installation_collects_the_boxes_of_the_mail_it_stored_and_the_mail_stays() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, server, .. } = &w;
    bob.held(Some(SOLE));
    w.introduce().await;
    // A mail of three boxes and one of one.
    alice.send(book, bob, "largo", &"x".repeat(9000)).await;
    alice.send(book, bob, "corto", "uno").await;
    assert_eq!(boxes.counts(), (5, 5));
    assert_eq!(bob.channels.poll(book).await, 2);
    assert_eq!(boxes.counts(), (5, 1), "Alice's four are gone; Bob's own to Alice is hers to collect");
    assert_eq!(bob.subjects(), ["hola", "largo", "corto"]);
    assert_eq!(bob.store.held_counts().unwrap(), (1, 0), "only the first mail, which came by the mailbox");
    // The channel goes on past the collected boxes, for the writer and for the reader.
    alice.send(book, bob, "después", "dos").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    assert_eq!(boxes.counts(), (6, 1));
    // What is gone is gone for an installation that reads the channel later: it only finds what comes from then on.
    let late = peer(&server.base, clone_box(&bob.me), BOB, CONFIG, true);
    late.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
    assert_eq!(late.channels.poll(book).await, 0);
    alice.send(book, bob, "para los dos", "tres").await;
    assert_eq!(late.channels.poll(book).await, 1);
    assert_eq!(late.subjects(), ["para los dos"]);
}

#[tokio::test]
async fn with_other_installations_the_boxes_wait_for_them_all_or_for_the_week() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, server, .. } = &w;
    let said = bob.held(Some(OTHERS));
    w.introduce().await;
    alice.send(book, bob, "uno", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.channels.poll(book).await;
    assert_eq!(boxes.counts(), (2, 2), "held and noted, not collected");
    assert_eq!(bob.store.held_counts().unwrap(), (2, 0), "with the first mail, which came by the mailbox");
    // The other installation still finds it.
    let other = peer(&server.base, clone_box(&bob.me), BOB, CONFIG, true);
    other.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
    assert_eq!(other.channels.poll(book).await, 1);
    // Nothing can be said (a clock far from the server's, the channel unread): nothing goes.
    *said.lock().unwrap() = None;
    bob.channels.poll(book).await;
    assert_eq!(boxes.counts(), (2, 2));
    // The other one says it has it: gone.
    let device = [7; 16];
    let unit = bob.store.held_untold(10).unwrap().into_iter().find(|unit| unit.kind == crate::store::BOXED).unwrap();
    bob.store.held_by(unit.kind, &unit.addr_key, &[unit.id], &device, None, 0).unwrap();
    *said.lock().unwrap() = Some(DeleteRule { everyone: Some(vec![device]), before: i64::MIN });
    bob.channels.poll(book).await;
    assert_eq!(boxes.counts(), (2, 1));
    // Or nobody says anything, and a week after the first download it goes.
    alice.send(book, bob, "dos", "otra").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    *said.lock().unwrap() = Some(DeleteRule { everyone: None, before: local_now() - 7 * DAY });
    bob.channels.poll(book).await;
    assert_eq!(boxes.counts(), (3, 2), "without the server's time it has no date, and does not go by the week");
    bob.channels.server_at(local_now());
    bob.channels.poll(book).await;
    bob.store.age_held(6 * DAY).unwrap();
    bob.channels.poll(book).await;
    assert_eq!(boxes.counts(), (3, 2));
    bob.store.age_held(2 * DAY).unwrap();
    bob.channels.poll(book).await;
    assert_eq!(boxes.counts(), (3, 1));
    assert_eq!(bob.subjects(), ["hola", "uno", "dos"]);
}

#[tokio::test]
async fn a_mail_that_does_not_read_back_as_stored_keeps_its_boxes() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    let said = bob.held(Some(OTHERS));
    w.introduce().await;
    alice.send(book, bob, "uno", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    let stored = bob.store.list_messages(&MessageFilter::default()).unwrap();
    let damaged = stored.iter().find(|m| m.parsed.subject.as_deref() == Some("uno")).unwrap();
    bob.store.damage_message(&bob.me.addr_key, &damaged.server_id).unwrap();
    *said.lock().unwrap() = Some(SOLE);
    bob.channels.poll(book).await;
    assert_eq!(boxes.counts(), (2, 2), "the box is the only good copy");
}

#[tokio::test]
async fn a_receipt_is_kept_before_its_box_is_collected_alone_or_behind_a_mail() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    alice.held(Some(SOLE));
    w.introduce().await;
    assert_eq!(boxes.counts(), (1, 0), "Bob's answer, collected by Alice once stored");
    // Behind a mail: Bob's next mail carries the receipt of Alice's.
    let first = alice.send(book, bob, "uno", "por el canal").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    bob.send(book, alice, "re: uno", "con acuse").await;
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.store.sent_recipients(first).unwrap()[0].delivery, Delivery::Received);
    assert_eq!(boxes.counts(), (3, 1));
    // Alone: days without a mail from Bob.
    let second = alice.send(book, bob, "dos", "sin respuesta").await;
    assert_eq!(bob.channels.poll(book).await, 1);
    for _ in 0..6 {
        bob.channels.skew(DAY);
        bob.channels.poll(book).await;
        bob.outbox.deliver_receipts(book).await;
        bob.outbox.deliver_receipts(book).await;
    }
    assert_eq!(boxes.counts(), (5, 3), "Alice's two to Bob, and the receipt alone");
    alice.channels.skew(6 * DAY);
    assert_eq!(alice.channels.poll(book).await, 0);
    assert_eq!(alice.store.sent_recipients(second).unwrap()[0].delivery, Delivery::Received);
    assert_eq!(boxes.counts(), (5, 2), "the box that only brought the receipt is collected, the receipt taken");
}
