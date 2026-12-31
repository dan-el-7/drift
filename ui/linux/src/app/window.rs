//! The window: routes (home, devices, waiting, request, transfer, done, activity, settings), the dock of
//! running transfers, and the stage. Port of `ui/windows/MainWindow.xaml.cs`.
use std::cell::{Cell, RefCell};
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use adw::prelude::*;
use gtk::{gdk, gio, glib, graphene};
use serde_json::json;

use super::core::{Core, Event, TrustedDevice};
use super::history::{History, Past};
use super::looks::{Look, Looks, text, text_layout};
use super::paint::{Painter, Sized, alpha, circle, disc, polyline, round};
use super::pill::SendPill;
use super::settings::Settings;
use super::stage::{Mode, Model, clamp};
use super::style::palette;
use super::transfer::{End, State, Transfer, capital, is_web_link, mb, speed, time_left};
use super::{Args, follow_theme};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    Home,
    Devices,
    Waiting,
    Request,
    Transfer,
    Done,
    Activity,
    Settings,
}

type T = Rc<RefCell<Transfer>>;
type Act = Rc<dyn Fn(&Win)>;

/// Everything that changes. Borrow it briefly: never across a call to another method.
struct St {
    settings: Settings,
    everyone: bool,
    vis_left: f64,
    route: Route,
    focus: Option<T>,
    transfers: Vec<T>,
    next_key: u64,
    /// Sends cancelled before the core gave them an id.
    cancelled_early: u32,
    ignored: Vec<u64>,
    send_paths: Vec<PathBuf>,
    /// A link or some text to send instead of files (kind, body).
    send_text: Option<(String, String)>,
    trusted: Vec<TrustedDevice>,
    /// Whether this PC can join direct links: ready | missing | old | unsupported | off.
    direct: String,
    trusted_page: bool,
    history: History,
    /// The finished share Activity shows by itself, and where its list was scrolled to.
    past: Option<Arc<Past>>,
    list_at: f64,
    nodes: Vec<(String, gtk::Button)>,
    act_sig: String,
    dock_sig: String,
    sheet_sig: String,
    dock_live: Vec<(T, Painter, gtk::Label)>,
    status_live: Vec<(T, gtk::Label)>,
    notice_do: Option<Act>,
    /// The link under the peer's name: whose, now, before, since when.
    link: (u64, String, String, f64),
}

pub struct Inner {
    win: adw::ApplicationWindow,
    app: adw::Application,
    core: Core,
    dir: PathBuf,
    dev: Args,
    st: RefCell<St>,
    model: RefCell<Model>,
    looks: RefCell<Looks>,
    /// The time the last frame took, for what the looks move by themselves.
    dt: Cell<f64>,
    last: Cell<i64>,
    steady: Cell<f64>,
    /// Seconds spent looking for devices without finding one.
    looked: Cell<u32>,
    /// This PC's firewall hides phones, as far as the helper can tell.
    walled: Cell<bool>,
    /// The helper's setup is running, or asking for the password.
    setting_up: Cell<bool>,
    tick: Cell<f64>,
    flip: Cell<bool>,
    done_run: Cell<u32>,
    notice_run: Cell<u32>,
    notice_at: Cell<i64>,
    sheet_on: Cell<bool>,
    /// Goes up with every scroll asked for: only the newest one counts.
    scroll_run: Cell<u32>,
    quitting: Cell<bool>,

    stage: Painter,
    nodes: gtk::Fixed,
    back: gtk::Button,
    mark: gtk::Label,
    crumb: gtk::Label,
    meta: gtk::Label,
    icons: gtk::Box,
    sheet: gtk::ScrolledWindow,
    body: gtk::Box,
    footer: gtk::Box,
    headline: gtk::Label,
    subline: gtk::Label,
    numbers: gtk::Box,
    cells: [(gtk::Label, gtk::Label); 3],
    actions: gtk::Box,
    send: Rc<SendPill>,
    dock: gtk::Box,
    drag_ring: gtk::Box,
    notice: gtk::Box,
    notice_title: gtk::Label,
    notice_detail: gtk::Label,
    notice_action: gtk::Button,
}

#[derive(Clone)]
pub struct Win(Rc<Inner>);

impl Deref for Win {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

// ---------------------------------------------------------------------- small widget helpers

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    gtk::Label::builder().label(text).xalign(0.0).css_classes(classes.to_vec()).build()
}

fn cut(text: &str, classes: &[&str]) -> gtk::Label {
    let l = label(text, classes);
    l.set_ellipsize(pango::EllipsizeMode::End);
    l
}

fn wrapped(text: &str, classes: &[&str]) -> gtk::Label {
    let l = label(text, classes);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    l
}

fn row(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, spacing)
}

fn column(spacing: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, spacing)
}

fn button(classes: &[&str], child: &impl IsA<gtk::Widget>, name: &str) -> gtk::Button {
    let b = gtk::Button::builder().css_classes([&["d"], classes].concat()).child(child).name(name).build();
    b.update_property(&[gtk::accessible::Property::Label(name)]);
    b
}

fn clear(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

fn set_class(w: &impl IsA<gtk::Widget>, class: &str, on: bool) {
    if on { w.add_css_class(class) } else { w.remove_css_class(class) }
}

fn clock(s: f64) -> String {
    let s = s.max(0.0) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

fn once(ms: u64, f: impl FnOnce() + 'static) {
    glib::timeout_add_local_once(Duration::from_millis(ms), f);
}

/// The self-eating ring at 14 px.
fn mini_ring(t: &T) -> Painter {
    let t = t.clone();
    Painter::new(14, 14, move |_, s, _, _| {
        const K: f64 = 14.0 / 16.0;
        let (c, p) = (palette(), t.borrow().p());
        let ro = (6.5 + (2.4 - 6.5) * p.powf(1.6)) * K;
        let ri = 5.5 * (1.0 - p) * K;
        circle(s, 7.0, 7.0, 6.5 * K - 0.5, 1.0, &c.g2);
        let w = (ro - ri).max(1.0);
        circle(s, 7.0, 7.0, ro - w / 2.0, w, &c.ink);
    })
}

fn pulse(reduced: bool) -> Painter {
    let p = Painter::new(7, 7, move |me, s, _, _| {
        let t = me.frame_clock().map_or(0.0, |c| c.frame_time() as f64 / 1e6);
        let u = if reduced { 0.0 } else { 0.5 - 0.5 * (t / 1.2 * std::f64::consts::TAU).cos() };
        disc(s, 3.5, 3.5, 3.5 * (1.0 - 0.45 * u), &alpha(palette().ink, 1.0 - 0.5 * u));
    });
    if reduced { p } else { p.animated() }
}

fn done_icon() -> Painter {
    Painter::new(14, 14, |_, s, _, _| {
        let c = palette();
        disc(s, 7.0, 7.0, 7.0, &c.ink);
        s.append_stroke(&polyline([(4.4, 7.2), (6.1, 8.8), (9.6, 5.1)], false), &round(1.4), &c.paper);
    })
}

/// cubic-bezier(x1, y1, x2, y2) at t.
fn bezier(t: f64, [x1, y1, x2, y2]: [f64; 4]) -> f64 {
    let at = |a: f64, b: f64, u: f64| 3.0 * (1.0 - u) * (1.0 - u) * u * a + 3.0 * (1.0 - u) * u * u * b + u * u * u;
    let (mut lo, mut hi) = (0.0, 1.0);
    for _ in 0..24 {
        let u = (lo + hi) / 2.0;
        if at(x1, x2, u) < t { lo = u } else { hi = u }
    }
    at(y1, y2, lo)
}

const BACK: &str = "M10,3 L5,8 L10,13";
const PULSE: &str = "M2,8 L5,8 L7,3 L9,13 L11,8 L14,8";
const GEAR: &str = "M12.78,6.68 L14.54,6.88 L14.54,9.12 L12.78,9.32 L12.32,10.44 L13.42,11.83 L11.83,13.42 L10.44,12.32 L9.32,12.78 L9.12,14.54 L6.88,14.54 L6.68,12.78 L5.56,12.32 L4.17,13.42 L2.58,11.83 L3.68,10.44 L3.22,9.32 L1.46,9.12 L1.46,6.88 L3.22,6.68 L3.68,5.56 L2.58,4.17 L4.17,2.58 L5.56,3.68 L6.68,3.22 L6.88,1.46 L9.12,1.46 L9.32,3.22 L10.44,3.68 L11.83,2.58 L13.42,4.17 L12.32,5.56 Z M10.3,8 A2.3,2.3 0 1 1 5.7,8 A2.3,2.3 0 1 1 10.3,8 Z";

pub const MODES: [(&str, &str, &str); 3] =
    [("direct", "Direct", "Device to device"), ("dual", "Dual", "Direct and Wi-Fi at once"), ("wifi", "Wi-Fi only", "Through your router")];

/// Seconds of looking in vain before saying so (and asking the helper about the firewall).
const HINT_AFTER: u32 = 12;

/// Installs the helper (and Drift, if it isn't there): packaging/linux/install.sh.
const GET_HELPER: &str = "curl -fsSL https://driftshare.pages.dev/install.sh | sh";

const SLOW_LINK: &str = "Slow link:";

impl Win {
    pub fn new(app: &adw::Application, args: &Args) -> Win {
        // where settings, the device key and the log live (DRIFT_DATA_DIR: a separate copy for tests)
        let dir = std::env::var_os("DRIFT_DATA_DIR").map(PathBuf::from).unwrap_or_else(|| glib::user_data_dir().join(if args.has("--mock") { "drift-mock" } else { "drift" }));
        let history = History::load(&dir);
        let settings = Settings::load(&dir);
        let (core, events) = if args.has("--mock") {
            Core::mock(&settings.folder, args.after("--pin").first().cloned())
        } else {
            let config = json!({"device_name": settings.name, "download_dir": settings.folder, "data_dir": dir, "version": env!("CARGO_PKG_VERSION"),
                "mode": settings.mode, "compress": settings.compress});
            Core::native(&config).unwrap_or_else(|| {
                eprintln!("drift: the core couldn't start; see {}", dir.join("core.log").display());
                std::process::exit(1);
            })
        };

        let this: Rc<RefCell<Option<Win>>> = Rc::default();
        // widgets below call back into the window, which exists once this function is through
        let on = |f: fn(&Win)| {
            let this = this.clone();
            move || {
                let w = this.borrow().clone();
                if let Some(w) = w {
                    f(&w)
                }
            }
        };

        let stage = {
            let this = this.clone();
            Painter::new(380, 520, move |p, s, _, _| {
                if let Some(w) = &*this.borrow() {
                    w.draw_stage(p, s);
                }
            })
        };
        let nodes = gtk::Fixed::new();

        // title bar
        let glyph = |classes: &[&str], icon: Painter, name: &str, f: fn(&Win)| {
            let b = button(classes, &icon, name);
            b.set_valign(gtk::Align::Center);
            let f = on(f);
            b.connect_clicked(move |_| f());
            b
        };
        let back = glyph(&["glyph", "back"], Painter::icon(16, 16.0, 1.5, BACK), "Back", |w| w.back());
        back.set_margin_end(6);
        let mark = label("drift", &["mark"]);
        mark.set_margin_start(8);
        let crumb = label("", &["crumb"]);
        let meta = cut("", &["meta"]);
        meta.set_hexpand(true);
        meta.set_xalign(1.0);
        meta.set_margin_start(12);
        let icons = row(0);
        icons.append(&glyph(&["glyph"], Painter::icon(16, 16.0, 1.4, PULSE), "Activity", |w| w.go(Route::Activity, None)));
        icons.append(&glyph(&["glyph"], Painter::icon(16, 16.0, 1.3, GEAR), "Settings", |w| w.go(Route::Settings, None)));
        let bar = row(0);
        bar.set_margin_start(14);
        bar.set_margin_end(5);
        bar.set_height_request(48);
        let min = glyph(&["winglyph", "min"], Painter::icon(8, 8.0, 1.1, "M0.7,4 L7.3,4"), "Minimize", |w| w.win.minimize());
        min.set_margin_start(7);
        let close = glyph(&["winglyph"], Painter::icon(8, 8.0, 1.1, "M1.4,1.4 L6.6,6.6 M6.6,1.4 L1.4,6.6"), "Close", |w| w.win.close());
        for w in [back.upcast_ref::<gtk::Widget>(), mark.upcast_ref(), crumb.upcast_ref(), meta.upcast_ref(), icons.upcast_ref(), min.upcast_ref(), close.upcast_ref()] {
            bar.append(w);
        }
        let handle = gtk::WindowHandle::builder().child(&bar).valign(gtk::Align::Start).build();

        // Activity and Settings
        let body = column(0);
        body.set_margin_start(18);
        body.set_margin_end(18);
        body.set_margin_top(4);
        body.set_margin_bottom(8);
        let sheet = gtk::ScrolledWindow::builder()
            .child(&body).hscrollbar_policy(gtk::PolicyType::Never).margin_top(48).margin_bottom(36).visible(false).css_classes(["sheet"]).build();

        // the problem card
        let notice_title = wrapped("", &["title"]);
        let notice_detail = wrapped("", &["detail"]);
        let notice_action = button(&["link"], &label("", &[]), "");
        notice_action.set_halign(gtk::Align::Start);
        let words = column(1);
        words.set_hexpand(true);
        words.set_valign(gtk::Align::Center);
        words.append(&notice_title);
        words.append(&notice_detail);
        words.append(&notice_action);
        let icon = {
            let this = this.clone();
            Painter::new(22, 22, move |p, s, _, _| {
                if let Some(w) = &*this.borrow() {
                    w.draw_notice_icon(p, s);
                }
            })
            .animated()
        };
        let notice = row(11);
        notice.add_css_class("notice");
        notice.append(&icon);
        notice.append(&words);
        notice.append(&glyph(&["winglyph"], Painter::icon(8, 8.0, 1.1, "M1.4,1.4 L6.6,6.6 M6.6,1.4 L1.4,6.6"), "Dismiss", |w| w.hide_notice()));
        notice.set_valign(gtk::Align::Start);
        notice.set_margin_top(52);
        notice.set_margin_start(18);
        notice.set_margin_end(18);
        notice.set_visible(false);
        let f = on(|w| {
            let a = w.st.borrow_mut().notice_do.take();
            w.hide_notice();
            if let Some(a) = a {
                a(w);
            }
        });
        notice_action.connect_clicked(move |_| f());

        let dock = row(6);
        dock.set_valign(gtk::Align::End);
        dock.set_halign(gtk::Align::Start);
        dock.set_margin_start(18);

        // footer
        let headline = cut("", &["headline"]);
        let subline = cut("", &["subline"]);
        let numbers = row(0);
        numbers.set_homogeneous(true);
        numbers.set_margin_top(7);
        let cells = [("Done", gtk::Align::Start), ("Speed", gtk::Align::Center), ("Left", gtk::Align::End)].map(|(name, side)| {
            let (value, unit) = (label("", &["num"]), label("", &["small"]));
            let line = row(3);
            line.set_halign(side);
            value.set_valign(gtk::Align::Baseline);
            unit.set_valign(gtk::Align::Baseline);
            line.append(&value);
            line.append(&unit);
            let cell = column(0);
            cell.append(&line);
            let l = label(name, &["small"]);
            l.set_halign(side);
            cell.append(&l);
            numbers.append(&cell);
            (value, unit)
        });
        let actions = row(8);
        actions.set_margin_top(12);
        actions.set_height_request(37);
        let footer = column(3);
        footer.set_valign(gtk::Align::End);
        footer.set_margin_start(26);
        footer.set_margin_end(26);
        footer.set_margin_bottom(24);
        for w in [headline.upcast_ref::<gtk::Widget>(), subline.upcast_ref(), numbers.upcast_ref(), actions.upcast_ref()] {
            footer.append(w);
        }
        let send = SendPill::new(on(|w| w.pick_files(false)), on(|w| w.pick_folder_to_send()));
        actions.append(&send.root);

        let drag_ring = gtk::Box::builder().css_classes(["dragring"]).can_target(false).visible(false).build();

        let overlay = gtk::Overlay::builder().child(&stage).overflow(gtk::Overflow::Hidden).build();
        for w in [nodes.upcast_ref::<gtk::Widget>(), sheet.upcast_ref(), dock.upcast_ref(), footer.upcast_ref(), handle.upcast_ref(), notice.upcast_ref(), drag_ring.upcast_ref()] {
            overlay.add_overlay(w);
        }
        let win = adw::ApplicationWindow::builder()
            .application(app).title("Drift").resizable(false).css_classes(["drift"]).content(&Sized::new(380, 520, &overlay)).build();

        let look = look_of(&settings.look);
        let w = Win(Rc::new(Inner {
            app: app.clone(),
            core,
            dir,
            dev: args.clone(),
            st: RefCell::new(St {
                everyone: !settings.trusted_only,
                settings,
                vis_left: 600.0,
                route: Route::Home,
                focus: None,
                transfers: vec![],
                next_key: 1,
                cancelled_early: 0,
                ignored: vec![],
                send_paths: vec![],
                send_text: None,
                trusted: vec![],
                trusted_page: false,
                history,
                past: None,
                list_at: 0.0,
                nodes: vec![],
                act_sig: String::new(),
                dock_sig: String::new(),
                sheet_sig: String::new(),
                direct: String::new(),
                dock_live: vec![],
                status_live: vec![],
                notice_do: None,
                link: (0, String::new(), String::new(), 0.0),
            }),
            model: RefCell::default(),
            looks: RefCell::new(Looks::new(look)),
            dt: Cell::new(0.0),
            last: Cell::new(0),
            steady: Cell::new(0.0),
            looked: Cell::new(0),
            walled: Cell::new(false),
            setting_up: Cell::new(false),
            tick: Cell::new(0.0),
            flip: Cell::new(false),
            done_run: Cell::new(0),
            notice_run: Cell::new(0),
            notice_at: Cell::new(0),
            sheet_on: Cell::new(false),
            scroll_run: Cell::new(0),
            quitting: Cell::new(false),
            win,
            stage,
            nodes,
            back,
            mark,
            crumb,
            meta,
            icons,
            sheet,
            body,
            footer,
            headline,
            subline,
            numbers,
            cells,
            actions,
            send,
            dock,
            drag_ring,
            notice,
            notice_title,
            notice_detail,
            notice_action,
        }));
        this.replace(Some(w.clone()));
        w.connect(events);
        w.apply_visibility(); // the app opens visible for 10 minutes, unless set otherwise
        w.go(Route::Home, None);
        if args.has("--demo") {
            glib::spawn_future_local(w.clone().demo());
        }
        // dev: `--press SECONDS NAME ...` presses buttons by name (and see `press`)
        for one in args.after("--press").chunks_exact(2) {
            let (w, name) = (w.clone(), one[1].clone());
            once((one[0].parse().unwrap_or(0.0) * 1000.0) as u64, move || w.press(&name));
        }
        w
    }

    fn connect(&self, events: async_channel::Receiver<String>) {
        gio::NetworkMonitor::default(); // it has to ask around first: have the answer by the first transfer
        // someone may just have installed the Direct helper in a terminal
        self.core.send(json!({"c": "direct_check"}));
        let w = self.clone();
        self.win.connect_is_active_notify(move |win| if win.is_active() { w.core.send(json!({"c": "direct_check"})) });
        let w = self.clone();
        follow_theme(&self.dev, move || {
            // colours drawn by hand follow the CSS
            w.st.borrow_mut().dock_sig.clear();
            w.render_dock();
        });
        let w = self.clone();
        glib::spawn_future_local(async move {
            while let Ok(e) = events.recv().await {
                match serde_json::from_str::<Event>(&e) {
                    Ok(e) => w.on_core(e),
                    Err(err) => eprintln!("drift: unread event: {err}: {e}"),
                }
            }
        });

        let w = self.clone();
        self.stage.add_tick_callback(move |_, c| {
            w.on_frame(c.frame_time());
            glib::ControlFlow::Continue
        });
        let w = self.clone();
        glib::timeout_add_seconds_local(1, move || {
            w.every_second();
            glib::ControlFlow::Continue
        });

        // Escape goes back, Ctrl+V sends what's copied (a text box takes its own paste first)
        let keys = gtk::EventControllerKey::new();
        let w = self.clone();
        keys.connect_key_pressed(move |_, key, _, mods| {
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            match key {
                gdk::Key::Escape => w.back(),
                gdk::Key::v | gdk::Key::V if ctrl => w.paste(),
                gdk::Key::q | gdk::Key::Q if ctrl => w.quit(),
                gdk::Key::w | gdk::Key::W if ctrl => w.win.close(),
                // with the scripted core: a photo, an album, a link, a Drift device
                gdk::Key::_1 | gdk::Key::_2 | gdk::Key::_4 | gdk::Key::_5 if ctrl && w.core.as_mock().is_some() => {
                    let m = w.core.as_mock().unwrap();
                    match key {
                        gdk::Key::_1 => m.incoming(1),
                        gdk::Key::_2 => m.incoming(2),
                        gdk::Key::_4 => m.incoming(3),
                        _ => m.incoming_drift(),
                    }
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        self.win.add_controller(keys);

        let drop = gtk::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
        drop.set_types(&[gdk::FileList::static_type(), glib::Type::STRING]);
        let w = self.clone();
        drop.connect_enter(move |_, _, _| {
            w.drag_ring.set_visible(true);
            gdk::DragAction::COPY
        });
        let w = self.clone();
        drop.connect_leave(move |_| w.drag_ring.set_visible(false));
        let w = self.clone();
        drop.connect_drop(move |_, v, _, _| {
            w.drag_ring.set_visible(false);
            if let Ok(files) = v.get::<gdk::FileList>() {
                w.choose_device(files.files().iter().filter_map(|f| f.path()).collect(), true);
            } else if let Ok(t) = v.get::<String>() {
                w.choose_text(if is_web_link(&t) { "url" } else { "text" }, &t);
            }
            true
        });
        self.win.add_controller(drop);

        let w = self.clone();
        self.win.connect_close_request(move |win| {
            if !w.quitting.get() && w.st.borrow().settings.keep_running {
                win.set_visible(false);
                return glib::Propagation::Stop;
            }
            w.quit();
            glib::Propagation::Stop
        });

        // logging out or a plain `kill`: still end shares and put Bluetooth back as it was
        static ASKED: AtomicBool = AtomicBool::new(false);
        extern "C" fn asked(_: libc::c_int) {
            ASKED.store(true, Ordering::Relaxed);
        }
        for signal in [libc::SIGHUP, libc::SIGINT, libc::SIGTERM] {
            unsafe { libc::signal(signal, asked as extern "C" fn(libc::c_int) as libc::sighandler_t) };
        }
        let w = self.clone();
        glib::timeout_add_local(Duration::from_millis(250), move || {
            if ASKED.load(Ordering::Relaxed) {
                w.quit();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });

        // a notification's buttons
        let act = gio::SimpleAction::new("notice", Some(&<(String, u64)>::static_variant_type()));
        let w = self.clone();
        act.connect_activate(move |_, v| {
            if let Some((what, share)) = v.and_then(|v| v.get::<(String, u64)>()) {
                w.on_notification(&what, share);
            }
        });
        self.app.add_action(&act);
    }

    pub fn summon(&self) {
        self.win.present();
    }

    fn quit(&self) {
        if self.quitting.replace(true) {
            return;
        }
        self.win.set_visible(false); // at once: ending shares can take a moment
        let w = self.clone();
        once(1, move || {
            w.core.stop();
            // what was still going ends here, and the core no longer says so
            let going: Vec<T> = w.st.borrow().transfers.iter().filter(|t| t.borrow().active()).cloned().collect();
            for t in going.iter().rev() {
                t.borrow_mut().state = State::Cancelled;
                w.remember(t, Some("Drift was closed".into()));
            }
            w.st.borrow_mut().history.close();
            w.app.quit();
        });
    }

    fn reduced(&self) -> bool {
        self.dev.has("--reduced") || !self.win.settings().is_gtk_enable_animations()
    }

    fn now(&self) -> f64 {
        glib::monotonic_time() as f64 / 1e6
    }

    fn save(&self) {
        self.st.borrow().settings.save(&self.dir);
    }

    fn route(&self) -> Route {
        self.st.borrow().route
    }

    fn focus(&self) -> Option<T> {
        self.st.borrow().focus.clone()
    }

    fn is_focus(&self, t: &T) -> bool {
        self.st.borrow().focus.as_ref().is_some_and(|f| Rc::ptr_eq(f, t))
    }

    fn find(&self, share: u64) -> Option<T> {
        self.st.borrow().transfers.iter().find(|t| t.borrow().share == share).cloned()
    }

    fn add(&self, mut t: Transfer) -> T {
        let mut st = self.st.borrow_mut();
        t.key = st.next_key;
        st.next_key += 1;
        if t.medium.is_empty() {
            t.medium = "bluetooth".into();
        }
        let t = Rc::new(RefCell::new(t));
        st.transfers.insert(0, t.clone());
        t
    }

    // ================================================================== core events

    /// The oldest send still without an id.
    fn unnamed(&self) -> Option<T> {
        let is = |t: &&T| {
            let t = t.borrow();
            !t.incoming && t.share == 0 && t.state == State::Connecting
        };
        self.st.borrow().transfers.iter().rfind(is).cloned()
    }

    fn on_core(&self, e: Event) {
        let route = self.route();
        let known = self.find(e.share);
        match (e.t.as_str(), known) {
            ("warning", _) => {
                let title = e.text.unwrap_or_else(|| "Something needs a look".into());
                if !self.win.is_active() {
                    self.notify("warning", &title, e.detail.as_deref(), None, &[]);
                }
                let fix: Option<(&str, Act)> = (e.code.as_deref() == Some("bluetooth_silent")).then(|| ("Restart Bluetooth", Rc::new(|w: &Win| w.restart_bluetooth(None)) as Act));
                self.show_notice(&title, e.detail.as_deref(), 0, fix);
            }
            ("firewall", _) => {
                self.walled.set(e.blocked);
                if route == Route::Devices {
                    self.render_footer(false);
                }
            }
            ("direct", _) => {
                let state = e.state.unwrap_or_default();
                let changed = std::mem::replace(&mut self.st.borrow_mut().direct, state.clone()) != state;
                if changed && route == Route::Settings {
                    self.render_sheet();
                }
                if matches!(state.as_str(), "outdated" | "old") && self.st.borrow().settings.helper_told < e.newest {
                    self.st.borrow_mut().settings.helper_told = e.newest;
                    self.save();
                    let detail = if state == "old" { "Direct is off until then." } else { "Direct still works in the meantime." };
                    self.show_notice("Update the Direct helper", Some(detail), 0, Some(("Update", Rc::new(|w: &Win| w.set_up_helper("install", None)))));
                }
            }
            ("device_found", _) if route == Route::Devices => {
                if let Some(id) = e.id {
                    let details = self.st.borrow().settings.details;
                    let kind = e.kind.filter(|k| k != "unknown").unwrap_or_default() + if details && e.drift { " · drift" } else { "" };
                    self.add_device(&id, e.name.as_deref().unwrap_or(&id), &kind);
                }
            }
            ("device_lost", _) => {
                let id = e.id.unwrap_or_default();
                self.model.borrow_mut().remove_node(&id);
                let mut st = self.st.borrow_mut();
                if let Some(i) = st.nodes.iter().position(|n| n.0 == id) {
                    let (_, b) = st.nodes.remove(i);
                    drop(st);
                    self.nodes.remove(&b);
                }
            }
            ("incoming", _) => {
                let auto = e.auto;
                let t = self.add(Transfer {
                    share: e.share,
                    incoming: true,
                    peer: e.from.unwrap_or_else(|| "A phone".into()),
                    files: e.files.unwrap_or_default(),
                    pin: e.pin,
                    texts: e.texts,
                    text_kind: e.text_kind,
                    drift: e.drift,
                    trusted: e.trusted,
                    // a trusted Drift device: no prompt, straight to the transfer
                    state: if auto { State::Xfer } else { State::Request },
                    ..Default::default()
                });
                if matches!(route, Route::Home | Route::Done | Route::Activity) {
                    self.go(if auto { Route::Transfer } else { Route::Request }, Some(t.clone()));
                } else {
                    self.render_dock(); // it waits in the dock, pulsing
                }
                if !auto && !self.win.is_active() {
                    let t = t.borrow();
                    let body = format!("{}{}", t.title(), t.pin.as_ref().map(|p| format!(" · code {p}")).unwrap_or_default());
                    self.notify(&t.share.to_string(), &format!("{} wants to send", t.peer), Some(&body), Some(t.share), &[("Decline", "decline"), ("Accept", "accept")]);
                }
            }
            ("trusted", _) => {
                self.st.borrow_mut().trusted = e.devices.unwrap_or_default();
                if route == Route::Settings {
                    self.render_sheet();
                }
            }
            ("waiting", known) => {
                // Our send got through to the other device: it now shows the same code.
                let t = match known.or_else(|| self.unnamed()) {
                    Some(t) => t,
                    None if self.st.borrow().cancelled_early > 0 => {
                        // the send the user cancelled before it had an id: stop it now, show nothing
                        let mut st = self.st.borrow_mut();
                        st.cancelled_early -= 1;
                        st.ignored.push(e.share);
                        drop(st);
                        return self.core.send(json!({"c": "cancel", "share": e.share}));
                    }
                    None => self.add(Transfer { peer: "Phone".into(), ..Default::default() }),
                };
                {
                    let mut t = t.borrow_mut();
                    t.marks.clear(); // starting (again): nothing has arrived on this link yet
                    (t.share, t.pin, t.state, t.queued) = (e.share, e.pin, State::Waiting, e.queued);
                    if let Some(n) = e.name {
                        t.peer = n;
                    }
                    if let Some(f) = e.files.filter(|f| !f.is_empty()) {
                        t.files = f;
                    }
                }
                if self.is_focus(&t) && route == Route::Waiting { self.go(Route::Waiting, Some(t)) } else { self.render_dock() }
            }
            ("accepted", Some(t)) => {
                t.borrow_mut().state = State::Xfer;
                if self.is_focus(&t) && matches!(route, Route::Waiting | Route::Request) { self.go(Route::Transfer, Some(t)) } else { self.render_dock() }
            }
            ("mode", Some(t)) => t.borrow_mut().mode = e.mode,
            ("medium", Some(t)) => {
                if let Some(m) = e.medium.filter(|m| *m != t.borrow().medium) {
                    // judge the new link afresh, and take back what was said about the old one
                    let took_back = self.hide_slow_notice();
                    let mut t = t.borrow_mut();
                    t.slow_since = None;
                    t.warned_weak &= !took_back;
                    t.medium = m;
                }
                if e.setup_ms > 0 {
                    t.borrow_mut().setup_ms = e.setup_ms;
                }
            }
            ("progress", Some(t)) => {
                let mut t = t.borrow_mut();
                (t.done, t.total, t.bps) = (e.done, e.total, e.bps);
                if t.active() {
                    t.state = State::Xfer;
                }
            }
            ("text", Some(t)) => {
                let mut t = t.borrow_mut();
                t.text = e.text;
                t.text_kind = e.text_kind.or(t.text_kind.take());
            }
            ("file", Some(t)) => t.borrow_mut().mark(e.index, e.state.as_deref() == Some("saved")),
            ("saved", Some(t)) => {
                t.borrow_mut().mark(e.index, true);
                // a folder opens as a whole, not its last file
                let path = e.path.map(PathBuf::from);
                let base = self.st.borrow().settings.folder.clone();
                let whole = path.as_ref().filter(|_| t.borrow().folder().is_some()).and_then(|p| Some(base.join(p.strip_prefix(&base).ok()?.components().next()?)));
                t.borrow_mut().saved = whole.or(path);
            }
            ("done", known) => {
                let t = match known {
                    Some(t) => t,
                    None => {
                        let mut st = self.st.borrow_mut();
                        if let Some(i) = st.ignored.iter().position(|s| *s == e.share) {
                            st.ignored.remove(i);
                            return;
                        }
                        if st.cancelled_early > 0 {
                            st.cancelled_early -= 1; // the cancelled one, ended before it got far
                            return;
                        }
                        drop(st);
                        // our send that never reached the other device: it waits as "Connecting" with no id
                        let Some(t) = self.unnamed() else { return };
                        t.borrow_mut().share = e.share;
                        t
                    }
                };
                let (incoming, peer) = (t.borrow().incoming, t.borrow().peer.clone());
                match e.outcome.as_deref() {
                    Some("completed") => self.finish(&t, State::Done, None),
                    Some("declined") => self.finish(&t, State::Declined, (!incoming).then(|| format!("{peer} didn't accept"))),
                    Some("cancelled") => self.finish(&t, State::Cancelled, None),
                    Some("stalled") => self.finish(&t, State::Failed, Some("The link stopped. Try again: Drift will use another one".into())),
                    _ => self.finish(&t, State::Failed, Some(e.error.unwrap_or_else(|| "Something went wrong".into()))),
                }
            }
            _ => {}
        }
    }

    fn remember(&self, t: &T, why: Option<String>) {
        // "Try again: ..." is advice for right then
        let why = why.map(|w| w.split(". Try again").next().unwrap_or_default().to_string());
        let past = Past::of(&t.borrow(), why);
        self.st.borrow_mut().history.add(past);
    }

    fn finish(&self, t: &T, state: State, msg: Option<String>) {
        // the core may report the end of a share the user already ended here
        if !t.borrow().active() {
            return;
        }
        self.hide_slow_notice();
        {
            let mut t = t.borrow_mut();
            t.state = state;
            t.ended = self.now();
        }
        self.remember(t, msg.clone());
        let v = t.borrow().clone();
        self.app.withdraw_notification(&v.share.to_string());
        if !self.win.is_active() {
            let id = v.share.to_string();
            match (&msg, &v.text) {
                (Some(m), _) => self.notify(&id, m, None, None, &[]),
                (None, Some(body)) if state == State::Done && v.incoming && v.text_only() => {
                    let acts: &[(&str, &str)] = if v.is_link() { &[("Copy", "copy"), ("Open", "openlink")] } else { &[("Copy", "copy")] };
                    self.notify(&id, &format!("{} from {}", v.title(), v.peer), Some(body), Some(v.share), acts)
                }
                (None, _) if state == State::Done && v.incoming => {
                    self.notify(&id, &format!("Saved {}", v.title()), Some(&format!("From {}", v.peer)), Some(v.share), &[("Show in folder", "folder"), ("Open", "openfile")])
                }
                _ => {}
            }
        }
        let retry = self.retry(&v, state);
        if self.is_focus(t) && matches!(self.route(), Route::Transfer | Route::Waiting | Route::Request) {
            if state == State::Done {
                return self.go(Route::Done, Some(t.clone()));
            }
            self.go(Route::Home, None);
        } else {
            self.render_dock();
        }
        self.toast(msg.as_deref(), retry);
    }

    // ================================================================== routes

    fn back(&self) {
        match self.route() {
            Route::Home => {}
            Route::Activity if self.st.borrow().past.is_some() => {
                self.st.borrow_mut().past = None;
                self.render_sheet();
                let at = self.st.borrow().list_at;
                self.scroll_to(at);
            }
            Route::Settings if self.st.borrow().trusted_page => {
                self.st.borrow_mut().trusted_page = false;
                self.render_sheet();
            }
            r => {
                if r == Route::Devices {
                    self.scan(false);
                }
                self.go(Route::Home, None);
            }
        }
    }

    fn go(&self, route: Route, focus: Option<T>) {
        {
            let mut st = self.st.borrow_mut();
            st.route = route;
            st.trusted_page = false;
            st.past = None;
            if focus.is_some() {
                st.focus = focus;
            }
        }
        let t = self.focus().map(|t| t.borrow().clone()).unwrap_or_default();
        let home = route == Route::Home;
        self.back.set_visible(!home);
        self.mark.set_visible(home);
        self.icons.set_visible(home);
        self.crumb.set_visible(!home);
        self.meta.set_margin_end(if home { 6 } else { 0 });
        self.crumb.set_label(match route {
            Route::Devices | Route::Waiting => "Send",
            Route::Request => "Receive",
            Route::Transfer if t.incoming => "Receiving",
            Route::Transfer => "Sending",
            Route::Activity => "Activity",
            Route::Settings => "Settings",
            _ => "",
        });

        let sheet = matches!(route, Route::Activity | Route::Settings);
        let connecting = route == Route::Waiting && t.pin.is_none(); // no code yet
        {
            let mut m = self.model.borrow_mut();
            match route {
                Route::Home | Route::Activity | Route::Settings => m.pose(Mode::Idle, None, None, 0.0, sheet),
                Route::Devices => m.pose(Mode::Devices, None, None, 0.0, false),
                Route::Waiting if connecting => m.pose(Mode::Devices, None, None, 0.0, false),
                Route::Waiting | Route::Request => m.pose(Mode::Pin, t.pin.as_deref(), Some(&t.peer), 0.0, false),
                Route::Transfer => m.pose(Mode::Ring, None, Some(&t.peer), t.p(), false),
                Route::Done => m.pose(Mode::Done, None, None, 0.0, false),
            }
        }
        if route != Route::Devices && !connecting {
            self.clear_nodes();
        }

        self.win.remove_css_class("over");
        let run = self.done_run.get() + 1;
        self.done_run.set(run);
        if route == Route::Done {
            let still = move |w: &Win| w.done_run.get() == run && w.route() == Route::Done;
            let w = self.clone();
            once(if self.reduced() { 1 } else { 150 }, move || if still(&w) { w.win.add_css_class("over") });
            let w = self.clone();
            once(6000, move || if still(&w) { w.go(Route::Home, None) });
        }

        self.show_sheet(sheet);
        self.headline.set_visible(!sheet);
        self.actions.set_visible(!sheet);
        if let Some(footer) = self.actions.parent() {
            footer.set_margin_bottom(if sheet { 11 } else { 24 }); // just the version line there: down to the edge
        }
        if sheet {
            self.st.borrow_mut().sheet_sig.clear();
            self.render_sheet();
        }
        self.render_footer(true);
        self.render_dock();
    }

    /// Fades in and rises; drops back out. Moving between Activity and Settings doesn't animate again.
    fn show_sheet(&self, on: bool) {
        if self.sheet_on.replace(on) == on {
            return;
        }
        self.sheet.set_can_target(on);
        if on {
            self.sheet.vadjustment().set_value(0.0);
            self.sheet.set_visible(true);
            self.sheet.set_css_classes(&["sheet", "in"]);
        } else {
            self.sheet.set_css_classes(&["sheet", "out"]);
            let w = self.clone();
            once(if self.reduced() { 1 } else { 200 }, move || if !w.sheet_on.get() { w.sheet.set_visible(false) });
        }
    }

    // ================================================================== footer

    fn pill(&self, text: &str, classes: &[&str], f: impl Fn(&Win) + 'static) -> gtk::Button {
        let b = button(&[&["dpill"], classes].concat(), &label(text, &[]), text);
        b.set_halign(gtk::Align::Start);
        b.set_valign(gtk::Align::Start);
        let w = self.clone();
        b.connect_clicked(move |_| f(&w));
        b
    }

    fn render_footer(&self, fresh: bool) {
        let (route, focus) = (self.route(), self.focus());
        let t = focus.as_ref().map(|t| t.borrow().clone()).unwrap_or_default();
        let (s, everyone, vis_left) = {
            let st = self.st.borrow();
            (st.settings.clone(), st.everyone, st.vis_left)
        };
        type Pill = (&'static str, &'static [&'static str], Act);
        let act = |f: fn(&Win)| -> Act { Rc::new(f) };
        let with = |f: fn(&Win, &T)| -> Act {
            let t = focus.clone();
            Rc::new(move |w: &Win| if let Some(t) = &t { f(w, t) })
        };
        let mut acts: Vec<Pill> = vec![];
        let (h, p): (String, String) = match route {
            Route::Home => {
                if !everyone && !s.trusted_only {
                    acts.push(("Be visible", &[], act(|w| w.set_everyone(true))));
                }
                if everyone {
                    let who = if s.always_visible { "Everyone nearby can see you".into() } else { format!("Everyone can see you for {}", clock(vis_left)) };
                    (format!("Visible as {}", s.name), format!("{who} · drop or paste to send"))
                } else if s.trusted_only {
                    ("Visible to trusted devices".into(), "Others can't see this PC · drop or paste to send".into())
                } else {
                    ("Hidden".into(), "Only you can send from here · drop or paste to send".into())
                }
            }
            Route::Devices => {
                let st = self.st.borrow();
                let h = match (&st.send_text, &st.send_paths[..]) {
                    (Some((k, _)), _) => if k == "url" { "Send a link" } else { "Send some text" }.into(),
                    (_, [one]) => format!("Send {}", file_name(one)),
                    (_, many) => format!("Send {} {}", many.len(), if many.iter().any(|p| p.is_dir()) { "items" } else { "files" }),
                };
                acts.push(("Cancel", &[], act(|w| w.back())));
                if st.send_text.is_none() {
                    acts.push(("Add files", &[], act(|w| w.pick_files(true))));
                }
                if st.nodes.is_empty() && self.looked.get() >= HINT_AFTER && self.walled.get() {
                    acts.push(("Let them in", &["solid"], act(|w| w.set_up_helper("open", None))));
                }
                (h, if st.nodes.is_empty() { if self.looked.get() < HINT_AFTER { "Looking for nearby devices…" } else if self.walled.get() { "Your firewall blocks phones" } else { "Nothing yet. Is the other device visible?" } } else { "Choose a device" }.into())
            }
            Route::Waiting => {
                acts.push(("Hide", &[], act(|w| w.back())));
                acts.push(("Cancel send", &[], with(|w, t| {
                    let share = t.borrow().share;
                    if share != 0 {
                        w.core.send(json!({"c": "cancel", "share": share}));
                    } else {
                        w.st.borrow_mut().cancelled_early += 1; // the core hasn't named it yet: cancel it when it does
                    }
                    w.finish(t, State::Cancelled, None);
                })));
                if t.queued {
                    (format!("Next to {}", t.peer), "Starts once your other send to it is on its way".into())
                } else if t.pin.is_none() {
                    (format!("Connecting to {}…", t.peer), "Hold on, this takes a moment".into())
                } else {
                    (format!("Waiting for {}", t.peer), "Check the code matches, then accept there".into())
                }
            }
            Route::Request => {
                acts.push(("Decline", &[], with(|w, t| w.decline(t))));
                // a Drift device: accept and trust it, so next time there's no prompt
                if t.drift && !t.trusted {
                    acts.push(("Always accept", &[], with(|w, t| {
                        w.core.send(json!({"c": "trust", "share": t.borrow().share}));
                        t.borrow_mut().trusted = true;
                        w.accept(t);
                    })));
                }
                acts.push(("Accept", &["solid"], with(|w, t| w.accept(t))));
                (format!("{} wants to send", t.peer), if t.text_only() { t.title() } else { format!("{} · {}", t.title(), mb(t.size())) })
            }
            Route::Transfer => {
                acts.push(("Hide", &[], act(|w| w.back())));
                acts.push(("Cancel", &[], with(|w, t| w.core.send(json!({"c": "cancel", "share": t.borrow().share})))));
                (t.title(), xfer_line(&t, s.details))
            }
            Route::Done if t.incoming && t.text_only() => {
                // a link or some text: show it, open it (http/https only), copy it
                let link = t.is_link();
                if link {
                    acts.push(("Open", &["over", "solid"], with(|w, t| w.open_link(t))));
                }
                acts.push(("Copy", if link { &["over"] } else { &["over", "solid"] }, with(|w, t| {
                    w.copy_text(t);
                    w.go(Route::Home, None);
                })));
                let h = match t.text_kind.as_deref() {
                    Some("url") => "Link received",
                    Some("phone") => "Number received",
                    Some("address") => "Address received",
                    _ => "Text received",
                };
                (h.into(), t.text.as_deref().unwrap_or_default().split_whitespace().collect::<Vec<_>>().join(" "))
            }
            Route::Done => {
                if t.incoming {
                    acts.push(("Open", &["over", "solid"], with(|w, t| w.open_file(t))));
                    acts.push(("Show in folder", &["over"], with(|w, t| w.show_in_folder(t))));
                } else {
                    acts.push(("Done", &["over", "solid"], act(|w| w.go(Route::Home, None))));
                }
                let stayed = match t.online {
                    Some(true) if s.details => " · PC stayed online",
                    Some(false) if s.details => " · PC went offline",
                    _ => "",
                };
                (if t.incoming { format!("Saved to {}", file_name(&s.folder)) } else { format!("Sent to {}", t.peer) }, t.title() + stayed)
            }
            Route::Activity => {
                let st = self.st.borrow();
                let running = st.transfers.iter().filter(|t| t.borrow().active()).count();
                let finished = st.history.shares.len();
                (String::new(), if running + finished == 0 { "Nothing yet".into() } else { format!("{running} running · {finished} finished") })
            }
            Route::Settings => (String::new(), format!("Drift {} · works with Quick Share", env!("CARGO_PKG_VERSION"))),
        };
        self.headline.set_label(&h);
        self.subline.set_label(&p);
        let numbers = route == Route::Transfer && t.state == State::Xfer;
        self.numbers.set_visible(numbers);
        if numbers {
            self.show_numbers(&t);
        }
        self.dock.set_margin_bottom(if numbers { 186 } else { 128 }); // clear of the headline

        // Rebuild the buttons only when they change (never under the pointer on a timer tick).
        let sig = format!("{route:?}|{}", acts.iter().map(|a| a.0).collect::<Vec<_>>().join("|"));
        if fresh || sig != self.st.borrow().act_sig {
            self.st.borrow_mut().act_sig = sig;
            // Only show a focus ring on the new buttons if the keyboard was in use.
            let ring = self.win.gets_focus_visible();
            while let Some(c) = self.actions.last_child().filter(|c| c != self.send.root.upcast_ref::<gtk::Widget>()) {
                self.actions.remove(&c);
            }
            self.send.root.set_visible(route == Route::Home);
            for (text, classes, f) in acts {
                self.actions.append(&self.pill(text, classes, move |w| f(w)));
            }
            let first = if route == Route::Home { Some(self.send.main.clone().upcast()) } else { self.send.root.next_sibling() };
            if let Some(b) = first {
                b.grab_focus();
                self.win.set_focus_visible(ring);
            }
        }
        if fresh {
            let flip = !self.flip.replace(!self.flip.get());
            set_class(&self.footer, "rise-a", flip);
            set_class(&self.footer, "rise-b", !flip);
        }
    }

    fn show_numbers(&self, t: &Transfer) {
        let done = (format!("{}", (t.p() * 100.0).floor()), "%");
        for ((value, unit), (v, u)) in self.cells.iter().zip([done, speed(t.steady.bps), time_left(t.steady.left)]) {
            value.set_label(&v);
            unit.set_label(u);
            unit.set_visible(!u.is_empty());
        }
    }

    fn accept(&self, t: &T) {
        let share = t.borrow().share;
        self.core.send(json!({"c": "respond", "share": share, "accept": true}));
        self.app.withdraw_notification(&share.to_string());
        t.borrow_mut().state = State::Xfer;
        self.go(Route::Transfer, Some(t.clone()));
    }

    fn decline(&self, t: &T) {
        self.core.send(json!({"c": "respond", "share": t.borrow().share, "accept": false}));
        self.finish(t, State::Declined, None);
    }

    // ================================================================== the desktop

    /// Bluetooth can stop taking connections while phones still see us; off and on clears it. Drift's
    /// own service comes back by itself.
    fn restart_bluetooth(&self, button: Option<gtk::Button>) {
        let say = |b: &gtk::Button, text: &str| if let Some(l) = b.child().and_downcast::<gtk::Label>() { l.set_label(text) };
        match &button {
            Some(b) => {
                b.set_sensitive(false);
                say(b, "Restarting…");
            }
            None => self.show_notice("Restarting Bluetooth", Some("This takes a few seconds."), 0, None),
        }
        let w = self.clone();
        glib::spawn_future_local(async move {
            match super::desktop::restart_bluetooth().await {
                Ok(true) if button.is_none() => w.show_notice("Bluetooth is back", None, 4000, None),
                Ok(true) => {}
                Ok(false) => w.show_notice("Bluetooth is off", Some("Turn it on in your system's settings."), 6000, None),
                Err(_) => w.show_notice("Couldn't restart Bluetooth", Some("Turn it off and on in your system's settings instead."), 6000, None),
            }
            if let Some(b) = button {
                say(&b, "Restart Bluetooth");
                b.set_sensitive(true);
            }
        });
    }

    fn open_at_sign_in(&self, on: bool) {
        let w = self.clone();
        glib::spawn_future_local(async move {
            let r = super::desktop::open_at_sign_in(on).await;
            w.st.borrow_mut().settings.open_at_sign_in = on && r.is_ok();
            w.save();
            if r.is_err() {
                w.show_notice("Couldn't change that", Some("Your desktop didn't allow it."), 6000, None);
                w.render_sheet();
            }
        });
    }

    // ================================================================== opening things

    fn open_link(&self, t: &T) {
        let t = t.borrow();
        if t.is_link() {
            self.launch(gtk::UriLauncher::new(t.text.as_deref().unwrap_or_default().trim()).launch_future(Some(&self.win)));
        }
    }

    fn launch(&self, f: impl Future<Output = Result<(), glib::Error>> + 'static) {
        let w = self.clone();
        glib::spawn_future_local(async move {
            if let Err(e) = f.await
                && !e.matches(gtk::DialogError::Dismissed)
            {
                w.show_notice("Couldn't open it", Some("No app is set up for this kind of file."), 5000, None);
            }
        });
    }

    fn saved_path(&self, t: &T) -> PathBuf {
        t.borrow().saved.clone().unwrap_or_else(|| self.st.borrow().settings.folder.clone())
    }

    fn open_file(&self, t: &T) {
        self.open_path(&self.saved_path(t));
    }

    fn open_path(&self, p: &Path) {
        let l = gtk::FileLauncher::new(Some(&gio::File::for_path(p)));
        self.launch(l.launch_future(Some(&self.win)));
    }

    fn show_in_folder(&self, t: &T) {
        self.show_path(&self.saved_path(t));
    }

    fn show_path(&self, p: &Path) {
        let l = gtk::FileLauncher::new(Some(&gio::File::for_path(p)));
        self.launch(l.open_containing_folder_future(Some(&self.win)));
    }

    fn copy_text(&self, t: &T) {
        self.win.clipboard().set_text(t.borrow().text.as_deref().unwrap_or_default());
    }

    // ================================================================== notifications

    fn notify(&self, id: &str, title: &str, body: Option<&str>, share: Option<u64>, buttons: &[(&str, &str)]) {
        let n = gio::Notification::new(title);
        if body.is_some() {
            n.set_body(body);
        }
        let target = |what: &str| (what.to_string(), share.unwrap_or(0)).to_variant();
        n.set_default_action_and_target_value("app.notice", Some(&target("show")));
        for (text, what) in buttons {
            n.add_button_with_target_value(text, "app.notice", Some(&target(what)));
        }
        self.app.send_notification(Some(id), &n);
    }

    fn on_notification(&self, what: &str, share: u64) {
        let t = self.find(share);
        let state = t.as_ref().map(|t| t.borrow().state);
        match (what, t) {
            ("accept", Some(t)) if state == Some(State::Request) => {
                if self.is_focus(&t) && self.route() == Route::Request {
                    return self.accept(&t);
                }
                self.core.send(json!({"c": "respond", "share": share, "accept": true}));
                t.borrow_mut().state = State::Xfer;
                self.render_dock();
            }
            ("decline", Some(t)) if state == Some(State::Request) => self.decline(&t),
            ("openlink", Some(t)) => self.open_link(&t),
            ("copy", Some(t)) => self.copy_text(&t),
            ("openfile", Some(t)) => self.open_file(&t),
            ("folder", Some(t)) => self.show_in_folder(&t),
            // the notification itself: bring Drift up on that share
            (_, t) => {
                self.summon();
                match state {
                    Some(State::Request) => self.go(Route::Request, t),
                    Some(State::Xfer) => self.go(Route::Transfer, t),
                    _ => {}
                }
            }
        }
    }

    // ================================================================== notice card

    /// A lasting problem: one card under the bar until dismissed (or `auto_hide` ms, 0 = stay).
    fn show_notice(&self, title: &str, detail: Option<&str>, auto_hide: u64, action: Option<(&str, Act)>) {
        self.notice_title.set_label(title);
        self.notice_detail.set_label(detail.unwrap_or_default());
        self.notice_detail.set_visible(detail.is_some_and(|d| !d.is_empty()));
        self.notice_action.set_visible(action.is_some());
        if let Some((l, _)) = &action {
            self.notice_action.child().and_downcast::<gtk::Label>().unwrap().set_label(l);
            self.notice_action.update_property(&[gtk::accessible::Property::Label(l)]);
        }
        self.st.borrow_mut().notice_do = action.map(|a| a.1);
        let run = self.notice_run.get() + 1;
        self.notice_run.set(run);
        self.notice_at.set(glib::monotonic_time());
        self.notice.set_css_classes(&["notice", if run % 2 == 0 { "a" } else { "b" }]);
        self.notice.set_visible(true);
        self.notice.set_can_target(true);
        if auto_hide > 0 {
            let w = self.clone();
            once(auto_hide, move || if w.notice_run.get() == run { w.hide_notice() });
        }
    }

    fn hide_notice(&self) {
        if !self.notice.is_visible() {
            return;
        }
        let run = self.notice_run.get() + 1;
        self.notice_run.set(run);
        self.notice.set_can_target(false);
        self.notice.set_css_classes(&["notice", "out"]);
        let w = self.clone();
        once(if self.reduced() { 1 } else { 200 }, move || if w.notice_run.get() == run { w.notice.set_visible(false) });
    }

    fn hide_slow_notice(&self) -> bool {
        let ours = self.notice.is_visible() && self.notice_title.label().starts_with(SLOW_LINK);
        if ours {
            self.hide_notice();
        }
        ours
    }

    /// The "i" draws itself: ring, then stem, then the dot drops in and breathes.
    fn draw_notice_icon(&self, _: &Painter, s: &gtk::Snapshot) {
        let ms = if self.reduced() { 1180.0 } else { (glib::monotonic_time() - self.notice_at.get()) as f64 / 1000.0 };
        let ink = palette().ink;
        let ease = |from: f64, len: f64| 1.0 - (1.0 - clamp((ms - from) / len)).powi(3);
        let ring = ease(60.0, 620.0);
        if ring > 0.0 {
            let n = (ring * 60.0).ceil().max(1.0);
            let at = |i: f64| {
                let a = (i / n * ring - 0.25) * std::f64::consts::TAU;
                (11.0 + a.cos() * 9.25, 11.0 + a.sin() * 9.25)
            };
            s.append_stroke(&polyline((0..=n as usize).map(|i| at(i as f64)), false), &round(1.5), &ink);
        }
        let stem = ease(420.0, 300.0);
        if stem > 0.0 {
            s.append_stroke(&polyline([(11.0, 10.0), (11.0, 10.0 + 5.5 * stem)], false), &round(1.7), &ink);
        }
        let drop = clamp((ms - 560.0) / 560.0);
        if drop > 0.0 {
            let k = bezier(drop, [0.3, 1.6, 0.5, 1.0]);
            let breath = if ms < 1200.0 || self.reduced() { 1.0 } else { 1.0 + 0.35 * (0.5 - 0.5 * ((ms - 1200.0) / 2400.0 * std::f64::consts::TAU).cos()) };
            disc(s, 11.0, 6.6 - 6.0 * (1.0 - k), 1.25 * k * breath, &ink);
        }
    }

    /// A send that failed: "Try again" opens the device picker with the same files (or text).
    fn retry(&self, t: &Transfer, state: State) -> Option<(&'static str, Act)> {
        if state != State::Failed || t.incoming {
            return None;
        }
        if !t.sent.is_empty() {
            let still: Vec<_> = t.sent.iter().filter(|p| p.exists()).cloned().collect();
            return (!still.is_empty()).then(|| ("Try again", Rc::new(move |w: &Win| w.choose_device(still.clone(), false)) as Act));
        }
        let (k, b) = (t.text_kind.clone()?, t.text.clone()?);
        Some(("Try again", Rc::new(move |w: &Win| w.choose_text(&k, &b))))
    }

    /// One-off failures use the notice card too, and leave on their own (unless there's something to do).
    /// "Title. Detail" or "Title: detail" splits into the card's two lines.
    fn toast(&self, msg: Option<&str>, action: Option<(&str, Act)>) {
        let Some(msg) = msg.filter(|m| !m.is_empty()) else { return };
        let (title, detail) = match msg.find(['.', ':']).filter(|i| *i > 0 && i + 1 < msg.len()) {
            Some(i) => (&msg[..i], Some(capital(msg[i + 1..].trim().trim_end_matches('.'))).filter(|d| !d.is_empty()).map(|d| d + ".")),
            None => (msg.trim_end_matches('.'), None),
        };
        self.show_notice(title.trim(), detail.as_deref(), if action.is_none() { 5000 } else { 0 }, action);
    }

    /// Once a second: the visibility countdown, whether this PC stays online, and links that need a word.
    fn every_second(&self) {
        let empty = self.route() == Route::Devices && self.st.borrow().nodes.is_empty();
        self.looked.set(if empty { self.looked.get() + 1 } else { 0 });
        if self.looked.get() == HINT_AFTER {
            self.core.send(json!({"c": "firewall_check"}));
            self.render_footer(false);
        }
        let expired = {
            let mut st = self.st.borrow_mut();
            let counting = st.everyone && !st.settings.always_visible;
            st.vis_left -= if counting { 1.0 } else { 0.0 };
            counting && st.vis_left <= 0.0
        };
        if expired {
            self.set_everyone(false);
        }
        let (all, my_mode) = {
            let st = self.st.borrow();
            (st.transfers.clone(), st.settings.mode.clone())
        };
        let now = self.now();
        for t in all.iter().filter(|t| t.borrow().state == State::Xfer) {
            let mut v = t.borrow_mut();
            if v.direct() {
                let on = gio::NetworkMonitor::default().connectivity() == gio::NetworkConnectivity::Full;
                v.saw_online(on);
            }
            // still on Bluetooth, and big enough to matter: say why, once
            if !v.warned_slow && v.size() >= 4_000_000 && v.medium == "bluetooth" {
                let moving = now - *v.moving_since.get_or_insert(now);
                let peer = v.peer.clone();
                if v.mode.as_deref() == Some("wifi") && moving >= 6.0 {
                    // Wi-Fi only, and the network doesn't connect the two: no direct link is coming
                    v.warned_slow = true;
                    drop(v);
                    if my_mode == "wifi" {
                        self.show_notice("Wi-Fi only can't connect here", Some("This network blocks it, so this one is on Bluetooth."), 14000, Some(("Use Direct", Rc::new(|w: &Win| w.set_mode("direct")))));
                    } else {
                        self.show_notice("Going over Bluetooth", Some(&format!("{peer} is on Wi-Fi only, and this network blocks it.")), 14000, None);
                    }
                } else if moving >= 35.0 {
                    v.warned_slow = true;
                    drop(v);
                    self.show_notice("Still on Bluetooth", Some(&format!("If {peer} asks to connect, accept it for a direct link. Otherwise put both devices on the same Wi-Fi.")), 14000, None);
                }
                continue;
            }
            // a fast link that stays slow (under 8 MB/s, on a big enough file): usually distance
            if v.warned_weak || v.size() < 200_000_000 || matches!(v.medium.as_str(), "bluetooth" | "reconnecting") {
                continue;
            }
            if v.bps >= 8e6 || v.bps <= 0.0 {
                v.slow_since = None;
                continue;
            }
            let slow = now - *v.slow_since.get_or_insert(now);
            // on Wi-Fi it's often only on its way to a direct link, which can take half a minute
            if slow >= if v.medium == "lan" { 45.0 } else { 10.0 } {
                v.warned_weak = true;
                let peer = v.peer.clone();
                drop(v);
                self.show_notice(&format!("{SLOW_LINK} you may be too far from {peer}"), Some("Move the devices closer."), 12000, None);
            }
        }
    }

    // ================================================================== dock

    fn render_dock(&self) {
        let (route, now) = (self.route(), self.now());
        let on_screen = self.focus().filter(|_| matches!(route, Route::Transfer | Route::Waiting | Route::Request | Route::Done));
        let mut list: Vec<T> = if matches!(route, Route::Done | Route::Activity | Route::Settings) {
            vec![]
        } else {
            let show = |t: &&T| {
                let v = t.borrow();
                !on_screen.as_ref().is_some_and(|o| Rc::ptr_eq(o, t)) && (v.active() || (v.state == State::Done && now - v.ended < 6.0))
            };
            self.st.borrow().transfers.iter().filter(show).cloned().collect()
        };
        // Requests first (they need you), then running, then just finished.
        list.sort_by_key(|t| match t.borrow().state {
            State::Request => 0,
            State::Xfer => 1,
            State::Waiting | State::Connecting => 2,
            _ => 3,
        });
        // One line, 344 px wide: two chips at most, the rest fold into "+N", which opens Activity.
        let all = list.len();
        if all > 2 {
            list.truncate(1);
        }
        let extra = all - list.len();
        let text_max = if list.len() == 2 { 92 } else if extra > 0 { 196 } else { 250 };
        let sig = list.iter().map(|t| format!("{}:{:?}|", t.borrow().key, t.borrow().state)).collect::<String>() + &extra.to_string();
        if sig == self.st.borrow().dock_sig {
            for (t, ring, num) in &self.st.borrow().dock_live {
                ring.queue_draw();
                num.set_label(&t.borrow().status());
            }
            return;
        }
        clear(&self.dock);
        let mut live = vec![];
        for t in &list {
            let line = row(7);
            let v = t.borrow().clone();
            let mut num = None;
            let text = match v.state {
                State::Request => {
                    line.append(&pulse(self.reduced()));
                    format!("{} wants to send", v.peer)
                }
                State::Waiting | State::Connecting => {
                    line.append(&pulse(self.reduced()));
                    format!("Waiting for {}", v.peer)
                }
                State::Xfer => {
                    let ring = mini_ring(t);
                    line.append(&ring);
                    let n = label(&v.status(), &["mono"]);
                    live.push((t.clone(), ring, n.clone()));
                    num = Some(n);
                    v.title()
                }
                _ => {
                    line.append(&done_icon());
                    if v.incoming { format!("Saved {}", v.title()) } else { format!("Sent to {}", v.peer) }
                }
            };
            let l = cut(&text, &[]);
            let width = text_layout(&l, &text, 11.5, pango::Weight::Medium).pixel_size().0 + 1;
            line.append(&Sized::new(width.min(text_max), 16, &l));
            if let Some(n) = num {
                line.append(&n);
            }
            let chip = button(&["chip"], &line, &text);
            let (w, t) = (self.clone(), t.clone());
            chip.connect_clicked(move |_| {
                if w.route() == Route::Devices {
                    w.scan(false);
                }
                w.open_transfer(&t);
            });
            self.dock.append(&chip);
        }
        if extra > 0 {
            let text = format!("+{extra} more");
            let chip = button(&["chip"], &label(&text, &[]), &text);
            let w = self.clone();
            chip.connect_clicked(move |_| {
                if w.route() == Route::Devices {
                    w.scan(false);
                }
                w.go(Route::Activity, None);
            });
            self.dock.append(&chip);
        }
        let mut st = self.st.borrow_mut();
        st.dock_sig = sig;
        st.dock_live = live;
    }

    fn open_transfer(&self, t: &T) {
        let state = t.borrow().state;
        let route = match state {
            State::Request => Route::Request,
            State::Waiting | State::Connecting => Route::Waiting,
            State::Xfer => Route::Transfer,
            _ => Route::Activity,
        };
        self.go(route, Some(t.clone()));
    }

    // ================================================================== sheets

    fn render_sheet(&self) {
        if self.route() == Route::Settings {
            return if self.st.borrow().trusted_page { self.render_trusted() } else { self.render_settings() };
        }
        let open = self.st.borrow().past.clone();
        if let Some(past) = open {
            return self.render_past(&past);
        }
        // what's running, then what's finished (that list outlives a restart)
        let (all, past) = {
            let st = self.st.borrow();
            (st.transfers.iter().filter(|t| t.borrow().active()).cloned().collect::<Vec<T>>(), st.history.shares.clone())
        };
        let sig = all.iter().map(|t| format!("{}:{:?}|", t.borrow().key, t.borrow().state)).collect::<String>()
            + &format!("activity {} {:?}", past.len(), past.first().map(Arc::as_ptr));
        if sig == self.st.borrow().sheet_sig {
            for (t, l) in &self.st.borrow().status_live {
                l.set_label(&t.borrow().status());
            }
            return;
        }
        let at = self.sheet.vadjustment().value();
        clear(&self.body);
        let mut live = vec![];
        if all.is_empty() && past.is_empty() {
            let l = wrapped("Nothing yet. Things you send and receive show up here.", &["g1"]);
            l.set_margin_top(20);
            l.set_margin_start(8);
            l.set_margin_end(8);
            self.body.append(&l);
        }
        for t in &all {
            let v = t.borrow().clone();
            let sub = format!("{} {} · {}", if v.incoming { "From" } else { "To" }, v.peer, mb(v.size()));
            let (b, status) = self.share_row(false, &v.title(), &sub, &v.status());
            let (w, tt) = (self.clone(), t.clone());
            b.connect_clicked(move |_| w.open_transfer(&tt));
            live.push((t.clone(), status));
        }
        for p in &past {
            let sub = format!("{} {} · {}", if p.incoming { "From" } else { "To" }, p.peer, p.when());
            let (b, status) = self.share_row(p.outcome == State::Done, &p.title, &sub, &p.status());
            set_class(&status, "ink", p.outcome != State::Done);
            let (w, p) = (self.clone(), p.clone());
            b.connect_clicked(move |_| {
                let at = w.sheet.vadjustment().value();
                {
                    let mut st = w.st.borrow_mut();
                    (st.past, st.list_at) = (Some(p.clone()), at);
                }
                w.render_sheet();
                w.scroll_to(0.0);
            });
        }
        if !past.is_empty() {
            self.body.append(&self.clear_button());
        }
        {
            let mut st = self.st.borrow_mut();
            st.sheet_sig = sig;
            st.status_live = live;
        }
        self.scroll_to(at);
    }

    /// Once the new contents have their size: until then there's nowhere to scroll to, and nothing is painted.
    fn scroll_to(&self, y: f64) {
        let run = self.scroll_run.get() + 1;
        self.scroll_run.set(run);
        self.body.set_opacity(if y > 0.0 { 0.0 } else { 1.0 });
        let (w, frames) = (self.clone(), Cell::new(0));
        self.body.add_tick_callback(move |body, _| {
            if w.scroll_run.get() != run {
                return glib::ControlFlow::Break; // a newer one took over
            }
            let adj = w.sheet.vadjustment();
            adj.set_value(y);
            // the first frame still has the old contents' size
            if frames.replace(frames.get() + 1) < 1 {
                return glib::ControlFlow::Continue;
            }
            body.set_opacity(1.0);
            glib::ControlFlow::Break
        });
    }

    /// A line of Activity: what, with whom, and how it stands.
    fn share_row(&self, done: bool, title: &str, sub: &str, status: &str) -> (gtk::Button, gtk::Label) {
        let icon = if done { done_icon() } else { Painter::new(14, 14, |_, s, _, _| circle(s, 7.0, 7.0, 6.0, 1.0, &palette().g1)) };
        icon.set_size_request(22, -1);
        let words = column(1);
        words.set_hexpand(true);
        words.append(&cut(title, &["med"]));
        words.append(&cut(sub, &["sub"]));
        let status = label(status, &["mono"]);
        let line = row(12);
        line.append(&icon);
        line.append(&words);
        line.append(&status);
        let b = button(&["bare", "row"], &line, &format!("{title}, {}", status.label()));
        self.body.append(&b);
        (b, status)
    }

    /// At the end of the list, out of the way of the clicks that get you here, and it asks once more.
    fn clear_button(&self) -> gtk::Button {
        let text = label("Clear activity", &[]);
        let b = button(&["bare", "plain", "g1"], &text, "Clear activity");
        b.set_halign(gtk::Align::Start);
        b.set_margin_top(10);
        b.set_margin_bottom(16);
        let (w, asked) = (self.clone(), Rc::new(Cell::new(0u32)));
        b.connect_clicked(move |b| {
            if asked.get() % 2 == 1 {
                w.st.borrow_mut().history.clear();
                w.render_sheet();
                return w.render_footer(false);
            }
            let ask = asked.get() + 1; // odd: waiting for the second click
            asked.set(ask);
            let say = |b: &gtk::Button, t: &gtk::Label, s: &str, sure: bool| {
                t.set_label(s);
                set_class(b, "g1", !sure);
                b.update_property(&[gtk::accessible::Property::Label(s)]);
            };
            say(b, &text, "Click again to clear everything", true);
            let (b, text, asked) = (b.clone(), text.clone(), asked.clone());
            once(4000, move || if asked.get() == ask {
                asked.set(ask + 1);
                say(&b, &text, "Clear activity", false);
            });
        });
        b
    }

    /// One finished share by itself: how it ended, why, and what became of each file.
    fn render_past(&self, p: &Arc<Past>) {
        let sig = format!("past {:?}", Arc::as_ptr(p));
        if sig == self.st.borrow().sheet_sig {
            return;
        }
        clear(&self.body);
        {
            let mut st = self.st.borrow_mut();
            st.sheet_sig = sig;
            st.status_live.clear();
        }
        let back = button(&["bare", "plain"], &label("‹  Activity", &[]), "Back to Activity");
        back.set_halign(gtk::Align::Start);
        back.set_margin_bottom(8);
        let w = self.clone();
        back.connect_clicked(move |_| w.back());
        self.body.append(&back);

        let head = column(3);
        head.set_margin_start(9);
        head.set_margin_end(8);
        head.set_margin_bottom(14);
        head.append(&cut(&format!("{} {} · {}", if p.incoming { "From" } else { "To" }, p.peer, p.when()), &["g1"]));
        head.append(&label(p.outcome(), &["headline"]));
        if let Some(t) = p.tally() {
            head.append(&wrapped(&t, &["med"]));
        }
        if let Some(e) = &p.error {
            head.append(&wrapped(e, &["g1"]));
        }
        if let Some(path) = p.saved.as_ref().map(PathBuf::from) {
            if path.exists() {
                let pills = row(8);
                pills.set_margin_top(10);
                let at = path.clone();
                if p.whole {
                    pills.append(&self.pill(if path.is_dir() { "Open folder" } else { "Open" }, &["solid"], move |w| w.open_path(&at)));
                }
                if !path.is_dir() {
                    pills.append(&self.pill("Show in folder", &[], move |w| w.show_path(&path)));
                }
                head.append(&pills);
            } else {
                head.append(&wrapped("It has been moved or deleted since.", &["g1"]));
            }
        }
        self.body.append(&head);

        let line = |name: &str, sub: &str, status: &str, missing: bool| {
            let words = column(1);
            words.set_hexpand(true);
            words.append(&cut(name, &["med"]));
            if !sub.is_empty() {
                words.append(&cut(sub, &["sub"]));
            }
            let l = row(12);
            l.add_css_class("row");
            l.append(&words);
            l.append(&label(status, if missing { &["mono", "ink"] } else { &["mono"] }));
            self.body.append(&l);
        };
        if p.files.is_empty() {
            line(&p.title, "", "", false);
        }
        for f in &p.files {
            let sub = f.folder.iter().cloned().chain([mb(f.size)]).collect::<Vec<_>>().join(" · ");
            let status = match f.end {
                End::Arrived if p.incoming => "SAVED",
                End::Arrived => "ARRIVED",
                End::Sent => "NOT CONFIRMED",
                End::Missing => "DIDN'T ARRIVE",
            };
            line(&f.name, &sub, status, f.end == End::Missing);
        }
        if p.count > p.files.len() {
            let l = label(&format!("and {} more", p.count - p.files.len()), &["g1"]);
            (l.set_margin_start(8), l.set_margin_top(10), l.set_margin_bottom(16));
            self.body.append(&l);
        }
    }

    fn setting(&self, name: &str, control: &impl IsA<gtk::Widget>, note: Option<&str>) {
        let b = column(8);
        b.add_css_class("setting");
        b.append(&label(name, &["med"]));
        control.set_halign(if control.is::<gtk::Entry>() { gtk::Align::Fill } else { gtk::Align::Start });
        b.append(control);
        if let Some(n) = note {
            b.append(&wrapped(n, &["note"]));
        }
        self.body.append(&b);
    }

    fn seg(&self, items: &[(&str, bool)], pick: impl Fn(&Win, usize) + 'static) -> gtk::Box {
        let r = row(2);
        r.add_css_class("seg");
        let pick = Rc::new(pick);
        for (i, (text, on)) in items.iter().enumerate() {
            let b = button(if *on { &["on"] } else { &["bare"] }, &label(text, &[]), text);
            b.set_cursor_from_name(Some("pointer"));
            let (w, pick) = (self.clone(), pick.clone());
            b.connect_clicked(move |_| pick(&w, i));
            r.append(&b);
        }
        r
    }

    fn toggle(&self, name: &str, on: bool, set: impl Fn(&Win, bool) + 'static) -> gtk::Button {
        let thumb = row(0);
        (thumb.set_halign(gtk::Align::Start), thumb.set_valign(gtk::Align::Center));
        let b = gtk::Button::builder().css_classes(["d", "toggle"]).child(&thumb).name(name).accessible_role(gtk::AccessibleRole::Switch).valign(gtk::Align::Center).build();
        let paint = |b: &gtk::Button, on: bool| {
            set_class(b, "on", on);
            b.update_state(&[gtk::accessible::State::Checked(if on { gtk::AccessibleTristate::True } else { gtk::AccessibleTristate::False })]);
        };
        b.update_property(&[gtk::accessible::Property::Label(name)]);
        paint(&b, on);
        let (w, state) = (self.clone(), Cell::new(on));
        b.connect_clicked(move |b| {
            state.set(!state.get());
            paint(b, state.get());
            set(&w, state.get());
        });
        b
    }

    fn render_settings(&self) {
        let at = self.sheet.vadjustment().value();
        clear(&self.body);
        let (s, everyone, trusted) = {
            let st = self.st.borrow();
            (st.settings.clone(), st.everyone, st.trusted.clone())
        };

        let name = gtk::Entry::builder().text(&s.name).max_length(24).css_classes(["d", "name"]).build();
        name.update_property(&[gtk::accessible::Property::Label("Name")]);
        let commit = |w: &Win, e: &gtk::Entry| {
            let v = e.text().trim().to_string();
            if v.is_empty() || v == w.st.borrow().settings.name {
                return;
            }
            w.st.borrow_mut().settings.name = v.clone();
            w.save();
            w.core.send(json!({"c": "settings", "device_name": v}));
            if let Some(note) = e.next_sibling().and_downcast::<gtk::Label>() {
                note.set_label(&format!("Phones see \"{v}\"."));
            }
        };
        let w = self.clone();
        name.connect_activate(move |e| commit(&w, e));
        let leave = gtk::EventControllerFocus::new();
        let (w, e) = (self.clone(), name.downgrade());
        leave.connect_leave(move |_| if let Some(e) = e.upgrade() { commit(&w, &e) });
        name.add_controller(leave);
        self.setting("Name", &name, Some(&format!("Phones see \"{}\".", s.name)));

        let vis = self.seg(
            &[("10 min", everyone && !s.always_visible), ("Always", everyone && s.always_visible), ("Trusted", !everyone && s.trusted_only), ("Hidden", !everyone && !s.trusted_only)],
            |w, i| {
                {
                    let s = &mut w.st.borrow_mut().settings;
                    (s.always_visible, s.trusted_only) = (i == 1, i == 2);
                }
                w.save();
                w.set_everyone(i < 2);
            },
        );
        let note = if everyone {
            s.always_visible.then_some("Phones nearby can always find this PC.")
        } else if !s.trusted_only {
            None
        } else if trusted.is_empty() {
            Some("You have no trusted devices yet: pick Always accept when one sends to you.")
        } else {
            Some("Only your trusted devices. Phones on Quick Share can't see this PC.")
        };
        self.setting("Visibility", &vis, note);
        let picker = self.mode_picker(&s);
        let note = match self.st.borrow().direct.as_str() {
            "unsupported" => "This PC's Wi-Fi can't do direct links.",
            _ => "If the other device is set differently, the safer one is used.",
        };
        self.setting("Connection", &picker, Some(note));
        picker.set_halign(gtk::Align::Fill);
        self.setting("Save to", &self.pill("Change…", &[], |w| w.pick_save_folder()), Some(&s.folder.to_string_lossy()));
        let looks = self.seg(&[("Ink", s.look == "ink"), ("Monolith", s.look == "mono"), ("Field", s.look == "field")], |w, i| {
            let look = ["ink", "mono", "field"][i];
            w.st.borrow_mut().settings.look = look.into();
            w.looks.replace(Looks::new(look_of(look)));
            w.save();
            w.render_sheet();
        });
        self.setting("Look", &looks, None);
        let details = self.toggle("Link details", s.details, |w, on| {
            w.st.borrow_mut().settings.details = on;
            w.save();
        });
        self.setting("Link details", &details, Some("Adds the link type and whether your Wi-Fi stayed on."));
        let who = match &trusted[..] {
            [] => "None".into(),
            [one] => one.name.clone(),
            many => format!("{} devices", many.len()),
        };
        let open = button(&["bare", "plain", "g1"], &cut(&format!("{who}  ›"), &[]), "Trusted devices");
        open.add_css_class("flush");
        let w = self.clone();
        open.connect_clicked(move |_| {
            w.st.borrow_mut().trusted_page = true;
            w.render_sheet();
        });
        self.setting("Trusted devices", &open, None);
        let sign_in = self.toggle("Open at sign-in", s.open_at_sign_in, |w, on| w.open_at_sign_in(on));
        self.setting("Open at sign-in", &sign_in, Some("Starts Drift in the background when you sign in, ready to receive."));
        let restart = self.pill("Restart Bluetooth", &[], |_| {});
        let (w, b) = (self.clone(), restart.downgrade());
        restart.connect_clicked(move |_| w.restart_bluetooth(b.upgrade()));
        self.setting("Bluetooth", &restart, Some("If a phone sees this PC but can't connect. Your other Bluetooth devices will reconnect."));
        let keep = self.toggle("Keep running when closed", s.keep_running, |w, on| {
            w.st.borrow_mut().settings.keep_running = on;
            w.save();
        });
        self.setting("Keep running when closed", &keep, Some("Ready to receive after you close the window. Open Drift again to bring it back; Ctrl+Q quits."));
        // it restarts with Drift: this session only
        let log = self.pill("Show log", &[], |w| {
            let log = gtk::FileLauncher::new(Some(&gio::File::for_path(w.dir.join("core.log"))));
            w.launch(log.open_containing_folder_future(Some(&w.win)));
        });
        self.setting("Log", &log, Some("For a problem report. Only this session."));
        // picking something mustn't jump the list to the top
        let adj = self.sheet.vadjustment();
        glib::idle_add_local_once(move || adj.set_value(at));
    }

    /// Settings > Connection: the mode in use with a chevron; it unfolds in place into the three modes, and
    /// an ink drop slides to the one you pick. Compression sits below them.
    fn mode_picker(&self, s: &Settings) -> gtk::Box {
        // no direct links on this PC: they can't be picked, and what's in use is Wi-Fi (the pick itself is kept)
        let direct = self.st.borrow().direct.clone();
        let blocked = matches!(direct.as_str(), "missing" | "old" | "unsupported");
        let at = if blocked { MODES.len() - 1 } else { MODES.iter().position(|m| m.0 == s.mode).unwrap_or(0) };
        let value = label(MODES[at].1, &[]);
        let turn = Rc::new(Cell::new(0.0));
        let t = turn.clone();
        let chevron = Painter::new(8, 8, move |me, s, _, _| {
            s.translate(&graphene::Point::new(4.0, 4.5));
            s.rotate(t.get() as f32);
            s.append_stroke(&polyline([(-4.0, -2.0), (0.0, 2.0), (4.0, -2.0)], false), &round(1.5), &me.color());
        });
        let line = row(10);
        line.append(&value);
        line.append(&chevron);
        let head = button(&["dpill"], &line, &format!("Connection: {}", MODES[at].1));
        head.set_halign(gtk::Align::Start);

        let drop_y = Rc::new(Cell::new(at as f64));
        let y = drop_y.clone();
        let drop = Painter::new(10, 156, move |_, s, _, _| disc(s, 5.0, 26.0 + 52.0 * y.get(), 5.0, &palette().ink));
        drop.set_halign(gtk::Align::Start);
        drop.set_margin_start(15);
        let rows = column(0);
        for (i, (id, name, note)) in MODES.iter().enumerate() {
            let words = column(2);
            words.set_valign(gtk::Align::Center);
            words.append(&label(name, &["med"]));
            let note = match direct.as_str() {
                "missing" if *id == "direct" => "Needs a small helper",
                "old" if *id == "direct" => "Its helper is too old",
                _ => note,
            };
            words.append(&label(note, &["sub"]));
            let b = button(&["bare", "mode"], &words, &format!("{name}. {note}"));
            b.set_sensitive(!blocked || *id == "wifi");
            let (w, value, head, y, d) = (self.clone(), value.clone(), head.clone(), drop_y.clone(), drop.clone());
            b.connect_clicked(move |_| {
                value.set_label(name);
                head.update_property(&[gtk::accessible::Property::Label(&format!("Connection: {name}"))]);
                let (yy, dd) = (y.clone(), d.clone());
                slide(&d, y.get(), i as f64, 380, adw::Easing::EaseOutBack, move |v| {
                    yy.set(v);
                    dd.queue_draw();
                });
                w.st.borrow_mut().settings.mode = id.to_string();
                w.save();
                w.core.send(json!({"c": "settings", "mode": id}));
            });
            rows.append(&b);
        }
        let modes = gtk::Overlay::builder().child(&rows).build();
        modes.add_overlay(&drop);
        // the helper is got or updated from the Direct line itself
        if let Some(text) = match direct.as_str() { "missing" => Some("Get it"), "old" | "outdated" => Some("Update"), _ => None } {
            let get = button(&["bare", "link"], &label(text, &[]), &format!("{text}: installs Direct's helper"));
            get.set_halign(gtk::Align::End);
            get.set_valign(gtk::Align::Start);
            get.set_margin_top(15);
            get.set_margin_end(14);
            let w = self.clone();
            get.connect_clicked(move |b| w.set_up_helper("install", Some(b.clone())));
            modes.add_overlay(&get);
        }
        let about = column(2);
        about.set_hexpand(true);
        about.set_valign(gtk::Align::Center);
        about.append(&label("Compression", &["med"]));
        about.append(&label("Shrinks files on the way", &["sub"]));
        let zip = row(0);
        zip.add_css_class("zip");
        zip.append(&about);
        zip.append(&self.toggle("Compression", s.compress, |w, on| {
            w.st.borrow_mut().settings.compress = on;
            w.save();
            w.core.send(json!({"c": "settings", "compress": on}));
        }));
        let card = column(0);
        card.add_css_class("card");
        card.append(&modes);
        card.append(&gtk::Box::builder().css_classes(["line"]).build());
        card.append(&zip);
        card.set_margin_top(8);
        let fold = gtk::Revealer::builder().child(&card).transition_type(gtk::RevealerTransitionType::SlideDown).transition_duration(280).build();
        let (w, f) = (self.clone(), fold.clone());
        head.connect_clicked(move |_| {
            let open = !f.reveals_child();
            f.set_reveal_child(open);
            let (t, c) = (turn.clone(), chevron.clone());
            slide(&chevron, turn.get(), if open { 180.0 } else { 0.0 }, 240, adw::Easing::EaseOutCubic, move |v| {
                t.set(v);
                c.queue_draw();
            });
            if open {
                w.follow_into_view(&f);
            }
        });
        let all = column(0);
        all.append(&head);
        all.append(&fold);
        all
    }

    /// Install or update the Direct helper (`install`), or let phones through the firewall (`open`). The desktop
    /// asks for the password.
    fn set_up_helper(&self, what: &'static str, button: Option<gtk::Button>) {
        if self.setting_up.replace(true) {
            return; // the password window is already up
        }
        if what == "install" && self.st.borrow().transfers.iter().any(|t| t.borrow().active() && t.borrow().direct()) {
            self.setting_up.set(false);
            return self.show_notice("Not during a transfer", Some("Try again when it's done."), 5000, None);
        }
        let text = button.as_ref().and_then(|b| b.child()).and_downcast::<gtk::Label>();
        let before = text.as_ref().map(|l| l.label());
        if let Some(l) = &text {
            l.set_label("Installing…");
        }
        let w = self.clone();
        glib::spawn_future_local(async move {
            use super::desktop::Setup;
            let r = super::desktop::helper_setup(what).await;
            w.setting_up.set(false);
            if let (Some(l), Some(t)) = (text, before) {
                l.set_label(&t);
            }
            match (r, what) {
                (Setup::Done, "install") => w.show_notice("Direct is ready", None, 4000, None),
                (Setup::Done, _) => w.looked.set(0), // look again
                (Setup::Cancelled, _) => {}
                (Setup::NotHere, _) => w.copy_helper_command(),
                (Setup::Failed, _) => w.show_notice("That didn't work", Some("Running the installer in a terminal may."), 0, Some(("Copy command", Rc::new(|w: &Win| w.copy_helper_command())))),
            }
            w.core.send(json!({"c": "direct_check"}));
            w.core.send(json!({"c": "firewall_check"}));
        });
    }

    fn copy_helper_command(&self) {
        self.win.clipboard().set_text(GET_HELPER);
        self.show_notice("Command copied", Some("Paste it in a terminal. Direct is ready when it's done."), 7000, None);
    }

    /// Scroll along while something unfolds, until its end shows.
    fn follow_into_view(&self, r: &gtk::Revealer) {
        let w = self.clone();
        r.add_tick_callback(move |r, _| {
            let adj = w.sheet.vadjustment();
            if let Some(b) = r.compute_bounds(&w.body) {
                let end = (b.y() + b.height()) as f64 + 12.0;
                if end > adj.value() + adj.page_size() {
                    adj.set_value(end - adj.page_size());
                }
            }
            if r.is_child_revealed() || !r.reveals_child() { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        });
    }

    /// Trusted devices open as their own page, so the settings list never grows with them.
    fn render_trusted(&self) {
        clear(&self.body);
        let back = button(&["bare", "plain"], &label("‹  Trusted devices", &[]), "Back to Settings");
        back.set_halign(gtk::Align::Start);
        back.set_margin_bottom(8);
        let w = self.clone();
        back.connect_clicked(move |_| w.back());
        self.body.append(&back);
        let list = self.st.borrow().trusted.clone();
        if list.is_empty() {
            let l = label("None yet", &["g1"]);
            l.set_margin_start(9);
            self.body.append(&l);
        }
        for d in list {
            let words = column(0);
            words.set_hexpand(true);
            words.append(&cut(&d.name, &[]));
            words.append(&cut(&d.id.to_uppercase(), &["mono"]));
            let remove = button(&["bare", "plain", "g1"], &label("Remove", &["small"]), &format!("Remove {}", d.name));
            remove.set_valign(gtk::Align::Center);
            let w = self.clone();
            remove.connect_clicked(move |_| w.core.send(json!({"c": "untrust", "id": d.id})));
            let line = row(8);
            line.set_margin_start(9);
            line.set_margin_bottom(4);
            line.append(&words);
            line.append(&remove);
            self.body.append(&line);
        }
    }

    fn set_mode(&self, mode: &str) {
        self.st.borrow_mut().settings.mode = mode.into();
        self.save();
        self.core.send(json!({"c": "settings", "mode": mode}));
        if self.route() == Route::Settings {
            self.render_sheet();
        }
    }

    fn apply_visibility(&self) {
        let st = self.st.borrow();
        self.core.send(json!({"c": "visibility", "everyone": st.everyone, "trusted": st.settings.trusted_only}));
    }

    fn set_everyone(&self, on: bool) {
        {
            let mut st = self.st.borrow_mut();
            st.everyone = on;
            st.vis_left = 600.0;
        }
        self.apply_visibility();
        match self.route() {
            Route::Settings => self.render_sheet(),
            Route::Home => self.render_footer(false),
            _ => {}
        }
    }

    // ================================================================== sending

    fn scan(&self, on: bool) {
        self.core.send(json!({"c": "scan", "on": on}));
    }

    /// add: while choosing a device, the picked files join the ones already chosen.
    fn pick_files(&self, add: bool) {
        let w = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(l) = gtk::FileDialog::builder().title("Send files").build().open_multiple_future(Some(&w.win)).await {
                w.choose_device(l.iter::<gio::File>().flatten().filter_map(|f| f.path()).collect(), add);
            }
        });
    }

    fn pick_folder_to_send(&self) {
        let w = self.clone();
        glib::spawn_future_local(async move {
            if let Ok(f) = gtk::FileDialog::builder().title("Send a folder").build().select_folder_future(Some(&w.win)).await {
                w.choose_device(f.path().into_iter().collect(), false);
            }
        });
    }

    fn pick_save_folder(&self) {
        let w = self.clone();
        glib::spawn_future_local(async move {
            let now = gio::File::for_path(&w.st.borrow().settings.folder);
            let dialog = gtk::FileDialog::builder().title("Save to").initial_folder(&now).build();
            if let Some(p) = dialog.select_folder_future(Some(&w.win)).await.ok().and_then(|f| f.path()) {
                w.st.borrow_mut().settings.folder = p.clone();
                w.save();
                w.core.send(json!({"c": "settings", "download_dir": p}));
                if w.route() == Route::Settings {
                    w.render_sheet();
                }
            }
        });
    }

    pub fn choose_device(&self, paths: Vec<PathBuf>, add: bool) {
        if paths.is_empty() {
            return;
        }
        self.hide_notice();
        // more files while choosing a device: add them, don't start over
        if add && self.route() == Route::Devices && self.st.borrow().send_text.is_none() {
            let have = &mut self.st.borrow_mut().send_paths;
            for p in paths {
                if !have.contains(&p) {
                    have.push(p);
                }
            }
        } else {
            let mut st = self.st.borrow_mut();
            st.send_paths = paths;
            st.send_text = None;
            drop(st);
            return self.start_choosing();
        }
        self.render_footer(false);
    }

    fn choose_text(&self, kind: &str, body: &str) {
        let body: String = body.trim().chars().take(20_000).collect();
        if body.is_empty() {
            return;
        }
        self.hide_notice();
        {
            let mut st = self.st.borrow_mut();
            st.send_paths.clear();
            st.send_text = Some((kind.into(), body));
        }
        self.start_choosing();
    }

    /// Copied files, a link, or some text, straight to the device picker.
    fn paste(&self) {
        let w = self.clone();
        glib::spawn_future_local(async move {
            let c = w.win.clipboard();
            if c.formats().contains_type(gdk::FileList::static_type()) {
                if let Ok(v) = c.read_value_future(gdk::FileList::static_type(), glib::Priority::DEFAULT).await
                    && let Ok(l) = v.get::<gdk::FileList>()
                {
                    w.choose_device(l.files().iter().filter_map(|f| f.path()).collect(), true);
                }
            } else if let Ok(Some(t)) = c.read_text_future().await {
                w.choose_text(if is_web_link(&t) { "url" } else { "text" }, &t);
            }
        });
    }

    fn clear_nodes(&self) {
        let old = std::mem::take(&mut self.st.borrow_mut().nodes);
        for (_, b) in old {
            self.nodes.remove(&b);
        }
    }

    fn start_choosing(&self) {
        self.model.borrow_mut().nodes.clear();
        self.clear_nodes();
        self.go(Route::Devices, None);
        self.scan(true);
    }

    fn add_device(&self, id: &str, name: &str, kind: &str) {
        if self.st.borrow().nodes.iter().any(|n| n.0 == id) {
            return;
        }
        let (x, y) = self.model.borrow_mut().add_node(id);
        // A long name takes a second line, as even as two lines allow ("Redmi Note / 12 Pro 5G").
        let l = text_layout(&self.stage, name, 12.0, pango::Weight::Medium);
        l.set_wrap(pango::WrapMode::WordChar);
        l.set_width(112 * pango::SCALE);
        let lines = l.line_count();
        let mut shown = name.to_string();
        if lines > 1 {
            let mut width = 112;
            while width > 60 {
                l.set_width((width - 4) * pango::SCALE);
                if l.line_count() > lines {
                    break;
                }
                width -= 4;
            }
            l.set_width(width * pango::SCALE);
            if let Some(first) = l.line_readonly(0) {
                let (a, b) = name.split_at(first.length() as usize);
                shown = format!("{}\n{}", a.trim_end(), b.trim_start());
            }
        }
        let title = cut(&shown, &["name"]);
        title.set_justify(gtk::Justification::Center);
        title.set_xalign(0.5);
        let words = column(2);
        words.set_valign(gtk::Align::End);
        words.append(&title);
        if !kind.is_empty() {
            let k = label(&kind.to_uppercase(), &["mono"]);
            k.set_xalign(0.5);
            words.append(&k);
        }
        // The button covers the drop (the click target) and keeps the label clear below it.
        let b = button(&["bare", "node"], &words, &format!("Send to {name}"));
        b.set_size_request(120, if lines > 1 { 94 } else { 78 });
        b.set_opacity(0.0);
        let (w, id2, name) = (self.clone(), id.to_string(), name.to_string());
        b.connect_clicked(move |_| w.send_to(&id2, &name));
        self.nodes.put(&b, x - 60.0, y - 22.0);
        self.st.borrow_mut().nodes.push((id.into(), b));
        self.render_footer(false);
    }

    fn send_to(&self, id: &str, name: &str) {
        if self.route() != Route::Devices {
            return;
        }
        self.scan(false);
        let (paths, text) = {
            let st = self.st.borrow();
            (st.send_paths.clone(), st.send_text.clone())
        };
        let files = paths.iter().map(|p| super::core::FileInfo { name: file_name(p), size: p.metadata().ok().filter(|m| m.is_file()).map_or(0, |m| m.len()), folder: None }).collect();
        let t = self.add(Transfer {
            peer: name.into(),
            files,
            sent: paths.clone(),
            texts: text.is_some() as u32,
            text_kind: text.as_ref().map(|t| t.0.clone()),
            text: text.as_ref().map(|t| t.1.clone()),
            ..Default::default()
        });
        let texts: Vec<_> = text.iter().map(|(k, b)| json!({"kind": k, "body": b})).collect();
        self.core.send(json!({"c": "send", "device": id, "paths": paths, "texts": texts}));
        self.go(Route::Waiting, Some(t));
    }

    // ================================================================== frames

    fn on_frame(&self, time: i64) {
        let dt = ((time - self.last.replace(time)) as f64 / 1e6).clamp(0.0, 0.05);
        self.dt.set(dt);
        let route = self.route();
        let f = self.focus();
        {
            let mut m = self.model.borrow_mut();
            m.reduced = self.reduced();
            if let Some(f) = f.as_ref().filter(|_| route == Route::Transfer) {
                m.p.go_with(f.borrow().p(), "settle");
                m.rate = f.borrow().bps / 1e6;
            }
            m.step(dt);
            // dev: `--pin-at MS` holds the code's reveal at that moment
            if let Some(at) = self.dev.after("--pin-at").first().and_then(|a| a.parse::<f64>().ok()) {
                m.pin_start = m.t - at / 1000.0;
            }
            for (id, b) in &self.st.borrow().nodes {
                if let Some(n) = m.nodes.iter().find(|n| n.id == *id) {
                    // the label arrives once the drop has pinched off and settled
                    b.set_opacity(clamp((n.k.x - 0.8) / 0.2) * clamp(n.a.x));
                    b.set_can_target(n.a.to > 0.0 && route == Route::Devices);
                }
            }
        }
        self.stage.queue_draw();

        let meta = {
            let st = self.st.borrow();
            match (route, f.as_ref().map(|f| f.borrow())) {
                (Route::Done, Some(f)) if st.settings.details && f.medium != "bluetooth" => f.link_detail().to_uppercase(),
                (Route::Home, _) if st.everyone && st.settings.always_visible => "VISIBLE".into(),
                (Route::Home, _) if st.everyone => format!("VISIBLE {}", clock(st.vis_left)),
                (Route::Home, _) => if st.settings.trusted_only { "TRUSTED ONLY" } else { "HIDDEN" }.into(),
                (Route::Waiting | Route::Request, Some(f)) => f.pin.as_ref().map(|p| format!("CODE {p}")).unwrap_or_default(),
                _ => String::new(),
            }
        };
        if self.meta.label() != meta {
            self.meta.set_label(&meta);
        }

        self.steady.set(self.steady.get() + dt);
        if self.steady.get() > 0.5 {
            self.steady.set(0.0);
            for t in &self.st.borrow().transfers {
                let t = &mut *t.borrow_mut();
                if t.state == State::Xfer {
                    t.steady.tick(t.bps, t.size().saturating_sub(t.done), &t.medium);
                }
            }
        }
        self.tick.set(self.tick.get() + dt);
        if self.tick.get() > 0.125 {
            self.tick.set(0.0);
            if matches!(route, Route::Home | Route::Transfer | Route::Activity) {
                self.render_footer(false);
            }
            if route == Route::Activity {
                self.render_sheet();
            }
            self.render_dock();
        }
        self.take_shot(time);
    }

    fn draw_stage(&self, p: &Painter, s: &gtk::Snapshot) {
        let m = self.model.borrow();
        let c = palette();
        // the stage recedes behind Activity and Settings
        s.push_opacity(clamp(m.dim.x));
        self.looks.borrow_mut().draw(p, s, &m, &c, self.dt.get());
        self.draw_peer_name(p, s, &m);
        s.pop();
    }

    /// The other device's name, right of its drop, riding the drop's bob. How it travels goes under the
    /// name, and changes while you watch (Wi-Fi, then the direct link).
    fn draw_peer_name(&self, p: &Painter, s: &gtk::Snapshot, m: &Model) {
        let a = if m.mode == Mode::Done { 0.0 } else { clamp(m.peer.x) };
        if a < 0.01 || m.peer_name.is_empty() {
            return;
        }
        let c = palette();
        let bob = if self.looks.borrow().look == Look::Ink && !m.reduced { 2.2 * (m.t * 1.3 + 0.4).sin() } else { 0.0 };
        let (x, y) = (m.cx + 22.0, m.peer_y.x + bob);
        let line = |t: &str, weight, mid: f64, col| {
            let l = text_layout(p, t, 12.0, weight);
            l.set_ellipsize(pango::EllipsizeMode::End);
            l.set_width(((m.w - m.cx - 34.0) * pango::SCALE as f64) as i32);
            text(s, &l, x, mid - l.pixel_size().1 as f64 / 2.0, &col);
        };
        let moving = self.focus().filter(|t| self.route() == Route::Transfer && t.borrow().state == State::Xfer);
        let Some(t) = moving else { return line(&m.peer_name, pango::Weight::Medium, y, alpha(c.g1, a)) };
        let t = t.borrow();
        let mut st = self.st.borrow_mut();
        let now = if st.settings.details { t.link_live() } else { t.link_name() }.to_string();
        if st.link.0 != t.key || st.link.1 != now {
            let before = if st.link.0 == t.key { std::mem::take(&mut st.link.1) } else { String::new() };
            st.link = (t.key, now, before, m.t);
        }
        let k = if m.reduced { 1.0 } else { clamp((m.t - st.link.3) / 0.25) };
        line(&m.peer_name, pango::Weight::Medium, y - 8.0, alpha(c.ink, a));
        line(&st.link.1, pango::Weight::Normal, y + 8.0, alpha(c.g1, a * k));
        if k < 1.0 && !st.link.2.is_empty() {
            line(&st.link.2, pango::Weight::Normal, y + 8.0, alpha(c.g1, a * (1.0 - k)));
        }
    }

    // ================================================================== dev: frames and the tour

    /// `--shots DIR FROM TO FPS`: the window as PNGs at 125% (as the Windows references; `--at 1` for another scale), then quit.
    fn take_shot(&self, time: i64) {
        thread_local!(static SHOTS: Cell<(i64, u32)> = const { Cell::new((0, 0)) });
        let [dir, from, to, fps, ..] = self.dev.after("--shots") else { return };
        let (from, to, fps) = (from.parse().unwrap_or(0.0), to.parse().unwrap_or(1.0), fps.parse().unwrap_or(10.0));
        let (start, n) = SHOTS.get();
        if start == 0 {
            return SHOTS.set((time, 0));
        }
        let t: f64 = (time - start) as f64 / 1e6;
        if t > to {
            return self.quit();
        }
        if t < from + n as f64 / fps {
            return;
        }
        SHOTS.set((start, n + 1));
        let (w, file) = (self.clone(), Path::new(dir).join(format!("{:06.0}.png", t * 1000.0)));
        // after this frame is painted: until then the window has nothing to copy
        glib::idle_add_local_once(move || {
            let at: f32 = w.dev.after("--at").first().and_then(|v| v.parse().ok()).unwrap_or(1.25);
            let all = graphene::Rect::new(0.0, 0.0, 380.0 * at, 520.0 * at);
            let s = gtk::Snapshot::new();
            s.append_color(&palette().paper, &all);
            gtk::WidgetPaintable::new(w.win.content().as_ref()).snapshot(&s, 380.0 * at as f64, 520.0 * at as f64);
            if let (Some(node), Some(r)) = (s.to_node(), w.win.renderer()) {
                let _ = std::fs::create_dir_all(file.parent().unwrap());
                let _ = r.render_texture(node, Some(&all)).save_to_png(file);
            }
        });
    }

    fn press(&self, what: &str) {
        fn find(w: &gtk::Widget, name: &str) -> Option<gtk::Button> {
            let mut c = w.first_child();
            while let Some(k) = c {
                if let Some(b) = k.downcast_ref::<gtk::Button>().filter(|b| b.widget_name().starts_with(name) && b.is_mapped()) {
                    return Some(b.clone());
                }
                if let Some(b) = find(&k, name) {
                    return Some(b);
                }
                c = k.next_sibling();
            }
            None
        }
        match (what.split_once('=').unwrap_or((what, "")), self.core.as_mock()) {
            (("photo", _), Some(m)) => m.incoming(1),
            (("link", _), Some(m)) => m.incoming(3),
            (("drift", _), Some(m)) => m.incoming_drift(),
            (("notice", _), _) => self.toast(Some("The link stopped. Try again: Drift will use another one"), Some(("Try again", Rc::new(|_: &Win| {})))),
            (("scroll", y), _) => self.sheet.vadjustment().set_value(y.parse().unwrap_or(0.0)),
            (("direct", s), _) => self.on_core(serde_json::from_value(json!({"t": "direct", "state": s, "newest": 9})).unwrap()),
            (("split", on), _) => self.send.go(on != "0"),
            _ => match find(self.win.upcast_ref(), what) {
                Some(b) => b.emit_clicked(),
                None => eprintln!("drift: no button {what:?} on screen"),
            },
        }
    }

    /// The scripted tour (`--mock --demo`), beat for beat as on Windows.
    async fn demo(self) {
        let Some(mock) = self.core.as_mock().cloned() else { return };
        let wait = |s: f64| glib::timeout_future(Duration::from_millis((s * 1000.0) as u64));
        wait(2.5).await;
        mock.incoming(1); // request
        wait(3.0).await;
        if let Some(t) = self.focus() {
            self.accept(&t); // ring
        }
        wait(2.4).await;
        self.back(); // hide -> dock
        wait(1.0).await;
        self.choose_device(vec!["/tmp/Notes.pdf".into(), "/tmp/Trip.zip".into()], false);
        wait(4.0).await;
        self.send_to("QCGU", "Dan's phone");
        wait(1.5).await;
        mock.incoming(1); // a second request while sending
        wait(0.4).await;
        mock.incoming(2); // and a third: the dock has to fold
        wait(4.0).await;
        self.go(Route::Activity, None);
        wait(2.0).await;
        self.go(Route::Settings, None);
        wait(2.0).await;
        self.go(Route::Home, None);
        wait(1.0).await;
        self.send.go(true);
        wait(2.0).await;
        self.send.go(false);
    }
}

fn slide(w: &impl IsA<gtk::Widget>, from: f64, to: f64, ms: u32, ease: adw::Easing, f: impl Fn(f64) + 'static) {
    let a = adw::TimedAnimation::new(w, from, to, ms, adw::CallbackAnimationTarget::new(f));
    a.set_easing(ease);
    a.play();
}

fn look_of(s: &str) -> Look {
    match s {
        "mono" => Look::Mono,
        "field" => Look::Field,
        _ => Look::Ink,
    }
}

fn file_name(p: &Path) -> String {
    p.file_name().unwrap_or(p.as_os_str()).to_string_lossy().into_owned()
}

fn xfer_line(t: &Transfer, details: bool) -> String {
    if t.state != State::Xfer {
        return "Waiting".into();
    }
    let online = match t.online {
        Some(true) if details => " · PC online",
        Some(false) if details => " · PC went offline",
        _ => "",
    };
    format!("{} of {}{online}", mb(t.done), mb(t.size()))
}
