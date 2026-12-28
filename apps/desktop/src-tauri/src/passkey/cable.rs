//! The parts of the caBLE v2 protocol (CTAP 2.2 §11.5, hybrid transports) taken from `webauthn-authenticator-rs`: the
//! files in `cable/` stay under the MPL-2.0 (`cable/LICENSE-MPL-2.0.md`; origin and changes in `cable/CHANGES.md`).

pub mod advert;
pub mod base10;
pub mod noise;

/// A failure of the cryptography or the format. It carries a fixed text and never data, so no secret can end up in an
/// error or a log line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Broken(pub &'static str);
