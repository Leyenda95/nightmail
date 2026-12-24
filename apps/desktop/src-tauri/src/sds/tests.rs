use super::*;

const CONFIG: SdsConfig = SdsConfig {
    pending_max: 3600,
    resend_after: 3 * DAY,
    keep_outgoing: 30 * DAY,
    keep_log: 45 * DAY,
    bloom_window: 10 * DAY,
    peer_active: 30 * DAY,
    bloom_acks: 2,
};

fn hint(index: u32) -> Hint {
    Hint { day: 20_000, index }
}

/// Publishes `content` from `from` at box `index` and has every one of `to` read it; what each delivered.
fn post(from: &mut State, to: &mut [&mut State], content: &[u8], index: u32, now: i64) -> Vec<Vec<Delivered>> {
    let message = from.create(content, now, &CONFIG);
    from.published(&message.id, hint(index), now);
    to.iter_mut().map(|state| state.receive(&message.encode(), Some(hint(index)), now, &CONFIG).unwrap()).collect()
}

#[test]
fn a_message_goes_through_its_bytes_untouched() {
    let mut a = State::new([1; 32]);
    let first = a.create(b"one", 0, &CONFIG);
    a.published(&first.id, hint(0), 0);
    let message = a.create(b"two", 10, &CONFIG);
    let bytes = message.encode();
    assert!(bytes.len() <= OVERHEAD + 3);
    let back = Message::decode(&bytes).unwrap();
    assert_eq!(back, message);
    assert_eq!(back.history, vec![(first.id, hint(0))], "the first one, with where it is");
    assert!(back.bloom.contains(&first.id));
    assert_eq!(back.lamport, 10_000, "the time in milliseconds");
    // Cut short, one byte more, another version: refused.
    assert!(Message::decode(&bytes[..bytes.len() - 1]).is_err());
    assert!(Message::decode(&[&bytes[..], &[0]].concat()).is_err());
    let mut other = bytes.to_vec();
    other[0] = 3;
    assert!(Message::decode(&other).is_err());
}

#[test]
fn a_bloom_filter_holds_what_was_put_in_and_little_else() {
    let mut bloom = Bloom::default();
    let ids: Vec<MessageId> = (0u32..500).map(|i| Sha256::digest(i.to_be_bytes())[..16].try_into().unwrap()).collect();
    for id in &ids {
        bloom.insert(id);
    }
    assert!(ids.iter().all(|id| bloom.contains(id)), "no false negatives");
    let strangers = (10_000u32..20_000)
        .filter(|i| bloom.contains(&Sha256::digest(i.to_be_bytes())[..16].try_into().unwrap()))
        .count();
    // With 500 ids in 4096 bits and 5 hashes, about 2 % false positives.
    assert!(strangers < 400, "{strangers} false positives in 10 000");
}

#[test]
fn messages_are_delivered_once_and_in_causal_order() {
    let (mut a, mut b) = (State::new([1; 32]), State::new([2; 32]));
    let first = a.create(b"first", 0, &CONFIG);
    a.published(&first.id, hint(0), 0);
    let second = a.create(b"second", 1, &CONFIG);
    a.published(&second.id, hint(1), 1);

    // The second arrives first: held back, it names the first in its history.
    assert!(b.receive(&second.encode(), Some(hint(1)), 2, &CONFIG).unwrap().is_empty());
    assert_eq!(b.missing(), vec![(first.id, hint(0))], "what is missing and where to read it");
    let delivered = b.receive(&first.encode(), Some(hint(0)), 3, &CONFIG).unwrap();
    let contents: Vec<&[u8]> = delivered.iter().map(|d| d.content.as_slice()).collect();
    assert_eq!(contents, vec![&b"first"[..], b"second"]);
    assert!(b.missing().is_empty());
    // Again (a box read twice, a message sent again): nothing.
    assert!(b.receive(&first.encode(), Some(hint(0)), 4, &CONFIG).unwrap().is_empty());
    assert!(b.receive(&second.encode(), None, 4, &CONFIG).unwrap().is_empty());
}

#[test]
fn the_clock_follows_the_time_and_never_goes_back() {
    let now = 1_800_000_000;
    let (mut a, mut b) = (State::new([1; 32]), State::new([2; 32]));
    let old: Vec<u64> = (0..50).map(|_| a.create(b"x", now, &CONFIG).lamport).collect();
    assert_eq!(old[0], 1_800_000_000_000);
    assert!(old.windows(2).all(|w| w[0] < w[1]), "several in one second still sort");
    // B never read any of them: what it says later sorts later all the same.
    assert!(b.create(b"y", now + 1, &CONFIG).lamport > old[49]);
    // Someone's clock runs ahead: whoever reads them goes on from there, with their own clock behind.
    let ahead = a.create(b"ahead", now + DAY, &CONFIG);
    b.receive(&ahead.encode(), None, now + 2, &CONFIG).unwrap();
    assert_eq!(b.next_lamport(now + 2), ahead.lamport + 1);
    assert_eq!(b.create(b"z", now + 2, &CONFIG).lamport, ahead.lamport + 1);
    // A clock before 1970 does not break it.
    assert_eq!(State::new([3; 32]).create(b"", -5, &CONFIG).lamport, 1);
}

#[test]
fn a_message_that_goes_once_is_not_sent_again_nor_named_and_the_next_sorts_after_it() {
    let now = 1_800_000_000;
    let mut a = State::new([1; 32]);
    let farewell = a.create(b"bye", now, &CONFIG);
    a.once(&farewell.id);
    assert!(a.due(now + CONFIG.resend_after, &CONFIG).is_empty() && a.unacknowledged() == 0);
    let next = a.create(b"back", now, &CONFIG);
    assert!(next.history.is_empty(), "nobody waits for it either");
    assert!(next.lamport > farewell.lamport, "in the same second too");
}

#[test]
fn a_message_whose_history_is_lost_is_delivered_after_a_while() {
    let (mut a, mut b) = (State::new([1; 32]), State::new([2; 32]));
    let lost = a.create(b"lost", 0, &CONFIG);
    a.published(&lost.id, hint(0), 0);
    let later = a.create(b"later", 1, &CONFIG);
    assert!(b.receive(&later.encode(), Some(hint(1)), 10, &CONFIG).unwrap().is_empty());
    assert!(b.release_due(10 + CONFIG.pending_max - 1, &CONFIG).is_empty());
    let delivered = b.release_due(10 + CONFIG.pending_max, &CONFIG);
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].content.as_slice(), b"later");
}

#[test]
fn what_another_participant_has_seen_is_acknowledged_and_no_longer_sent() {
    let (mut a, mut b) = (State::new([1; 32]), State::new([2; 32]));
    // A and B know each other.
    post(&mut b, &mut [&mut a], b"hello from b", 0, 0);
    post(&mut a, &mut [&mut b], b"hello from a", 1, 0);
    assert_eq!(a.unacknowledged(), 1, "B has not said it has it");
    assert!(b.owes_ack());

    // B's next message (here a sync message, without content) has A's in its history: acknowledged.
    let sync = b.create(b"", 5, &CONFIG);
    assert!(!b.owes_ack());
    a.receive(&sync.encode(), Some(hint(2)), 5, &CONFIG).unwrap();
    assert_eq!(a.unacknowledged(), 0);
    assert!(!a.owes_ack(), "a sync message is never acknowledged back");
    assert!(a.due(5 + 10 * DAY, &CONFIG).is_empty());
}

#[test]
fn a_bloom_filter_acknowledges_only_after_two_messages_say_so() {
    let (mut a, mut b) = (State::new([1; 32]), State::new([2; 32]));
    post(&mut b, &mut [&mut a], b"b", 0, 0);
    post(&mut a, &mut [&mut b], b"a", 1, 0);
    // B goes on: nine messages of its own push A's out of its history, not out of its filter.
    for i in 0..9u32 {
        let message = b.create(format!("b{i}").as_bytes(), 1, &CONFIG);
        b.published(&message.id, hint(2 + i), 1);
    }
    let first = b.create(b"x", 2, &CONFIG);
    let ours = Message::decode(&a.outgoing[0].bytes).unwrap().id;
    assert!(!first.history.iter().any(|(id, _)| id == &ours) && first.bloom.contains(&ours));
    a.receive(&first.encode(), None, 2, &CONFIG).unwrap();
    assert_eq!(a.unacknowledged(), 1, "one filter is not enough");
    let second = b.create(b"y", 3, &CONFIG);
    a.receive(&second.encode(), None, 3, &CONFIG).unwrap();
    assert_eq!(a.unacknowledged(), 0);
}

#[test]
fn what_is_not_acknowledged_is_sent_again_while_someone_lacks_it() {
    let (mut a, mut b, mut c) = (State::new([1; 32]), State::new([2; 32]), State::new([3; 32]));
    post(&mut b, &mut [&mut a, &mut c], b"b", 0, 0);
    post(&mut c, &mut [&mut a, &mut b], b"c", 1, 0);
    // A writes while C is away: only B reads it.
    post(&mut a, &mut [&mut b], b"while c was away", 2, 0);
    let sync = b.create(b"", 10, &CONFIG);
    a.receive(&sync.encode(), None, 10, &CONFIG).unwrap();
    assert_eq!(a.unacknowledged(), 1, "C has not acknowledged it");
    assert!(a.due(3 * DAY - 1, &CONFIG).is_empty(), "not before the wait");
    let due = a.due(3 * DAY, &CONFIG);
    assert_eq!(due.len(), 1);

    // Sent again in a new box: C, back after the first one expired, gets it there.
    let (id, bytes) = &due[0];
    a.published(id, hint(9), 3 * DAY);
    let delivered = c.receive(bytes, Some(hint(9)), 3 * DAY + 5, &CONFIG).unwrap();
    assert_eq!(delivered.len(), 1);
    assert_eq!(delivered[0].content.as_slice(), b"while c was away");
    assert!(a.due(4 * DAY, &CONFIG).is_empty(), "the wait starts again");
    let ack = c.create(b"", 3 * DAY + 6, &CONFIG);
    a.receive(&ack.encode(), None, 3 * DAY + 6, &CONFIG).unwrap();
    assert_eq!(a.unacknowledged(), 0);
}

#[test]
fn a_participant_gone_quiet_is_no_longer_waited_for() {
    let (mut a, mut b) = (State::new([1; 32]), State::new([2; 32]));
    post(&mut b, &mut [&mut a], b"b", 0, 0);
    post(&mut a, &mut [&mut b], b"a", 1, 0);
    assert_eq!(a.active_peers(CONFIG.peer_active - 1, &CONFIG), vec![b.me()]);
    assert!(a.active_peers(CONFIG.peer_active, &CONFIG).is_empty());
    assert!(a.due(CONFIG.peer_active, &CONFIG).is_empty(), "nobody to send it again for");
    a.prune(CONFIG.keep_outgoing, &CONFIG);
    assert_eq!(a.unacknowledged(), 0, "given up in the end");
}

#[test]
fn a_message_never_published_is_due_at_once() {
    let mut a = State::new([1; 32]);
    let message = a.create(b"not yet in a box", 0, &CONFIG);
    assert_eq!(a.due(0, &CONFIG).len(), 1);
    a.published(&message.id, hint(0), 0);
    assert!(a.due(1, &CONFIG).is_empty(), "alone, nobody to send it again for");
}

#[test]
fn a_state_survives_the_store() {
    let (mut a, mut b) = (State::new([1; 32]), State::new([2; 32]));
    post(&mut b, &mut [&mut a], b"b", 0, 0);
    post(&mut a, &mut [&mut b], b"a", 1, 0);
    let back = State::from_saved(a.saved());
    assert_eq!(back.me(), a.me());
    assert_eq!(back.unacknowledged(), 1);
    assert_eq!(back.active_peers(0, &CONFIG), vec![b.me()]);
    assert_eq!(back.history(), a.history());
}

/// Nobody writes in another participant's name, and a message's id is its content's.
#[test]
fn a_message_is_its_senders_and_nobody_elses() {
    let (mut a, mut b, mut thief) = (State::new([1; 32]), State::new([2; 32]), State::new([9; 32]));
    assert_ne!(a.me(), thief.me(), "who one is follows from one's key");
    let real = a.create(b"mine", 0, &CONFIG);
    assert_eq!(real.sender, a.me());
    let bytes = real.encode();
    // Any byte changed (the content, the clock, the id, the key, the signature): refused.
    for at in [1, 40, 60, bytes.len() - 70, bytes.len() - 1] {
        let mut changed = bytes.to_vec();
        changed[at] ^= 1;
        assert!(Message::decode(&changed).is_err(), "byte {at}");
        assert!(b.receive(&changed, None, 0, &CONFIG).is_err());
    }
    // The thief's own message with the other's key in place of its own: its signature is not that key's.
    let mut forged = thief.create(b"as if from a", 0, &CONFIG);
    forged.key = real.key;
    forged.id = forged.id_of();
    assert!(Message::decode(&forged.encode()).is_err());
    // Its own message under an id of the other's: the id is not what its content gives.
    let mut covering = thief.create(b"takes its place", 0, &CONFIG);
    covering.id = real.id;
    let signer = SigningKey::from_bytes(&[9; 32]);
    covering.signature = signer.sign(&[SIGN_DOMAIN, &covering.signed()[..]].concat()).to_bytes();
    assert!(Message::decode(&covering.encode()).is_err());
    // The ids of one participant do not follow from one another.
    let next = a.create(b"mine", 0, &CONFIG);
    assert_ne!(next.id, real.id, "the same words again, another id");
    assert_eq!(b.receive(&bytes, None, 0, &CONFIG).unwrap().len(), 1, "the real one is taken");
}

/// A clock from far in the future is not taken, and does not move this participant's.
#[test]
fn a_clock_from_far_ahead_is_dropped() {
    let (mut a, mut b) = (State::new([1; 32]), State::new([2; 32]));
    let now = 1_800_000_000;
    let far = a.create(b"far", now + 2 * DAY, &CONFIG);
    assert!(b.receive(&far.encode(), None, now, &CONFIG).unwrap().is_empty());
    assert_eq!(b.next_lamport(now), u64::try_from(now).unwrap() * 1000, "its clock is still the time");
    assert!(b.active_peers(now, &CONFIG).is_empty(), "nor is its sender heard");
    let mut huge = State::from_saved(Saved { key: Zeroizing::new([3; 32]), lamport: u64::MAX - 1, ..Saved::default() });
    let worst = huge.create(b"for ever", now, &CONFIG);
    assert_eq!(worst.lamport, u64::MAX);
    assert!(b.receive(&worst.encode(), None, now, &CONFIG).unwrap().is_empty());
    assert_eq!(b.create(b"after", now, &CONFIG).lamport, u64::try_from(now).unwrap() * 1000);
}
