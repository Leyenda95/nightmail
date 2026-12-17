//! Looking addresses up through the orchestrator, against the doubles in `fakes.rs` (fake hashes: an alias's text is
//! `nube.verde.` plus the first 12 hex characters of its `addrKey`).

use std::sync::atomic::Ordering;
use std::time::Duration;

use ed25519_dalek::SigningKey;
use x25519_dalek::{PublicKey, StaticSecret};

use super::super::fakes::*;
use crate::envelope::{kem_public_key, open_envelope, seal_envelope};
use crate::crypto::test_vectors::{array, bytes, items, load, text};
use crate::mail::directory::{DirectoryError, Recipient, SenderRecord, sender_resolver};
use crate::mail::e2e::{MailOpenError, Party, ReceivedMail, declared_sender, open_mail, open_mail_envelope};
use crate::orchestrator::Progress;
use crate::orchestrator::addresses::alias_form;
use crate::protocol::{AddressEntry, AddressKind, HashOp, codes};

const ALIAS: &str = "nube.verde.a1a1a1a1a1a1@nightmail.local";

fn enc_pk(seed: u8) -> [u8; 32] {
    PublicKey::from(&StaticSecret::from([seed; 32])).to_bytes()
}

fn auth_pk(seed: u8) -> [u8; 32] {
    SigningKey::from_bytes(&[seed; 32]).verifying_key().to_bytes()
}

fn entry(addr_key: &str, kind: AddressKind, seed: u8) -> AddressEntry {
    AddressEntry {
        addr_key: addr_key.into(),
        enc_pk: hex::encode(enc_pk(seed)),
        auth_pk: hex::encode(auth_pk(seed)),
        kind,
        name_cipher: "00".repeat(104),
        slot_nul: hex::encode([seed; 32]),
    }
}

fn set(h: &Harness, f: impl FnOnce(&mut World)) {
    f(&mut h.world.lock().unwrap());
}

/// Seconds since the harness started; the registry's block is at its start time.
fn advance(h: &Harness, seconds: i64) {
    h.env.now.fetch_add(seconds, Ordering::SeqCst);
}

async fn mailbox_key(h: &Harness, name: &str) -> String {
    h.orch.hash(HashOp::AddrKey { name: name.into() }).await.unwrap()
}

/// A registry read now (block time = the fake clock) with the mailbox `juan` (seed 1) and the alias 0xa1 (seed 2).
async fn setup() -> Harness {
    let h = harness().await;
    let juan = mailbox_key(&h, "juan").await;
    set(&h, |w| {
        w.block_time_ms = START * 1000;
        w.addresses.push(entry(&juan, AddressKind::Mailbox, 1));
        w.addresses.push(entry(&"a1".repeat(32), AddressKind::Alias, 2));
    });
    h
}

fn walks(h: &Harness) -> usize {
    h.calls("contract.snapshot")
}

#[tokio::test]
async fn a_mailbox_and_an_alias_are_found_with_their_keys() {
    let h = setup().await;
    let juan = mailbox_key(&h, "juan").await;
    let addr_key = crate::orchestrator::bytes32(&juan).unwrap();
    // Few addresses in the registry: its group is all of them, asked for with no prefix.
    let group = h.orch.kem_group(&addr_key).await.unwrap();
    assert_eq!((group.bits, group.query().as_str()), (0, "bits=0&prefix="));
    assert_eq!((group.enc_pk(&addr_key), group.enc_pk(&[0xa1; 32])), (Some(&enc_pk(1)), Some(&enc_pk(2))));
    let expected =
        Recipient { address: "juan@nightmail.local".into(), addr_key, enc_pk: enc_pk(1), auth_pk: auth_pk(1), group };
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Ok(expected.clone()));
    assert_eq!(h.orch.resolve_recipient("  Juan@NightMail.Local\n").await, Ok(expected), "case and spaces");
    let alias = h.orch.resolve_recipient(&ALIAS.to_uppercase()).await.unwrap();
    assert_eq!((alias.address.as_str(), alias.addr_key, alias.enc_pk), (ALIAS, [0xa1; 32], enc_pk(2)));
}

#[tokio::test]
async fn addresses_that_are_not_registered_or_not_nightmail_are_refused() {
    let h = setup().await;
    for (text, error) in [
        ("juan@gmail.com", DirectoryError::ForeignDomain),
        ("juan", DirectoryError::InvalidAddress),
        ("ju an@nightmail.local", DirectoryError::InvalidAddress),
    ] {
        assert_eq!(h.orch.resolve_recipient(text).await, Err(error), "{text}");
    }
    assert_eq!((walks(&h), h.calls("contract.hashes")), (0, 1), "decided before asking the sidecar");
    for (text, error) in [
        ("nadie@nightmail.local", DirectoryError::NotFound),
        // Rejected by the sidecar's name rules.
        ("ju..an@nightmail.local", DirectoryError::InvalidAddress),
        // Reserved: nobody receives mail as `admin`.
        ("admin@nightmail.local", DirectoryError::NotFound),
        // Other words with the alias's suffix, and an alias-shaped text no alias has.
        ("otra.nube.a1a1a1a1a1a1@nightmail.local", DirectoryError::NotFound),
        ("juan.b1b1b1b1b1b1@nightmail.local", DirectoryError::NotFound),
    ] {
        assert_eq!(h.orch.resolve_recipient(text).await, Err(error), "{text}");
    }
}

#[tokio::test]
async fn an_address_with_an_unusable_key_cannot_be_written_to() {
    let h = setup().await;
    let eva = mailbox_key(&h, "eva").await;
    set(&h, |w| w.addresses.push(AddressEntry { auth_pk: "00".repeat(32), ..entry(&eva, AddressKind::Mailbox, 3) }));
    assert_eq!(h.orch.resolve_recipient("eva@nightmail.local").await, Err(DirectoryError::Unusable));
    // `encPk` is the hash of a key, not a key: nothing can be said of it until the key itself is asked for.
    let ana = mailbox_key(&h, "ana").await;
    set(&h, |w| w.addresses.push(AddressEntry { enc_pk: "00".repeat(32), ..entry(&ana, AddressKind::Mailbox, 4) }));
    advance(&h, 31);
    assert_eq!(h.orch.resolve_recipient("ana@nightmail.local").await.map(|r| r.enc_pk), Ok([0; 32]));
}

#[tokio::test]
async fn an_old_registry_is_not_used() {
    let h = setup().await;
    set(&h, |w| w.block_time_ms = (START - 121) * 1000);
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::RegistryStale));
    set(&h, |w| w.block_time_ms = (START + 61) * 1000);
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::Clock));
    set(&h, |w| w.block_time_ms = START * 1000);
    assert!(h.orch.resolve_recipient("juan@nightmail.local").await.is_ok());
    // The cached read gets old too: it is read again, and the new one is just as old.
    advance(&h, 121);
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::RegistryStale));
}

#[tokio::test]
async fn an_indexer_that_goes_back_is_stale() {
    let h = setup().await;
    set(&h, |w| w.block = 10);
    assert!(h.orch.resolve_recipient("juan@nightmail.local").await.is_ok());
    advance(&h, 31);
    set(&h, |w| {
        w.block = 0;
        w.block_time_ms = (START + 31) * 1000;
    });
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::RegistryStale));
}

#[tokio::test]
async fn an_unreachable_registry_is_unavailable() {
    let h = setup().await;
    let unavailable = || remote(codes::UPSTREAM_UNAVAILABLE, serde_json::Value::Null);
    set(&h, |w| w.script_snapshot.extend(std::iter::repeat_with(unavailable).take(10)));
    assert_eq!(h.orch.resolve_recipient(ALIAS).await, Err(DirectoryError::RegistryUnavailable));
}

#[tokio::test]
async fn the_registry_is_cached_for_a_while() {
    let h = setup().await;
    h.orch.resolve_recipient("juan@nightmail.local").await.unwrap();
    let one_read = walks(&h);
    assert!(one_read > 0);
    h.orch.resolve_recipient(ALIAS).await.unwrap();
    advance(&h, 30);
    h.orch.resolve_recipient("juan@nightmail.local").await.unwrap();
    assert_eq!(walks(&h), one_read, "within 30 s, no new read");
    advance(&h, 1);
    h.orch.resolve_recipient("juan@nightmail.local").await.unwrap();
    assert_eq!(walks(&h), 2 * one_read);
}

#[tokio::test]
async fn an_address_not_found_is_looked_up_again_in_a_newer_read() {
    let h = setup().await;
    assert_eq!(h.orch.resolve_recipient("eva@nightmail.local").await, Err(DirectoryError::NotFound));
    let eva = mailbox_key(&h, "eva").await;
    set(&h, |w| w.addresses.push(entry(&eva, AddressKind::Mailbox, 3)));
    let reads = walks(&h);
    assert_eq!(h.orch.resolve_recipient("eva@nightmail.local").await, Err(DirectoryError::NotFound));
    assert_eq!(walks(&h), reads, "a read from under 5 s ago is not repeated");
    advance(&h, 6);
    assert_eq!(h.orch.resolve_recipient("eva@nightmail.local").await.map(|r| r.enc_pk), Ok(enc_pk(3)));
}

/// How long the harness slept, in seconds.
fn slept_s(h: &Harness) -> u64 {
    h.env.slept.lock().unwrap().iter().map(Duration::as_secs).sum()
}

#[tokio::test]
async fn a_recipient_created_a_moment_ago_is_looked_up_until_the_registry_has_it() {
    let mut h = setup().await;
    let eva = mailbox_key(&h, "eva").await;
    // Shown as created to its owner, but in the registry only from the third read on (not final yet).
    set(&h, |w| w.script_appear = [vec![], vec![], vec![entry(&eva, AddressKind::Mailbox, 3)]].into());
    let found = h.orch.resolve_new_recipient("eva@nightmail.local").await;
    assert_eq!(found.map(|r| r.enc_pk), Ok(enc_pk(3)));
    assert_eq!(h.env.slept.lock().unwrap().len(), 2, "one new read after each wait");
    assert_eq!(h.progress(), [Progress::CheckingRecipient; 2], "the screen says it is checking the recipient");
}

#[tokio::test]
async fn a_recipient_still_missing_after_the_wait_is_not_found() {
    let mut h = setup().await;
    assert_eq!(h.orch.resolve_new_recipient("eva@nightmail.local").await, Err(DirectoryError::NotFound));
    let waited = slept_s(&h);
    assert!((30..=36).contains(&waited), "about half a minute, not more: {waited} s");
    assert!(!h.progress().is_empty());
}

#[tokio::test]
async fn a_recipient_found_or_that_can_never_exist_is_answered_without_waiting() {
    let mut h = setup().await;
    assert!(h.orch.resolve_new_recipient("juan@nightmail.local").await.is_ok());
    for text in [
        // Reserved: nobody receives mail as `admin`.
        "admin@nightmail.local",
        // Other words with a suffix another alias already holds.
        "otra.nube.a1a1a1a1a1a1@nightmail.local",
    ] {
        assert_eq!(h.orch.resolve_new_recipient(text).await, Err(DirectoryError::NotFound), "{text}");
    }
    assert_eq!(h.orch.resolve_new_recipient("juan@gmail.com").await, Err(DirectoryError::ForeignDomain));
    assert_eq!((slept_s(&h), h.progress()), (0, vec![]));
}

#[tokio::test]
async fn a_sender_is_resolved_only_with_its_own_address() {
    let h = setup().await;
    let juan = crate::orchestrator::bytes32(&mailbox_key(&h, "juan").await).unwrap();
    let alias = [0xa1; 32];
    let sender = |addr_key: [u8; 32], address: &'static str| {
        let orch = &h.orch;
        async move { orch.resolve_sender(&addr_key, address).await }
    };
    assert_eq!(sender(juan, "juan@nightmail.local").await, Ok(Some(auth_pk(1))));
    assert_eq!(sender(alias, ALIAS).await, Ok(Some(auth_pk(2))));
    // Registered keys with someone else's text, or a text written differently from the registered one.
    assert_eq!(sender(juan, ALIAS).await, Ok(None));
    assert_eq!(sender(alias, "juan@nightmail.local").await, Ok(None));
    assert_eq!(sender(juan, "Juan@nightmail.local").await, Ok(None));
    assert_eq!(sender(juan, " juan@nightmail.local").await, Ok(None));
    assert_eq!(sender(alias, "otra.nube.a1a1a1a1a1a1@nightmail.local").await, Ok(None));
    // Not registered, another domain, not an address.
    assert_eq!(sender([0xc1; 32], "nadie@nightmail.local").await, Ok(None));
    assert_eq!(sender(juan, "juan@gmail.com").await, Ok(None));
    assert_eq!(sender(juan, "juan").await, Ok(None));
    // A registry that cannot answer is an error, not "unverified".
    advance(&h, 121);
    assert_eq!(sender(juan, "juan@nightmail.local").await, Err(DirectoryError::RegistryStale));
}

#[tokio::test]
async fn only_a_sender_that_may_still_be_registered_as_declared_is_worth_looking_up_again() {
    let h = setup().await;
    let juan = crate::orchestrator::bytes32(&mailbox_key(&h, "juan").await).unwrap();
    let nadie = crate::orchestrator::bytes32(&mailbox_key(&h, "nadie").await).unwrap();
    // A reserved name has no addrKey to declare: any one is refused.
    let admin = [0xad; 32];
    let alias = [0xa1; 32];
    let look = |addr_key: [u8; 32], address: &'static str| {
        let orch = &h.orch;
        async move { orch.look_up_sender(&addr_key, address).await }
    };
    assert_eq!(look(juan, "juan@nightmail.local").await, Ok(SenderRecord::Key(auth_pk(1))));
    // Not registered yet, written as the registry would write it: a mailbox with its name's addrKey, or an alias text.
    assert_eq!(look(nadie, "nadie@nightmail.local").await, Ok(SenderRecord::NotYetRegistered));
    assert_eq!(look([0xc1; 32], "nube.verde.c1c1c1c1c1c1@nightmail.local").await, Ok(SenderRecord::NotYetRegistered));
    for (addr_key, address) in [
        // Existing addresses declared with another addrKey (a forger's own).
        ([0xc1; 32], "juan@nightmail.local"),
        ([0xc1; 32], ALIAS),
        (juan, ALIAS),
        (alias, "juan@nightmail.local"),
        // A mailbox name whose addrKey is not the declared one: it can never be registered as declared.
        ([0xc1; 32], "nadie@nightmail.local"),
        // Other words with an existing alias's suffix: that suffix is taken, so no such alias can ever be registered.
        ([0xc1; 32], "sol.rojo.a1a1a1a1a1a1@nightmail.local"),
        // Written differently from how the registry would write it, another domain, not an address, a reserved name.
        (nadie, "Nadie@nightmail.local"),
        (juan, "juan@gmail.com"),
        (juan, "juan"),
        (admin, "admin@nightmail.local"),
    ] {
        assert_eq!(look(addr_key, address).await, Ok(SenderRecord::Refused), "{address}");
    }
    // An unusable key is final too.
    let eva = mailbox_key(&h, "eva").await;
    set(&h, |w| w.addresses.push(AddressEntry { auth_pk: "00".repeat(32), ..entry(&eva, AddressKind::Mailbox, 3) }));
    advance(&h, 31);
    let eva = crate::orchestrator::bytes32(&eva).unwrap();
    assert_eq!(look(eva, "eva@nightmail.local").await, Ok(SenderRecord::Refused));
    // A registry that cannot answer is an error.
    advance(&h, 121);
    assert_eq!(look(nadie, "nadie@nightmail.local").await, Err(DirectoryError::RegistryStale));
}

/// The receiving flow: decrypt, read the declared sender, look it up (asynchronous), verify with that answer.
async fn open_as_the_app_does(h: &Harness, plaintext: &[u8], me: &Party<'_>) -> Result<ReceivedMail, MailOpenError> {
    let declared = declared_sender(plaintext)?;
    let answer = h.orch.look_up_sender(&declared.addr_key, &declared.address).await;
    open_mail(plaintext, me, sender_resolver(&declared.addr_key, &declared.address, answer))
}

/// `e2e-mail.json`: its directory registered (aliases by their text, mailboxes by their name's `addrKey`), the
/// sender resolved through the orchestrator verifies the example mail and none of the unverified ones; a registry
/// that cannot answer leaves the mail to be opened again later.
#[tokio::test]
async fn the_resolved_sender_verifies_the_vector_mail() {
    let vectors = load("e2e-mail.json");
    let h = harness().await;
    set(&h, |w| {
        w.block_time_ms = START * 1000;
        for (seed, e) in (1..).zip(items(&vectors["directory"])) {
            let addr_key = text(&e["addrKey"]).to_owned();
            let Some((local, "nightmail.local")) = text(&e["address"]).split_once('@') else { continue };
            let kind = if alias_form(local) {
                w.alias_texts.insert(addr_key.clone(), local.into());
                AddressKind::Alias
            } else {
                w.name_keys.insert(local.into(), addr_key.clone());
                AddressKind::Mailbox
            };
            let auth_pk = text(&e["authPublicKey"]).to_owned();
            w.addresses.push(AddressEntry { auth_pk, ..entry(&addr_key, kind, seed) });
        }
    });
    let recipient = &vectors["recipient"];
    let me = Party { addr_key: array(&recipient["addrKey"]), address: text(&recipient["address"]) };
    let enc_secret = [0x5e; 32];

    let first = &vectors["valid"][0];
    let signed = [bytes(&first["payload"]), bytes(&first["signature"])].concat();
    let envelope = seal_envelope(&me.addr_key, &kem_public_key(&enc_secret)[..], &signed).unwrap();
    let plaintext = open_envelope(&enc_secret, &me.addr_key, &envelope).unwrap();
    let declared = declared_sender(&plaintext).unwrap();
    let key = h.orch.look_up_sender(&declared.addr_key, &declared.address).await;
    assert_eq!(key, Ok(SenderRecord::Key(array(&vectors["sender"]["authPublicKey"]))));
    assert!(open_as_the_app_does(&h, &plaintext, &me).await.unwrap().sender_verified());
    let resolver = sender_resolver(&declared.addr_key, &declared.address, key);
    assert!(open_mail_envelope(&enc_secret, &envelope, &me, resolver).unwrap().sender_verified());

    let mut foreign = 0;
    for v in items(&vectors["unverified"]) {
        let plaintext = bytes(&v["plaintext"]);
        let declared = declared_sender(&plaintext).unwrap();
        if !declared.address.ends_with("@nightmail.local") {
            // Its own addrKey and alias text, in another domain: not the address a reply would go to.
            let key = h.orch.resolve_sender(&declared.addr_key, &declared.address).await;
            assert_eq!(key, Ok(None), "{}", v["name"]);
            foreign += 1;
        }
        assert!(!open_as_the_app_does(&h, &plaintext, &me).await.unwrap().sender_verified(), "{}", v["name"]);
    }
    assert!(foreign > 0, "a vector with a sender in another domain");
    for v in items(&vectors["mixedOrderKey"]) {
        let received = open_as_the_app_does(&h, &bytes(&v["plaintext"]), &me).await.unwrap();
        assert_eq!(Some(received.sender_verified()), v["senderVerified"].as_bool(), "{}", v["name"]);
    }

    // The registry cannot answer: the mail is not "unverified", it is opened again later and then verifies.
    advance(&h, 121);
    let retry = open_as_the_app_does(&h, &plaintext, &me).await;
    assert_eq!(retry.err(), Some(MailOpenError::SenderUnavailable));
    set(&h, |w| w.block_time_ms = (START + 121) * 1000);
    assert!(open_as_the_app_does(&h, &plaintext, &me).await.unwrap().sender_verified());
}

// --- The registry only grows ----------------------------------------------------------------

use crate::orchestrator::{OrchError, OrchEvent};
use crate::store::KeyAlarmKind;

/// Lets the directory's cached read age, so the next lookup reads the registry again.
fn next_read(h: &Harness) {
    advance(h, 31);
    set(h, |w| {
        w.block += 1;
        w.block_time_ms += 31_000;
    });
}

fn saw_key_alarm(h: &mut Harness) -> bool {
    std::iter::from_fn(|| h.events.try_recv().ok()).any(|e| matches!(e, OrchEvent::KeyAlarm))
}

#[tokio::test]
async fn other_keys_for_an_address_already_seen_are_refused_with_an_alarm() {
    let mut h = setup().await;
    let juan = mailbox_key(&h, "juan").await;
    assert!(h.orch.resolve_recipient("juan@nightmail.local").await.is_ok(), "first use: pinned");
    assert!(h.store.key_alarms().unwrap().is_empty());

    // The indexer now serves the attacker's keys for juan (and everything else as before).
    next_read(&h);
    set(&h, |w| w.addresses[0] = entry(&juan, AddressKind::Mailbox, 9));
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::RegistryChanged));
    assert_eq!(h.orch.resolve_recipient(ALIAS).await, Err(DirectoryError::RegistryChanged), "the whole read is out");
    assert_eq!(
        h.orch.resolve_sender(&crate::orchestrator::bytes32(&juan).unwrap(), "juan@nightmail.local").await,
        Err(DirectoryError::RegistryChanged),
        "no signature is checked against the new key: the mail waits"
    );
    assert_eq!(h.orch.check_name("otro").await, Err(OrchError::RegistryChanged), "every whole read is checked");
    let alarms = h.store.key_alarms().unwrap();
    assert_eq!(alarms.len(), 1);
    assert_eq!(alarms[0].kind, KeyAlarmKind::Changed);
    assert_eq!(alarms[0].address.as_deref(), Some("juan@nightmail.local"), "a correspondent is named");
    assert!(!alarms[0].own);
    assert!(saw_key_alarm(&mut h));

    // Only one of the two keys changed, or the kind: the same.
    for changed in [
        AddressEntry { enc_pk: hex::encode(enc_pk(9)), ..entry(&juan, AddressKind::Mailbox, 1) },
        AddressEntry { auth_pk: hex::encode(auth_pk(9)), ..entry(&juan, AddressKind::Mailbox, 1) },
        AddressEntry { slot_nul: hex::encode([7; 32]), ..entry(&juan, AddressKind::Mailbox, 1) },
        entry(&juan, AddressKind::Alias, 1),
    ] {
        next_read(&h);
        set(&h, |w| w.addresses[0] = changed);
        assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::RegistryChanged));
    }
    assert_eq!(h.store.key_alarms().unwrap().len(), 1, "the same alarm, not one per read");

    // A read that agrees again with what was first seen is used, with the first keys.
    next_read(&h);
    set(&h, |w| w.addresses[0] = entry(&juan, AddressKind::Mailbox, 1));
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await.unwrap().enc_pk, enc_pk(1));
    assert_eq!(h.store.key_alarms().unwrap().len(), 1, "the alarm stays until the user closes it");
    let ids: Vec<i64> = h.store.key_alarms().unwrap().iter().map(|a| a.id).collect();
    h.store.dismiss_key_alarms(&ids).unwrap();
    assert!(h.store.key_alarms().unwrap().is_empty());
}

#[tokio::test]
async fn an_address_that_goes_away_is_refused_with_an_alarm() {
    let mut h = setup().await;
    let juan = mailbox_key(&h, "juan").await;
    // Seen by any whole read, not only by a lookup of that address.
    assert!(h.orch.resolve_recipient(ALIAS).await.is_ok());
    next_read(&h);
    set(&h, |w| w.addresses.retain(|a| a.addr_key != juan));
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::RegistryChanged));
    assert_eq!(h.orch.resolve_recipient(ALIAS).await, Err(DirectoryError::RegistryChanged));
    let alarms = h.store.key_alarms().unwrap();
    assert_eq!((alarms.len(), alarms[0].kind, alarms[0].address.clone()), (1, KeyAlarmKind::Missing, None));
    assert!(saw_key_alarm(&mut h));
}

#[tokio::test]
async fn the_pins_outlive_the_session_and_a_read_behind_them_is_only_stale() {
    let mut h = setup().await;
    let juan = mailbox_key(&h, "juan").await;
    set(&h, |w| w.block = 10);
    assert!(h.orch.resolve_recipient("juan@nightmail.local").await.is_ok());
    // A new session: nothing in memory, the pins come from the store.
    *h.orch.pins.lock().await = None;
    *h.orch.directory.lock().await = None;

    // A read from before the pinned one may rightly miss an address: stale, never an alarm.
    next_read(&h);
    set(&h, |w| {
        w.block = 5;
        w.addresses.retain(|a| a.addr_key != juan);
    });
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::RegistryStale));
    assert_eq!(h.orch.resolve_recipient(ALIAS).await, Err(DirectoryError::RegistryStale), "nor is it used");
    assert!(h.store.key_alarms().unwrap().is_empty());
    assert!(!saw_key_alarm(&mut h));
    // But other keys are a contradiction at any height.
    next_read(&h);
    set(&h, |w| {
        w.block = 6;
        w.addresses.push(entry(&juan, AddressKind::Mailbox, 9));
    });
    assert_eq!(h.orch.resolve_recipient("juan@nightmail.local").await, Err(DirectoryError::RegistryChanged));
    // And at the pinned height or later, a missing address is one too.
    next_read(&h);
    set(&h, |w| {
        w.block = 11;
        w.addresses.retain(|a| a.addr_key != juan);
    });
    assert_eq!(h.orch.resolve_recipient(ALIAS).await, Err(DirectoryError::RegistryChanged));
    let kinds: Vec<KeyAlarmKind> = h.store.key_alarms().unwrap().iter().map(|a| a.kind).collect();
    assert!(kinds.contains(&KeyAlarmKind::Changed) && kinds.contains(&KeyAlarmKind::Missing));
}

#[tokio::test]
async fn a_registry_that_grows_raises_nothing() {
    let mut h = setup().await;
    assert!(h.orch.resolve_recipient(ALIAS).await.is_ok());
    let eva = mailbox_key(&h, "eva").await;
    next_read(&h);
    set(&h, |w| w.addresses.push(entry(&eva, AddressKind::Mailbox, 3)));
    assert_eq!(h.orch.resolve_recipient("eva@nightmail.local").await.unwrap().enc_pk, enc_pk(3));
    assert!(h.store.key_alarms().unwrap().is_empty());
    assert!(!saw_key_alarm(&mut h));
    let (pins, height) = h.store.registry_pins().unwrap();
    assert_eq!(pins.len(), 3);
    assert_eq!(pins.iter().filter(|p| p.used).count(), 2, "only the two that were looked up");
    assert_eq!(height, h.world.lock().unwrap().block);
}
