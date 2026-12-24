//! What two Drift devices tell each other beyond Quick Share, inside the encrypted channel: which
//! connection mode each side picked, which files arrived, and the second link of Dual mode. Stock Quick
//! Share never gets these frames, and older Drift versions ignore them.

use crate::proto::sharing as sh;

pub(crate) fn frame(d: sh::DriftFrame) -> sh::V1Frame {
    sh::V1Frame { drift: Some(d), ..Default::default() }
}

/// How a transfer may travel (Settings > Connection). In order of caution: when the two sides differ, the
/// smaller one is used, so either can hold both to the safer choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// The network both are on; no Wi-Fi Direct. Bluetooth if they can't reach each other there.
    WifiOnly = 1,
    /// A direct link first, then the network, then Bluetooth.
    #[default]
    Direct = 2,
    /// The direct link and the network together, for as long as that is faster than the direct link alone.
    Dual = 3,
}

impl Mode {
    pub fn from_name(s: &str) -> Option<Self> {
        Some(match s {
            "wifi" => Self::WifiOnly,
            "direct" => Self::Direct,
            "dual" => Self::Dual,
            _ => return None,
        })
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::WifiOnly => "wifi",
            Self::Direct => "direct",
            Self::Dual => "dual",
        }
    }

    /// Anything we don't know (a later version's mode) counts as the default.
    fn from_wire(v: Option<i32>) -> Self {
        match v {
            Some(1) => Self::WifiOnly,
            Some(3) => Self::Dual,
            _ => Self::Direct,
        }
    }
}

/// One session's view of the Drift device on the other side.
#[derive(Clone, Debug, Default)]
pub struct Peer {
    /// None: the other side isn't Drift, say nothing.
    ours: Option<Mode>,
    theirs: Option<Mode>,
}

impl Peer {
    pub(crate) fn new(ours: Mode) -> Self {
        Self { ours: Some(ours), theirs: None }
    }

    pub(crate) fn hello(&self) -> Option<sh::V1Frame> {
        Some(frame(sh::DriftFrame { hello: Some(true), mode: Some(self.ours? as i32), ..Default::default() }))
    }

    pub(crate) fn on_frame(&mut self, d: &sh::DriftFrame) {
        if self.ours.is_some() && d.hello == Some(true) && self.theirs.is_none() {
            self.theirs = Some(Mode::from_wire(d.mode));
        }
    }

    /// It said hello: it confirms saved files and has a mode.
    pub fn greeted(&self) -> bool {
        self.theirs.is_some()
    }

    /// The mode both sides follow. One that never said (stock, an older Drift) counts as Direct.
    pub fn agreed(&self, ours: Mode) -> Mode {
        ours.min(self.theirs.unwrap_or_default())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn agreed(us: Mode, them: Mode) -> Mode {
        let (mut a, b) = (Peer::new(us), Peer::new(them));
        a.on_frame(&b.hello().unwrap().drift.unwrap());
        a.agreed(us)
    }

    #[test]
    fn the_safer_choice_wins_whoever_made_it() {
        use Mode::*;
        for (a, b, want) in [
            (WifiOnly, Dual, WifiOnly), (WifiOnly, Direct, WifiOnly), (Direct, Dual, Direct),
            (Dual, Dual, Dual), (Direct, Direct, Direct), (WifiOnly, WifiOnly, WifiOnly),
        ] {
            assert_eq!(agreed(a, b), want, "{a:?} with {b:?}");
            assert_eq!(agreed(b, a), want, "{b:?} with {a:?}");
        }
    }

    #[test]
    fn stock_and_older_versions_count_as_direct() {
        assert!(Peer::default().hello().is_none(), "stock Quick Share gets no Drift frame");
        assert_eq!(Peer::new(Mode::Dual).agreed(Mode::Dual), Mode::Direct, "no second link without a yes");
        assert_eq!(Peer::new(Mode::WifiOnly).agreed(Mode::WifiOnly), Mode::WifiOnly, "our own choice still holds");
        assert_eq!(Mode::from_wire(Some(9)), Mode::Direct);
    }
}
