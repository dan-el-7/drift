//! What the motion layer shows: one pose per screen. Every look draws these springs its own way.
//! Port of `ui/windows/Stage/StageModel.cs` and `Sp.cs`; coordinates are pixels in a 380×520 window.
use std::collections::BTreeMap;
use std::f64::consts::PI;
use std::sync::LazyLock;

use drift_design::Spring;

static SPRINGS: LazyLock<BTreeMap<String, Spring>> = LazyLock::new(drift_design::springs);

pub fn clamp(v: f64) -> f64 {
    v.clamp(0.0, 1.0)
}

/// A damped spring stepped per frame, the same solver as the prototype and Windows.
#[derive(Clone)]
pub struct Sp {
    pub x: f64,
    pub to: f64,
    v: f64,
    spring: Spring,
}

impl Sp {
    pub fn new(x: f64, spring: &str) -> Self {
        Sp { x, to: x, v: 0.0, spring: SPRINGS[spring] }
    }
    pub fn go(&mut self, to: f64) -> &mut Self {
        self.to = to;
        self
    }
    pub fn go_with(&mut self, to: f64, spring: &str) {
        self.to = to;
        self.spring = SPRINGS[spring];
    }
    pub fn snap(&mut self, x: f64) -> &mut Self {
        (self.x, self.to, self.v) = (x, x, 0.0);
        self
    }
    pub fn step(&mut self, dt: f64, reduced: bool) {
        if reduced {
            (self.x, self.v) = (self.to, 0.0);
            return;
        }
        let w = 2.0 * PI / (self.spring.response_ms / 1000.0);
        let n = (dt / 0.004).ceil().max(1.0);
        let h = dt / n;
        for _ in 0..n as usize {
            self.v += (-w * w * (self.x - self.to) - 2.0 * self.spring.damping_ratio * w * self.v) * h;
            self.x += self.v * h;
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Idle,
    Devices,
    Pin,
    Ring,
    Done,
}

/// A nearby device's drop.
pub struct Node {
    pub id: String,
    pub tx: f64,
    pub ty: f64,
    pub a: Sp,
    pub k: Sp,
}

pub const R: f64 = 84.0;
pub const RB: f64 = 26.0;
const ANGLES: [f64; 5] = [-90.0, 25.0, 155.0, -25.0, 205.0];

pub struct Model {
    pub cx: f64,
    pub cy: f64,
    pub w: f64,
    pub h: f64,
    pub mode: Mode,
    pub pin: Option<String>,
    /// When the code appeared, on the stage clock.
    pub pin_start: f64,
    /// MB/s of the transfer on screen.
    pub rate: f64,
    pub peer_name: String,
    /// The stage clock, seconds.
    pub t: f64,
    pub reduced: bool,
    pub sonar: Sp,
    pub core: Sp,
    pub peer: Sp,
    pub peer_y: Sp,
    pub ring: Sp,
    pub ring_s: Sp,
    pub dial: Sp,
    pub p: Sp,
    pub puff: Sp,
    pub fill: Sp,
    pub digits: Sp,
    pub dim: Sp,
    pub nodes: Vec<Node>,
}

impl Default for Model {
    fn default() -> Self {
        let s = |x| Sp::new(x, "settle");
        Model {
            cx: 190.0,
            cy: 200.0,
            w: 380.0,
            h: 520.0,
            mode: Mode::Idle,
            pin: None,
            pin_start: 0.0,
            rate: 0.0,
            peer_name: String::new(),
            t: 0.0,
            reduced: false,
            sonar: s(1.0),
            core: s(1.0),
            peer: s(0.0),
            peer_y: Sp::new(-40.0, "drop"),
            ring: s(0.0),
            ring_s: s(0.6),
            dial: s(0.0),
            p: s(0.0),
            puff: Sp::new(0.0, "puff"),
            fill: s(0.0),
            digits: s(0.0),
            dim: s(1.0),
            nodes: vec![],
        }
    }
}

impl Model {
    pub fn pose(&mut self, mode: Mode, pin: Option<&str>, peer: Option<&str>, p: f64, dim: bool) {
        let prev = std::mem::replace(&mut self.mode, mode);
        let on = |b: bool| if b { 1.0 } else { 0.0 };
        self.dim.go(if dim { 0.14 } else { 1.0 });
        self.sonar.go(match mode {
            Mode::Idle => 1.0,
            Mode::Devices => 0.5,
            _ => 0.0,
        });
        self.core.go(on(matches!(mode, Mode::Idle | Mode::Devices)));
        let docked = matches!(mode, Mode::Pin | Mode::Ring);
        if docked && self.peer.x < 0.05 {
            self.peer_y.snap(-30.0);
        }
        self.peer.go(on(docked));
        self.peer_y.go(if docked { self.cy - 146.0 } else { -40.0 });
        if let Some(n) = peer {
            self.peer_name = n.into();
        }
        let ring = mode == Mode::Ring;
        self.ring.go(on(ring));
        self.ring_s.go(if ring { 1.0 } else { 0.6 });
        self.dial.go(on(ring));
        if ring && prev != Mode::Ring {
            self.p.snap(p);
        }
        self.digits.go_with(on(mode == Mode::Pin), "snappy");
        if mode == Mode::Pin {
            if self.pin.as_deref() != pin {
                self.pin = pin.map(Into::into);
                self.pin_start = self.t;
            }
        } else {
            self.pin = None;
        }
        if mode == Mode::Done {
            self.p.go_with(1.0, "snappy");
            self.puff.snap(RB).go_with(self.w.hypot(self.h) * 0.68, "puff");
            self.fill.go(1.0);
        } else {
            self.puff.go_with(0.0, "settle");
            self.fill.go(0.0);
        }
        if mode != Mode::Devices {
            for n in &mut self.nodes {
                n.a.go(0.0);
                n.k.go_with(0.0, "settle");
            }
        }
    }

    /// A nearby device: its drop pinches off the centre and settles on an orbit. Returns where.
    pub fn add_node(&mut self, id: &str) -> (f64, f64) {
        let i = self.nodes.iter().position(|n| n.id == id).unwrap_or_else(|| {
            // the first free place: a device that left may have freed one between two others
            let place = |i: usize| {
                let a = ANGLES[i % ANGLES.len()].to_radians();
                (self.cx + a.cos() * 112.0, self.cy + a.sin() * 112.0)
            };
            let free = (0..ANGLES.len()).find(|&i| self.nodes.iter().all(|n| (n.tx, n.ty) != place(i)));
            let (tx, ty) = place(free.unwrap_or(self.nodes.len()));
            self.nodes.push(Node { id: id.into(), tx, ty, a: Sp::new(0.0, "settle"), k: Sp::new(0.0, "drop") });
            self.nodes.len() - 1
        });
        let n = &mut self.nodes[i];
        n.a.go(1.0);
        n.k.go_with(1.0, "drop");
        (n.tx, n.ty)
    }

    pub fn remove_node(&mut self, id: &str) {
        if let Some(n) = self.nodes.iter_mut().find(|n| n.id == id) {
            n.a.go(0.0);
            n.k.go_with(0.0, "settle");
        }
    }

    /// The self-eating ring: outer edge R -> RB (slow, then the swallow), inner edge -> 0.
    pub fn ring_geo(p: f64, w: f64) -> (f64, f64) {
        (R + (RB - R) * p.powf(1.6), (R - w) * (1.0 - p))
    }

    pub fn step(&mut self, dt: f64) {
        self.t += dt;
        let r = self.reduced;
        for s in [
            &mut self.sonar, &mut self.core, &mut self.peer, &mut self.peer_y, &mut self.ring, &mut self.ring_s, &mut self.dial, &mut self.p,
            &mut self.puff, &mut self.fill, &mut self.digits, &mut self.dim,
        ] {
            s.step(dt, r);
        }
        for n in &mut self.nodes {
            n.a.step(dt, r);
            n.k.step(dt, r);
        }
        self.nodes.retain(|n| n.a.to != 0.0 || n.a.x >= 0.01);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_stepped_spring_matches_the_reference() {
        for (name, spring) in SPRINGS.iter() {
            let mut s = Sp::new(0.0, name);
            s.go(1.0);
            for i in 1..=90 {
                s.step(1.0 / 60.0, false);
                let want = spring.value_at(i as f64 * 1000.0 / 60.0);
                assert!((s.x - want).abs() < 0.03, "{name} frame {i}: {} vs {want}", s.x);
            }
        }
    }

    #[test]
    fn devices_never_share_a_place() {
        let mut m = Model::default();
        m.pose(Mode::Devices, None, None, 0.0, false);
        for id in ["a", "b", "c"] {
            m.add_node(id);
        }
        m.remove_node("a");
        (0..120).for_each(|_| m.step(1.0 / 60.0));
        m.add_node("d");
        let mut at: Vec<_> = m.nodes.iter().map(|n| (n.tx as i64, n.ty as i64)).collect();
        at.sort();
        at.dedup();
        assert_eq!(at.len(), 3);
    }
}
