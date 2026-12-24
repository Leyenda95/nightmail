//! Packs against a fake server that keeps them as the real one does (`apps/server/src/boxes/packs.ts`), and against the
//! real one (ignored: it needs node).

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI64, AtomicU32, Ordering};

use ed25519_dalek::{Signature, VerifyingKey};
use tempfile::TempDir;

use super::*;
use crate::mail::client::ClientConfig;
use crate::mail::test_server::{Reply, Request, TestServer};
use crate::store::{Address, MessageFilter, NewMessage, ParsedFields, SlotKind, StoreScope};
use crate::transport::{BaseUrl, Transport, TransportConfig};

const ME: [u8; 32] = [1; 32];
/// The mail domain of the fake server, and of the real one of the tests (`apps/server/test/serve-mailbox-api.ts`).
const SERVER: &str = "nightmail.local";
const SEED: [u8; 32] = [9; 32];
const CONFIG: PacksConfig =
    PacksConfig { tries: 2, retry: Duration::from_millis(1), max_wait: Duration::from_millis(5), stale: 3600 };

#[derive(Default)]
struct Kept {
    upload: String,
    chunks: u32,
    here: BTreeMap<u32, Vec<u8>>,
}

#[derive(Default)]
pub(crate) struct FakePacks {
    staged: Mutex<Option<Kept>>,
    current: Mutex<Option<Kept>>,
    /// Chunks it still takes before it goes quiet (`500`); `u32::MAX`: all.
    room: AtomicU32,
    puts: AtomicU32,
    gets: AtomicU32,
    /// Chunks it answers `429` to before it takes them again, and whether it has no room for any (`507`).
    busy: AtomicU32,
    full: std::sync::atomic::AtomicBool,
    /// Seconds its clock runs ahead of this computer's, and how many times it was asked the time.
    ahead: AtomicI64,
    times: AtomicU32,
    /// Orders refused as signed for another time (`400 stale`).
    stale: AtomicU32,
}

impl FakePacks {
    pub(crate) fn answer(&self, request: &Request) -> Reply {
        let error = |status| Reply::new(status).body(r#"{"error":"x"}"#);
        if request.target == "/v1/pow" {
            return Reply::new(200).body(r#"{"pow":null}"#);
        }
        let now = u64::try_from(local_now() + self.ahead.load(Ordering::SeqCst)).unwrap();
        if request.target == "/v1/time" {
            self.times.fetch_add(1, Ordering::SeqCst);
            return Reply::new(200).body(format!("{{\"time\":{now}}}"));
        }
        let mut parts = request.target.strip_prefix("/v1/packs/").unwrap_or_default().split('/');
        let id: [u8; 32] = hex::decode(parts.next().unwrap()).unwrap().try_into().unwrap();
        let rest: Vec<&str> = parts.collect();
        let (mut staged, mut current) = (self.staged.lock().unwrap(), self.current.lock().unwrap());
        // As the real one: signed by its id for this server, at one of the ten minutes around the server's time.
        let signed = |code: u8| {
            let (body, signature) = request.body.split_at(request.body.len() - 64);
            let message = [b"nightmail/pack/v2", &[code][..], &id, &[SERVER.len() as u8], SERVER.as_bytes(), body].concat();
            let key = VerifyingKey::from_bytes(&id).unwrap();
            if key.verify_strict(&message, &Signature::from_slice(signature).unwrap()).is_err() {
                return Err(Reply::new(400).body(r#"{"error":"bad_request"}"#));
            }
            let (body, time) = body.split_at(body.len() - 8);
            let time = u64::from_be_bytes(time.try_into().unwrap());
            if time % 600 != 0 || time.abs_diff(now - now % 600) > 600 {
                self.stale.fetch_add(1, Ordering::SeqCst);
                return Err(Reply::new(400).body(r#"{"error":"stale"}"#));
            }
            Ok((hex::encode(&body[..16]), body[16..].to_vec()))
        };
        match (request.method.as_str(), rest.as_slice()) {
            ("GET", []) => {
                let show = |k: &Kept| serde_json::json!({ "upload": k.upload, "chunks": k.chunks, "expires": 5 });
                let half = staged.as_ref().map(|k| {
                    let missing: Vec<u32> = (0..k.chunks).filter(|n| !k.here.contains_key(n)).collect();
                    serde_json::json!({ "upload": k.upload, "missing": missing })
                });
                let state = serde_json::json!({ "max_chunks": 8, "current": current.as_ref().map(show), "staged": half });
                Reply::new(200).body(state.to_string())
            }
            ("POST", ["begin"]) => {
                let (upload, chunks) = match signed(1) {
                    Ok(order) => order,
                    Err(refused) => return refused,
                };
                let chunks = u32::from_be_bytes(chunks.try_into().unwrap());
                if chunks > 8 {
                    return Reply::new(413).body(r#"{"error":"pack_too_large","max_chunks":8}"#);
                }
                if staged.as_ref().is_none_or(|k| k.upload != upload) {
                    *staged = Some(Kept { upload, chunks, here: BTreeMap::new() });
                }
                Reply::new(200).body(r#"{"status":"begun"}"#)
            }
            ("POST", ["commit"]) => {
                let (upload, digest) = match signed(2) {
                    Ok(order) => order,
                    Err(refused) => return refused,
                };
                let Some(half) = staged.take_if(|k| k.upload == upload && k.here.len() == k.chunks as usize) else {
                    return error(409);
                };
                let mut all = Sha256::new();
                half.here.values().for_each(|chunk| all.update(Sha256::digest(chunk)));
                assert_eq!(digest, all.finalize().as_slice());
                *current = Some(half);
                Reply::new(200).body(r#"{"status":"committed"}"#)
            }
            ("POST", ["delete"]) => {
                let (upload, _) = match signed(3) {
                    Ok(order) => order,
                    Err(refused) => return refused,
                };
                current.take_if(|k| k.upload == upload);
                Reply::new(200).body(r#"{"status":"gone"}"#)
            }
            ("POST", [upload, n]) => {
                if self.room.load(Ordering::SeqCst) == 0 {
                    return error(500);
                }
                if self.full.load(Ordering::SeqCst) {
                    return Reply::new(507).body(r#"{"error":"packs_full"}"#);
                }
                if self.busy.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_ok() {
                    return Reply::new(429).body(r#"{"error":"busy"}"#);
                }
                self.room.fetch_sub(1, Ordering::SeqCst);
                self.puts.fetch_add(1, Ordering::SeqCst);
                let Some(half) = staged.as_mut().filter(|k| k.upload == *upload) else { return error(404) };
                half.here.insert(n.parse().unwrap(), request.body.clone());
                Reply::new(200).body(r#"{"status":"stored"}"#)
            }
            ("GET", [upload, n]) => {
                if self.room.load(Ordering::SeqCst) == 0 {
                    return error(500);
                }
                self.room.fetch_sub(1, Ordering::SeqCst);
                self.gets.fetch_add(1, Ordering::SeqCst);
                let pack = current.as_ref().filter(|k| k.upload == *upload);
                match pack.and_then(|k| k.here.get(&n.parse().unwrap())) {
                    Some(chunk) => Reply::new(200).body(chunk.clone()),
                    None => error(404),
                }
            }
            _ => error(400),
        }
    }
}

impl FakePacks {
    pub(crate) fn new() -> Self {
        Self { room: AtomicU32::new(u32::MAX), ..Default::default() }
    }

    /// Whether it keeps a pack, whole or half.
    pub(crate) fn holds_any(&self) -> bool {
        self.current.lock().unwrap().is_some() || self.staged.lock().unwrap().is_some()
    }
}

async fn fake() -> (Arc<FakePacks>, TestServer) {
    let packs = Arc::new(FakePacks::new());
    let state = Arc::clone(&packs);
    (packs, TestServer::start(move |request| state.answer(request)).await)
}

struct Device {
    dir: TempDir,
    store: Arc<LocalStore>,
    packs: Packs,
}

fn device(base: &BaseUrl, seed: [u8; 32]) -> Device {
    device_of(base, seed, "NightMail.local")
}

/// A device that takes the server for `server`.
fn device_of(base: &BaseUrl, seed: [u8; 32], server: &str) -> Device {
    let dir = TempDir::new().unwrap();
    let scope = StoreScope { network: "devnet".into(), contract: "c1".into() };
    let store = Arc::new(LocalStore::open(&dir.path().join("db"), &[5; 32], &scope).unwrap());
    let address = Address {
        addr_key: ME,
        kind: SlotKind::Mailbox,
        n: 0,
        j: 0,
        display: "me@nightmail.local".into(),
        name: None,
        created_at: 1,
    };
    store.insert_address(&address).unwrap();
    let transport = Arc::new(Transport::direct(&TransportConfig::default()).unwrap());
    let pace = ClientConfig { busy_retries: 0, busy_max_wait: Duration::ZERO, pace: Duration::ZERO, pace_jitter: Duration::ZERO };
    let client = MailboxClient::new(transport, base.clone(), pace);
    let packs = Packs::new(Arc::clone(&store), client, server, Zeroizing::new(seed), dir.path().to_owned(), CONFIG);
    Device { dir, store, packs }
}

impl Device {
    fn receive(&self, id: &str, length: usize) {
        let mail = NewMessage {
            addr_key: ME,
            server_id: id.into(),
            received_at: 10,
            size_bucket: 4096,
            raw: vec![b'x'; length],
            parsed: ParsedFields::default(),
        };
        self.store.insert_message(&mail).unwrap();
    }

    fn mails(&self) -> usize {
        self.store.list_messages(&MessageFilter::default()).unwrap().len()
    }

    fn files(&self) -> Vec<String> {
        let files = std::fs::read_dir(self.dir.path()).unwrap().flatten();
        files.filter_map(|f| f.file_name().into_string().ok()).filter(|n| n.starts_with("backpack")).collect()
    }
}

fn quiet() -> Progress {
    Arc::new(|_, _| {})
}

#[tokio::test]
async fn a_file_carries_the_history_to_another_device_and_only_this_profile_opens_it() {
    let (_fake, server) = fake().await;
    let (old, new, other) = (device(&server.base, SEED), device(&server.base, SEED), device(&server.base, [8; 32]));
    old.receive("a", 700_000);
    old.receive("b", 10);
    new.receive("c", 10);
    let path = old.dir.path().join("copia.nmpack");
    let size = old.packs.size().await.unwrap();
    old.packs.export(path.clone(), true).await.unwrap();
    assert_eq!((size.whole, size.without_attachments), (3 * CHUNK as u64, 3 * CHUNK as u64));
    assert_eq!(std::fs::metadata(&path).unwrap().len(), size.whole, "told before it is made");
    assert_eq!(old.store.last_copy().unwrap().unwrap().kind, CopyKind::File);
    let added = |n| Ok(Joined { added: n, ..Default::default() });
    assert_eq!(new.packs.import(path.clone()).await, added(2));
    assert_eq!(new.mails(), 3, "joined with what was there");
    assert_eq!(new.packs.import(path.clone()).await, Ok(Joined { known: 2, ..Default::default() }));
    assert_eq!(other.packs.import(path.clone()).await, Err(PacksError::Pack(PackError::OtherProfile)));
    // A copy that cannot be written leaves the one there as it was, and nothing half made.
    let bad = old.dir.path().join("no/such/folder.nmpack");
    assert_eq!(old.packs.export(bad, true).await, Err(PacksError::Pack(PackError::Io)));
    let left = std::fs::read_dir(old.dir.path()).unwrap().flatten().filter_map(|f| f.file_name().into_string().ok());
    assert_eq!(left.filter(|name| name.contains("nmpack")).count(), 1);
    assert!(server.requests().is_empty(), "nothing is asked of the server");
}

#[tokio::test]
async fn a_pack_cut_half_way_goes_on_where_it_stopped_up_and_down() {
    let (fake, server) = fake().await;
    let (old, new) = (device(&server.base, SEED), device(&server.base, SEED));
    old.receive("a", 900_000);
    assert_eq!(new.packs.download(None, None, &quiet()).await, Err(PacksError::NoPack));

    fake.room.store(2, Ordering::SeqCst);
    assert_eq!(old.packs.upload(true, &quiet()).await, Err(PacksError::Refused));
    assert!(old.packs.unfinished().await.unwrap().is_some());
    assert!(old.store.last_copy().unwrap().is_none(), "half a copy is no copy");
    assert!(old.packs.on_server().await.unwrap().0.is_none());
    fake.room.store(u32::MAX, Ordering::SeqCst);
    let told = Arc::new(Mutex::new(Vec::new()));
    let progress: Progress = {
        let told = Arc::clone(&told);
        Arc::new(move |done, total| told.lock().unwrap().push((done, total)))
    };
    let upload = old.packs.upload(true, &progress).await.unwrap();
    assert_eq!(*told.lock().unwrap(), [(2, 4), (3, 4), (4, 4)], "only what was missing");
    assert_eq!(fake.puts.load(Ordering::SeqCst), 4);
    assert!(old.files().is_empty() && old.packs.unfinished().await.unwrap().is_none());
    assert_eq!(old.store.last_copy().unwrap().unwrap().kind, CopyKind::Server);
    let (current, max) = old.packs.on_server().await.unwrap();
    assert_eq!((current.unwrap().upload, max), (upload.clone(), 8 * CHUNK as u64));

    fake.room.store(3, Ordering::SeqCst);
    assert_eq!(new.packs.download(None, None, &quiet()).await, Err(PacksError::Refused));
    assert_eq!((new.mails(), new.files().len()), (0, 1));
    fake.room.store(u32::MAX, Ordering::SeqCst);
    assert_eq!(new.packs.download(Some("other"), None, &quiet()).await, Err(PacksError::NoPack));
    assert_eq!(new.packs.download(Some(&upload), None, &quiet()).await.unwrap().added, 1);
    assert_eq!(fake.gets.load(Ordering::SeqCst), 4);
    assert!(new.files().is_empty());
    new.packs.delete(&upload).await.unwrap();
    assert!(old.packs.on_server().await.unwrap().0.is_none());
}

#[tokio::test]
async fn too_large_says_how_much_fits_and_a_paired_pack_opens_only_with_its_secret() {
    let (_fake, server) = fake().await;
    let (old, new) = (device(&server.base, SEED), device(&server.base, SEED));
    old.receive("a", 3_000_000);
    assert_eq!(old.packs.upload(true, &quiet()).await, Err(PacksError::TooLarge { max: 8 * CHUNK as u64 }));
    assert!(old.files().is_empty(), "not kept for a try that cannot go well");

    let old = device(&server.base, SEED);
    old.receive("a", 10);
    let upload = old.packs.upload_paired(Zeroizing::new([3; 32]), &quiet()).await.unwrap();
    let opened = new.packs.download(Some(&upload), None, &quiet()).await;
    assert_eq!(opened, Err(PacksError::Pack(PackError::OtherProfile)));
    let opened = new.packs.download(Some(&upload), Some(Zeroizing::new([4; 32])), &quiet()).await;
    assert_eq!(opened, Err(PacksError::Pack(PackError::OtherProfile)));
    let opened = new.packs.download(Some(&upload), Some(Zeroizing::new([3; 32])), &quiet()).await;
    assert_eq!(opened.unwrap().added, 1);
}

#[tokio::test]
#[allow(clippy::await_holding_lock)] // Held on purpose while the export waits for its turn on another thread.
async fn one_for_a_pairing_is_never_gone_on_with_and_a_stop_leaves_nothing_behind() {
    let (fake, server) = fake().await;
    let old = device(&server.base, SEED);
    old.receive("a", 900_000);
    // The app is locked half way: the task is dropped, the server has some chunks.
    let cut = {
        let gate = Arc::new(tokio::sync::Notify::new());
        let progress: Progress = {
            let gate = Arc::clone(&gate);
            Arc::new(move |done, _| if done == 2 { gate.notify_one() })
        };
        tokio::select! {
            sent = old.packs.upload_paired(Zeroizing::new([3; 32]), &progress) => panic!("{sent:?}"),
            () = gate.notified() => true,
        }
    };
    assert!(cut && old.packs.unfinished().await.unwrap().is_none());
    old.packs.tidy().await.unwrap();
    assert!(old.files().is_empty());
    let upload = old.packs.upload(true, &quiet()).await.unwrap();
    let new = device(&server.base, SEED);
    assert_eq!(new.packs.download(Some(&upload), None, &quiet()).await.unwrap().added, 1, "the 24 words open it");

    // One of the user's is kept to go on with, after an opening too.
    fake.room.store(1, Ordering::SeqCst);
    assert!(old.packs.upload(true, &quiet()).await.is_err());
    std::fs::write(old.dir.path().join("backpack-out.nmpack.0011.part"), b"half").unwrap();
    old.packs.tidy().await.unwrap();
    assert_eq!(old.files(), [OUT_FILE]);
    assert!(old.packs.unfinished().await.unwrap().is_some());

    // Told to stop while it waits for its turn: it writes nothing.
    let path = old.dir.path().join("copia.nmpack");
    let turn = Arc::clone(&old.packs.work.one);
    let held = turn.lock().unwrap_or_else(|e| e.into_inner());
    let made = old.packs.export(path.clone(), true);
    tokio::pin!(made);
    assert!(futures::poll!(made.as_mut()).is_pending());
    old.packs.stop();
    drop(held);
    assert_eq!(made.await, Err(PacksError::Stopped));
    assert!(!path.exists());
    old.packs.export(path.clone(), true).await.unwrap();
    assert!(path.exists(), "the next one goes as always");
}

/// The same against the real routes (`apps/server/test/serve-mailbox-api.ts`). Needs `node` 24 on the PATH (nvm).
#[tokio::test]
#[ignore = "needs node and the repo's node_modules (see the comment)"]
async fn a_pack_goes_through_the_real_server() {
    use std::io::BufRead;
    struct Child(std::process::Child);
    impl Drop for Child {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../server/test/serve-mailbox-api.ts");
    let mut child = std::process::Command::new("node")
        .arg(script)
        .arg("[]")
        .env("NIGHTMAIL_BOXES", "on")
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .expect("node");
    let stdout = child.stdout.take().unwrap();
    let _child = Child(child);
    let mut line = String::new();
    std::io::BufReader::new(stdout).read_line(&mut line).unwrap();
    let base = BaseUrl::parse(line.trim()).expect("the server's base URL");
    let (old, new) = (device(&base, SEED), device(&base, SEED));
    old.receive("a", 900_000);
    let first = old.packs.upload(true, &quiet()).await.unwrap();
    old.receive("b", 10);
    let second = old.packs.upload(true, &quiet()).await.unwrap();
    assert_ne!(first, second);
    let (current, max) = new.packs.on_server().await.unwrap();
    assert_eq!((current.unwrap().upload, max), (second.clone(), 256 << 20));
    assert_eq!(new.packs.download(None, None, &quiet()).await.unwrap().added, 2);
    new.packs.delete(&second).await.unwrap();
    assert_eq!(old.packs.download(None, None, &quiet()).await, Err(PacksError::NoPack));
}

/// The date a pack was made is sealed in it, and the server cannot pass an older pack for the one this
/// device put there. Nor announce more chunks than it says it takes.
#[tokio::test]
async fn an_older_pack_of_the_server_is_not_joined_and_its_date_is_the_sealed_one() {
    let (fake, server) = fake().await;
    let (old, new) = (device(&server.base, SEED), device(&server.base, SEED));
    old.receive("a", 10);
    let before = local_now();
    let first = old.packs.upload(true, &quiet()).await.unwrap();
    let kept: Vec<(u32, Vec<u8>)> = fake.current.lock().unwrap().as_ref().unwrap().here.iter().map(|(n, c)| (*n, c.clone())).collect();
    // Another device, with nothing noted, takes it and learns when it was made.
    assert_eq!(new.packs.joined_made_at(), None);
    assert_eq!(new.packs.download(Some(&first), None, &quiet()).await.unwrap().added, 1);
    let made = new.packs.joined_made_at().unwrap();
    assert!((before..=local_now()).contains(&made), "{made}");
    // A later one goes up; the server gives the first again under the new name.
    old.receive("b", 10);
    old.store.set_meta(SERVER_MADE, (made + 100).to_string().as_bytes()).unwrap();
    {
        let mut current = fake.current.lock().unwrap();
        current.as_mut().unwrap().here = kept.into_iter().collect();
    }
    assert_eq!(old.packs.download(None, None, &quiet()).await, Err(PacksError::Older));
    assert!(old.files().iter().all(|name| !name.starts_with(IN_PREFIX)), "and not kept to be opened again");
    // More chunks than it takes: nothing is asked for.
    fake.current.lock().unwrap().as_mut().unwrap().chunks = 9;
    let gets = fake.gets.load(Ordering::SeqCst);
    assert_eq!(new.packs.download(None, None, &quiet()).await, Err(PacksError::Refused));
    assert_eq!(fake.gets.load(Ordering::SeqCst), gets);
}

/// What a copy cut by the app's end left in the user's folder is deleted at the next opening.
#[tokio::test]
async fn a_copy_cut_by_the_end_of_the_app_leaves_nothing_in_the_users_folder() {
    let (_fake, server) = fake().await;
    let old = device(&server.base, SEED);
    old.receive("a", 10);
    let folder = TempDir::new().unwrap();
    let path = folder.path().join("copia.nmpack");
    old.packs.export(path.clone(), true).await.unwrap();
    assert!(old.store.get_meta(PART).unwrap().is_none_or(|noted| noted.is_empty()), "nothing left to delete");
    // As the app's end leaves it: the file half written, and its name noted.
    let part = folder.path().join("copia.nmpack.00112233.part");
    std::fs::write(&part, b"half").unwrap();
    old.store.set_meta(PART, part.to_str().unwrap().as_bytes()).unwrap();
    old.packs.tidy().await.unwrap();
    assert!(!part.exists() && path.exists(), "only what was half written goes");
    // Never anything else of the user's, whatever was noted.
    old.store.set_meta(PART, path.to_str().unwrap().as_bytes()).unwrap();
    old.packs.tidy().await.unwrap();
    assert!(path.exists());
}

/// A chunk the server has no room for (`507 packs_full`) says so, and one it is too busy for (`429`) is tried again.
#[tokio::test]
async fn a_chunk_without_room_says_the_server_is_full_and_a_busy_one_is_tried_again() {
    let (fake, server) = fake().await;
    let old = device(&server.base, SEED);
    old.receive("a", 600_000);
    fake.full.store(true, Ordering::SeqCst);
    assert_eq!(old.packs.upload(true, &quiet()).await, Err(PacksError::ServerFull));
    assert!(old.packs.unfinished().await.unwrap().is_some(), "it goes on later from what is up");
    fake.full.store(false, Ordering::SeqCst);
    // Busy once: waited out, and the same chunk goes again.
    fake.busy.store(1, Ordering::SeqCst);
    old.packs.upload(true, &quiet()).await.unwrap();
    assert_eq!(fake.puts.load(Ordering::SeqCst), 3);
    assert!(fake.current.lock().unwrap().is_some());
}

/// An order is signed for this server and for the server's time, asked again if the one heard was old.
#[tokio::test]
async fn an_order_names_the_server_and_its_time_and_is_signed_again_if_that_time_was_old() {
    let (fake, server) = fake().await;
    let old = device(&server.base, SEED);
    old.receive("a", 10);
    let upload = old.packs.upload(true, &quiet()).await.unwrap();
    assert_eq!((fake.times.load(Ordering::SeqCst), fake.stale.load(Ordering::SeqCst)), (1, 0), "the time is asked once");
    // The body of an order ends in the time, rounded down to ten minutes, and the signature.
    let begin = server.requests().into_iter().find(|r| r.target.ends_with("/begin")).unwrap();
    assert_eq!(begin.body.len(), 16 + 4 + 8 + 64);
    let time = u64::from_be_bytes(begin.body[20..28].try_into().unwrap());
    assert!(time % 600 == 0 && time.abs_diff(u64::try_from(local_now()).unwrap()) <= 600);
    // Signed for another server, the same order is another signature.
    let elsewhere = device_of(&server.base, SEED, "otro.example").packs;
    let name: [u8; 16] = hex::decode(&upload).unwrap().try_into().unwrap();
    assert_ne!(elsewhere.signed(PackOp::Delete, &name, &[], time), old.packs.signed(PackOp::Delete, &name, &[], time));
    assert_eq!(elsewhere.delete(&upload).await, Err(PacksError::Refused));
    assert!(fake.current.lock().unwrap().is_some(), "nothing was deleted");
    assert_eq!((fake.times.load(Ordering::SeqCst), fake.stale.load(Ordering::SeqCst)), (2, 0), "refused, not stale");
    // The server's clock is an hour past the one heard (the computer slept): the order is stale, the time is asked
    // again and the order goes signed for it.
    fake.ahead.store(3600, Ordering::SeqCst);
    old.packs.delete(&upload).await.unwrap();
    assert_eq!((fake.times.load(Ordering::SeqCst), fake.stale.load(Ordering::SeqCst)), (3, 1));
    assert!(fake.current.lock().unwrap().is_none());
}
