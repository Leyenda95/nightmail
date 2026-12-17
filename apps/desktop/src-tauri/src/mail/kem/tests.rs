use std::collections::HashMap;
use std::sync::Mutex;

use tempfile::TempDir;

use super::*;
use crate::envelope::kem_public_key;
use crate::mail::client::ClientConfig;
use crate::mail::directory::KEM_GROUP_MIN;
use crate::mail::fake_mailbox::{TestBox, kem_reply};
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::store::StoreScope;
use crate::transport::{BaseUrl, Transport, TransportConfig};

const NO_PACE: ClientConfig = ClientConfig {
    busy_retries: 0,
    busy_max_wait: Duration::ZERO,
    pace: Duration::ZERO,
    pace_jitter: Duration::ZERO,
};

/// An address that begins with `head` and ends with `n`.
fn addr(head: &[u8], n: u16) -> [u8; 32] {
    let mut addr_key = [0x55; 32];
    addr_key[..head.len()].copy_from_slice(head);
    addr_key[30..].copy_from_slice(&n.to_be_bytes());
    addr_key
}

/// The key of the test address number `n` and the `encPk` the registry holds for it.
fn key_of(n: u16) -> (Vec<u8>, [u8; 32]) {
    let mut seed = [0x33; 32];
    seed[..2].copy_from_slice(&n.to_be_bytes());
    let key = kem_public_key(&seed).to_vec();
    let enc_pk = kem_key_hash(&key).unwrap();
    (key, enc_pk)
}

fn records(addresses: &[[u8; 32]]) -> Vec<([u8; 32], [u8; 32])> {
    addresses.iter().map(|a| (*a, [a[31]; 32])).collect()
}

fn group_of(addr_key: &[u8; 32], addresses: &[[u8; 32]]) -> KemGroup {
    KemGroup::of(addr_key, records(addresses).into_iter())
}

// ---------- The group asked for ----------

#[test]
fn with_fewer_than_fifty_addresses_the_group_is_all_of_them_and_has_no_prefix() {
    let me = addr(&[0xab, 0xcd], 0);
    // An empty registry (the address itself not read yet), the address alone, and 49.
    for count in [0u16, 1, 49] {
        let all: Vec<_> = (0..count).map(|n| if n == 0 { me } else { addr(&[n as u8, 0xcd], n) }).collect();
        let group = group_of(&me, &all);
        assert_eq!((group.bits, group.prefix.len(), group.members.len()), (0, 0, usize::from(count)), "{count}");
        assert_eq!(group.query(), "bits=0&prefix=", "{count}");
        assert_eq!(group.enc_pk(&me).is_some(), count > 0);
    }
}

#[test]
fn with_fifty_the_group_is_the_longest_prefix_that_still_has_fifty() {
    assert_eq!(KEM_GROUP_MIN, 50);
    let me = addr(&[0xab, 0xcd], 0);
    // Exactly 50 that share 12 bits (0xab, 0xc…) and differ in the 13th or later; 200 more elsewhere.
    let mut all = vec![me];
    all.extend((1..50).map(|n| addr(&[0xab, 0xc0 | (n as u8 & 0x0f)], n)));
    all.extend((0..200).map(|n| addr(&[0x10 + (n as u8 % 100), 0x01], 1000 + n)));
    let group = group_of(&me, &all);
    assert_eq!(group.members.len(), 50);
    assert_eq!((group.bits, group.prefix.as_slice()), (12, &[0xab, 0xc0][..]), "spare bits at 0");
    assert_eq!(group.query(), "bits=12&prefix=abc0");
    assert!(group.members.windows(2).all(|pair| pair[0].0 < pair[1].0), "in order");
    assert!(group.members.iter().all(|(a, _)| a[0] == 0xab && a[1] >> 4 == 0xc));
    // One fewer in that prefix: the group widens until it has 50 again, here to everything.
    let fewer: Vec<_> = all.iter().copied().filter(|a| *a != addr(&[0xab, 0xc1], 1)).collect();
    let wider = group_of(&me, &fewer);
    assert_eq!((wider.bits, wider.members.len()), (0, fewer.len()));
    // Asking again, or for another address of the group, asks for the same group.
    assert!(group_of(&me, &all) == group);
    let other = group_of(&addr(&[0xab, 0xc7], 7), &all);
    assert_eq!((other.bits, &other.prefix, other.members.len()), (12, &group.prefix, 50));
}

#[test]
fn with_many_addresses_the_group_never_has_fewer_than_fifty_and_no_longer_prefix_has() {
    // 5000 addresses spread by a hash, like real ones.
    use sha2::{Digest, Sha256};
    let all: Vec<[u8; 32]> = (0..5000u32).map(|n| Sha256::digest(n.to_be_bytes()).into()).collect();
    for me in all.iter().step_by(613) {
        let group = group_of(me, &all);
        assert!(group.members.len() >= 50 && group.bits > 0 && group.bits < 16, "{group:?}");
        assert!(group.enc_pk(me).is_some());
        let longer = all.iter().filter(|a| super::super::directory::shares_prefix_for_tests(me, a, group.bits + 1));
        assert!(longer.count() < 50, "the next bit leaves fewer than 50");
        let within = all.iter().filter(|a| super::super::directory::shares_prefix_for_tests(me, a, group.bits)).count();
        assert_eq!(within, group.members.len());
        assert_eq!(group.prefix.len(), usize::from(group.bits.div_ceil(8)));
    }
    // 256 bits: fifty records of the very same address cannot happen, but the search must not go past the key.
    let same = vec![all[0]; 60];
    assert_eq!(group_of(&all[0], &same).bits, 256);
}

// ---------- What an answer is worth ----------

/// A group of five addresses with their real keys: the registry side and what an honest server answers.
fn five() -> (KemGroup, AddressedKeys) {
    let addresses: Vec<_> = (0..5).map(|n| addr(&[0x01], n)).collect();
    let members = addresses.iter().zip(0..).map(|(a, n)| (*a, key_of(n).1)).collect();
    let answer = addresses.iter().zip(0..).map(|(a, n)| (*a, key_of(n).0)).collect();
    (KemGroup { bits: 0, prefix: Vec::new(), members }, answer)
}

#[test]
fn a_key_is_taken_only_if_its_hash_is_the_one_the_registry_holds() {
    let (group, answer) = five();
    let (wanted, enc_pk) = group.members[2];
    let (found, keep) = sift(answer.clone(), &group, &wanted, &enc_pk);
    assert_eq!(found, Ok(key_of(2).0));
    assert_eq!(keep, answer, "the whole group is kept");

    // The server puts another key in its place: a valid X-Wing key, but not the one the registry names.
    let mut swapped = answer.clone();
    swapped[2].1 = key_of(99).0;
    let (found, keep) = sift(swapped, &group, &wanted, &enc_pk);
    assert_eq!(found, Err(KeyError::Mismatch));
    assert!(keep.len() == 4 && keep.iter().all(|(a, _)| *a != wanted), "the wrong key is never stored");

    // It leaves the recipient's out.
    let mut omitted = answer.clone();
    omitted.remove(2);
    let (found, keep) = sift(omitted, &group, &wanted, &enc_pk);
    assert_eq!((found, keep.len()), (Err(KeyError::Missing), 4));
    assert_eq!(sift(Vec::new(), &group, &wanted, &enc_pk), (Err(KeyError::Missing), Vec::new()));

    // The right key and a wrong one for the same address, in either order: the right one is enough.
    for wrong_first in [true, false] {
        let mut both = answer.clone();
        both.insert(if wrong_first { 2 } else { 3 }, (wanted, key_of(99).0));
        let (found, keep) = sift(both, &group, &wanted, &enc_pk);
        assert_eq!((found, keep.len()), (Ok(key_of(2).0), 5));
    }

    // Another member's key swapped, and an address the registry read does not have: neither is stored, and the
    // recipient's key is still good.
    let mut noisy = answer.clone();
    noisy[0].1 = key_of(98).0;
    noisy.push((addr(&[0x02], 7), key_of(7).0));
    let (found, keep) = sift(noisy, &group, &wanted, &enc_pk);
    assert!(found.is_ok());
    assert_eq!(keep.iter().map(|(a, _)| *a).collect::<Vec<_>>(), [1, 2, 3, 4].map(|n| addr(&[0x01], n)));

    // A key of another length, or one whose X25519 half nothing can be agreed with, even under a matching hash.
    assert!(!key_checks_out(&key_of(2).0[1..], &enc_pk));
    let mut weak = key_of(2).0;
    weak[1184..].fill(0);
    let weak_hash = kem_key_hash(&weak).unwrap();
    assert!(!key_checks_out(&weak, &weak_hash));
    assert!(key_checks_out(&key_of(2).0, &enc_pk) && !key_checks_out(&key_of(2).0, &[0; 32]));
}

// ---------- Against a server ----------

/// What the fake server does with the keys.
#[derive(Default)]
struct Script {
    keys: HashMap<[u8; 32], Vec<u8>>,
    /// Answered instead, once each, to the next requests.
    next: Vec<Reply>,
}

struct Fixture {
    _dir: TempDir,
    store: Arc<LocalStore>,
    server: TestServer,
    script: Arc<Mutex<Script>>,
    client: MailboxClient,
}

fn direct() -> Arc<Transport> {
    let config = TransportConfig {
        total_timeout: Duration::from_secs(10),
        connect_timeout: Duration::from_secs(5),
        ..TransportConfig::default()
    };
    Arc::new(Transport::direct(&config).unwrap())
}

async fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
    let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap());
    let script = Arc::new(Mutex::new(Script::default()));
    let seen = script.clone();
    let server = TestServer::start(move |request: &Request| {
        let mut script = seen.lock().unwrap();
        if !script.next.is_empty() {
            return script.next.remove(0);
        }
        kem_reply(&mut script.keys, request).unwrap_or_else(|| Reply::new(404).body(r#"{"error":"not_found"}"#))
    })
    .await;
    let client = MailboxClient::new(direct(), server.base.clone(), NO_PACE);
    Fixture { _dir: dir, store, server, script, client }
}

impl Fixture {
    fn hold(&self, tb: &TestBox) {
        self.script.lock().unwrap().keys.insert(tb.addr_key, tb.kem_public());
    }

    fn answer_next(&self, reply: Reply) {
        self.script.lock().unwrap().next.push(reply);
    }

    fn targets(&self) -> Vec<String> {
        self.server.requests().iter().map(|r| format!("{} {}", r.method, r.target)).collect()
    }

    async fn key(&self, to: &Recipient) -> Result<Vec<u8>, KeyError> {
        recipient_key(&self.client, &self.store, to).await
    }
}

/// Bob and two more addresses in one group of the registry.
fn bob_and_company() -> (TestBox, TestBox, TestBox, Recipient) {
    let (bob, carol, dan) = (TestBox::new(0xb0), TestBox::new(0xc0), TestBox::new(0xd0));
    let members = vec![(bob.addr_key, bob.enc_pk()), (carol.addr_key, carol.enc_pk()), (dan.addr_key, dan.enc_pk())];
    let group = Arc::new(KemGroup { bits: 0, prefix: Vec::new(), members });
    let recipient = Recipient { group, ..bob.recipient("bob@nightmail.local") };
    (bob, carol, dan, recipient)
}

#[tokio::test]
async fn a_key_is_asked_for_with_its_group_once_and_never_again() {
    let f = fixture().await;
    let (bob, carol, dan, to) = bob_and_company();
    for tb in [&bob, &carol, &dan] {
        f.hold(tb);
    }
    assert_eq!(f.key(&to).await, Ok(bob.kem_public()));
    assert_eq!(f.targets(), ["GET /v1/kem?bits=0&prefix="], "the group, never the address");
    let request = &f.server.requests()[0];
    for header in ["authorization", "cookie", "x-nightmail-signature", "x-nightmail-address"] {
        assert!(request.header(header).is_none(), "{header}: nothing says who asks");
    }
    assert!(!request.target.contains(&hex::encode(bob.addr_key)));
    // The whole group was stored: neither Bob nor anybody else of it is asked for again, whatever the server does.
    assert_eq!(f.store.kem_key_count().unwrap(), 3);
    f.script.lock().unwrap().keys.clear();
    assert_eq!(f.key(&to).await, Ok(bob.kem_public()));
    let carol_to = Recipient { group: to.group.clone(), ..carol.recipient("carol@nightmail.local") };
    assert_eq!(f.key(&carol_to).await, Ok(carol.kem_public()));
    assert_eq!(f.server.requests().len(), 1, "no second request");
    assert_eq!(f.server.connection_count(), 1);
}

#[tokio::test]
async fn a_server_that_changes_or_omits_a_key_gets_no_mail_sealed_to_anything_else() {
    let f = fixture().await;
    let (bob, carol, dan, to) = bob_and_company();
    f.hold(&carol);
    f.hold(&dan);
    // Omitted: the address exists in the registry and the server does not hand its key out.
    assert_eq!(f.key(&to).await, Err(KeyError::Missing));
    assert_eq!(f.store.kem_key(&bob.addr_key).unwrap(), None);
    assert_eq!(f.store.kem_key_count().unwrap(), 2, "the rest of the group is kept");
    // Changed for a key of the server's own.
    let intruder = TestBox::new(0xee);
    f.script.lock().unwrap().keys.insert(bob.addr_key, intruder.kem_public());
    assert_eq!(f.key(&to).await, Err(KeyError::Mismatch));
    assert_eq!(f.store.kem_key(&bob.addr_key).unwrap(), None, "never stored");
    // Once the owner's key is there, it is found: nothing wrong was remembered.
    f.hold(&bob);
    assert_eq!(f.key(&to).await, Ok(bob.kem_public()));
    assert_eq!(f.server.requests().len(), 3);
    assert_eq!(f.server.connection_count(), 3, "each request on a connection of its own");
}

#[tokio::test]
async fn a_stored_key_that_no_longer_matches_the_registry_is_not_used() {
    let f = fixture().await;
    let (bob, _, _, to) = bob_and_company();
    // Something else under Bob's address in the store (a damaged row): it is not sealed to.
    f.store.keep_kem_keys(&[(bob.addr_key, TestBox::new(0xee).kem_public())]).unwrap();
    assert_eq!(f.key(&to).await, Err(KeyError::Missing));
    assert_eq!(f.server.requests().len(), 1, "asked for again");
}

#[tokio::test]
async fn what_is_not_an_answer_is_tried_again_later() {
    let f = fixture().await;
    let (bob, _, _, to) = bob_and_company();
    f.hold(&bob);
    let busy = Reply::new(429).header("Retry-After", "30").body(r#"{"error":"busy"}"#);
    let too_large = Reply::new(413).body(r#"{"error":"group_too_large"}"#);
    let mut cut = b"NMK1\x00\x00\x00\x01".to_vec();
    cut.extend([0u8; 100]);
    for reply in [busy, Reply::new(500), too_large, Reply::new(200).body(cut), Reply::new(200).body("{}")] {
        f.answer_next(reply);
        assert_eq!(f.key(&to).await, Err(KeyError::Later));
    }
    assert_eq!(f.store.kem_key_count().unwrap(), 0);
    // A server from before the keys: it will not have this one.
    f.answer_next(Reply::new(404).body(r#"{"error":"not_found"}"#));
    assert_eq!(f.key(&to).await, Err(KeyError::Missing));
    // No network at all.
    let nowhere = MailboxClient::new(direct(), BaseUrl::parse("http://127.0.0.1:1").unwrap(), NO_PACE);
    assert_eq!(recipient_key(&nowhere, &f.store, &to).await, Err(KeyError::Later));
    assert_eq!(f.key(&to).await, Ok(bob.kem_public()));
}

// ---------- Our own keys ----------

#[tokio::test]
async fn our_key_is_handed_in_when_the_server_does_not_have_it_and_only_then() {
    let f = fixture().await;
    let (bob, carol, _, to) = bob_and_company();
    f.hold(&carol);
    let step = |look: bool| {
        let (client, key, group) = (&f.client, bob.kem_public(), to.group.clone());
        let (addr_key, enc_pk) = (bob.addr_key, bob.enc_pk());
        async move { publish_step(client, &addr_key, &key, &enc_pk, look.then_some(&*group)).await }
    };
    // A new address: handed in without looking.
    assert_eq!(step(false).await, Published::Confirmed);
    assert_eq!(f.targets(), [format!("POST /v1/kem/{}", hex::encode(bob.addr_key))]);
    let upload = &f.server.requests()[0];
    assert_eq!(upload.body, bob.kem_public());
    for header in ["authorization", "cookie", "x-nightmail-signature"] {
        assert!(upload.header(header).is_none(), "{header}");
    }
    // Later looks ask for the group like any sender, and hand nothing in while the server has the key.
    assert_eq!(step(true).await, Published::Confirmed);
    assert_eq!(f.targets().len(), 2);
    assert_eq!(f.targets()[1], "GET /v1/kem?bits=0&prefix=");
    // The server lost it, or gives another in its place: handed in again.
    f.script.lock().unwrap().keys.insert(bob.addr_key, TestBox::new(0xee).kem_public());
    assert_eq!(step(true).await, Published::Confirmed);
    assert_eq!(f.targets().len(), 4);
    assert_eq!(f.script.lock().unwrap().keys[&bob.addr_key], bob.kem_public());
    assert_eq!(f.server.connection_count(), 4, "the look and the upload on connections of their own");
}

#[tokio::test]
async fn an_upload_the_server_cannot_take_yet_is_tried_again_and_a_refusal_is_not() {
    let f = fixture().await;
    let (bob, _, _, to) = bob_and_company();
    let step = || {
        let (client, key) = (&f.client, bob.kem_public());
        let (addr_key, enc_pk) = (bob.addr_key, bob.enc_pk());
        async move { publish_step(client, &addr_key, &key, &enc_pk, None).await }
    };
    // The server has not seen the registration yet.
    let unknown = || Reply::new(404).header("Retry-After", "15").body(r#"{"error":"unknown_address"}"#);
    f.answer_next(unknown());
    assert_eq!(step().await, Published::Soon(Duration::from_secs(15)));
    f.answer_next(Reply::new(404).header("Retry-After", "86400").body(r#"{"error":"unknown_address"}"#));
    assert_eq!(step().await, Published::Soon(Duration::from_secs(120)), "never a wait the server chooses freely");
    f.answer_next(Reply::new(404).body(r#"{"error":"unknown_address"}"#));
    assert_eq!(step().await, Published::Soon(Duration::from_secs(15)));
    for reply in [Reply::new(429).header("Retry-After", "5"), Reply::new(500), Reply::new(503)] {
        f.answer_next(reply);
        assert_eq!(step().await, Published::Later);
    }
    f.answer_next(Reply::new(409).body(r#"{"error":"key_mismatch"}"#));
    assert_eq!(step().await, Published::Refused);
    f.answer_next(Reply::new(400).body(r#"{"error":"key_unusable"}"#));
    assert_eq!(step().await, Published::Refused);
    f.answer_next(Reply::new(404).body(r#"{"error":"not_found"}"#));
    assert_eq!(step().await, Published::Refused, "a server from before the keys");
    // A look that could not be made hands nothing in.
    f.answer_next(Reply::new(500));
    let looked = publish_step(&f.client, &bob.addr_key, &bob.kem_public(), &bob.enc_pk(), Some(&to.group)).await;
    assert_eq!(looked, Published::Later);
    assert!(f.targets().last().unwrap().starts_with("GET "));
    assert_eq!(step().await, Published::Confirmed);
}
