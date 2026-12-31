//! Notices when this PC's Bluetooth has gone silent (see `drift_platform_win::scan::hears_anyone`), so the
//! UI can offer to restart it. Without this, everything looks fine and no device finds the other.

use std::time::{Duration, Instant, SystemTime};

/// Silence this long, twice, before saying anything.
#[cfg(windows)]
const LISTEN: Duration = Duration::from_secs(8);

/// What was heard so far, and whether to speak up.
#[derive(Debug, Default)]
pub struct Ears {
    heard_before: bool,
    silent: u32,
    told: bool,
}

impl Ears {
    /// One listen. `looking`: the user is searching for a device right now. True: tell them, once per
    /// outage. While only waiting to be found, silence means something only if there used to be sound.
    /// `busy`: a share is running by now. It takes the radio's time, so that silence doesn't count, and
    /// nobody wants to hear about it over their transfer.
    pub fn listened(&mut self, heard: bool, looking: bool, busy: bool) -> bool {
        if heard {
            *self = Ears { heard_before: true, ..Default::default() };
            return false;
        }
        if busy {
            return false;
        }
        self.silent += 1;
        let tell = self.silent >= 2 && !self.told && (looking || self.heard_before);
        self.told |= tell;
        tell
    }

    pub fn quiet(&self) -> bool {
        self.silent > 0
    }
}

/// When to listen: soon after the start, after the PC woke up, when the user looks for devices, and now
/// and then.
#[derive(Debug)]
pub struct When {
    next: Instant,
    tick: (Instant, SystemTime),
}

impl When {
    pub fn new(now: Instant, wall: SystemTime) -> Self {
        Self { next: now + Duration::from_secs(15), tick: (now, wall) }
    }

    pub fn soon(&mut self, now: Instant, wait: Duration) {
        self.next = self.next.min(now + wait);
    }

    /// Call every few seconds. True: listen now.
    pub fn due(&mut self, now: Instant, wall: SystemTime, quiet: bool) -> bool {
        // the clock on the wall went much further than the ticks did: the PC was asleep
        let slept = wall.duration_since(self.tick.1).unwrap_or_default() > Duration::from_secs(40);
        self.tick = (now, wall);
        if slept {
            self.next = now + Duration::from_secs(10); // the radio needs a moment itself
            return false;
        }
        if now < self.next {
            return false;
        }
        self.next = now + Duration::from_secs(if quiet { 60 } else { 180 });
        true
    }
}

/// Listen (twice, if the first time was silent). None: can't tell.
#[cfg(windows)]
pub async fn listen() -> Option<bool> {
    if cfg!(feature = "diag") && std::env::var_os("DRIFT_DEAF").is_some() {
        return Some(false);
    }
    drift_platform_win::scan::hears_anyone(LISTEN).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speaks_up_once_per_outage_and_not_in_an_empty_place() {
        let mut e = Ears::default();
        assert!(!e.listened(false, false, false) && !e.listened(false, false, false) && !e.listened(false, false, false), "never heard anyone here: maybe there's no one");
        assert!(e.listened(false, true, false), "but someone looking for a device should know");
        assert!(!e.listened(false, true, false), "once");
        assert!(!e.listened(true, true, false));
        assert!(!e.quiet());
        assert!(!e.listened(false, false, false), "one silent listen can be chance");
        assert!(e.quiet());
        assert!(e.listened(false, false, false), "it did hear before: this is new");
        assert!(!e.listened(false, false, false));
    }

    #[test]
    fn a_share_that_started_meanwhile_is_left_alone() {
        let mut e = Ears::default();
        assert!(!e.listened(true, true, false));
        assert!(!e.listened(false, true, false));
        assert!(!e.listened(false, true, true), "the user pressed Send while we listened");
        assert!(e.listened(false, true, false), "still silent once it's over");
    }

    #[test]
    fn listens_after_waking_up_and_now_and_then() {
        let (t, w) = (Instant::now(), SystemTime::now());
        let s = Duration::from_secs;
        let mut x = When::new(t, w);
        assert!(!x.due(t + s(5), w + s(5), false));
        assert!(!x.due(t + s(10), w + s(10), false));
        assert!(x.due(t + s(15), w + s(15), false));
        assert!(!x.due(t + s(20), w + s(20), false));
        // asleep for an hour (the ticks may or may not have counted it)
        assert!(!x.due(t + s(25), w + s(3625), false), "not at once");
        assert!(!x.due(t + s(30), w + s(3630), false));
        assert!(x.due(t + s(35), w + s(3635), true));
        x.soon(t + s(40), s(2));
        assert!(x.due(t + s(45), w + s(3645), false), "the user looks for a device");
    }
}
