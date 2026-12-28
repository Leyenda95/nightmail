// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. See LICENSE-MPL-2.0.md in this
// folder. From webauthn-authenticator-rs, with changes: see CHANGES.md.

//! What comes out of the secret in the QR code, and the Bluetooth advert with which the phone answers it.

use aes::Aes256;
use aes::cipher::{BlockDecrypt, KeyInit, generic_array::GenericArray};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

use super::Broken;

/// Purposes of the keys derived from the QR secret.
const ADVERT_KEY: u32 = 1;
const TUNNEL_ID: u32 = 2;
const PSK: u32 = 3;

/// One AES block and the first bytes of its HMAC.
const BLOCK: usize = 16;
const TAG: usize = 4;

/// Services with an assigned number. The QR code says how many are known, so a phone never answers with a later one.
pub const ASSIGNED_DOMAINS: [&str; 2] = ["cable.ua5v.com", "cable.auth.com"];

pub(super) fn hkdf_sha256(salt: &[u8], ikm: &[u8], info: &[u8], out: &mut [u8]) -> Result<(), Broken> {
    Hkdf::<Sha256>::new(Some(salt), ikm).expand(info, out).map_err(|_| Broken("key derivation"))
}

/// The 16 secret bytes that travel in the QR code.
pub struct QrSecret(pub Zeroizing<[u8; 16]>);

impl QrSecret {
    fn derive(&self, purpose: u32, salt: &[u8], out: &mut [u8]) -> Result<(), Broken> {
        hkdf_sha256(salt, &*self.0, &purpose.to_le_bytes(), out)
    }

    /// Which exchange this is, for the tunnel service.
    pub fn tunnel_id(&self) -> Result<[u8; 16], Broken> {
        let mut id = [0; 16];
        self.derive(TUNNEL_ID, &[], &mut id)?;
        Ok(id)
    }

    /// The key only someone who read the QR code and heard `advert` can have.
    pub fn psk(&self, advert: &Advert) -> Result<Zeroizing<[u8; 32]>, Broken> {
        let mut psk = Zeroizing::new([0; 32]);
        self.derive(PSK, &advert.0, &mut *psk)?;
        Ok(psk)
    }

    /// The advert in some service data heard over Bluetooth. `None` if it does not answer this QR code: another
    /// phone's, or noise. Whatever follows the first 20 bytes is about transports the QR code does not offer.
    pub fn open(&self, service_data: &[u8]) -> Result<Option<Advert>, Broken> {
        let Some(sealed) = service_data.get(..BLOCK + TAG) else { return Ok(None) };
        let (block, tag) = sealed.split_at(BLOCK);
        let mut keys = Zeroizing::new([0u8; 64]);
        self.derive(ADVERT_KEY, &[], &mut *keys)?;
        let (aes_key, mac_key) = keys.split_at(32);
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(mac_key).map_err(|_| Broken("advert key"))?;
        mac.update(block);
        if mac.verify_truncated_left(tag).is_err() {
            return Ok(None);
        }
        let mut block = GenericArray::clone_from_slice(block);
        Aes256::new(GenericArray::from_slice(aes_key)).decrypt_block(&mut block);
        let advert = Advert(block.into());
        // The first byte is reserved: it can only be set for something the QR code offered.
        Ok((advert.0[0] == 0 && advert.domain().is_some()).then_some(advert))
    }

    /// The service data a phone sends for `advert`.
    #[cfg(test)]
    pub fn seal(&self, advert: &Advert) -> Vec<u8> {
        use aes::cipher::BlockEncrypt;
        let mut keys = [0u8; 64];
        self.derive(ADVERT_KEY, &[], &mut keys).unwrap();
        let mut block = GenericArray::from(advert.0);
        Aes256::new(GenericArray::from_slice(&keys[..32])).encrypt_block(&mut block);
        let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(&keys[32..]).unwrap();
        mac.update(&block);
        [&block[..], &mac.finalize().into_bytes()[..TAG]].concat()
    }
}

/// A decrypted advert: reserved (1) ‖ nonce (10) ‖ routing id (3) ‖ tunnel service (2, little-endian).
#[derive(PartialEq, Eq)]
pub struct Advert(pub [u8; BLOCK]);

impl Advert {
    /// What the tunnel service needs to find the phone.
    pub fn routing_id(&self) -> &[u8] {
        &self.0[11..14]
    }

    /// The host name of the tunnel service the phone chose; `None` for an assigned number without a name.
    pub fn domain(&self) -> Option<String> {
        domain(u16::from_le_bytes([self.0[14], self.0[15]]))
    }
}

/// Numbers up to 255 are assigned; the rest give a name by hashing, always `cable.<letters and digits>.<tld>`.
fn domain(id: u16) -> Option<String> {
    if id < 256 {
        return ASSIGNED_DOMAINS.get(usize::from(id)).map(|name| (*name).to_owned());
    }
    let hash =
        Sha256::new().chain_update(b"caBLEv2 tunnel server domain").chain_update(id.to_le_bytes()).chain_update([0]);
    let mut first = [0u8; 8];
    first.copy_from_slice(&hash.finalize()[..8]);
    let mut rest = u64::from_le_bytes(first);
    let tld = [".com", ".org", ".net", ".info"][(rest & 3) as usize];
    rest >>= 2;
    let mut name = String::from("cable.");
    while rest != 0 {
        name.push(char::from(b"abcdefghijklmnopqrstuvwxyz234567"[(rest & 31) as usize]));
        rest >>= 5;
    }
    name.push_str(tld);
    Some(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const KNOWN_QR: [u8; 16] = [1, 254, 166, 247, 196, 128, 116, 147, 220, 37, 111, 158, 172, 247, 86, 201];
    const KNOWN_DATA: [u8; 20] =
        [2, 125, 132, 237, 96, 118, 181, 94, 36, 124, 131, 15, 130, 149, 94, 77, 18, 110, 127, 67];

    #[test]
    fn known_domains() {
        assert_eq!(domain(0).unwrap(), "cable.ua5v.com");
        assert_eq!(domain(1).unwrap(), "cable.auth.com");
        assert_eq!((domain(2), domain(255)), (None, None));
        assert_eq!(domain(266).unwrap(), "cable.wufkweyy3uaxb.com");
        assert_eq!(domain(0xf980).unwrap(), "cable.my4kstlhndi4c.net");
    }

    /// The name goes into a URL: whatever the phone says, it is a plain host name.
    #[test]
    fn every_domain_is_a_plain_host_name() {
        for name in (0..=u16::MAX).filter_map(domain) {
            assert!(name.starts_with("cable.") && name.len() <= 24, "{name}");
            assert!(name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'.'), "{name}");
        }
    }

    #[test]
    fn a_known_advert_opens() {
        let qr = QrSecret(Zeroizing::new(KNOWN_QR));
        assert_eq!(hex::encode(qr.tunnel_id().unwrap()), "367cbbf5f5085df4098476afe4b9b1d2");
        let advert = qr.open(&KNOWN_DATA).unwrap().unwrap();
        assert_eq!((advert.routing_id(), advert.domain().unwrap()), (&[2, 101, 85][..], "cable.ua5v.com".to_owned()));
        assert_eq!(advert.0[1..11], [139, 181, 197, 201, 164, 77, 145, 58, 94, 178]);
        assert_eq!(qr.seal(&advert), KNOWN_DATA);
        // With a suffix it is the same advert.
        assert!(qr.open(&[&KNOWN_DATA[..], &[0xa1, 1, 2]].concat()).unwrap() == Some(advert));
    }

    #[test]
    fn any_other_advert_is_ignored() {
        let qr = QrSecret(Zeroizing::new(KNOWN_QR));
        for length in 0..KNOWN_DATA.len() {
            assert!(qr.open(&KNOWN_DATA[..length]).unwrap().is_none());
        }
        for bit in 0..KNOWN_DATA.len() * 8 {
            let mut data = KNOWN_DATA;
            data[bit / 8] ^= 1 << (bit % 8);
            assert!(qr.open(&data).unwrap().is_none(), "bit {bit}");
        }
        assert!(QrSecret(Zeroizing::new([0; 16])).open(&KNOWN_DATA).unwrap().is_none());
        // Well sealed, but with the reserved byte set or a service without a name.
        let mut advert = Advert([0; 16]);
        assert!(qr.open(&qr.seal(&advert)).unwrap().is_some());
        advert.0[0] = 1;
        assert!(qr.open(&qr.seal(&advert)).unwrap().is_none());
        advert.0[0] = 0;
        advert.0[14] = 2;
        assert!(qr.open(&qr.seal(&advert)).unwrap().is_none());
    }
}
