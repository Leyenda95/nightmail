//! Hearing over Bluetooth that the phone scanned the code: the proof that it is next to this computer.
//!
//! Nothing about the profile or the code is sent, and the phone is never paired. Looking for it does send scan
//! requests, so a device nearby can tell that this computer is searching. Each system has its own implementation in
//! `bluetooth/`; one without it says so ([`Availability::Unsupported`]) and the option is not offered.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;
use tokio::sync::mpsc;
use ts_rs::TS;

use super::PasskeyError;

#[cfg(windows)]
#[path = "bluetooth/windows.rs"]
mod imp;

#[cfg(not(windows))]
mod imp {
    use super::{Availability, Listener, PasskeyError};

    pub fn availability() -> Availability {
        Availability::Unsupported
    }

    pub fn listen() -> Result<Listener, PasskeyError> {
        Err(PasskeyError::NoBluetooth)
    }
}

/// Whether this computer can hear a phone now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/", rename = "PasskeyAvailability")]
pub enum Availability {
    Ready,
    BluetoothOff,
    /// No Bluetooth, or one too old (without Low Energy).
    NoBluetooth,
    /// The app does not do it on this system yet.
    #[cfg_attr(windows, allow(dead_code))]
    Unsupported,
}

/// The two 16-bit service identifiers of the adverts: FIDO's and the one some phones used before it.
const SERVICES: [u16; 2] = [0xfff9, 0xfde2];
/// Longest service data kept: a neighbour can send up to 1650 bytes, and only the first 20 are used.
const MAX_SERVICE_DATA: usize = 256;
/// Adverts waiting to be looked at. The phone repeats its own, so with noise around it does not matter to lose some.
const QUEUE: usize = 64;
/// The system answers at once, or not at all when its Bluetooth service is stuck.
const SYSTEM_WAIT: Duration = Duration::from_secs(10);

/// What a listener hears.
#[derive(Debug, PartialEq, Eq)]
pub enum Heard {
    /// The service data of a passkey advert, without its identifier. Of any phone around.
    Advert(Vec<u8>),
    /// The system stopped listening.
    Stopped(PasskeyError),
}

/// Listens until it is dropped.
pub struct Listener {
    heard: mpsc::Receiver<Heard>,
    anything: Arc<AtomicBool>,
    _running: Box<dyn Send>,
}

/// The side that hears.
#[derive(Clone)]
pub struct Ear {
    queue: mpsc::Sender<Heard>,
    anything: Arc<AtomicBool>,
}

impl Listener {
    /// `start` begins to listen with that [`Ear`] and gives what stops it when dropped.
    pub fn new<R: Send + 'static>(start: impl FnOnce(Ear) -> Result<R, PasskeyError>) -> Result<Self, PasskeyError> {
        let (queue, heard) = mpsc::channel(QUEUE);
        let anything = Arc::new(AtomicBool::new(false));
        let running = start(Ear { queue, anything: Arc::clone(&anything) })?;
        Ok(Self { heard, anything, _running: Box::new(running) })
    }

    pub async fn next(&mut self) -> Heard {
        self.heard.recv().await.unwrap_or(Heard::Stopped(PasskeyError::Failed))
    }

    /// Whether any Bluetooth advert at all was heard: if not, it is this computer that hears nothing.
    pub fn heard_anything(&self) -> bool {
        self.anything.load(Ordering::Relaxed)
    }
}

impl Ear {
    /// An advert of any kind.
    pub fn any(&self) {
        self.anything.store(true, Ordering::Relaxed);
    }

    /// One block of service data with a 16-bit identifier: kept only if it is a passkey's.
    pub fn service_data(&self, data: &[u8]) {
        if let Some((service, data)) = data.split_first_chunk::<2>()
            && SERVICES.contains(&u16::from_le_bytes(*service))
        {
            let _ = self.queue.try_send(Heard::Advert(data.to_vec()));
        }
    }

    pub fn stopped(&self, why: PasskeyError) {
        let _ = self.queue.try_send(Heard::Stopped(why));
    }

    /// Whether its listener is gone.
    #[cfg(test)]
    pub fn is_deaf(&self) -> bool {
        self.queue.is_closed()
    }
}

/// Where adverts come from: this computer's Bluetooth, or a fake one in tests.
pub trait Radio: Sync {
    fn availability(&self) -> impl Future<Output = Availability> + Send;

    fn listen(&self) -> Result<Listener, PasskeyError>;
}

/// This computer's Bluetooth.
pub struct System;

impl Radio for System {
    async fn availability(&self) -> Availability {
        availability().await
    }

    fn listen(&self) -> Result<Listener, PasskeyError> {
        imp::listen()
    }
}

/// Asks the system, without blocking the runtime.
pub async fn availability() -> Availability {
    let asked = tokio::task::spawn_blocking(imp::availability);
    match tokio::time::timeout(SYSTEM_WAIT, asked).await {
        Ok(Ok(availability)) => availability,
        _ => Availability::NoBluetooth,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listener() -> (Listener, Ear) {
        let mut ear = None;
        let start = |given| {
            ear = Some(given);
            Ok(())
        };
        (Listener::new(start).unwrap(), ear.unwrap())
    }

    #[tokio::test]
    async fn only_passkey_adverts_are_kept() {
        let (mut listener, ear) = listener();
        assert!(!listener.heard_anything());
        ear.any();
        assert!(listener.heard_anything());
        for other in [&[][..], &[0xf9], &[0x0f, 0x18, 1, 2]] {
            ear.service_data(other);
        }
        ear.service_data(&[0xf9, 0xff, 1, 2]);
        ear.service_data(&[0xe2, 0xfd, 3]);
        assert_eq!(listener.next().await, Heard::Advert(vec![1, 2]));
        assert_eq!(listener.next().await, Heard::Advert(vec![3]));
        ear.stopped(PasskeyError::BluetoothOff);
        assert_eq!(listener.next().await, Heard::Stopped(PasskeyError::BluetoothOff));
    }

    #[tokio::test]
    async fn a_flood_of_adverts_does_not_pile_up() {
        let (mut listener, ear) = listener();
        for _ in 0..10_000 {
            ear.service_data(&[0xf9, 0xff, 1]);
        }
        drop(ear);
        let mut kept = 0;
        while listener.next().await == Heard::Advert(vec![1]) {
            kept += 1;
        }
        assert_eq!(kept, QUEUE);
    }

    #[cfg(not(windows))]
    #[tokio::test]
    async fn not_offered_here() {
        assert_eq!(availability().await, Availability::Unsupported);
        assert_eq!(System.listen().err(), Some(PasskeyError::NoBluetooth));
    }
}
