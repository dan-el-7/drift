//! The BlueZ layer against a pretend BlueZ on a bus of its own (tests/fake): no radio involved.
#![cfg(target_os = "linux")]
mod fake;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use drift_platform_linux::bluez;

struct Bus(Child);
impl Drop for Bus {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn until(what: &str, f: impl Fn() -> bool) {
    for _ in 0..100 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("never happened: {what}");
}

/// One test, as they'd share the bus address (an environment variable).
#[test]
fn adverts_scans_and_links() {
    let Ok(mut child) = Command::new("dbus-daemon").args(["--session", "--nofork", "--print-address=1"]).stdout(Stdio::piped()).spawn() else {
        return eprintln!("skipped: no dbus-daemon here");
    };
    let mut address = String::new();
    BufReader::new(child.stdout.take().unwrap()).read_line(&mut address).unwrap();
    let _bus = Bus(child);
    let address = address.trim().to_string();
    unsafe { std::env::set_var("DBUS_SYSTEM_BUS_ADDRESS", &address) }; // before there's any other thread
    let dir = std::env::temp_dir().join(format!("drift-bluez-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    tokio::runtime::Runtime::new().unwrap().block_on(story(&address, &dir.join("calls")));
    let _ = std::fs::remove_dir_all(&dir);
}

async fn story(address: &str, calls: &std::path::Path) {
    let e = bluez::adapter().await.unwrap_err();
    assert!(format!("{e:#}").contains("Bluetooth service"), "no bluetoothd: {e:#}");
    let power = bluez::watch_power();

    let (conn, st) = fake::start(address, calls).await.unwrap();
    let a = bluez::adapter().await.unwrap();
    assert_eq!((a.mac, a.extended_adv), ([2, 0, 0, 0, 0, 1], true));
    until("bluetoothd's start was noticed", || power.is_on()).await;

    // a scanner hears an advert, first as a new device and then again and again
    let heard: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let h = heard.clone();
    let scanner = bluez::scan(0xFEF3, move |d| h.lock().unwrap().push(d)).await.unwrap();
    let data = vec![7u8; 158]; // as long as ours get
    let advert = bluez::advertise(0xFEF3, &data, true).await.unwrap();
    let _beacon = bluez::advertise(0xFE2C, &[1, 2, 3], false).await.unwrap();
    until("the advert is heard repeatedly", || heard.lock().unwrap().len() > 3).await;
    assert!(heard.lock().unwrap().iter().all(|d| *d == data), "only what was asked for");

    // letting go takes it off the air
    drop(scanner);
    until("the scan stopped", || st.lock().unwrap().scanning.is_empty()).await;
    assert!(advert.is_running());
    drop(advert);
    until("the advert stopped", || st.lock().unwrap().adverts.len() == 1).await;

    // a caller comes through with its address
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let server = bluez::serve([0xAB; 16], "NearbySharing", tx).await.unwrap();
    assert!(st.lock().unwrap().connectable);
    // the system's Bluetooth settings close, and take it back
    st.lock().unwrap().connectable = false;
    let props = std::collections::HashMap::from([("Connectable", zbus::zvariant::Value::from(false))]);
    conn.emit_signal(None::<&str>, "/org/bluez/hci0", "org.freedesktop.DBus.Properties", "PropertiesChanged", &("org.bluez.Adapter1", props, Vec::<&str>::new())).await.unwrap();
    until("still reachable", || st.lock().unwrap().connectable).await;
    {
        use std::io::Write;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut out = std::os::unix::net::UnixStream::connect(calls).unwrap();
        out.write_all(&[&[2u8, 0, 0, 0, 0, 1][..], &[0xAB; 16], b"hello"].concat()).unwrap();
        let (mut s, peer) = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await.unwrap().unwrap();
        assert_eq!(peer, "02:00:00:00:00:02");
        // Drift only answers for as long as it takes, then the desktop's agent is in charge again
        assert_eq!(st.lock().unwrap().defaults.len(), 1);
        tokio::time::sleep(Duration::from_secs(5)).await;
        until("the desktop answers again", || st.lock().unwrap().defaults.is_empty()).await;
        assert_eq!(st.lock().unwrap().agents.len(), 1, "ready for the next one");
        // someone who wants to pair for real isn't let in, and Drift steps aside at once
        st.lock().unwrap().pairing = true;
        let mut other = std::os::unix::net::UnixStream::connect(calls).unwrap();
        other.write_all(&[&[2u8, 0, 0, 0, 0, 1][..], &[0xAB; 16]].concat()).unwrap();
        until("Drift was asked", || !st.lock().unwrap().defaults.is_empty()).await;
        until("Drift stepped aside", || st.lock().unwrap().defaults.is_empty()).await;
        assert!(rx.try_recv().is_err(), "not let in");
        drop(server); // hidden again: the running link carries on
        assert!(!st.lock().unwrap().connectable, "put back");
        until("the service is gone", || st.lock().unwrap().profiles.is_empty()).await;
        let mut b = [0; 5];
        s.read_exact(&mut b).await.unwrap();
        assert_eq!(&b, b"hello");
        s.write_all(b"back").await.unwrap();
        let mut b = [0; 4];
        std::io::Read::read_exact(&mut out, &mut b).unwrap();
        assert_eq!(&b, b"back");
    }

    // switched off
    let advert = bluez::advertise(0xFEF3, &data, true).await.unwrap();
    st.lock().unwrap().off = true;
    let props = std::collections::HashMap::from([("Powered", zbus::zvariant::Value::from(false))]);
    conn.emit_signal(None::<&str>, "/org/bluez/hci0", "org.freedesktop.DBus.Properties", "PropertiesChanged", &("org.bluez.Adapter1", props, Vec::<&str>::new())).await.unwrap();
    until("the switch was noticed", || !power.is_on()).await;
    assert!(format!("{:#}", bluez::adapter().await.unwrap_err()).contains("Bluetooth is off"));

    // bluetoothd dies: the advert knows it's gone
    conn.release_name("org.bluez").await.unwrap();
    until("the advert noticed", || !advert.is_running()).await;
}
