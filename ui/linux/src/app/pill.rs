//! Home's Send button. Send picks files at once. Its chevron, or a drag to the right, offers Files and
//! Folder the ink way: a drop buds off the end of the pill, stretches, snaps free and swells into Folder.
//! × or a drag to the left runs it backwards. One value drives it all, 0 (one pill) to 1 (two), and a drag
//! moves that value directly. Port of `ui/windows/SendPill.cs`.
use std::cell::{Cell, OnceCell, RefCell};
use std::f64::consts::PI;
use std::rc::Rc;

use gtk::{gdk, glib, prelude::*};

use super::looks::{self, text, text_layout};
use super::paint::{Painter, alpha, capsule, polyline, round};
use super::style::palette;

const H: f64 = 37.0;

pub struct SendPill {
    pub root: gtk::Fixed,
    /// The part the keyboard lands on.
    pub main: gtk::Button,
    right: gtk::Button,
    close: gtk::Button,
    ink: OnceCell<Painter>,
    /// Send, Files, Folder.
    widths: Cell<[f64; 3]>,
    k: Cell<f64>,
    v: Cell<f64>,
    open: Cell<bool>,
    tick: RefCell<Option<gtk::TickCallbackId>>,
}

fn smooth(s: f64, from: f64, to: f64) -> f64 {
    let t = ((s - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: f64, b: f64, t: f64) -> f64 {
    a + (b - a) * t
}

impl SendPill {
    pub fn new(files: impl Fn() + 'static, folder: impl Fn() + 'static) -> Rc<Self> {
        let hit = |class: &[&str]| {
            let b = gtk::Button::builder().css_classes([&["d", "hit"], class].concat()).height_request(H as i32).build();
            b.set_cursor_from_name(Some("pointer"));
            b
        };
        let me = Rc::new(SendPill {
            root: gtk::Fixed::builder().height_request(H as i32).halign(gtk::Align::Start).build(),
            main: hit(&[]),
            right: hit(&[]),
            close: hit(&["x"]),
            ink: OnceCell::new(),
            widths: Cell::default(),
            k: Cell::new(0.0),
            v: Cell::new(0.0),
            open: Cell::new(false),
            tick: RefCell::default(),
        });
        me.close.set_child(Some(&Painter::icon(8, 8.0, 1.4, "M0,0 L8,8 M8,0 L0,8")));
        me.close.set_size_request(34, H as i32);
        let w = Rc::downgrade(&me);
        let ink = Painter::new(1, 1, move |p, s, _, _| {
            if let Some(me) = w.upgrade() {
                me.draw(p, s);
            }
        });
        let width = |t| text_layout(&ink, t, 13.0, pango::Weight::Medium).pixel_size().0 as f64;
        me.widths.set([width("Send"), width("Files"), width("Folder")]);
        me.root.put(&ink, 0.0, 0.0);
        let _ = me.ink.set(ink);
        for b in [&me.main, &me.right, &me.close] {
            me.root.put(b, 0.0, 0.0);
        }
        let w = Rc::downgrade(&me);
        me.main.connect_clicked(move |_| {
            w.upgrade().unwrap().go(false);
            files();
        });
        let w = Rc::downgrade(&me);
        me.right.connect_clicked(move |_| {
            let me = w.upgrade().unwrap();
            if me.open.get() {
                me.go(false);
                folder();
            } else {
                me.go(true);
            }
        });
        let w = Rc::downgrade(&me);
        me.close.connect_clicked(move |_| {
            let me = w.upgrade().unwrap();
            me.go(false);
            me.main.grab_focus(); // the × is about to go
        });

        // The buttons take the pointer for their clicks, so watch for the drag before they see it.
        let drag = gtk::GestureDrag::builder().propagation_phase(gtk::PropagationPhase::Capture).build();
        let held = Rc::new(Cell::new(None::<f64>)); // the value when the drag began
        let (w, h) = (Rc::downgrade(&me), held.clone());
        drag.connect_drag_update(move |g, dx, _| {
            let me = w.upgrade().unwrap();
            if h.get().is_none() {
                if dx.abs() < 6.0 {
                    return;
                }
                g.set_state(gtk::EventSequenceState::Claimed); // from here it isn't a click
                me.stop();
                h.set(Some(me.k.get()));
            }
            me.k.set((h.get().unwrap_or(0.0) + dx / 96.0).clamp(0.0, 1.0));
            me.v.set(0.0);
            me.place();
        });
        let w = Rc::downgrade(&me);
        drag.connect_drag_end(move |_, _, _| {
            let me = w.upgrade().unwrap();
            if held.take().is_some() {
                me.go(if me.open.get() { me.k.get() > 0.75 } else { me.k.get() > 0.25 });
            }
        });
        me.root.add_controller(drag);
        let w = Rc::downgrade(&me);
        me.root.connect_unmap(move |_| {
            if let Some(me) = w.upgrade() {
                me.stop();
                me.k.set(0.0);
                me.v.set(0.0);
                me.open.set(false);
                me.place();
            }
        });
        me.place();
        me
    }

    // ------------------------------------------------------------------ motion

    pub fn go(self: &Rc<Self>, open: bool) {
        self.open.set(open);
        if !self.root.settings().is_gtk_enable_animations() {
            self.stop();
            self.k.set(if open { 1.0 } else { 0.0 });
            self.v.set(0.0);
            return self.place();
        }
        self.place();
        if self.tick.borrow().is_some() {
            return;
        }
        let (w, last) = (Rc::downgrade(self), Cell::new(None::<i64>));
        let id = self.root.add_tick_callback(move |_, clock| {
            let Some(me) = w.upgrade() else { return glib::ControlFlow::Break };
            let now = clock.frame_time();
            let dt = ((now - last.replace(Some(now)).unwrap_or(now)) as f64 / 1e6).min(0.05);
            if me.step(dt) {
                return glib::ControlFlow::Continue;
            }
            me.tick.borrow_mut().take();
            glib::ControlFlow::Break
        });
        self.tick.replace(Some(id));
    }

    fn stop(&self) {
        if let Some(t) = self.tick.borrow_mut().take() {
            t.remove();
        }
    }

    /// The phone's springs: loose on the way out, nearly critical on the way back. False once settled.
    fn step(&self, dt: f64) -> bool {
        let open = self.open.get();
        let (target, w, z) = if open { (1.0, 2.0 * PI / 0.76, 0.66) } else { (0.0, 2.0 * PI / 0.62, 0.95) };
        let (mut k, mut v) = (self.k.get(), self.v.get());
        for _ in 0..4 {
            v += (-w * w * (k - target) - 2.0 * z * w * v) * dt / 4.0;
            k += v * dt / 4.0;
        }
        let settled = (k - target).abs() < 0.001 && v.abs() < 0.01 && dt > 0.0;
        if settled {
            (k, v) = (target, 0.0);
        }
        self.k.set(k);
        self.v.set(v);
        self.place();
        !settled
    }

    // ------------------------------------------------------------------ shape

    fn phase(&self, from: f64, to: f64) -> f64 {
        smooth(self.k.get().clamp(0.0, 1.0), from, to)
    }

    /// Where the pill ends, then the drop's centre, half width and half height.
    fn shape(&self) -> (f64, f64, f64, f64) {
        let [send, files, folder] = self.widths.get();
        let (whole, left, right) = (send + 64.0, files + 36.0, folder + 36.0);
        let swell = self.phase(0.5, 1.0);
        (
            mix(whole, left, self.phase(0.0, 0.55)),
            mix(mix(whole - 19.0, left + 33.0, self.phase(0.05, 0.62)), left + 8.0 + right / 2.0, swell),
            mix(12.0, right / 2.0, swell) + (self.k.get() - 1.0).max(0.0) * 26.0, // the overshoot, as a bulge
            mix(12.0, H / 2.0, swell),
        )
    }

    fn place(&self) {
        let (left_end, drop_x, half, _) = self.shape();
        let [send, files, _] = self.widths.get();
        let (whole, open) = (send + 64.0, self.open.get());
        let total = left_end.max(drop_x + half);
        let split = if open { files + 36.0 } else { whole - 34.0 };
        let right_x = if open { split + 8.0 } else { split };
        self.main.set_size_request(split as i32, H as i32);
        self.right.set_size_request((total - right_x).max(1.0) as i32, H as i32);
        self.root.move_(&self.right, right_x, 0.0);
        let x = self.phase(0.85, 1.0);
        self.close.set_opacity(x);
        self.close.set_visible(x > 0.0);
        self.root.move_(&self.close, total + 4.0, 0.0);
        let name = |b: &gtk::Button, n: &str| b.update_property(&[gtk::accessible::Property::Label(n)]);
        name(&self.main, "Send files");
        name(&self.right, if open { "Send a folder" } else { "Send files or a folder" });
        name(&self.close, "Back to Send");
        if let Some(i) = self.ink.get() {
            i.queue_draw();
        }
    }

    fn draw(&self, p: &Painter, s: &gtk::Snapshot) {
        let c = palette();
        let (left_end, drop_x, half, tall) = self.shape();
        let k = self.k.get().clamp(0.0, 1.0);
        let shapes = |col: &gdk::RGBA| {
            capsule(s, 0.0, 0.0, left_end, H, H / 2.0, col);
            if k > 0.0 {
                capsule(s, drop_x - half, H / 2.0 - tall, half * 2.0, tall * 2.0, tall, col);
            }
        };
        // Ink's recipe joins the drop to the pill. It fades to nothing at both ends, where the edges are
        // the plain shapes'; as the blur fades so does the contrast, or it would leave a jagged edge.
        let goo = (k.min(1.0 - k) * 7.0).clamp(0.0, 1.0);
        if goo < 0.02 {
            shapes(&c.ink);
        } else {
            looks::threshold(s, 1.0 + 11.0 * goo, false, &c.ink);
            s.push_blur(4.6 * goo * 2.0);
            shapes(&gdk::RGBA::WHITE);
            s.pop();
            s.pop();
        }
        let [send, _, folder] = self.widths.get();
        let label = |t: &str, x: f64, a: f64| {
            if a > 0.01 {
                let l = text_layout(p, t, 13.0, pango::Weight::Medium);
                text(s, &l, x, ((H - 1.0 - l.pixel_size().1 as f64) / 2.0).round(), &alpha(c.paper, a));
            }
        };
        let one = 1.0 - self.phase(0.0, 0.3);
        label("Send", 18.0, one);
        label("Files", 18.0, self.phase(0.35, 0.7));
        label("Folder", drop_x - folder / 2.0, self.phase(0.74, 1.0));
        if one > 0.01 {
            let x = send + 64.0 - 34.0;
            capsule(s, x, 11.0, 1.0, 15.0, 0.0, &alpha(c.paper, 0.25 * one));
            let (cx, y) = (x + 15.5, H / 2.0 - 1.5);
            s.append_stroke(&polyline([(cx - 4.0, y), (cx, y + 4.0), (cx + 4.0, y)], false), &round(1.5), &alpha(c.paper, one));
        }
    }
}
