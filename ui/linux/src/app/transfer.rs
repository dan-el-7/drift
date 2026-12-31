//! One share as the window sees it, and how its numbers are written.
use serde::{Deserialize, Serialize};

use super::core::FileInfo;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum State {
    Connecting,
    Request,
    Waiting,
    Xfer,
    Done,
    Declined,
    Cancelled,
    Failed,
}

/// How far one file of a share got.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
pub enum End {
    /// Received here, or confirmed saved by the Drift device it went to.
    Arrived,
    /// All of it left this PC, but the other side never confirmed it (stock Quick Share can't).
    Sent,
    /// Not all of it got across.
    Missing,
}

#[derive(Default, Clone)]
pub struct Transfer {
    /// Ours, never reused (a share has no id until the core names it).
    pub key: u64,
    pub share: u64,
    pub incoming: bool,
    pub peer: String,
    pub files: Vec<FileInfo>,
    pub pin: Option<String>,
    pub state: State,
    pub done: u64,
    pub total: u64,
    pub bps: f64,
    pub medium: String,
    pub saved: Option<std::path::PathBuf>,
    pub texts: u32,
    /// How long the fast link took to set up.
    pub setup_ms: u64,
    /// Measured while on a direct link (None = not measured).
    pub online: Option<bool>,
    /// Seconds in a row without internet, on a direct link.
    pub offline_for: u32,
    pub drift: bool,
    pub trusted: bool,
    pub text_kind: Option<String>,
    pub text: Option<String>,
    /// Outgoing: what was sent (Try again after a failure).
    pub sent: Vec<std::path::PathBuf>,
    pub moving_since: Option<f64>,
    pub warned_slow: bool,
    pub slow_since: Option<f64>,
    pub warned_weak: bool,
    pub steady: Steady,
    pub ended: f64,
    pub mode: Option<String>,
    pub queued: bool,
    /// Per file, as the core reports them: left this PC (false), or saved over there or here (true).
    pub marks: std::collections::HashMap<usize, bool>,
}

impl Default for State {
    fn default() -> Self {
        State::Connecting
    }
}

impl Transfer {
    pub fn p(&self) -> f64 {
        if self.total > 0 { (self.done as f64 / self.total as f64).min(1.0) } else { 0.0 }
    }
    pub fn size(&self) -> u64 {
        if self.total > 0 { self.total } else { self.files.iter().map(|f| f.size).sum() }
    }
    pub fn active(&self) -> bool {
        matches!(self.state, State::Connecting | State::Request | State::Waiting | State::Xfer)
    }
    pub fn mark(&mut self, file: usize, saved: bool) {
        *self.marks.entry(file).or_default() |= saved;
    }
    pub fn end(&self, file: usize) -> End {
        match self.marks.get(&file) {
            _ if self.state == State::Done => End::Arrived,
            Some(true) => End::Arrived,
            // a Drift device confirms every file it saves, so there "sent" alone isn't enough
            Some(false) if !self.marks.values().any(|saved| *saved) => End::Sent,
            _ => End::Missing,
        }
    }
    pub fn text_only(&self) -> bool {
        self.files.is_empty() && self.texts > 0
    }
    pub fn is_link(&self) -> bool {
        self.text_kind.as_deref() == Some("url") && self.text.as_deref().is_some_and(is_web_link)
    }
    /// The folder everything is in, if one folder was sent.
    pub fn folder(&self) -> Option<&str> {
        fn top(f: &FileInfo) -> Option<&str> {
            f.folder.as_deref()?.split('/').next().filter(|t| !t.is_empty())
        }
        let first = top(self.files.first()?)?;
        self.files.iter().all(|f| top(f) == Some(first)).then_some(first)
    }
    pub fn title(&self) -> String {
        let noun = match self.text_kind.as_deref() {
            Some("url") => "a link",
            Some("phone") => "a phone number",
            Some("address") => "an address",
            _ => "some text",
        };
        if self.text_only() {
            return capital(noun);
        }
        let files = match (self.folder(), &self.files[..]) {
            (Some(dir), _) => dir.into(),
            (_, [one]) => one.name.clone(),
            (_, []) => "Files".into(),
            (_, many) => format!("{} files", many.len()),
        };
        if self.texts > 0 { format!("{files} and {noun}") } else { files }
    }
    pub fn status(&self) -> String {
        match self.state {
            State::Request => "WAITING FOR YOU".into(),
            State::Waiting | State::Connecting => "WAITING".into(),
            State::Xfer => format!("{}%", (self.p() * 100.0).floor()),
            State::Done => if self.incoming { "SAVED" } else { "SENT" }.into(),
            State::Declined => "DECLINED".into(),
            State::Cancelled => "CANCELLED".into(),
            State::Failed => "FAILED".into(),
        }
    }
    pub fn direct(&self) -> bool {
        matches!(self.medium.as_str(), "hotspot" | "direct" | "phone_hosted" | "dual")
    }
    pub fn link_name(&self) -> &str {
        match self.medium.as_str() {
            "bluetooth" => "Bluetooth",
            "reconnecting" => "Reconnecting",
            "lan" => "Wi-Fi",
            "hotspot" | "direct" | "phone_hosted" => "Direct link",
            "same_hotspot" => "Hotspot",
            "dual" => "Direct + Wi-Fi",
            m => m,
        }
    }
    /// Link details (Settings), under the device's name while it runs: short names only.
    pub fn link_live(&self) -> &str {
        match self.medium.as_str() {
            "lan" => "Wi-Fi LAN",
            "direct" | "hotspot" => "Wi-Fi Direct",
            "phone_hosted" => "Phone Direct",
            "same_hotspot" => "Phone hotspot",
            _ => self.link_name(),
        }
    }
    /// ... and once it's done: which link, and how fast it came up.
    pub fn link_detail(&self) -> String {
        let name = match self.medium.as_str() {
            "hotspot" => "Hotspot",
            "dual" => "Wi-Fi Direct + Wi-Fi",
            _ => self.link_live(),
        };
        if self.setup_ms > 0 && self.medium != "bluetooth" { format!("{name} · set up {:.1} s", self.setup_ms as f64 / 1000.0) } else { name.into() }
    }
}

pub fn is_web_link(s: &str) -> bool {
    let s = s.trim();
    let l = s.to_ascii_lowercase();
    (l.starts_with("http://") && l.len() > 7 || l.starts_with("https://") && l.len() > 8) && !s.contains(char::is_whitespace)
}

pub fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

pub fn mb(b: u64) -> String {
    let b = b as f64;
    if b >= 1e9 {
        format!("{:.2} GB", b / 1e9)
    } else if b >= 1e7 {
        format!("{:.0} MB", b / 1e6)
    } else {
        format!("{:.1} MB", (b / 1e6).max(0.1))
    }
}

/// Value and unit.
pub fn speed(bps: f64) -> (String, &'static str) {
    match bps {
        b if b < 1e3 => ("–".into(), ""),
        b if b >= 1e9 => (format!("{:.2}", b / 1e9), "GB/s"),
        b if b >= 1e7 => (format!("{:.0}", b / 1e6), "MB/s"),
        b if b >= 1e5 => (format!("{:.1}", b / 1e6), "MB/s"),
        b => (format!("{:.0}", b / 1e3), "KB/s"),
    }
}

pub fn time_left(s: Option<u32>) -> (String, &'static str) {
    match s {
        None => ("–".into(), ""),
        Some(s) if s < 60 => (s.to_string(), "s"),
        Some(s) if s < 3600 => (((s + 30) / 60).to_string(), "min"),
        Some(s) => (format!("{:.1}", s as f64 / 3600.0), "h"),
    }
}

impl Transfer {
    /// Once a second on a direct link: is this PC online? One bad reading is no outage (the monitor starts out
    /// saying "offline" in a Flatpak); three in a row are, and that stays said.
    pub fn saw_online(&mut self, now: bool) {
        self.offline_for = if now { 0 } else { self.offline_for + 1 };
        if self.offline_for >= 3 {
            self.online = Some(false);
        } else if now {
            self.online.get_or_insert(true);
        }
    }
}

/// Speed and seconds left, evened out so they can be read (the raw speed jumps several times a second).
/// Time left stays unknown for the first seconds, and starts over when the link changes. Tick it twice a second.
#[derive(Default, Clone)]
pub struct Steady {
    pub bps: f64,
    pub left: Option<u32>,
    slow: f64,
    ticks: u32,
    medium: String,
}

impl Steady {
    pub fn tick(&mut self, bps: f64, left: u64, medium: &str) {
        let bps = if bps.is_finite() { bps.max(0.0) } else { 0.0 };
        if self.medium != medium {
            (self.medium, self.ticks) = (medium.into(), 0);
        }
        if medium == "reconnecting" {
            (self.bps, self.left) = (0.0, None);
            return;
        }
        if bps > 0.0 || self.ticks > 0 {
            self.ticks += 1;
            // at first take what comes; then about 1 s behind for speed, 4 s for the time left
            self.bps += (bps - self.bps) * (1.0 / self.ticks as f64).max(0.35);
            self.slow += (bps - self.slow) * (1.0 / self.ticks as f64).max(0.12);
        }
        self.left = (self.ticks >= 6 && self.slow > 1000.0).then(|| (left as f64 / self.slow).ceil() as u32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, folder: Option<&str>) -> FileInfo {
        FileInfo { name: name.into(), size: 1, folder: folder.map(Into::into) }
    }

    #[test]
    fn a_blip_is_not_offline() {
        let mut t = Transfer::default();
        t.saw_online(false); // the monitor's first word
        assert_eq!(t.online, None);
        t.saw_online(true);
        t.saw_online(false);
        t.saw_online(false);
        t.saw_online(true);
        assert_eq!(t.online, Some(true));
        (0..3).for_each(|_| t.saw_online(false));
        t.saw_online(true);
        assert_eq!(t.online, Some(false), "it did go offline during this one");
    }

    #[test]
    fn titles() {
        let t = |files: Vec<FileInfo>, texts, kind: &str| Transfer { files, texts, text_kind: Some(kind.into()), ..Default::default() }.title();
        assert_eq!(t(vec![file("a.jpg", None)], 0, ""), "a.jpg");
        assert_eq!(t(vec![file("a", None), file("b", None)], 0, ""), "2 files");
        assert_eq!(t(vec![file("a", Some("Trip")), file("b", Some("Trip/Day 1"))], 0, ""), "Trip");
        assert_eq!(t(vec![file("a", Some("Trip")), file("b", None)], 1, "url"), "2 files and a link");
        assert_eq!(t(vec![], 1, "phone"), "A phone number");
    }

    #[test]
    fn numbers() {
        assert_eq!(mb(148_000_000), "148 MB");
        assert_eq!(mb(20), "0.1 MB");
        assert_eq!(speed(0.0).0, "–");
        assert_eq!(speed(33.9e6), ("34".into(), "MB/s"));
        assert_eq!(time_left(Some(90)), ("2".into(), "min"));
        let mut s = Steady::default();
        (0..5).for_each(|_| s.tick(1e6, 10_000_000, "lan"));
        assert_eq!(s.left, None);
        s.tick(1e6, 10_000_000, "lan");
        assert_eq!(s.left, Some(10));
        s.tick(1e6, 10_000_000, "direct");
        assert_eq!(s.left, None, "a new link starts over");
    }

    #[test]
    fn only_web_links_open() {
        assert!(is_web_link(" https://a.b/c "));
        assert!(!is_web_link("https://a b"));
        assert!(!is_web_link("file:///etc/passwd"));
        assert!(!is_web_link("https://"));
    }
}
