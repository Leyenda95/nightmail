// This Source Code Form is subject to the terms of the Mozilla Public License, v. 2.0. See LICENSE-MPL-2.0.md in this
// folder. From webauthn-authenticator-rs, with changes: see CHANGES.md.

//! The digits of the QR code: each 7 bytes, as a little-endian number, are 17 decimal digits.

use std::fmt::Write;

/// Bytes in a whole chunk.
const CHUNK_SIZE: usize = 7;

/// Digits of a chunk of 0 to 7 bytes.
const DIGITS: [usize; CHUNK_SIZE + 1] = [0, 3, 5, 8, 10, 13, 15, 17];

pub fn encode(data: &[u8]) -> String {
    data.chunks(CHUNK_SIZE).fold(String::with_capacity(data.len() * 5 / 2 + 3), |mut out, chunk| {
        let mut number = [0u8; 8];
        number[..chunk.len()].copy_from_slice(chunk);
        let _ = write!(out, "{:0width$}", u64::from_le_bytes(number), width = DIGITS[chunk.len()]);
        out
    })
}

/// The inverse of [`encode`]; `None` for anything it cannot have written.
#[cfg(test)]
pub fn decode(digits: &str) -> Option<Vec<u8>> {
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut out = Vec::new();
    for chunk in digits.as_bytes().chunks(DIGITS[CHUNK_SIZE]) {
        let size = DIGITS.iter().position(|&d| d == chunk.len())?;
        let number: u64 = std::str::from_utf8(chunk).ok()?.parse().ok()?;
        if number >> (size * 8) != 0 {
            return None;
        }
        out.extend_from_slice(&number.to_le_bytes()[..size]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values() {
        assert_eq!(encode(&[0x61, 0x62, 0xff]), "16736865");
        for (bytes, digits) in [(0, 0), (1, 3), (2, 5), (3, 8), (4, 10), (5, 13), (6, 15), (7, 17), (8, 20)] {
            assert_eq!(encode(&vec![0; bytes]), "0".repeat(digits));
        }
    }

    #[test]
    fn every_length_comes_back() {
        let data: Vec<u8> = (0..255).rev().collect();
        for length in 0..data.len() {
            assert_eq!(decode(&encode(&data[..length])).unwrap(), &data[..length]);
        }
    }

    #[test]
    fn what_was_never_encoded_is_refused() {
        for bad in
            ["abc", "\u{ff11}\u{ff12}\u{ff13}", "1", "12", "1234", "123456789012345678", "999", "99999999999999999"]
        {
            assert_eq!(decode(bad), None, "{bad}");
        }
    }
}
