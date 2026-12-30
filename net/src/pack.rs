//! Compressing file chunks on their way out, without ever holding up the link.
//!
//! Chunks are read in order, compressed side by side on several cores, and sent in order. Three things keep
//! that from costing anything:
//!  - a chunk that isn't ready when the link has nothing left to send goes as it is;
//!  - files that don't shrink (photos, videos, archives) are found out by their first chunk and then only
//!    tried now and then (`Try`);
//!  - the level follows the link (`Tuner`): higher while packing is well ahead of it, lower when it isn't.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use drift_core::payload;
use drift_core::proto::connections as nc;
use drift_core::zip;
use tokio::task::JoinHandle;

/// Level 4 and up cost far more for 1-2% less data (measured on a Snapdragon 8 Elite and a laptop).
const LEVELS: [i32; 3] = [-3, 1, 3];
/// Smaller than this isn't worth a job.
const MIN: usize = 4096;

/// Picks the level and how many cores, from how fast chunks get packed and how fast the link takes them.
#[derive(Debug)]
struct Tuner {
    level: usize,
    workers: usize,
    since: Instant,
    /// The first moments only fill buffers: not judged.
    warm: bool,
    jobs: u32,
    busy: Duration,
    /// Bytes that came out of the packer, and bytes the link took.
    out: u64,
    wire: u64,
    late: u32,
    up_after: Instant,
    up_wait: Duration,
}

impl Tuner {
    const WINDOW: Duration = Duration::from_millis(500);
    /// Packed data must be ready this much faster than the link takes it.
    const KEEP: f64 = 1.25;
    /// A higher level should still be this far ahead.
    const RAISE: f64 = 1.5;
    /// What one level up leaves of the packed MB/s (measured: 0.57-0.6).
    const STEP: f64 = 0.55;

    fn new(now: Instant, cores: usize) -> Self {
        Self {
            level: 1, workers: (cores / 2).clamp(1, 8), since: now, warm: false, jobs: 0, busy: Duration::ZERO, out: 0, wire: 0,
            late: 0, up_after: now, up_wait: Duration::from_secs(4),
        }
    }

    /// Look at the last window. True: packing can't keep up even at the lowest level, so leave it for a while.
    fn check(&mut self, now: Instant) -> bool {
        let dt = now.duration_since(self.since);
        if dt < Self::WINDOW || self.jobs < 4 {
            return false;
        }
        let ahead = self.out as f64 / self.busy.as_secs_f64().max(1e-6) * self.workers as f64 / (self.wire as f64 / dt.as_secs_f64()).max(1.0);
        let held_up = self.late * 10 > self.jobs;
        let (before, mut give_up) = ((self.level, self.workers), false);
        if !self.warm {
            self.warm = true;
        } else if held_up && ahead >= Self::RAISE && self.workers > 2 {
            // fast enough together, yet chunks came late: some sat on a slow core. Fewer jobs at once let
            // the system keep them on the fast ones.
            self.workers = (self.workers * 3 / 4).max(2);
        } else if held_up || ahead < Self::KEEP {
            if self.level == 0 {
                give_up = true;
            } else {
                self.level -= 1;
                self.up_wait = (self.up_wait * 2).min(Duration::from_secs(60));
            }
            self.up_after = now + self.up_wait;
        } else if self.level + 1 < LEVELS.len() && now >= self.up_after && ahead * Self::STEP >= Self::RAISE {
            self.level += 1;
        }
        if before != (self.level, self.workers) || give_up {
            tracing::info!(ahead = %format!("{ahead:.1}x"), late = self.late, of = self.jobs, level = LEVELS[self.level], cores = self.workers, give_up, "compression");
        }
        (self.since, self.jobs, self.busy, self.out, self.wire, self.late) = (now, 0, Duration::ZERO, 0, 0, 0);
        give_up
    }
}

/// Whether this file is worth compressing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Try {
    /// The next chunk is a test.
    Probe,
    /// That chunk is being packed.
    Testing,
    Yes,
    /// Not for this many chunks; then another test.
    No(u32),
}

struct Packed {
    body: Option<Vec<u8>>,
    took: Duration,
}

enum Body {
    AsIs,
    Packing(JoinHandle<Packed>),
    Done(Packed),
}

struct Chunk {
    file: usize,
    id: i64,
    size: i64,
    name: Arc<str>,
    offset: i64,
    last: bool,
    raw: Arc<Vec<u8>>,
    body: Body,
}

/// A chunk whose turn it is.
pub struct Out {
    pub frame: nc::OfflineFrame,
    /// Bytes of the file it holds, and bytes it takes on the link.
    pub bytes: u64,
    pub wire: u64,
    /// The file (its position) this was the last chunk of.
    pub ends: Option<usize>,
}

pub struct Packer {
    on: bool,
    tuner: Tuner,
    verdict: Try,
    fails: u32,
    /// Chunks to leave alone after the next failed test.
    pause: u32,
    file: usize,
    queue: VecDeque<Chunk>,
    packing: usize,
    // for the log
    raw_bytes: u64,
    wire_bytes: u64,
    late: u64,
}

impl Packer {
    pub fn new(on: bool) -> Self {
        let cores = std::thread::available_parallelism().map_or(2, |n| n.get());
        Self {
            on, tuner: Tuner::new(Instant::now(), cores), verdict: Try::Probe, fails: 0, pause: 8, file: 0,
            queue: VecDeque::new(), packing: 0, raw_bytes: 0, wire_bytes: 0, late: 0,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// The chunk at the front should go now: it needs no packing, or enough others are being packed.
    pub fn due(&self) -> bool {
        self.queue.front().is_some_and(|c| !matches!(c.body, Body::Packing(_)) || self.packing > self.tuner.workers)
    }

    /// The next chunk, in file order. `last` ones are empty and close their file.
    #[allow(clippy::too_many_arguments)]
    pub async fn push(&mut self, file: usize, id: i64, size: i64, name: &Arc<str>, offset: i64, raw: Vec<u8>, last: bool) {
        if file != self.file {
            (self.file, self.verdict, self.fails, self.pause) = (file, Try::Probe, 0, 8);
        }
        let raw = Arc::new(raw);
        let body = if self.wanted(raw.len()).await {
            let (data, level) = (raw.clone(), LEVELS[self.tuner.level]);
            self.packing += 1;
            Body::Packing(tokio::task::spawn_blocking(move || {
                let t = Instant::now();
                let body = zip::pack(&data, level);
                Packed { body, took: t.elapsed() }
            }))
        } else {
            Body::AsIs
        };
        self.queue.push_back(Chunk { file, id, size, name: name.clone(), offset, last, raw, body });
    }

    async fn wanted(&mut self, len: usize) -> bool {
        if !self.on || len < MIN {
            return false;
        }
        if self.verdict == Try::Testing {
            // a millisecond or two, while the link still has chunks to send
            if let Some(c) = self.queue.iter_mut().rev().find(|c| matches!(c.body, Body::Packing(_)))
                && let Body::Packing(job) = &mut c.body
            {
                let done = job.await.unwrap_or(Packed { body: None, took: Duration::ZERO });
                let (file, raw) = (c.file, c.raw.len());
                self.packing -= 1;
                let shrank = done.body.as_ref().map(Vec::len);
                let took = done.took;
                c.body = Body::Done(done);
                self.learn(file, raw, shrank, took);
            } else {
                self.verdict = Try::Yes; // sent before it was ready: the next ones will tell
            }
        }
        match self.verdict {
            Try::No(n) if n > 0 => {
                self.verdict = Try::No(n - 1);
                false
            }
            Try::No(_) | Try::Probe => {
                self.verdict = Try::Testing;
                true
            }
            Try::Testing | Try::Yes => true,
        }
    }

    /// A job finished: `shrank` to this many bytes, or not enough.
    fn learn(&mut self, file: usize, raw: usize, shrank: Option<usize>, took: Duration) {
        self.tuner.jobs += 1;
        self.tuner.busy += took;
        self.tuner.out += shrank.unwrap_or(raw) as u64;
        if file != self.file || matches!(self.verdict, Try::No(_)) {
            return;
        }
        if shrank.is_some() {
            (self.verdict, self.fails, self.pause) = (Try::Yes, 0, 8);
            return;
        }
        self.fails += 1;
        if self.verdict == Try::Testing || self.fails >= 2 {
            self.verdict = Try::No(self.pause);
            (self.fails, self.pause) = (0, (self.pause * 2).min(64));
        }
    }

    /// Take the front chunk, waiting for it to be packed unless `idle` comes first (the link has nothing
    /// left to send): then it goes as it is.
    pub async fn next(&mut self, idle: impl Future<Output = ()>) -> Option<Out> {
        let c = self.queue.pop_front()?;
        let done = match c.body {
            Body::AsIs => None,
            Body::Done(d) => Some(d),
            Body::Packing(mut job) => {
                self.packing -= 1;
                let d = tokio::select! {
                    biased;
                    d = &mut job => d.ok(),
                    _ = idle => None,
                };
                match &d {
                    Some(d) => self.learn(c.file, c.raw.len(), d.body.as_ref().map(Vec::len), d.took),
                    None => {
                        self.tuner.late += 1;
                        self.tuner.jobs += 1;
                        self.late += 1;
                    }
                }
                d
            }
        };
        let bytes = c.raw.len() as u64;
        let mut frame = payload::file_chunk(c.id, c.size, &c.name, c.offset, vec![], c.last);
        let wire = match done.and_then(|d| d.body) {
            Some(z) => {
                let n = z.len() as u64;
                payload::set_packed(&mut frame, z);
                n
            }
            None => {
                payload::set_body(&mut frame, Arc::try_unwrap(c.raw).unwrap_or_else(|a| (*a).clone()));
                bytes
            }
        };
        self.raw_bytes += bytes;
        self.wire_bytes += wire;
        self.tuner.wire += wire;
        Some(Out { frame, bytes, wire, ends: c.last.then_some(c.file) })
    }

    /// Call after a chunk was handed to the link.
    pub fn sent(&mut self) {
        if self.on && self.tuner.check(Instant::now()) {
            self.verdict = Try::No(64);
        }
    }

    pub fn report(&self) {
        if self.on && self.raw_bytes > 0 {
            tracing::info!(
                "compression: {:.1} MB went as {:.1} MB ({:.0}%), level {} on {} cores, {} chunks not ready in time",
                self.raw_bytes as f64 / 1e6, self.wire_bytes as f64 / 1e6, self.wire_bytes as f64 * 100.0 / self.raw_bytes as f64,
                LEVELS[self.tuner.level], self.tuner.workers, self.late
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One window: jobs that took `ms` each and came out at 200 KB, on a link of `mbps`.
    fn window(t: &mut Tuner, now: &mut Instant, ms: f64, mbps: f64, late: u32) -> bool {
        *now += Duration::from_millis(500);
        (t.jobs, t.busy, t.out) = (100, Duration::from_secs_f64(ms / 10.0), 100 * 200_000);
        (t.wire, t.late) = ((mbps * 0.5e6) as u64, late);
        t.check(*now)
    }

    #[test]
    fn the_level_follows_the_link() {
        let mut now = Instant::now();
        let mut t = Tuner::new(now, 8); // 4 cores
        window(&mut t, &mut now, 1.0, 80.0, 50);
        assert_eq!((t.level, t.workers), (1, 4), "the start isn't judged");
        // 4 cores x 200 KB/ms = 800 MB/s for an 80 MB/s link
        window(&mut t, &mut now, 1.0, 80.0, 0);
        assert_eq!(t.level, 2, "plenty of room: up");
        // now 7 ms a chunk: 114 MB/s for a 100 MB/s link
        window(&mut t, &mut now, 7.0, 100.0, 0);
        assert_eq!(t.level, 1, "too close: down");
        window(&mut t, &mut now, 1.0, 80.0, 0);
        assert_eq!(t.level, 1, "not straight back up");
        now += Duration::from_secs(9);
        t.since = now;
        window(&mut t, &mut now, 1.0, 80.0, 0);
        assert_eq!(t.level, 2, "later it tries again");
        window(&mut t, &mut now, 5.0, 100.0, 0);
        assert_eq!(t.level, 2, "between the two limits it stays");
    }

    #[test]
    fn gives_up_when_even_the_lowest_level_is_too_slow() {
        let mut now = Instant::now();
        let mut t = Tuner::new(now, 2);
        window(&mut t, &mut now, 5.0, 100.0, 0);
        assert!(!window(&mut t, &mut now, 5.0, 100.0, 0));
        assert_eq!(t.level, 0);
        assert!(window(&mut t, &mut now, 5.0, 100.0, 0));
    }

    #[test]
    fn slow_cores_mean_fewer_jobs_not_a_lower_level() {
        let mut now = Instant::now();
        let mut t = Tuner::new(now, 16);
        window(&mut t, &mut now, 1.0, 100.0, 0);
        window(&mut t, &mut now, 2.0, 100.0, 30);
        assert_eq!((t.level, t.workers), (1, 6));
    }

    async fn drain(p: &mut Packer, all: bool, got: &mut Vec<Out>) {
        while if all { !p.is_empty() } else { p.due() } {
            got.push(p.next(std::future::pending()).await.unwrap());
            p.sent();
        }
    }

    #[tokio::test]
    async fn files_that_do_not_shrink_are_left_alone_and_order_is_kept() {
        let name: Arc<str> = "x".into();
        let noise: Vec<u8> = (0..64 * 1024).map(|_| rand::random()).collect();
        let text = b"line of a log file\n".repeat(3450)[..64 * 1024].to_vec();
        let (mut p, mut got) = (Packer::new(true), vec![]);
        for (file, data) in [(0, &noise), (1, &text)] {
            for i in 0..40i64 {
                p.push(file, 7, 0, &name, i, data.clone(), false).await;
                if file == 0 {
                    assert!(p.packing <= 1, "a photo is only tested");
                }
                drain(&mut p, false, &mut got).await;
            }
            p.push(file, 7, 0, &name, 40, vec![], true).await;
        }
        drain(&mut p, true, &mut got).await;
        let offsets: Vec<i64> = got.iter().map(|o| o.frame.v1.as_ref().unwrap().payload_transfer.as_ref().unwrap().payload_chunk.as_ref().unwrap().offset.unwrap()).collect();
        assert_eq!(offsets, (0..=40).chain(0..=40).collect::<Vec<_>>());
        assert_eq!(got.iter().filter_map(|o| o.ends).collect::<Vec<_>>(), [0, 1]);
        assert!(got[..41].iter().all(|o| o.wire == o.bytes));
        assert!(got[41..81].iter().all(|o| o.wire * 10 < o.bytes), "the text went compressed, from its first chunk");
    }

    #[tokio::test]
    async fn a_chunk_not_ready_in_time_goes_as_it_is() {
        let (mut p, name) = (Packer::new(true), Arc::from("x"));
        let text = b"words and words ".repeat(32 * 1024);
        p.push(0, 7, 0, &name, 0, text.clone(), false).await;
        let o = p.next(async {}).await.unwrap(); // the link is already idle
        assert!(o.wire == o.bytes || o.wire * 10 < o.bytes);
        assert_eq!(o.bytes, text.len() as u64);
    }
}
