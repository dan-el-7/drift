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
    our_zip: bool,
    their_zip: bool,
    our_follows: bool,
    their_follows: bool,
    /// The share's id and proof: ours as the sender, theirs as the receiver.
    our_share: Option<(crate::resume::ShareId, Vec<u8>)>,
    their_share: Option<(crate::resume::ShareId, Vec<u8>)>,
    our_resumes: bool,
    their_resumes: bool,
}

impl Peer {
    pub(crate) fn new(ours: Mode, zip: bool) -> Self {
        Self { ours: Some(ours), theirs: None, our_zip: zip, their_zip: false, ..Default::default() }
    }

    pub(crate) fn set_follows(&mut self, on: bool) {
        self.our_follows = on;
    }

    /// Sender: this share's id, and the proof if it's coming back (empty if not).
    pub(crate) fn set_share(&mut self, id: crate::resume::ShareId, proof: Vec<u8>) {
        self.our_share = Some((id, proof));
    }

    /// Receiver: a share whose link dies can be continued.
    pub(crate) fn set_resumes(&mut self) {
        self.our_resumes = true;
    }

    pub fn share(&self) -> Option<&(crate::resume::ShareId, Vec<u8>)> {
        self.their_share.as_ref()
    }

    pub fn resumes(&self) -> bool {
        self.their_resumes
    }

    pub(crate) fn hello(&self) -> Option<sh::V1Frame> {
        Some(frame(sh::DriftFrame { hello: Some(true), mode: Some(self.ours? as i32), zip: Some(self.our_zip), direct_follows: self.our_follows.then(|| self.agreed(self.ours.unwrap_or_default()) != Mode::WifiOnly),
            share_id: self.our_share.as_ref().map(|s| s.0.to_vec()),
            proof: self.our_share.as_ref().map(|s| s.1.clone()).filter(|p| !p.is_empty()),
            resumes: self.our_resumes.then_some(true), ..Default::default() }))
    }

    pub(crate) fn on_frame(&mut self, d: &sh::DriftFrame) {
        if self.ours.is_some() && d.hello == Some(true) && self.theirs.is_none() {
            self.theirs = Some(Mode::from_wire(d.mode));
            self.their_zip = d.zip == Some(true);
            self.their_follows = d.direct_follows == Some(true);
            self.their_resumes = d.resumes == Some(true);
            self.their_share = d.share_id.as_deref().and_then(|b| b.try_into().ok()).map(|id| (id, d.proof.clone().unwrap_or_default()));
        }
    }

    /// It said hello: it confirms saved files and has a mode.
    pub fn greeted(&self) -> bool {
        self.theirs.is_some()
    }

    /// The receiver sets up a direct link after the shared network.
    pub fn direct_follows(&self) -> bool {
        self.their_follows
    }

    /// Both sides want file chunks compressed. Older versions never say so.
    pub fn zip(&self) -> bool {
        self.our_zip && self.their_zip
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
        let (mut a, b) = (Peer::new(us, true), Peer::new(them, true));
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
    fn compression_needs_a_yes_from_both() {
        for (us, them) in [(true, true), (true, false), (false, true), (false, false)] {
            let (mut a, b) = (Peer::new(Mode::Direct, us), Peer::new(Mode::Direct, them));
            assert!(!a.zip(), "not before it said so");
            a.on_frame(&b.hello().unwrap().drift.unwrap());
            assert_eq!(a.zip(), us && them);
        }
        // 0.2.10 and older say hello without it
        let mut a = Peer::new(Mode::Direct, true);
        a.on_frame(&sh::DriftFrame { hello: Some(true), mode: Some(2), ..Default::default() });
        assert!(a.greeted() && !a.zip());
    }

    #[test]
    fn stock_and_older_versions_count_as_direct() {
        assert!(Peer::default().hello().is_none(), "stock Quick Share gets no Drift frame");
        assert_eq!(Peer::new(Mode::Dual, true).agreed(Mode::Dual), Mode::Direct, "no second link without a yes");
        assert_eq!(Peer::new(Mode::WifiOnly, true).agreed(Mode::WifiOnly), Mode::WifiOnly, "our own choice still holds");
        assert_eq!(Mode::from_wire(Some(9)), Mode::Direct);
    }
}
