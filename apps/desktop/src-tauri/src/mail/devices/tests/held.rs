//! Mail that leaves the server once every installation holds it, or a week after the first download: who
//! may delete, when, and above all when not. Bob has no private boxes, so his mail comes by Alice's public mailbox.

use super::*;
use crate::store::{MAIL, Unit};

/// Both of Alice's installations with the setting on.
async fn held_world() -> World {
    let w = world(true).await;
    for device in [&w.laptop, &w.desktop] {
        device.store.set_holding_enabled(true).unwrap();
    }
    w
}

impl Device {
    /// A round of the profile's channel, with the mail server's time heard just before.
    async fn board(&self) {
        self.devices.hear_server();
        self.devices.round().await;
    }

    fn target(&self) -> SyncTarget {
        SyncTarget { addr_key: self.me.addr_key, address: self.address.into(), keys: self.me.keys() }
    }

    /// A fetch, and then the batch of marks that waits (the deletes with them), whatever their age.
    async fn fetch_and_mark(&self, book: &Book) -> usize {
        self.devices.hear_server();
        let stored = self.fetch(book).await;
        self.sync.push_marks(&self.target(), self.sync.generation(), i64::MAX).await.unwrap();
        stored
    }

    /// The same in a new session of the app over the same store (it lists the mailbox from the start again).
    async fn fetch_again(&self, book: &Book) -> usize {
        self.devices.hear_server();
        let sync = session(&self.base, &self.store, &self.devices);
        let stored = sync.sync_one(&self.target(), book).await.unwrap().report.stored;
        sync.push_marks(&self.target(), sync.generation(), i64::MAX).await.unwrap();
        stored
    }

    fn subjects(&self) -> Vec<String> {
        self.inbox().into_iter().map(|(subject, _, _)| subject).collect()
    }

    /// The server's id of the mail with that subject.
    fn server_id(&self, subject: &str) -> String {
        let list = self.store.list_messages(&MessageFilter::default()).unwrap();
        list.into_iter().find(|m| m.parsed.subject.as_deref() == Some(subject)).unwrap().server_id
    }

    fn holds(&self, subject: &str) -> bool {
        let unit = Unit::named(MAIL, self.me.addr_key, &self.server_id(subject)).unwrap();
        self.store.holds(&unit).unwrap()
    }
}

impl World {
    /// Whether the server still has the mail the laptop stored with that subject.
    fn on_server(&self, subject: &str) -> bool {
        !self._fake.is_deleted(&self.laptop.server_id(subject))
    }

    /// Both installations know of each other.
    async fn meet(&self) {
        self.laptop.board().await;
        self.desktop.board().await;
        self.laptop.board().await;
    }
}

#[tokio::test]
async fn with_the_setting_off_nothing_is_noted_told_or_deleted() {
    let w = world(true).await;
    let World { laptop, desktop, bob, book, boxes, .. } = &w;
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    let written = boxes.held().len();
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    assert_eq!(desktop.fetch_and_mark(book).await, 1);
    laptop.board().await;
    desktop.board().await;
    assert_eq!(boxes.held().len(), written, "nothing told about it");
    assert_eq!((laptop.store.held_counts().unwrap(), desktop.store.held_counts().unwrap()), ((0, 0), (0, 0)));
    assert!(w.on_server("uno") && w._fake.delete_requests().is_empty());
    assert_eq!(laptop.devices.delete_rule().await, None);
}

#[tokio::test]
async fn the_only_installation_deletes_its_mail_from_the_server_once_stored_and_read_back() {
    let w = held_world().await;
    let World { laptop, bob, book, .. } = &w;
    bob.send(book, ALICE, "uno").await;
    // Before the profile's channel has been read nothing is known: stored and noted, not deleted.
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    assert!(laptop.holds("uno") && w.on_server("uno"));
    laptop.board().await;
    assert_eq!(laptop.devices.delete_rule().await.unwrap().everyone, Some(Vec::new()));
    laptop.fetch_and_mark(book).await;
    assert!(!w.on_server("uno"));
    assert_eq!(laptop.subjects(), ["uno"], "it stays here");
    assert_eq!(laptop.store.held_counts().unwrap(), (0, 0), "nothing kept about what is gone");
    // And nothing is told while there is nobody to tell.
    assert!(laptop.store.held_untold(10).unwrap().is_empty());
}

#[tokio::test]
async fn with_two_installations_the_last_one_to_have_it_deletes_it() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    laptop.fetch_and_mark(book).await;
    assert!(w.on_server("uno"), "the desktop has not said it has it");
    laptop.board().await;
    desktop.board().await;
    assert_eq!(desktop.store.held_counts().unwrap(), (0, 1), "known to be held by the other, not here yet");
    assert_eq!(desktop.fetch_and_mark(book).await, 1);
    assert!(!w.on_server("uno"), "the last one deletes it");
    assert_eq!((laptop.subjects(), desktop.subjects()), (vec!["uno".to_owned()], vec!["uno".to_owned()]));
}

#[tokio::test]
async fn two_installations_deleting_at_once_do_no_harm() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    bob.send(book, ALICE, "dos").await;
    assert_eq!((laptop.fetch(book).await, desktop.fetch(book).await), (2, 2));
    w.meet().await;
    desktop.board().await;
    // Both know now that the other has them, and both ask for the deletion in the same moment.
    laptop.devices.hear_server();
    desktop.devices.hear_server();
    assert_eq!((laptop.fetch(book).await, desktop.fetch(book).await), (0, 0));
    async fn push(d: &Device) -> Result<usize, MailError> {
        d.sync.push_marks(&d.target(), d.sync.generation(), i64::MAX).await
    }
    let (first, second) = tokio::join!(push(laptop), push(desktop));
    assert_eq!((first.unwrap(), second.unwrap()), (2, 2));
    assert!(!w.on_server("uno") && !w.on_server("dos"));
    for device in [laptop, desktop] {
        assert_eq!(device.subjects(), ["uno", "dos"]);
        assert_eq!(device.store.held_counts().unwrap(), (0, 0));
    }
    // What comes afterwards is not touched by the deletion repeated.
    bob.send(book, ALICE, "tres").await;
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    assert!(w.on_server("tres"));
}

#[tokio::test]
async fn an_installation_switched_off_makes_the_mail_wait_a_week_and_then_misses_it() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    laptop.store.age_held(HELD_WAIT - 3600).unwrap();
    laptop.fetch_and_mark(book).await;
    assert!(w.on_server("uno"), "not before the week is over");
    laptop.store.age_held(2 * 3600).unwrap();
    laptop.fetch_and_mark(book).await;
    assert!(!w.on_server("uno"), "a week after the first download it goes, whoever lacks it");
    // The price: the one that was off does not get it from the server any more.
    assert_eq!(desktop.fetch_and_mark(book).await, 0);
    assert!(desktop.subjects().is_empty() && laptop.subjects() == ["uno"]);
}

#[tokio::test]
async fn the_week_counts_from_the_first_download_by_any_installation() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    laptop.fetch_and_mark(book).await;
    laptop.board().await;
    desktop.board().await;
    // The desktop heard of it six days and a half ago, and downloads it only now; a third one never says anything.
    desktop.store.age_held(HELD_WAIT - 3600).unwrap();
    let ghost = device(&w._server.base, &laptop.me, ALICE, PROFILE_SEED, true);
    ghost.board().await;
    desktop.board().await;
    assert_eq!(desktop.fetch_and_mark(book).await, 1);
    assert!(w.on_server("uno"));
    desktop.store.age_held(2 * 3600).unwrap();
    desktop.fetch_and_mark(book).await;
    assert!(!w.on_server("uno"));
}

#[tokio::test]
async fn an_installation_taken_off_the_list_still_finds_the_mail_of_the_week_when_it_comes_back() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    w.meet().await;
    let (_, peers) = laptop.devices.peers().await.unwrap();
    let id = hex::decode(peers.keys().next().unwrap()).unwrap().try_into().unwrap();
    assert!(laptop.devices.forget(&id).await.unwrap());
    laptop.board().await;
    assert_eq!(laptop.devices.alone().await, Some(true), "the list says it is the only one");
    assert_eq!(laptop.devices.delete_rule().await.unwrap().everyone, None, "but it may come back");
    bob.send(book, ALICE, "uno").await;
    laptop.fetch_and_mark(book).await;
    laptop.fetch_and_mark(book).await;
    assert!(w.on_server("uno"));
    // It is used again: it finds the mail, says so, and counts once more.
    desktop.board().await;
    assert_eq!(desktop.fetch_and_mark(book).await, 1);
    desktop.board().await;
    laptop.board().await;
    assert_eq!(laptop.devices.delete_rule().await.unwrap().everyone.map(|all| all.len()), Some(1));
    laptop.fetch_and_mark(book).await;
    assert!(!w.on_server("uno"));
}

#[tokio::test]
async fn a_profile_just_restored_deletes_nothing_before_the_week_and_what_it_misses_meanwhile() {
    let w = held_world().await;
    let World { laptop, desktop: restored, bob, book, .. } = &w;
    laptop.board().await;
    bob.send(book, ALICE, "antes").await;
    // Restored with the 24 words a moment ago: it has written nothing in the profile's channel yet.
    restored.store.mark_restored(local_now() - 60).unwrap();
    assert_eq!(restored.fetch_and_mark(book).await, 1);
    restored.board().await;
    assert_eq!(restored.devices.delete_rule().await.unwrap().everyone, None, "one switched off may not have been heard");
    restored.fetch_and_mark(book).await;
    assert!(!restored.gone_from(&w, "antes"), "it does not delete what the old one may still lack");
    // The old one cannot know of it until it reads the channel: what it downloads and deletes in between, the
    // restored one never gets from the server. A loss this design does not avoid.
    bob.send(book, ALICE, "mientras").await;
    assert_eq!(laptop.fetch_and_mark(book).await, 2);
    laptop.fetch_and_mark(book).await;
    assert!(!w.on_server("mientras") && !w.on_server("antes"));
    assert_eq!(restored.fetch_and_mark(book).await, 0);
    assert_eq!(restored.subjects(), ["antes"]);
    // Once it has read the channel, it waits for the restored one.
    laptop.board().await;
    bob.send(book, ALICE, "después").await;
    laptop.fetch_and_mark(book).await;
    laptop.fetch_and_mark(book).await;
    assert!(w.on_server("después"));
    assert_eq!(restored.fetch_and_mark(book).await, 1);
}

impl Device {
    fn gone_from(&self, w: &World, subject: &str) -> bool {
        w._fake.is_deleted(&self.server_id(subject))
    }
}

#[tokio::test]
async fn cut_between_storing_and_noting_it_is_noted_by_the_next_session() {
    let w = held_world().await;
    let World { laptop, bob, book, .. } = &w;
    laptop.board().await;
    bob.send(book, ALICE, "uno").await;
    // Stored, and the app is closed before the mail is noted as held: as if the setting had been off.
    laptop.store.set_holding_enabled(false).unwrap();
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    laptop.store.set_holding_enabled(true).unwrap();
    assert!(!laptop.holds("uno") && w.on_server("uno"));
    assert_eq!(laptop.fetch_again(book).await, 0);
    assert!(!w.on_server("uno"), "noted and deleted by the session that found it stored");
    assert_eq!(laptop.subjects(), ["uno"]);
}

#[tokio::test]
async fn cut_between_noting_and_telling_the_others_are_told_later_and_nothing_goes_before() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    assert_eq!((laptop.fetch_and_mark(book).await, desktop.fetch_and_mark(book).await), (1, 1));
    // Neither has told the other: both hold it and neither deletes it.
    laptop.fetch_and_mark(book).await;
    desktop.fetch_and_mark(book).await;
    assert!(w.on_server("uno"));
    assert_eq!(laptop.store.held_untold(10).unwrap().len(), 1, "still to be told after a restart");
    laptop.board().await;
    desktop.board().await;
    desktop.fetch_and_mark(book).await;
    assert!(!w.on_server("uno"));
}

#[tokio::test]
async fn a_mail_that_does_not_read_back_as_stored_is_never_deleted_from_the_server() {
    let w = held_world().await;
    let World { laptop, bob, book, .. } = &w;
    laptop.board().await;
    bob.send(book, ALICE, "dañado").await;
    bob.send(book, ALICE, "bueno").await;
    laptop.store.set_holding_enabled(false).unwrap();
    assert_eq!(laptop.fetch_and_mark(book).await, 2);
    // The disk changed the bytes of one after they were stored.
    let (me, damaged) = (laptop.me.addr_key, laptop.server_id("dañado"));
    assert!(laptop.store.verify_message(&me, &damaged).unwrap());
    laptop.store.damage_message(&me, &damaged).unwrap();
    assert!(!laptop.store.verify_message(&me, &damaged).unwrap());
    laptop.store.set_holding_enabled(true).unwrap();
    laptop.fetch_again(book).await;
    laptop.store.age_held(30 * DAY).unwrap();
    laptop.fetch_again(book).await;
    assert!(!w._fake.is_deleted(&damaged), "the server's copy is the only good one");
    assert!(!w.on_server("bueno"));
    assert!(!laptop.holds("dañado"));
    assert!(laptop.store.held_untold(10).unwrap().is_empty(), "and nobody is told it is held");
}

#[tokio::test]
async fn with_the_setting_off_on_one_of_two_the_other_waits_the_week() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    desktop.store.set_holding_enabled(false).unwrap();
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    assert_eq!((laptop.fetch_and_mark(book).await, desktop.fetch_and_mark(book).await), (1, 1));
    w.meet().await;
    desktop.board().await;
    laptop.fetch_and_mark(book).await;
    desktop.fetch_and_mark(book).await;
    assert!(w.on_server("uno"), "the one with it off says nothing, and deletes nothing");
    assert_eq!(desktop.store.held_counts().unwrap(), (0, 0));
    laptop.store.age_held(HELD_WAIT + 60).unwrap();
    laptop.fetch_and_mark(book).await;
    assert!(!w.on_server("uno"));
    assert_eq!(desktop.subjects(), ["uno"]);
}

#[tokio::test]
async fn an_installation_without_private_boxes_is_not_seen_and_misses_what_the_other_deletes() {
    let w = held_world().await;
    let World { laptop, desktop: unseen, bob, book, .. } = &w;
    unseen.devices.set_enabled(false);
    unseen.board().await;
    laptop.board().await;
    assert_eq!(unseen.devices.delete_rule().await, None, "it never deletes anything itself");
    bob.send(book, ALICE, "uno").await;
    laptop.fetch_and_mark(book).await;
    laptop.fetch_and_mark(book).await;
    // A loss this design does not avoid: nothing tells the laptop that the other exists.
    assert!(!w.on_server("uno"));
    assert_eq!(unseen.fetch_and_mark(book).await, 0);
}

#[tokio::test]
async fn a_clock_far_from_the_servers_deletes_nothing_and_takes_nobody_for_gone() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    // The laptop's clock jumps two months ahead: the desktop looks silent for longer than it is remembered.
    laptop.devices.skew(60 * DAY);
    laptop.devices.round().await;
    assert!(laptop.devices.peers().await.unwrap().1.is_empty());
    assert_eq!(laptop.devices.delete_rule().await, None, "this clock is not the server's");
    laptop.fetch(book).await;
    laptop.sync.push_marks(&laptop.target(), laptop.sync.generation(), i64::MAX).await.unwrap();
    assert!(w.on_server("uno"));
    // Put right: the desktop is not on the list, but it still counts as one that may come back.
    laptop.devices.skew(-60 * DAY);
    laptop.board().await;
    assert_eq!(laptop.devices.delete_rule().await.unwrap().everyone, None);
    laptop.fetch_and_mark(book).await;
    assert!(w.on_server("uno"));
    // And a clock two months behind says nothing either.
    laptop.devices.skew(-60 * DAY);
    assert_eq!(laptop.devices.delete_rule().await, None);
    laptop.devices.skew(60 * DAY);
    // The desktop speaks again and gets its mail.
    desktop.board().await;
    assert_eq!(desktop.fetch_and_mark(book).await, 1);
}

#[tokio::test]
async fn an_installation_silent_for_fifty_days_still_counts_and_one_silent_for_seventy_does_not() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    // They met fifty days ago, and the desktop has said nothing since.
    laptop.devices.skew(-50 * DAY);
    desktop.devices.skew(-50 * DAY);
    w.meet().await;
    laptop.devices.skew(50 * DAY);
    desktop.devices.skew(50 * DAY);
    laptop.board().await;
    assert!(laptop.devices.peers().await.unwrap().1.is_empty(), "off the list after 45 days");
    assert_eq!(laptop.devices.delete_rule().await.unwrap().everyone, None, "but not gone: mail waits its week");
    bob.send(book, ALICE, "uno").await;
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    laptop.fetch_and_mark(book).await;
    assert!(w.on_server("uno"));
    // It comes back on day 55 and finds it.
    assert_eq!(desktop.fetch_and_mark(book).await, 1);
    // Seventy days without a word: the server itself would have dropped what waited for it.
    laptop.devices.skew(20 * DAY);
    laptop.board().await;
    assert_eq!(laptop.devices.delete_rule().await.unwrap().everyone, Some(Vec::new()));
}

#[tokio::test]
async fn while_two_devices_are_being_paired_nothing_is_deleted() {
    let w = held_world().await;
    let World { laptop, bob, book, .. } = &w;
    laptop.board().await;
    laptop.devices.pair(PairRole::Old).await.unwrap();
    assert_eq!(laptop.devices.delete_rule().await, None);
    bob.send(book, ALICE, "uno").await;
    laptop.fetch_and_mark(book).await;
    laptop.fetch_and_mark(book).await;
    assert!(w.on_server("uno"));
}

#[tokio::test]
async fn a_star_and_an_archiving_travel_between_installations_and_the_newest_wins() {
    let w = world(true).await;
    let World { laptop, desktop, bob, book, .. } = &w;
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    assert_eq!((laptop.fetch(book).await, desktop.fetch(book).await), (1, 1));
    let flags = |d: &Device| {
        let m = d.store.list_messages(&MessageFilter::default()).unwrap().remove(0);
        (m.starred, m.archived)
    };
    let star = MessageFlags { starred: Some(true), ..MessageFlags::default() };
    let archive = MessageFlags { archived: Some(true), ..MessageFlags::default() };
    laptop.flags(laptop.message_ids(), star).await;
    laptop.board().await;
    desktop.board().await;
    assert_eq!(flags(desktop), (true, false));
    desktop.flags(desktop.message_ids(), archive).await;
    desktop.flags(desktop.message_ids(), MessageFlags { starred: Some(false), ..MessageFlags::default() }).await;
    desktop.board().await;
    laptop.board().await;
    assert_eq!(flags(laptop), (false, true));
    // A mail not downloaded yet gets them when it arrives.
    bob.send(book, ALICE, "dos").await;
    laptop.fetch(book).await;
    let second = laptop.message_ids()[1];
    laptop.flags(vec![second], star).await;
    laptop.board().await;
    desktop.board().await;
    desktop.fetch(book).await;
    desktop.board().await;
    let list = desktop.store.list_messages(&MessageFilter::default()).unwrap();
    assert!(list.iter().find(|m| m.parsed.subject.as_deref() == Some("dos")).unwrap().starred);
}

// ---------- The marks that stay between the installations ----------

#[tokio::test]
async fn with_the_marks_kept_between_installations_the_server_is_told_nothing_and_the_other_one_still_learns() {
    let w = world(true).await;
    let World { laptop, desktop, bob, book, .. } = &w;
    laptop.store.set_marks_local(true).unwrap();
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    bob.send(book, ALICE, "dos").await;
    assert_eq!((laptop.fetch(book).await, desktop.fetch(book).await), (2, 2));
    // Read on the laptop, with the setting on: nothing goes to the server, whatever the age of the mark.
    laptop.flags(vec![laptop.message_ids()[0]], READ).await;
    assert_eq!(laptop.sync.push_marks(&laptop.target(), laptop.sync.generation(), i64::MAX).await.unwrap(), 0);
    assert!(w._fake.read_requests().is_empty());
    laptop.board().await;
    desktop.board().await;
    assert_eq!(desktop.inbox(), [("uno".into(), true, false), ("dos".into(), false, false)]);
    // The desktop has it off: its own marks go up as ever, and never the ones it learnt from the laptop.
    desktop.flags(vec![desktop.message_ids()[1]], READ).await;
    assert_eq!(desktop.sync.push_marks(&desktop.target(), desktop.sync.generation(), i64::MAX).await.unwrap(), 1);
    assert_eq!(w._fake.read_mark(&desktop.server_id("uno")), None);
    assert_eq!(w._fake.read_mark(&desktop.server_id("dos")), Some(true));
    desktop.board().await;
    laptop.board().await;
    assert_eq!(laptop.inbox(), [("uno".into(), true, false), ("dos".into(), true, false)]);
    // A deletion is still a deletion on the server while mail does not leave it by the rule.
    laptop.flags(vec![laptop.message_ids()[0]], DELETE).await;
    assert_eq!(laptop.sync.push_marks(&laptop.target(), laptop.sync.generation(), i64::MAX).await.unwrap(), 1);
    assert!(w._fake.is_deleted(&desktop.server_id("uno")));
}

#[tokio::test]
async fn with_both_settings_on_a_deletion_asks_the_server_nothing_and_the_mail_leaves_by_the_rule() {
    let w = held_world().await;
    let World { laptop, desktop, bob, book, .. } = &w;
    laptop.store.set_marks_local(true).unwrap();
    w.meet().await;
    bob.send(book, ALICE, "uno").await;
    assert_eq!(laptop.fetch_and_mark(book).await, 1);
    let id = laptop.server_id("uno");
    laptop.flags(laptop.message_ids(), DELETE).await;
    assert_eq!(laptop.sync.push_marks(&laptop.target(), laptop.sync.generation(), i64::MAX).await.unwrap(), 0);
    assert!(!w._fake.is_deleted(&id) && w._fake.delete_requests().is_empty(), "the server cannot tell it was deleted");
    // The desktop still gets it, learns it was deleted, and then it goes like any other.
    laptop.board().await;
    desktop.board().await;
    assert_eq!(desktop.fetch_and_mark(book).await, 1);
    desktop.board().await;
    assert_eq!(desktop.inbox(), [("uno".into(), false, true)]);
    assert!(w._fake.is_deleted(&id));
}
