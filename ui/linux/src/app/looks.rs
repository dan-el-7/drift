//! The three looks. Port of `ui/windows/Stage/Renderers.cs`; the constants were tuned by eye there.
use std::collections::HashMap;
use std::f64::consts::PI;

use gtk::{gdk, glib, graphene, gsk, prelude::*};

use super::digits::{DIGITS, UNITS};
use super::paint::{alpha, circle, disc, polyline, rect, round};
use super::stage::{Mode, Model, R, clamp};

#[derive(Clone, Copy, PartialEq)]
pub struct Palette {
    pub ink: gdk::RGBA,
    pub paper: gdk::RGBA,
    pub g1: gdk::RGBA,
    pub g2: gdk::RGBA,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Ink,
    Mono,
    Field,
}

/// Real throughput -> on-screen speed (motion.json throughput_visual: log scale, 24..640 px/s).
fn px_per_sec(mbps: f64) -> f64 {
    24.0 + (640.0 - 24.0) * ((1.0 + mbps).ln() / 121f64.ln()).min(1.0)
}

/// One pass of the ink recipe: blur, sum, keep what's over half. `sum_of_two`: the layers come out of a
/// 50% cross-fade (an exact sum, halved), so the gain doubles.
pub fn threshold(s: &gtk::Snapshot, contrast: f64, sum_of_two: bool, ink: &gdk::RGBA) {
    let gain = if sum_of_two { contrast * 2.0 } else { contrast } as f32;
    #[rustfmt::skip]
    let m = graphene::Matrix::from_float([
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, 0.0,
        0.0, 0.0, 0.0, gain,
    ]);
    s.push_color_matrix(&m, &graphene::Vec4::new(ink.red(), ink.green(), ink.blue(), -(contrast as f32 - 1.0) / 2.0));
}

pub struct Looks {
    pub look: Look,
    ripples: Vec<f64>,
    last_ripple: f64,
    /// Droplets on their way to the ring (y, radius), or Monolith's dashes and Field's pulses.
    drops: Vec<(f64, f64)>,
    pin: InkPin,
    cells: [char; 4],
    cells_for: f64,
    pin_cells: HashMap<usize, f64>,
    pin_for: String,
}

fn rnd() -> f64 {
    glib::random_double()
}

impl Looks {
    pub fn new(look: Look) -> Self {
        Looks {
            look,
            ripples: vec![],
            last_ripple: -9.0,
            drops: vec![],
            pin: InkPin::default(),
            cells: [' '; 4],
            cells_for: f64::NAN,
            pin_cells: HashMap::new(),
            pin_for: String::new(),
        }
    }

    pub fn draw(&mut self, w: &impl IsA<gtk::Widget>, s: &gtk::Snapshot, m: &Model, c: &Palette, dt: f64) {
        match self.look {
            Look::Ink => self.ink(s, m, c, dt),
            Look::Mono => self.mono(w, s, m, c, dt),
            Look::Field => self.field(s, m, c, dt),
        }
    }

    // ------------------------------------------------------------------ Ink

    fn ink(&mut self, s: &gtk::Snapshot, m: &Model, c: &Palette, dt: f64) {
        /// Win2D's blur amounts are standard deviations; GTK's radius is twice that.
        const WIDE: f64 = 7.0 * 0.8 * 2.0;
        const THIN: f64 = 4.0 * 0.8 * 2.0;
        const CONTRAST: f64 = 12.0;
        let ring = m.ring.x > 0.02;
        threshold(s, CONTRAST, ring, &c.ink);
        if ring {
            s.push_cross_fade(0.5);
        }
        s.push_blur(WIDE);
        self.ink_shapes(s, m, dt);
        s.pop();
        if ring {
            s.pop(); // first layer done; the second is the ring, blurred less (or it would vanish)
            s.push_blur(THIN);
            let p = clamp(m.p.x);
            let (ro, ri) = Model::ring_geo(p, 1.5);
            let mid = (ro + ri) / 2.0;
            let width = (ro - ri).max(12.0) * clamp(m.ring.x);
            let path = polyline(
                (0..96).map(|i| {
                    let a = i as f64 / 96.0 * PI * 2.0;
                    let wob = if m.reduced { 0.0 } else { 1.8 * (5.0 * a + m.t * 2.2).sin() * (1.0 - p) };
                    let r = (mid + wob) * m.ring_s.x;
                    (m.cx + a.cos() * r, m.cy + a.sin() * r)
                }),
                true,
            );
            s.append_stroke(&path, &gsk::Stroke::new(width as f32), &gdk::RGBA::WHITE);
            s.pop();
            s.pop();
        }
        s.pop();
        self.pin.draw(s, m, c);
    }

    fn ink_shapes(&mut self, s: &gtk::Snapshot, m: &Model, dt: f64) {
        let (cx, cy, t) = (m.cx, m.cy, m.t);
        let dot = |x: f64, y: f64, r: f64| disc(s, x, y, r, &gdk::RGBA::WHITE);
        let breath = if m.reduced { 1.0 } else { 1.0 + 0.25 * (0.5 - 0.5 * (2.0 * PI * t / 2.4).cos()) };
        dot(cx, cy, 12.0 * breath * m.core.x);
        // lava-lamp satellites: full orbit idle, tighter elsewhere, same drop size (they keep fusing)
        if !m.reduced && m.core.x > 0.02 {
            for i in 0..3 {
                let i = i as f64;
                let a = t * (0.55 + i * 0.23) + i * 2.1;
                let rr = (20.0 + 9.0 * (t * 0.8 + i).sin()) * m.core.x * if m.mode == Mode::Idle { 1.0 } else { 0.6 };
                dot(cx + a.cos() * rr, cy + a.sin() * rr, (4.5 + i) * m.core.x);
            }
        }
        // presence ripples: liquid rings that thin until they evaporate
        if m.sonar.x > 0.05 && !m.reduced && t - self.last_ripple > 2.8 {
            self.ripples.push(t);
            self.last_ripple = t;
        }
        self.ripples.retain(|t0| t - t0 < 2.6);
        for t0 in &self.ripples {
            let u = (t - t0) / 2.6;
            let lw = 9.0 * (1.0 - u).powf(1.3) * (m.sonar.x * 1.4).min(1.0);
            if lw > 0.2 {
                circle(s, cx, cy, 16.0 + u * 110.0, lw, &gdk::RGBA::WHITE);
            }
        }
        // Small drops have their own life: a breathing wobble, a bob, a satellite that fuses in and out.
        let goofy = |x: f64, y: f64, r: f64, ph: f64| {
            if r < 0.3 {
                return;
            }
            if m.reduced {
                return dot(x, y, r);
            }
            let bob = 2.2 * (t * 1.3 + ph).sin();
            dot(x + 1.5 * (t * 0.9 + ph * 2.0).sin(), y + bob, r * (1.0 + 0.12 * (t * 1.7 + ph).sin()));
            let a = t * (1.1 + 0.15 * (ph % 3.0)) + ph;
            let rr = (12.0 + 5.0 * (t * 0.9 + ph).sin()) * (r / 11.0);
            dot(x + a.cos() * rr, y + bob + a.sin() * rr, 4.6 * (r / 11.0));
        };
        for (i, n) in m.nodes.iter().enumerate() {
            goofy(cx + (n.tx - cx) * n.k.x, cy + (n.ty - cy) * n.k.x, 11.0 * n.a.x, 1.7 + i as f64 * 2.3);
        }
        goofy(cx, m.peer_y.x, 10.0 * m.peer.x, 0.4); // the other device
        // droplets feeding the ring at the real speed
        if m.ring.x > 0.02 && !m.reduced && m.mode == Mode::Ring {
            let (ro, _) = Model::ring_geo(clamp(m.p.x), 1.5);
            let sp = px_per_sec(m.rate);
            if rnd() < dt * if m.rate < 1.0 { 1.2 } else { 9.0 } {
                self.drops.push((m.peer_y.x + 6.0, 3.0 + rnd() * 2.0));
            }
            self.drops.iter_mut().for_each(|d| d.0 += sp * dt * 0.75);
            self.drops.retain(|d| d.0 < cy - ro + 4.0);
            for (y, r) in &self.drops {
                dot(cx + (y * 0.05).sin() * 2.0, *y, *r);
            }
        } else {
            self.drops.clear();
        }
        // the puff, with a living edge
        if m.puff.x > 0.5 {
            let path = polyline(
                (0..120).map(|i| {
                    let a = i as f64 / 120.0 * PI * 2.0;
                    let wob = if m.reduced { 0.0 } else { 7.0 * (6.0 * a + t * 3.0).sin() * (60.0 / m.puff.x).min(1.0) };
                    (cx + a.cos() * (m.puff.x + wob), cy + a.sin() * (m.puff.x + wob))
                }),
                true,
            );
            s.append_fill(&path, gsk::FillRule::Winding, &gdk::RGBA::WHITE);
        }
    }

    // ------------------------------------------------------------------ Monolith

    fn mono(&mut self, w: &impl IsA<gtk::Widget>, s: &gtk::Snapshot, m: &Model, c: &Palette, dt: f64) {
        let (cx, cy, t) = (m.cx, m.cy, m.t);
        let line = |x0, y0, x1, y1, col: gdk::RGBA| s.append_stroke(&polyline([(x0, y0), (x1, y1)], false), &gsk::Stroke::new(1.0), &col);
        if m.sonar.x > 0.01 && !m.reduced {
            for j in 0..3 {
                let u = (t / 2.8 + j as f64 / 3.0) % 1.0;
                circle(s, cx, cy, 8.0 + u * 116.0, 1.0, &alpha(c.g1, 0.5 * (1.0 - u).powf(1.6) * m.sonar.x));
            }
        }
        for n in m.nodes.iter().filter(|n| n.a.x >= 0.01) {
            let (x, y) = (cx + (n.tx - cx) * n.k.x, cy + (n.ty - cy) * n.k.x);
            line(cx, cy, x, y, alpha(c.g2, n.a.x));
            disc(s, x, y, 4.5, &alpha(c.ink, n.a.x));
        }
        if m.peer.x > 0.01 {
            let ny = m.peer_y.x;
            let (ro, _) = Model::ring_geo(clamp(m.p.x), 1.5);
            let end = if m.mode == Mode::Ring { cy - ro - 22.0 * m.dial.x } else { cy - 12.0 };
            let a = clamp(m.peer.x);
            line(cx, ny + 7.0, cx, end.max(ny + 7.0), alpha(c.g2, a));
            disc(s, cx, ny, 4.0, &alpha(c.ink, a));
            if m.mode == Mode::Ring && !m.reduced {
                let sp = px_per_sec(m.rate);
                if rnd() < dt * if m.rate < 1.0 { 2.0 } else { 22.0 } {
                    self.drops.push((ny + 8.0, 0.0));
                }
                self.drops.iter_mut().for_each(|d| d.0 += sp * dt);
                self.drops.retain(|d| d.0 < end);
                for (y, _) in &self.drops {
                    s.append_color(&alpha(c.ink, a), &rect(cx - 0.75, *y, 1.5, if m.rate < 1.0 { 3.0 } else { 7.0 }));
                }
            } else {
                self.drops.clear();
            }
        }
        if m.core.x > 0.01 {
            let b = if m.reduced { 1.0 } else { 1.0 + 0.42 * (0.5 - 0.5 * (2.0 * PI * t / 2.4).cos()) };
            disc(s, cx, cy, 5.0 * b * m.core.x, &c.ink);
        }
        if m.dial.x > 0.01 {
            for i in 0..72 {
                let u = i as f64 / 72.0;
                let a = -PI / 2.0 + u * PI * 2.0;
                let (r0, r1) = (R + 14.0, R + if i % 6 == 0 { 21.0 } else { 18.0 });
                line(cx + a.cos() * r0, cy + a.sin() * r0, cx + a.cos() * r1, cy + a.sin() * r1, alpha(if u < m.p.x { c.ink } else { c.g2 }, m.dial.x));
            }
        }
        if m.ring.x > 0.01 {
            let (ro, ri) = Model::ring_geo(clamp(m.p.x), 1.5);
            let k = m.ring_s.x;
            circle(s, cx, cy, (ro + ri) / 2.0 * k, (ro - ri).max(1.5) * k, &alpha(c.ink, m.ring.x));
        }
        if m.puff.x > 0.5 {
            disc(s, cx, cy, m.puff.x, &c.ink);
        }
        self.mono_pin(w, s, m, c);
    }

    /// The code, crisp type resolving from noise: grey digits flicker under a light blur, then each locks
    /// in turn, sharpening as it drops 8 px into place.
    fn mono_pin(&mut self, w: &impl IsA<gtk::Widget>, s: &gtk::Snapshot, m: &Model, c: &Palette) {
        let Some(pin) = &m.pin else { return };
        if m.digits.x <= 0.01 {
            return;
        }
        if self.cells_for != m.pin_start {
            self.cells_for = m.pin_start;
            self.cells = [' '; 4];
        }
        let ms = (m.t - m.pin_start) * 1000.0;
        for (i, ch) in pin.chars().take(4).enumerate() {
            let at = 260.0 + i as f64 * 120.0;
            let (col, blur, dy);
            if m.reduced || ms >= at {
                let u = if m.reduced { 1.0 } else { clamp((ms - at) / 260.0) };
                self.cells[i] = ch;
                (col, blur, dy) = (c.ink, (1.0 - u) * 5.0, (1.0 - u) * (1.0 - u) * 8.0);
            } else {
                if rnd() < 0.6 || self.cells[i] == ' ' {
                    self.cells[i] = char::from(b'0' + glib::random_int_range(0, 10) as u8);
                }
                (col, blur, dy) = (c.g1, 1.5, 0.0);
            }
            let l = text_layout(w, &self.cells[i].to_string(), 88.0, pango::Weight::Semibold);
            let (lw, lh) = l.pixel_size();
            // 56 px cells centred on the window; letter-spacing -0.05em nudges each glyph 2.2 px right
            let x = m.cx - 112.0 + i as f64 * 56.0 + 28.0 + 2.2;
            if blur > 0.05 {
                s.push_blur(blur * 0.8 * 2.0);
            }
            text(s, &l, x - lw as f64 / 2.0, m.cy + dy - lh as f64 / 2.0, &alpha(col, m.digits.x));
            if blur > 0.05 {
                s.pop();
            }
        }
    }

    // ------------------------------------------------------------------ Field

    /// The window is a dot matrix and nothing else is drawn.
    fn field(&mut self, s: &gtk::Snapshot, m: &Model, c: &Palette, dt: f64) {
        const STEP: f64 = 10.0;
        const COLS: usize = 38;
        const ROWS: usize = 52;
        let (cx, cy, t) = (m.cx, m.cy, m.t);
        let (ro, ri) = Model::ring_geo(clamp(m.p.x), 4.0);
        let ny = m.peer_y.x;
        let br = if m.reduced { 1.0 } else { 0.5 - 0.5 * (2.0 * PI * t / 2.4).cos() };
        if let Some(pin) = m.pin.as_deref().filter(|p| *p != self.pin_for) {
            self.pin_for = pin.into();
            self.pin_cells.clear();
            let (c0, r0) = ((COLS - 26) / 2, ((cy - 5.0) / STEP).round() as usize - 3);
            for (gi, ch) in pin.bytes().take(4).enumerate() {
                let Some(g) = GLYPHS.get((ch.wrapping_sub(b'0')) as usize) else { continue };
                for (ry, row) in g.iter().enumerate() {
                    for rx in (0..5).filter(|rx| row >> (4 - rx) & 1 == 1) {
                        self.pin_cells.insert((r0 + ry) * COLS + c0 + gi * 7 + rx, 0.12 * gi as f64 + rnd() * 0.35);
                    }
                }
            }
        }
        let pin_t = if m.pin.is_some() { t - m.pin_start } else { 0.0 };
        if m.mode == Mode::Ring && !m.reduced {
            let sp = px_per_sec(m.rate);
            if rnd() < dt * if m.rate < 1.0 { 1.5 } else { 14.0 } {
                self.drops.push((ny + 10.0, 0.0));
            }
            self.drops.iter_mut().for_each(|d| d.0 += sp * dt);
            self.drops.retain(|d| d.0 < cy - ro);
        } else {
            self.drops.clear();
        }
        let nodes: Vec<_> = m.nodes.iter().map(|n| (cx + (n.tx - cx) * n.k.x, cy + (n.ty - cy) * n.k.x, n.a.x)).collect();
        for r in 0..ROWS {
            for col in 0..COLS {
                let (x, y) = (5.0 + col as f64 * STEP, 5.0 + r as f64 * STEP);
                let dx = x - cx;
                let d = dx.hypot(y - cy);
                let mut b = m.core.x * if d < 6.0 { 1.0 } else if d < 16.0 { 0.35 + 0.4 * br } else { 0.0 };
                if m.sonar.x > 0.01 && !m.reduced {
                    for j in 0..3 {
                        let u = (t / 2.8 + j as f64 / 3.0) % 1.0;
                        b = b.max(m.sonar.x * 0.75 * (1.0 - u).powf(1.4) * (-((d - 10.0 - u * 150.0) / 6.0).powi(2)).exp());
                    }
                }
                for (x1, y1, a) in &nodes {
                    if *a > 0.01 && (x - x1).hypot(y - y1) < 11.0 {
                        b = b.max(*a);
                    }
                }
                if m.peer.x > 0.01 {
                    if dx.hypot(y - ny) < 9.0 {
                        b = b.max(m.peer.x);
                    }
                    if dx.abs() < 1.0 && y > ny + 8.0 && y < cy - if m.mode == Mode::Ring { ro } else { 10.0 } {
                        let v = self.drops.iter().fold(0.28f64, |v, (py, _)| v.max((-((y - py) / 7.0).powi(2)).exp()));
                        b = b.max(v * m.peer.x);
                    }
                }
                if m.digits.x > 0.01 {
                    if let Some(at) = self.pin_cells.get(&(r * COLS + col)) {
                        b = b.max(m.digits.x * if m.reduced || pin_t > at + 0.25 { 1.0 } else { 0.15 + 0.5 * rnd() });
                    } else if !m.reduced && pin_t < 0.9 && (y - cy).abs() < 48.0 && dx.abs() < 140.0 && rnd() < 0.06 * (1.0 - pin_t / 0.9) {
                        b = b.max(0.5 * m.digits.x);
                    }
                }
                if m.ring.x > 0.01 {
                    let e = (d - ri + 5.0).min(ro - d + 5.0) / 5.0;
                    if e > 0.0 {
                        b = b.max(m.ring.x * e.min(1.0));
                    }
                }
                let mut rad = 1.1;
                if m.puff.x > 0.5 && d < m.puff.x {
                    b = 1.0;
                    rad = 1.1 + (STEP * 0.62 - 1.1) * clamp(m.fill.x);
                }
                if b > 0.02 {
                    disc(s, x, y, rad + 0.5 * b.min(1.0), &alpha(c.ink, 0.25 + 0.75 * b.min(1.0)));
                } else {
                    disc(s, x, y, rad * 0.85, &c.g2);
                }
            }
        }
    }
}

/// 5×7 digits, one row per byte.
const GLYPHS: [[u8; 7]; 10] = [
    [0b01110, 0b10001, 0b10011, 0b10101, 0b11001, 0b10001, 0b01110],
    [0b00100, 0b01100, 0b00100, 0b00100, 0b00100, 0b00100, 0b01110],
    [0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b01000, 0b11111],
    [0b11110, 0b00001, 0b00001, 0b01110, 0b00001, 0b00001, 0b11110],
    [0b00010, 0b00110, 0b01010, 0b10010, 0b11111, 0b00010, 0b00010],
    [0b11111, 0b10000, 0b11110, 0b00001, 0b00001, 0b10001, 0b01110],
    [0b00110, 0b01000, 0b10000, 0b11110, 0b10001, 0b10001, 0b01110],
    [0b11111, 0b00001, 0b00010, 0b00100, 0b01000, 0b01000, 0b01000],
    [0b01110, 0b10001, 0b10001, 0b01110, 0b10001, 0b10001, 0b01110],
    [0b01110, 0b10001, 0b10001, 0b01111, 0b00001, 0b00010, 0b01100],
];

pub fn text_layout(w: &impl IsA<gtk::Widget>, s: &str, px: f64, weight: pango::Weight) -> pango::Layout {
    let l = w.create_pango_layout(Some(s));
    let mut f = pango::FontDescription::new();
    f.set_family("Geist");
    f.set_weight(weight);
    f.set_absolute_size(px * pango::SCALE as f64);
    l.set_font_description(Some(&f));
    l
}

pub fn text(s: &gtk::Snapshot, l: &pango::Layout, x: f64, y: f64, c: &gdk::RGBA) {
    s.save();
    s.translate(&graphene::Point::new(x as f32, y as f32));
    s.append_layout(l, c);
    s.restore();
}

/// The Ink code. All four digits draw on together as outlines with a soft breathing wobble; then the solid
/// digits come into focus with a small springy bounce as the outlines fade. Every digit floats on its own
/// slow bob and sway throughout.
#[derive(Default)]
struct InkPin {
    digits: Vec<Digit>,
    built_for: Option<(String, f64, f64)>,
}

struct Digit {
    /// Each contour as points about 1.5 px apart with their normals, relative to the digit's centre.
    contours: Vec<Vec<[f64; 4]>>,
    solid: gsk::Path,
    advance: f64,
    centre: (f64, f64),
}

impl InkPin {
    fn build(&mut self, m: &Model, pin: &str) {
        const SIZE: f64 = 84.0;
        let k = SIZE / UNITS as f64;
        self.built_for = Some((pin.into(), m.cx, m.cy));
        self.digits = pin
            .bytes()
            .filter(u8::is_ascii_digit)
            .take(4)
            .enumerate()
            .map(|(i, ch)| {
                let (advance, data) = DIGITS[(ch - b'0') as usize];
                let advance = advance as f64;
                let contours = data
                    .split_inclusive('Z')
                    .filter_map(|one| gsk::Path::parse(one).ok())
                    .map(|path| {
                        let ms = gsk::PathMeasure::new(&path);
                        let len = ms.length();
                        let n = ((len as f64 * k / 1.5).ceil() as usize).max(12);
                        (0..=n)
                            .filter_map(|j| {
                                let at = ms.point(len * j as f32 / n as f32)?;
                                let (p, t) = (at.position(&path), at.tangent(&path, gsk::PathDirection::ToEnd));
                                // font units (y up) to pixels from the centre; the capitals' middle is y = 355
                                let (x, y) = ((p.x() as f64 - advance / 2.0) * k, (355.0 - p.y() as f64) * k);
                                Some([x, y, t.y() as f64, t.x() as f64])
                            })
                            .collect()
                    })
                    .collect();
                Digit { contours, solid: gsk::Path::parse(data).expect("digit outline"), advance, centre: (m.cx - 96.0 + i as f64 * 64.0, m.cy + 2.0) }
            })
            .collect();
    }

    fn draw(&mut self, s: &gtk::Snapshot, m: &Model, c: &Palette) {
        const FIRST: f64 = 120.0;
        const STAGGER: f64 = 45.0;
        const DRAW: f64 = 1050.0;
        const GAP: f64 = 60.0;
        const REVEAL: f64 = 420.0;
        const FOCUS: [f64; 4] = [6.0, 3.5, 1.6, 0.0];
        let Some(pin) = &m.pin else { return };
        if m.digits.x <= 0.02 {
            return;
        }
        if self.built_for.as_ref().is_none_or(|(p, x, y)| p != pin || *x != m.cx || *y != m.cy) {
            self.build(m, pin);
        }
        let a0 = clamp(m.digits.x);
        let t = m.t;
        let ms = if m.reduced { 1e9 } else { (t - m.pin_start) * 1000.0 };
        let u = clamp((ms - FIRST - 3.0 * STAGGER - DRAW - GAP) / REVEAL); // the reveal, 0..1
        for (i, d) in self.digits.iter().enumerate() {
            let (delay, phase) = (i as f64 * STAGGER, i as f64 * 1.7);
            s.save();
            let bob = if m.reduced { 0.0 } else { 1.6 * (t * 1.25 + phase).sin() };
            s.translate(&graphene::Point::new(d.centre.0 as f32, (d.centre.1 + bob) as f32));
            if !m.reduced {
                s.rotate((0.02 * (t * 0.8 + phase * 1.3).sin()).to_degrees() as f32);
            }
            // 1. the outline drawing on (all digits together, a beat apart), breathing as it goes
            if u < 1.0 {
                let x = clamp((ms - FIRST - delay) / DRAW);
                let p = if x < 0.5 { 4.0 * x * x * x } else { 1.0 - (-2.0 * x + 2.0).powi(3) / 2.0 };
                if p > 0.0 {
                    let calm = 1.0 - clamp(u * 1.6); // the wobble settles as the digit fills
                    let col = alpha(c.ink, a0 * (1.0 - clamp(u / 0.7)));
                    for pts in d.contours.iter().filter(|p| p.len() > 1) {
                        let last = ((p * (pts.len() - 1) as f64) as usize).max(1);
                        let path = polyline(
                            pts[..=last].iter().enumerate().map(|(j, [x, y, nx, ny])| {
                                let w = 0.8 * calm * (j as f64 / 6.0 + t * 5.0 + phase).sin();
                                (x + nx * w, y + ny * w)
                            }),
                            false,
                        );
                        s.append_stroke(&path, &round(1.8), &col);
                    }
                }
            }
            // 2. the solid digit comes into focus with a little bounce
            if u > 0.0 {
                let e = 1.0 - (1.0 - u).powi(3);
                let f = e * 3.0;
                let i0 = (f as usize).min(2);
                let blur = FOCUS[i0] + (FOCUS[i0 + 1] - FOCUS[i0]) * (f - i0 as f64);
                let tt = u * REVEAL / 1000.0;
                let bounce = if m.reduced { 1.0 } else { 1.0 + 0.06 * (-7.0 * tt).exp() * (16.0 * tt).cos() - 0.06 * (-40.0 * tt).exp() };
                s.push_opacity(a0 * e);
                if blur > 0.05 {
                    s.push_blur(blur * 0.8 * 2.0);
                }
                let k = 84.0 / UNITS as f64 * bounce;
                s.save();
                s.scale(k as f32, -k as f32);
                s.translate(&graphene::Point::new(-(d.advance / 2.0) as f32, -355.0));
                s.append_fill(&d.solid, gsk::FillRule::Winding, &c.ink);
                s.restore();
                if blur > 0.05 {
                    s.pop();
                }
                s.pop();
            }
            s.restore();
        }
    }
}
