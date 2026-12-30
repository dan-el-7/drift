//! One small widget that draws whatever its closure says: icons, rings, the stage itself.
use std::cell::{Cell, RefCell};

use gtk::subclass::prelude::*;
use gtk::{gdk, glib, graphene, gsk, prelude::*};

type Draw = Box<dyn Fn(&Painter, &gtk::Snapshot, f64, f64)>;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct Painter {
        pub size: Cell<(i32, i32)>,
        pub draw: RefCell<Option<Draw>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for Painter {
        const NAME: &'static str = "DriftPainter";
        type Type = super::Painter;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for Painter {}
    impl WidgetImpl for Painter {
        fn measure(&self, o: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let (w, h) = self.size.get();
            let n = if o == gtk::Orientation::Horizontal { w } else { h };
            (n, n, -1, -1)
        }
        fn snapshot(&self, s: &gtk::Snapshot) {
            let o = self.obj();
            if let Some(d) = &*self.draw.borrow() {
                d(&o, s, o.width() as f64, o.height() as f64);
            }
        }
    }

    /// A box of a fixed size around one child, so long text can never widen the window.
    #[derive(Default)]
    pub struct Sized {
        pub size: Cell<(i32, i32)>,
    }
    #[glib::object_subclass]
    impl ObjectSubclass for Sized {
        const NAME: &'static str = "DriftSized";
        type Type = super::Sized;
        type ParentType = gtk::Widget;
    }
    impl ObjectImpl for Sized {
        fn dispose(&self) {
            while let Some(c) = self.obj().first_child() {
                c.unparent();
            }
        }
    }
    impl WidgetImpl for Sized {
        fn measure(&self, o: gtk::Orientation, _: i32) -> (i32, i32, i32, i32) {
            let (w, h) = self.size.get();
            let n = if o == gtk::Orientation::Horizontal { w } else { h };
            (n, n, -1, -1)
        }
        fn size_allocate(&self, w: i32, h: i32, b: i32) {
            if let Some(c) = self.obj().first_child() {
                let _ = c.measure(gtk::Orientation::Horizontal, -1);
                c.allocate(w, h, b, None);
            }
        }
    }
}

glib::wrapper! {
    pub struct Painter(ObjectSubclass<imp::Painter>)
        @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}
glib::wrapper! {
    pub struct Sized(ObjectSubclass<imp::Sized>)
        @extends gtk::Widget, @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl Sized {
    pub fn new(w: i32, h: i32, child: &impl IsA<gtk::Widget>) -> Self {
        let o: Self = glib::Object::new();
        o.imp().size.set((w, h));
        o.set_valign(gtk::Align::Center);
        child.set_parent(&o);
        o
    }
}

impl Painter {
    pub fn new(w: i32, h: i32, draw: impl Fn(&Painter, &gtk::Snapshot, f64, f64) + 'static) -> Self {
        let o: Self = glib::Object::new();
        o.imp().size.set((w, h));
        o.imp().draw.replace(Some(Box::new(draw)));
        o.set_can_target(false);
        o.set_halign(gtk::Align::Center);
        o.set_valign(gtk::Align::Center);
        o
    }

    /// A line icon from path data, in the CSS text colour.
    pub fn icon(size: i32, view: f64, width: f64, data: &str) -> Self {
        let path = gsk::Path::parse(data).expect("icon path");
        Painter::new(size, size, move |me, s, w, _| {
            let k = w / view;
            s.save();
            s.scale(k as f32, k as f32);
            s.append_stroke(&path, &round(width), &me.color());
            s.restore();
        })
    }

    /// Redraw every frame while shown (pulses and the like).
    pub fn animated(self) -> Self {
        self.add_tick_callback(|w, _| {
            w.queue_draw();
            glib::ControlFlow::Continue
        });
        self
    }
}

pub fn round(width: f64) -> gsk::Stroke {
    let s = gsk::Stroke::new(width as f32);
    s.set_line_cap(gsk::LineCap::Round);
    s.set_line_join(gsk::LineJoin::Round);
    s
}

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> graphene::Rect {
    graphene::Rect::new(x as f32, y as f32, w as f32, h as f32)
}

pub fn alpha(c: gdk::RGBA, a: f64) -> gdk::RGBA {
    c.with_alpha((c.alpha() as f64 * a.clamp(0.0, 1.0)) as f32)
}

/// A filled rounded box (a circle when r is half its size): a plain GPU shape, no path needed.
pub fn capsule(s: &gtk::Snapshot, x: f64, y: f64, w: f64, h: f64, r: f64, c: &gdk::RGBA) {
    let b = rect(x, y, w, h);
    s.push_rounded_clip(&gsk::RoundedRect::from_rect(b, r as f32));
    s.append_color(c, &b);
    s.pop();
}

pub fn disc(s: &gtk::Snapshot, x: f64, y: f64, r: f64, c: &gdk::RGBA) {
    if r > 0.3 {
        capsule(s, x - r, y - r, 2.0 * r, 2.0 * r, r, c);
    }
}

pub fn circle(s: &gtk::Snapshot, x: f64, y: f64, r: f64, width: f64, c: &gdk::RGBA) {
    let b = gsk::PathBuilder::new();
    b.add_circle(&graphene::Point::new(x as f32, y as f32), r.max(0.01) as f32);
    s.append_stroke(&b.to_path(), &gsk::Stroke::new(width as f32), c);
}

pub fn polyline(points: impl IntoIterator<Item = (f64, f64)>, closed: bool) -> gsk::Path {
    let b = gsk::PathBuilder::new();
    for (i, (x, y)) in points.into_iter().enumerate() {
        if i == 0 { b.move_to(x as f32, y as f32) } else { b.line_to(x as f32, y as f32) }
    }
    if closed {
        b.close();
    }
    b.to_path()
}
