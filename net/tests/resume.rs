//! Shares whose link dies carry on where they stopped, on a new connection: nothing asked again, nothing
//! sent twice, nothing lost, and only between the two devices that began.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use drift_core::endpoint::{DeviceType, EndpointInfo};
use drift_core::proto::connections::os_info::OsType;
use drift_net::resume::Sending;
use drift_net::send::{SendEvent, SendItem};
use drift_net::{Health, LocalIdentity, NoPlatform, ReceiveConfig, ReceiveEvent, Timeouts};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::mpsc;

fn tmp(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("drift-resume-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn blob(n: usize, seed: u64) -> Vec<u8> {
    let mut x = seed | 1;
    (0..n).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x >> 24) as u8 }).collect()
}

fn ident(id: &[u8; 4], sending: Option<Arc<Sending>>) -> LocalIdentity {
    LocalIdentity { endpoint_id: *id, device_key: None, wifi_direct_device_name: None, os: OsType::Windows, mode: None, zip: None, sending }
}

#[derive(Debug, Default)]
struct Run {
    ok: bool,
    /// Asked the user, carried on by itself (share, bytes it had), kept for later, finished.
    asked: bool,
    resumed: Option<(u64, u64)>,
    interrupted: bool,
    completed: bool,
    /// What the sender was told is there already.
    skipped: Option<u64>,
    crossed: u64,
}

/// One connection. `cut`: the link dies once this many bytes went to the receiver. `back`: once this
/// many came back from it.
async fn connection(share: u64, paths: &[PathBuf], out: &PathBuf, sending: &Arc<Sending>, cut: u64, back: u64) -> Run {
    broken(share, paths, out, sending, cut, back, false).await
}

/// `silent`: the link doesn't close, it just stops carrying anything. From share 500 up, the receiver takes
/// a minute to notice.
async fn broken(share: u64, paths: &[PathBuf], out: &PathBuf, sending: &Arc<Sending>, cut: u64, back: u64, silent: bool) -> Run {
    let (a, near) = tokio::io::duplex(128 * 1024);
    let (far, b) = tokio::io::duplex(128 * 1024);
    let crossed = Arc::new(AtomicU64::new(0));
    let ((mut nr, mut nw), (mut fr, mut fw)) = (tokio::io::split(near), tokio::io::split(far));
    let c = crossed.clone();
    let proxy = tokio::spawn(async move {
        let there = async {
            let mut buf = vec![0u8; 16 * 1024];
            while let Ok(n) = nr.read(&mut buf).await {
                if n == 0 || c.fetch_add(n as u64, Ordering::Relaxed) + n as u64 > cut || fw.write_all(&buf[..n]).await.is_err() { break }
            }
        };
        let home = async {
            let (mut buf, mut sum) = (vec![0u8; 16 * 1024], 0u64);
            while let Ok(n) = fr.read(&mut buf).await {
                sum += n as u64;
                if n == 0 || sum > back || nw.write_all(&buf[..n]).await.is_err() { break }
            }
        };
        tokio::select! { _ = there => {}, _ = home => {} }
        if silent { std::future::pending::<()>().await }
        // both ends of both pipes drop here: the link is gone
    });
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let cfg = ReceiveConfig {
        download_dir: out.clone(), ladder: vec![], hold_after_switch: None, bluetooth: false, on_their_group: false, share, health: Arc::new(Health::default()),
        timeouts: Timeouts::default(), stall_timeout: if share >= 500 && share < 700 { Duration::from_secs(60) } else { Duration::from_millis(1500) }, cancel: None, trusts: Default::default(),
    };
    let receiver = tokio::spawn(async move {
        let local = ident(b"RECV", None);
        let conn = drift_net::accept(b, &local).await?;
        drift_net::receive::run(conn, &local, &cfg, Arc::new(NoPlatform), rev_tx).await
    });
    let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
    let (paths, sending) = (paths.to_vec(), sending.clone());
    let sender = tokio::spawn(async move {
        let local = ident(b"SEND", Some(sending));
        let info = EndpointInfo::new_drift("Drift PC", DeviceType::Laptop).encode();
        let mut conn = drift_net::send::connect(a, &local, &info, &drift_net::send::default_offer()).await?;
        (conn.peer_drift, conn.bootstrap_lan) = (true, true);
        let items: Vec<SendItem> = drift_net::send::expand(&paths)?;
        drift_net::send::run_items(conn, &local, items, vec![], Arc::new(NoPlatform), Arc::new(Health::default()), None, sev_tx, None).await
    });
    let mut r = Run::default();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(20), rev_rx.recv()).await {
        match ev {
            ReceiveEvent::Request { decision, .. } => { r.asked = true; let _ = decision.send(true); }
            ReceiveEvent::Resumed { share, received, .. } => r.resumed = Some((share, received)),
            ReceiveEvent::Interrupted { .. } => r.interrupted = true,
            ReceiveEvent::Completed => r.completed = true,
            _ => {}
        }
    }
    let _ = receiver.await.unwrap();
    r.ok = tokio::time::timeout(Duration::from_secs(20), sender).await.expect("sender hung").unwrap().is_ok();
    while let Ok(ev) = sev_rx.try_recv() {
        if let SendEvent::Resumed { sent } = ev { r.skipped = Some(sent) }
    }
    proxy.abort();
    r.crossed = crossed.load(Ordering::Relaxed);
    r
}

fn files_in(d: &std::path::Path) -> Vec<String> {
    let mut v = vec![];
    for e in std::fs::read_dir(d).unwrap().flatten() {
        if e.path().is_dir() { v.extend(files_in(&e.path()).into_iter().map(|f| format!("{}/{f}", e.file_name().to_string_lossy()))) } else { v.push(e.file_name().to_string_lossy().into_owned()) }
    }
    v.sort();
    v
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_share_carries_on_through_several_dead_links() {
    let (src, out) = (tmp("src-many"), tmp("out-many"));
    let dir = src.join("Trip");
    std::fs::create_dir_all(dir.join("Day 1")).unwrap();
    let contents = [("Day 1/a.bin", blob(3_000_000, 5)), ("Day 1/empty", vec![]), ("b.bin", blob(5_000_000, 7)), ("c.txt", b"hello ".repeat(200_000)), ("d.bin", blob(2_000_000, 9))];
    for (n, d) in &contents { std::fs::write(dir.join(n), d).unwrap(); }
    let sending = Arc::new(Sending::default());
    let mut total = 0;
    // dies at once, inside the first file, inside the second, inside it again; then works
    for (i, cut) in [900_000u64, 1_500_000, 3_000_000, 700_000, u64::MAX].into_iter().enumerate() {
        let r = connection(100 + i as u64, &[dir.clone()], &out, &sending, cut, u64::MAX).await;
        println!("{i}: {r:?}");
        assert_eq!(r.asked, i == 0, "asked only the first time: {r:?}");
        if i > 0 {
            let (share, had) = r.resumed.expect("carried on");
            assert_eq!(share, 100, "still the first share's number");
            assert_eq!(r.skipped, Some(had), "both agree on what's there");
            assert!(had > 0);
        }
        assert_eq!((r.ok, r.completed, r.interrupted), if i == 4 { (true, true, false) } else { (false, false, true) }, "{r:?}");
        total += r.crossed;
    }
    for (n, d) in &contents { assert!(std::fs::read(out.join("Trip").join(n)).unwrap() == *d, "{n} is wrong"); }
    assert_eq!(files_in(&out), ["Trip/Day 1/a.bin", "Trip/Day 1/empty", "Trip/b.bin", "Trip/c.txt", "Trip/d.bin"], "no copies, no parts left");
    assert!(total < 12_500_000, "sent {total} bytes for 10 MB of files");
}

/// Everything arrived, but the link died before the sender heard so: it learns it, and sends nothing again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lost_last_confirmation_does_not_send_it_again() {
    let mut lost = 0;
    // the confirmation is somewhere in the last bytes back
    for back in (700..2000u64).step_by(100) {
        let (src, out) = (tmp(&format!("src-last{back}")), tmp(&format!("out-last{back}")));
        std::fs::write(src.join("a.bin"), blob(400_000, 3)).unwrap();
        let sending = Arc::new(Sending::default());
        let first = connection(1, &[src.join("a.bin")], &out, &sending, u64::MAX, back).await;
        if first.ok || !first.completed { continue }
        lost += 1;
        let r = connection(2, &[src.join("a.bin")], &out, &sending, u64::MAX, u64::MAX).await;
        assert!(r.ok && !r.asked && r.crossed < 20_000, "{back}: {r:?}");
        assert_eq!(files_in(&out), ["a.bin"]);
    }
    assert!(lost > 0, "never lost just the confirmation");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_changed_file_or_another_sender_starts_over_and_asks() {
    let (src, out) = (tmp("src-other"), tmp("out-other"));
    let f = src.join("a.bin");
    std::fs::write(&f, blob(3_000_000, 5)).unwrap();
    let sending = Arc::new(Sending::default());
    assert!(connection(1, &[f.clone()], &out, &sending, 1_000_000, u64::MAX).await.interrupted);
    // same name and size, but someone else
    let r = connection(2, &[f.clone()], &out, &Arc::new(Sending::default()), 1_000_000, u64::MAX).await;
    assert!(r.asked && r.resumed.is_none(), "{r:?}");
    // the same sender, but the file is another one now
    tokio::time::sleep(Duration::from_millis(30)).await;
    std::fs::write(&f, blob(3_000_000, 6)).unwrap();
    let r = connection(3, &[f.clone()], &out, &sending, u64::MAX, u64::MAX).await;
    assert!(r.ok && r.asked && r.resumed.is_none() && r.skipped.is_none(), "{r:?}");
    let got: Vec<_> = files_in(&out).into_iter().filter(|n| !n.ends_with(".part")).collect();
    assert_eq!(got.len(), 1);
    assert!(std::fs::read(out.join(&got[0])).unwrap() == blob(3_000_000, 6), "not a mix of the two");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_the_user_gave_up_is_deleted() {
    let (src, out) = (tmp("src-forget"), tmp("out-forget"));
    std::fs::write(src.join("a.bin"), blob(3_000_000, 5)).unwrap();
    let sending = Arc::new(Sending::default());
    assert!(connection(777, &[src.join("a.bin")], &out, &sending, 1_000_000, u64::MAX).await.interrupted);
    assert_eq!(files_in(&out), ["a.bin.part"]);
    drift_net::resume::forget(777);
    assert!(files_in(&out).is_empty());
    let r = connection(778, &[src.join("a.bin")], &out, &sending, u64::MAX, u64::MAX).await;
    assert!(!r.asked && r.resumed.is_none() && !r.completed, "turned away without a question: {r:?}");
    assert!(files_in(&out).is_empty());
}

/// A link that goes silent without closing (out of range) is noticed on both sides, and soon.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_silent_link_is_given_up_soon() {
    let (src, out) = (tmp("src-silent"), tmp("out-silent"));
    std::fs::write(src.join("a.bin"), blob(6_000_000, 5)).unwrap();
    let sending = Arc::new(Sending::default());
    let t = std::time::Instant::now();
    let r = broken(1, &[src.join("a.bin")], &out, &sending, 2_000_000, u64::MAX, true).await;
    assert!(!r.ok && r.interrupted, "{r:?}");
    assert!(t.elapsed() < Duration::from_secs(13), "took {:?}", t.elapsed());
    let r = connection(2, &[src.join("a.bin")], &out, &sending, u64::MAX, u64::MAX).await;
    assert!(r.ok && !r.asked && std::fs::read(out.join("a.bin")).unwrap() == blob(6_000_000, 5), "{r:?}");
}

/// The sender notices first and is back while the receiver still trusts the old link (seen phone to PC).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_sender_back_early_takes_its_share_over() {
    let (src, out) = (tmp("src-early"), tmp("out-early"));
    std::fs::write(src.join("a.bin"), blob(6_000_000, 5)).unwrap();
    let sending = Arc::new(Sending::default());
    let (paths, o, s) = (vec![src.join("a.bin")], out.clone(), sending.clone());
    let old = tokio::spawn(async move { broken(500, &paths, &o, &s, 2_000_000, u64::MAX, true).await });
    tokio::time::sleep(Duration::from_millis(2500)).await; // sent what it could; nobody has noticed yet
    // a stranger who knows nothing can't end it
    let r = connection(501, &[src.join("a.bin")], &out, &Arc::new(Sending::default()), u64::MAX, u64::MAX).await;
    assert!(r.asked && r.ok && !old.is_finished(), "{r:?}");
    let r = connection(502, &[src.join("a.bin")], &out, &sending, u64::MAX, u64::MAX).await;
    assert!(r.ok && !r.asked, "{r:?}");
    let (share, had) = r.resumed.unwrap();
    assert!(share == 500 && had > 1_000_000 && r.crossed < 5_500_000, "{r:?}");
    assert!(old.await.unwrap().interrupted);
    assert_eq!(files_in(&out).len(), 2, "the stranger's copy and ours");
    for f in files_in(&out) { assert!(std::fs::read(out.join(f)).unwrap() == blob(6_000_000, 5)); }
}
