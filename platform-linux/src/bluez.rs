//! BlueZ over D-Bus. Every handle here owns its own bus connection: when it's dropped the connection
//! closes, and BlueZ takes down whatever it had put up for it (advert, scan, service).

use std::collections::HashMap;
use std::os::fd::OwnedFd;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::StreamExt;
use tokio::sync::mpsc;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, Proxy, interface};

use crate::rfcomm::BtStream;

const BLUEZ: &str = "org.bluez";
const ADAPTER: &str = "org.bluez.Adapter1";
const DEVICE: &str = "org.bluez.Device1";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
const OBJECTS: &str = "org.freedesktop.DBus.ObjectManager";
const ADVERT_PATH: &str = "/io/github/dan_el_7/Drift/advert";
const PROFILE_PATH: &str = "/io/github/dan_el_7/Drift/profile";
/// A stuck bluetoothd must not hang us.
const PATIENCE: Duration = Duration::from_secs(10);

type Props = HashMap<String, OwnedValue>;
type Objects = HashMap<OwnedObjectPath, HashMap<String, Props>>;

/// Ends with whatever it was running.
struct Task(tokio::task::JoinHandle<()>);

impl Drop for Task {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn patient<T>(what: &str, f: impl Future<Output = zbus::Result<T>>) -> Result<T> {
    tokio::time::timeout(PATIENCE, f).await.with_context(|| format!("{what}: BlueZ didn't answer"))?.with_context(|| what.to_string())
}

async fn system_bus() -> Result<Connection> {
    patient("system bus", Connection::system()).await
}

fn uuid16(u: u16) -> String {
    format!("0000{u:04x}-0000-1000-8000-00805f9b34fb")
}

fn uuid128(b: [u8; 16]) -> String {
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..])
}

fn get<T: TryFrom<OwnedValue>>(p: &Props, key: &str) -> Option<T> {
    p.get(key).and_then(|v| v.try_clone().ok()).and_then(|v| T::try_from(v).ok())
}

// ------------------------------------------------------------------ the adapter

#[derive(Clone, Debug)]
pub struct Adapter {
    path: OwnedObjectPath,
    /// Most significant byte first.
    pub mac: [u8; 6],
    /// Adverts long enough to carry a name.
    pub extended_adv: bool,
}

/// The first Bluetooth adapter that's on.
pub async fn adapter() -> Result<Adapter> {
    find_adapter(&system_bus().await?).await
}

async fn find_adapter(bus: &Connection) -> Result<Adapter> {
    let root = patient("Bluetooth service", Proxy::new(bus, BLUEZ, "/", OBJECTS)).await?;
    let all: Objects = patient("Bluetooth service", root.call("GetManagedObjects", &())).await?;
    let mut found: Vec<_> = all.iter().filter_map(|(path, i)| Some((path, i.get(ADAPTER)?, i.get("org.bluez.LEAdvertisingManager1")))).collect();
    found.sort_by_key(|f| f.0.as_str());
    if found.is_empty() {
        bail!("no Bluetooth adapter");
    }
    let Some((path, a, adv)) = found.into_iter().find(|f| get(f.1, "Powered") == Some(true)) else { bail!("Bluetooth is off") };
    let mac = get::<String>(a, "Address").and_then(|s| crate::parse_mac(&s)).context("the adapter has no address")?;
    let extended_adv = adv.and_then(|p| get::<Vec<String>>(p, "SupportedSecondaryChannels")).is_some_and(|c| c.iter().any(|c| c == "1M"));
    Ok(Adapter { path: path.clone(), mac, extended_adv })
}

/// Whether Bluetooth can be used right now, kept current.
pub struct Power {
    on: Arc<AtomicBool>,
    _task: Task,
}

impl Power {
    pub fn is_on(&self) -> bool {
        self.on.load(Ordering::Relaxed)
    }
}

/// Follow the adapter being switched on and off, plugged in, or bluetoothd starting.
pub fn watch_power() -> Power {
    let on = Arc::new(AtomicBool::new(false));
    let out = on.clone();
    let task = tokio::spawn(async move {
        loop {
            if let Err(e) = follow_power(&out).await {
                tracing::debug!("watching Bluetooth: {e:#}");
            }
            out.store(false, Ordering::Relaxed);
            tokio::time::sleep(Duration::from_secs(30)).await; // no system bus, or it went away
        }
    });
    Power { on, _task: Task(task) }
}

async fn follow_power(on: &AtomicBool) -> Result<()> {
    let bus = system_bus().await?;
    // only the adapter's own properties: devices nearby change theirs all the time
    let props = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(BLUEZ)?.interface(PROPERTIES)?.member("PropertiesChanged")?.arg(0, ADAPTER)?.build();
    let mut props = patient("watch", zbus::MessageStream::for_match_rule(props, &bus, None)).await?;
    let owner = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender("org.freedesktop.DBus")?.member("NameOwnerChanged")?.arg(0, BLUEZ)?.build();
    let mut owner = patient("watch", zbus::MessageStream::for_match_rule(owner, &bus, None)).await?;
    loop {
        on.store(find_adapter(&bus).await.is_ok(), Ordering::Relaxed);
        // plugging one in brings neither signal: look again now and then
        let news = tokio::time::timeout(Duration::from_secs(60), async { tokio::select! { m = props.next() => m.is_some(), m = owner.next() => m.is_some() } }).await;
        if news == Ok(false) {
            bail!("the system bus closed");
        }
    }
}

// ------------------------------------------------------------------ advertising

struct Advert {
    service_data: (u16, Vec<u8>),
    connectable: bool,
    released: Arc<AtomicBool>,
}

#[interface(name = "org.bluez.LEAdvertisement1")]
impl Advert {
    /// BlueZ took it down by itself.
    fn release(&self) {
        self.released.store(true, Ordering::Relaxed);
    }
    #[zbus(property, name = "Type")]
    fn kind(&self) -> &str {
        if self.connectable { "peripheral" } else { "broadcast" }
    }
    #[zbus(property)]
    fn service_data(&self) -> HashMap<String, Value<'static>> {
        HashMap::from([(uuid16(self.service_data.0), Value::from(self.service_data.1.clone()))])
    }
    // The kernel's default is one packet every 1.28 s; a phone looking for us would take many seconds.
    #[zbus(property)]
    fn min_interval(&self) -> u32 {
        100
    }
    #[zbus(property)]
    fn max_interval(&self) -> u32 {
        150
    }
}

/// An advert on the air for as long as this is held.
pub struct Publisher {
    released: Arc<AtomicBool>,
    gone: Arc<AtomicBool>,
    _bus: Connection,
    _task: Task,
}

impl Publisher {
    /// False once BlueZ dropped it (bluetoothd restarted, the adapter went away).
    pub fn is_running(&self) -> bool {
        !self.released.load(Ordering::Relaxed) && !self.gone.load(Ordering::Relaxed)
    }
}

/// Advertise `data` under the 16-bit UUID `uuid`. Data too long for an old-style advert goes out as an
/// extended one (BlueZ decides by size), which the adapter has to support. `connectable`: devices may
/// connect over BLE to what l2cap.rs offers.
pub async fn advertise(uuid: u16, data: &[u8], connectable: bool) -> Result<Publisher> {
    let bus = system_bus().await?;
    let adapter = find_adapter(&bus).await?;
    let released = Arc::new(AtomicBool::new(false));
    patient("advert", bus.object_server().at(ADVERT_PATH, Advert { service_data: (uuid, data.to_vec()), connectable, released: released.clone() })).await?;
    let manager = patient("advert", Proxy::new(&bus, BLUEZ, adapter.path, "org.bluez.LEAdvertisingManager1")).await?;
    let none: HashMap<&str, Value> = HashMap::new();
    patient::<()>("advert", manager.call("RegisterAdvertisement", &(ObjectPath::try_from(ADVERT_PATH)?, none))).await?;

    // a bluetoothd that restarts has forgotten us, and tells nobody
    let gone = Arc::new(AtomicBool::new(false));
    let owner = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender("org.freedesktop.DBus")?.member("NameOwnerChanged")?.arg(0, BLUEZ)?.build();
    let mut owner = patient("advert", zbus::MessageStream::for_match_rule(owner, &bus, None)).await?;
    let out = gone.clone();
    let task = tokio::spawn(async move {
        owner.next().await;
        out.store(true, Ordering::Relaxed);
    });
    Ok(Publisher { released, gone, _bus: bus, _task: Task(task) })
}

/// How many want the spare advert's place.
static SPARE_WANTED: std::sync::LazyLock<tokio::sync::watch::Sender<usize>> = std::sync::LazyLock::new(|| tokio::sync::watch::channel(0).0);

/// An advert that's nice to have, and makes way for a more useful one ([`take_spare`]): a chip may hold no more
/// than two while the adapter is connectable (Realtek 8852BE: the third is always refused).
pub fn advertise_spare(uuid: u16, data: Vec<u8>) -> Spare {
    let mut wanted = SPARE_WANTED.subscribe();
    Spare(Task(tokio::spawn(async move {
        while wanted.wait_for(|n| *n == 0).await.is_ok() {
            match advertise(uuid, &data, false).await {
                Ok(_up) => {
                    let _ = wanted.wait_for(|n| *n > 0).await;
                }
                Err(e) => {
                    tracing::debug!("spare advert: {e:#}");
                    let _ = tokio::time::timeout(Duration::from_secs(20), wanted.wait_for(|n| *n > 0)).await;
                }
            }
        }
    })))
}

/// The spare advert stays off while this is held.
pub struct SpareTaken(());

pub async fn take_spare() -> SpareTaken {
    SPARE_WANTED.send_modify(|n| *n += 1);
    let taken = SpareTaken(());
    if SPARE_WANTED.receiver_count() > 0 {
        tokio::time::sleep(Duration::from_millis(150)).await; // BlueZ takes it down once its bus connection is gone
    }
    taken
}

impl Drop for SpareTaken {
    fn drop(&mut self) {
        SPARE_WANTED.send_modify(|n| *n -= 1);
    }
}

pub struct Spare(#[allow(dead_code)] Task);

/// ".../dev_12_34_56_78_9A_BC" -> "12:34:56:78:9A:BC"
fn address(device: &OwnedObjectPath) -> String {
    device.as_str().rsplit_once("dev_").map(|d| d.1.replace('_', ":")).unwrap_or_default()
}

// ------------------------------------------------------------------ the RFCOMM service

struct Profile {
    tx: mpsc::UnboundedSender<(BtStream, String)>,
}

#[interface(name = "org.bluez.Profile1")]
impl Profile {
    fn release(&self) {}
    fn new_connection(&self, device: OwnedObjectPath, fd: zbus::zvariant::OwnedFd, _options: Props) -> zbus::fdo::Result<()> {
        let peer = address(&device);
        let stream = BtStream::new(OwnedFd::from(fd)).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        tracing::info!(%peer, "Bluetooth connection");
        let _ = self.tx.send((stream, peer));
        Ok(())
    }
    fn request_disconnection(&self, _device: OwnedObjectPath) {}
}

/// The Bluetooth Classic service phones call, for as long as this is held. Running links outlive it.
pub struct RfcommServer {
    _bus: Connection,
    _doorman: Task,
    _reachable: Option<Reachable>,
}

/// Offer `uuid`; accepted links arrive on `tx` with the caller's address. No pairing: Nearby has its own
/// encryption and checks the code instead.
pub async fn serve(uuid: [u8; 16], name: &str, tx: mpsc::UnboundedSender<(BtStream, String)>) -> Result<RfcommServer> {
    let bus = system_bus().await?;
    patient("Bluetooth service", bus.object_server().at(PROFILE_PATH, Profile { tx })).await?;
    let manager = patient("Bluetooth service", Proxy::new(&bus, BLUEZ, "/org/bluez", "org.bluez.ProfileManager1")).await?;
    let options: HashMap<&str, Value> = HashMap::from([
        ("Name", name.into()),
        ("Role", "server".into()),
        ("Channel", 0u16.into()), // any free one
        ("RequireAuthentication", false.into()),
        ("RequireAuthorization", false.into()),
        ("AutoConnect", false.into()),
    ]);
    patient::<()>("Bluetooth service", manager.call("RegisterProfile", &(ObjectPath::try_from(PROFILE_PATH)?, uuid128(uuid), options))).await?;
    let doorman = match doorman(&bus).await {
        Ok(t) => t,
        Err(e) => {
            // phones that were paired with this PC can still connect
            tracing::warn!("can't answer Bluetooth's security question: {e:#}");
            Task(tokio::spawn(async {}))
        }
    };
    let reachable = match Reachable::start(&bus).await {
        Ok(r) => Some(r),
        Err(e) => {
            tracing::warn!("phones may only reach this PC while its Bluetooth settings are open: {e:#}");
            None
        }
    };
    Ok(RfcommServer { _bus: bus, _doorman: doorman, _reachable: reachable })
}

// ------------------------------------------------------------------ taking calls at all

/// BlueZ turns calls from devices it hasn't met away, except while the PC is discoverable (which GNOME does
/// for as long as its Bluetooth settings are open, and takes back when they close). While this is held the
/// adapter is `Connectable`; it doesn't make the PC show up anywhere. Put back afterwards.
struct Reachable {
    adapter: OwnedObjectPath,
    ours: Arc<AtomicBool>,
    task: Option<Task>,
}

impl Reachable {
    async fn start(bus: &Connection) -> Result<Self> {
        let adapter = find_adapter(bus).await?.path;
        let hci = patient("adapter", Proxy::new(bus, BLUEZ, adapter.clone(), ADAPTER)).await?;
        let rule = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(BLUEZ)?.interface(PROPERTIES)?.member("PropertiesChanged")?.arg(0, ADAPTER)?.build();
        let mut changed = patient("adapter", zbus::MessageStream::for_match_rule(rule, bus, None)).await?;
        let ours = Arc::new(AtomicBool::new(false));
        if !patient("connectable", hci.get_property::<bool>("Connectable")).await? {
            tokio::time::timeout(PATIENCE, hci.set_property("Connectable", true)).await.context("connectable")?.context("connectable")?;
            ours.store(true, Ordering::Relaxed);
            note(true);
        } else if noted() {
            ours.store(true, Ordering::Relaxed); // on since a Drift that was cut short
        }
        let mine = ours.clone();
        let hci: Proxy<'static> = hci;
        let task = tokio::spawn(async move {
            while let Some(m) = changed.next().await {
                let off = m.ok().and_then(|m| m.body().deserialize::<(String, Props, Vec<String>)>().ok()).is_some_and(|c| get(&c.1, "Connectable") == Some(false));
                if off {
                    tokio::time::sleep(Duration::from_millis(300)).await; // whoever did it isn't done yet
                    if let Err(e) = hci.set_property("Connectable", true).await {
                        tracing::debug!("connectable: {e}"); // switched off: a new service starts when it's back
                    }
                    mine.store(true, Ordering::Relaxed);
                }
            }
        });
        Ok(Reachable { adapter, ours, task: Some(Task(task)) })
    }
}

/// A Drift that ends without a chance to tidy up (the desktop crashed, it was killed) leaves the adapter
/// connectable. This note says that was us, so the next one puts it back. Good until the next boot.
fn note_file() -> Option<(std::path::PathBuf, String)> {
    // Flatpak sets it too, to the usual place
    if std::env::var("DBUS_SYSTEM_BUS_ADDRESS").is_ok_and(|a| !a.contains("/run/dbus/system_bus_socket")) {
        return None; // a pretend BlueZ
    }
    let boot = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let cache = std::env::var_os("XDG_CACHE_HOME").map(Into::into).or_else(|| Some(std::path::PathBuf::from(std::env::var_os("HOME")?).join(".cache")))?;
    Some((cache.join("drift-connectable"), boot))
}

fn note(on: bool) {
    if let Some((file, boot)) = note_file() {
        let _ = if on { std::fs::write(file, boot) } else { std::fs::remove_file(file) };
    }
}

fn noted() -> bool {
    note_file().is_some_and(|(file, boot)| std::fs::read_to_string(file).is_ok_and(|b| b == boot))
}

impl Drop for Reachable {
    fn drop(&mut self) {
        self.task.take();
        if !self.ours.load(Ordering::Relaxed) {
            return;
        }
        // On a thread of its own and waited for: this also runs while the program (and its runtime) ends.
        let adapter = self.adapter.clone();
        let undo = async move {
            let bus = Connection::system().await?;
            let hci = Proxy::new(&bus, BLUEZ, adapter, ADAPTER).await?;
            // discoverable now: someone opened the Bluetooth settings, which need it on
            while !hci.get_property::<bool>("Discoverable").await? && hci.set_property("Connectable", false).await.is_err() {
                tokio::time::sleep(Duration::from_millis(100)).await; // "Busy": still taking our adverts down
            }
            zbus::Result::Ok(())
        };
        let thread = std::thread::spawn(move || -> Result<()> {
            let rt = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
            rt.block_on(async { tokio::time::timeout(Duration::from_secs(3), undo).await })??;
            Ok(())
        });
        match thread.join() {
            Ok(Ok(())) => note(false),
            Ok(Err(e)) => tracing::warn!("the adapter stays connectable: {e:#}"),
            Err(_) => tracing::warn!("the adapter stays connectable"),
        }
    }
}

// ------------------------------------------------------------------ who answers "may it connect?"
//
// A phone secures even a link without pairing: a silent key exchange nobody compares codes for ("just
// works"), kept for that link only. Windows and Android agree to it by themselves; BlueZ asks the desktop's
// pairing agent, which waits for a person, and the phone gives up. So while Drift is visible it answers that
// one question itself: for a few seconds after a device this PC isn't paired with connects. Anything else
// (comparing codes, PINs) is real pairing: Drift refuses and steps aside, so the desktop gets the next try.

const AGENT_PATH: &str = "/io/github/dan_el_7/Drift/agent";
/// From the connection to the question takes a phone about 0.4 s.
const DOOR_OPEN: Duration = Duration::from_secs(6);
/// After a real pairing attempt, how long the desktop keeps the door.
const ASIDE: Duration = Duration::from_secs(120);

struct Agent {
    /// The devices that just connected.
    guests: Arc<Mutex<Vec<OwnedObjectPath>>>,
    /// Someone wants to pair for real.
    real_pairing: mpsc::UnboundedSender<()>,
}

impl Agent {
    fn not_ours<T>(&self) -> zbus::fdo::Result<T> {
        tracing::info!("a real pairing request: leaving it to the desktop");
        let _ = self.real_pairing.send(());
        Err(zbus::fdo::Error::AccessDenied("pair from the system's Bluetooth settings".into()))
    }
}

#[interface(name = "org.bluez.Agent1")]
impl Agent {
    fn release(&self) {}
    fn cancel(&self) {}
    fn request_authorization(&self, device: OwnedObjectPath) -> zbus::fdo::Result<()> {
        let ok = self.guests.lock().unwrap().contains(&device);
        tracing::info!(device = device.as_str(), ok, "link security without pairing");
        if ok { Ok(()) } else { Err(zbus::fdo::Error::AccessDenied("not expected".into())) }
    }
    fn authorize_service(&self, _device: OwnedObjectPath, _uuid: String) -> zbus::fdo::Result<()> {
        Err(zbus::fdo::Error::AccessDenied("only Drift's own service".into())) // ours never asks
    }
    fn request_confirmation(&self, _device: OwnedObjectPath, _passkey: u32) -> zbus::fdo::Result<()> {
        self.not_ours()
    }
    fn request_passkey(&self, _device: OwnedObjectPath) -> zbus::fdo::Result<u32> {
        self.not_ours()
    }
    fn request_pin_code(&self, _device: OwnedObjectPath) -> zbus::fdo::Result<String> {
        self.not_ours()
    }
    fn display_pin_code(&self, _device: OwnedObjectPath, _pin: String) -> zbus::fdo::Result<()> {
        self.not_ours()
    }
    fn display_passkey(&self, _device: OwnedObjectPath, _passkey: u32, _entered: u16) {}
}

async fn doorman(bus: &Connection) -> Result<Task> {
    let guests: Arc<Mutex<Vec<OwnedObjectPath>>> = Arc::default();
    let (real_pairing, mut pairing) = mpsc::unbounded_channel();
    patient("agent", bus.object_server().at(AGENT_PATH, Agent { guests: guests.clone(), real_pairing })).await?;
    let manager = patient("agent", Proxy::new(bus, BLUEZ, "/org/bluez", "org.bluez.AgentManager1")).await?;
    let path = ObjectPath::try_from(AGENT_PATH)?;
    // the same abilities as a desktop's agent: BlueZ tells other devices what the one in charge can do
    let register = (path.clone(), "DisplayYesNo");
    patient::<()>("agent", manager.call("RegisterAgent", &register)).await?;
    let signal = |interface: &'static str, member: &'static str| -> zbus::Result<_> { Ok(MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(BLUEZ)?.interface(interface)?.member(member)?) };
    let mut added = patient("agent", zbus::MessageStream::for_match_rule(signal(OBJECTS, "InterfacesAdded")?.build(), bus, None)).await?;
    let mut changed = patient("agent", zbus::MessageStream::for_match_rule(signal(PROPERTIES, "PropertiesChanged")?.arg(0, DEVICE)?.build(), bus, None)).await?;
    let bus = bus.clone();
    let task = async move {
        let mut in_charge_until: Option<tokio::time::Instant> = None;
        let mut aside_until = tokio::time::Instant::now();
        let mut let_in: Vec<OwnedObjectPath> = vec![];
        loop {
            let now = tokio::time::Instant::now();
            let wait = in_charge_until.unwrap_or(now + Duration::from_secs(3600));
            let news = tokio::select! {
                Some(Ok(m)) = added.next() => m.body().deserialize::<(OwnedObjectPath, HashMap<String, Props>)>().ok().and_then(|(p, mut i)| Some((p, i.remove(DEVICE)?))),
                Some(Ok(m)) = changed.next() => m.header().path().map(|p| OwnedObjectPath::from(p.to_owned())).zip(m.body().deserialize::<(String, Props, Vec<String>)>().ok().map(|c| c.1)),
                Some(()) = pairing.recv() => {
                    aside_until = now + ASIDE;
                    in_charge_until = Some(now);
                    None
                }
                _ = tokio::time::sleep_until(wait) => None,
                else => break,
            };
            if in_charge_until.is_some_and(|t| t <= tokio::time::Instant::now()) {
                // leaving is how to hand the question back to the agent before us
                in_charge_until = None;
                guests.lock().unwrap().clear();
                let _ = manager.call::<_, _, ()>("UnregisterAgent", &(&path,)).await;
                let _ = manager.call::<_, _, ()>("RegisterAgent", &register).await;
            }
            let Some((device, props)) = news else { continue };
            // the link's key isn't meant to be kept: nobody gets paired through this door
            if get(&props, "Bonded") == Some(true) && let_in.contains(&device) {
                tracing::warn!(device = device.as_str(), "it paired without anyone agreeing to it here: forgetting it");
                if let Some(adapter) = device.as_str().rsplit_once('/').map(|a| a.0.to_string())
                    && let Ok(p) = Proxy::new(&bus, BLUEZ, adapter, ADAPTER).await
                {
                    let _ = p.call::<_, _, ()>("RemoveDevice", &(&device,)).await;
                }
            }
            if get(&props, "Connected") == Some(true) && tokio::time::Instant::now() >= aside_until {
                // first be there, then look who it is: the question comes quickly
                guests.lock().unwrap().push(device.clone());
                let _ = manager.call::<_, _, ()>("RequestDefaultAgent", &(&path,)).await;
                in_charge_until = Some(tokio::time::Instant::now() + DOOR_OPEN);
                let paired = match Proxy::new(&bus, BLUEZ, device.clone(), DEVICE).await {
                    Ok(p) => p.get_property::<bool>("Paired").await.unwrap_or(false),
                    Err(_) => false,
                };
                if paired {
                    let mut g = guests.lock().unwrap();
                    g.retain(|d| *d != device);
                    if g.is_empty() {
                        in_charge_until = Some(tokio::time::Instant::now());
                    }
                } else {
                    let_in.retain(|d| *d != device);
                    let_in.push(device);
                    if let_in.len() > 32 {
                        let_in.remove(0);
                    }
                }
            }
        }
    };
    Ok(Task(tokio::spawn(task)))
}

// ------------------------------------------------------------------ scanning

/// Listening for adverts for as long as this is held.
pub struct Scanner {
    _bus: Connection,
    _task: Task,
}

/// Hand every piece of service data heard under `uuid` to `seen`.
pub async fn scan(uuid: u16, seen: impl Fn(Vec<u8>) + Send + 'static) -> Result<Scanner> {
    let bus = system_bus().await?;
    let adapter = find_adapter(&bus).await?;
    let signal = |interface: &'static str, member: &'static str| -> zbus::Result<_> { Ok(MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(BLUEZ)?.interface(interface)?.member(member)?) };
    // before the scan starts, or the first ones are missed
    let mut added = patient("scan", zbus::MessageStream::for_match_rule(signal(OBJECTS, "InterfacesAdded")?.build(), &bus, None)).await?;
    let mut changed = patient("scan", zbus::MessageStream::for_match_rule(signal(PROPERTIES, "PropertiesChanged")?.arg(0, DEVICE)?.build(), &bus, None)).await?;
    let hci = patient("scan", Proxy::new(&bus, BLUEZ, adapter.path, ADAPTER)).await?;
    // LE only: a Classic inquiry would take airtime from headphones. Repeats: that's how we know it's still there.
    let filter: HashMap<&str, Value> = HashMap::from([("Transport", "le".into()), ("DuplicateData", true.into())]);
    patient::<()>("scan", hci.call("SetDiscoveryFilter", &(filter,))).await?;
    patient::<()>("scan", hci.call("StartDiscovery", &())).await?;
    let key = uuid16(uuid);
    let task = tokio::spawn(async move {
        loop {
            let props = tokio::select! {
                Some(Ok(m)) = added.next() => m.body().deserialize::<(OwnedObjectPath, HashMap<String, Props>)>().ok().and_then(|(_, mut i)| i.remove(DEVICE)),
                Some(Ok(m)) = changed.next() => m.body().deserialize::<(String, Props, Vec<String>)>().ok().map(|c| c.1),
                else => break,
            };
            let data = props.and_then(|p| get::<HashMap<String, OwnedValue>>(&p, "ServiceData")).and_then(|d| get::<Vec<u8>>(&d, &key));
            if let Some(d) = data {
                seen(d);
            }
        }
    });
    Ok(Scanner { _bus: bus, _task: Task(task) })
}
