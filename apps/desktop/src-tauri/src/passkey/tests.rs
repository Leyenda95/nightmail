//! Whole requests against a fake phone: its Bluetooth, its tunnel service and its answers, good and broken.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use p256::{PublicKey, SecretKey};
use tokio::io::DuplexStream;
use tokio::time::Instant;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::Role;

use super::bluetooth::{Ear, Listener};
use super::cable::advert::{Advert, QrSecret};
use super::cable::base10;
use super::cable::noise::{Channel, phone};
use super::cbor::{Value, bytes, map, number};
pub use super::ctap::phone::SECRET;
use super::ctap::phone::{authenticator_data, created, hello, prf, used};
use super::link::{CONFIRM_WAIT, NOTICE_AFTER, QR_LIFETIME};
use super::*;

const NEW: u8 = 0x45;
const OLD: u8 = 0x05;
const CREDENTIAL: [u8; 20] = [9; 20];

/// What the phone does once the request has reached it.
#[derive(Clone)]
enum Act {
    /// An encrypted message, with its type.
    Send(u8, Vec<u8>),
    /// Something that is not from the channel.
    Raw(Message),
    Hang,
    Close,
}

/// How one connection with the phone goes.
#[derive(Clone)]
struct Script {
    /// Before its own, the phone's neighbours send these adverts.
    noise: Vec<Vec<u8>>,
    /// Whether this phone's advert is heard.
    near: bool,
    greeting: Option<Message>,
    hello: Vec<u8>,
    acts: Vec<Act>,
}

impl Script {
    fn new(acts: Vec<Act>) -> Self {
        Self { noise: vec![], near: true, greeting: None, hello: hello("prf"), acts }
    }

    fn answer(answer: Vec<u8>) -> Self {
        Self::new(vec![Act::Send(1, answer)])
    }
}

/// The phone and everything around it.
pub struct World {
    scripts: Mutex<Vec<Script>>,
    ear: Mutex<Option<Ear>>,
    /// The code on the screen, as the phone read it.
    scanned: Mutex<Option<(PublicKey, QrSecret, Advert)>>,
    stages: Mutex<Vec<Stage>>,
    /// What the phone received: the requests, and whether it was told goodbye.
    asked: Arc<Mutex<Vec<Vec<u8>>>>,
    network_fails: Option<PasskeyError>,
    bluetooth: Availability,
}

impl World {
    fn new(scripts: impl IntoIterator<Item = Script>) -> Self {
        let mut scripts: Vec<_> = scripts.into_iter().collect();
        scripts.reverse();
        Self {
            scripts: Mutex::new(scripts),
            ear: Mutex::default(),
            scanned: Mutex::default(),
            stages: Mutex::default(),
            asked: Arc::default(),
            network_fails: None,
            bluetooth: Availability::Ready,
        }
    }

    /// A phone that creates a passkey with [`SECRET`].
    pub fn that_creates() -> Self {
        Self::new([Script::answer(good_creation())])
    }

    /// A phone that has a passkey of this app with [`SECRET`].
    pub fn that_reads() -> Self {
        Self::new([Script::answer(good_read(&new_user_id()))])
    }

    /// A phone that is never heard.
    pub fn far_away() -> Self {
        let mut script = Script::answer(vec![]);
        script.near = false;
        Self::new([script])
    }

    /// No way out to the network, for that reason.
    pub fn without_network(why: PasskeyError) -> Self {
        Self { network_fails: Some(why), ..Self::far_away() }
    }

    /// A computer with its Bluetooth like that.
    pub fn with_bluetooth(bluetooth: Availability) -> Self {
        Self { bluetooth, ..Self::far_away() }
    }

    /// The screen: when it shows a code, the phone scans it.
    pub fn tell(&self, stage: Stage) {
        if let Stage::Qr { .. } = stage {
            let data = base10::decode(qr::DRAWN.take().strip_prefix("FIDO:/").unwrap()).unwrap();
            let code = Value::read(&data).unwrap();
            let identity = PublicKey::from_sec1_bytes(code.at(0).unwrap().bytes().unwrap()).unwrap();
            let secret = QrSecret(Zeroizing::new(code.at(1).unwrap().bytes().unwrap().try_into().unwrap()));
            let mut advert = random_bytes();
            (advert[0], advert[14], advert[15]) = (0, 1, 0);
            let advert = Advert(advert);
            let script = self.scripts.lock().unwrap().last().cloned().unwrap();
            let ear = self.ear.lock().unwrap().clone().unwrap();
            for noise in script.noise {
                ear.any();
                ear.service_data(&noise);
            }
            if script.near {
                ear.any();
                ear.service_data(&[&[0xf9, 0xff], &secret.seal(&advert)[..]].concat());
            }
            *self.scanned.lock().unwrap() = Some((identity, secret, advert));
        }
        self.stages.lock().unwrap().push(stage);
    }

    /// The stages shown, by name.
    pub fn shown(&self) -> Vec<&'static str> {
        let name = |stage: &Stage| match stage {
            Stage::Qr { .. } => "qr",
            Stage::Waiting { .. } => "waiting",
            Stage::Connecting => "connecting",
            Stage::Confirm { .. } => "confirm",
            Stage::Key { .. } => "key",
        };
        self.stages.lock().unwrap().iter().map(name).collect()
    }

    async fn create(&self) -> Result<PasskeySecret, PasskeyError> {
        super::create("Ana", self, self, |stage| self.tell(stage)).await
    }

    async fn read(&self) -> Result<PasskeySecret, PasskeyError> {
        super::read(self, self, |stage| self.tell(stage)).await
    }
}

impl Radio for World {
    async fn availability(&self) -> Availability {
        self.bluetooth
    }

    fn listen(&self) -> Result<Listener, PasskeyError> {
        Listener::new(|ear| {
            *self.ear.lock().unwrap() = Some(ear);
            Ok(())
        })
    }
}

impl Network for World {
    type Stream = DuplexStream;

    async fn ready(&self) -> Result<(), PasskeyError> {
        self.network_fails.map_or(Ok(()), Err)
    }

    async fn open(&self, host: &str, path: &str) -> Result<DuplexStream, PasskeyError> {
        if let Some(error) = self.network_fails {
            return Err(error);
        }
        let (identity, secret, advert) = self.scanned.lock().unwrap().take().unwrap();
        assert_eq!(host, "cable.auth.com");
        let (route, id) = (hex::encode_upper(advert.routing_id()), hex::encode_upper(secret.tunnel_id().unwrap()));
        assert_eq!(path, format!("/cable/connect/{route}/{id}"));
        let psk = secret.psk(&advert).unwrap();
        let script = self.scripts.lock().unwrap().pop().unwrap();
        let (ours, theirs) = tokio::io::duplex(1 << 20);
        tokio::spawn(be_the_phone(theirs, identity, psk, script, Arc::clone(&self.asked)));
        Ok(ours)
    }
}

type Socket = WebSocketStream<DuplexStream>;

async fn hear(socket: &mut Socket, channel: &mut Channel) -> Option<Vec<u8>> {
    let Some(Ok(Message::Binary(message))) = socket.next().await else { return None };
    let mut message = Zeroizing::new(message.to_vec());
    channel.open(&mut message).unwrap();
    Some(message.to_vec())
}

async fn be_the_phone(
    stream: DuplexStream,
    identity: PublicKey,
    psk: Zeroizing<[u8; 32]>,
    script: Script,
    asked: Arc<Mutex<Vec<Vec<u8>>>>,
) {
    let mut socket = WebSocketStream::from_raw_socket(stream, Role::Server, None).await;
    let Some(Ok(Message::Binary(first))) = socket.next().await else { return };
    let ephemeral = SecretKey::from_slice(&[3; 32]).unwrap();
    let (answer, mut channel) = phone::answer(&identity, ephemeral, &psk, &first).unwrap();
    let _ = socket.send(script.greeting.unwrap_or(Message::Binary(answer.into()))).await;
    let _ = socket.send(Message::Binary(channel.seal(&script.hello).unwrap().into())).await;
    let Some(request) = hear(&mut socket, &mut channel).await else { return };
    let request_was_goodbye = request == [0];
    asked.lock().unwrap().push(request);
    if request_was_goodbye {
        return;
    }
    for act in script.acts {
        let sent = match act {
            Act::Send(kind, message) => {
                socket.send(Message::Binary(channel.seal(&[&[kind], &message[..]].concat()).unwrap().into())).await
            }
            Act::Raw(message) => socket.send(message).await,
            Act::Hang => std::future::pending().await,
            Act::Close => return,
        };
        if sent.is_err() {
            return;
        }
    }
    if let Some(goodbye) = hear(&mut socket, &mut channel).await {
        asked.lock().unwrap().push(goodbye);
    }
}

fn good_creation() -> Vec<u8> {
    created(&authenticator_data(RP_ID, NEW, &CREDENTIAL), prf(true, Some(&SECRET)))
}

fn good_read(user_id: &[u8]) -> Vec<u8> {
    used(&CREDENTIAL, &authenticator_data(RP_ID, OLD, &[]), user_id, prf(true, Some(&SECRET)))
}

#[tokio::test(start_paused = true)]
async fn creating_takes_one_confirmation() {
    let world = World::new([Script::answer(good_creation())]);
    assert_eq!(world.create().await.unwrap().bytes(), &SECRET);
    assert_eq!(world.shown(), ["qr", "connecting", "confirm"]);
    tokio::time::sleep(Duration::from_secs(1)).await;
    let asked = world.asked.lock().unwrap();
    assert_eq!(asked[0][..2], [1, 1], "a CTAP message that creates");
    assert_eq!(asked[1..], [vec![0]], "and goodbye");
}

#[tokio::test(start_paused = true)]
async fn a_phone_that_gives_no_secret_while_creating_is_asked_again() {
    let without = created(&authenticator_data(RP_ID, NEW, &CREDENTIAL), prf(true, None));
    // The identifier is random, so here the phone leaves it out.
    let data = authenticator_data(RP_ID, OLD, &[]);
    let read = map([(number(2), bytes(&data)), (number(8), prf(true, Some(&SECRET)))]);
    let world = World::new([Script::answer(without.clone()), Script::answer([vec![0], read].concat())]);
    assert_eq!(world.create().await.unwrap().bytes(), &SECRET);
    assert_eq!(world.shown(), ["qr", "connecting", "confirm", "qr", "connecting", "confirm"]);
    {
        let asked = world.asked.lock().unwrap();
        let second = asked.iter().find(|message| message.starts_with(&[1, 2])).unwrap();
        let parameters = Value::read(&second[2..]).unwrap();
        assert!(matches!(parameters.at(3), Some(Value::List(allowed))
            if allowed.len() == 1 && allowed[0].field("id").and_then(Value::bytes) == Some(&CREDENTIAL)));
        let codes: Vec<_> =
            world.stages.lock().unwrap().iter().filter(|s| matches!(s, Stage::Qr { .. })).cloned().collect();
        assert_ne!(codes[0], codes[1], "each time a new code");
    }
    // Another profile's passkey, or no secret then either.
    let other = World::new([Script::answer(without.clone()), Script::answer(good_read(&[1; 17]))]);
    assert_eq!(other.create().await.err(), Some(PasskeyError::OtherKind));
    let none = used(&CREDENTIAL, &data, &[], prf(true, None));
    let none = World::new([Script::answer(without), Script::answer(none)]);
    assert!(none.create().await.is_err());
}

#[tokio::test(start_paused = true)]
async fn restoring_takes_only_a_passkey_of_this_app() {
    let world = World::new([Script::answer(good_read(&new_user_id()))]);
    assert_eq!(world.read().await.unwrap().bytes(), &SECRET);
    for other in [&[][..], &[1], &[2; 17], &[1; 16], &[1; 64]] {
        let world = World::new([Script::answer(good_read(other))]);
        assert_eq!(world.read().await.err(), Some(PasskeyError::OtherKind), "{other:?}");
    }
    let none = used(&CREDENTIAL, &authenticator_data(RP_ID, OLD, &[]), &new_user_id(), prf(true, None));
    assert_eq!(World::new([Script::answer(none)]).read().await.err(), Some(PasskeyError::NoPrf));
}

#[tokio::test(start_paused = true)]
async fn updates_and_pings_are_let_through() {
    let world = World::new([Script::new(vec![
        Act::Send(2, vec![0xa0]),
        Act::Raw(Message::Ping(vec![1].into())),
        Act::Send(1, good_creation()),
    ])]);
    assert!(world.create().await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn other_phones_are_ignored() {
    let mut script = Script::answer(good_creation());
    script.noise = vec![vec![0xf9, 0xff], [&[0xf9, 0xff], &[7; 20][..]].concat(), vec![0xe2, 0xfd, 1]];
    assert!(World::new([script]).create().await.is_ok());
}

#[tokio::test(start_paused = true)]
async fn nobody_scans_the_code() {
    let mut script = Script::answer(vec![]);
    script.near = false;
    let started = Instant::now();
    let silent = World::new([script.clone()]);
    assert_eq!(silent.create().await.err(), Some(PasskeyError::NoSignal));
    assert_eq!(started.elapsed().as_secs(), QR_LIFETIME.as_secs());
    let notice = |world: &World| world.stages.lock().unwrap().last().cloned();
    assert_eq!(notice(&silent), Some(Stage::Waiting { notice: Notice::NothingHeard }));

    // Only other devices around.
    script.noise = vec![vec![0x0f, 0x18, 1]];
    let world = World::new([script.clone()]);
    assert_eq!(world.create().await.err(), Some(PasskeyError::Expired));
    assert_eq!(notice(&world), Some(Stage::Waiting { notice: Notice::PhoneNotHeard }));

    // A phone that scanned another code.
    script.noise = vec![[&[0xf9, 0xff], &[7; 20][..]].concat()];
    let world = World::new([script]);
    let early = tokio::time::timeout(NOTICE_AFTER - Duration::from_secs(1), world.create()).await;
    assert!(early.is_err());
    assert_eq!(world.shown(), ["qr"]);
    let _ = tokio::time::timeout(NOTICE_AFTER + Duration::from_secs(1), world.create()).await;
    assert_eq!(notice(&world), Some(Stage::Waiting { notice: Notice::OtherCode }));
}

#[tokio::test(start_paused = true)]
async fn nobody_confirms_on_the_phone() {
    let world = World::new([Script::new(vec![Act::Hang])]);
    let started = Instant::now();
    assert_eq!(world.create().await.err(), Some(PasskeyError::Expired));
    assert!(started.elapsed() >= CONFIRM_WAIT && started.elapsed() < CONFIRM_WAIT + Duration::from_secs(5));
}

#[tokio::test(start_paused = true)]
async fn what_the_user_and_the_network_do() {
    let refused = World::new([Script::answer(vec![0x27])]);
    assert_eq!(refused.create().await.err(), Some(PasskeyError::Refused));
    let closed = World::new([Script::new(vec![Act::Close])]);
    assert_eq!(closed.create().await.err(), Some(PasskeyError::Disconnected));
    let none = World::new([Script::answer(vec![0x2e])]);
    assert_eq!(none.read().await.err(), Some(PasskeyError::NoPasskey));
    for error in [PasskeyError::NoNetwork, PasskeyError::NoTor] {
        let world = World { network_fails: Some(error), ..World::new([Script::answer(vec![])]) };
        assert_eq!(world.create().await.err(), Some(error));
        assert_eq!(world.shown(), ["qr", "connecting"]);
    }
}

/// The phone is told goodbye and never asked: no passkey is left on it.
#[tokio::test(start_paused = true)]
async fn a_phone_without_the_prf_is_never_asked() {
    let mut script = Script::answer(good_creation());
    script.hello = hello("largeBlob");
    let world = World::new([script]);
    assert_eq!(world.create().await.err(), Some(PasskeyError::NoPrf));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(*world.asked.lock().unwrap(), [vec![0]]);
}

#[tokio::test(start_paused = true)]
async fn a_hostile_service_or_phone_gets_an_error() {
    let raw = |message| vec![Act::Raw(message)];
    let acts = [
        vec![Act::Send(0, vec![])],
        vec![Act::Send(3, vec![])],
        vec![Act::Send(1, vec![])],
        vec![Act::Send(1, vec![0; 100_000])],
        raw(Message::Binary(vec![].into())),
        raw(Message::Binary(vec![0; 40].into())),
        raw(Message::Text("hello".into())),
        // Over the limit: refused by the length it announces.
        raw(Message::Binary(vec![0; 200 << 10].into())),
        vec![Act::Raw(Message::Ping(vec![].into())); 300],
        vec![Act::Send(2, vec![0xa0]); 300],
    ];
    for (i, acts) in acts.into_iter().enumerate() {
        let error = World::new([Script::new(acts)]).create().await.err();
        assert!(matches!(error, Some(PasskeyError::Failed | PasskeyError::Disconnected)), "{i}: {error:?}");
    }
    for greeting in [vec![], vec![4; 81], vec![0; 81], vec![0; 100_000]] {
        let script = Script { greeting: Some(Message::Binary(greeting.into())), ..Script::new(vec![Act::Hang]) };
        assert_eq!(World::new([script]).create().await.err(), Some(PasskeyError::Failed));
    }
    for hello in [vec![], vec![0xff; 40], vec![0xa0]] {
        let script = Script { hello, ..Script::new(vec![Act::Hang]) };
        assert_eq!(World::new([script]).create().await.err(), Some(PasskeyError::Failed));
    }
}

#[tokio::test(start_paused = true)]
async fn cancelling_ends_it_at_any_step() {
    let mut far = Script::answer(vec![]);
    far.near = false;
    for script in [far, Script::new(vec![Act::Hang])] {
        let world = World::new([script]);
        let requests = Requests::default();
        requests.cancel();
        let cancel = async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            requests.cancel();
        };
        let started = Instant::now();
        let (ended, ()) = tokio::join!(requests.run(world.create()), cancel);
        assert_eq!(ended.err(), Some(PasskeyError::Cancelled));
        assert_eq!(started.elapsed().as_secs(), 5);
        // Nothing listens any more.
        let ear = world.ear.lock().unwrap().take().unwrap();
        assert!(ear.is_deaf());
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_request_takes_the_place_of_the_last() {
    let requests = Requests::default();
    let later = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        requests.run(async { Ok::<_, PasskeyError>(2) }).await
    };
    let first = requests.run(async {
        std::future::pending::<()>().await;
        Ok(1)
    });
    assert_eq!(tokio::join!(first, later), (Err(PasskeyError::Cancelled), Ok(2)));
    // One that ends in the same moment it is cancelled gives nothing.
    let same = requests.run(async {
        requests.cancel();
        Ok(3)
    });
    assert_eq!(same.await, Err(PasskeyError::Cancelled));
    assert_eq!(requests.run(async { Ok::<_, PasskeyError>(4) }).await, Ok(4));
}

#[test]
fn a_secret_is_exactly_32_bytes_and_is_never_printed() {
    assert!(PasskeySecret::copy_from(&[0xab; 31]).is_none());
    assert!(PasskeySecret::copy_from(&[0xab; 64]).is_none());
    assert!(PasskeySecret::copy_from(&[0; 32]).is_none(), "an account anybody could open");
    let secret = PasskeySecret::copy_from(&[0xab; 32]).unwrap();
    assert_eq!(secret.bytes(), &[0xab; 32]);
    assert_eq!(format!("{secret:?}"), "PasskeySecret(..)");
}

#[test]
fn an_identifier_is_a_version_and_random_bytes() {
    let (one, two) = (new_user_id(), new_user_id());
    assert_ne!(one, two);
    assert!(is_ours(&one) && is_ours(&two));
}

/// The shapes the interface reads.
#[test]
fn what_the_interface_receives() {
    let json = |stage: Stage| serde_json::to_value(stage).unwrap();
    let image = QrImage { size: 5, path: "M4 4h1v1h-1z".into() };
    assert_eq!(
        json(Stage::Qr { image, seconds: 300 }),
        serde_json::json!({ "stage": "qr", "image": { "size": 5, "path": "M4 4h1v1h-1z" }, "seconds": 300 })
    );
    assert_eq!(
        json(Stage::Waiting { notice: Notice::PhoneNotHeard }),
        serde_json::json!({ "stage": "waiting", "notice": "phoneNotHeard" })
    );
    assert_eq!(json(Stage::Connecting), serde_json::json!({ "stage": "connecting" }));
    assert_eq!(serde_json::to_value(PasskeyError::NoPrf).unwrap(), "noPrf");
}

/// The shapes the webview gets and sends for a security key.
#[test]
fn a_security_key_has_its_own_names() {
    let stage = Stage::Key { step: 1, steps: 2, label: Some("NightMail 7F3A".into()), seconds: 120 };
    assert_eq!(
        serde_json::to_value(&stage).unwrap(),
        serde_json::json!({ "stage": "key", "step": 1, "steps": 2, "label": "NightMail 7F3A", "seconds": 120 })
    );
    for (reason, name) in [
        (PasskeyError::Busy, "busy"),
        (PasskeyError::NotAKey, "notAKey"),
        (PasskeyError::UnsuitableKey, "unsuitableKey"),
        (PasskeyError::KeyFull, "keyFull"),
    ] {
        assert_eq!(serde_json::to_value(reason).unwrap(), name);
    }
    let devices = Devices { phone: Availability::NoBluetooth, key: true };
    assert_eq!(serde_json::to_value(devices).unwrap(), serde_json::json!({ "phone": "noBluetooth", "key": true }));
    let device = |name: &str| serde_json::from_value::<Device>(name.into()).ok();
    assert_eq!(["phone", "key", "Key", ""].map(device), [Some(Device::Phone), Some(Device::Key), None, None]);
}
