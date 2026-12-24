//! Dual mode's two links, simulated: how fast each is, and what happens when the second one crawls, or
//! goes silent in the middle. What arrives must always be complete and in order.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use drift_core::ukey2::{ClientHandshake, HandshakeResult, Role, ServerHandshake};
use drift_core::{payload, secure};
use drift_net::channel::{spawn_reader, spawn_writer};
use drift_net::dual::{Lanes, Reorder};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;

fn handshake() -> (HandshakeResult, HandshakeResult) {
    let (c, ci) = ClientHandshake::new();
    let (s, si) = ServerHandshake::handle_client_init(&ci).unwrap();
    let (cr, cf) = c.handle_server_init(&si).unwrap();
    (cr, s.handle_client_finish(&cf).unwrap())
}

/// A link that carries `rate` bytes/s and, after `dies`, nothing at all (without closing).
fn link(rate: f64, dies: Option<Duration>) -> (tokio::io::DuplexStream, tokio::io::DuplexStream) {
    let (near, mut a) = tokio::io::duplex(256 * 1024);
    let (mut b, far) = tokio::io::duplex(256 * 1024);
    tokio::spawn(async move {
        let mut buf = vec![0u8; 64 * 1024];
        let (t0, mut moved) = (Instant::now(), 0f64);
        while let Ok(n) = a.read(&mut buf).await {
            if n == 0 || dies.is_some_and(|d| t0.elapsed() > d) {
                break;
            }
            // idle time isn't saved up
            moved = moved.max((t0.elapsed().as_secs_f64() - 0.05) * rate) + n as f64;
            let due = Duration::from_secs_f64(moved / rate);
            tokio::time::sleep(due.saturating_sub(t0.elapsed())).await;
            if b.write_all(&buf[..n]).await.is_err() {
                break;
            }
        }
        if dies.is_some() {
            std::future::pending::<()>().await; // silent, not closed
        }
    });
    (near, far)
}

/// Send `chunks` × 256 KiB; the second link is there from the start. Returns seconds and what each carried.
async fn run(main_rate: f64, side: Option<(f64, Option<Duration>)>, chunks: i32) -> (f64, u64) {
    const N: usize = 256 * 1024;
    let (c, s) = handshake();
    let (m_near, m_far) = link(main_rate, None);
    let room = Arc::new(Semaphore::new(4));
    let (main, _h) = spawn_writer(Box::new(m_near), secure::split(&c.session_keys(Role::Client)).0);
    let lanes = Arc::new(Lanes::new(main.clone(), room.clone(), Box::new(|_| {})));
    let (mut m_rx, _sw) = spawn_reader(Box::new(m_far), secure::split(&s.session_keys(Role::Server)).1, None);
    let (side_tx, mut side_rx) = tokio::sync::mpsc::channel(8);
    if let Some((rate, dies)) = side {
        let (near, far) = link(rate, dies);
        let (w, _h) = spawn_writer(Box::new(near), secure::split(&c.side_link().session_keys(Role::Client)).0);
        lanes.add_side(w);
        let opener = secure::split(&s.side_link().session_keys(Role::Server)).1;
        tokio::spawn(async move {
            let (mut rx, _sw) = spawn_reader(Box::new(far), opener, None);
            while let Some(Ok(f)) = rx.recv().await {
                if side_tx.send(f).await.is_err() { break; }
            }
            std::future::pending::<()>().await;
        });
    }
    let by_side = Arc::new(AtomicU64::new(0));
    let (l, bs) = (lanes.clone(), by_side.clone());
    let t0 = Instant::now();
    let receiver = tokio::spawn(async move {
        let (mut order, mut next) = (Reorder::default(), 0i32);
        while next < chunks {
            let (f, side) = tokio::select! {
                f = m_rx.recv() => (f.unwrap().unwrap(), false),
                Some(f) = side_rx.recv() => (f, true),
            };
            let i = payload::index(&f).unwrap();
            if side {
                bs.fetch_add(1, Ordering::Relaxed);
                l.confirmed(&[i]);
            }
            for f in order.push(i, f).unwrap() {
                let body = f.v1.unwrap().payload_transfer.unwrap().payload_chunk.unwrap().body.unwrap();
                assert!(body.len() == N && body[0] == (next % 251) as u8 && body[N - 1] == body[0], "chunk {next} is wrong");
                next += 1;
            }
        }
        t0.elapsed().as_secs_f64()
    });
    for i in 0..chunks {
        let mut f = payload::file_chunk(7, 0, "x", i as i64 * N as i64, vec![(i % 251) as u8; N], false);
        payload::set_index(&mut f, i);
        assert!(lanes.send(i, f, N as u64).await);
    }
    assert!(lanes.finish().await);
    let t = tokio::time::timeout(Duration::from_secs(30), receiver).await.expect("never finished").unwrap();
    (t, by_side.load(Ordering::Relaxed))
}

const MB: f64 = 1e6;

/// 240 chunks = 63 MB: ~7.9 s at 8 MB/s. All at once, to keep this short.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_second_link_helps_when_it_can_and_never_hurts() {
    let (alone, good, slow, dead) = tokio::join!(
        run(8.0 * MB, None, 240),
        run(8.0 * MB, Some((8.0 * MB, None)), 240),
        run(8.0 * MB, Some((0.3 * MB, None)), 240),
        run(8.0 * MB, Some((8.0 * MB, Some(Duration::from_secs(4)))), 240),
    );
    println!("alone {alone:?}  good {good:?}  slow {slow:?}  dead {dead:?}");
    assert!(good.0 < alone.0 * 0.85, "a second link as fast as the first should save time: {:.1} s vs {:.1} s", good.0, alone.0);
    assert!(good.1 > 30, "it carried {} chunks", good.1);
    assert!(slow.0 < alone.0 * 1.15, "a crawling link cost time: {:.1} s vs {:.1} s", slow.0, alone.0);
    assert!(dead.0 < alone.0 * 1.25, "a link that went silent cost time: {:.1} s vs {:.1} s", dead.0, alone.0);
}
