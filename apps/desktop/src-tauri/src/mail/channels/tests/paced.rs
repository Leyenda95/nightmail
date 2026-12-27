//! Envelopes to public mailboxes at the pace of the writes to the boxes
//! (`crate::mail::send::paced`): what waits, in which order, and that nothing is lost, doubled or held back.

use std::sync::atomic::AtomicUsize;

use tokio::sync::watch;

use super::*;
use crate::mail::client::local_now;
use crate::mail::cover::{Cover, CoverConfig, Turn};
use crate::mail::send::paced::Waiting;
use crate::mail::send::{BatchDelivery, SPREAD_MAX, SPREAD_MIN};
use crate::stamp::{Checkpoint, Stamp, StampReserve};
use crate::store::SendFailure;

const CAROL: &str = "carol@nightmail.local";

/// A write moment every `ms` on average.
pub(super) fn every(ms: u64) -> CoverConfig {
    CoverConfig {
        round: Duration::from_millis(500),
        round_bounds: (Duration::from_millis(100), Duration::from_secs(3600)),
        recheck: Duration::from_secs(3600),
        after_close: (Duration::from_millis(50), Duration::from_millis(150)),
        late_file: (Duration::from_millis(100), Duration::from_millis(150)),
        reads_per_round: 1,
        write_mean: Duration::from_millis(ms),
        decoy_life: 1000,
    }
}

/// What the test server does with the next deliveries to a public mailbox.
#[derive(Default)]
struct Door {
    /// Each is the answer to one delivery, in order; then the fake mailbox's own.
    answers: Mutex<std::collections::VecDeque<Reply>>,
    /// Deliveries to this mailbox (its name in hex) are never answered.
    stuck: Mutex<Option<String>>,
}

pub(super) struct Paced {
    pub(super) w: World,
    door: Arc<Door>,
    carol: TestBox,
    pub(super) cover: Arc<Cover>,
    stop: watch::Sender<bool>,
    transport: Arc<Transport>,
}

/// Alice, whose cover traffic runs with `config` (its setting on or off), Bob and Carol's mailbox.
pub(super) async fn paced(config: CoverConfig, on: bool) -> Paced {
    let boxes = Arc::new(BoxServer::default());
    let front = boxes.clone();
    let door = Arc::new(Door::default());
    let at_door = door.clone();
    let (fake, server) = FakeMailbox::serve_behind(0, move |fake, request| {
        if request.method == "POST" && request.target.ends_with("/deliver") {
            if at_door.stuck.lock().unwrap().as_ref().is_some_and(|name| request.target.contains(name.as_str())) {
                return Some(Reply::hang());
            }
            if let Some(answer) = at_door.answers.lock().unwrap().pop_front() {
                return Some(answer);
            }
        }
        front.answer(fake, request)
    })
    .await;
    let (a, b, carol) = (TestBox::new(0xa1), TestBox::new(0xb0), TestBox::new(0xc0));
    [&a, &b, &carol].into_iter().for_each(|tb| fake.add_box(tb));
    let book = Book(vec![entry(&a, ALICE), entry(&b, BOB), entry(&carol, CAROL)]);
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let (cover, stop) = cover_on(&transport, &server.base, config, on);
    let alice = peer_with(&server.base, a, ALICE, CONFIG, on, Some(cover.clone()));
    let bob = peer(&server.base, b, BOB, CONFIG, true);
    let w = World { fake, server, boxes, book, alice, bob };
    Paced { w, door, carol, cover, stop, transport }
}

fn cover_on(transport: &Arc<Transport>, base: &BaseUrl, config: CoverConfig, on: bool) -> (Arc<Cover>, watch::Sender<bool>) {
    let cover = Arc::new(Cover::new(MailboxClient::new(transport.clone(), base.clone(), NO_PACE), config, on));
    let (stop, stopped) = watch::channel(false);
    if on {
        tokio::spawn(cover.clone().run(stopped));
    }
    (cover, stop)
}

impl Paced {
    async fn send(&self, to: &[&str], body: &str) -> i64 {
        let to: Vec<String> = to.iter().map(|&to| to.to_owned()).collect();
        let alice = &self.w.alice;
        alice.outbox.send(&self.w.book, &alice.me.addr_key, &to, "hola", Zeroizing::new(body.into()), None).await.unwrap()
    }

    fn states(&self, id: i64) -> Vec<SentState> {
        self.w.alice.store.sent_recipients(id).unwrap().into_iter().map(|r| r.state).collect()
    }

    /// Envelopes the server got, for any mailbox.
    fn envelopes(&self) -> usize {
        self.w.server.requests().iter().filter(|r| r.method == "POST" && r.target.ends_with("/deliver")).count()
    }
}

#[tokio::test]
async fn the_first_mail_waits_for_its_turn_already_stored_and_never_says_sent_before_the_server_has_it() {
    // The pace gives its first moment 300 ms from now at the soonest.
    let p = paced(every(6_000), true).await;
    let Paced { w, cover, .. } = &p;
    let id = p.send(&[BOB], "primera").await;
    assert_eq!((p.envelopes(), p.states(id)), (0, vec![SentState::Queued]), "send returned: nothing has gone out");
    assert!(w.alice.store.sent_copy(id).unwrap().is_none(), "nor is there a copy to keep yet");
    assert_eq!(w.alice.outbox.waiting(local_now()).await, Ok(Waiting::Now));
    let turn = tokio::time::timeout(Duration::from_millis(250), w.alice.outbox.turn()).await;
    assert!(turn.is_err(), "its turn has not come");
    assert_eq!((p.envelopes(), cover.counts().real_writes), (0, 0));

    // With a faster pace it goes, with one moment.
    let (quick, _stop) = cover_on(&p.transport, &w.server.base, every(30), true);
    let alice = over(&w.server.base, clone_box(&w.alice.me), ALICE, CONFIG, (w.alice._dir.clone(), w.alice.store.clone()), Some(quick.clone()));
    alice.by_turns(&w.book).await;
    assert_eq!((p.envelopes(), p.states(id), quick.counts().real_writes), (1, vec![SentState::Sent], 1));
    assert!(w.alice.store.sent_copy(id).unwrap().is_some());
    assert_eq!(w.bob.fetch(&w.book).await, 1);
}

#[tokio::test]
async fn each_recipient_and_each_box_takes_a_turn_of_its_own_in_the_same_queue() {
    let p = paced(every(30), true).await;
    let Paced { w, cover, carol, .. } = &p;
    let World { fake, boxes, book, alice, bob, .. } = w;
    let first = p.send(&[BOB, CAROL], "a los dos").await;
    alice.by_turns(book).await;
    assert_eq!(p.states(first), [SentState::Sent; 2]);
    assert_eq!((fake.delivered_to(&bob.me), fake.delivered_to(carol), cover.counts().real_writes), (1, 1, 2));
    // Bob's first answer already goes by boxes, and Alice's next mail: by his channel to him, in
    // three boxes, and to Carol's mailbox.
    assert_eq!(bob.fetch(book).await, 1);
    bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!((fake.delivered_to(&alice.me), boxes.counts().0), (0, 1));
    assert_eq!(alice.channels.poll(book).await, 1);
    let before = cover.counts().real_writes;
    let second = p.send(&[BOB, CAROL], &"párrafo largo. ".repeat(600)).await;
    alice.by_turns(book).await;
    assert_eq!(p.states(second), [SentState::Sent; 2]);
    assert_eq!((fake.delivered_to(&bob.me), fake.delivered_to(carol), boxes.counts().0), (1, 2, 1 + 3));
    assert_eq!(cover.counts().real_writes - before, 4, "three boxes and an envelope");
}

#[tokio::test]
async fn an_app_closed_with_mail_waiting_sends_it_once_at_the_next_opening() {
    let p = paced(every(60_000), true).await;
    let World { server, book, alice, bob, .. } = &p.w;
    let ids = [p.send(&[BOB], "una").await, p.send(&[BOB, CAROL], "dos").await];
    p.stop.send(true).unwrap();
    assert_eq!(p.envelopes(), 0);
    // Another session over the same store, as after closing the app with the mail waiting.
    let (cover, _stop) = cover_on(&p.transport, &server.base, every(20), true);
    let again = over(&server.base, clone_box(&alice.me), ALICE, CONFIG, (alice._dir.clone(), alice.store.clone()), Some(cover));
    again.by_turns(book).await;
    assert!(ids.iter().all(|&id| p.states(id).iter().all(|state| *state == SentState::Sent)));
    assert_eq!(p.envelopes(), 3, "each once");
    assert_eq!(again.outbox.waiting(i64::MAX).await, Ok(Waiting::Later(None)));
    assert_eq!(bob.fetch(book).await, 2);
}

#[tokio::test]
async fn a_delivery_cut_before_its_answer_keeps_its_place_and_is_shown_once() {
    let p = paced(every(20), true).await;
    let World { book, alice, bob, .. } = &p.w;
    let id = p.send(&[BOB], "una").await;
    // The app closes in the middle: the server takes the envelope and its answer never comes.
    *p.door.stuck.lock().unwrap() = Some(hex::encode(bob.me.addr_key));
    let claim = alice.outbox.claim(alice.outbox.turn().await).await.unwrap().unwrap();
    let cut = tokio::time::timeout(Duration::from_millis(300), alice.outbox.deliver_claimed(book, claim)).await;
    assert!(cut.is_err());
    let left = alice.store.sent_recipients(id).unwrap().remove(0);
    assert!(left.state == SentState::Queued && left.due_at.is_some(), "it still waits for its turn");
    let taken = p.w.server.requests().into_iter().rfind(|r| r.target.ends_with("/deliver")).unwrap().body;
    p.w.fake.deliver_envelope(&bob.me, taken);
    *p.door.stuck.lock().unwrap() = None;
    alice.by_turns(book).await;
    assert_eq!((p.states(id), p.w.fake.delivered_to(&bob.me)), (vec![SentState::Sent], 2));
    bob.fetch(book).await;
    assert_eq!(bob.subjects(), ["hola"], "the same mail: kept once");
}

#[tokio::test]
async fn a_refused_one_says_so_and_a_retry_waits_for_a_turn_too() {
    let p = paced(every(20), true).await;
    let World { book, alice, .. } = &p.w;
    p.door.answers.lock().unwrap().push_back(Reply::new(507));
    let id = p.send(&[BOB, CAROL], "a los dos").await;
    alice.by_turns(book).await;
    assert_eq!(p.states(id), [SentState::Failed(SendFailure::MailboxFull), SentState::Sent]);
    // Pressed twice: queued once, and nothing goes out before its turn.
    alice.outbox.retry(book, id).await.unwrap();
    alice.outbox.retry(book, id).await.unwrap();
    assert_eq!((p.envelopes(), p.states(id)), (2, vec![SentState::Queued, SentState::Sent]));
    alice.by_turns(book).await;
    assert_eq!((p.envelopes(), p.states(id)), (3, vec![SentState::Sent; 2]));
    alice.outbox.retry(book, id).await.unwrap();
    assert_eq!(alice.outbox.waiting(i64::MAX).await, Ok(Waiting::Later(None)), "sent: nothing to retry");
}

#[tokio::test]
async fn an_envelope_that_never_ends_holds_back_neither_the_boxes_nor_other_mail() {
    let p = paced(every(20), true).await;
    let World { fake, boxes, book, alice, bob, .. } = &p.w;
    let hello = p.send(&[BOB], "hola").await;
    alice.by_turns(book).await;
    assert_eq!((p.states(hello), bob.fetch(book).await), (vec![SentState::Sent], 1));
    bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!(alice.channels.poll(book).await, 1);

    // A large mail to Carol that never finishes going up, and one to Bob behind it.
    *p.door.stuck.lock().unwrap() = Some(hex::encode(p.carol.addr_key));
    let large = p.send(&[CAROL, BOB], &"x".repeat(200_000)).await;
    let claim = alice.outbox.claim(alice.outbox.turn().await).await.unwrap().unwrap();
    let uploading = alice.outbox.deliver_claimed(book, claim);
    tokio::pin!(uploading);
    let written = boxes.counts().0;
    let small = p.send(&[BOB], "cabe en un casillero").await;
    tokio::select! {
        () = &mut uploading => panic!("it has no answer"),
        () = alice.by_turns(book) => {}
    }
    assert_eq!((p.states(small), boxes.counts().0 - written), (vec![SentState::Sent], 1));
    // The other recipient of the large mail waits for it: never two large ones of a mail at once.
    assert_eq!((p.states(large), fake.delivered_to(&bob.me)), (vec![SentState::Queued; 2], 1));
}

#[tokio::test]
async fn a_deleted_mail_leaves_the_queue_at_once() {
    let p = paced(every(40), true).await;
    let World { book, alice, .. } = &p.w;
    let id = p.send(&[BOB, CAROL], "a los dos").await;
    tokio::time::timeout(Duration::from_secs(2), alice.outbox.delete(id)).await.expect("no wait for its turn").unwrap();
    let turn = alice.outbox.turn().await;
    assert!(turn.granted() && alice.outbox.claim(turn).await.unwrap().is_none());
    alice.by_turns(book).await;
    assert_eq!(p.envelopes(), 0);
}

/// The registry not read yet for the first `0` lookups.
struct Late<'a>(AtomicUsize, &'a Book);

impl SendContext for Late<'_> {
    fn auth_seed(&self, address: &Address) -> Option<Zeroizing<[u8; 32]>> {
        self.1.auth_seed(address)
    }

    async fn resolve_recipient(&self, text: &str) -> std::result::Result<Recipient, DirectoryError> {
        let left = self.0.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| left.checked_sub(1)).is_ok();
        if left { Err(DirectoryError::RegistryUnavailable) } else { self.1.resolve_recipient(text).await }
    }
}

#[tokio::test]
async fn one_whose_delivery_could_not_begin_waits_for_a_later_turn_instead_of_failing() {
    let p = paced(every(20), true).await;
    let alice = &p.w.alice;
    let id = p.send(&[BOB], "hola").await;
    let late = Late(AtomicUsize::new(1), &p.w.book);
    let before = local_now();
    let claim = alice.outbox.claim(alice.outbox.turn().await).await.unwrap().unwrap();
    alice.outbox.deliver_claimed(&late, claim).await;
    let left = alice.store.sent_recipients(id).unwrap().remove(0);
    assert_eq!((left.state, p.envelopes()), (SentState::Queued, 0));
    // With margin for a clock that jumps back (WSL).
    assert!(left.due_at.is_some_and(|due| (before + 50..before + 200).contains(&due)), "{left:?} {before}");
    assert!(matches!(alice.outbox.waiting(local_now()).await, Ok(Waiting::Later(Some(_)))));
    alice.store.set_recipient_due(id, 0, 0).unwrap();
    alice.by_turns(&late).await;
    assert_eq!(p.states(id), [SentState::Sent]);
}

#[tokio::test]
async fn the_stamp_is_taken_when_the_turn_comes() {
    let mut p = paced(every(20), true).await;
    let checkpoint = |root: &str| Checkpoint { root: root.repeat(32), period: 3, leaves: 16 };
    let now = u64::try_from(local_now()).unwrap();
    let day = crate::stamp::day_of(now);
    let stamp = |root: &str, index: u8| {
        Stamp::new(0, day, u32::from(index), (root.repeat(32), 3), &[0xfb, 0xff, index], Zeroizing::new([0x40 + index; 32]))
    };
    let reserve = Arc::new(StampReserve::default());
    reserve.set_server_time(now);
    reserve.set_checkpoint(checkpoint("ab"));
    assert!(reserve.put(stamp("ab", 0)));
    let alice = &mut p.w.alice;
    let transport = p.transport.clone();
    let client = MailboxClient::new(transport, p.w.server.base.clone(), NO_PACE).with_cover(p.cover.clone());
    alice.outbox = Outbox::new(client, alice.store.clone()).with_channels(alice.channels.clone()).with_stamps(reserve.clone());
    let id = p.send(&[BOB], "hola").await;
    // While it waits the registry moves on: the old stamp is no longer good, and is not what it goes with.
    reserve.set_checkpoint(checkpoint("cd"));
    let fresh = stamp("cd", 1);
    let header = fresh.header().to_owned();
    assert!(reserve.put(fresh));
    p.w.alice.by_turns(&p.w.book).await;
    let requests = p.w.server.requests();
    let sent = requests.iter().find(|r| r.target.ends_with("/deliver")).unwrap();
    assert_eq!((p.states(id), sent.header("nightmail-stamp")), (vec![SentState::Sent], Some(header.as_str())));
}

#[tokio::test]
async fn the_copies_of_sent_mail_take_a_turn_too() {
    let p = paced(every(30), true).await;
    let World { fake, book, alice, .. } = &p.w;
    let id = p.send(&[BOB], "hola").await;
    alice.by_turns(book).await;
    let before = p.cover.counts().real_writes;
    let target = SyncTarget { addr_key: alice.me.addr_key, address: ALICE.into(), keys: alice.me.keys() };
    let done = alice.outbox.deliver_whole_batch(&target, i64::MAX).await;
    assert_eq!(done, Ok(BatchDelivery::Delivered));
    assert_eq!((fake.delivered_to(&alice.me), p.cover.counts().real_writes - before), (1, 1));
    assert!(alice.store.sent_copy(id).unwrap().is_none());
}

#[tokio::test]
async fn behind_the_lock_what_waited_goes_spread_out_and_an_unlock_leaves_the_rest_to_the_session() {
    let p = paced(every(60_000), true).await;
    let World { book, alice, .. } = &p.w;
    let ids = [p.send(&[BOB, CAROL], "dos").await, p.send(&[BOB], "uno").await];
    // The lock stops the pace first.
    p.stop.send(true).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    // Unlocked at once: nothing of this goes.
    alice.outbox.deliver_behind_lock(book, Duration::from_millis(200), || false).await;
    assert_eq!(p.envelopes(), 0);
    let within = Duration::from_millis(400);
    tokio::time::timeout(Duration::from_secs(10), alice.outbox.deliver_behind_lock(book, within, || true)).await.unwrap();
    assert!(ids.iter().all(|&id| p.states(id).iter().all(|state| *state == SentState::Sent)));
    assert_eq!(p.envelopes(), 3);
}

/// «Enviar ahora y cerrar»: behind the lock screen every recipient still waiting goes
/// at once, also one put off a little after a try that could not begin; each is tried once, and one that fails again
/// keeps its place for the next opening.
#[tokio::test]
async fn send_now_sends_every_recipient_waiting_also_one_put_off_each_tried_once() {
    let p = paced(every(60_000), true).await;
    let World { book, alice, .. } = &p.w;
    let both = p.send(&[BOB, CAROL], "dos").await;
    let put_off = p.send(&[BOB], "aplazado").await;
    alice.store.set_recipient_due(put_off, 0, local_now() + 3600).unwrap();
    p.stop.send(true).unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    tokio::time::timeout(Duration::from_secs(10), alice.outbox.deliver_all_now(book)).await.unwrap();
    assert_eq!(p.states(both), [SentState::Sent; 2]);
    assert_eq!(p.states(put_off), [SentState::Sent]);
    assert_eq!(p.envelopes(), 3, "each recipient once");
    // Refused: tried once, not again.
    let refused = p.send(&[BOB], "llena").await;
    p.door.answers.lock().unwrap().push_back(Reply::new(507));
    tokio::time::timeout(Duration::from_secs(10), alice.outbox.deliver_all_now(book)).await.unwrap();
    assert_eq!(p.states(refused), [SentState::Failed(SendFailure::MailboxFull)]);
    assert_eq!(p.envelopes(), 4);
    assert!(alice.store.next_delivery_due().unwrap().is_none());
}

#[tokio::test]
async fn with_the_setting_off_mail_goes_as_without_any_of_this() {
    let p = paced(every(60_000), false).await;
    let World { server, fake, book, alice, bob, .. } = &p.w;
    assert!(!alice.outbox.paced());
    let before = local_now();
    let id = p.send(&[BOB, CAROL], "a los dos").await;
    // The first one went before `send` returned, and the other waits its 5-60 s.
    let list = alice.store.sent_recipients(id).unwrap();
    assert_eq!((list[0].state, list[0].due_at, list[1].state), (SentState::Sent, None, SentState::Queued));
    let (min, max) = (SPREAD_MIN.as_secs() as i64, SPREAD_MAX.as_secs() as i64);
    assert!(list[1].due_at.is_some_and(|due| (before + min - 5..=local_now() + max + 5).contains(&due)));
    alice.store.set_recipient_due(id, 1, 0).unwrap();
    alice.outbox.deliver_due(book, id, 1).await.unwrap();
    assert_eq!(p.states(id), [SentState::Sent; 2]);
    // A refusal, and a retry that goes at once.
    p.door.answers.lock().unwrap().push_back(Reply::new(507));
    let refused = p.send(&[BOB], "llena").await;
    assert_eq!(p.states(refused), [SentState::Failed(SendFailure::MailboxFull)]);
    alice.outbox.retry(book, refused).await.unwrap();
    assert_eq!(p.states(refused), [SentState::Sent]);
    // The copies at their own moment and nothing more.
    let target = SyncTarget { addr_key: alice.me.addr_key, address: ALICE.into(), keys: alice.me.keys() };
    assert_eq!(alice.outbox.deliver_whole_batch(&target, i64::MAX).await, Ok(BatchDelivery::Delivered));
    assert_eq!((fake.delivered_to(&bob.me), fake.delivered_to(&alice.me)), (2, 1));
    // The very requests an outbox that knows nothing of the boxes makes for the same mail.
    let asked = |requests: &[Request]| requests.iter().map(|r| (r.method.clone(), r.target.clone())).collect::<Vec<_>>();
    let with = asked(&server.requests());
    let plain = paced(every(60_000), false).await;
    let a = &plain.w.alice;
    let bare = Outbox::new(MailboxClient::new(plain.transport.clone(), plain.w.server.base.clone(), NO_PACE), a.store.clone());
    let send = async |to: &[&str]| {
        let to: Vec<String> = to.iter().map(|&to| to.to_owned()).collect();
        bare.send(&plain.w.book, &a.me.addr_key, &to, "hola", Zeroizing::new("x".into()), None).await.unwrap()
    };
    let id = send(&[BOB, CAROL]).await;
    a.store.set_recipient_due(id, 1, 0).unwrap();
    bare.deliver_due(&plain.w.book, id, 1).await.unwrap();
    plain.door.answers.lock().unwrap().push_back(Reply::new(507));
    let refused = send(&[BOB]).await;
    bare.retry(&plain.w.book, refused).await.unwrap();
    let target = SyncTarget { addr_key: a.me.addr_key, address: ALICE.into(), keys: a.me.keys() };
    bare.deliver_whole_batch(&target, i64::MAX).await.unwrap();
    assert_eq!(with, asked(&plain.w.server.requests()));
    assert_eq!(p.cover.counts().real_writes, 0);
    assert!(!Turn::default().granted());
}

#[tokio::test]
async fn a_mail_that_fails_at_its_turn_is_to_be_told_about_until_seen() {
    let p = paced(every(20), true).await;
    let World { book, alice, .. } = &p.w;
    let refuse = |n: usize| p.door.answers.lock().unwrap().extend((0..n).map(|_| Reply::new(507)));
    let unseen = || alice.store.failed_unseen().unwrap();
    let full = SentState::Failed(SendFailure::MailboxFull);

    // Waiting, going again later by itself, or delivered: nothing to tell.
    let fine = p.send(&[BOB], "bien").await;
    let late = Late(AtomicUsize::new(1), book);
    let claim = alice.outbox.claim(alice.outbox.turn().await).await.unwrap().unwrap();
    alice.outbox.deliver_claimed(&late, claim).await;
    assert_eq!((p.states(fine), unseen()), (vec![SentState::Queued], vec![]));
    alice.store.set_recipient_due(fine, 0, 0).unwrap();
    alice.by_turns(book).await;
    assert_eq!((p.states(fine), unseen()), (vec![SentState::Sent], vec![]));

    // Two refused, one of them an address that is gone: both, once each, also for two recipients of one mail.
    refuse(2);
    let first = p.send(&[BOB, CAROL], "a los dos").await;
    alice.by_turns(book).await;
    let second = p.send(&[BOB], "otra").await;
    alice.by_turns(&Book(vec![entry(&alice.me, ALICE)])).await;
    assert_eq!((p.states(first), p.states(second)), (vec![full; 2], vec![SentState::Failed(SendFailure::NoRecipient)]));
    assert_eq!(unseen(), [first, second]);

    // Seen: not again. Retried, it waits again; refused once more, it is told again.
    alice.store.forget_failed_unseen(&[first]).unwrap();
    assert_eq!(unseen(), [second]);
    alice.outbox.retry(book, second).await.unwrap();
    assert_eq!(unseen(), [0; 0]);
    refuse(1);
    alice.by_turns(book).await;
    assert_eq!((p.states(second), unseen()), (vec![full], vec![second]));
    // Deleted: nothing left to tell, also if its row's number is used again.
    alice.outbox.delete(second).await.unwrap();
    assert_eq!(unseen(), [0; 0]);

    // Behind the lock screen as well.
    let locked = p.send(&[BOB], "al bloquear").await;
    p.stop.send(true).unwrap();
    refuse(1);
    let within = Duration::from_millis(50);
    tokio::time::timeout(Duration::from_secs(10), alice.outbox.deliver_behind_lock(book, within, || true)).await.unwrap();
    assert_eq!((p.states(locked), unseen()), (vec![full], vec![locked]));
}

#[tokio::test]
async fn with_the_setting_off_a_failure_is_only_the_state_of_the_mail() {
    let p = paced(every(60_000), false).await;
    let World { book, alice, .. } = &p.w;
    p.door.answers.lock().unwrap().extend([Reply::new(507), Reply::new(507), Reply::new(507)]);
    let id = p.send(&[BOB, CAROL], "a los dos").await;
    alice.store.set_recipient_due(id, 1, 0).unwrap();
    alice.outbox.deliver_due(book, id, 1).await.unwrap();
    alice.outbox.retry(book, id).await.unwrap();
    assert!(p.states(id).contains(&SentState::Failed(SendFailure::MailboxFull)));
    assert!(alice.store.failed_unseen().unwrap().is_empty());
}
