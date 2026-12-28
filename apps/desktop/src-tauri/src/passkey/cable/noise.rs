// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. See LICENSE-MPL-2.0.md in this
// folder. From webauthn-authenticator-rs, with changes: see CHANGES.md.

//! The encrypted channel with the phone: Noise `KNpsk0` with P-256, AES-256-GCM and SHA-256, on the computer's side.
//!
//! The tunnel service relays the messages and can read none of them: the keys come from the secret of the QR code and
//! from the advert, which only travels over Bluetooth.
//!
//! Messages are encrypted and decrypted in place, in the caller's buffer: no copy of the plain text is left behind.

use aes_gcm::aead::{AeadInPlace, KeyInit};
use aes_gcm::{Aes256Gcm, Tag};
use p256::ecdh::diffie_hellman;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use p256::{PublicKey, SecretKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::Broken;
use super::advert::hkdf_sha256;

const PROTOCOL: &[u8; 32] = b"Noise_KNpsk0_P256_AESGCM_SHA256\0";
/// An uncompressed P-256 point.
const POINT: usize = 65;
const TAG: usize = 16;
/// Messages are padded to a multiple of this, so their length says little.
const PADDING: usize = 32;
/// Messages allowed each way before the channel gives up.
const MAX_COUNTER: u32 = (1 << 24) - 1;

type Key = Zeroizing<[u8; 32]>;

fn nonce(counter: u32) -> [u8; 12] {
    let mut nonce = [0; 12];
    nonce[8..].copy_from_slice(&counter.to_be_bytes());
    nonce
}

/// Encrypts `data` in place and appends the tag.
fn seal(key: &Key, counter: u32, aad: &[u8], data: &mut Vec<u8>) -> Result<(), Broken> {
    let cipher = Aes256Gcm::new((&**key).into());
    let tag = cipher.encrypt_in_place_detached(&nonce(counter).into(), aad, data).map_err(|_| Broken("encryption"))?;
    data.extend_from_slice(&tag);
    Ok(())
}

/// Decrypts `data` in place and says how long the message is.
fn open(key: &Key, counter: u32, aad: &[u8], data: &mut [u8]) -> Result<usize, Broken> {
    let length = data.len().checked_sub(TAG).ok_or(Broken("short message"))?;
    let (body, tag) = data.split_at_mut(length);
    Aes256Gcm::new((&**key).into())
        .decrypt_in_place_detached(&nonce(counter).into(), aad, body, Tag::from_slice(tag))
        .map_err(|_| Broken("decryption"))?;
    Ok(length)
}

fn shared_secret(ours: &SecretKey, theirs: &PublicKey) -> Key {
    let scalar = Zeroizing::new(ours.to_nonzero_scalar());
    let shared = diffie_hellman(&*scalar, theirs.as_affine());
    let mut key = Key::default();
    key.copy_from_slice(shared.raw_secret_bytes());
    key
}

/// The state both sides mix the same values into. In this pattern each key encrypts one message at most, so the
/// handshake's counter is always 0.
struct Symmetric {
    chaining: Key,
    hash: [u8; 32],
    key: Key,
}

impl Symmetric {
    fn new(identity: &PublicKey, psk: &[u8; 32]) -> Result<Self, Broken> {
        let mut state = Self { chaining: Zeroizing::new(*PROTOCOL), hash: *PROTOCOL, key: Key::default() };
        state.mix_hash(&[1]);
        state.mix_hash(identity.to_encoded_point(false).as_bytes());
        let mut out = Zeroizing::new([0u8; 96]);
        hkdf_sha256(&*state.chaining, psk, &[], &mut *out)?;
        state.chaining.copy_from_slice(&out[..32]);
        state.mix_hash(&out[32..64]);
        state.key.copy_from_slice(&out[64..]);
        Ok(state)
    }

    fn mix_hash(&mut self, data: &[u8]) {
        self.hash = Sha256::new().chain_update(self.hash).chain_update(data).finalize().into();
    }

    fn mix_key(&mut self, ikm: &[u8]) -> Result<(), Broken> {
        let mut out = Zeroizing::new([0u8; 64]);
        hkdf_sha256(&*self.chaining, ikm, &[], &mut *out)?;
        self.chaining.copy_from_slice(&out[..32]);
        self.key.copy_from_slice(&out[32..]);
        Ok(())
    }

    fn mix_point(&mut self, point: &[u8]) -> Result<(), Broken> {
        self.mix_hash(point);
        self.mix_key(point)
    }

    /// The tag of an empty message, which proves that both sides are here with the same state.
    fn seal_nothing(&mut self) -> Result<Vec<u8>, Broken> {
        let mut tag = Vec::with_capacity(TAG);
        seal(&self.key, 0, &self.hash, &mut tag)?;
        self.mix_hash(&tag);
        Ok(tag)
    }

    fn open_nothing(&mut self, tag: &[u8]) -> Result<(), Broken> {
        // The length is checked before: a longer message would mean data where there can be none.
        let mut message = <[u8; TAG]>::try_from(tag).map_err(|_| Broken("handshake length"))?;
        open(&self.key, 0, &self.hash, &mut message)?;
        self.mix_hash(tag);
        Ok(())
    }

    /// The keys of the channel: computer to phone, and phone to computer.
    fn split(&self) -> Result<(Key, Key), Broken> {
        let mut out = Zeroizing::new([0u8; 64]);
        hkdf_sha256(&*self.chaining, &[], &[], &mut *out)?;
        let (mut to_phone, mut to_computer) = (Key::default(), Key::default());
        to_phone.copy_from_slice(&out[..32]);
        to_computer.copy_from_slice(&out[32..]);
        Ok((to_phone, to_computer))
    }
}

/// A handshake waiting for the phone's answer.
pub struct Handshake {
    state: Symmetric,
    identity: SecretKey,
    ephemeral: SecretKey,
}

impl Handshake {
    /// `identity` is the key whose public half is in the QR code. Also gives the first message, for the phone.
    pub fn new(identity: SecretKey, ephemeral: SecretKey, psk: &[u8; 32]) -> Result<(Self, Vec<u8>), Broken> {
        let mut state = Symmetric::new(&identity.public_key(), psk)?;
        let mut message = ephemeral.public_key().to_encoded_point(false).as_bytes().to_vec();
        state.mix_point(&message)?;
        message.extend(state.seal_nothing()?);
        Ok((Self { state, identity, ephemeral }, message))
    }

    /// The channel, if the answer comes from a phone that read this QR code and sent the advert heard over Bluetooth.
    pub fn finish(mut self, answer: &[u8]) -> Result<Channel, Broken> {
        let (point, tag) = answer.split_at_checked(POINT).ok_or(Broken("handshake length"))?;
        // Also checks that the point is on the curve.
        let phone = PublicKey::from_sec1_bytes(point).map_err(|_| Broken("phone key"))?;
        self.state.mix_point(point)?;
        self.state.mix_key(&*shared_secret(&self.ephemeral, &phone))?;
        self.state.mix_key(&*shared_secret(&self.identity, &phone))?;
        self.state.open_nothing(tag)?;
        let (write, read) = self.state.split()?;
        Ok(Channel::new(write, read))
    }
}

/// One direction of the channel.
struct Direction {
    key: Key,
    counter: u32,
}

impl Direction {
    /// The counter of the next message.
    fn next(&mut self) -> Result<u32, Broken> {
        let now = self.counter;
        if now > MAX_COUNTER {
            return Err(Broken("too many messages"));
        }
        self.counter += 1;
        Ok(now)
    }
}

/// Encrypted messages in both directions.
pub struct Channel {
    write: Direction,
    read: Direction,
}

impl Channel {
    fn new(write: Key, read: Key) -> Self {
        Self { write: Direction { key: write, counter: 0 }, read: Direction { key: read, counter: 0 } }
    }

    /// `plain`, padded and encrypted.
    pub fn seal(&mut self, plain: &[u8]) -> Result<Vec<u8>, Broken> {
        // Room for everything from the start: growing would leave copies of the plain text.
        let padding = PADDING - plain.len() % PADDING;
        let mut data = Vec::with_capacity(plain.len() + padding + TAG);
        data.extend_from_slice(plain);
        data.resize(plain.len() + padding - 1, 0);
        data.push((padding - 1) as u8);
        let counter = self.write.next()?;
        seal(&self.write.key, counter, &[], &mut data)?;
        Ok(data)
    }

    /// Decrypts `data` in place and leaves only the message in it.
    pub fn open(&mut self, data: &mut Zeroizing<Vec<u8>>) -> Result<(), Broken> {
        let counter = self.read.next()?;
        let length = open(&self.read.key, counter, &[], data)?;
        let padding = usize::from(*data[..length].last().ok_or(Broken("empty message"))?) + 1;
        data.truncate(length.checked_sub(padding).ok_or(Broken("padding"))?);
        Ok(())
    }
}

/// The phone's side, for tests.
#[cfg(test)]
pub mod phone {
    use super::*;

    /// Answers the computer's first message: the phone's own message and its end of the channel.
    pub fn answer(
        identity: &PublicKey,
        ephemeral: SecretKey,
        psk: &[u8; 32],
        first: &[u8],
    ) -> Result<(Vec<u8>, Channel), Broken> {
        let mut state = Symmetric::new(identity, psk)?;
        let (point, tag) = first.split_at_checked(POINT).ok_or(Broken("handshake length"))?;
        let computer = PublicKey::from_sec1_bytes(point).map_err(|_| Broken("computer key"))?;
        state.mix_point(point)?;
        state.open_nothing(tag)?;
        let mut message = ephemeral.public_key().to_encoded_point(false).as_bytes().to_vec();
        state.mix_point(&message)?;
        state.mix_key(&*shared_secret(&ephemeral, &computer))?;
        state.mix_key(&*shared_secret(&ephemeral, identity))?;
        message.extend(state.seal_nothing()?);
        let (to_phone, to_computer) = state.split()?;
        Ok((message, Channel::new(to_computer, to_phone)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(byte: u8) -> SecretKey {
        SecretKey::from_slice(&[byte; 32]).unwrap()
    }

    /// A handshake with the phone's answer to it.
    fn handshake(psk_of_phone: u8) -> (Handshake, Result<(Vec<u8>, Channel), Broken>) {
        let (ours, first) = Handshake::new(key(1), key(2), &[7; 32]).unwrap();
        (ours, phone::answer(&key(1).public_key(), key(3), &[psk_of_phone; 32], &first))
    }

    fn channel() -> (Channel, Channel) {
        let (ours, phone) = handshake(7);
        let (answer, theirs) = phone.unwrap();
        (ours.finish(&answer).unwrap(), theirs)
    }

    /// A message written by another implementation, with its keys (`construction`, in the original).
    #[test]
    fn a_known_message() {
        let write = hex::decode("1fba3cce17622c68268d9f75b5a8a3351b517f096fb5e294941af7e3a6a8d6e1").unwrap();
        let plain = hex::decode(concat!(
            "0101a60158203889285c8c6323950ced074984f9f9463bc1739bb621a9e5f1ee8dd9393ba28002a262696478187765626175",
            "74686e2e6669727374796561722e69642e6175646e616d657818776562617574686e2e6669727374796561722e69642e6175",
            "03a362696450d6d7aa298fe84a06aaded7e49d900a62646e616d6561616b646973706c61794e616d6561610482a263616c67",
            "2664747970656a7075626c69632d6b6579a263616c6739010064747970656a7075626c69632d6b65790581a2626964440001",
            "020364747970656a7075626c69632d6b657907a1627576f5"
        ))
        .unwrap();
        let sealed = hex::decode(concat!(
            "5062cf34571e0827a7c0207f7c00184567d613eab0da080ad042d80664c59df7b01a13db17fd277575ccff53b6a34fdb4fbc",
            "f832f3d360f8e5a7daee7f265a9253a904d6ebff2f9370d35536d8bf054830aaadffb996b420b2b3170ac80a83796823ed3c",
            "284b177c23400ca0124d6a68263d39783cfef0273fdf3bfcfa0a6c33df319b126f6e8290d22c4cd32a7a978856ba2273d1be",
            "1c0a291e5ee197416aa0f7a104e4d0ac582b708482326d5ff0f1768c1416d016b1f89242e70e80312fe6b6d4029a40ada374",
            "b31e7d66fac3ba7283944b9b60da4b98f67804095fd39cd1d45d75c93d2d86cbfc21616f9f1a576ccf8c862ee185125fc1ed",
            "7ed2486e2c5fbfc39c919597dd86c338e7df553d51e8"
        ))
        .unwrap();
        let write: Key = Zeroizing::new(write.try_into().unwrap());
        let mut ours = Channel::new(write.clone(), Key::default());
        assert_eq!(ours.seal(&plain).unwrap(), sealed);
        let mut theirs = Channel::new(Key::default(), write);
        let mut data = Zeroizing::new(sealed);
        theirs.open(&mut data).unwrap();
        assert_eq!(*data, plain);
    }

    #[test]
    fn messages_of_every_length_go_both_ways() {
        let (mut ours, mut theirs) = channel();
        for length in 0..100 {
            let plain = vec![0xff; length];
            for ours_writes in [true, false] {
                let (from, to) = if ours_writes { (&mut ours, &mut theirs) } else { (&mut theirs, &mut ours) };
                let mut data = Zeroizing::new(from.seal(&plain).unwrap());
                assert_eq!(data.len() % PADDING, TAG);
                to.open(&mut data).unwrap();
                assert_eq!(*data, plain);
            }
        }
    }

    #[test]
    fn a_phone_that_did_not_hear_the_same_advert_is_refused() {
        // The phone already refuses the first message.
        assert!(handshake(8).1.is_err());
        // And an answer made for another handshake is refused here.
        let (_, answer) = handshake(7);
        let answer = answer.unwrap().0;
        let (other, _) = Handshake::new(key(1), key(4), &[7; 32]).unwrap();
        assert_eq!(other.finish(&answer).err(), Some(Broken("decryption")));
    }

    #[test]
    fn a_broken_handshake_is_an_error() {
        let answer = handshake(7).1.unwrap().0;
        assert_eq!(answer.len(), POINT + TAG);
        for length in 0..answer.len() {
            assert!(handshake(7).0.finish(&answer[..length]).is_err(), "{length}");
        }
        assert!(handshake(7).0.finish(&[&answer[..], &[0]].concat()).is_err());
        for byte in 0..answer.len() {
            let mut answer = answer.clone();
            answer[byte] ^= 1;
            assert!(handshake(7).0.finish(&answer).is_err(), "{byte}");
        }
        // The point at infinity and a point off the curve.
        assert!(handshake(7).0.finish(&[0; POINT + TAG]).is_err());
        assert!(handshake(7).0.finish(&[4; POINT + TAG]).is_err());
    }

    #[test]
    fn a_broken_message_is_an_error() {
        for length in 0..200 {
            assert!(channel().0.open(&mut Zeroizing::new(vec![0; length])).is_err());
        }
        let (mut ours, mut theirs) = channel();
        let sealed = theirs.seal(b"hello").unwrap();
        for byte in 0..sealed.len() {
            let mut data = sealed.clone();
            data[byte] ^= 1;
            assert!(channel().0.open(&mut Zeroizing::new(data)).is_err(), "{byte}");
        }
        // Good once, never again.
        ours.open(&mut Zeroizing::new(sealed.clone())).unwrap();
        assert!(ours.open(&mut Zeroizing::new(sealed)).is_err());
    }

    #[test]
    fn padding_longer_than_the_message_is_an_error() {
        let (mut ours, theirs) = channel();
        let mut data = vec![0xff; PADDING];
        seal(&theirs.write.key, 0, &[], &mut data).unwrap();
        assert_eq!(ours.open(&mut Zeroizing::new(data)), Err(Broken("padding")));
        let mut nothing = Vec::new();
        seal(&theirs.write.key, 1, &[], &mut nothing).unwrap();
        assert_eq!(ours.open(&mut Zeroizing::new(nothing)), Err(Broken("empty message")));
    }

    #[test]
    fn the_counter_never_wraps() {
        let (mut ours, _) = channel();
        ours.write.counter = MAX_COUNTER;
        ours.seal(b"last").unwrap();
        assert_eq!(ours.seal(b"one more").err(), Some(Broken("too many messages")));
    }
}
