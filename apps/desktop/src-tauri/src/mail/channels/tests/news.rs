//! Reading the conversations by the news of the boxes (`crate::mail::box_news`): only the boxes
//! announced are asked, and no mail is lost when the news cannot answer.

use tokio::sync::watch;

use super::*;
use crate::mail::cover::{Cover, CoverConfig};

/// Rounds of 200 ms with 4 moments (for a server without the news), and no fake writes.
const QUICK: CoverConfig = CoverConfig {
    round: Duration::from_millis(200),
    round_bounds: (Duration::from_millis(100), Duration::from_secs(3600)),
    recheck: Duration::from_secs(3600),
    after_close: (Duration::from_millis(50), Duration::from_millis(150)),
    late_file: (Duration::from_millis(100), Duration::from_millis(150)),
    reads_per_round: 4,
    write_mean: Duration::from_millis(15),
    decoy_life: 1000,
};

const HOUR: i64 = 3600;

fn running(base: &BaseUrl) -> (Arc<Cover>, watch::Sender<bool>) {
    running_with(base, QUICK)
}

fn running_with(base: &BaseUrl, config: CoverConfig) -> (Arc<Cover>, watch::Sender<bool>) {
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let cover = Arc::new(Cover::new(MailboxClient::new(transport, base.clone(), NO_PACE), config, true));
    let (stop, stopped) = watch::channel(false);
    tokio::spawn(cover.clone().run(stopped));
    (cover, stop)
}

/// Alice and Bob on a server with the news of the boxes (unless `news` is false), each with its cover traffic.
async fn world(news: bool) -> World {
    let boxes = Arc::new(BoxServer::default());
    boxes.desk.lock().unwrap().on = news;
    let front = boxes.clone();
    let (fake, server) = FakeMailbox::serve_behind(0, move |fake, request| front.answer(fake, request)).await;
    let (a, b) = (TestBox::new(0xa1), TestBox::new(0xb0));
    fake.add_box(&a);
    fake.add_box(&b);
    let book = Book(vec![entry(&a, ALICE), entry(&b, BOB)]);
    let with_cover = |me: TestBox, address: &'static str| {
        let (cover, stop) = running(&server.base);
        let mut peer = peer_with(&server.base, me, address, CONFIG, true, Some(cover.clone()));
        peer.cover = Some((cover, stop));
        peer
    };
    let (alice, bob) = (with_cover(a, ALICE), with_cover(b, BOB));
    World { fake, server, boxes, book, alice, bob }
}

impl Peer {
    fn its_cover(&self) -> &Arc<Cover> {
        &self.cover.as_ref().unwrap().0
    }

    /// What its loop does: at the start of a round, with the news just downloaded, it reads its conversations.
    async fn turn(&self, book: &Book) -> usize {
        let mut rounds = self.its_cover().rounds();
        rounds.borrow_and_update();
        rounds.changed().await.unwrap();
        self.channels.poll(book).await
    }

    /// The app is closed: its cover traffic stops.
    fn close(&self) {
        self.cover.as_ref().unwrap().1.send(true).unwrap();
    }

    /// The app is opened again over the same profile: nothing of the session before is in memory.
    fn reopen(&self, w: &World) -> Peer {
        let (cover, stop) = running(&w.server.base);
        let kept = (self._dir.clone(), self.store.clone());
        let mut peer = over(&w.server.base, clone_box(&self.me), self.address, CONFIG, kept, Some(cover.clone()));
        peer.cover = Some((cover, stop));
        peer.channels.skew(w.boxes.desk.lock().unwrap().ahead);
        peer
    }

    /// The marks of its weeks: the server's time at which each had nothing left to read.
    fn marks(&self) -> Vec<(u32, u64)> {
        let mut marks: Vec<(u32, u64)> =
            self.store.conversation_news().unwrap().into_iter().map(|(_, _, period, until)| (period, until)).collect();
        marks.sort_unstable();
        marks
    }
}

impl World {
    /// Time goes by for everybody: the server and both computers.
    fn pass(&self, seconds: i64) {
        self.boxes.desk.lock().unwrap().ahead += seconds;
        self.alice.channels.skew(seconds);
        self.bob.channels.skew(seconds);
    }

    /// The ids of the boxes asked for since the request number `from`.
    fn asked(&self, from: usize) -> Vec<[u8; 32]> {
        let requests = self.server.requests();
        requests[from..]
            .iter()
            .filter(|r| r.method == "GET")
            .filter_map(|r| hex::decode(r.target.strip_prefix("/v1/boxes/")?).ok()?.try_into().ok())
            .collect()
    }

    /// The groups of boxes asked for since the request number `from`, in the order asked.
    fn groups(&self, from: usize) -> Vec<u32> {
        let requests = self.server.requests();
        let asked = requests[from..].iter().filter(|r| r.method == "GET");
        asked.filter_map(|r| r.target.strip_prefix("/v1/boxes/group/")?.parse().ok()).collect()
    }

    /// How many of them were for a box nobody had written: somebody waiting for it, as the server sees it.
    fn waits(&self, from: usize) -> usize {
        let boxes = self.boxes.boxes.lock().unwrap();
        self.asked(from).iter().filter(|id| !boxes.contains_key(*id)).count()
    }

    /// Downloads of the news since the request number `from`: the recent tranche, and days.
    fn downloads(&self, from: usize) -> (usize, usize) {
        let requests = self.server.requests();
        let news = requests[from..].iter().filter_map(|r| r.target.strip_prefix("/v1/boxes/news"));
        news.fold((0, 0), |(recent, days), rest| if rest.is_empty() { (recent + 1, days) } else { (recent, days + 1) })
    }

    fn mark(&self) -> usize {
        self.server.requests().len()
    }

    /// The first mail, its answer, and a round of each so that every week read has its mark.
    async fn settle(&self) {
        let World { book, alice, bob, .. } = self;
        alice.send(book, bob, "hola", "primera").await;
        assert_eq!(bob.fetch(book).await, 1);
        bob.send(book, alice, "re: hola", "respuesta").await;
        assert_eq!(alice.turn(book).await, 1);
        assert_eq!(bob.turn(book).await, 0);
        assert!(!alice.marks().is_empty() && !bob.marks().is_empty());
    }
}

#[tokio::test]
async fn with_the_news_only_the_boxes_announced_are_asked_and_no_decoy() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;

    // Nothing new: round after round Bob downloads the list and asks for no box at all.
    let quiet = w.mark();
    for _ in 0..3 {
        assert_eq!(bob.turn(book).await, 0);
    }
    assert_eq!(w.asked(quiet), Vec::<[u8; 32]>::new());
    assert!(w.downloads(quiet).0 >= 3, "the recent tranche each round, by both");
    assert_eq!(w.downloads(quiet).1, 0, "and no day: each tranche continues the one before");

    // A mail of three boxes and a short one: Bob asks for the group they are in, once, and for no box by its id.
    let before = boxes.counts().0;
    alice.send(book, bob, "largo", &"párrafo largo. ".repeat(600)).await;
    alice.send(book, bob, "corto", "y otro").await;
    assert_eq!(boxes.counts().0, before + 4);
    let busy = w.mark();
    assert_eq!(bob.turn(book).await, 2);
    assert_eq!(bob.subjects(), ["hola", "largo", "corto"]);
    assert_eq!((w.asked(busy), w.groups(busy)), (Vec::new(), vec![1]), "the four in one download; none by its id");
    // No fixed moments and no decoys while the server has the news; the fake writes are off unless set.
    for peer in [alice, bob] {
        let counts = peer.its_cover().counts();
        assert!(peer.its_cover().with_news());
        assert_eq!((counts.decoy_reads, counts.fake_writes), (0, 0), "{counts:?}");
    }
    // And nothing comes twice.
    assert_eq!(bob.turn(book).await, 0);
    assert_eq!(bob.subjects().len(), 3);
}

#[tokio::test]
async fn the_boxes_announced_are_asked_at_moments_of_their_own_not_together() {
    let w = world(true).await;
    let World { book, alice, bob, .. } = &w;
    w.settle().await;
    alice.send(book, bob, "largo", &"párrafo largo. ".repeat(600)).await;
    let mut rounds = bob.its_cover().rounds();
    rounds.borrow_and_update();
    rounds.changed().await.unwrap();
    let started = std::time::Instant::now();
    assert_eq!(bob.channels.poll(book).await, 1);
    // Three boxes, each after a wait of its own drawn in the round (180 ms of it): all at once would take none.
    assert!(started.elapsed() >= Duration::from_millis(20), "{:?}", started.elapsed());
    assert!(started.elapsed() < Duration::from_secs(2), "and not one after the other, round after round: {:?}", started.elapsed());
}

#[tokio::test]
async fn back_after_two_eight_or_sixty_days_the_days_missed_are_downloaded_and_nothing_is_lost() {
    for days in [2, 8, 60] {
        let w = world(true).await;
        let World { book, alice, bob, .. } = &w;
        w.settle().await;
        bob.close();
        // Bob's computer is off; Alice writes the next day, and again the day before he is back.
        w.pass(DAY);
        alice.send(book, bob, "al día siguiente", "uno").await;
        w.pass((days - 2) * DAY + 5 * HOUR);
        alice.send(book, bob, "el día antes de volver", &"dos, largo. ".repeat(600)).await;
        w.pass(DAY - 5 * HOUR);

        let back = bob.reopen(&w);
        let from = w.mark();
        assert_eq!(back.turn(book).await, 2, "after {days} days");
        let mut subjects = back.subjects();
        subjects.sort();
        assert_eq!(subjects, ["al día siguiente", "el día antes de volver", "hola"]);
        // The days since his marks were downloaded, and the boxes were asked for by their groups: none by its id.
        let (_, downloaded) = w.downloads(from);
        assert!(downloaded >= usize::try_from(days).unwrap() && downloaded <= usize::try_from(days).unwrap() + 2, "{days} days: {downloaded}");
        assert_eq!((w.asked(from).len(), w.groups(from).is_empty()), (0, false), "after {days} days");
        // From then on the recent tranche is enough again.
        let after = w.mark();
        assert_eq!(back.turn(book).await, 0);
        assert_eq!((w.downloads(after).1, w.asked(after).len(), w.groups(after).len()), (0, 0, 0));
    }
}

#[tokio::test]
async fn where_the_news_do_not_reach_back_the_boxes_are_asked_one_by_one_as_before() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    bob.close();
    w.pass(DAY);
    alice.send(book, bob, "antes del corte", "uno").await;
    w.pass(7 * DAY);
    // The list was cut for size: it holds the last three days and a half, and Bob's marks are eight days old.
    {
        let mut desk = boxes.desk.lock().unwrap();
        desk.held_from = desk.now() - 3 * 86_400 - 12 * 3600;
    }
    let back = bob.reopen(&w);
    let from = w.mark();
    assert_eq!(back.turn(book).await, 1);
    assert!(w.waits(from) >= 1, "the week's next box was asked for, as before the news");
    // Marked now: the next rounds ask nothing.
    let after = w.mark();
    assert_eq!(back.turn(book).await, 0);
    assert_eq!(w.asked(after).len(), 0);
    alice.send(book, bob, "después", "dos").await;
    assert_eq!(back.turn(book).await, 1);
}

#[tokio::test]
async fn a_profile_restored_asks_box_by_box_once_and_then_follows_the_news() {
    let w = world(true).await;
    let World { book, alice, bob, server, .. } = &w;
    w.settle().await;
    alice.send(book, bob, "leído", "antes de perderlo").await;
    assert_eq!(bob.turn(book).await, 1);
    alice.send(book, bob, "pendiente", "¿llega?").await;
    bob.close();

    // Nothing but the words, and the conversation as the profile's list gives it back: no mark of any week.
    let (cover, stop) = running(&server.base);
    let mut restored = peer_with(&server.base, clone_box(&bob.me), BOB, CONFIG, true, Some(cover.clone()));
    restored.cover = Some((cover, stop));
    restored.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::List).unwrap();
    assert!(restored.marks().is_empty());
    let from = w.mark();
    assert_eq!(restored.turn(book).await, 2);
    assert_eq!(restored.subjects(), ["leído", "pendiente"]);
    assert!(w.waits(from) >= 1, "every week the server may still hold, to its end");
    assert!(!restored.marks().is_empty());
    // Read to the end once: from here on, by the news.
    let after = w.mark();
    assert_eq!(restored.turn(book).await, 0);
    assert_eq!(w.asked(after).len(), 0);
    alice.send(book, bob, "otro", "más").await;
    let last = w.mark();
    assert_eq!(restored.turn(book).await, 1);
    assert_eq!((w.asked(last).len(), w.groups(last).len()), (0, 1));
}

#[tokio::test]
async fn a_read_that_fails_or_an_app_closed_half_way_leaves_the_mark_where_it_was() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    w.pass(3 * HOUR);
    // The mark of the week Alice writes in now (none yet, if the three hours went into a new week).
    let week = period_of(i64::try_from(boxes.desk.lock().unwrap().now()).unwrap());
    let mark = |peer: &Peer| peer.marks().into_iter().find(|(period, _)| *period == week).map(|(_, until)| until);
    let marked = mark(bob);

    // A mail of three boxes, and their reads fail.
    let before: Vec<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().collect();
    alice.send(book, bob, "largo", &"párrafo largo. ".repeat(600)).await;
    let written: Vec<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().filter(|id| !before.contains(id)).collect();
    assert_eq!(written.len(), 3);
    boxes.desk.lock().unwrap().failing = written.clone();
    assert_eq!(bob.turn(book).await, 0);
    assert!(boxes.desk.lock().unwrap().failing.is_empty(), "they were asked for");
    assert_eq!(mark(bob), marked, "nothing says the week was read to its end");

    // The app is closed in the middle of the next reading: its boxes wait for their moments, and are never asked.
    boxes.desk.lock().unwrap().failing.clear();
    let mut rounds = bob.its_cover().rounds();
    rounds.borrow_and_update();
    rounds.changed().await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(1), bob.channels.poll(book)).await.is_err());
    assert_eq!(mark(bob), marked);
    bob.close();

    // Opened again three hours later (the recent tranche no longer reaches the mark: the day does): the mail is whole.
    w.pass(3 * HOUR);
    let back = bob.reopen(&w);
    assert_eq!(back.turn(book).await, 1);
    assert_eq!(back.subjects(), ["hola", "largo"]);
    assert!(mark(&back) > marked.max(Some(0)), "and now the mark moves");
}

/// Whoever runs the server can make the news fail, or say it has none. Asking box by box then, as this
/// did, showed the next box of every conversation: now nothing is asked for until the news are back, and the mail
/// comes then.
#[tokio::test]
async fn while_the_news_fail_or_vanish_no_box_is_asked_for_and_the_mail_comes_when_they_are_back() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    let rounds = |peer: &Peer| peer.its_cover().rounds();
    let mut expected = vec!["hola".to_owned()];
    for (case, subject) in [(0, "con el tablón caído"), (1, "con el tablón quitado"), (2, "con el servidor caído")] {
        {
            let mut desk = boxes.desk.lock().unwrap();
            match case {
                // The news cannot be downloaded (500).
                0 => desk.down = true,
                // The server says it has none (404), after having had them.
                1 => desk.on = false,
                // The whole server is down (a restart).
                _ => desk.stopped = true,
            }
        }
        // The round under way may have had its news: the second one from here certainly has not.
        let mut next = rounds(bob);
        next.borrow_and_update();
        next.changed().await.unwrap();
        next.changed().await.unwrap();
        assert!(bob.its_cover().news_down(), "case {case}");
        if case == 2 {
            boxes.desk.lock().unwrap().stopped = false;
            boxes.desk.lock().unwrap().down = true;
        }
        alice.send(book, bob, subject, "uno").await;
        let (from, marks) = (w.mark(), bob.marks());
        for _ in 0..2 {
            assert_eq!(bob.turn(book).await, 0, "case {case}");
        }
        assert_eq!(w.asked(from), Vec::<[u8; 32]>::new(), "no box is asked for, case {case}");
        assert_eq!(bob.its_cover().counts().decoy_reads, 0, "nor a decoy: the rounds keep their shape");
        assert_eq!(bob.marks(), marks, "and nothing counts as read");
        // They come back, with the same boxes and the same list: only the box written is asked for.
        {
            let mut desk = boxes.desk.lock().unwrap();
            (desk.down, desk.on, desk.stopped) = (false, true, false);
        }
        let mut stored = 0;
        for _ in 0..3 {
            stored += bob.turn(book).await;
        }
        assert_eq!(stored, 1, "case {case}");
        assert_eq!(w.waits(from), 0, "case {case}");
        expected.push(subject.to_owned());
        assert_eq!(bob.subjects(), expected);
    }
}

/// The server tells an earlier time than before (its clock was set back, or whoever runs it says so): the marks kept
/// are later than its news. Asking box by box then showed the next box of every conversation: the news are taken back
/// to the start of the week instead, no box is asked for by its id, and nothing written since is missed.
#[tokio::test]
async fn a_server_whose_clock_is_set_back_gets_no_box_asked_for_by_its_id() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    let marked = bob.marks();
    boxes.desk.lock().unwrap().ahead -= 120;
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 0);
    assert_eq!(w.asked(from), Vec::<[u8; 32]>::new(), "nothing new: no box is asked for");
    assert!(w.downloads(from).1 >= 1, "the days back to the start of the week were taken");
    assert!(bob.marks().last() < marked.last(), "the mark is of the server's time as it is now");
    // The next round too. (How many days it downloads is not said: this computer's clock, which the fake server goes
    // by, may jump back on its own meanwhile.)
    let after = w.mark();
    assert_eq!(bob.turn(book).await, 0);
    assert_eq!(w.asked(after).len(), 0);

    // Set back again, with a mail written just after: it comes, by its group.
    boxes.desk.lock().unwrap().ahead -= 120;
    alice.send(book, bob, "con el reloj atrasado", "uno").await;
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 1);
    assert_eq!(w.asked(from), Vec::<[u8; 32]>::new());
    assert_eq!(bob.subjects(), ["hola", "con el reloj atrasado"]);
}

/// A conversation that has just begun has no mark, and its first box of the week is not there yet.
/// Asked for box by box, as it was, that box was asked right after the first mail was delivered (by its sender) or
/// downloaded (by its recipient), and whoever runs the server could tie it to that address when it was written later.
/// Now the news are taken back to the start of the week, and the box is asked for only once it is listed.
#[tokio::test]
async fn a_conversation_that_has_just_begun_does_not_ask_for_its_first_box_until_it_is_there() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    let week = period_of(i64::try_from(boxes.desk.lock().unwrap().now()).unwrap());
    let first_box = |me: &Peer, peer: &Peer| {
        me.channels.inbound(&me.me.addr_key, &peer.me.addr_key).for_period(week).read_cap().box_id()
    };
    let (to_alice, to_bob) = (first_box(alice, bob), first_box(bob, alice));

    // Alice writes first, to Bob's mailbox: from now on she reads the channel she offered him.
    alice.send(book, bob, "hola", "primera").await;
    let from = w.mark();
    for _ in 0..2 {
        assert_eq!(alice.turn(book).await, 0);
    }
    assert!(!w.asked(from).contains(&to_alice), "the box Bob will answer in is not asked for while it is not there");
    assert!(alice.marks().iter().any(|(period, _)| *period == week), "and its week is marked all the same");
    // Bob downloads the first mail: the same on his side.
    assert_eq!(bob.fetch(book).await, 1);
    let from = w.mark();
    for _ in 0..2 {
        assert_eq!(bob.turn(book).await, 0);
    }
    assert!(!w.asked(from).contains(&to_bob));
    assert!(bob.marks().iter().any(|(period, _)| *period == week));

    // Bob answers: the box is listed, and only then asked for, once.
    bob.send(book, alice, "re: hola", "respuesta").await;
    let from = w.mark();
    assert_eq!(alice.turn(book).await, 1);
    assert_eq!((w.asked(from), w.groups(from).len()), (Vec::new(), 1), "in its group");
    alice.send(book, bob, "re: re: hola", "y otra").await;
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 1);
    assert_eq!((w.asked(from), w.groups(from).len()), (Vec::new(), 1));
}

/// The same when the conversation began on another installation of the profile, days ago in this week, and this
/// one learns of it now: what was written meanwhile is found by the days of the news, with no box asked in vain in
/// the week of now.
#[tokio::test]
async fn a_conversation_learned_late_finds_what_was_written_this_week_by_the_news() {
    let w = world(true).await;
    let World { book, alice, bob, server, boxes, .. } = &w;
    w.settle().await;
    // Not across a week's start: the mail below must be of the week of now.
    let now = i64::try_from(boxes.desk.lock().unwrap().now()).unwrap();
    let hours = if period_of(now + 5 * HOUR) == period_of(now) { 5 } else { 0 };
    alice.send(book, bob, "para el otro equipo", "uno").await;
    w.pass(hours * HOUR);
    let week = period_of(i64::try_from(boxes.desk.lock().unwrap().now()).unwrap());

    // Another installation of Bob's, which learns of the conversation only now (no mark of any week).
    let (cover, stop) = running(&server.base);
    let mut other = peer_with(&server.base, clone_box(&bob.me), BOB, CONFIG, true, Some(cover.clone()));
    other.cover = Some((cover, stop));
    other.channels.skew(boxes.desk.lock().unwrap().ahead);
    other.store.conversations_learned(&bob.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
    let from = w.mark();
    assert_eq!(other.turn(book).await, 1);
    assert_eq!(other.subjects(), ["para el otro equipo"]);
    // Of the week of now, only boxes that are there were asked for.
    let this_week = other.channels.inbound(&bob.me.addr_key, &alice.me.addr_key).for_period(week).read_cap();
    let mut cap = this_week.clone();
    let mut of_the_week = Vec::new();
    for _ in 0..8 {
        of_the_week.push(cap.box_id());
        cap.advance();
    }
    let written = boxes.boxes.lock().unwrap();
    let in_vain = w.asked(from).into_iter().filter(|id| of_the_week.contains(id) && !written.contains_key(id)).count();
    assert_eq!(in_vain, 0);
}

#[tokio::test]
async fn a_box_published_between_two_downloads_is_found_by_the_next_one() {
    let w = world(true).await;
    let World { book, alice, bob, .. } = &w;
    w.settle().await;
    // Bob downloads the list; before he reads, Alice's box is published. This reading, with the list it took, does
    // not see it; the next list does.
    let mut rounds = bob.its_cover().rounds();
    rounds.borrow_and_update();
    rounds.changed().await.unwrap();
    alice.send(book, bob, "entre dos bajadas", "uno").await;
    let from = w.mark();
    let first = bob.channels.poll(book).await;
    let second = bob.turn(book).await;
    assert_eq!(first + second, 1);
    assert_eq!(w.waits(from), 0);

    // The same when the computer slept between the two: the app is still open, three hours have gone by and the
    // recent tranche no longer continues what it held. The day does.
    alice.send(book, bob, "mientras dormía", "dos").await;
    w.pass(3 * HOUR);
    alice.send(book, bob, "al despertar", "tres").await;
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 2);
    assert_eq!(w.waits(from), 0);
    assert!(w.downloads(from).1 >= 1, "the day, to fill the hole");
}

#[tokio::test]
async fn a_tag_that_matches_no_box_costs_one_request_and_loses_nothing() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    // The server lists the tag of the box Bob waits for, which nobody has written (another box's, by chance, or a
    // server that lies): Bob asks for the group it is said to be in, finds nothing of his there, and goes on.
    let next = {
        let (me, peer) = (bob.me.addr_key, alice.me.addr_key);
        let period = bob.marks().last().unwrap().0;
        let kept = bob.store.conversation_reading(&me, &peer, period).unwrap().unwrap();
        ReadCap::from_bytes(&kept.read_cap).unwrap().box_id()
    };
    {
        let mut desk = boxes.desk.lock().unwrap();
        let now = desk.now();
        desk.listed.push((now, next));
    }
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 0);
    if w.groups(from).is_empty() {
        // The round that was beginning had downloaded its news before the tag was listed: the next one has it.
        assert_eq!(bob.turn(book).await, 0);
    }
    assert_eq!((w.asked(from), w.groups(from).len()), (Vec::new(), 1));
    // The box is written later: its tag was already listed, and it is read. (By an Alice whose news do not list it:
    // one whose do takes it for written, `Channels::skip_listed`.)
    boxes.desk.lock().unwrap().listed.retain(|(_, id)| *id != next);
    alice.close();
    let alice = alice.reopen(&w);
    alice.send(book, bob, "ahora sí", "uno").await;
    assert!(boxes.boxes.lock().unwrap().contains_key(&next));
    assert_eq!(bob.turn(book).await, 1);
}

// ---------- By groups ----------

/// Every request for a box since the request number `from` that is neither the news nor a group.
fn named(w: &World, from: usize) -> Vec<String> {
    let requests = w.server.requests();
    let boxes = requests[from..].iter().filter(|r| r.target.starts_with("/v1/boxes/"));
    let named = boxes.filter(|r| !r.target.starts_with("/v1/boxes/news") && !r.target.starts_with("/v1/boxes/group/"));
    named.map(|r| format!("{} {}", r.method, r.target)).collect()
}

#[tokio::test]
async fn opening_the_app_and_every_round_after_it_name_no_box_to_the_server() {
    let w = world(true).await;
    let World { book, alice, bob, .. } = &w;
    w.settle().await;
    bob.close();
    w.pass(2 * DAY);
    alice.send(book, bob, "mientras no estabas", &"largo. ".repeat(1200)).await;
    alice.send(book, bob, "y otro", "corto").await;
    w.pass(HOUR);
    // Bob opens the app: the news he missed, and the groups his boxes are in. Not one id.
    let back = bob.reopen(&w);
    let from = w.mark();
    assert_eq!(back.turn(book).await, 2);
    assert_eq!(named(&w, from), Vec::<String>::new());
    assert!(!w.groups(from).is_empty());
    // And so round after round, with mail and without.
    assert_eq!(back.turn(book).await, 0);
    alice.send(book, bob, "ya abierto", "otro más").await;
    let alices = w.mark();
    assert_eq!(back.turn(book).await, 1);
    assert_eq!(back.turn(book).await, 0);
    assert_eq!(named(&w, alices), Vec::<String>::new());
    assert_eq!(back.subjects().len(), 4);
}

#[tokio::test]
async fn boxes_of_one_group_wanted_in_the_same_round_cost_one_download() {
    let w = world(true).await;
    let World { book, alice, bob, .. } = &w;
    w.settle().await;
    // Three boxes of one mail and one of another: all four in the first group of this server.
    alice.send(book, bob, "largo", &"párrafo largo. ".repeat(600)).await;
    alice.send(book, bob, "corto", "y otro").await;
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 2);
    assert_eq!(w.groups(from), vec![1], "one download for the four");
    assert_eq!(bob.its_cover().counts().group_reads, 1, "Bob's only one so far");
}

#[tokio::test]
async fn a_group_that_cannot_be_had_is_never_asked_box_by_box_and_is_asked_again_the_next_round() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    alice.send(book, bob, "largo", &"párrafo largo. ".repeat(600)).await;
    boxes.desk.lock().unwrap().groups_down = true;
    let from = w.mark();
    for round in 1..=2 {
        assert_eq!(bob.turn(book).await, 0);
        assert_eq!(named(&w, from), Vec::<String>::new(), "no id instead");
        assert_eq!(w.groups(from).len(), round, "asked once a round, whatever boxes of it are wanted");
    }
    // An answer that is not a group is no better: nothing is read out of it, and nothing asked by id.
    {
        let mut desk = boxes.desk.lock().unwrap();
        (desk.groups_down, desk.groups_garbled) = (false, true);
    }
    assert_eq!(bob.turn(book).await, 0);
    assert_eq!(named(&w, from), Vec::<String>::new());
    boxes.desk.lock().unwrap().groups_garbled = false;
    assert_eq!(bob.turn(book).await, 1, "the mail comes when the group does");
    assert_eq!(bob.subjects(), ["hola", "largo"]);
}

#[tokio::test]
async fn a_box_said_gone_in_its_group_without_the_proof_is_not_passed_over() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    let before: Vec<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().collect();
    alice.send(book, bob, "uno", "por el canal").await;
    let written: Vec<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().filter(|id| !before.contains(id)).collect();
    // The group says the box is gone and gives no proof of it: the reader stays where it was.
    boxes.lying.lock().unwrap().extend(&written);
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 0);
    assert_eq!(bob.turn(book).await, 0);
    assert!(w.groups(from).len() >= 2, "asked in its group each round");
    assert_eq!(named(&w, from), Vec::<String>::new());
    boxes.lying.lock().unwrap().clear();
    assert_eq!(bob.turn(book).await, 1, "nothing was skipped");
}

#[tokio::test]
async fn a_box_of_a_conversation_listed_without_a_group_is_not_asked_by_its_id() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    let before: Vec<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().collect();
    alice.send(book, bob, "uno", "por el canal").await;
    let written: Vec<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().filter(|id| !before.contains(id)).collect();
    // A server that lists every box as read before its round, to be asked for each by its id: it is asked for none.
    boxes.desk.lock().unwrap().early.extend(&written);
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 0);
    assert_eq!((named(&w, from), w.groups(from)), (Vec::<String>::new(), Vec::<u32>::new()));
    boxes.desk.lock().unwrap().early.clear();
    assert_eq!(bob.turn(book).await, 1);
}

#[tokio::test]
async fn the_computers_clock_does_not_decide_what_is_asked() {
    for wrong in [-40 * DAY, 40 * DAY] {
        let w = world(true).await;
        let World { book, alice, bob, .. } = &w;
        w.settle().await;
        // Bob's clock is set forty days off (the server's time is still heard).
        bob.channels.hear_server().await;
        bob.channels.misset(wrong);
        alice.send(book, bob, "con el reloj mal", "uno").await;
        let from = w.mark();
        assert_eq!(bob.turn(book).await, 1, "{wrong}");
        // Which tranches are missing comes from the server's times alone: no day is asked for by this clock. (Set
        // behind, it reads again weeks it had left behind, box by box: more is asked, nothing is skipped.)
        assert_eq!(w.downloads(from).1, 0, "{wrong}");
        assert!(wrong < 0 || w.waits(from) == 0);
        // Put right, nothing was skipped and nothing comes twice.
        bob.channels.misset(-wrong);
        alice.send(book, bob, "con el reloj bien", "dos").await;
        assert_eq!(bob.turn(book).await, 1);
        assert_eq!(bob.subjects(), ["hola", "con el reloj mal", "con el reloj bien"]);
    }
}

#[tokio::test]
async fn a_new_week_is_followed_by_the_news_if_they_were_held_before_it_began() {
    let w = world(true).await;
    let World { book, alice, bob, .. } = &w;
    w.settle().await;
    // To half an hour before the week ends, with the app open; then into the new week.
    let now = i64::try_from(w.boxes.desk.lock().unwrap().now()).unwrap();
    w.pass(PERIOD - now.rem_euclid(PERIOD) - HOUR / 2);
    assert_eq!(bob.turn(book).await, 0);
    w.pass(HOUR / 2 + 60);
    alice.send(book, bob, "semana nueva", "uno").await;
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 1);
    assert_eq!(w.waits(from), 0, "the week's first box was not asked for before it was there");
    assert_eq!(bob.subjects(), ["hola", "semana nueva"]);
}

#[tokio::test]
async fn a_server_without_the_news_is_read_as_before_with_fixed_reads_and_decoys() {
    let w = world(false).await;
    let World { book, alice, bob, .. } = &w;
    alice.send(book, bob, "hola", "primera").await;
    assert_eq!(bob.fetch(book).await, 1);
    bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!(alice.turn(book).await, 1);
    alice.send(book, bob, "sigue", "por el canal").await;
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 1);
    assert!(w.waits(from) >= 1, "the next box, and decoys");
    let counts = bob.its_cover().counts();
    assert!(!bob.its_cover().with_news() && counts.decoy_reads > 0, "{counts:?}");
    assert!(bob.marks().is_empty(), "no news, no marks");
}

// ---------- Writing past the boxes another installation wrote ----------

const LONG: &str = "párrafo largo. ";

impl Peer {
    /// Another installation of the same profile, told of its conversations and of nothing it wrote.
    fn another(&self, w: &World) -> Peer {
        let (cover, stop) = running(&w.server.base);
        let mut other = peer_with(&w.server.base, clone_box(&self.me), self.address, CONFIG, true, Some(cover.clone()));
        other.cover = Some((cover, stop));
        other.store.conversations_learned(&self.store.conversations().unwrap(), LearnedFrom::Device).unwrap();
        other
    }

    /// Until it holds news downloaded from now on (the first round may have begun its download before).
    async fn hears_the_news(&self) {
        let mut rounds = self.its_cover().rounds();
        for _ in 0..2 {
            rounds.borrow_and_update();
            rounds.changed().await.unwrap();
        }
    }

    async fn loses_the_news(&self, w: &World) {
        w.boxes.desk.lock().unwrap().down = true;
        while !self.its_cover().news_down() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// Where its next box to `to` goes.
    async fn next_place(&self, to: &Peer) -> Place {
        match self.channels.place(self.me.addr_key, to.me.addr_key).await.unwrap() {
            Placing::At(place) => place,
            _ => panic!("there is a channel, and the server's time"),
        }
    }
}

impl World {
    /// Boxes tried since the request number `from`, taken by the server or not.
    fn tried(&self, from: usize) -> usize {
        let requests = self.server.requests();
        let id = |target: &str| target.strip_prefix("/v1/boxes/").is_some_and(|id| id.len() == 64);
        requests[from..].iter().filter(|r| r.method == "POST" && id(&r.target)).count()
    }
}

#[tokio::test]
async fn an_installation_behind_another_writes_at_once_past_the_boxes_the_news_list() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    let other = bob.another(&w);
    for i in 0..4 {
        bob.send(book, alice, &format!("portátil {i}"), "corto").await;
    }
    other.hears_the_news().await;

    // Five boxes behind (the answer of the beginning too), then level, then three behind with a mail of three boxes.
    let (from, before) = (w.mark(), boxes.counts().0);
    other.send(book, alice, "sobremesa 1", "corto").await;
    other.send(book, alice, "sobremesa 2", "corto").await;
    bob.hears_the_news().await;
    bob.send(book, alice, "portátil largo", &LONG.repeat(600)).await;
    other.hears_the_news().await;
    other.send(book, alice, "sobremesa largo", &LONG.repeat(600)).await;

    assert_eq!(boxes.counts().0 - before, 1 + 1 + 3 + 3);
    assert_eq!(w.tried(from), 8, "each box tried was free: no 409");
    assert_eq!(w.asked(from), Vec::<[u8; 32]>::new(), "and none was looked up by its id");
    assert_eq!(w.downloads(from).1, 0, "nor a day of the news downloaded to write");
    assert_eq!(alice.turn(book).await, 8);
    let mut subjects = alice.subjects();
    subjects.sort();
    let mut all = vec!["re: hola", "sobremesa 1", "sobremesa 2", "portátil largo", "sobremesa largo"];
    all.extend(["portátil 0", "portátil 1", "portátil 2", "portátil 3"]);
    all.sort_unstable();
    assert_eq!(subjects, all);
}

/// The news of a session begin where the last one read: what was listed to it is not listed again to the next.
#[tokio::test]
async fn boxes_listed_to_a_session_that_wrote_nothing_are_still_passed_over_by_the_next_one() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    let other = bob.another(&w);
    for i in 0..4 {
        bob.send(book, alice, &format!("portátil {i}"), "corto").await;
    }
    // The other one is open and reads, but sends nothing. Hours later it is opened again.
    other.hears_the_news().await;
    other.turn(book).await;
    other.close();
    w.pass(5 * HOUR);
    let other = other.reopen(&w);
    other.turn(book).await;
    let (from, before) = (w.mark(), boxes.counts().0);
    other.send(book, alice, "sobremesa", "corto").await;
    assert_eq!((boxes.counts().0 - before, w.tried(from)), (1, 1), "the box tried was free: no 409");
    assert_eq!(w.asked(from), Vec::<[u8; 32]>::new());
    alice.hears_the_news().await;
    assert_eq!(alice.turn(book).await, 5);
}

#[tokio::test]
async fn without_the_news_an_installation_behind_another_still_finds_where_to_write() {
    // A server that never had them: the boxes are found taken, and the next free one is looked for.
    let w = world(false).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.introduce().await;
    let other = bob.another(&w);
    for i in 0..4 {
        bob.send(book, alice, &format!("portátil {i}"), "corto").await;
    }
    let (from, before) = (w.mark(), boxes.counts().0);
    other.send(book, alice, "sobremesa", &LONG.repeat(600)).await;
    assert_eq!((boxes.counts().0 - before, w.tried(from)), (3, 3 + 2), "two found taken, as ever");
    assert_eq!(alice.turn(book).await, 5);

    // One that has them, and they cannot be had: what they said before is not used either.
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    let other = bob.another(&w);
    other.hears_the_news().await;
    other.loses_the_news(&w).await;
    let (from, before) = (w.mark(), boxes.counts().0);
    other.send(book, alice, "sobremesa", "corto").await;
    assert_eq!((boxes.counts().0 - before, w.tried(from)), (1, 1 + 1), "one found taken");
    w.boxes.desk.lock().unwrap().down = false;
    alice.hears_the_news().await;
    assert_eq!(alice.turn(book).await, 1);
}

#[tokio::test]
async fn a_long_mail_that_meets_a_listed_box_starts_again_after_it_and_its_boxes_are_together() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    let other = bob.another(&w);
    other.hears_the_news().await;
    other.send(book, alice, "sobremesa", "corto").await;
    // Bob's laptop writes where the second box of the desktop's next mail would go.
    let mut place = other.next_place(alice).await;
    let ids: Vec<[u8; 32]> = (0..6)
        .map(|_| {
            let id = place.cap.box_id();
            place.cap.advance();
            id
        })
        .collect();
    let mut second = other.next_place(alice).await;
    second.cap.advance();
    bob.channels.keep_place(bob.me.addr_key, alice.me.addr_key, &second).await.unwrap();
    bob.send(book, alice, "portátil", "en medio").await;
    other.hears_the_news().await;

    let from = w.mark();
    other.send(book, alice, "largo", &LONG.repeat(600)).await;
    assert_eq!(w.tried(from), 1 + 3, "its first box, and the whole of it after the one listed");
    let written = |id: &[u8; 32]| boxes.boxes.lock().unwrap().contains_key(id);
    assert_eq!(ids.iter().map(written).collect::<Vec<_>>(), [true, true, true, true, true, false]);
    alice.hears_the_news().await;
    assert_eq!(alice.turn(book).await, 3);
    assert_eq!(alice.subjects(), ["re: hola", "sobremesa", "portátil", "largo"]);
    let list = alice.store.list_messages(&MessageFilter::default()).unwrap();
    let long = list.iter().find(|m| m.parsed.subject.as_deref() == Some("largo")).unwrap();
    let raw = alice.store.get_message(long.id).unwrap().unwrap().raw;
    let text = crate::mail::parser::parse(&raw).unwrap().text.unwrap();
    assert_eq!(text.trim_end(), LONG.repeat(600).trim_end(), "whole");
}

/// With a server that lists a box it refused and then has no news: nothing else is signed for that box.
#[tokio::test]
async fn a_box_passed_because_it_was_listed_is_never_written_again() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    bob.hears_the_news().await;
    boxes.refusing.lock().unwrap().0 = 1;
    bob.try_send(book, alice, "uno", "primero").await;
    let refused = boxes.refusing.lock().unwrap().1[0].0;
    {
        let mut desk = boxes.desk.lock().unwrap();
        let now = desk.now();
        desk.listed.push((now, refused));
    }
    bob.hears_the_news().await;
    // Passed over, and the box after it refused too: no write has succeeded since.
    boxes.refusing.lock().unwrap().0 = 1;
    bob.outbox.ask_again();
    bob.try_send(book, alice, "dos", "segundo").await;
    assert_eq!(boxes.refusing.lock().unwrap().1.len(), 2);
    assert_ne!(boxes.refusing.lock().unwrap().1[1].0, refused);
    bob.loses_the_news(&w).await;
    bob.outbox.ask_again();
    bob.try_send(book, alice, "tres", "tercero").await;
    assert!(!boxes.boxes.lock().unwrap().contains_key(&refused), "the box passed over got nothing more");
    // The one after it got what it was sent the first time.
    let (id, sent) = boxes.refusing.lock().unwrap().1[1].clone();
    let stored = boxes.boxes.lock().unwrap()[&id].clone().unwrap();
    assert_eq!(stored[128..], sent[128..]);
}

// ---------- The real server ----------

/// A conversation against the real Mailbox API with boxes and rounds of 10 seconds, the shortest it takes
/// (`apps/server/test/serve-mailbox-api.ts`), each profile with its cover traffic as in the app: with the news of the
/// boxes, and against a server older than them (`NIGHTMAIL_TEST_BOX_NEWS=off`). `files`: with the app's rounds the
/// server's own, so that each box is read from the file of its round; otherwise the app's are shorter, and it reads by
/// the list and the groups.
async fn a_conversation_through_the_real_server_with_rounds(news: bool, files: bool) {
    use std::io::BufRead;

    let (a, b) = (TestBox::new(0xa1), TestBox::new(0xb0));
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
        .arg(serde_json::json!([listed(&a), listed(&b)]).to_string())
        .env("NIGHTMAIL_BOXES", "on")
        .env("NIGHTMAIL_ROUNDS", "on")
        .env("NIGHTMAIL_ROUND_S", "10")
        .env("NIGHTMAIL_TEST_BOX_NEWS", if news { "on" } else { "off" })
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node");
    let stdout = child.stdout.take().unwrap();
    let _child = Child(child);
    let line = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::BufReader::new(stdout).read_line(&mut line).map(|_| line)
    })
    .await
    .unwrap()
    .unwrap();
    let base = BaseUrl::parse(line.trim()).expect("the server's base URL");
    crate::mail::fake_mailbox::hand_in_keys(&base, &[&a, &b]).await;

    let book = Book(vec![entry(&a, ALICE), entry(&b, BOB)]);
    // The app's rounds follow the server's within its bounds: at most a second without the files, so as not to wait for
    // each.
    let longest = Duration::from_secs(if files { 10 } else { 1 });
    let quick = CoverConfig { round_bounds: (Duration::from_millis(500), longest), ..QUICK };
    let with_cover = |me: TestBox, address: &'static str| {
        let (cover, stop) = running_with(&base, quick);
        let mut peer = peer_with(&base, me, address, CONFIG, true, Some(cover.clone()));
        peer.cover = Some((cover, stop));
        peer
    };
    let (alice, bob) = (with_cover(clone_box(&a), ALICE), with_cover(clone_box(&b), BOB));
    // Everything waits for the server's round: asked again until it is there, a few rounds at most.
    async fn until(wanted: usize, peer: &Peer, book: &Book, public: bool) {
        let mut got = 0;
        for _ in 0..40 {
            got += if public { peer.fetch(book).await } else { peer.turn(book).await };
            if got >= wanted {
                break;
            }
            if public {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        assert_eq!(got, wanted);
    }

    alice.send(&book, &bob, "hola", "primera").await;
    until(1, &bob, &book, true).await;
    assert_eq!(bob.its_cover().round(), longest, "the round the server tells (10 s), within the bounds");
    bob.send(&book, &alice, "re: hola", "respuesta").await;
    until(1, &alice, &book, false).await;
    alice.send(&book, &bob, "sigue", "por el canal").await;
    alice.send(&book, &bob, "largo", &"párrafo largo. ".repeat(600)).await;
    until(2, &bob, &book, false).await;
    assert_eq!(bob.subjects(), ["hola", "sigue", "largo"]);
    assert_eq!((alice.fetch(&book).await, bob.fetch(&book).await), (0, 0), "nothing more in the public mailboxes");

    for peer in [&alice, &bob] {
        let (cover, counts) = (peer.its_cover(), peer.its_cover().counts());
        assert_eq!(cover.with_news(), news);
        assert_eq!(counts.decoy_reads > 0, !news, "decoys only without the news: {counts:?}");
        assert_eq!(counts.group_reads > 0, news && !files, "with the list alone the boxes come by their groups: {counts:?}");
        assert_eq!(counts.kept_reads > 0, files, "with the files, from them: {counts:?}");
        if files {
            // By their ids, only the past weeks of the conversation just learned, once each: none of what came.
            let weeks = CONFIG.look_back.as_secs().div_ceil(7 * 24 * 3600);
            assert!(counts.real_reads <= weeks, "nothing is asked that says something came: {counts:?}");
        }
        assert_eq!(peer.marks().is_empty(), !news);
        assert_eq!(counts.fake_writes, 0, "off unless set");
    }

    // Bob restored from his words, with the list the server keeps: he finds the same boxes again.
    assert_eq!(bob.list.sync().await, Ok(0));
    bob.close();
    let restored = with_cover(clone_box(&b), BOB);
    assert_eq!(restored.list.sync().await, Ok(1));
    until(2, &restored, &book, false).await;
    assert_eq!(restored.subjects(), ["sigue", "largo"]);
    // Where Bob had already written this week, the server says so and the next mail goes after it.
    restored.send(&book, &alice, "he vuelto", "por el canal").await;
    until(1, &alice, &book, false).await;
    assert_eq!(alice.subjects(), ["re: hola", "he vuelto"]);
    // And a quiet round with the news asks for no box at all (the server saw no wait).
    if news {
        let before = alice.its_cover().counts().real_reads;
        assert_eq!(alice.turn(&book).await, 0);
        assert_eq!(alice.its_cover().counts().real_reads, before);
    }
}

/// Needs `node` 24 on the PATH (nvm) and the repo's `node_modules`. Run: `cargo test mail::channels -- --ignored`.
#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn a_conversation_goes_through_the_real_server_by_the_news_of_the_boxes() {
    a_conversation_through_the_real_server_with_rounds(true, false).await;
}

#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn a_conversation_goes_through_the_real_server_by_the_files_of_its_rounds() {
    a_conversation_through_the_real_server_with_rounds(true, true).await;
}

#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn a_conversation_goes_through_the_real_server_without_the_news() {
    a_conversation_through_the_real_server_with_rounds(false, false).await;
}

/// A measurement, by hand: what a round costs a profile with many conversations, with the news on. Alice
/// gets `NIGHTMAIL_MEASURE_CONVERSATIONS` (default 200) more conversations, nobody writing in them; each round then
/// asks no box (the news say none is there) and takes the time printed. Run:
/// `cargo test --release --lib many_conversations -- --ignored --nocapture`.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "a measurement: prints timings"]
async fn many_conversations_cost_a_round_this_much() {
    let w = world(true).await;
    w.settle().await;
    let World { book, alice, .. } = &w;
    let many: usize = std::env::var("NIGHTMAIL_MEASURE_CONVERSATIONS").ok().and_then(|n| n.parse().ok()).unwrap_or(200);
    let addr_key = alice.me.addr_key;
    let now = crate::mail::client::local_now();
    alice
        .store
        .with(move |s| {
            for i in 0..many {
                let mut peer = [0u8; 32];
                peer[..8].copy_from_slice(&(i as u64 + 1).to_be_bytes());
                peer[31] = 0x77;
                s.conversation_open(&addr_key, &peer, now)?;
            }
            Ok(())
        })
        .await
        .unwrap();
    let conversations = alice.store.with(|s| s.conversations_to_read()).await.unwrap().len();
    // The first round asks once for each week of each new conversation the news cannot answer for (they began
    // after it could be written); the next ones ask nothing.
    let from = w.mark();
    let started = std::time::Instant::now();
    alice.channels.poll(book).await;
    let first = (started.elapsed(), w.asked(from).len());
    let mut times = Vec::new();
    let (mut asked, mut waits) = (0, 0);
    for _ in 0..10 {
        let from = w.mark();
        let started = std::time::Instant::now();
        alice.channels.poll(book).await;
        times.push(started.elapsed());
        asked += w.asked(from).len();
        waits += w.waits(from);
    }
    times.sort();
    println!(
        "{conversations} conversations to read: the first round {:?} and {} boxes asked; then a round takes {:?} \
         (median of 10, slowest {:?}), boxes asked in those 10 rounds: {asked}, for boxes nobody wrote: {waits}",
        first.0, first.1, times[5], times[9]
    );
    assert_eq!(waits, 0, "nobody waits for a box the news do not have");
}
