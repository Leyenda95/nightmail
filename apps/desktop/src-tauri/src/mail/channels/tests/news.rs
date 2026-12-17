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

    // A mail of three boxes and a short one: Bob asks for those four boxes, in one round, and for nothing else.
    let before = boxes.counts().0;
    alice.send(book, bob, "largo", &"párrafo largo. ".repeat(600)).await;
    alice.send(book, bob, "corto", "y otro").await;
    assert_eq!(boxes.counts().0, before + 4);
    let busy = w.mark();
    assert_eq!(bob.turn(book).await, 2);
    assert_eq!(bob.subjects(), ["hola", "largo", "corto"]);
    let mut asked = w.asked(busy);
    asked.sort_unstable();
    asked.dedup();
    assert_eq!((asked.len(), w.waits(busy)), (4, 0), "the boxes written, once each; none that is not there");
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
        // The days since his marks were downloaded, and only boxes that are there were asked for.
        let (_, downloaded) = w.downloads(from);
        assert!(downloaded >= usize::try_from(days).unwrap() && downloaded <= usize::try_from(days).unwrap() + 2, "{days} days: {downloaded}");
        assert_eq!((w.asked(from).len(), w.waits(from)), (1 + 2, 0), "after {days} days");
        // From then on the recent tranche is enough again.
        let after = w.mark();
        assert_eq!(back.turn(book).await, 0);
        assert_eq!((w.downloads(after).1, w.asked(after).len()), (0, 0));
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
    assert_eq!((w.asked(last).len(), w.waits(last)), (1, 0));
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

#[tokio::test]
async fn while_the_news_fail_or_the_server_restarts_the_boxes_are_asked_as_before() {
    let w = world(true).await;
    let World { book, alice, bob, boxes, .. } = &w;
    w.settle().await;
    // The news cannot be downloaded (the server answers 500): Bob asks for the next box of his weeks, and gets his
    // mail all the same.
    alice.send(book, bob, "con el tablón caído", "uno").await;
    boxes.desk.lock().unwrap().down = true;
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 1);
    assert!(w.waits(from) >= 1, "as before the news");

    // The whole server is down for a round (a restart): nothing is read, nothing is marked, nothing is lost.
    alice.send(book, bob, "con el servidor caído", "dos").await;
    let marks = bob.marks();
    boxes.desk.lock().unwrap().stopped = true;
    assert_eq!(bob.turn(book).await, 0);
    assert_eq!(bob.marks(), marks);
    // It comes back with the same boxes and the same list.
    {
        let mut desk = boxes.desk.lock().unwrap();
        (desk.down, desk.stopped) = (false, false);
    }
    let mut stored = 0;
    for _ in 0..3 {
        stored += bob.turn(book).await;
    }
    assert_eq!(stored, 1);
    assert_eq!(bob.subjects(), ["hola", "con el tablón caído", "con el servidor caído"]);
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
    // server that lies): Bob asks for it, finds nothing, and goes on.
    let next = {
        let (me, peer) = (bob.me.addr_key, alice.me.addr_key);
        let period = bob.marks().last().unwrap().0;
        let kept = bob.store.conversation_reading(&me, &peer, period).unwrap().unwrap();
        ReadCap::from_bytes(&kept.read_cap).unwrap().box_id()
    };
    {
        let mut desk = boxes.desk.lock().unwrap();
        let now = desk.now();
        desk.listed.push((now, news_tag(&next)));
    }
    let from = w.mark();
    assert_eq!(bob.turn(book).await, 0);
    assert_eq!(w.asked(from), vec![next]);
    // The box is written later: its tag was already listed, and it is read.
    alice.send(book, bob, "ahora sí", "uno").await;
    assert!(boxes.boxes.lock().unwrap().contains_key(&next));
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

// ---------- The real server ----------

/// A conversation against the real Mailbox API with boxes and rounds of 10 seconds, the shortest it takes
/// (`apps/server/test/serve-mailbox-api.ts`), each profile with its cover traffic as in the app: with the news of the
/// boxes, and against a server older than them (`NIGHTMAIL_TEST_BOX_NEWS=off`).
async fn a_conversation_through_the_real_server_with_rounds(news: bool) {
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
    // The app's rounds follow the server's within its bounds: here at most a second, so as not to wait for each.
    let quick = CoverConfig { round_bounds: (Duration::from_millis(500), Duration::from_secs(1)), ..QUICK };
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
    assert_eq!(bob.its_cover().round(), Duration::from_secs(1), "the round the server tells (10 s), within the bounds");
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
    a_conversation_through_the_real_server_with_rounds(true).await;
}

#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn a_conversation_goes_through_the_real_server_without_the_news() {
    a_conversation_through_the_real_server_with_rounds(false).await;
}
