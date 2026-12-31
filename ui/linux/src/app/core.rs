//! The core behind the window: JSON commands in, JSON events out (`ffi/src/lib.rs` lists them).
//! `Core::mock` is a scripted one for design work without a phone; it emits exactly the same shapes.
use std::cell::{Cell, RefCell};
use std::ffi::CString;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use async_channel::{Receiver, Sender};
use gtk::glib;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize, Clone, Debug, Default)]
pub struct FileInfo {
    pub name: String,
    #[serde(default)]
    pub size: u64,
    /// Where it sits in a folder that was sent ("Trip/Day 1"), if it was.
    #[serde(default)]
    pub folder: Option<String>,
}

#[derive(Deserialize, Clone, Debug)]
pub struct TrustedDevice {
    pub id: String,
    pub name: String,
}

/// One event; which fields are there depends on `t` (see `ui/windows/Core/Protocol.cs`).
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Event {
    pub t: String,
    pub share: u64,
    pub id: Option<String>,
    pub name: Option<String>,
    pub mode: Option<String>,
    pub queued: bool,
    pub kind: Option<String>,
    pub from: Option<String>,
    pub pin: Option<String>,
    pub files: Option<Vec<FileInfo>>,
    pub texts: u32,
    pub text_kind: Option<String>,
    pub medium: Option<String>,
    pub setup_ms: u64,
    pub done: u64,
    pub total: u64,
    pub bps: f64,
    pub path: Option<String>,
    /// Which file of the share (`saved`, `file`).
    pub index: usize,
    pub text: Option<String>,
    /// Which known problem a warning is about.
    pub code: Option<String>,
    pub state: Option<String>,
    pub newest: u32,
    pub blocked: bool,
    pub detail: Option<String>,
    pub drift: bool,
    pub trusted: bool,
    pub auto: bool,
    pub devices: Option<Vec<TrustedDevice>>,
    pub outcome: Option<String>,
    pub error: Option<String>,
}

pub enum Core {
    Native { handle: Cell<*mut drift_ffi::Core>, events: *mut Sender<String> },
    Mock(Rc<Mock>),
}

/// Runs on the core's event thread, in order.
unsafe extern "C" fn on_event(json: *const u8, len: usize, user: isize) {
    let (bytes, tx) = unsafe { (std::slice::from_raw_parts(json, len), &*(user as *const Sender<String>)) };
    let _ = tx.send_blocking(String::from_utf8_lossy(bytes).into_owned());
}

impl Core {
    /// `config` as `drift_start` takes it. None if the core couldn't start.
    pub fn native(config: &Value) -> Option<(Core, Receiver<String>)> {
        let (tx, rx) = async_channel::unbounded();
        let events = Box::into_raw(Box::new(tx));
        let config = CString::new(config.to_string()).ok()?;
        let handle = unsafe { drift_ffi::drift_start(config.as_ptr(), Some(on_event), events as isize) };
        if handle.is_null() {
            drop(unsafe { Box::from_raw(events) });
            return None;
        }
        Some((Core::Native { handle: Cell::new(handle), events }, rx))
    }

    pub fn mock(dir: &Path, pin: Option<String>) -> (Core, Receiver<String>) {
        let (tx, rx) = async_channel::unbounded();
        let m = Rc::new(Mock { tx, dir: dir.to_string_lossy().into_owned(), pin, ..Mock::empty() });
        m.start();
        (Core::Mock(m), rx)
    }

    pub fn send(&self, command: Value) {
        match self {
            Core::Native { handle, .. } => {
                if let Ok(c) = CString::new(command.to_string()) {
                    unsafe { drift_ffi::drift_command(handle.get(), c.as_ptr()) };
                }
            }
            Core::Mock(m) => m.clone().command(&command),
        }
    }

    pub fn as_mock(&self) -> Option<&Rc<Mock>> {
        if let Core::Mock(m) = self { Some(m) } else { None }
    }

    /// Ends running shares and stops advertising. Nothing arrives after this; later commands do nothing.
    pub fn stop(&self) {
        if let Core::Native { handle, events } = self {
            let h = handle.replace(std::ptr::null_mut());
            if !h.is_null() {
                unsafe {
                    drift_ffi::drift_stop(h); // no callback runs after it returns
                    drop(Box::from_raw(*events));
                }
            }
        }
    }
}

impl Drop for Core {
    fn drop(&mut self) {
        self.stop();
    }
}

// ---------------------------------------------------------------------- the scripted core

struct Sim {
    id: u64,
    total: f64,
    done: f64,
    t: f64,
    running: bool,
    upgraded: bool,
    path: Option<String>,
    accept_in: f64,
}

pub struct Mock {
    tx: Sender<String>,
    dir: String,
    pin: Option<String>,
    sims: RefCell<Vec<Sim>>,
    links: RefCell<Vec<u64>>,
    drift: RefCell<Vec<u64>>,
    trusted: Cell<bool>,
    next: Cell<u64>,
    /// Goes up when a scan starts or stops, so an old one falls silent.
    scan: Cell<u64>,
}

const DEVICES: [(&str, &str, &str); 3] = [("QCGU", "Dan's phone", "phone"), ("T4B1", "Pixel Tablet", "tablet"), ("AS9X", "Redmi Note 12 Pro 5G", "phone")];

impl Mock {
    fn empty() -> Self {
        Mock {
            tx: async_channel::unbounded().0,
            dir: String::new(),
            pin: None,
            sims: RefCell::default(),
            links: RefCell::default(),
            drift: RefCell::default(),
            trusted: Cell::new(false),
            next: Cell::new(1),
            scan: Cell::new(0),
        }
    }

    fn emit(&self, v: Value) {
        let _ = self.tx.try_send(v.to_string());
    }

    fn id(&self) -> u64 {
        self.next.replace(self.next.get() + 1)
    }

    fn code(&self) -> String {
        self.pin.clone().unwrap_or_else(|| glib::random_int_range(1000, 10000).to_string())
    }

    fn start(self: &Rc<Self>) {
        let me = self.clone();
        glib::timeout_add_local(Duration::from_millis(100), move || {
            me.tick(0.1);
            glib::ControlFlow::Continue
        });
    }

    /// Each share starts on Bluetooth (0.2 MB/s) and upgrades to a direct link after 1.2 s, like the real thing.
    fn tick(&self, dt: f64) {
        self.sims.borrow_mut().retain_mut(|s| {
            if s.accept_in > 0.0 {
                s.accept_in -= dt;
                if s.accept_in <= 0.0 {
                    s.running = true;
                    self.emit(json!({"t": "accepted", "share": s.id}));
                    self.emit(json!({"t": "medium", "share": s.id, "medium": "bluetooth"}));
                }
            }
            if !s.running {
                return true;
            }
            s.t += dt;
            if !s.upgraded && s.t >= 1.2 {
                s.upgraded = true;
                self.emit(json!({"t": "medium", "share": s.id, "medium": "hotspot", "setup_ms": 1200}));
            }
            let rate = if s.upgraded { 33.9e6 } else { 0.2e6 } * (0.92 + 0.16 * glib::random_double());
            s.done = (s.done + rate * dt).min(s.total);
            self.emit(json!({"t": "progress", "share": s.id, "done": s.done as u64, "total": s.total as u64, "bps": rate}));
            if s.done < s.total {
                return true;
            }
            if let Some(p) = &s.path {
                self.emit(json!({"t": "saved", "share": s.id, "path": p, "done": s.total as u64}));
            }
            self.emit(json!({"t": "done", "share": s.id, "outcome": "completed"}));
            false
        });
    }

    fn sim(&self, id: u64, total: u64, path: Option<String>, accept_in: f64, running: bool) {
        self.sims.borrow_mut().push(Sim { id, total: total.max(1) as f64, done: 0.0, t: 0.0, running, upgraded: false, path, accept_in });
    }

    /// The "phone" sends something: 1 = a photo, 2 = an album of 24, 3 = a link.
    pub fn incoming(&self, kind: u32) {
        let id = self.id();
        if kind == 3 {
            self.links.borrow_mut().push(id);
            return self.emit(json!({"t": "incoming", "share": id, "from": "Dan's phone", "kind": "phone", "pin": self.code(), "files": [], "texts": 1, "text_kind": "url"}));
        }
        let files: Vec<Value> = if kind == 2 {
            (0..24).map(|i| json!({"name": format!("IMG_{}.jpg", 4100 + i), "size": 38_000_000})).collect()
        } else {
            vec![json!({"name": "IMG_20261114_0932.jpg", "size": 148_000_000})]
        };
        let total = if kind == 2 { 24 * 38_000_000 } else { 148_000_000 };
        self.sim(id, total, Some(if kind == 2 { self.dir.clone() } else { format!("{}/IMG_20261114_0932.jpg", self.dir) }), -1.0, false);
        self.emit(json!({"t": "incoming", "share": id, "from": "Dan's phone", "kind": "phone", "pin": self.code(), "files": files}));
    }

    /// A Drift device sends; once trusted, it skips the prompt.
    pub fn incoming_drift(&self) {
        let (id, trusted) = (self.id(), self.trusted.get());
        self.drift.borrow_mut().push(id);
        self.sim(id, 4_200_000, Some(format!("{}/Notes from Asha.pdf", self.dir)), -1.0, trusted);
        self.emit(json!({"t": "incoming", "share": id, "from": "Redmi Note 12 Pro 5G", "kind": "phone", "pin": self.code(),
            "files": [{"name": "Notes from Asha.pdf", "size": 4_200_000}], "drift": true, "trusted": trusted, "auto": trusted}));
        if trusted {
            self.emit(json!({"t": "accepted", "share": id}));
        }
    }

    fn emit_trusted(&self) {
        let d = if self.trusted.get() { json!([{"id": "a3f09c21d4e7", "name": "Redmi Note 12 Pro 5G", "auto": true}]) } else { json!([]) };
        self.emit(json!({"t": "trusted", "devices": d}));
    }

    fn command(self: Rc<Self>, c: &Value) {
        let share = c["share"].as_u64().unwrap_or(0);
        match c["c"].as_str().unwrap_or("") {
            "respond" => {
                let yes = c["accept"] == true;
                let link = self.links.borrow().contains(&share);
                self.links.borrow_mut().retain(|l| *l != share);
                if link && yes {
                    self.emit(json!({"t": "accepted", "share": share}));
                    self.emit(json!({"t": "text", "share": share, "text": "https://github.com/google/nearby", "text_kind": "url"}));
                    self.emit(json!({"t": "done", "share": share, "outcome": "completed"}));
                } else if !yes {
                    self.sims.borrow_mut().retain(|s| s.id != share);
                } else if let Some(s) = self.sims.borrow_mut().iter_mut().find(|s| s.id == share) {
                    s.running = true;
                    self.emit(json!({"t": "accepted", "share": share}));
                    self.emit(json!({"t": "medium", "share": share, "medium": "bluetooth"}));
                }
            }
            "scan" => {
                self.scan.set(self.scan.get() + 1);
                if c["on"] == true {
                    let mine = self.scan.get();
                    glib::spawn_future_local(async move {
                        for (i, (id, name, kind)) in DEVICES.iter().enumerate() {
                            glib::timeout_future(Duration::from_millis(if i == 0 { 650 } else { 900 })).await;
                            if self.scan.get() != mine {
                                return;
                            }
                            self.emit(json!({"t": "device_found", "id": id, "name": name, "kind": kind}));
                        }
                    });
                }
            }
            "send" => {
                let name = DEVICES.iter().find(|d| c["device"] == d.0).map_or("Phone", |d| d.1);
                let files: Vec<Value> = c["paths"].as_array().into_iter().flatten().filter_map(|p| {
                    let p = Path::new(p.as_str()?);
                    let size = p.metadata().ok().filter(|m| m.is_file()).map_or(350_000, |m| m.len());
                    Some(json!({"name": p.file_name()?.to_string_lossy(), "size": size}))
                }).collect();
                let id = self.id();
                glib::timeout_add_local_once(Duration::from_millis(600), move || {
                    self.sim(id, files.iter().filter_map(|f| f["size"].as_u64()).sum(), None, 2.2, false);
                    self.emit(json!({"t": "waiting", "share": id, "pin": self.code(), "files": files, "name": name}));
                });
            }
            "cancel" => {
                let before = self.sims.borrow().len();
                self.sims.borrow_mut().retain(|s| s.id != share);
                if self.sims.borrow().len() < before {
                    self.emit(json!({"t": "done", "share": share, "outcome": "cancelled"}));
                }
            }
            "trust" if self.drift.borrow().contains(&share) => {
                self.trusted.set(true);
                self.emit_trusted();
            }
            "untrust" => {
                self.trusted.set(false);
                self.emit_trusted();
            }
            _ => {}
        }
    }
}
