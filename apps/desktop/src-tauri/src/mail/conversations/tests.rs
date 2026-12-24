use std::collections::HashMap;
use std::sync::Mutex;

use tempfile::TempDir;

use super::*;
use crate::mail::client::ClientConfig;
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::store::StoreScope;
use crate::transport::{Transport, TransportConfig};

const SEED: [u8; 32] = [0x11; 32];
const ME: [u8; 32] = [1; 32];

fn known(peer: u8, offer: bool) -> Conversation {
    let offer = offer.then(|| Zeroizing::new(WriteCap::from_seed(&[peer; 32]).offer().to_vec()));
    Conversation { addr_key: ME, peer_key: [peer; 32], peer_offer: offer }
}

#[test]
fn a_sealed_list_opens_as_it_was_and_is_always_as_long() {
    let keys = Keys::new(&SEED, 7);
    let many: Vec<Conversation> = (0..3).map(|i| known(i + 1, i != 1)).collect();
    let record = keys.seal(7, &many).unwrap();
    assert_eq!((record.len(), keys.seal(1, &[]).unwrap().len()), (RECORD_LENGTH, RECORD_LENGTH));
    assert_eq!(keys.open(&record), Ok((7, many.clone())));
    assert_ne!(keys.seal(7, &many).unwrap()[NONCE_START..], record[NONCE_START..], "never the same bytes twice");
    // Another profile's, or changed anywhere.
    assert!(Keys::new(&[0x12; 32], 7).open(&record).is_err());
    // Another period's: another name, and other keys.
    let next = Keys::new(&SEED, 8);
    assert_ne!(next.id(), keys.id());
    assert!(next.open(&record).is_err());
    assert_eq!(Keys::new(&SEED, 7).id(), keys.id());
    for at in [0, 20, NONCE_START, CIPHERTEXT_START + 5, RECORD_LENGTH - 1] {
        let mut changed = record.clone();
        changed[at] ^= 1;
        assert!(keys.open(&changed).is_err(), "byte {at}");
    }
    // More than fit: the first ones, which are the last used.
    let crowd: Vec<Conversation> = (0..MAX_ENTRIES + 5)
        .map(|i| {
            let mut c = known(1, false);
            c.peer_key[..8].copy_from_slice(&(i as u64).to_be_bytes());
            c
        })
        .collect();
    let (_, kept) = keys.open(&keys.seal(1, &crowd).unwrap()).unwrap();
    assert_eq!(kept, crowd[..MAX_ENTRIES]);
}

/// The server's lists, with its rule: only the next revision replaces one.
type Lists = Arc<Mutex<HashMap<String, Vec<u8>>>>;

async fn server(lists: Lists) -> TestServer {
    TestServer::start(move |request: &Request| {
        if request.target == "/v1/boxes/pow" {
            return Reply::new(200).body(r#"{"pow":null}"#);
        }
        if request.target == "/v1/time" {
            return Reply::new(200).body(format!("{{\"time\":{}}}", crate::mail::client::local_now()));
        }
        let mut lists = lists.lock().unwrap();
        let id = request.target.strip_prefix("/v1/lists/").unwrap();
        let revision = |record: &[u8]| u64::from_be_bytes(record[..8].try_into().unwrap());
        match request.method.as_str() {
            "GET" => lists.get(id).map_or(Reply::new(404), |record| Reply::new(200).body(record.clone())),
            _ if revision(&request.body) == lists.get(id).map_or(0, |r| revision(r)) + 1 => {
                lists.insert(id.into(), request.body.clone());
                Reply::new(200).body(r#"{"status":"stored"}"#)
            }
            _ => Reply::new(409).body(r#"{"error":"list_changed"}"#),
        }
    })
    .await
}

fn installation(server: &TestServer) -> (TempDir, ConversationList) {
    let dir = TempDir::new().unwrap();
    let list = opened(&dir, server);
    (dir, list)
}

/// The installation kept in `dir`, opened (again): what it hears of the server's time, it hears anew.
fn opened(dir: &TempDir, server: &TestServer) -> ConversationList {
    let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
    let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap());
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let client = MailboxClient::new(transport, server.base.clone(), ClientConfig::default());
    ConversationList::new(store, client, &SEED, ListConfig::default())
}

/// The correspondents an installation knows, with whether it holds their offer.
fn knows(list: &ConversationList) -> Vec<(u8, bool)> {
    let mut all: Vec<_> =
        list.store.conversations().unwrap().iter().map(|c| (c.peer_key[0], c.peer_offer.is_some())).collect();
    all.sort_unstable();
    all
}

fn begins(list: &ConversationList, peer: u8, offer: bool) {
    let c = known(peer, offer);
    // As one of this installation's own: not in the list yet.
    list.store.conversations_learned(&[c], LearnedFrom::Device).unwrap();
}

#[tokio::test]
async fn installations_bring_each_other_up_to_date_and_nothing_is_lost() {
    let lists = Lists::default();
    let server = server(lists.clone()).await;
    let ((_a, a), (_b, b)) = (installation(&server), installation(&server));
    // Nothing anywhere: asked for, and nothing written.
    assert_eq!(a.sync().await, Ok(0));
    assert!(lists.lock().unwrap().is_empty() && a.known().await && !b.known().await);

    begins(&a, 1, true);
    assert!(a.behind().await);
    assert_eq!(a.sync().await, Ok(0));
    assert!(!a.behind().await);
    // The other one takes it and adds its own, and the first learns of it.
    begins(&b, 2, false);
    assert_eq!(b.sync().await, Ok(1));
    assert_eq!(knows(&b), [(1, true), (2, false)]);
    assert_eq!(a.sync().await, Ok(1));
    // An offer that came later is filled in.
    begins(&a, 2, true);
    assert_eq!(a.sync().await, Ok(0));
    assert_eq!(b.sync().await, Ok(1));
    assert_eq!((knows(&a), knows(&b)), (vec![(1, true), (2, true)], vec![(1, true), (2, true)]));

    // Up to date, it is only read.
    let writes = || server.requests().iter().filter(|r| r.method == "POST").count();
    let before = writes();
    assert_eq!((a.sync().await, b.sync().await), (Ok(0), Ok(0)));
    assert_eq!(writes(), before);

    // Both at once: the second reads the first's and writes both's.
    begins(&a, 3, true);
    begins(&b, 4, true);
    let (one, two) = tokio::join!(a.sync(), b.sync());
    assert!(one.is_ok() && two.is_ok());
    let (_c, c) = installation(&server);
    assert_eq!(c.sync().await, Ok(4));

    // The server loses it, or goes back to an old copy: the next one to ask puts it back.
    lists.lock().unwrap().clear();
    assert_eq!(c.sync().await, Ok(0));
    let (_d, d) = installation(&server);
    assert_eq!(d.sync().await, Ok(4));
    // Not a list of ours: nothing is taken from it, and nothing written over it.
    for record in lists.lock().unwrap().values_mut() {
        record[500] ^= 1;
    }
    assert_eq!(d.sync().await, Err(ListUnavailable));
}

/// The list has one name for the whole profile, so when it is written must say nothing: an installation
/// that knows it keeps it at moments of its own, and then writes it whether or not anything changed.
#[tokio::test]
async fn the_list_is_kept_at_moments_of_its_own_and_written_whether_or_not_it_changed() {
    let lists = Lists::default();
    let server = server(lists.clone()).await;
    let (_a, a) = installation(&server);
    let writes = || server.requests().iter().filter(|r| r.method == "POST").count();
    let record = || lists.lock().unwrap().values().next().cloned();

    // No moment yet: one is drawn within the longest wait, and kept (asked again, it is the same one).
    let every = a.config().every;
    let first = a.due_in().await;
    assert!(first <= every.1);
    let again = a.due_in().await;
    assert!(first.saturating_sub(again) <= Duration::from_secs(2), "{first:?} then {again:?}");

    begins(&a, 1, true);
    assert_eq!(a.keep().await, Ok(0));
    assert_eq!(writes(), 1);
    let written = record().unwrap();
    // The next moment does not depend on what happens: it is drawn in the window, from the keeping.
    let next = a.due_in().await;
    assert!(next <= every.1 && next + Duration::from_secs(5) >= every.0, "{next:?}");
    // A conversation begins: the moment does not move.
    begins(&a, 2, true);
    assert!(a.behind().await);
    assert!(a.due_in().await + Duration::from_secs(5) >= next && a.due_in().await <= next);
    assert_eq!(writes(), 1, "and nothing is written for it");

    // At its moment it is written, changed (as here) or not (as next): the server cannot tell which.
    assert_eq!(a.keep().await, Ok(0));
    assert!(!a.behind().await);
    let changed = record().unwrap();
    assert_eq!(a.keep().await, Ok(0));
    let unchanged = record().unwrap();
    assert_eq!(writes(), 3);
    assert!(written != changed && changed != unchanged, "sealed again each time: other bytes");
    // What another installation wrote is taken in as ever.
    let (_b, b) = installation(&server);
    assert_eq!(b.sync().await, Ok(2));
    begins(&b, 3, false);
    assert_eq!(b.keep().await, Ok(0));
    assert_eq!(a.keep().await, Ok(1));
    assert_eq!(knows(&a), [(1, true), (2, true), (3, false)]);

    // A moment kept from a clock that was far ahead is drawn again.
    let far = crate::mail::client::local_now() + 400 * 24 * 3600;
    a.store.set_meta("conversations.due", far.to_string().as_bytes()).unwrap();
    assert!(a.due_in().await <= every.1);
    // One that passed with the app closed is due now.
    a.store.set_meta("conversations.due", b"1000").unwrap();
    assert_eq!(a.due_in().await, Duration::ZERO);
    // With no conversation there is nothing to keep: asked for, nothing is written.
    let (_c, c) = installation(&server);
    lists.lock().unwrap().clear();
    let before = writes();
    assert_eq!(c.keep().await, Ok(0));
    assert_eq!(writes(), before);
}

/// The list has a name per period, so no name is the profile's for ever.
#[tokio::test]
async fn the_list_has_another_name_each_period_and_a_restored_profile_finds_the_newest() {
    use crate::mail::client::{ClockBack, clock_ahead};
    let _back = ClockBack;
    let lists = Lists::default();
    let server = server(lists.clone()).await;
    let names = || lists.lock().unwrap().keys().cloned().collect::<std::collections::BTreeSet<String>>();
    let period = i64::try_from(PERIOD).unwrap();
    let (dir, a) = installation(&server);
    begins(&a, 1, true);
    assert_eq!(a.sync().await, Ok(0));
    assert_eq!(a.keep().await, Ok(0));
    let first = names();
    assert_eq!(first.len(), 1, "one name while the period lasts");
    drop(a);

    // The next period: the same installation writes what it knows under another name, and asks nothing of the old one.
    clock_ahead(period);
    let a = opened(&dir, &server);
    begins(&a, 2, true);
    let from = server.requests().len();
    assert_eq!(a.keep().await, Ok(0));
    let second = names();
    assert!(second.len() == 2 && second.is_superset(&first));
    let old = first.iter().next().unwrap();
    assert!(server.requests()[from..].iter().all(|r| !r.target.ends_with(old.as_str())), "the old name is not asked for");
    drop(a);

    // A profile restored five periods later finds the newest of them. It writes this period's at its own moment, not
    // right after it asked for the old name: the two would be put together by their times.
    clock_ahead(5 * period);
    let (_r, restored) = installation(&server);
    assert_eq!(restored.sync().await, Ok(2));
    assert_eq!(knows(&restored), [(1, true), (2, true)]);
    assert_eq!(names().len(), 2);
    assert_eq!(restored.keep().await, Ok(0));
    assert_eq!(names().len(), 3);
    // Past what the server keeps there is nothing to look for.
    clock_ahead((i64::from(LOOK_BACK) + 1) * period);
    let (_l, late) = installation(&server);
    let from = server.requests().len();
    assert_eq!(late.sync().await, Ok(0));
    let asked = server.requests()[from..].iter().filter(|r| r.target.starts_with("/v1/lists/")).count();
    assert_eq!(asked, 1 + LOOK_BACK as usize, "this period's name and the ones before it, and no more");
}
