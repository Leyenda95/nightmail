//! Parcels: the mail too long for the boxes of a conversation (`mail::channels`: more
//! than four, a long text or attachments, up to the 25 MiB a mail may be) goes sealed and in pieces to a store of the
//! server made for it (`apps/server/src/boxes/parcels.ts`), and through the conversation's boxes goes only a
//! **ticket**. Whoever reads the ticket works out where the pieces are and how to open them. This file is the format;
//! `mail::channels::parcels` is what the app does with it.
//!
//! **The ticket** (37 bytes, in one box like any short mail): version (1) ‖ seed (32, random, made for this one mail
//! and this one recipient) ‖ length of what is sealed (4, big-endian). Everything else comes from it:
//!
//! ```text
//! HKDF-SHA256(salt "nightmail/parcel/v1", seed)
//!   "key"                  the ChaCha20-Poly1305 key of this parcel, never used for another
//!   "commitment" ‖ i       the 32 bytes piece i begins with
//!   "erase" ‖ i            the secret that erases piece i
//! name of piece i  =  SHA-256("nightmail/parcel-name/v1" ‖ erase secret of i)
//! ```
//!
//! **A piece** is `commitment (32) ‖ ciphertext ‖ tag (16)`. Its nonce is its position; its associated data is the
//! format's name and version, its position, how many pieces there are and the length of the whole: a piece moved,
//! swapped with another's, taken from another parcel, or of a parcel cut short does not open. The key is used for one
//! parcel, so a position never repeats under it.
//!
//! **The commitment.** ChaCha20-Poly1305 alone lets one ciphertext open under two keys. Key and commitment come from
//! the same seed through a hash, and the commitment is compared before anything is opened: a piece opens under the
//! seed of its ticket or not at all. It is one per piece, not one per parcel: a value repeated in every piece would
//! tell the server which pieces go together.
//!
//! **Names.** To the server each piece is a name and bytes, and no two names share anything it can see: not the
//! ticket's box (the ticket is inside it, sealed), not a mailbox, not an address, no key and no signature. The name
//! is the hash of the piece's own erase secret, so showing that secret is the right to erase it, and it needs no
//! account. What the server *can* put together, by time and size alone: the pieces of a parcel go up within some
//! seconds of each other, all of the largest size but the last; they come down close together, after a box was read;
//! and they are erased together. On a quiet server that groups a parcel's pieces, tells its size to within a step and
//! points at the box written after them. It does not say whose they are. The app spreads the requests (random order,
//! random gaps, a Tor circuit each), which blurs it among other people's parcels and does not remove it.
//!
//! **Sizes.** A piece is one of [`PIECE_SIZES`], 32 KiB doubled up to 2 MiB. A parcel is as many pieces of 2 MiB as
//! it fills, and a last one filled with zeros up to the smallest size that holds what is left: its total says the
//! mail's length to within a step, never exactly, and at most twice what the last piece needed is sent for nothing.
//!
//! **Who may erase.** Whoever has the ticket: the app that made it, and every installation of the recipient that read
//! the conversation. The server asks nothing else. What the app *does* is narrower (`mail::channels::parcels`): a
//! reader erases a parcel only together with the box of its ticket, under the rule of that box (every installation
//! holds the mail, or a week has passed since the first download), and never one it could not open whole; a writer
//! erases only pieces whose ticket never went. A recipient who wanted the mail gone could always have dropped it; a
//! writer could always have taken its box back.
//!
//! **Versions.** The ticket's first byte. A reader that does not know it leaves the box alone: no mail, no receipt,
//! nothing erased.

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use crate::crypto::random_bytes;

/// The lengths a piece may have (`PIECE_SIZES` on the server).
pub const PIECE_SIZES: [usize; 7] = [32_768, 65_536, 131_072, 262_144, 524_288, 1_048_576, 2_097_152];
/// The largest piece: every piece of a parcel but the last.
pub const MAX_PIECE: usize = 2_097_152;
const COMMITMENT: usize = 32;
const TAG: usize = 16;
/// What a piece carries besides its part of the mail.
pub const PIECE_OVERHEAD: usize = COMMITMENT + TAG;
/// What a whole piece carries of the mail.
const FULL: usize = MAX_PIECE - PIECE_OVERHEAD;
/// Longest thing a parcel carries: above the longest mail with its wrapper.
pub const MAX_LENGTH: usize = 32 * 1024 * 1024;

const VERSION: u8 = 1;
const SEED: usize = 32;
/// Bytes of a ticket.
pub const TICKET_LENGTH: usize = 1 + SEED + 4;
const SALT: &[u8] = b"nightmail/parcel/v1";
const NAME_DOMAIN: &[u8] = b"nightmail/parcel-name/v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParcelError {
    /// Not a piece of this ticket, or not at this position: another length, another commitment.
    Foreign,
    /// Of this ticket, and changed on the way.
    Damaged,
}

/// Whether `proof` shows that the piece `name` was erased: what the server gives with its "gone". It is
/// the erase secret the name was made from, which only the two ends of the ticket could have shown. Without it a
/// "gone" is only the server's word.
pub fn erased(name: &[u8; 32], proof: &[u8]) -> bool {
    let made: [u8; 32] = Sha256::new().chain_update(NAME_DOMAIN).chain_update(proof).finalize().into();
    proof.len() == 32 && made == *name
}

/// What opens a parcel and finds its pieces.
#[derive(Clone)]
pub struct Ticket {
    seed: Zeroizing<[u8; SEED]>,
    length: u32,
}

/// Leaves the seed out of logs.
impl std::fmt::Debug for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Ticket(…)")
    }
}

fn smallest_size_for(bytes: usize) -> usize {
    PIECE_SIZES.into_iter().find(|size| size - PIECE_OVERHEAD >= bytes).unwrap_or(MAX_PIECE)
}

impl Ticket {
    /// A ticket, with a seed of its own, for a parcel of `length` bytes. `None`: nothing to carry, or too long.
    pub fn new(length: usize) -> Option<Self> {
        Self::with_seed(random_bytes(), length)
    }

    /// The ticket of `seed` for a parcel of `length` bytes (one begun before, to go on with it).
    pub fn with_seed(seed: [u8; SEED], length: usize) -> Option<Self> {
        let seed = Zeroizing::new(seed);
        (1..=MAX_LENGTH).contains(&length).then(|| Self { seed, length: u32::try_from(length).unwrap_or(u32::MAX) })
    }

    pub fn seed(&self) -> &[u8; SEED] {
        &self.seed
    }

    /// Bytes of what the parcel carries.
    pub fn length(&self) -> usize {
        self.length as usize
    }

    pub fn to_bytes(&self) -> Zeroizing<[u8; TICKET_LENGTH]> {
        let mut out = Zeroizing::new([0u8; TICKET_LENGTH]);
        out[0] = VERSION;
        out[1..=SEED].copy_from_slice(self.seed.as_ref());
        out[1 + SEED..].copy_from_slice(&self.length.to_be_bytes());
        out
    }

    /// `None`: not a ticket of a version this app knows, or of a length no parcel has.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let bytes: &[u8; TICKET_LENGTH] = bytes.try_into().ok()?;
        if bytes[0] != VERSION {
            return None;
        }
        let length = u32::from_be_bytes(bytes[1 + SEED..].try_into().ok()?);
        Self::with_seed(bytes[1..=SEED].try_into().ok()?, length as usize)
    }

    /// How many pieces the parcel has.
    pub fn pieces(&self) -> u32 {
        u32::try_from(self.length().div_ceil(FULL)).unwrap_or(u32::MAX)
    }

    /// The part of the mail piece `index` carries.
    fn span(&self, index: u32) -> std::ops::Range<usize> {
        let from = (index as usize).saturating_mul(FULL).min(self.length());
        from..(from + FULL).min(self.length())
    }

    /// Bytes of piece `index`, as it goes to the server.
    pub fn piece_size(&self, index: u32) -> usize {
        smallest_size_for(self.span(index).len())
    }

    /// Bytes of all the pieces together.
    #[cfg(test)]
    pub fn sealed_length(&self) -> usize {
        (0..self.pieces()).map(|index| self.piece_size(index)).sum()
    }

    fn expand(&self, label: &[u8], index: Option<u32>, out: &mut [u8]) {
        let index = index.map(u32::to_be_bytes);
        let info = [label, index.as_ref().map_or(&[][..], |index| &index[..])];
        Hkdf::<Sha256>::new(Some(SALT), self.seed.as_ref()).expand_multi_info(&info, out).expect("32 bytes");
    }

    fn cipher(&self) -> ChaCha20Poly1305 {
        let mut key = Zeroizing::new([0u8; 32]);
        self.expand(b"key", None, key.as_mut());
        ChaCha20Poly1305::new(Key::from_slice(key.as_ref()))
    }

    fn commitment(&self, index: u32) -> [u8; COMMITMENT] {
        let mut out = [0u8; COMMITMENT];
        self.expand(b"commitment", Some(index), &mut out);
        out
    }

    /// The secret that erases piece `index` from the server.
    pub fn erase_secret(&self, index: u32) -> Zeroizing<[u8; 32]> {
        let mut out = Zeroizing::new([0u8; 32]);
        self.expand(b"erase", Some(index), out.as_mut());
        out
    }

    /// The name piece `index` has on the server.
    pub fn name(&self, index: u32) -> [u8; 32] {
        Sha256::new().chain_update(NAME_DOMAIN).chain_update(self.erase_secret(index).as_ref()).finalize().into()
    }

    fn nonce(index: u32) -> Nonce {
        let mut nonce = [0u8; 12];
        nonce[8..].copy_from_slice(&index.to_be_bytes());
        nonce.into()
    }

    fn associated(&self, index: u32) -> Vec<u8> {
        [SALT, &[VERSION], &index.to_be_bytes(), &self.pieces().to_be_bytes(), &self.length.to_be_bytes()].concat()
    }

    /// Piece `index` of the parcel that carries `whole` (all of it: `self.length()` bytes). `None`: no such piece, or
    /// not the length this ticket was made for.
    pub fn seal_piece(&self, index: u32, whole: &[u8]) -> Option<Vec<u8>> {
        if whole.len() != self.length() || index >= self.pieces() {
            return None;
        }
        let part = &whole[self.span(index)];
        let size = self.piece_size(index);
        let mut piece = Vec::with_capacity(size);
        piece.extend_from_slice(&self.commitment(index));
        piece.extend_from_slice(part);
        piece.resize(size - TAG, 0);
        let tag = self
            .cipher()
            .encrypt_in_place_detached(&Self::nonce(index), &self.associated(index), &mut piece[COMMITMENT..])
            .ok()?;
        piece.extend_from_slice(&tag);
        Some(piece)
    }

    /// What piece `index` carries of the mail, if `piece` is that piece as it was sealed.
    pub fn open_piece(&self, index: u32, piece: &[u8]) -> Result<Zeroizing<Vec<u8>>, ParcelError> {
        if index >= self.pieces() || piece.len() != self.piece_size(index) {
            return Err(ParcelError::Foreign);
        }
        let (commitment, rest) = piece.split_at(COMMITMENT);
        // Not a secret: the server holds it.
        if commitment != self.commitment(index) {
            return Err(ParcelError::Foreign);
        }
        let (sealed, tag) = rest.split_at(rest.len() - TAG);
        let mut plain = Zeroizing::new(sealed.to_vec());
        self.cipher()
            .decrypt_in_place_detached(&Self::nonce(index), &self.associated(index), &mut plain, Tag::from_slice(tag))
            .map_err(|_| ParcelError::Damaged)?;
        let carried = self.span(index).len();
        // What fills the piece up is zeros, and nothing else.
        if plain[carried..].iter().any(|&byte| byte != 0) {
            return Err(ParcelError::Damaged);
        }
        plain.truncate(carried);
        Ok(plain)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mail(length: usize) -> Vec<u8> {
        (0..length).map(|i| (i % 251) as u8).collect()
    }

    fn sealed(ticket: &Ticket, whole: &[u8]) -> Vec<Vec<u8>> {
        (0..ticket.pieces()).map(|index| ticket.seal_piece(index, whole).unwrap()).collect()
    }

    fn opened(ticket: &Ticket, pieces: &[Vec<u8>]) -> Vec<u8> {
        pieces.iter().enumerate().flat_map(|(i, piece)| ticket.open_piece(i as u32, piece).unwrap().to_vec()).collect()
    }

    #[test]
    fn a_parcel_comes_back_whole_at_every_size_and_its_pieces_have_only_the_allowed_lengths() {
        let edge = MAX_PIECE - PIECE_OVERHEAD;
        for length in [1, 16_000, 32_768 - PIECE_OVERHEAD, 32_768 - PIECE_OVERHEAD + 1, 100_000, edge - 1, edge, edge + 1, 3 * edge + 7] {
            let whole = mail(length);
            let ticket = Ticket::new(length).unwrap();
            let pieces = sealed(&ticket, &whole);
            assert_eq!(pieces.len(), length.div_ceil(edge), "{length}");
            let (last, full) = pieces.split_last().unwrap();
            assert!(full.iter().all(|piece| piece.len() == MAX_PIECE), "{length}");
            assert!(PIECE_SIZES.contains(&last.len()), "{length}");
            // The last one is the smallest size that holds what is left: never more than twice what it needed.
            let left = length - full.len() * edge;
            assert!(last.len() - PIECE_OVERHEAD >= left && (last.len() == PIECE_SIZES[0] || last.len() / 2 - PIECE_OVERHEAD < left));
            assert_eq!(ticket.sealed_length(), pieces.iter().map(Vec::len).sum::<usize>());
            assert_eq!(opened(&ticket, &pieces), whole, "{length}");
        }
        assert!(Ticket::new(0).is_none() && Ticket::new(MAX_LENGTH + 1).is_none());
        // The longest mail: 25 MiB and its wrapper, in thirteen whole pieces (26 MiB go up).
        let ticket = Ticket::new(25 * 1024 * 1024 + 143).unwrap();
        assert_eq!((ticket.pieces(), ticket.piece_size(12), ticket.sealed_length()), (13, MAX_PIECE, 13 * MAX_PIECE));
    }

    #[test]
    fn a_ticket_travels_as_37_bytes_and_one_of_another_version_or_length_is_not_one() {
        let ticket = Ticket::new(70_000).unwrap();
        let bytes = ticket.to_bytes();
        let back = Ticket::from_bytes(bytes.as_ref()).unwrap();
        assert_eq!((back.seed(), back.length(), back.name(0)), (ticket.seed(), 70_000, ticket.name(0)));
        let mut newer = *bytes;
        newer[0] = 2;
        assert!(Ticket::from_bytes(&newer).is_none());
        let mut empty = *bytes;
        empty[33..].copy_from_slice(&0u32.to_be_bytes());
        assert!(Ticket::from_bytes(&empty).is_none());
        let mut huge = *bytes;
        huge[33..].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(Ticket::from_bytes(&huge).is_none());
        assert!(Ticket::from_bytes(&bytes[1..]).is_none());
    }

    #[test]
    fn nothing_the_server_sees_is_shared_by_two_pieces_or_two_parcels() {
        let whole = vec![0u8; 3 * MAX_PIECE];
        let ticket = Ticket::new(whole.len()).unwrap();
        let other = Ticket::new(whole.len()).unwrap();
        let mut seen = std::collections::HashSet::new();
        for t in [&ticket, &other] {
            for (index, piece) in sealed(t, &whole).iter().enumerate() {
                assert!(seen.insert(t.name(index as u32).to_vec()), "a name twice");
                assert!(seen.insert(t.erase_secret(index as u32).to_vec()), "a secret twice");
                // The same mail, all zeros: no 32 bytes of any piece are found in another.
                for block in [&piece[..32], &piece[32..64], &piece[piece.len() - 32..]] {
                    assert!(seen.insert(block.to_vec()), "bytes repeated between pieces");
                }
            }
        }
        // And the name is the hash of the erase secret, as the server works it out.
        let name: [u8; 32] = Sha256::new().chain_update(NAME_DOMAIN).chain_update(ticket.erase_secret(1).as_ref()).finalize().into();
        assert_eq!(name, ticket.name(1));
    }

    #[test]
    fn a_piece_changed_moved_or_from_another_parcel_does_not_open() {
        let whole = mail(2 * MAX_PIECE + 5000);
        let ticket = Ticket::new(whole.len()).unwrap();
        let pieces = sealed(&ticket, &whole);
        // Changed anywhere: in the commitment it is nobody's, further on it is damaged.
        for at in [0, 31] {
            let mut changed = pieces[0].clone();
            changed[at] ^= 1;
            assert_eq!(ticket.open_piece(0, &changed).unwrap_err(), ParcelError::Foreign);
        }
        for at in [32, 5000, MAX_PIECE - 1] {
            let mut changed = pieces[0].clone();
            changed[at] ^= 1;
            assert_eq!(ticket.open_piece(0, &changed).unwrap_err(), ParcelError::Damaged);
        }
        // In another's place: two whole pieces swapped, and the same piece at a position it is not.
        assert_eq!(ticket.open_piece(0, &pieces[1]).unwrap_err(), ParcelError::Foreign);
        assert_eq!(ticket.open_piece(1, &pieces[0]).unwrap_err(), ParcelError::Foreign);
        assert_eq!(ticket.open_piece(3, &pieces[0]).unwrap_err(), ParcelError::Foreign);
        // Cut, or of another length.
        assert_eq!(ticket.open_piece(2, &pieces[2][..pieces[2].len() - 1]).unwrap_err(), ParcelError::Foreign);
        // The same seed for a parcel one piece shorter (a ticket whose length was changed): the commitments still
        // match, and the pieces do not open, because every one of them says how many there are and how long it all is.
        let shorter = Ticket::with_seed(*ticket.seed(), 2 * (MAX_PIECE - PIECE_OVERHEAD)).unwrap();
        assert_eq!(shorter.open_piece(0, &pieces[0]).unwrap_err(), ParcelError::Damaged);
        // Another parcel's piece, of the same size and position.
        let other = Ticket::new(whole.len()).unwrap();
        assert_eq!(ticket.open_piece(0, &sealed(&other, &whole)[0]).unwrap_err(), ParcelError::Foreign);
    }

    #[test]
    fn the_filling_of_the_last_piece_is_checked_too_and_sealing_wants_the_whole_mail() {
        let whole = mail(40_000);
        let ticket = Ticket::new(whole.len()).unwrap();
        assert!(ticket.seal_piece(0, &whole[1..]).is_none() && ticket.seal_piece(1, &whole).is_none());
        // Sealed by somebody with the seed, with something after the mail where zeros go.
        let mut longer = whole.clone();
        longer.push(7);
        let cheat = Ticket::with_seed(*ticket.seed(), longer.len()).unwrap();
        let mut piece = cheat.seal_piece(0, &longer).unwrap();
        assert_eq!(piece.len(), ticket.piece_size(0));
        assert_eq!(ticket.open_piece(0, &piece).unwrap_err(), ParcelError::Damaged);
        piece.clear();
        assert_eq!(ticket.open_piece(0, &piece).unwrap_err(), ParcelError::Foreign);
    }
}
