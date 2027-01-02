//! Compression between two Drift devices over a link of a set speed: everything arrives intact, only as
//! much crosses the link as should, and it never takes longer than going without.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use drift_core::endpoint::{DeviceType, EndpointInfo};
use drift_core::proto::connections::os_info::OsType;
use drift_net::{Health, LocalIdentity, NoPlatform, ReceiveConfig, ReceiveEvent, Timeouts};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("drift-zip-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn ident(id: &[u8; 4], zip: bool) -> LocalIdentity {
    LocalIdentity { endpoint_id: *id, device_key: None, wifi_direct_device_name: None, os: OsType::Windows, mode: None, zip: Some(zip), sending: None }
}

/// Like source code: shrinks to a third or so, not to nothing.
fn text(n: usize) -> Vec<u8> {
    let words = ["let ", "match ", "self.", "return ", "chunk", "link", "(", ")", ";\n", "    ", "if ", " = ", "0x", "bytes", "::new"];
    let (mut out, mut x) = (Vec::with_capacity(n + 16), 1u32);
    while out.len() < n {
        x = x.wrapping_mul(1664525).wrapping_add(1013904223);
        out.extend_from_slice(words[(x >> 16) as usize % words.len()].as_bytes());
        if x >> 28 == 0 { out.extend_from_slice(x.to_string().as_bytes()); }
    }
    out.truncate(n);
    out
}

fn noise(n: usize) -> Vec<u8> {
    let mut x = 0x9E3779B97F4A7C15u64;
    (0..n).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x >> 32) as u8 }).collect()
}

/// Sends `files` over a link of `mbps`; returns the bytes that crossed it and the seconds it took.
async fn share(tag: &str, files: &[(&str, Vec<u8>)], zips: (bool, bool), mbps: f64) -> (u64, f64) {
    let (src, out) = (tmp(&format!("src-{tag}")), tmp(&format!("out-{tag}")));
    let paths: Vec<PathBuf> = files.iter().map(|(n, d)| { let p = src.join(n); std::fs::write(&p, d).unwrap(); p }).collect();
    let (a, near) = tokio::io::duplex(1 << 20);
    let (far, b) = tokio::io::duplex(1 << 20);
    let crossed = Arc::new(AtomicU64::new(0));
    let (mut near_rd, mut near_wr) = tokio::io::split(near);
    let (mut far_rd, mut far_wr) = tokio::io::split(far);
    let c = crossed.clone();
    tokio::spawn(async move {
        let (mut buf, mut t0, mut moved) = (vec![0u8; 256 * 1024], Instant::now(), 0f64);
        while let Ok(n) = near_rd.read(&mut buf).await {
            if n == 0 { break }
            c.fetch_add(n as u64, Ordering::Relaxed);
            moved += n as f64;
            let ahead = moved / (mbps * 1e6) - t0.elapsed().as_secs_f64();
            if ahead < -0.05 { (t0, moved) = (Instant::now(), 0.0); } // idle time isn't saved up
            if ahead > 0.02 { tokio::time::sleep(Duration::from_secs_f64(ahead)).await; }
            if far_wr.write_all(&buf[..n]).await.is_err() { break }
        }
    });
    tokio::spawn(async move { let _ = tokio::io::copy(&mut far_rd, &mut near_wr).await; });

    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let dir = out.clone();
    let receiver = tokio::spawn(async move {
        let local = ident(b"RECV", zips.1);
        let conn = drift_net::accept(b, &local).await.unwrap();
        let cfg = ReceiveConfig { download_dir: dir, ladder: vec![], health: Arc::new(Health::default()), timeouts: Timeouts::default(), hold_after_switch: None, bluetooth: false, on_their_group: false, share: 1, stall_timeout: Duration::from_secs(10), cancel: None, trusts: Default::default() };
        drift_net::receive::run(conn, &local, &cfg, Arc::new(NoPlatform), rev_tx).await
    });
    let (sev_tx, _sev_rx) = mpsc::unbounded_channel();
    let sender = tokio::spawn(async move {
        let local = ident(b"SEND", zips.0);
        let info = EndpointInfo::new_drift("PC", DeviceType::Laptop).encode();
        let mut conn = drift_net::send::connect(a, &local, &info, &drift_net::send::default_offer()).await.unwrap();
        (conn.peer_drift, conn.bootstrap_lan) = (true, true);
        drift_net::send::run(conn, &local, paths, Arc::new(NoPlatform), Arc::new(Health::default()), None, sev_tx, None).await
    });
    let mut t0 = Instant::now();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(40), rev_rx.recv()).await {
        match ev {
            ReceiveEvent::Request { decision, .. } => { t0 = Instant::now(); let _ = decision.send(true); }
            ReceiveEvent::Completed => break,
            _ => {}
        }
    }
    let took = t0.elapsed().as_secs_f64();
    receiver.await.unwrap().unwrap();
    sender.await.unwrap().unwrap();
    for (n, d) in files {
        assert!(std::fs::read(out.join(n)).unwrap() == *d, "{tag}: {n} arrived changed");
    }
    let _ = (std::fs::remove_dir_all(&src), std::fs::remove_dir_all(&out));
    (crossed.load(Ordering::Relaxed), took)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn only_what_shrinks_is_compressed_and_only_if_both_want_it() {
    let files = [("a.txt", text(12_000_000)), ("b.jpg", noise(8_000_000)), ("empty", vec![]), ("tiny", b"hi".to_vec()), ("c.log", text(3_000_000))];
    let total: u64 = files.iter().map(|f| f.1.len() as u64).sum();
    let mut off = 0.0;
    for (tag, zips) in [("off", (false, false)), ("sender", (true, false)), ("receiver", (false, true)), ("both", (true, true))] {
        let (crossed, took) = share(tag, &files, zips, 40.0).await;
        println!("{tag:>8}: {:.1} MB crossed for {:.1} MB, {took:.2} s", crossed as f64 / 1e6, total as f64 / 1e6);
        if zips == (true, true) {
            assert!(crossed < 8_000_000 + 15_000_000 * 7 / 10, "{crossed}");
            assert!(took < off, "{took:.2} s, {off:.2} s without");
        } else {
            assert!(crossed >= total && crossed < total * 102 / 100, "{tag}: {crossed}");
            off = took;
        }
    }
}

/// `cargo test --release -p drift-net --test zip -- --ignored --nocapture`: several link speeds, with and
/// without, on the files named in DRIFT_ZIP_FILES (or made-up ones).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "a measurement"]
async fn speeds() {
    let _ = tracing_subscriber::fmt().with_env_filter("drift_net::pack=info").without_time().try_init();
    let files: Vec<(String, Vec<u8>)> = match std::env::var("DRIFT_ZIP_FILES") {
        Ok(v) => v.split(';').enumerate().map(|(i, p)| (format!("f{i}"), std::fs::read(p).unwrap())).collect(),
        _ => vec![("f0".into(), text(200_000_000))],
    };
    let mut files: Vec<(&str, Vec<u8>)> = files.iter().map(|(n, d)| (n.as_str(), d.clone())).collect();
    if let Ok(n) = std::env::var("DRIFT_ZIP_REPEAT") {
        for (_, d) in &mut files { *d = d.repeat(n.parse().unwrap()); }
    }
    let speeds = std::env::var("DRIFT_ZIP_SPEEDS").unwrap_or("50 120 400 1000000".into());
    for mbps in speeds.split(' ').map(|s| s.parse::<f64>().unwrap()) {
        for on in [false, true] {
            let (crossed, took) = share(&format!("{mbps}-{on}"), &files, (on, on), mbps).await;
            println!("{mbps:>8} MB/s link, compression {on:>5}: {took:.2} s, {:.1} MB crossed", crossed as f64 / 1e6);
        }
    }
}
