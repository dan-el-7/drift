//! How much Bluetooth this PC hears in 8 s, and how much of it is Quick Share or Drift.
//! `cargo run -p drift-platform-win --example hear`
#[cfg(windows)]
fn main() -> windows::core::Result<()> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    use windows::Devices::Bluetooth::Advertisement::*;
    use windows::Foundation::TypedEventHandler;
    let heard: Arc<Mutex<HashMap<u64, (u32, bool, i16)>>> = Default::default();
    let w = BluetoothLEAdvertisementWatcher::new()?;
    w.SetScanningMode(BluetoothLEScanningMode::Active)?;
    w.SetAllowExtendedAdvertisements(true)?; // as phones with Drift send them
    let h = heard.clone();
    w.Received(&TypedEventHandler::new(move |_, a: windows::core::Ref<BluetoothLEAdvertisementReceivedEventArgs>| {
        if let Some(a) = a.as_ref() {
            let mut ours = false;
            for s in a.Advertisement()?.DataSections()? {
                if s.DataType()? == 0x16 {
                    let r = windows::Storage::Streams::DataReader::FromBuffer(&s.Data()?)?;
                    if r.UnconsumedBufferLength()? >= 2 { ours |= [r.ReadByte()?, r.ReadByte()?] == [0xF3, 0xFE]; }
                }
            }
            let mut m = h.lock().unwrap();
            let e = m.entry(a.BluetoothAddress()?).or_default();
            (e.0, e.1, e.2) = (e.0 + 1, e.1 | ours, a.RawSignalStrengthInDBm()?);
        }
        Ok(())
    }))?;
    w.Start()?;
    std::thread::sleep(std::time::Duration::from_secs(8));
    println!("status {:?}", w.Status()?);
    let m = heard.lock().unwrap();
    println!("{} adverts from {} devices", m.values().map(|v| v.0).sum::<u32>(), m.len());
    for v in m.values().filter(|v| v.1) { println!("  Quick Share/Drift: {} adverts at {} dBm", v.0, v.2); }
    Ok(())
}
#[cfg(not(windows))]
fn main() {}
