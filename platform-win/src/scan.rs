//! Discoverer-side scanning: BLE service data (receivers' Nearby adverts and
//! other senders' wake beacons) and Bluetooth Classic devices (Nearby encodes
//! the endpoint in the device name when `require_bt_advertising` is set).

use anyhow::Result;
use tokio::sync::mpsc;
use windows::Devices::Bluetooth::Advertisement::{
    BluetoothLEAdvertisementReceivedEventArgs, BluetoothLEAdvertisementWatcher, BluetoothLEScanningMode,
};
use windows::Devices::Bluetooth::BluetoothDevice;
use windows::Devices::Enumeration::{DeviceInformation, DeviceInformationUpdate, DeviceWatcher};
use windows::Foundation::TypedEventHandler;
use windows::Storage::Streams::DataReader;
use windows::core::{HSTRING, Ref};

#[derive(Debug, Clone)]
pub enum Seen {
    /// 16-bit-UUID service data from a BLE advertisement.
    Ble { address: u64, uuid16: u16, data: Vec<u8>, rssi: i16 },
    /// A Bluetooth Classic device (inquiry result) with its current name.
    Classic { id: String, name: String, address: Option<String> },
}

pub struct BleScanner(BluetoothLEAdvertisementWatcher);

impl Drop for BleScanner {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}

/// Report service data for any of `uuids` (16-bit) seen in BLE advertisements.
pub fn scan_ble(uuids: &'static [u16], tx: mpsc::UnboundedSender<Seen>) -> Result<BleScanner> {
    let w = BluetoothLEAdvertisementWatcher::new()?;
    w.SetScanningMode(BluetoothLEScanningMode::Active)?;
    let _ = w.SetAllowExtendedAdvertisements(true);
    w.Received(&TypedEventHandler::new(
        move |_: Ref<BluetoothLEAdvertisementWatcher>, args: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
            let Some(a) = args.as_ref() else { return Ok(()) };
            let address = a.BluetoothAddress()?;
            let rssi = a.RawSignalStrengthInDBm()?;
            for section in a.Advertisement()?.GetSectionsByType(0x16)? {
                let buf = section.Data()?;
                let len = buf.Length()? as usize;
                if len < 2 {
                    continue;
                }
                let mut bytes = vec![0u8; len];
                DataReader::FromBuffer(&buf)?.ReadBytes(&mut bytes)?;
                let uuid16 = u16::from_le_bytes([bytes[0], bytes[1]]);
                if uuids.contains(&uuid16) {
                    let _ = tx.send(Seen::Ble { address, uuid16, data: bytes[2..].to_vec(), rssi });
                }
            }
            Ok(())
        },
    ))?;
    w.Start()?;
    Ok(BleScanner(w))
}

pub struct ClassicScanner(DeviceWatcher);

impl Drop for ClassicScanner {
    fn drop(&mut self) {
        let _ = self.0.Stop();
    }
}

/// Bluetooth address (MSB-first hex) for a device id from the watcher.
fn address_of(id: &HSTRING) -> Option<String> {
    let dev = BluetoothDevice::FromIdAsync(id).ok()?.join().ok()?;
    let a = dev.BluetoothAddress().ok()?;
    Some(a.to_be_bytes()[2..].iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":"))
}

/// Bluetooth Classic inquiry for unpaired devices; reports names as they resolve.
pub fn scan_classic(tx: mpsc::UnboundedSender<Seen>) -> Result<ClassicScanner> {
    let selector = BluetoothDevice::GetDeviceSelectorFromPairingState(false)?;
    let w = DeviceInformation::CreateWatcherAqsFilter(&selector)?;
    let tx_added = tx.clone();
    w.Added(&TypedEventHandler::new(move |_: Ref<DeviceWatcher>, info: Ref<DeviceInformation>| {
        if let Some(i) = info.as_ref() {
            let _ = tx_added.send(Seen::Classic {
                id: i.Id()?.to_string(),
                name: i.Name()?.to_string(),
                address: address_of(&i.Id()?),
            });
        }
        Ok(())
    }))?;
    w.Updated(&TypedEventHandler::new(move |_: Ref<DeviceWatcher>, upd: Ref<DeviceInformationUpdate>| {
        if let Some(u) = upd.as_ref() {
            if let Ok(i) = DeviceInformation::CreateFromIdAsync(&u.Id()?).and_then(|op| op.join()) {
                let _ = tx.send(Seen::Classic { id: i.Id()?.to_string(), name: i.Name()?.to_string(), address: None });
            }
        }
        Ok(())
    }))?;
    w.Start()?;
    Ok(ClassicScanner(w))
}

/// Does this PC hear any Bluetooth device at all? Returns at the first advert, from anyone; false after
/// `limit` of silence. None: Bluetooth is off or missing, so there's nothing to conclude.
///
/// The Realtek chip here stops answering now and then (after sleep, after long use: BTHUSB event 3 in the
/// System log). Windows still says everything runs, but nothing is heard and nobody finds us until the
/// radio is restarted.
pub async fn hears_anyone(limit: std::time::Duration) -> Option<bool> {
    if !radio_on().await {
        return None;
    }
    let (tx, mut rx) = mpsc::unbounded_channel::<()>();
    let start = || -> Result<BleScanner> {
        let w = BluetoothLEAdvertisementWatcher::new()?;
        w.SetScanningMode(BluetoothLEScanningMode::Passive)?;
        let _ = w.SetAllowExtendedAdvertisements(true); // a phone with Drift may be the only thing on air
        w.Received(&TypedEventHandler::new(move |_: Ref<BluetoothLEAdvertisementWatcher>, _: Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
            let _ = tx.send(());
            Ok(())
        }))?;
        w.Start()?;
        Ok(BleScanner(w))
    };
    let scanner = start().ok()?;
    let heard = matches!(tokio::time::timeout(limit, rx.recv()).await, Ok(Some(())));
    if !heard {
        // stopped under us, or switched off meanwhile: that's not silence
        let running = scanner.0.Status().is_ok_and(|s| s == windows::Devices::Bluetooth::Advertisement::BluetoothLEAdvertisementWatcherStatus::Started);
        if !running || !radio_on().await {
            return None;
        }
    }
    Some(heard)
}

async fn radio_on() -> bool {
    let state = async {
        let adapter = windows::Devices::Bluetooth::BluetoothAdapter::GetDefaultAsync()?.await?;
        adapter.GetRadioAsync()?.await?.State()
    };
    state.await.is_ok_and(|s: windows::Devices::Radios::RadioState| s == windows::Devices::Radios::RadioState::On)
}
