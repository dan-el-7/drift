//! Drift sender ↔ Drift receiver over an in-memory pipe: handshake, PIN,
//! PairedKey exchange, introduction, accept, file transfer, completion.
//! No radios, no phone — protocol regressions show up here first.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use drift_core::endpoint::{DeviceType, EndpointInfo};
use drift_core::proto::connections::os_info::OsType;
use drift_net::send::SendEvent;
use drift_net::{Health, LocalIdentity, NoPlatform, ReceiveConfig, ReceiveEvent, Timeouts};
use tokio::sync::mpsc;

fn tmpdir(tag: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("drift-e2e-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn ident(id: &[u8; 4]) -> LocalIdentity {
    LocalIdentity { endpoint_id: *id, device_key: None, wifi_direct_device_name: None, os: OsType::Windows, mode: None, zip: None, sending: None }
}

fn recv_cfg(dir: PathBuf) -> ReceiveConfig {
    ReceiveConfig {
        download_dir: dir,
        ladder: vec![],
        hold_after_switch: None,
        bluetooth: false, on_their_group: false,
        share: 1,
        health: Arc::new(Health::default()),
        timeouts: Timeouts::default(),
        stall_timeout: Duration::from_secs(6),
        cancel: None, trusts: Default::default(),
    }
}

/// Run one share; `accept` decides on the receiver. Returns (sender events, receiver events).
async fn share(files: Vec<PathBuf>, out: PathBuf, accept: bool) -> (Vec<SendEvent>, Vec<ReceiveEvent>) {
    let (a, b) = tokio::io::duplex(1 << 20);
    let rx_local = ident(b"RECV");
    let tx_local = ident(b"SEND");

    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let receiver = tokio::spawn(async move {
        let conn = drift_net::accept(b, &rx_local).await.expect("accept");
        drift_net::receive::run(conn, &rx_local, &recv_cfg(out), Arc::new(NoPlatform), rev_tx).await
    });

    let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
    let sender = tokio::spawn(async move {
        let info = EndpointInfo::new_visible("Test PC", DeviceType::Laptop).encode();
        let offer = drift_net::send::default_offer();
        let conn = drift_net::send::connect(a, &tx_local, &info, &offer).await.expect("connect");
        drift_net::send::run(conn, &tx_local, files, Arc::new(NoPlatform), Arc::new(Health::default()), None, sev_tx, None).await
    });

    let mut r_events = vec![];
    let mut s_events = vec![];
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    let (mut r_open, mut s_open) = (true, true);
    while r_open || s_open {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => panic!("share timed out; sender {s_events:?}"),
            ev = rev_rx.recv(), if r_open => match ev {
                Some(ReceiveEvent::Request { decision, .. }) => { let _ = decision.send(accept); }
                Some(ev) => r_events.push(ev),
                None => r_open = false,
            },
            ev = sev_rx.recv(), if s_open => match ev {
                Some(ev) => s_events.push(ev),
                None => s_open = false,
            },
        }
    }
    let _ = sender.await.unwrap();
    let _ = receiver.await.unwrap();
    (s_events, r_events)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drift_to_drift_files_arrive_intact() {
    let src = tmpdir("src");
    let out = tmpdir("out");
    let small = src.join("note.txt");
    std::fs::write(&small, b"hello drift").unwrap();
    let big = src.join("blob.bin");
    let data: Vec<u8> = (0..3_000_000u32).map(|i| (i.wrapping_mul(2654435761) >> 13) as u8).collect();
    std::fs::write(&big, &data).unwrap();

    let (s, r) = share(vec![small, big], out.clone(), true).await;

    assert!(s.iter().any(|e| matches!(e, SendEvent::Accepted)), "sender events: {s:?}");
    assert!(s.iter().any(|e| matches!(e, SendEvent::Completed)), "sender events: {s:?}");
    assert!(r.iter().any(|e| matches!(e, ReceiveEvent::Completed)));
    assert_eq!(std::fs::read(out.join("note.txt")).unwrap(), b"hello drift");
    assert_eq!(std::fs::read(out.join("blob.bin")).unwrap(), data);
    // No leftover partial files.
    assert!(std::fs::read_dir(&out).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".part")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decline_is_reported_and_nothing_is_written() {
    let src = tmpdir("src2");
    let out = tmpdir("out2");
    let f = src.join("x.bin");
    std::fs::write(&f, vec![1u8; 1000]).unwrap();

    let (s, r) = share(vec![f], out.clone(), false).await;

    assert!(s.iter().any(|e| matches!(e, SendEvent::Declined(_))), "sender events: {s:?}");
    assert!(r.iter().any(|e| matches!(e, ReceiveEvent::Declined)));
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
}

/// Fault injection: forward the first `budget` bytes sender→receiver, then go
/// silent (receiver→sender keeps flowing). Models a link that dies mid-transfer.
async fn stalling_proxy(
    sender_side: tokio::io::DuplexStream,
    receiver_side: tokio::io::DuplexStream,
    budget: usize,
) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut sr, mut sw) = tokio::io::split(sender_side);
    let (mut rr, mut rw) = tokio::io::split(receiver_side);
    tokio::spawn(async move {
        let _ = tokio::io::copy(&mut rr, &mut sw).await;
    });
    let mut left = budget;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = match sr.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => n,
        };
        if left == 0 {
            continue; // swallow: the link is "dead"
        }
        let k = n.min(left);
        if rw.write_all(&buf[..k]).await.is_err() {
            break;
        }
        left -= k;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stalled_link_is_detected_and_part_file_kept() {
    let src = tmpdir("src3");
    let out = tmpdir("out3");
    let f = src.join("big.bin");
    std::fs::write(&f, vec![7u8; 4_000_000]).unwrap();

    let (a, a_far) = tokio::io::duplex(1 << 20);
    let (b_far, b) = tokio::io::duplex(1 << 20);
    tokio::spawn(stalling_proxy(a_far, b_far, 600_000));

    let rx_local = ident(b"RECV");
    let tx_local = ident(b"SEND");
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let mut cfg = recv_cfg(out.clone());
    cfg.stall_timeout = Duration::from_millis(250); // bootstrap limit = 4x = 1 s
    let receiver = tokio::spawn(async move {
        let conn = drift_net::accept(b, &rx_local).await.expect("accept");
        drift_net::receive::run(conn, &rx_local, &cfg, Arc::new(NoPlatform), rev_tx).await
    });
    let (sev_tx, _sev_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let info = EndpointInfo::new_visible("Test PC", DeviceType::Laptop).encode();
        let conn = drift_net::send::connect(a, &tx_local, &info, &drift_net::send::default_offer()).await.expect("connect");
        drift_net::send::run(conn, &tx_local, vec![f], Arc::new(NoPlatform), Arc::new(Health::default()), None, sev_tx, None).await
    });

    let mut stalled = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, rev_rx.recv()).await {
        match ev {
            ReceiveEvent::Request { decision, .. } => {
                let _ = decision.send(true);
            }
            ReceiveEvent::Stalled { .. } => stalled = true,
            _ => {}
        }
    }
    assert!(stalled, "receiver never reported the stall");
    assert!(receiver.await.unwrap().is_err(), "a stalled share should end with an error");
    let parts: Vec<_> = std::fs::read_dir(&out).unwrap().map(|e| e.unwrap().path()).collect();
    let part = parts.iter().find(|p| p.to_string_lossy().ends_with(".part")).unwrap_or_else(|| panic!("partial file should be kept for resume: {parts:?}"));
    // what arrived before the stall is on disk (not lost in the write buffer)
    let len = std::fs::metadata(part).unwrap().len();
    assert!(len > 0 && len < 4_000_000, "partial file should hold the bytes that arrived, has {len}");
}

/// Cancel mid-transfer from either side: the other side is told (sharing CANCEL), both end
/// cleanly, and no partial file is left behind.
async fn cancel_mid_transfer(receiver_cancels: bool, tag: &str) -> (Vec<SendEvent>, Vec<ReceiveEvent>, PathBuf) {
    let src = tmpdir(&format!("src-{tag}"));
    let out = tmpdir(&format!("out-{tag}"));
    let f = src.join("big.bin");
    std::fs::write(&f, vec![9u8; 40_000_000]).unwrap();
    let (a, b) = tokio::io::duplex(1 << 20);
    let rx_local = ident(b"RECV");
    let tx_local = ident(b"SEND");
    let r_cancel = Arc::new(tokio::sync::Notify::new());
    let s_cancel = Arc::new(tokio::sync::Notify::new());
    let mut cfg = recv_cfg(out.clone());
    cfg.cancel = Some(r_cancel.clone());
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let receiver = tokio::spawn(async move {
        let conn = drift_net::accept(b, &rx_local).await.expect("accept");
        drift_net::receive::run(conn, &rx_local, &cfg, Arc::new(NoPlatform), rev_tx).await
    });
    let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
    let sc = s_cancel.clone();
    let sender = tokio::spawn(async move {
        let info = EndpointInfo::new_visible("Test PC", DeviceType::Laptop).encode();
        let conn = drift_net::send::connect(a, &tx_local, &info, &drift_net::send::default_offer()).await.expect("connect");
        drift_net::send::run(conn, &tx_local, vec![f], Arc::new(NoPlatform), Arc::new(Health::default()), None, sev_tx, Some(sc)).await
    });
    let (mut r_events, mut s_events) = (vec![], vec![]);
    let (mut r_open, mut s_open, mut fired) = (true, true, false);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while r_open || s_open {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => panic!("timed out; sender {s_events:?} receiver {} events", r_events.len()),
            ev = rev_rx.recv(), if r_open => match ev {
                Some(ReceiveEvent::Request { decision, .. }) => { let _ = decision.send(true); }
                Some(ev) => {
                    if !fired && matches!(ev, ReceiveEvent::Progress { received, .. } if received > 0) {
                        fired = true;
                        if receiver_cancels { r_cancel.notify_one() } else { s_cancel.notify_one() }
                    }
                    r_events.push(ev)
                }
                None => r_open = false,
            },
            ev = sev_rx.recv(), if s_open => match ev { Some(ev) => s_events.push(ev), None => s_open = false },
        }
    }
    assert!(receiver.await.unwrap().is_ok());
    assert!(sender.await.unwrap().is_ok());
    (s_events, r_events, out)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_cancel_tells_the_sender() {
    let (s, r, out) = cancel_mid_transfer(true, "rc").await;
    assert!(s.iter().any(|e| matches!(e, SendEvent::Cancelled)), "sender should hear the cancel: {s:?}");
    assert!(r.iter().any(|e| matches!(e, ReceiveEvent::Cancelled)));
    assert!(!s.iter().any(|e| matches!(e, SendEvent::Completed)));
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "partial file removed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_cancel_tells_the_receiver() {
    let (s, r, out) = cancel_mid_transfer(false, "sc").await;
    assert!(s.iter().any(|e| matches!(e, SendEvent::Cancelled)));
    assert!(r.iter().any(|e| matches!(e, ReceiveEvent::Cancelled)), "receiver should hear the cancel ({} events)", r.len());
    assert!(!r.iter().any(|e| matches!(e, ReceiveEvent::Completed)));
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "partial file removed");
}

/// A link (and a file with it) arrives as text with the right kind and content.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn links_and_text_arrive() {
    use drift_core::proto::sharing::text_metadata::Type as K;
    let src = tmpdir("src-text");
    let out = tmpdir("out-text");
    let f = src.join("note.txt");
    std::fs::write(&f, b"with a link").unwrap();
    let (a, b) = tokio::io::duplex(1 << 20);
    let rx_local = ident(b"RECV");
    let tx_local = ident(b"SEND");
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let receiver = tokio::spawn(async move {
        let conn = drift_net::accept(b, &rx_local).await.expect("accept");
        drift_net::receive::run(conn, &rx_local, &recv_cfg(out), Arc::new(NoPlatform), rev_tx).await
    });
    let (sev_tx, _sev_rx) = mpsc::unbounded_channel();
    let texts = vec![drift_core::send::OutgoingText::new(K::Url, "https://example.com/a?b=c")];
    let sender = tokio::spawn(async move {
        let info = EndpointInfo::new_visible("Test PC", DeviceType::Laptop).encode();
        let conn = drift_net::send::connect(a, &tx_local, &info, &drift_net::send::default_offer()).await.expect("connect");
        drift_net::send::run_with(conn, &tx_local, vec![f], texts, Arc::new(NoPlatform), Arc::new(Health::default()), None, sev_tx, None).await
    });
    let (mut got, mut completed, mut announced) = (None, false, 0);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, rev_rx.recv()).await {
        match ev {
            ReceiveEvent::Request { texts, decision, .. } => {
                announced = texts.len();
                let _ = decision.send(true);
            }
            ReceiveEvent::Text { content, .. } => got = Some(content),
            ReceiveEvent::Completed => completed = true,
            _ => {}
        }
    }
    let _ = sender.await;
    let _ = receiver.await;
    assert_eq!(announced, 1, "the introduction lists the link");
    assert_eq!(got.as_deref(), Some("https://example.com/a?b=c"));
    assert!(completed);
}

/// Trust between Drift devices: each side proves its device key in the session; a peer without
/// the Drift tag (stock Quick Share) never gets ours and isn't trusted.
async fn trust_session(sender_drift: bool) -> (Option<drift_core::trust::PeerKey>, bool, Option<drift_core::trust::PeerKey>, [u8; 6], [u8; 6]) {
    use drift_core::trust::DeviceKey;
    let src = tmpdir(&format!("src-trust-{sender_drift}"));
    let out = tmpdir(&format!("out-trust-{sender_drift}"));
    let f = src.join("hi.txt");
    std::fs::write(&f, b"hello").unwrap();
    let rk = Arc::new(DeviceKey::generate());
    let sk = Arc::new(DeviceKey::generate());
    let (rid, sid) = (rk.key_id(), sk.key_id());
    let (a, b) = tokio::io::duplex(1 << 20);
    let mut rx_local = ident(b"RECV");
    rx_local.device_key = Some(rk);
    let mut tx_local = ident(b"SEND");
    if sender_drift { tx_local.device_key = Some(sk); }
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let receiver = tokio::spawn(async move {
        let conn = drift_net::accept(b, &rx_local).await.expect("accept");
        drift_net::receive::run(conn, &rx_local, &recv_cfg(out), Arc::new(NoPlatform), rev_tx).await
    });
    let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
    let sender = tokio::spawn(async move {
        let info = if sender_drift { EndpointInfo::new_drift("Drift PC", DeviceType::Laptop) } else { EndpointInfo::new_visible("Phone", DeviceType::Phone) };
        let mut conn = drift_net::send::connect(a, &tx_local, &info.encode(), &drift_net::send::default_offer()).await.expect("connect");
        conn.peer_drift = true; // the receiver advertises the Drift tag
        drift_net::send::run(conn, &tx_local, vec![f], Arc::new(NoPlatform), Arc::new(Health::default()), None, sev_tx, None).await
    });
    let (mut r_key, mut r_drift, mut s_key) = (None, false, None);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let (mut r_open, mut s_open) = (true, true);
    while r_open || s_open {
        tokio::select! {
            _ = tokio::time::sleep_until(deadline) => panic!("timed out"),
            ev = rev_rx.recv(), if r_open => match ev {
                Some(ReceiveEvent::Request { drift, peer_key, decision, .. }) => { r_drift = drift; r_key = peer_key; let _ = decision.send(true); }
                Some(_) => {}
                None => r_open = false,
            },
            ev = sev_rx.recv(), if s_open => match ev {
                Some(SendEvent::PeerKey(k)) => s_key = Some(k),
                Some(_) => {}
                None => s_open = false,
            },
        }
    }
    let _ = sender.await;
    let _ = receiver.await;
    (r_key, r_drift, s_key, rid, sid)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drift_devices_prove_their_keys_to_each_other() {
    let (r_key, r_drift, s_key, rid, sid) = trust_session(true).await;
    assert!(r_drift, "receiver sees the Drift tag");
    assert_eq!(r_key.map(|k| k.id), Some(sid), "receiver verified the sender's key");
    assert_eq!(s_key.map(|k| k.id), Some(rid), "sender verified the receiver's key");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stock_senders_are_not_trusted() {
    let (r_key, r_drift, _s_key, _rid, _sid) = trust_session(false).await;
    assert!(!r_drift, "no Drift tag");
    assert_eq!(r_key, None, "no device key from a stock sender");
}

/// Drift to Drift. `cut_after`: stop delivering to the receiver after this many bytes and hang up a
/// moment later, as a link that dies with data still on the way.
async fn drift_share(files: Vec<PathBuf>, out: PathBuf, cut_after: Option<usize>) -> (anyhow::Result<()>, Vec<SendEvent>, Vec<ReceiveEvent>) {
    let (a, a_far) = tokio::io::duplex(1 << 23);
    let (b_far, b) = tokio::io::duplex(1 << 20);
    let link = tokio::spawn(async move {
        let (mut a_far, mut b_far) = (a_far, b_far);
        match cut_after {
            None => { let _ = tokio::io::copy_bidirectional(&mut a_far, &mut b_far).await; }
            Some(n) => { let _ = tokio::time::timeout(Duration::from_secs(3), stalling_proxy(a_far, b_far, n)).await; }
        }
    });
    let (rx_local, tx_local) = (ident(b"RECV"), ident(b"SEND"));
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let receiver = tokio::spawn(async move {
        let conn = drift_net::accept(b, &rx_local).await.expect("accept");
        let mut cfg = recv_cfg(out);
        cfg.stall_timeout = Duration::from_millis(500);
        drift_net::receive::run(conn, &rx_local, &cfg, Arc::new(NoPlatform), rev_tx).await
    });
    let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
    let sender = tokio::spawn(async move {
        let info = EndpointInfo::new_drift("Drift PC", DeviceType::Laptop).encode();
        let mut conn = drift_net::send::connect(a, &tx_local, &info, &drift_net::send::default_offer()).await.expect("connect");
        conn.peer_drift = true;
        conn.bootstrap_lan = true;
        drift_net::send::run(conn, &tx_local, files, Arc::new(NoPlatform), Arc::new(Health::default()), None, sev_tx, None).await
    });
    let mut r = vec![];
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(20), rev_rx.recv()).await {
        match ev {
            ReceiveEvent::Request { decision, .. } => { let _ = decision.send(true); }
            ev => r.push(ev),
        }
    }
    let _ = receiver.await;
    let result = tokio::time::timeout(Duration::from_secs(20), sender).await.expect("sender hung").unwrap();
    link.abort();
    let mut s = vec![];
    while let Ok(ev) = sev_rx.try_recv() { s.push(ev); }
    (result, s, r)
}

/// Doesn't compress, so what crosses the link is what the test says.
fn blob(n: usize) -> Vec<u8> {
    let mut x = n as u64 | 1;
    (0..n).map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; (x >> 24) as u8 }).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_folder_arrives_with_its_structure() {
    let src = tmpdir("src-folder");
    let out = tmpdir("out-folder");
    let trip = src.join("Trip");
    std::fs::create_dir_all(trip.join("Day 1/raw")).unwrap();
    std::fs::create_dir_all(trip.join("nothing here")).unwrap();
    std::fs::write(trip.join("plan.txt"), b"plan").unwrap();
    std::fs::write(trip.join(".hidden"), b"dot").unwrap();
    std::fs::write(trip.join("empty.bin"), b"").unwrap();
    std::fs::write(trip.join("Day 1/raw/a.bin"), blob(700_000)).unwrap();
    std::fs::write(trip.join("Day 1/plan.txt"), b"other plan").unwrap();
    std::fs::create_dir_all(out.join("Trip")).unwrap(); // one from before: left alone

    let (res, s, r) = drift_share(vec![trip], out.clone(), None).await;
    res.unwrap();
    let got = out.join("Trip (1)");
    assert_eq!(std::fs::read(got.join("plan.txt")).unwrap(), b"plan");
    assert_eq!(std::fs::read(got.join(".hidden")).unwrap(), b"dot");
    assert_eq!(std::fs::read(got.join("empty.bin")).unwrap(), b"");
    assert_eq!(std::fs::read(got.join("Day 1/raw/a.bin")).unwrap(), blob(700_000));
    assert_eq!(std::fs::read(got.join("Day 1/plan.txt")).unwrap(), b"other plan");
    assert_eq!(std::fs::read_dir(out.join("Trip")).unwrap().count(), 0, "an older folder isn't mixed into");
    assert!(r.iter().any(|e| matches!(e, ReceiveEvent::Completed)));
    let mut saved: Vec<usize> = s.iter().filter_map(|e| match e { SendEvent::FileSaved { index } => Some(*index), _ => None }).collect();
    saved.sort();
    assert_eq!(saved, [0, 1, 2, 3, 4], "the receiver confirms every file: {s:?}");
}

/// Everything was written, but the link died with the last of it on the way: that's a failure, and the
/// sender knows which files did arrive.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_link_lost_at_the_end_is_not_a_success() {
    let src = tmpdir("src-cut");
    let out = tmpdir("out-cut");
    let (a, b) = (src.join("a.bin"), src.join("b.bin"));
    std::fs::write(&a, blob(500_000)).unwrap();
    std::fs::write(&b, blob(3_000_000)).unwrap();
    let (res, s, _r) = drift_share(vec![a, b], out, Some(2_000_000)).await;
    assert!(res.is_err(), "reported as sent: {s:?}");
    assert!(!s.iter().any(|e| matches!(e, SendEvent::Completed)));
    assert!(s.iter().any(|e| matches!(e, SendEvent::FileSaved { index: 0 })), "{s:?}");
    assert!(!s.iter().any(|e| matches!(e, SendEvent::FileSaved { index: 1 })), "{s:?}");
}

/// A direct link that's just this machine: the receiver "hosts" it, the sender "joins" it.
struct Loopback(Arc<std::sync::atomic::AtomicUsize>);
impl drift_net::Platform for Loopback {
    fn host_group(&self) -> drift_net::upgrade::BoxFuture<'_, anyhow::Result<drift_net::upgrade::HostedGroup>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async {
            Ok(drift_net::upgrade::HostedGroup { ssid: "DIRECT-test".into(), password: "12345678".into(), ip: std::net::Ipv4Addr::LOCALHOST, device_name: Some("test".into()), frequency: 5180, guard: Box::new(()) })
        })
    }
    fn join_group(&self, _offer: drift_net::upgrade::GroupOffer) -> drift_net::upgrade::BoxFuture<'_, anyhow::Result<drift_net::upgrade::JoinedGroup>> {
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(drift_net::upgrade::JoinedGroup { remote_ip: "127.0.0.1".into(), local_ip: "127.0.0.1".into(), guard: Box::new(()) }) })
    }
}

/// One share between two Drift devices with these modes; returns the modes each side settled on, the link
/// it ended on, and how often either side touched Wi-Fi Direct.
async fn share_with_modes(tx_mode: drift_net::mode::Mode, rx_mode: drift_net::mode::Mode, tag: &str) -> (Option<drift_net::mode::Mode>, Option<drift_net::mode::Mode>, Vec<&'static str>, usize) {
    let (src, out) = (tmpdir(&format!("src-{tag}")), tmpdir(&format!("out-{tag}")));
    let f = src.join("a.bin");
    std::fs::write(&f, blob(6_000_000)).unwrap();
    let touched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let (a, b) = tokio::io::duplex(1 << 20);
    let (mut rx_local, mut tx_local) = (ident(b"RECV"), ident(b"SEND"));
    (rx_local.mode, tx_local.mode) = (Some(rx_mode), Some(tx_mode));
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let (p1, p2, dir) = (Arc::new(Loopback(touched.clone())), Arc::new(Loopback(touched.clone())), out.clone());
    let receiver = tokio::spawn(async move {
        let conn = drift_net::accept(b, &rx_local).await.expect("accept");
        let mut cfg = recv_cfg(dir);
        cfg.ladder = vec![drift_net::Rung::PcHostedDirect];
        drift_net::receive::run(conn, &rx_local, &cfg, p1, rev_tx).await
    });
    let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
    let sender = tokio::spawn(async move {
        let info = EndpointInfo::new_drift("Drift PC", DeviceType::Laptop).encode();
        let mut conn = drift_net::send::connect(a, &tx_local, &info, &drift_net::send::default_offer()).await.expect("connect");
        conn.peer_drift = true;
        drift_net::send::run(conn, &tx_local, vec![f], p2, Arc::new(Health::default()), None, sev_tx, None).await
    });
    let mut rx_used = None;
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(20), rev_rx.recv()).await {
        match ev {
            ReceiveEvent::Request { decision, .. } => { let _ = decision.send(true); }
            ReceiveEvent::Mode(m) => rx_used = Some(m),
            _ => {}
        }
    }
    receiver.await.unwrap().unwrap();
    tokio::time::timeout(Duration::from_secs(10), sender).await.expect("sender hung").unwrap().unwrap();
    let (mut tx_used, mut links) = (None, vec![]);
    while let Ok(ev) = sev_rx.try_recv() {
        match ev {
            SendEvent::Mode(m) => tx_used = Some(m),
            SendEvent::MediumChanged { medium, .. } => links.push(medium),
            _ => {}
        }
    }
    assert_eq!(std::fs::read(out.join("a.bin")).unwrap(), blob(6_000_000), "{tag}: arrived intact");
    (tx_used, rx_used, links, touched.load(std::sync::atomic::Ordering::SeqCst))
}

/// One after the other: they share the fixed ports a hosted link listens on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_sides_follow_the_safer_mode() {
    use drift_net::mode::Mode::*;
    for (tx, rx, want) in [(WifiOnly, Dual, WifiOnly), (Dual, WifiOnly, WifiOnly), (Dual, Direct, Direct), (Dual, Dual, Dual)] {
        let (t, r, links, touched) = share_with_modes(tx, rx, &format!("{}-{}", tx.name(), rx.name())).await;
        assert_eq!((t, r), (Some(want), Some(want)), "{tx:?} to {rx:?}");
        if want == WifiOnly {
            assert_eq!((touched, links.len()), (0, 0), "{tx:?} to {rx:?}: Wi-Fi Direct was used: {links:?}");
        } else {
            assert!(touched > 0 && !links.is_empty(), "{tx:?} to {rx:?}: no direct link");
        }
    }
}

/// From Bluetooth: the shared network first, then the direct link; or straight to the direct link where
/// the network is known to keep devices apart. (The receiver is a PC, the sender a phone.)
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_bluetooth_start_steps_over_the_network_to_the_direct_link() {
    if drift_net::upgrade::lan_ip().is_none() { return } // no network on this machine
    for apart in [false, true] {
        let (src, out) = (tmpdir(&format!("src-step{apart}")), tmpdir(&format!("out-step{apart}")));
        let f = src.join("a.bin");
        std::fs::write(&f, blob(20_000_000)).unwrap();
        let (a, b) = tokio::io::duplex(64 * 1024);
        let touched = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (p1, p2) = (Arc::new(Loopback(touched.clone())), Arc::new(Loopback(touched)));
        let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
        let mut cfg = recv_cfg(out.clone());
        cfg.bluetooth = true;
        if apart { cfg.health.record_lan_first(false); }
        let receiver = tokio::spawn(async move {
            let conn = drift_net::accept(b, &ident(b"RECV")).await.unwrap();
            drift_net::receive::run(conn, &ident(b"RECV"), &cfg, p1, rev_tx).await
        });
        let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
        let sender = tokio::spawn(async move {
            let info = EndpointInfo::new_drift("Drift phone", DeviceType::Phone).encode();
            let mut conn = drift_net::send::connect(a, &ident(b"SEND"), &info, &drift_net::send::default_offer()).await.unwrap();
            conn.peer_drift = true;
            drift_net::send::run(conn, &ident(b"SEND"), vec![f], p2, Arc::new(Health::default()), None, sev_tx, None).await
        });
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(20), rev_rx.recv()).await {
            if let ReceiveEvent::Request { decision, .. } = ev { let _ = decision.send(true); }
        }
        receiver.await.unwrap().unwrap();
        tokio::time::timeout(Duration::from_secs(10), sender).await.expect("sender hung").unwrap().unwrap();
        assert_eq!(std::fs::read(out.join("a.bin")).unwrap(), blob(20_000_000));
        let mut links = vec![];
        while let Ok(ev) = sev_rx.try_recv() {
            if let SendEvent::MediumChanged { medium, .. } = ev { links.push(medium) }
        }
        let direct = drift_net::Rung::PcHostedDirect.label();
        assert_eq!(links, if apart { vec![direct] } else { vec!["Wi-Fi LAN", direct] }, "apart: {apart}");
    }
}

/// A direct link (this machine) that takes a while to come up.
struct Late(Duration);
impl drift_net::Platform for Late {
    fn host_group(&self) -> drift_net::upgrade::BoxFuture<'_, anyhow::Result<drift_net::upgrade::HostedGroup>> {
        Loopback(Default::default()).host_group_owned()
    }
    fn join_group(&self, _offer: drift_net::upgrade::GroupOffer) -> drift_net::upgrade::BoxFuture<'_, anyhow::Result<drift_net::upgrade::JoinedGroup>> {
        Box::pin(async {
            tokio::time::sleep(self.0).await;
            Ok(drift_net::upgrade::JoinedGroup { remote_ip: "127.0.0.1".into(), local_ip: "127.0.0.1".into(), guard: Box::new(()) })
        })
    }
}
impl Loopback {
    fn host_group_owned(self) -> drift_net::upgrade::BoxFuture<'static, anyhow::Result<drift_net::upgrade::HostedGroup>> {
        Box::pin(async move { drift_net::Platform::host_group(&self).await })
    }
}

/// The direct link can't be joined at first.
struct SecondTime(std::sync::atomic::AtomicU32);
impl drift_net::Platform for SecondTime {
    fn join_group(&self, _offer: drift_net::upgrade::GroupOffer) -> drift_net::upgrade::BoxFuture<'_, anyhow::Result<drift_net::upgrade::JoinedGroup>> {
        let n = self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async move {
            anyhow::ensure!(n >= 1, "not found");
            Ok(drift_net::upgrade::JoinedGroup { remote_ip: "127.0.0.1".into(), local_ip: "127.0.0.1".into(), guard: Box::new(()) })
        })
    }
}

/// The direct link fails: the share goes on where it is, and moves over once a later try works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_direct_link_is_tried_again_while_the_share_goes_on() {
    tried_again("again", Arc::new(SecondTime(Default::default()))).await;
}

/// Same, when the link opened at once but nobody answered on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dead_link_from_the_last_share_is_closed_and_joined_afresh() {
    let p = Arc::new(Stale(Default::default()));
    tried_again("stale", p.clone()).await;
    assert!(p.0.load(std::sync::atomic::Ordering::SeqCst));
}

async fn tried_again(tag: &str, platform: Arc<dyn drift_net::Platform>) {
    let (src, out) = (tmpdir(&format!("src-{tag}")), tmpdir(&format!("out-{tag}")));
    let f = src.join("a.bin");
    std::fs::write(&f, blob(4_500_000)).unwrap(); // 11 s on the first link
    let ((a, a2), (b2, b)) = (tokio::io::duplex(4096), tokio::io::duplex(4096));
    let ((ar, aw), (br, bw)) = (tokio::io::split(a2), tokio::io::split(b2));
    slow(ar, bw, 400e3);
    slow(br, aw, 400e3);
    let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
    let mut cfg = recv_cfg(out.clone());
    cfg.bluetooth = true;
    cfg.health.record_lan_first(false);
    cfg.ladder = vec![];
    cfg.timeouts.retry = Duration::from_millis(1200);
    cfg.timeouts.role_switch = Duration::from_secs(5);
    let receiver = tokio::spawn(async move {
        let conn = drift_net::accept(b, &ident(b"RECV")).await.unwrap();
        drift_net::receive::run(conn, &ident(b"RECV"), &cfg, platform, rev_tx).await
    });
    let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
    let sender = tokio::spawn(async move {
        let info = EndpointInfo::new_drift("Drift phone", DeviceType::Phone).encode();
        let mut conn = drift_net::send::connect(a, &ident(b"SEND"), &info, &drift_net::send::default_offer()).await.unwrap();
        conn.peer_drift = true;
        // only the direct link: the network can't connect them
        drift_net::send::run(conn, &ident(b"SEND"), vec![f], Arc::new(Late(Duration::ZERO)), Arc::new(Health::default()), Some(vec![drift_net::Rung::PcHostedDirect]), sev_tx, None).await
    });
    let t0 = std::time::Instant::now();
    while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(20), rev_rx.recv()).await {
        if let ReceiveEvent::Request { decision, .. } = ev { let _ = decision.send(true); }
    }
    receiver.await.unwrap().unwrap();
    sender.await.unwrap().unwrap();
    assert_eq!(std::fs::read(out.join("a.bin")).unwrap(), blob(4_500_000));
    let mut links = vec![];
    while let Ok(ev) = sev_rx.try_recv() {
        if let SendEvent::MediumChanged { medium, .. } = ev { links.push(medium) }
    }
    assert_eq!(links, [drift_net::Rung::PcHostedDirect.label()], "after {:?}", t0.elapsed());
}

/// A link kept from the last share: joined at once, but dead until it's really closed.
struct Stale(std::sync::atomic::AtomicBool);
impl drift_net::Platform for Stale {
    fn join_group(&self, _offer: drift_net::upgrade::GroupOffer) -> drift_net::upgrade::BoxFuture<'_, anyhow::Result<drift_net::upgrade::JoinedGroup>> {
        let ip = if self.0.load(std::sync::atomic::Ordering::SeqCst) { "127.0.0.1" } else { "192.0.2.1" /* goes nowhere */ };
        Box::pin(async move { Ok(drift_net::upgrade::JoinedGroup { remote_ip: ip.into(), local_ip: ip.into(), guard: Box::new(()) }) })
    }
    fn drop_dead_links(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

/// One direction of a slow link: `rate` bytes/s, a few ms late.
fn slow(mut from: impl tokio::io::AsyncRead + Unpin + Send + 'static, mut to: impl tokio::io::AsyncWrite + Unpin + Send + 'static, rate: f64) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    tokio::spawn(async move {
        let mut buf = vec![0u8; 4096];
        while let Ok(n) = from.read(&mut buf).await {
            if n == 0 { break }
            tokio::time::sleep(Duration::from_secs_f64(n as f64 / rate)).await;
            if to.write_all(&buf[..n]).await.is_err() { break }
        }
        let _ = to.shutdown().await;
    });
}

/// The last bytes land while the share is moving to the direct link: the sender must still hear that
/// they were saved (it sent everything again, and the file arrived twice). The link comes up at many
/// different moments around the end.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn finishing_while_changing_links_is_a_success() {
    let one = async |ms: u64| -> anyhow::Result<bool> {
        let (src, out) = (tmpdir(&format!("src-late{ms}")), tmpdir(&format!("out-late{ms}")));
        let f = src.join("a.bin");
        std::fs::write(&f, blob(200_000))?; // small enough to go on the first link at once
        let ((a, a2), (b2, b)) = (tokio::io::duplex(4096), tokio::io::duplex(4096));
        let ((ar, aw), (br, bw)) = (tokio::io::split(a2), tokio::io::split(b2));
        slow(ar, bw, 400e3);
        slow(br, aw, 400e3);
        let (rev_tx, mut rev_rx) = mpsc::unbounded_channel();
        let mut cfg = recv_cfg(out.clone());
        cfg.bluetooth = true;
        cfg.health.record_lan_first(false);
        let receiver = tokio::spawn(async move {
            let conn = drift_net::accept(b, &ident(b"RECV")).await?;
            drift_net::receive::run(conn, &ident(b"RECV"), &cfg, Arc::new(Late(Duration::from_millis(ms))), rev_tx).await
        });
        let (sev_tx, mut sev_rx) = mpsc::unbounded_channel();
        let sender = tokio::spawn(async move {
            let info = EndpointInfo::new_drift("Drift phone", DeviceType::Phone).encode();
            let mut conn = drift_net::send::connect(a, &ident(b"SEND"), &info, &drift_net::send::default_offer()).await?;
            conn.peer_drift = true;
            drift_net::send::run(conn, &ident(b"SEND"), vec![f], Arc::new(Late(Duration::ZERO)), Arc::new(Health::default()), None, sev_tx, None).await
        });
        while let Ok(Some(ev)) = tokio::time::timeout(Duration::from_secs(20), rev_rx.recv()).await {
            if let ReceiveEvent::Request { decision, .. } = ev { let _ = decision.send(true); }
        }
        let _ = receiver.await?;
        assert_eq!(std::fs::read(out.join("a.bin"))?, blob(200_000));
        tokio::time::timeout(Duration::from_secs(10), sender).await???;
        let (mut saved, mut moved) = (false, false);
        while let Ok(ev) = sev_rx.try_recv() {
            saved |= matches!(ev, SendEvent::FileSaved { index: 0 });
            moved |= matches!(ev, SendEvent::MediumChanged { .. });
        }
        anyhow::ensure!(saved, "never heard it was saved");
        Ok(moved)
    };
    let (mut moved, mut stayed, mut bad) = (0, 0, vec![]);
    // four at a time: a hosted link has five ports
    for group in (0..48u64).collect::<Vec<_>>().chunks(4) {
        let at = |i: usize| 250 + group[i] * 22;
        let r = tokio::join!(one(at(0)), one(at(1)), one(at(2)), one(at(3)));
        for (i, r) in [r.0, r.1, r.2, r.3].into_iter().enumerate() {
            match r { Ok(true) => moved += 1, Ok(false) => stayed += 1, Err(e) => bad.push(format!("{} ms: {e:#}", at(i))) }
        }
    }
    println!("{moved} moved to the direct link, {stayed} finished before it, {} failed", bad.len());
    assert!(bad.is_empty(), "{bad:#?}");
    assert!(moved > 3 && stayed > 0, "the end wasn't in range: {moved} moved, {stayed} stayed");
}
