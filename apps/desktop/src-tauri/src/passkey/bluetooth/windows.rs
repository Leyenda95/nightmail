//! Bluetooth adverts through the Windows Runtime.
//!
//! Every advert is asked for, without a filter: Windows 11 keeps passkey adverts from a program that asks only for
//! those, and gives them to one that asks for all.

use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs as Received, BluetoothLEAdvertisementWatcher as Watcher,
    BluetoothLEAdvertisementWatcherStoppedEventArgs as Stopped, BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::{BluetoothAdapter, BluetoothError};
use windows::Devices::Radios::RadioState;
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::DataReader;
use windows::core::Result as WinResult;

use super::{Availability, Ear, Listener, MAX_SERVICE_DATA, PasskeyError};

/// Service data with a 16-bit identifier (Bluetooth Assigned Numbers §2.3).
const SERVICE_DATA_16: u8 = 0x16;

pub fn availability() -> Availability {
    // Without an adapter the system answers a null one, which is an error here.
    let Ok(adapter) = BluetoothAdapter::GetDefaultAsync().and_then(|asked| asked.join()) else {
        return Availability::NoBluetooth;
    };
    if !adapter.IsLowEnergySupported().unwrap_or(false) {
        return Availability::NoBluetooth;
    }
    let state = adapter.GetRadioAsync().and_then(|asked| asked.join()).and_then(|radio| radio.State());
    if state == Ok(RadioState::On) { Availability::Ready } else { Availability::BluetoothOff }
}

/// Stops listening when dropped.
struct Watching(Watcher);

impl Drop for Watching {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}

pub fn listen() -> Result<Listener, PasskeyError> {
    Listener::new(|ear| {
        start(ear).map_err(|error| {
            log::warn!("[passkey] cannot listen to Bluetooth: {:#x}", error.code().0);
            PasskeyError::Failed
        })
    })
}

fn start(ear: Ear) -> WinResult<Watching> {
    let watcher = Watcher::new()?;
    // Active: the system also asks each device for the rest of its advert, where the service data may be.
    watcher.SetScanningMode(BluetoothLEScanningMode::Active)?;
    let on_received = ear.clone();
    watcher.Received(&TypedEventHandler::<Watcher, Received>::new(move |_, advert| {
        on_received.any();
        if let Some(advert) = advert.as_ref() {
            read(advert, &on_received)?;
        }
        Ok(())
    }))?;
    watcher.Stopped(&TypedEventHandler::<Watcher, Stopped>::new(move |_, why| {
        let error = why.as_ref().and_then(|why| why.Error().ok()).unwrap_or(BluetoothError::OtherError);
        ear.stopped(match error {
            BluetoothError::RadioNotAvailable => PasskeyError::BluetoothOff,
            _ => PasskeyError::Failed,
        });
        Ok(())
    }))?;
    watcher.Start()?;
    Ok(Watching(watcher))
}

fn read(advert: &Received, ear: &Ear) -> WinResult<()> {
    for section in advert.Advertisement()?.DataSections()? {
        if section.DataType()? != SERVICE_DATA_16 {
            continue;
        }
        let buffer = section.Data()?;
        let mut data = vec![0; (buffer.Length()? as usize).min(MAX_SERVICE_DATA)];
        DataReader::FromBuffer(&buffer)?.ReadBytes(&mut data)?;
        ear.service_data(&data);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{Radio, System};
    use super::*;

    /// This computer hears something within 15 seconds, and stops when told.
    #[tokio::test]
    #[ignore = "needs Bluetooth on"]
    async fn this_computer_hears() {
        assert_eq!(super::super::availability().await, Availability::Ready);
        let listener = System.listen().unwrap();
        for _ in 0..150 {
            if listener.heard_anything() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(listener.heard_anything());
        let anything = std::sync::Arc::clone(&listener.anything);
        drop(listener);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        anything.store(false, std::sync::atomic::Ordering::Relaxed);
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
        assert!(!anything.load(std::sync::atomic::Ordering::Relaxed), "still listening");
    }
}
