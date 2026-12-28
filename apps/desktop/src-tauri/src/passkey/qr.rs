//! The QR code the phone scans: what it says and how it is drawn.

use std::time::{SystemTime, UNIX_EPOCH};

use p256::SecretKey;
use p256::elliptic_curve::sec1::ToEncodedPoint;
use qrcode::{Color, EcLevel, QrCode};
use serde::Serialize;
use ts_rs::TS;
use zeroize::Zeroizing;

use super::cable::Broken;
use super::cable::advert::{ASSIGNED_DOMAINS, QrSecret};
use super::cable::base10;
use super::cbor::{bool, bytes, map, number, text};

/// Light modules around the code that readers need (ISO/IEC 18004).
const MARGIN: usize = 4;

/// A QR code ready to draw: an SVG path in a square of `size` × `size` units, margin included. The dark modules are the
/// path; whatever the theme, the code is dark on light, since not every reader takes the opposite.
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct QrImage {
    pub size: u32,
    pub path: String,
}

/// Whoever sees the code can answer it, so it stays out of any log.
impl std::fmt::Debug for QrImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "QrImage({})", self.size)
    }
}

/// The text of the code (CTAP 2.2 §11.5.1). `creates`: whether a passkey is going to be created or used, so the phone
/// can say so as soon as it scans it.
pub fn contents(identity: &SecretKey, secret: &QrSecret, creates: bool) -> Zeroizing<String> {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_secs());
    let data = Zeroizing::new(map([
        (number(0), bytes(identity.public_key().to_encoded_point(true).as_bytes())),
        (number(1), bytes(&*secret.0)),
        (number(2), number(ASSIGNED_DOMAINS.len() as i64)),
        (number(3), number(now as i64)),
        // This computer does not ask to be remembered: every time needs its own code.
        (number(4), bool(false)),
        (number(5), text(if creates { "mc" } else { "ga" })),
    ]));
    Zeroizing::new(format!("FIDO:/{}", base10::encode(&data)))
}

#[cfg(test)]
thread_local! {
    /// The last code drawn on this thread, for the fake phone of the tests.
    pub static DRAWN: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub fn draw(contents: &str) -> Result<QrImage, Broken> {
    #[cfg(test)]
    DRAWN.set(contents.to_owned());
    let code = QrCode::with_error_correction_level(contents, EcLevel::M).map_err(|_| Broken("QR code"))?;
    let width = code.width();
    let mut path = String::new();
    for (y, row) in code.to_colors().chunks(width).enumerate() {
        let mut x = 0;
        // Each run of dark modules is one rectangle.
        for run in row.chunk_by(|a, b| a == b) {
            if run[0] == Color::Dark {
                path.push_str(&format!("M{} {}h{}v1h-{}z", x + MARGIN, y + MARGIN, run.len(), run.len()));
            }
            x += run.len();
        }
    }
    Ok(QrImage { size: (width + 2 * MARGIN) as u32, path })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::passkey::cbor::Value;

    fn sample(creates: bool) -> Zeroizing<String> {
        contents(&SecretKey::from_slice(&[1; 32]).unwrap(), &QrSecret(Zeroizing::new([7; 16])), creates)
    }

    #[test]
    fn what_the_code_says() {
        for (creates, hint) in [(true, "mc"), (false, "ga")] {
            let contents = sample(creates);
            let data = base10::decode(contents.strip_prefix("FIDO:/").unwrap()).unwrap();
            let value = Value::read(&data).unwrap();
            let key = SecretKey::from_slice(&[1; 32]).unwrap().public_key().to_encoded_point(true);
            assert_eq!(value.at(0).unwrap().bytes().unwrap(), key.as_bytes());
            assert_eq!(value.at(1).unwrap().bytes().unwrap(), [7; 16]);
            assert!(value.at(2) == Some(&Value::Number(2)));
            assert!(matches!(value.at(3), Some(Value::Number(now)) if *now > 1_700_000_000));
            assert!(value.at(4) == Some(&Value::Bool(false)));
            assert!(value.at(5) == Some(&Value::Text(hint)));
        }
    }

    /// The path, painted, is the code with its margin.
    #[test]
    fn the_drawing_is_the_code() {
        let contents = sample(true);
        let image = draw(&contents).unwrap();
        let size = image.size as usize;
        let mut painted = vec![false; size * size];
        for rectangle in image.path.split_terminator('z') {
            let numbers: Vec<usize> =
                rectangle.split(|c: char| !c.is_ascii_digit()).filter_map(|n| n.parse().ok()).collect();
            let [x, y, run, 1, back] = numbers[..] else { panic!("{rectangle}") };
            assert_eq!(run, back);
            painted[y * size + x..][..run].fill(true);
        }
        let code = QrCode::with_error_correction_level(&*contents, EcLevel::M).unwrap();
        for y in 0..size {
            for x in 0..size {
                let inside = (MARGIN..size - MARGIN).contains(&x) && (MARGIN..size - MARGIN).contains(&y);
                let dark = inside && code[(x - MARGIN, y - MARGIN)] == Color::Dark;
                assert_eq!(painted[y * size + x], dark, "{x},{y}");
            }
        }
        assert!(!format!("{image:?}").contains('M'));
    }
}
