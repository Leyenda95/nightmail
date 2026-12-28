//! Conversations under the second derivations (`nightmail/channel/inbound/v2`, `nightmail/box/v2/`), whose offers
//! only ever travel inside the post-quantum envelope (`crate::envelope`) or inside a box:
//!
//! - a box whose collect tag is not its own (the key commitment, `crate::boxes`) is passed over, and what comes
//!   after it arrives;
//! - what an installation kept from before these derivations breaks nothing and loses no stored mail;
//! - **the golden rule**: an offer, and every other secret a conversation hangs on, leaves the app only inside a
//!   sealed envelope, a box, or something sealed with a key that comes from the 24 words alone. Checked twice: on
//!   every byte the server gets during a whole conversation, and on the source, where a new use of those secrets
//!   fails the test until it is listed here with what protects it;
//! - the whole conversation: first mail, answer by a box, a long mail as a parcel, two installations of one profile
//!   and a profile restored from its words. Against the fake server, and against the real one (ignored: needs node).

use super::*;
use crate::mail::devices::{DevicesConfig, ProfileSync};
use crate::store::Delivery;

/// Seed of Bob's own channel (`KeyManager::devices_seed`): the same on every installation of his.
const BOB_BOARD: [u8; 32] = [0xbd; 32];

/// The channel `me` reads from `peer`, worked out here with nothing of [`Channels::inbound`].
fn inbound_v2(seed: &[u8; 32], me: &[u8; 32], peer: &[u8; 32]) -> WriteCap {
    let mut out = Zeroizing::new([0u8; 32]);
    let info = [&b"nightmail/channel/inbound/v2"[..], me, peer].concat();
    Hkdf::<Sha256>::new(None, seed).expand(&info, out.as_mut()).unwrap();
    WriteCap::from_seed(&out)
}

#[tokio::test]
async fn the_channel_an_address_reads_comes_from_the_second_label() {
    let w = world(CONFIG, (true, true)).await;
    let World { alice, bob, .. } = &w;
    let (a, b) = (alice.me.addr_key, bob.me.addr_key);
    assert_eq!(alice.channels.inbound(&a, &b).offer(), inbound_v2(&ALICE_SEED, &a, &b).offer());
    // One for each pair and each direction, and none of them the one the label before gave.
    let mut v1 = Zeroizing::new([0u8; 32]);
    let info = [&b"nightmail/channel/inbound/v1"[..], &a, &b].concat();
    Hkdf::<Sha256>::new(None, &ALICE_SEED).expand(&info, v1.as_mut()).unwrap();
    assert_ne!(alice.channels.inbound(&a, &b).offer(), WriteCap::from_seed(&v1).offer());
    assert_ne!(alice.channels.inbound(&a, &b).offer(), alice.channels.inbound(&b, &a).offer());
    assert_ne!(alice.channels.inbound(&a, &b).offer(), bob.channels.inbound(&a, &b).offer());
}

// ---------- The key commitment, as the reader of a conversation meets it ----------

/// The next free box of the channel `from` writes to `to`, and that place moved past it: as if `from` had written it.
async fn take_place(from: &Peer, to: &Peer) -> WriteCap {
    let (me, peer) = (from.me.addr_key, to.me.addr_key);
    let Placing::At(mut place) = from.channels.place(me, peer).await.unwrap() else { panic!("a channel to write to") };
    let cap = WriteCap::from_bytes(place.cap.to_bytes().as_ref()).unwrap();
    place.cap.advance();
    from.channels.keep_place(me, peer, &place).await.unwrap();
    cap
}

#[tokio::test]
async fn a_box_not_committed_to_its_key_is_passed_over_and_what_comes_after_it_arrives() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    bob.send(book, alice, "antes", "llega").await;
    assert_eq!(alice.channels.poll(book).await, 1);

    // A writer that is not this app: a box signed with the channel's own key, encrypted with the box's own key,
    // and with another collect tag. The server has no way to tell (it checks the signature, which is right).
    let cap = take_place(bob, alice).await;
    let piece = boxes::split(b"not committed")[0].clone();
    let sealed = cap.seal_with_tag(&[7; 32], &[0x5a; 32], &piece).unwrap();
    assert!(signed_by(&sealed.id, &[&b"nightmail/box/v1"[..], &sealed.id, &sealed.record[..64], &sealed.record[128..]].concat(), &sealed.record[64..128]));
    boxes.boxes.lock().unwrap().insert(sealed.id, Some(sealed.record.clone()));
    // And, in the middle of a mail of several boxes, the same: that mail cannot end, the ones after it do.
    bob.send(book, alice, "después", "también llega").await;
    let long = "párrafo largo. ".repeat(600);
    bob.send(book, alice, "partido", &long).await;
    let broken = {
        let mut held = boxes.boxes.lock().unwrap();
        // The second box of «partido»: two places before Bob's next free one.
        let mut reader = alice.channels.inbound(&alice.me.addr_key, &bob.me.addr_key).for_period(period_of(alice.channels.now()));
        let ids: Vec<[u8; 32]> = (0..8)
            .map(|_| {
                let id = reader.read_cap().box_id();
                reader.advance();
                id
            })
            .filter(|id| held.contains_key(id))
            .collect();
        // re: hola, antes, the uncommitted one, después, and the three of partido.
        assert_eq!(ids.len(), 7);
        let mut at = WriteCap::from_bytes(cap.to_bytes().as_ref()).unwrap();
        (0..3).for_each(|_| at.advance());
        assert_eq!(at.read_cap().box_id(), ids[5]);
        let content = at.read_cap().open(held[&ids[5]].as_ref().unwrap()).unwrap().plaintext;
        let swapped = at.seal_with_tag(&[7; 32], &[0x5a; 32], &content).unwrap();
        held.insert(ids[5], Some(swapped.record));
        ids[5]
    };
    bob.send(book, alice, "al final", "y este").await;

    // One reading: nothing stalls at either box, and every mail an honest writer wrote whole is stored.
    assert_eq!(alice.channels.poll(book).await, 2);
    assert_eq!(alice.subjects(), ["re: hola", "antes", "después", "al final"]);
    assert_eq!(alice.channels.poll(book).await, 0);
    // Passed for good: the week's place is after the last box, and neither box is asked for again.
    let (me, peer) = (alice.me.addr_key, bob.me.addr_key);
    let period = period_of(alice.channels.now());
    let kept = alice.store.conversation_reading(&me, &peer, period).unwrap().unwrap();
    let next = ReadCap::from_bytes(&kept.read_cap).unwrap().box_id();
    let held = boxes.boxes.lock().unwrap();
    assert!(!held.contains_key(&next) && held.contains_key(&broken) && held.contains_key(&sealed.id));
    assert!(kept.partial.is_empty() && kept.first_box.is_none());
}

#[tokio::test]
async fn a_box_changed_on_the_way_is_asked_again_and_read_once_it_is_whole() {
    let w = world(CONFIG, (true, true)).await;
    let World { boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    let before: std::collections::HashSet<[u8; 32]> = boxes.boxes.lock().unwrap().keys().copied().collect();
    bob.send(book, alice, "tocado", "por el camino").await;
    bob.send(book, alice, "detrás", "espera").await;
    // The server (or the network) changes one byte of the collect tag of the first of the two: not what Bob signed.
    let (id, good) = {
        let mut held = boxes.boxes.lock().unwrap();
        let first = alice.channels.inbound(&alice.me.addr_key, &bob.me.addr_key).for_period(period_of(alice.channels.now()));
        let mut reader = first.read_cap();
        while before.contains(&reader.box_id()) {
            reader.advance();
        }
        let id = reader.box_id();
        let good = held[&id].clone().unwrap();
        let mut changed = good.clone();
        changed[40] ^= 1;
        held.insert(id, Some(changed));
        (id, good)
    };
    // Nothing moves, nothing is lost: neither that mail nor the one behind it is given up.
    assert_eq!(alice.channels.poll(book).await, 0);
    assert_eq!(alice.channels.poll(book).await, 0);
    assert_eq!(alice.subjects(), ["re: hola"]);
    boxes.boxes.lock().unwrap().insert(id, Some(good));
    assert_eq!(alice.channels.poll(book).await, 2);
    assert_eq!(alice.subjects(), ["re: hola", "tocado", "detrás"]);
}

// ---------- What an installation kept from before ----------

#[tokio::test]
async fn what_was_kept_under_the_labels_before_breaks_nothing_and_no_stored_mail_is_lost() {
    let w = world(CONFIG, (true, true)).await;
    let World { fake, boxes, book, alice, bob, .. } = &w;
    w.introduce().await;
    assert_eq!(alice.subjects(), ["re: hola"]);
    let (me, peer) = (alice.me.addr_key, bob.me.addr_key);
    let period = period_of(alice.channels.now());

    // As an installation that began this conversation before the labels changed: the offer it holds of Bob, the
    // place it writes at, and how far it read (half a message in hand, boxes noted) are of channels nobody reads or
    // writes any more. Any bytes that pass the store's checks stand for them: they came from other derivations.
    let stale = WriteCap::from_seed(&[0x11; 32]);
    alice.store.conversation_offered(&me, &peer, stale.offer().as_ref(), 5).unwrap();
    alice.store.conversation_wrote(&me, &peer, period, stale.for_period(period).to_bytes().as_ref()).unwrap();
    for week in [period.saturating_sub(1), period] {
        let step = Reading {
            read_cap: Zeroizing::new(WriteCap::from_seed(&[0x12; 32]).for_period(week).read_cap().to_bytes().to_vec()),
            partial: Zeroizing::new([&2000u32.to_be_bytes()[..], &[7; 900]].concat()),
            first_box: Some([3; 32]),
            run: Zeroizing::new(vec![4; 64]),
        };
        alice.store.conversation_read_step(&me, &peer, week, &step).unwrap();
    }
    // And, as the migration leaves every address that was there, hers is one nobody can write to.
    alice.store.mark_addresses_outdated().unwrap();

    // Reading goes on without error, again and again, and ends each week: nothing stalls.
    let written = boxes.counts();
    for _ in 0..3 {
        assert_eq!(alice.channels.poll(book).await, 0);
    }
    assert_eq!(alice.list.sync().await, Ok(0));
    // The mail stored before is all there, and reads back.
    assert_eq!(alice.subjects(), ["re: hola"]);
    let stored = alice.store.list_messages(&MessageFilter::default()).unwrap();
    assert!(alice.store.get_message(stored[0].id).unwrap().is_some());
    // Nothing is written to the channel of before, by a box or otherwise: such an address sends nothing at all.
    let body = Zeroizing::new("no sale".to_owned());
    let refused = alice.outbox.send(book, &me, &[BOB.into()], "desde antes", body, None).await;
    assert!(matches!(refused, Err(crate::mail::send::OutboxError::Send(crate::mail::send::SendError::SenderOutdated))));
    assert_eq!((boxes.counts(), fake.delivered_to(&bob.me)), (written, 1));
    // (A week whose place was kept from before is not read anew under these labels. It need not be: the two ends of
    // such a conversation are addresses of before, and neither sends any more.)
    assert_eq!(alice.channels.poll(book).await, 0);
    assert_eq!(alice.subjects(), ["re: hola"]);
}

// ---------- The golden rule, on the source ----------

/// Every place outside the tests where the code names an offer, a capability or a seed that conversations hang on,
/// with what keeps it from leaving the app in any other way. A file that begins to name one fails
/// [`offers_and_channel_secrets_are_named_only_where_this_list_says`]: add it here once it is clear what protects
/// what it does with it.
const SECRET_USES: &[(&str, &[&str], &str)] = &[
    ("boxes.rs", &["OFFER_LENGTH", "from_offer", "read_cap"], "makes them; sends nothing"),
    ("keys.rs", &["channels_seed", "conversations_seed", "devices_seed", "packs_seed"], "derives the seeds; sends nothing"),
    ("app/mod.rs", &["channels_seed", "conversations_seed", "devices_seed", "packs_seed"], "hands each seed to its module"),
    (
        "mail/channels.rs",
        &[".offer()", "OFFER_LENGTH", "channels_seed", "from_offer", "peer_offer", "read_cap"],
        "our offer goes in the wrapper, which `mail/send.rs` seals; the correspondent's goes to the store",
    ),
    (
        "mail/send.rs",
        &[".wrapped"],
        "the wrapper leaves by `write_boxes` (boxes of the correspondent's channel), `send_parcel` (pieces under a key \
         of one use, its ticket by boxes) or `deliver_to_mailbox` (`envelope::seal_envelope`): nowhere else",
    ),
    ("mail/channels/parcels.rs", &["peer_offer"], "reads a ticket; sets no offer"),
    (
        "mail/conversations.rs",
        &["OFFER_LENGTH", "conversations_seed", "from_offer", "peer_offer"],
        "the sealed list: ChaCha20-Poly1305 under a key from the 24 words alone, no key exchange",
    ),
    (
        "mail/devices.rs",
        &["OFFER_LENGTH", "devices_seed", "from_offer", "peer_offer", "read_cap"],
        "the profile's own channel: boxes, their channel from the 24 words alone",
    ),
    ("store/channels.rs", &["peer_offer", "read_cap", "write_cap"], "the local database (SQLCipher)"),
    ("store/receipts.rs", &["peer_offer"], "a query; local"),
    ("store/schema.rs", &["peer_offer", "read_cap", "write_cap"], "the local database's tables"),
    (
        "store/packs.rs",
        &["OFFER_LENGTH", "from_offer", "peer_offer"],
        "the backpack (`crate::pack`): ChaCha20-Poly1305 under a key from the 24 words, and from the pairing's secret \
         too when two devices pair. On the server and on a USB stick alike",
    ),
    ("mail/packs.rs", &["packs_seed"], "names and seals the backpack with it"),
    ("pack.rs", &["packs_seed"], "the backpack's key"),
];

const SECRET_NAMES: &[&str] = &[
    ".offer()",
    "OFFER_LENGTH",
    "from_offer",
    "peer_offer",
    ".wrapped",
    "read_cap",
    "write_cap",
    "channels_seed",
    "conversations_seed",
    "devices_seed",
    "packs_seed",
];

/// The `.rs` files under `dir` that are not tests, each with its text up to its own tests.
fn sources(dir: &std::path::Path, root: &std::path::Path, out: &mut Vec<(String, String)>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" {
                sources(&path, root, out);
            }
        } else if name.ends_with(".rs") && !name.ends_with("tests.rs") && !name.starts_with("e2e") && name != "fakes.rs" {
            let text = std::fs::read_to_string(&path).unwrap();
            let own = text.split("\n#[cfg(test)]\nmod tests {").next().unwrap().to_owned();
            let relative = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            out.push((relative, own));
        }
    }
}

#[test]
fn offers_and_channel_secrets_are_named_only_where_this_list_says() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = Vec::new();
    sources(&root, &root, &mut files);
    assert!(files.len() > 100, "the app's sources were found");
    let mut found: Vec<(String, Vec<&str>)> = files
        .iter()
        .filter(|(name, _)| !matches!(name.as_str(), "mail/fake_mailbox.rs" | "mail/test_server.rs"))
        .map(|(name, text)| (name.clone(), SECRET_NAMES.iter().copied().filter(|secret| text.contains(secret)).collect::<Vec<_>>()))
        .filter(|(_, names): &(String, Vec<&str>)| !names.is_empty())
        .collect();
    found.iter_mut().for_each(|(_, names)| names.sort_unstable());
    found.sort();
    let mut listed: Vec<(String, Vec<&str>)> =
        SECRET_USES.iter().map(|(name, names, _)| ((*name).to_owned(), names.to_vec())).collect();
    listed.iter_mut().for_each(|(_, names)| names.sort_unstable());
    listed.sort();
    assert_eq!(found, listed, "an offer or a channel secret is named somewhere new (or no longer): see SECRET_USES");
    assert!(SECRET_USES.iter().all(|(_, _, why)| !why.is_empty()));

    // What seals for the network, and nothing else does: one envelope (the post-quantum one), the boxes, and the
    // symmetric seals of the list, the parcels and the backpack. A new cipher or key exchange in another file is a
    // new way out, to be looked at.
    let ciphers = ["ChaCha20Poly1305::new", "XChaCha20Poly1305::new", "Aes256Gcm", "diffie_hellman", "encapsulate"];
    let mut sealing: Vec<&str> = files
        .iter()
        .filter(|(_, text)| ciphers.iter().any(|cipher| text.contains(cipher)))
        .map(|(name, _)| name.as_str())
        .collect();
    sealing.sort_unstable();
    assert_eq!(
        sealing,
        [
            "boxes.rs",                 // the boxes
            "crypto.rs",                // names of the profile's addresses in the registry (`nameCipher`), no mail
            "envelope.rs",              // the envelope: X-Wing and HPKE
            "keys.rs",                  // the seed file on this disk
            "mail/conversations.rs",    // the sealed list, key from the words
            "mail/devices/pairing.rs",  // X25519 inside the profile's own channel: it adds to the backpack's key
            "pack.rs",                  // the backpack
            "parcel.rs",                // the pieces of a long mail, key of one use that travels in a box
            "passkey/cable/noise.rs",   // the channel with the phone: it only carries the request for its passkey
        ],
        "something seals or agrees on a key somewhere new: see the golden rule in this file's header"
    );
}

// ---------- The whole conversation ----------

/// A text of `bytes` bytes whose every line is different.
fn text(bytes: usize) -> String {
    let mut text = String::with_capacity(bytes + 16);
    let mut line = 0u64;
    while text.len() < bytes {
        text.push_str(&format!("{line:015}\n"));
        line += 1;
    }
    text.truncate(bytes);
    text
}

fn a_client(base: &BaseUrl) -> MailboxClient {
    MailboxClient::new(Arc::new(Transport::direct(&TransportConfig::default()).unwrap()), base.clone(), NO_PACE)
}

/// The profile's own channel over `peer`'s store, as a session runs it.
fn board(base: &BaseUrl, peer: &Peer, seed: [u8; 32]) -> ProfileSync {
    ProfileSync::new(peer.store.clone(), a_client(base), Zeroizing::new(seed), DevicesConfig::default(), true)
}

impl Peer {
    /// Whether the mail with that subject is stored with exactly that text.
    fn holds_text(&self, subject: &str, body: &str) -> bool {
        let list = self.store.list_messages(&MessageFilter::default()).unwrap();
        let Some(found) = list.iter().find(|m| m.parsed.subject.as_deref() == Some(subject)) else { return false };
        let raw = self.store.get_message(found.id).unwrap().unwrap().raw;
        let from = raw.windows(4).position(|window| window == b"\r\n\r\n").expect("a body") + 4;
        let headers = String::from_utf8_lossy(&raw[..from]).to_ascii_lowercase();
        let stored = if headers.contains("content-transfer-encoding: base64") {
            use base64::Engine as _;
            let encoded: Vec<u8> = raw[from..].iter().copied().filter(|byte| !byte.is_ascii_whitespace()).collect();
            base64::engine::general_purpose::STANDARD.decode(encoded).unwrap()
        } else {
            raw[from..].to_vec()
        };
        String::from_utf8_lossy(&stored).replace("\r\n", "\n").trim_end() == body.trim_end()
    }

    /// The envelopes the server holds for this address's public mailbox, as it gives them.
    async fn envelopes(&self, base: &BaseUrl) -> Vec<Vec<u8>> {
        let client = a_client(base);
        let mut session = client.open_session(&self.me.addr_key, &self.me.auth_seed).await.unwrap();
        let page = client.list(&mut session, 0).await.unwrap();
        let mut envelopes = Vec::new();
        for message in &page.messages {
            envelopes.push(client.download(&mut session, message).await.unwrap());
        }
        envelopes
    }
}

const LONG: usize = 300 * 1024;

/// The whole conversation between Alice and Bob on the server at `base` (with private boxes and parcels), every
/// step with the only encryption there is. Returns Bob's second installation and the one restored from his words.
async fn whole_conversation(base: &BaseUrl, book: &Book, alice: &Peer, bob: &Peer) -> (Peer, Peer) {
    let (a, b) = (alice.me.addr_key, bob.me.addr_key);

    // 1. The first mail: to Bob's public mailbox, in the post-quantum envelope, with Alice's offer inside.
    alice.send(book, bob, "hola", "primera").await;
    let envelopes = bob.envelopes(base).await;
    let [envelope] = envelopes.as_slice() else { panic!("one envelope in Bob's mailbox") };
    assert_eq!((&envelope[..2], envelope.len()), (&[0x02, 0x01][..], 4158), "the second envelope, in its smallest size");
    assert!(open_envelope(&alice.me.kem_seed, &b, envelope).is_err(), "only its recipient opens it");
    assert!(open_envelope(&bob.me.kem_seed, &a, envelope).is_err(), "and only as the address it was sealed for");
    let opened = open_envelope(&bob.me.kem_seed, &b, envelope).unwrap();
    let (note, _) = unwrap(&opened).expect("a wrapper");
    assert_eq!(note.offer.as_deref(), Some(&*inbound_v2(&ALICE_SEED, &a, &b).offer()), "the channel of the second label");
    assert_eq!(bob.fetch(book).await, 1);

    // 2. The answer: by a box of the channel Alice offered. Nothing more to either public mailbox from here on.
    let answer = bob.send(book, alice, "re: hola", "respuesta").await;
    assert_eq!(bob.store.sent_recipients(answer).unwrap()[0].delivery, Delivery::Boxed);
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.subjects(), ["re: hola"]);

    // 3. A long mail: its pieces as a parcel, its ticket by a box.
    let long = text(LONG);
    let sent = alice.send(book, bob, "largo", &long).await;
    assert_eq!(alice.store.sent_recipients(sent).unwrap()[0].delivery, Delivery::Boxed);
    assert_eq!(bob.channels.poll(book).await, 1);
    assert!(bob.holds_text("largo", &long));

    // 4. Two installations of Bob's profile: the first tells the second of the conversation through the profile's
    // own channel (boxes too), and the second reads the same boxes and parcel, and writes where the first left off.
    let tablet = peer(base, clone_box(&bob.me), BOB, CONFIG, true);
    let (first_board, second_board) = (board(base, bob, BOB_BOARD), board(base, &tablet, BOB_BOARD));
    first_board.round().await;
    assert!(tablet.with(alice).is_none());
    second_board.round().await;
    assert_eq!(tablet.with(alice).unwrap().peer_offer, bob.with(alice).unwrap().peer_offer);
    assert_eq!(tablet.channels.poll(book).await, 1);
    assert!(tablet.holds_text("largo", &long));
    let from_tablet = tablet.send(book, alice, "desde la tableta", "el otro equipo").await;
    assert_eq!(tablet.store.sent_recipients(from_tablet).unwrap()[0].delivery, Delivery::Boxed);
    assert_eq!(alice.channels.poll(book).await, 1);

    // 5. Bob loses both; Alice goes on writing. From his words alone: the mail in his public mailbox, the list of his
    // conversations, what waits in boxes (the parcel too), and the conversation goes on by boxes.
    assert_eq!(bob.list.sync().await, Ok(0));
    alice.send(book, bob, "pendiente", "¿llega?").await;
    let restored = peer(base, clone_box(&bob.me), BOB, CONFIG, true);
    assert!(restored.with(alice).is_none());
    assert_eq!(restored.list.sync().await, Ok(1));
    assert_eq!(restored.channels.poll(book).await, 2);
    assert!(restored.holds_text("largo", &long) && restored.holds_text("pendiente", "¿llega?"));
    assert_eq!(restored.fetch(book).await, 1, "the first mail, opened with the key the words give");
    // (The parcel's mail is stored once its pieces are here, after the short one that came behind its ticket.)
    let mut subjects = restored.subjects();
    subjects.sort();
    assert_eq!(subjects, ["hola", "largo", "pendiente"]);
    let back = restored.send(book, alice, "he vuelto", "con mis palabras").await;
    assert_eq!(restored.store.sent_recipients(back).unwrap()[0].delivery, Delivery::Boxed);
    assert_eq!(alice.channels.poll(book).await, 1);
    assert_eq!(alice.subjects(), ["re: hola", "desde la tableta", "he vuelto"]);

    // Only the first mail ever went to a public mailbox, and Bob's answers told Alice that hers arrived.
    assert_eq!((alice.envelopes(base).await.len(), bob.envelopes(base).await.len()), (0, 1));
    for mail in alice.store.list_sent(&Default::default()).unwrap() {
        assert_eq!(alice.store.sent_recipients(mail.id).unwrap()[0].delivery, Delivery::Received, "{}", mail.subject);
    }
    (tablet, restored)
}

/// Whether `needle` is in `hay`, as it is or written in hex.
fn shows(hay: &[u8], needle: &[u8]) -> bool {
    let hex = hex::encode(needle);
    hay.windows(needle.len()).any(|window| window == needle) || hay.windows(hex.len()).any(|window| window == hex.as_bytes())
}

/// The golden rule, on the wire: during the whole conversation every byte the app hands the server goes by a route
/// this test knows and is what that route carries, sealed; and no offer, capability or seed shows in any of them.
#[tokio::test]
async fn in_a_whole_conversation_offers_travel_only_inside_envelopes_and_boxes() {
    let boxes = Arc::new(BoxServer::default());
    boxes.parcels.lock().unwrap().on = true;
    let front = boxes.clone();
    let seen = Arc::new(Mutex::new(Vec::<Request>::new()));
    let log = seen.clone();
    let (fake, server) = FakeMailbox::serve_behind(0, move |fake, request| {
        log.lock().unwrap().push(request.clone());
        front.answer(fake, request)
    })
    .await;
    let (alice, bob) = (TestBox::new(0xa1), TestBox::new(0xb0));
    fake.add_box(&alice);
    fake.add_box(&bob);
    let book = Book(vec![entry(&alice, ALICE), entry(&bob, BOB)]);
    let alice = peer(&server.base, alice, ALICE, CONFIG, true);
    let bob = peer(&server.base, bob, BOB, CONFIG, true);
    let (tablet, restored) = whole_conversation(&server.base, &book, &alice, &bob).await;
    assert_eq!(alice.list.sync().await, Ok(0));
    drop((tablet, restored));

    let (a, b) = (alice.me.addr_key, bob.me.addr_key);
    // What must never show: both offers (each half is a secret: the root scalar, the state), the capabilities the
    // weeks were written and read with, and the seeds everything comes from.
    let mut secrets: Vec<Vec<u8>> = vec![ALICE_SEED.to_vec(), BOB_SEED.to_vec(), BOB_BOARD.to_vec()];
    for (cap, week_of) in [(alice.channels.inbound(&a, &b), &alice), (bob.channels.inbound(&b, &a), &bob)] {
        let week = cap.for_period(period_of(week_of.channels.now()));
        for bytes in [cap.offer().to_vec(), week.to_bytes().to_vec()] {
            secrets.extend(bytes.chunks(32).map(<[u8]>::to_vec));
        }
    }
    secrets.extend([alice.me.kem_seed, alice.me.auth_seed, bob.me.kem_seed, bob.me.auth_seed].map(|seed| seed.to_vec()));
    secrets.sort();
    secrets.dedup();
    // The roots of the channels are public keys only to whoever holds the offer: they do not show either.
    assert!(secrets.len() >= 12);

    let seen = seen.lock().unwrap();
    let (mut envelopes, mut records, mut lists, mut pieces, mut bare) = (0, 0, 0, 0, 0);
    for request in seen.iter() {
        let (target, body) = (request.target.as_str(), request.body.as_slice());
        let headers: Vec<u8> = request.headers.iter().flat_map(|(name, value)| format!("{name}: {value}\n").into_bytes()).collect();
        for secret in &secrets {
            assert!(!shows(target.as_bytes(), secret) && !shows(&headers, secret), "a secret in the head of {target}");
            assert!(!shows(body, secret), "a secret in the body of {target}");
        }
        if body.is_empty() {
            bare += 1;
            continue;
        }
        let deliver = target.strip_prefix("/v1/box/").and_then(|rest| rest.strip_suffix("/deliver"));
        if let Some(addr) = deliver {
            // The envelope: the second one, sealed for the address it goes to.
            let seed = if addr == hex::encode(a) { &alice.me.kem_seed } else { &bob.me.kem_seed };
            let to: [u8; 32] = hex::decode(addr).unwrap().try_into().unwrap();
            assert_eq!(&body[..2], &[0x02, 0x01]);
            assert!(open_envelope(seed, &to, body).is_ok());
            envelopes += 1;
        } else if let Some(id) = target.strip_prefix("/v1/boxes/").filter(|rest| rest.len() == 64) {
            // A box: of the one size, signed by its id, and with nothing readable in it.
            let id: [u8; 32] = hex::decode(id).unwrap().try_into().unwrap();
            assert_eq!(body.len(), boxes::RECORD_LENGTH);
            assert!(signed_by(&id, &[&b"nightmail/box/v1"[..], &id, &body[..64], &body[128..]].concat(), &body[64..128]));
            assert!(!body.windows(e2e::MAGIC.len()).any(|window| window == e2e::MAGIC));
            records += 1;
        } else if target.starts_with("/v1/lists/") {
            assert_eq!(body.len(), crate::mail::conversations::RECORD_LENGTH);
            lists += 1;
        } else if let Some(rest) = target.strip_prefix("/v1/parcels/") {
            assert!(crate::parcel::PIECE_SIZES.contains(&body.len()), "{rest}: a piece");
            assert!(!body.windows(e2e::MAGIC.len()).any(|window| window == e2e::MAGIC));
            pieces += 1;
        } else if let Some(addr) = target.strip_prefix("/v1/kem/") {
            // A public key, of the address that names it.
            let own = if addr == hex::encode(a) { alice.me.kem_public() } else { bob.me.kem_public() };
            assert_eq!(body, own.as_slice());
        } else {
            panic!("{} {target} carries {} bytes by a route this test does not know", request.method, body.len());
        }
    }
    // One envelope (the first mail). Boxes: three answers of Bob's, the ticket, «pendiente» and what both boards
    // wrote. The list, written by Bob and by Alice. The parcel's pieces.
    assert_eq!(envelopes, 1);
    assert!(records >= 7, "{records} boxes");
    assert_eq!(lists, 2);
    assert!(pieces >= 1 && bare > 0);
    assert_eq!(fake.delivered_to(&bob.me), 1);
}

/// The same whole conversation against the real Mailbox API with private boxes and parcels
/// (`apps/server/test/serve-mailbox-api.ts`: the real routes, stores and checks, the key hash against `encPk`, the
/// envelope's header). Needs `node` 24 on the PATH (nvm) and the repo's `node_modules`. Run:
/// `cargo test --lib mail::channels::tests::v2 -- --ignored`.
#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn the_whole_conversation_goes_through_the_real_server() {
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
        .env("NIGHTMAIL_PARCELS", "on")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node");
    let stdout = child.stdout.take().unwrap();
    let child = Child(child);
    let line = tokio::task::spawn_blocking(move || {
        let mut line = String::new();
        std::io::BufReader::new(stdout).read_line(&mut line).map(|_| line)
    })
    .await
    .unwrap()
    .unwrap();
    let base = BaseUrl::parse(line.trim()).expect("the server's base URL");
    // Each address hands in its own key, as the app does when it is created: the server takes it only because its
    // hash is the `encPk` it was started with.
    crate::mail::fake_mailbox::hand_in_keys(&base, &[&a, &b]).await;

    let book = Book(vec![entry(&a, ALICE), entry(&b, BOB)]);
    let alice = peer(&base, clone_box(&a), ALICE, CONFIG, true);
    let bob = peer(&base, clone_box(&b), BOB, CONFIG, true);
    let (tablet, restored) = whole_conversation(&base, &book, &alice, &bob).await;
    // The three installations of Bob hold the same mail under the same names.
    assert!(tablet.holds_text("largo", &text(LONG)) && restored.holds_text("largo", &text(LONG)));
    drop(child);
}
