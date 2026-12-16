//! The profile's sealed list of conversations (server: `apps/server/src/boxes/lists.ts`).
//!
//! The 24 words give every channel the profile reads (`super::channels`), but not with whom it has conversations. This
//! list says that and nothing else: for each conversation both `addrKey`s and the channel the correspondent gave us.
//! No mail, subject, date or count of mails. With it, a profile restored from its words finds what was waiting for it
//! in private boxes and goes on with its conversations.
//!
//! **Sealed.** Name, signing key and encryption key come from `H(seed, "conversations")`: the server sees a random name
//! that is no address's, and a block that is always [`RECORD_LENGTH`] bytes, however many conversations it holds. It
//! does see when the block changes; so it is written some minutes after a conversation begins, at a random moment
//! ([`ListConfig::after_change`]), and all that began meanwhile goes together.
//!
//! **Several installations** write the same list: each write names the revision it follows, the server takes only the
//! next one, and whoever came second reads the other's, adds what it misses and writes again. The list only ever adds:
//! an old copy served by the server takes nothing away.
//!
//! Layout: `revision (8, big-endian) ‖ signature (64) ‖ nonce (12) ‖ ciphertext ‖ tag (16)`. Plaintext: version
//! (`0x01`) ‖ number of conversations (2, big-endian) ‖ each [`ENTRY`] bytes (`addrKey ‖ peerKey ‖ 1 and offer, or 65
//! zeros`) ‖ zeros. Of more than [`MAX_ENTRIES`] conversations, the last used stay.

use std::sync::Arc;
use std::time::Duration;

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use ed25519_dalek::{Signature, Signer, SigningKey};
use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

use super::client::{MailboxClient, local_now};
use crate::boxes::{OFFER_LENGTH, WriteCap};
use crate::crypto::random_bytes;
use crate::store::{Conversation, LearnedFrom, LocalStore};

/// Bytes of a list as the server stores it (`LIST_RECORD_BYTES`).
pub const RECORD_LENGTH: usize = 65_536;
const SIGNATURE_START: usize = 8;
const NONCE_START: usize = SIGNATURE_START + 64;
const CIPHERTEXT_START: usize = NONCE_START + 12;
const TAG_LENGTH: usize = 16;
const PLAINTEXT: usize = RECORD_LENGTH - CIPHERTEXT_START - TAG_LENGTH;
const VERSION: u8 = 1;
const HEADER: usize = 3;
const ENTRY: usize = 32 + 32 + 1 + OFFER_LENGTH;
/// Most conversations the list holds.
pub const MAX_ENTRIES: usize = (PLAINTEXT - HEADER) / ENTRY;
const RECORD_DOMAIN: &[u8] = b"nightmail/list/v1";
/// The server's answer when another installation wrote meanwhile.
const CHANGED: u16 = 409;

/// When the list is asked for and written. Provisional defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListConfig {
    /// This installation has never had it (a restored profile may be waiting for mail): at once, or almost.
    pub never: (Duration, Duration),
    /// After a session opens.
    pub first: (Duration, Duration),
    /// After a conversation that is not in it begins.
    pub after_change: (Duration, Duration),
    /// After it could not be.
    pub retry: (Duration, Duration),
    /// How often this installation looks whether it has something new for it (nothing is asked of the server).
    pub check: Duration,
    /// Written again, unchanged, after this long (seconds): the server forgets one not written for 400 days.
    pub refresh: i64,
}

impl Default for ListConfig {
    fn default() -> Self {
        let minutes = |from: u64, to: u64| (Duration::from_secs(from * 60), Duration::from_secs(to * 60));
        Self {
            never: (Duration::ZERO, Duration::from_secs(20)),
            first: minutes(2, 15),
            after_change: minutes(2, 10),
            retry: minutes(5, 15),
            check: Duration::from_secs(30),
            refresh: 90 * 24 * 3600,
        }
    }
}

/// The list could not be read or written now (no network, a server without lists, or not a list of ours).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListUnavailable;

struct Keys {
    signing: SigningKey,
    encryption: Zeroizing<[u8; 32]>,
}

impl Keys {
    fn new(seed: &[u8; 32]) -> Self {
        let derive = |label: &[u8]| {
            let mut out = Zeroizing::new([0u8; 32]);
            Hkdf::<Sha256>::new(None, seed).expand(&[RECORD_DOMAIN, b"/", label].concat(), out.as_mut()).expect("32 bytes");
            out
        };
        Self { signing: SigningKey::from_bytes(&derive(b"sign")), encryption: derive(b"key") }
    }

    fn id(&self) -> [u8; 32] {
        self.signing.verifying_key().to_bytes()
    }

    fn aad(&self, revision: &[u8]) -> Vec<u8> {
        [RECORD_DOMAIN, &self.id(), revision].concat()
    }

    fn signed(&self, record: &[u8]) -> Vec<u8> {
        [RECORD_DOMAIN, &self.id(), &record[..SIGNATURE_START], &record[NONCE_START..]].concat()
    }

    fn seal(&self, revision: u64, conversations: &[Conversation]) -> Result<Vec<u8>, ListUnavailable> {
        let kept = &conversations[..conversations.len().min(MAX_ENTRIES)];
        let mut plaintext = Zeroizing::new(Vec::with_capacity(PLAINTEXT));
        plaintext.push(VERSION);
        plaintext.extend_from_slice(&u16::try_from(kept.len()).map_err(|_| ListUnavailable)?.to_be_bytes());
        for c in kept {
            plaintext.extend_from_slice(&c.addr_key);
            plaintext.extend_from_slice(&c.peer_key);
            match c.peer_offer.as_ref().filter(|offer| offer.len() == OFFER_LENGTH) {
                Some(offer) => {
                    plaintext.push(1);
                    plaintext.extend_from_slice(offer);
                }
                None => plaintext.extend_from_slice(&[0; 1 + OFFER_LENGTH]),
            }
        }
        plaintext.resize(PLAINTEXT, 0);
        let nonce: [u8; 12] = random_bytes();
        let mut record = Vec::with_capacity(RECORD_LENGTH);
        record.extend_from_slice(&revision.to_be_bytes());
        record.extend_from_slice(&[0; 64]);
        record.extend_from_slice(&nonce);
        record.extend_from_slice(&plaintext);
        let tag = ChaCha20Poly1305::new(Key::from_slice(self.encryption.as_ref()))
            .encrypt_in_place_detached(
                Nonce::from_slice(&nonce),
                &self.aad(&revision.to_be_bytes()),
                &mut record[CIPHERTEXT_START..],
            )
            .map_err(|_| ListUnavailable)?;
        record.extend_from_slice(&tag);
        let signature = self.signing.sign(&self.signed(&record)).to_bytes();
        record[SIGNATURE_START..NONCE_START].copy_from_slice(&signature);
        Ok(record)
    }

    /// The revision and the conversations of a record of ours.
    fn open(&self, record: &[u8]) -> Result<(u64, Vec<Conversation>), ListUnavailable> {
        if record.len() != RECORD_LENGTH {
            return Err(ListUnavailable);
        }
        let signature = Signature::from_slice(&record[SIGNATURE_START..NONCE_START]).map_err(|_| ListUnavailable)?;
        self.signing.verifying_key().verify_strict(&self.signed(record), &signature).map_err(|_| ListUnavailable)?;
        let revision: [u8; 8] = record[..SIGNATURE_START].try_into().map_err(|_| ListUnavailable)?;
        let mut plaintext = Zeroizing::new(record[CIPHERTEXT_START..RECORD_LENGTH - TAG_LENGTH].to_vec());
        ChaCha20Poly1305::new(Key::from_slice(self.encryption.as_ref()))
            .decrypt_in_place_detached(
                Nonce::from_slice(&record[NONCE_START..CIPHERTEXT_START]),
                &self.aad(&revision),
                plaintext.as_mut_slice(),
                Tag::from_slice(&record[RECORD_LENGTH - TAG_LENGTH..]),
            )
            .map_err(|_| ListUnavailable)?;
        // A later version's: left as it is.
        let count = usize::from(u16::from_be_bytes([plaintext[1], plaintext[2]]));
        if plaintext[0] != VERSION || count > MAX_ENTRIES {
            return Err(ListUnavailable);
        }
        let conversations = plaintext[HEADER..].chunks_exact(ENTRY).take(count).map(|entry| Conversation {
            addr_key: entry[..32].try_into().expect("32 bytes"),
            peer_key: entry[32..64].try_into().expect("32 bytes"),
            // One that is no channel is as good as none.
            peer_offer: (entry[64] == 1 && WriteCap::from_offer(&entry[65..]).is_ok())
                .then(|| Zeroizing::new(entry[65..].to_vec())),
        });
        Ok((u64::from_be_bytes(revision), conversations.collect()))
    }
}

/// The profile's sealed list of conversations, for the open profile.
pub struct ConversationList {
    store: Arc<LocalStore>,
    client: MailboxClient,
    keys: Keys,
    config: ListConfig,
}

impl ConversationList {
    /// `seed`: `KeyManager::conversations_seed`.
    pub fn new(store: Arc<LocalStore>, client: MailboxClient, seed: &[u8; 32], config: ListConfig) -> Self {
        Self { store, client, keys: Keys::new(seed), config }
    }

    pub fn config(&self) -> &ListConfig {
        &self.config
    }

    /// Whether this installation has ever known what the list says.
    pub async fn known(&self) -> bool {
        matches!(self.store.with(|s| s.conversations_synced_at()).await, Ok(Some(_)))
    }

    /// Whether a conversation here is not in the list.
    pub async fn behind(&self) -> bool {
        self.store.with(|s| s.conversations_unlisted()).await.unwrap_or(false)
    }

    /// Whether the list concerns this profile: never asked for yet, or with conversations here.
    pub async fn wanted(&self) -> bool {
        !self.known().await || self.store.with(|s| s.conversations()).await.is_ok_and(|all| !all.is_empty())
    }

    /// Reads the list, takes what is missing here, and writes it if it misses something of ours (or has not been
    /// written for long). Returns how many conversations changed here.
    pub async fn sync(&self) -> Result<usize, ListUnavailable> {
        let id = self.keys.id();
        let mut learned = 0;
        for _ in 0..4 {
            let (revision, theirs) = match self.client.list_read(&id).await.map_err(|_| ListUnavailable)? {
                Some(record) => self.keys.open(&record)?,
                None => (0, Vec::new()),
            };
            let now = local_now();
            let (changed, ours, missing, synced) = self
                .store
                .with(move |s| {
                    let changed = s.conversations_learned(&theirs, LearnedFrom::List)?;
                    let ours = s.conversations()?;
                    // Against what the server has, not what we think it has: it may have gone back to an old copy.
                    let listed = |c: &Conversation| {
                        theirs.iter().any(|t| {
                            (t.addr_key, t.peer_key) == (c.addr_key, c.peer_key)
                                && (t.peer_offer.is_some() || c.peer_offer.is_none())
                        })
                    };
                    let missing = !ours.iter().take(MAX_ENTRIES).all(listed);
                    if !missing {
                        s.conversations_listed(&ours)?;
                    }
                    Ok((changed, ours, missing, s.conversations_synced_at()?))
                })
                .await
                .map_err(|_| ListUnavailable)?;
            learned += changed;
            let old = synced.is_some_and(|at| now.saturating_sub(at) >= self.config.refresh);
            if ours.is_empty() || !(missing || old) {
                // When it was last written is what counts from now on; asked for the first time, from today.
                if synced.is_none() {
                    self.store.with(move |s| s.set_conversations_synced_at(now)).await.map_err(|_| ListUnavailable)?;
                }
                return Ok(learned);
            }
            let record = self.keys.seal(revision + 1, &ours)?;
            let answer = self.client.list_write(&id, record).await.map_err(|_| ListUnavailable)?;
            match answer.status {
                200 => {
                    self.store
                        .with(move |s| {
                            s.conversations_listed(&ours)?;
                            s.set_conversations_synced_at(now)
                        })
                        .await
                        .map_err(|_| ListUnavailable)?;
                    return Ok(learned);
                }
                CHANGED => {}
                _ => return Err(ListUnavailable),
            }
        }
        Err(ListUnavailable)
    }
}

#[cfg(test)]
mod tests;
