//! The backpack's format: a sealed copy of a profile's history, the same bytes on the
//! server (`mail::packs`) and in a file the user keeps (a USB stick).
//!
//! **Layout.** Whole chunks of [`CHUNK`] bytes. The first begins with the header: magic (8) ‖ version (2, big-endian) ‖
//! what opens it (1: `0` the 24 words, `1` also the secret of a pairing) ‖ when it was made (8, big-endian, Unix
//! seconds on its maker's clock) ‖ salt (32) ‖ key commitment (32). The rest of each chunk is ChaCha20-Poly1305: its
//! nonce is the chunk's number and whether it is the last (so none can be taken away, added or moved), its associated
//! data the header. So the date is sealed with the rest: a server that keeps an old pack cannot pass it
//! for a later one, and [`Reader::made_at`] is the date to show, not the server's.
//!
//! **Key.** `HKDF-SHA256(salt, seed ‖ pairing secret)`, a new one for every pack. The commitment comes from the same
//! place and is checked before anything is opened: ChaCha20-Poly1305 alone would let one ciphertext open under two
//! keys, and it tells a pack of other words from a damaged one.
//!
//! **Inside**, records: type (1) ‖ length of its fields (4) ‖ length of its content (4) ‖ fields (JSON) ‖ content. Type
//! `0` ends the pack; zeros fill it up, to a number of chunks that says its size only roughly ([`padded`]). A type this
//! version does not know is skipped, so a later one can add to it without changing the version.

use std::io::{self, Read, Write};

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use crate::crypto::random_bytes;

/// Bytes of each chunk (`PACK_CHUNK_BYTES` on the server).
pub const CHUNK: usize = 262_144;
const MAGIC: &[u8; 8] = b"NMPACK\r\n";
const VERSION: u16 = 2;
const HEADER: usize = 8 + 2 + 1 + 8 + 32 + 32;
const MADE_AT: std::ops::Range<usize> = 11..19;
const SALT: std::ops::Range<usize> = 19..51;
const COMMITMENT: std::ops::Range<usize> = 51..83;
const TAG: usize = 16;
const RECORD_HEADER: usize = 1 + 4 + 4;
const END: u8 = 0;
/// Longest fields and content of a record: more than any mail the app keeps (25 MiB, twice while its sender is checked).
const MAX_FIELDS: usize = 1 << 20;
const MAX_CONTENT: usize = 64 << 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackError {
    /// Not a backpack at all.
    NotAPack,
    /// Made by a later version of the app.
    Newer,
    /// Made by an earlier version of the app, in a format this one no longer opens.
    Older,
    /// Of another profile (other 24 words), or of a pairing this is not.
    OtherProfile,
    /// Cut, changed or badly formed.
    Damaged,
    /// The disk failed.
    Io,
}

impl From<io::Error> for PackError {
    fn from(_: io::Error) -> Self {
        Self::Io
    }
}

/// What opens a pack: the profile's seed (`KeyManager::packs_seed`) and, in a pairing, the secret only its two devices
/// have.
pub struct PackKey {
    seed: Zeroizing<[u8; 32]>,
    pairing: Option<Zeroizing<[u8; 32]>>,
}

impl PackKey {
    pub fn new(seed: &[u8; 32], pairing: Option<Zeroizing<[u8; 32]>>) -> Self {
        Self { seed: Zeroizing::new(*seed), pairing }
    }

    /// The cipher and the commitment for `salt`.
    fn derive(&self, salt: &[u8]) -> (ChaCha20Poly1305, [u8; 32]) {
        let mut secret = Zeroizing::new(self.seed.to_vec());
        if let Some(pairing) = &self.pairing {
            secret.reserve_exact(32);
            secret.extend_from_slice(pairing.as_ref());
        }
        let kdf = Hkdf::<Sha256>::new(Some(salt), &secret);
        let mut key = Zeroizing::new([0u8; 32]);
        let mut commitment = [0u8; 32];
        kdf.expand(b"nightmail/pack/v1/key", key.as_mut()).expect("32 bytes");
        kdf.expand(b"nightmail/pack/v1/commitment", &mut commitment).expect("32 bytes");
        (ChaCha20Poly1305::new(Key::from_slice(key.as_ref())), commitment)
    }
}

fn nonce(number: u64, last: bool) -> Nonce {
    let mut nonce = [0u8; 12];
    nonce[..8].copy_from_slice(&number.to_be_bytes());
    nonce[11] = u8::from(last);
    nonce.into()
}

/// Padmé: the number of chunks a pack of `chunks` is filled up to, at most 12% more, so that its size says little of
/// what it holds. Never past the next power of two.
pub fn padded(chunks: u64) -> u64 {
    if chunks < 2 {
        return chunks;
    }
    let exponent = chunks.ilog2();
    let dropped = exponent.saturating_sub(exponent.ilog2() + 1);
    let mask = (1u64 << dropped) - 1;
    (chunks + mask) & !mask
}

/// The length of a pack whose records hold these bytes of fields and content each.
pub fn sealed_length(records: impl IntoIterator<Item = usize>) -> u64 {
    let inside: u64 = records.into_iter().map(|bytes| (RECORD_HEADER + bytes) as u64).sum();
    let chunks = (HEADER as u64 + inside + 1).div_ceil((CHUNK - TAG) as u64);
    padded(chunks) * CHUNK as u64
}

/// Writes a pack to `out`, chunk by chunk.
pub struct Writer<W: Write> {
    out: W,
    cipher: ChaCha20Poly1305,
    header: [u8; HEADER],
    /// The plaintext of the chunk being filled.
    plain: Zeroizing<Vec<u8>>,
    number: u64,
}

impl<W: Write> Writer<W> {
    /// `made_at`: now (Unix seconds), sealed in the header.
    pub fn new(mut out: W, key: &PackKey, made_at: i64) -> Result<Self, PackError> {
        let salt: [u8; 32] = random_bytes();
        let (cipher, commitment) = key.derive(&salt);
        let mut header = [0u8; HEADER];
        header[..8].copy_from_slice(MAGIC);
        header[8..10].copy_from_slice(&VERSION.to_be_bytes());
        header[10] = u8::from(key.pairing.is_some());
        header[MADE_AT].copy_from_slice(&made_at.to_be_bytes());
        header[SALT].copy_from_slice(&salt);
        header[COMMITMENT].copy_from_slice(&commitment);
        out.write_all(&header)?;
        Ok(Self { out, cipher, header, plain: Zeroizing::new(Vec::with_capacity(CHUNK)), number: 0 })
    }

    fn room(&self) -> usize {
        CHUNK - TAG - if self.number == 0 { HEADER } else { 0 }
    }

    fn seal(&mut self, last: bool) -> Result<(), PackError> {
        let tag = self
            .cipher
            .encrypt_in_place_detached(&nonce(self.number, last), &self.header, self.plain.as_mut_slice())
            .map_err(|_| PackError::Damaged)?;
        self.out.write_all(&self.plain)?;
        self.out.write_all(&tag)?;
        self.plain.clear();
        self.number += 1;
        Ok(())
    }

    fn put(&mut self, mut bytes: &[u8]) -> Result<(), PackError> {
        while !bytes.is_empty() {
            // A full chunk is sealed only when more follows: the last one must say it is.
            if self.plain.len() == self.room() {
                self.seal(false)?;
            }
            let (now, later) = bytes.split_at(bytes.len().min(self.room() - self.plain.len()));
            self.plain.extend_from_slice(now);
            bytes = later;
        }
        Ok(())
    }

    /// One record (`kind` other than 0).
    pub fn record(&mut self, kind: u8, fields: &[u8], content: &[u8]) -> Result<(), PackError> {
        if kind == END || fields.len() > MAX_FIELDS || content.len() > MAX_CONTENT {
            return Err(PackError::Damaged);
        }
        let mut head = [0u8; RECORD_HEADER];
        head[0] = kind;
        head[1..5].copy_from_slice(&(fields.len() as u32).to_be_bytes());
        head[5..9].copy_from_slice(&(content.len() as u32).to_be_bytes());
        self.put(&head)?;
        self.put(fields)?;
        self.put(content)
    }

    /// Ends the pack and fills it up. What it was written to, and its number of chunks.
    pub fn finish(mut self) -> Result<(W, u64), PackError> {
        self.put(&[END])?;
        let total = padded(self.number + 1);
        while self.number < total {
            let room = self.room();
            self.plain.resize(room, 0);
            self.seal(self.number + 1 == total)?;
        }
        self.out.flush()?;
        Ok((self.out, total))
    }
}

/// One record of a pack. Its debug form says nothing of what it holds.
pub struct Record {
    pub kind: u8,
    pub fields: Zeroizing<Vec<u8>>,
    pub content: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Record({})", self.kind)
    }
}

/// Reads a pack from `input`, chunk by chunk; every byte it gives has been checked.
pub struct Reader<R: Read> {
    input: R,
    cipher: ChaCha20Poly1305,
    header: [u8; HEADER],
    /// The next chunk, still sealed; empty once there is none.
    next: Vec<u8>,
    plain: Zeroizing<Vec<u8>>,
    at: usize,
    number: u64,
    ended: bool,
}

/// Fills `buffer` or reaches the end: how many bytes came.
fn fill(input: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match input.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(filled)
}

impl<R: Read> Reader<R> {
    pub fn new(mut input: R, key: &PackKey) -> Result<Self, PackError> {
        let mut header = [0u8; HEADER];
        let read = fill(&mut input, &mut header)?;
        if read < 8 || header[..8] != MAGIC[..] {
            return Err(PackError::NotAPack);
        }
        if read < HEADER {
            return Err(PackError::Damaged);
        }
        match u16::from_be_bytes([header[8], header[9]]) {
            VERSION => {}
            version if version < VERSION => return Err(PackError::Older),
            _ => return Err(PackError::Newer),
        }
        let (cipher, commitment) = key.derive(&header[SALT]);
        if header[10] != u8::from(key.pairing.is_some()) || header[COMMITMENT] != commitment {
            return Err(PackError::OtherProfile);
        }
        let mut reader = Self {
            input,
            cipher,
            header,
            next: Vec::new(),
            plain: Zeroizing::new(Vec::new()),
            at: 0,
            number: 0,
            ended: false,
        };
        reader.fetch(CHUNK - HEADER)?;
        // The first chunk at once: it vouches for the header, and so for the date in it.
        reader.open()?;
        Ok(reader)
    }

    /// When the pack was made (Unix seconds, its maker's clock), as sealed in it.
    pub fn made_at(&self) -> i64 {
        i64::from_be_bytes(self.header[MADE_AT].try_into().expect("8 bytes"))
    }

    fn fetch(&mut self, length: usize) -> Result<(), PackError> {
        self.next.resize(length, 0);
        match fill(&mut self.input, &mut self.next)? {
            0 => self.next.clear(),
            n if n == length => {}
            _ => return Err(PackError::Damaged),
        }
        Ok(())
    }

    /// Opens the next chunk into `plain`.
    fn open(&mut self) -> Result<(), PackError> {
        let mut sealed = Zeroizing::new(std::mem::take(&mut self.next));
        let body = sealed.len().checked_sub(TAG).ok_or(PackError::Damaged)?;
        self.fetch(CHUNK)?;
        let tag = *Tag::from_slice(&sealed[body..]);
        sealed.truncate(body);
        self.cipher
            .decrypt_in_place_detached(
                &nonce(self.number, self.next.is_empty()),
                &self.header,
                sealed.as_mut_slice(),
                &tag,
            )
            .map_err(|_| PackError::Damaged)?;
        self.plain = sealed;
        self.at = 0;
        self.number += 1;
        Ok(())
    }

    fn take(&mut self, length: usize) -> Result<Zeroizing<Vec<u8>>, PackError> {
        let mut out = Zeroizing::new(Vec::with_capacity(length));
        while out.len() < length {
            if self.at == self.plain.len() {
                self.open()?;
            }
            let n = (length - out.len()).min(self.plain.len() - self.at);
            out.extend_from_slice(&self.plain[self.at..self.at + n]);
            self.at += n;
        }
        Ok(out)
    }

    /// The next record; `None` at the end, once every chunk has been checked to the last.
    pub fn record(&mut self) -> Result<Option<Record>, PackError> {
        if self.ended {
            return Ok(None);
        }
        let kind = self.take(1)?[0];
        if kind == END {
            while !self.next.is_empty() {
                self.open()?;
            }
            self.ended = true;
            return Ok(None);
        }
        let head = self.take(RECORD_HEADER - 1)?;
        let length = |at: usize| u32::from_be_bytes(head[at..at + 4].try_into().expect("4 bytes")) as usize;
        let (fields, content) = (length(0), length(4));
        if fields > MAX_FIELDS || content > MAX_CONTENT {
            return Err(PackError::Damaged);
        }
        Ok(Some(Record { kind, fields: self.take(fields)?, content: self.take(content)? }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MADE: i64 = 1_797_000_000;

    fn key(byte: u8) -> PackKey {
        PackKey::new(&[byte; 32], None)
    }

    fn pack(key: &PackKey, contents: &[usize]) -> Vec<u8> {
        let mut writer = Writer::new(Vec::new(), key, MADE).unwrap();
        for (n, &length) in contents.iter().enumerate() {
            writer.record(1, format!("{n}").as_bytes(), &vec![n as u8; length]).unwrap();
        }
        let (bytes, chunks) = writer.finish().unwrap();
        assert_eq!(bytes.len() as u64, chunks * CHUNK as u64, "whole chunks");
        bytes
    }

    fn read(bytes: &[u8], key: &PackKey) -> Result<Vec<usize>, PackError> {
        let mut reader = Reader::new(bytes, key)?;
        let mut lengths = Vec::new();
        while let Some(record) = reader.record()? {
            assert!(record.content.iter().all(|&b| b == lengths.len() as u8));
            lengths.push(record.content.len());
        }
        assert!(reader.record()?.is_none());
        Ok(lengths)
    }

    #[test]
    fn a_pack_opens_with_its_words_whatever_its_size() {
        // Around the edges of the first and the second chunk too.
        let first = CHUNK - TAG - HEADER - RECORD_HEADER - 1;
        for contents in [vec![], vec![0], vec![first - 1], vec![first], vec![first + 1], vec![first + CHUNK - TAG], vec![10, 900_000, 3]] {
            let bytes = pack(&key(1), &contents);
            assert_eq!(read(&bytes, &key(1)).unwrap(), contents);
        }
    }

    #[test]
    fn another_profile_a_newer_version_and_any_change_are_told_apart() {
        let bytes = pack(&key(1), &[600_000]);
        assert_eq!(bytes.len(), 3 * CHUNK);
        assert_eq!(read(&bytes, &key(2)), Err(PackError::OtherProfile));
        let paired = PackKey::new(&[1; 32], Some(Zeroizing::new([7; 32])));
        assert_eq!(read(&bytes, &paired), Err(PackError::OtherProfile));
        assert_eq!(read(&pack(&paired, &[5]), &key(1)), Err(PackError::OtherProfile));
        assert_eq!(read(&pack(&paired, &[5]), &paired), Ok(vec![5]));
        assert_eq!(read(b"hello, this is no backpack", &key(1)), Err(PackError::NotAPack));
        assert_eq!(read(b"", &key(1)), Err(PackError::NotAPack));
        assert_eq!(read(&bytes[..40], &key(1)), Err(PackError::Damaged));
        let mut newer = bytes.clone();
        newer[9] = 3;
        assert_eq!(read(&newer, &key(1)), Err(PackError::Newer));
        // One of the format before is told as what it is, not as a newer one.
        let mut older = bytes.clone();
        older[9] = 1;
        assert_eq!(read(&older, &key(1)), Err(PackError::Older));
        for at in [HEADER, CHUNK - 1, CHUNK + 5, bytes.len() - 1] {
            let mut changed = bytes.clone();
            changed[at] ^= 1;
            assert_eq!(read(&changed, &key(1)), Err(PackError::Damaged), "byte {at}");
        }
        // Cut at a chunk, or with two of them swapped.
        assert_eq!(read(&bytes[..2 * CHUNK], &key(1)), Err(PackError::Damaged));
        assert_eq!(read(&bytes[..CHUNK + 9], &key(1)), Err(PackError::Damaged));
        let swapped = [&bytes[..CHUNK], &bytes[2 * CHUNK..], &bytes[CHUNK..2 * CHUNK]].concat();
        assert_eq!(read(&swapped, &key(1)), Err(PackError::Damaged));
        assert_eq!(read(&[&bytes[..], &bytes[CHUNK..2 * CHUNK]].concat(), &key(1)), Err(PackError::Damaged));
    }

    /// The date a pack was made is sealed in it.
    #[test]
    fn the_date_it_was_made_is_sealed_in_it() {
        let bytes = pack(&key(1), &[10]);
        assert_eq!(Reader::new(&bytes[..], &key(1)).unwrap().made_at(), MADE);
        // Any other date in the header: the pack does not open at all.
        for at in MADE_AT {
            let mut changed = bytes.clone();
            changed[at] ^= 1;
            assert_eq!(Reader::new(&changed[..], &key(1)).err(), Some(PackError::Damaged), "byte {at}");
        }
    }

    #[test]
    fn the_size_is_rounded_up_a_little_and_never_past_a_power_of_two() {
        assert_eq!([0, 1, 2, 3, 8, 9, 17, 1000, 1024].map(padded), [0, 1, 2, 3, 8, 10, 18, 1024, 1024]);
        for n in 1..5000u64 {
            let p = padded(n);
            assert!(p >= n && p * 100 <= n * 112 + 100 && p <= n.next_power_of_two(), "{n} -> {p}");
        }
    }
}
