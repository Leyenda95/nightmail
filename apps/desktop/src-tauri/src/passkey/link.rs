//! One request to the phone from start to end (CTAP 2.2 §11.5.1): the QR code, the Bluetooth advert that answers it,
//! the tunnel service both sides connect to, the encrypted channel inside it, and the answer.
//!
//! The tunnel service and whoever else is on the way see when the two sides talk and how much, never what. The phone
//! connects to it on its own; this side goes the way every connection of the app goes ([`Network`]).
//!
//! Dropping the future ends everything: the listening and the connection.

use std::future::Future;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use p256::SecretKey;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{Role, WebSocketConfig};
use zeroize::Zeroizing;

use super::bluetooth::{Heard, Radio};
use super::cable::advert::{Advert, QrSecret};
use super::cable::noise::{Channel, Handshake};
use super::ctap::{self, Answer, Request};
use super::{Notice, PasskeyError, Stage, qr};
use crate::crypto::fill_random;

/// How long a QR code is good for.
pub const QR_LIFETIME: Duration = Duration::from_secs(5 * 60);
/// When to say, leaving the code there, that the phone has not been heard yet.
pub const NOTICE_AFTER: Duration = Duration::from_secs(20);
/// Until the tunnel is open. Through Tor it takes a few seconds, and the phone does not wait for much longer.
const TUNNEL_WAIT: Duration = Duration::from_secs(60);
/// For each of the phone's first two messages: it is already in the tunnel, and needs nothing from the user.
const HANDSHAKE_WAIT: Duration = Duration::from_secs(30);
/// How long the user has to confirm on the phone.
pub const CONFIRM_WAIT: Duration = Duration::from_secs(3 * 60);
/// For saying goodbye, which does not matter if it fails.
const GOODBYE_WAIT: Duration = Duration::from_secs(1);

/// Longest message taken from the tunnel: far more than any answer, and little memory.
const MAX_MESSAGE: usize = 128 << 10;
/// Most messages taken in one request, control frames included: an honest exchange has three or four.
const MAX_MESSAGES: u32 = 256;

/// First byte of each message on the channel.
const SHUTDOWN: u8 = 0;
const CTAP: u8 = 1;
const UPDATE: u8 = 2;

/// Opens the way to the tunnel service: a WebSocket already accepted (protocol [`PROTOCOL`]) to `wss://host/path`.
pub trait Network: Sync {
    type Stream: AsyncRead + AsyncWrite + Unpin + Send;

    /// Whether [`Self::open`] can go out now. Asked before showing the code, and sends nothing.
    fn ready(&self) -> impl Future<Output = Result<(), PasskeyError>> + Send;

    fn open(&self, host: &str, path: &str) -> impl Future<Output = Result<Self::Stream, PasskeyError>> + Send;
}

/// The WebSocket protocol tunnel services speak.
pub const PROTOCOL: &str = "fido.cable";

/// Makes `request` to the phone that scans the code, telling each step to `tell`.
pub async fn ask<N: Network>(
    request: &Request,
    radio: &impl Radio,
    network: &N,
    tell: &(impl Fn(Stage) + Sync),
) -> Result<Answer, PasskeyError> {
    let identity = new_key();
    let mut secret = QrSecret(Zeroizing::new([0; 16]));
    fill_random(&mut *secret.0);
    // Listening before showing the code: a Bluetooth that fails is said at once, and no advert is missed.
    let mut listener = radio.listen()?;
    let image = qr::draw(&qr::contents(&identity, &secret, request.creates))?;
    tell(Stage::Qr { image, seconds: QR_LIFETIME.as_secs() as u32 });
    log::info!("[passkey] code shown, to {} a passkey", if request.creates { "create" } else { "read" });
    let started = Instant::now();

    let advert = async {
        let notice = tokio::time::sleep(NOTICE_AFTER);
        tokio::pin!(notice);
        let mut others = false;
        loop {
            let heard = tokio::select! {
                heard = listener.next() => heard,
                () = &mut notice, if !notice.is_elapsed() => {
                    let notice = match (others, listener.heard_anything()) {
                        (true, _) => Notice::OtherCode,
                        (false, true) => Notice::PhoneNotHeard,
                        (false, false) => Notice::NothingHeard,
                    };
                    log::info!("[passkey] no phone yet: {notice:?}");
                    tell(Stage::Waiting { notice });
                    continue;
                }
            };
            match heard {
                Heard::Advert(data) => match secret.open(&data)? {
                    Some(advert) => return Ok(advert),
                    None => others = true,
                },
                Heard::Stopped(why) => return Err(why),
            }
        }
    };
    let advert = match timeout(QR_LIFETIME, advert).await {
        Ok(advert) => advert?,
        Err(_) if listener.heard_anything() => return Err(PasskeyError::Expired),
        Err(_) => return Err(PasskeyError::NoSignal),
    };
    drop(listener);
    log::info!("[passkey] phone heard after {} ms", started.elapsed().as_millis());
    tell(Stage::Connecting);

    let mut tunnel =
        timeout(TUNNEL_WAIT, open(network, &secret, &advert)).await.map_err(|_| PasskeyError::NoNetwork)??;
    let psk = secret.psk(&advert)?;
    let opened = Instant::now();
    let greeted = timeout(HANDSHAKE_WAIT, tunnel.greet(identity, &psk)).await;
    let mut channel = greeted.map_err(|_| PasskeyError::Disconnected)??;
    log::info!("[passkey] encrypted channel after {} ms", opened.elapsed().as_millis());
    let answer = tunnel.converse(&mut channel, request, tell).await;
    log::info!("[passkey] the conversation took {} ms", opened.elapsed().as_millis());
    // The phone closes its screen when told that nothing else is coming.
    let _ = timeout(GOODBYE_WAIT, async {
        tunnel.send(&mut channel, &[SHUTDOWN]).await?;
        tunnel.socket.close(None).await.map_err(|_| PasskeyError::Disconnected)
    })
    .await;
    answer
}

/// A new P-256 key.
fn new_key() -> SecretKey {
    loop {
        let mut bytes = Zeroizing::new([0; 32]);
        fill_random(&mut *bytes);
        // About one value in 2^32 is not a key.
        if let Ok(key) = SecretKey::from_slice(&*bytes) {
            return key;
        }
    }
}

async fn open<N: Network>(network: &N, secret: &QrSecret, advert: &Advert) -> Result<Tunnel<N::Stream>, PasskeyError> {
    let host = advert.domain().ok_or(PasskeyError::Failed)?;
    let (route, id) = (hex::encode_upper(advert.routing_id()), hex::encode_upper(secret.tunnel_id()?));
    let stream = network.open(&host, &format!("/cable/connect/{route}/{id}")).await?;
    // Checked against the length each frame announces, before making room for it.
    let limits = WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let socket = WebSocketStream::from_raw_socket(stream, Role::Client, Some(limits)).await;
    Ok(Tunnel { socket, taken: 0 })
}

/// The connection to the tunnel service, which carries messages to the phone and back.
struct Tunnel<S> {
    socket: WebSocketStream<S>,
    /// Messages taken so far.
    taken: u32,
}

impl<S: AsyncRead + AsyncWrite + Unpin> Tunnel<S> {
    async fn send_raw(&mut self, message: Vec<u8>) -> Result<(), PasskeyError> {
        self.socket.send(Message::Binary(message.into())).await.map_err(|_| PasskeyError::Disconnected)
    }

    async fn receive_raw(&mut self) -> Result<Vec<u8>, PasskeyError> {
        loop {
            self.taken += 1;
            if self.taken > MAX_MESSAGES {
                return Err(PasskeyError::Failed);
            }
            match self.socket.next().await {
                Some(Ok(Message::Binary(message))) => return Ok(message.into()),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Text(_) | Message::Frame(_))) => return Err(PasskeyError::Failed),
                Some(Ok(Message::Close(why))) => {
                    log::warn!("[passkey] connection closed, code {:?}", why.map(|why| u16::from(why.code)));
                    return Err(PasskeyError::Disconnected);
                }
                Some(Err(error)) => {
                    log::warn!("[passkey] connection lost: {error}");
                    return Err(PasskeyError::Disconnected);
                }
                None => return Err(PasskeyError::Disconnected),
            }
        }
    }

    async fn send(&mut self, channel: &mut Channel, plain: &[u8]) -> Result<(), PasskeyError> {
        let sealed = channel.seal(plain)?;
        self.send_raw(sealed).await
    }

    /// The next message, decrypted where it arrived: the only plain copy, wiped when dropped.
    async fn receive(&mut self, channel: &mut Channel) -> Result<Zeroizing<Vec<u8>>, PasskeyError> {
        let mut message = Zeroizing::new(self.receive_raw().await?);
        channel.open(&mut message)?;
        Ok(message)
    }

    async fn greet(&mut self, identity: SecretKey, psk: &[u8; 32]) -> Result<Channel, PasskeyError> {
        let (handshake, first) = Handshake::new(identity, new_key(), psk)?;
        self.send_raw(first).await?;
        Ok(handshake.finish(&self.receive_raw().await?)?)
    }

    /// Hears from the phone what it can do, sends the request and waits for the user to confirm it there.
    async fn converse(
        &mut self,
        channel: &mut Channel,
        request: &Request,
        tell: &impl Fn(Stage),
    ) -> Result<Answer, PasskeyError> {
        let hello = timeout(HANDSHAKE_WAIT, self.receive(channel)).await.map_err(|_| PasskeyError::Disconnected)??;
        ctap::check_phone(&hello)?;
        self.send(channel, &[&[CTAP], request.message()].concat()).await?;
        tell(Stage::Confirm { seconds: CONFIRM_WAIT.as_secs() as u32 });
        let answer = async {
            loop {
                let message = self.receive(channel).await?;
                match message.split_first() {
                    Some((&CTAP, answer)) => return request.check(answer),
                    // What it takes to skip the QR code next time, which the code said is not wanted.
                    Some((&UPDATE, _)) => {}
                    _ => return Err(PasskeyError::Failed),
                }
            }
        };
        timeout(CONFIRM_WAIT, answer).await.unwrap_or(Err(PasskeyError::Expired))
    }
}
