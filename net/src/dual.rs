//! Dual mode: a second link (the network both devices are on) beside the direct one.
//!
//! File chunks are numbered. The direct link is the main one: reliable and in order, as always. Whenever
//! it has no room, the next chunk goes to the side link instead, so each link takes what it can carry and
//! no share has to be guessed in advance. The receiver puts the chunks back in order.
//!
//! The side link may never cost anything:
//!  - it only holds about a third of a second of data (`Pace`), and every chunk on it is kept until the
//!    receiver confirms it;
//!  - one that is late, or holds up the rest, is sent again on the main link, so a link that slows to a
//!    crawl or dies loses nothing;
//!  - both links together must beat the main one alone, measured (`Judge`), or the side link is dropped.
//!    On a laptop with one radio they usually don't: 45 MB/s alone, 40 with a weak network beside it.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use drift_core::payload;
use drift_core::proto::connections as nc;
use drift_core::secure::{Opener, Sealer};
use drift_core::ukey2::{HandshakeResult, Role};
use prost::Message;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, Semaphore};

use crate::channel::{BoxRead, Link, Writer, read_frame, spawn_writer, write_frame};

/// A chunk this far behind the newest one is holding up the receiver: send it again on the main link.
/// Also what the receiver may have to hold (64 × 512 KiB).
const WINDOW: i32 = 64;
/// Not confirmed for this long: late.
const LATE: Duration = Duration::from_millis(1200);

// ------------------------------------------------------------------ setting up the side link

fn keys(hs: &HandshakeResult, role: Role) -> (Sealer, Opener) {
    drift_core::secure::split(&hs.side_link().session_keys(role))
}

/// Receiver: take the sender's side link on `listener`. Only the device this session is with can seal the
/// first frame, so anyone else who connects is turned away.
pub async fn accept(listener: TcpListener, hs: &HandshakeResult) -> Result<(BoxRead, Opener)> {
    let until = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let (sock, peer) = tokio::time::timeout_at(until, listener.accept()).await.map_err(|_| anyhow!("nobody connected"))??;
        let (mut rd, wr) = tokio::io::split(Link::new(sock));
        let (_, mut opener) = keys(hs, Role::Server);
        let first = tokio::time::timeout(Duration::from_secs(3), read_frame(&mut rd)).await;
        match first {
            Ok(Ok(raw)) if opener.open(&raw).is_ok() => {
                // nothing is ever written back on it, but dropping this half would shut it down
                return Ok((Box::new(Both(rd, wr)), opener));
            }
            _ => tracing::warn!(%peer, "second link: not our sender; turned away"),
        }
    }
}

/// Keeps the write half alive with the read half.
struct Both<R, W>(R, #[allow(dead_code)] W);
impl<R: tokio::io::AsyncRead + Unpin, W: Unpin> tokio::io::AsyncRead for Both<R, W> {
    fn poll_read(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &mut tokio::io::ReadBuf<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_read(cx, buf)
    }
}

/// Sender: connect the side link the receiver offered.
pub async fn connect(ip: [u8; 4], port: u16, hs: &HandshakeResult) -> Result<Writer> {
    let addr = std::net::SocketAddrV4::new(ip.into(), port);
    if crate::upgrade::local_ip_towards(ip.into()).is_ok_and(crate::upgrade::on_mobile_data) {
        bail!("not on the receiver's network");
    }
    let sock = tokio::time::timeout(Duration::from_secs(4), TcpStream::connect(addr)).await.map_err(|_| anyhow!("couldn't reach {addr}"))??;
    let (_rd, mut wr) = tokio::io::split(Link::new(sock));
    let (mut sealer, _) = keys(hs, Role::Client);
    write_frame(&mut wr, &sealer.seal(&payload::keep_alive(false, 0).encode_to_vec())).await?;
    wr.flush().await?;
    Ok(spawn_writer(Box::new(Hold(wr, _rd)), sealer).0)
}

/// Keeps the read half alive with the write half.
struct Hold<W, R>(W, #[allow(dead_code)] R);
impl<W: tokio::io::AsyncWrite + Unpin, R: Unpin> tokio::io::AsyncWrite for Hold<W, R> {
    fn poll_write(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>, buf: &[u8]) -> std::task::Poll<std::io::Result<usize>> {
        std::pin::Pin::new(&mut self.0).poll_write(cx, buf)
    }
    fn poll_flush(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_flush(cx)
    }
    fn poll_shutdown(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<std::io::Result<()>> {
        std::pin::Pin::new(&mut self.0).poll_shutdown(cx)
    }
}

// ------------------------------------------------------------------ receiving

/// Puts numbered chunks back in order.
#[derive(Default)]
pub struct Reorder {
    next: i32,
    held: BTreeMap<i32, nc::OfflineFrame>,
}

impl Reorder {
    /// Everything that can be used now, in order. A chunk seen before (it came on both links) is dropped.
    pub fn push(&mut self, index: i32, f: nc::OfflineFrame) -> Result<Vec<nc::OfflineFrame>> {
        if index < self.next {
            return Ok(vec![]);
        }
        self.held.entry(index).or_insert(f);
        if self.held.len() > WINDOW as usize * 4 {
            bail!("chunk {} never came", self.next);
        }
        let mut out = vec![];
        while let Some(f) = self.held.remove(&self.next) {
            self.next += 1;
            out.push(f);
        }
        Ok(out)
    }
}

// ------------------------------------------------------------------ sending

/// How many chunks the side link may have on the way: enough to keep it busy, few enough that what's on
/// it is about a third of a second old at most, however slow it gets.
#[derive(Debug)]
struct Pace(f32);

impl Pace {
    fn confirmed(&mut self, took: Duration) {
        self.0 = match took.as_millis() {
            0..200 => (self.0 + 0.5).min(32.0),
            200..400 => self.0,
            _ => (self.0 * 0.6).max(1.0),
        };
    }
    fn room(&self, on_the_way: usize) -> bool {
        on_the_way < self.0 as usize
    }
}

/// Decides whether the side link earns its place: how fast the main link is alone, then how fast both
/// are together. Asked again now and then, because Wi-Fi changes.
#[derive(Debug)]
struct Judge {
    phase: Phase,
    since: Instant,
    /// bytes both links had carried at `since`
    at: u64,
    alone: f64,
    lost: u32,
    /// Wins in a row since `alone` was measured.
    kept: u32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    /// Main link alone, measuring.
    Alone,
    /// Both; not judged yet.
    Trial,
    /// Both; it won.
    Kept,
    /// Main link alone; it lost.
    Dropped,
}

impl Judge {
    const ALONE: Duration = Duration::from_millis(2500);
    const TRIAL: Duration = Duration::from_millis(3000);
    const AGAIN: Duration = Duration::from_secs(20);
    /// Both must be this much faster than one, or it isn't worth the radio time.
    const WIN: f64 = 1.05;

    fn new(now: Instant, carried: u64) -> Self {
        Self { phase: Phase::Alone, since: now, at: carried, alone: 0.0, lost: 0, kept: 0 }
    }

    fn uses_side(&self) -> bool {
        matches!(self.phase, Phase::Trial | Phase::Kept)
    }

    /// `carried`: bytes both links have carried so far. Returns the new phase when it changes.
    fn check(&mut self, now: Instant, carried: u64) -> Option<Phase> {
        let dt = now.duration_since(self.since);
        let rate = carried.saturating_sub(self.at) as f64 / dt.as_secs_f64().max(1e-3);
        let next = match self.phase {
            Phase::Alone if dt >= Self::ALONE => {
                self.alone = rate;
                self.kept = 0;
                Phase::Trial
            }
            Phase::Trial | Phase::Kept if dt >= Self::TRIAL => {
                tracing::info!(alone = %format!("{:.1} MB/s", self.alone / 1e6), both = %format!("{:.1} MB/s", rate / 1e6), "two links");
                self.kept += 1;
                if rate < self.alone * Self::WIN {
                    self.lost += 1;
                    Phase::Dropped
                } else if self.kept > 5 {
                    Phase::Alone // a link speeds up as it settles: compare with what it does alone now
                } else {
                    Phase::Kept
                }
            }
            // lost twice: leave it for this share
            Phase::Dropped if dt >= Self::AGAIN && self.lost < 2 => Phase::Alone,
            _ => return None,
        };
        let changed = next != self.phase;
        (self.phase, self.since, self.at) = (next, now, carried);
        changed.then_some(next)
    }

    fn drop_now(&mut self, now: Instant, carried: u64) {
        self.lost += 1;
        (self.phase, self.since, self.at) = (Phase::Dropped, now, carried);
    }
}

struct Side {
    writer: Writer,
    pace: Pace,
    judge: Judge,
    /// Times in a row its chunks were late.
    late: u32,
    /// The user was told both links are in use.
    told: bool,
}

struct Unconfirmed {
    frame: nc::OfflineFrame,
    bytes: u64,
    since: Instant,
}

#[derive(Default)]
struct State {
    side: Option<Side>,
    on_side: BTreeMap<i32, Unconfirmed>,
    /// Bytes handed to the main link, and confirmed on the side link.
    main_bytes: u64,
    side_bytes: u64,
}

/// The sender's two links. The transfer hands it every chunk; the session tells it about the side link.
pub struct Lanes {
    main: Writer,
    main_room: Arc<Semaphore>,
    state: Mutex<State>,
    /// Something changed that may let the side link take a chunk.
    wake: Notify,
    on_change: Box<dyn Fn(bool) + Send + Sync>,
}

impl Lanes {
    /// `on_change`: the side link was taken into use (true) or dropped (false).
    pub fn new(main: Writer, main_room: Arc<Semaphore>, on_change: Box<dyn Fn(bool) + Send + Sync>) -> Self {
        Self { main, main_room, state: Mutex::default(), wake: Notify::new(), on_change }
    }

    pub fn add_side(&self, writer: Writer) {
        let mut s = self.state.lock().unwrap();
        let carried = s.main_bytes + s.side_bytes;
        s.side = Some(Side { writer, pace: Pace(2.0), judge: Judge::new(Instant::now(), carried), late: 0, told: false });
    }

    /// The side link is gone. What was on it goes again on the main one.
    pub fn close_side(&self) {
        let had = {
            let mut s = self.state.lock().unwrap();
            for u in s.on_side.values_mut() {
                u.since = Instant::now().checked_sub(LATE).unwrap_or(u.since);
            }
            s.side.take().is_some_and(|x| x.told)
        };
        if had {
            (self.on_change)(false);
        }
        self.wake.notify_waiters();
    }

    /// The receiver has these chunks from the side link.
    pub fn confirmed(&self, indexes: &[i32]) {
        let mut s = self.state.lock().unwrap();
        for i in indexes {
            if let Some(u) = s.on_side.remove(i) {
                s.side_bytes += u.bytes;
                if let Some(side) = s.side.as_mut() {
                    side.pace.confirmed(u.since.elapsed());
                    side.late = 0;
                }
            }
        }
        drop(s);
        self.wake.notify_waiters();
    }

    /// Chunks from the side link that must go again on the main one: late, or holding up `newest`.
    fn overdue(&self, newest: i32, all: bool) -> Vec<Unconfirmed> {
        let mut guard = self.state.lock().unwrap();
        let s = &mut *guard;
        let which: Vec<i32> = s
            .on_side
            .iter()
            .filter(|(i, u)| all || newest - **i >= WINDOW || u.since.elapsed() >= LATE)
            .map(|(i, _)| *i)
            .collect();
        if which.is_empty() {
            return vec![];
        }
        if let Some(side) = s.side.as_mut().filter(|_| !all) {
            side.pace.0 = 1.0; // it's struggling: one at a time until it shows otherwise
            side.late += 1;
            if side.late == 3 {
                tracing::info!("the second link keeps falling behind; leaving it");
                side.judge.drop_now(Instant::now(), s.main_bytes + s.side_bytes);
            }
        }
        which.iter().filter_map(|i| s.on_side.remove(i)).collect()
    }

    fn judge(&self) {
        let tell = {
            let mut s = self.state.lock().unwrap();
            let carried = s.main_bytes + s.side_bytes;
            s.side.as_mut().and_then(|x| {
                x.judge.check(Instant::now(), carried);
                // only a win is worth showing; a trial or a new measurement in between isn't a change
                let told = match x.judge.phase {
                    Phase::Kept => true,
                    Phase::Dropped => false,
                    _ => x.told,
                };
                (std::mem::replace(&mut x.told, told) != told).then_some(told)
            })
        };
        if let Some(on) = tell {
            (self.on_change)(on);
        }
    }

    /// The side link's writer, once it has room for a chunk.
    async fn side_room(&self) -> Writer {
        loop {
            let woken = self.wake.notified();
            tokio::pin!(woken);
            woken.as_mut().enable(); // registered before looking, so no change is missed
            {
                let s = self.state.lock().unwrap();
                if let Some(x) = s.side.as_ref().filter(|x| x.judge.uses_side() && x.pace.room(s.on_side.len())) {
                    return x.writer.clone();
                }
            }
            woken.await;
        }
    }

    async fn to_main(&self, frame: nc::OfflineFrame, bytes: u64) -> bool {
        let Ok(room) = self.main_room.clone().acquire_owned().await else { return false };
        self.state.lock().unwrap().main_bytes += bytes;
        self.main.send_permitted(frame, room)
    }

    /// Send chunk `index` on whichever link has room first (the main one if both do). False: the
    /// connection is gone.
    pub async fn send(&self, index: i32, frame: nc::OfflineFrame, bytes: u64) -> bool {
        self.judge();
        for u in self.overdue(index, false) {
            if !self.to_main(u.frame, 0).await {
                return false;
            }
        }
        let side = tokio::select! {
            biased;
            room = self.main_room.clone().acquire_owned() => {
                let Ok(room) = room else { return false };
                self.state.lock().unwrap().main_bytes += bytes;
                return self.main.send_permitted(frame, room);
            }
            w = self.side_room() => w,
        };
        self.state.lock().unwrap().on_side.insert(index, Unconfirmed { frame: frame.clone(), bytes, since: Instant::now() });
        side.send(frame);
        true
    }

    /// Every chunk is on its way: don't end the share waiting for the slower link. What it hasn't
    /// delivered within a moment goes on the main one too.
    pub async fn finish(&self) -> bool {
        let until = Instant::now() + Duration::from_millis(250);
        while Instant::now() < until && !self.state.lock().unwrap().on_side.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        for u in self.overdue(0, true) {
            if !self.to_main(u.frame, 0).await {
                return false;
            }
        }
        let s = self.state.lock().unwrap();
        if s.side_bytes > 0 {
            tracing::info!(direct = %format!("{:.1} MB", s.main_bytes as f64 / 1e6), network = %format!("{:.1} MB", s.side_bytes as f64 / 1e6), "two links: what each carried");
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(i: i32) -> nc::OfflineFrame {
        payload::file_chunk(1, 100, "f", i as i64, vec![i as u8], false)
    }

    #[test]
    fn chunks_come_out_in_order_and_once() {
        let mut r = Reorder::default();
        assert!(r.push(1, chunk(1)).unwrap().is_empty());
        assert!(r.push(2, chunk(2)).unwrap().is_empty());
        assert_eq!(r.push(0, chunk(0)).unwrap(), vec![chunk(0), chunk(1), chunk(2)]);
        assert!(r.push(1, chunk(1)).unwrap().is_empty(), "came on both links");
        assert_eq!(r.push(3, chunk(3)).unwrap(), vec![chunk(3)]);
        assert!((5..).take(1000).any(|i| r.push(i, chunk(i)).is_err()), "a sender that never fills the gap can't use up our memory");
    }

    #[test]
    fn a_second_link_that_does_not_help_is_dropped_and_one_that_does_is_kept() {
        let t = Instant::now();
        let s = |x: f64| t + Duration::from_secs_f64(x);
        let mut j = Judge::new(t, 0);
        assert!(!j.uses_side(), "first the main link alone");
        assert_eq!(j.check(s(1.0), 40), None);
        assert_eq!(j.check(s(2.5), 100_000_000), Some(Phase::Trial)); // 40 MB/s
        assert_eq!(j.check(s(5.5), 100_000_000 + 114_000_000), Some(Phase::Dropped), "38 MB/s together");
        assert_eq!(j.check(s(10.0), 400_000_000), None);
        assert_eq!(j.check(s(25.6), 900_000_000), Some(Phase::Alone), "asked once more");

        let mut j = Judge::new(t, 0);
        j.check(s(2.5), 100_000_000);
        assert_eq!(j.check(s(5.5), 100_000_000 + 165_000_000), Some(Phase::Kept), "55 MB/s together");
        assert_eq!(j.check(s(8.5), 100_000_000 + 165_000_000 + 90_000_000), Some(Phase::Dropped), "it got worse later");
    }

    #[test]
    fn a_slow_link_is_given_less() {
        let mut p = Pace(2.0);
        (0..20).for_each(|_| p.confirmed(Duration::from_millis(50)));
        assert!(p.room(10));
        (0..20).for_each(|_| p.confirmed(Duration::from_millis(900)));
        assert!(p.room(0) && !p.room(1));
    }
}
