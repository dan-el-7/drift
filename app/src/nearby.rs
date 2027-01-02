//! Sending side for the UI: a live list of nearby receivers and `send`.
//!
//! Discovery wakes Android receivers with the fast-init beacon, then merges
//! what they advertise over BLE (named adverts carry the Bluetooth address)
//! and mDNS (open networks). Each receiver gets one entry; it is reported lost
//! when nothing has been heard from it for a while.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use drift_core::ble;
use drift_core::endpoint::{DeviceType, EndpointInfo};
use drift_net::send::{SendEvent, SendItem};
use drift_net::{Health, LocalIdentity, Platform};
use tokio::sync::mpsc;

/// Platforms whose Bluetooth lives outside Rust (Android: the app scans and connects in Kotlin).
/// `feed_ble` takes 0xFEF3 service data heard while discovering; the connector opens an RFCOMM
/// link (address MSB first, service UUID) and hands back a stream bridged to it.
pub type BtConnector = Arc<
    dyn Fn([u8; 6], [u8; 16]) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<tokio::net::TcpStream>> + Send>> + Send + Sync,
>;
static BT_CONNECTOR: std::sync::RwLock<Option<BtConnector>> = std::sync::RwLock::new(None);
/// The same for a BLE channel: the address its advert came from, and the channel's number (PSM).
pub type ChannelConnector = Arc<
    dyn Fn([u8; 6], u16) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<tokio::net::TcpStream>> + Send>> + Send + Sync,
>;
static CHANNEL_CONNECTOR: std::sync::RwLock<Option<ChannelConnector>> = std::sync::RwLock::new(None);
static BLE_FEED: std::sync::Mutex<Option<mpsc::UnboundedSender<(Vec<u8>, Option<[u8; 6]>)>>> = std::sync::Mutex::new(None);

pub fn set_bt_connector(c: Option<BtConnector>) {
    *BT_CONNECTOR.write().unwrap() = c;
}

pub fn set_channel_connector(c: Option<ChannelConnector>) {
    *CHANNEL_CONNECTOR.write().unwrap() = c;
}

/// BLE service data (0xFEF3) seen by the platform's own scanner, and the address it came from if the
/// platform can connect back to it; used while `discover` runs.
pub fn feed_ble(data: Vec<u8>, from: Option<[u8; 6]>) {
    if let Some(tx) = BLE_FEED.lock().unwrap().as_ref() {
        let _ = tx.send((data, from));
    }
}

/// How to reach a receiver.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Route {
    /// Bluetooth Classic RFCOMM (address MSB first). Works anywhere.
    Bluetooth { mac: [u8; 6] },
    /// TCP on the shared network (found via mDNS).
    Lan { addr: SocketAddr },
    /// A BLE channel named in its advert (Drift on Linux): up in half a second, where Bluetooth Classic
    /// often doesn't answer or fails its encryption.
    BleChannel { addr: [u8; 6], psm: u16 },
    /// A trusted Drift phone, on Drift's own RFCOMM service. Android can't advertise its Bluetooth
    /// address, so we know it from when it last connected to us (trust::Store keeps it).
    DriftBluetooth { mac: [u8; 6] },
}

impl Route {
    /// Which to try first.
    fn rank(&self) -> u8 {
        match self {
            // left up by the last share and about to close: rather not start on it
            Route::Lan { addr: SocketAddr::V4(a) } if drift_net::upgrade::on_direct_link(*a.ip()) => 2,
            Route::Lan { .. } => 0,
            Route::BleChannel { .. } => 1,
            Route::Bluetooth { .. } | Route::DriftBluetooth { .. } => 3,
        }
    }
}

/// RFCOMM service of the Drift companion (not "NearbySharing": Google's Quick Share owns that one
/// on the phone).
pub const DRIFT_BT_SERVICE: &str = "DriftSharing";

/// Recognises trusted Drift devices from their advert's presence hint: (name, Bluetooth address).
pub type Resolver = Arc<dyn Fn(&EndpointInfo) -> Option<(String, Option<[u8; 6]>)> + Send + Sync>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NearbyDevice {
    /// Nearby endpoint id; stable for one advertising session.
    pub endpoint_id: String,
    pub name: String,
    pub device_type: DeviceType,
    /// Preferred first (LAN when available: no Bluetooth bootstrap needed).
    pub routes: Vec<Route>,
    /// It runs Drift (its endpoint info carries the Drift tag): trust and Drift-only paths apply.
    pub drift: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NearbyEvent {
    Found(NearbyDevice),
    Updated(NearbyDevice),
    Lost { endpoint_id: String },
}

const LOST_AFTER: Duration = Duration::from_secs(15);

/// Merges sightings into device entries; pure, unit-tested.
#[derive(Default)]
pub struct Roster {
    devices: HashMap<String, (NearbyDevice, Instant)>,
}

impl Roster {
    pub fn sighting(&mut self, endpoint_id: String, info: &EndpointInfo, route: Route, now: Instant) -> Option<NearbyEvent> {
        let name = info.name.clone()?; // hidden (contacts-only) receivers can't be targeted
        match self.devices.get_mut(&endpoint_id) {
            Some((dev, seen)) => {
                *seen = now;
                if dev.routes.contains(&route) {
                    return None;
                }
                if matches!(route, Route::BleChannel { .. }) {
                    dev.routes.retain(|r| !matches!(r, Route::BleChannel { .. })); // it moved
                }
                dev.routes.push(route);
                dev.routes.sort_by_key(Route::rank);
                Some(NearbyEvent::Updated(dev.clone()))
            }
            None => {
                let dev = NearbyDevice { endpoint_id: endpoint_id.clone(), name, device_type: info.device_type, routes: vec![route], drift: info.drift_version().is_some() };
                self.devices.insert(endpoint_id, (dev.clone(), now));
                Some(NearbyEvent::Found(dev))
            }
        }
    }

    pub fn expire(&mut self, now: Instant) -> Vec<NearbyEvent> {
        let gone: Vec<String> =
            self.devices.iter().filter(|(_, (_, seen))| now.duration_since(*seen) >= LOST_AFTER).map(|(k, _)| k.clone()).collect();
        gone.into_iter()
            .map(|k| {
                self.devices.remove(&k);
                NearbyEvent::Lost { endpoint_id: k }
            })
            .collect()
    }
}

/// Diagnostic: act as on a network that blocks mDNS (campus, office), so Bluetooth has to do it all.
/// Only in builds with the `diag` feature, never in a release.
pub fn no_mdns() -> bool {
    cfg!(feature = "diag") && std::env::var_os("DRIFT_NO_MDNS").is_some()
}

/// Keeps discovery (beacon, scanners, mDNS browse) running while held.
pub struct Discovery {
    _task: tokio::task::JoinHandle<()>,
    _mdns: mdns_sd::ServiceDaemon,
    #[cfg(windows)]
    _win: (Option<drift_platform_win::bt::BlePublisher>, Option<drift_platform_win::scan::BleScanner>),
    /// Holds the scanner and the beacon.
    #[cfg(target_os = "linux")]
    bluetooth: tokio::task::JoinHandle<()>,
}

impl Drop for Discovery {
    fn drop(&mut self) {
        self._task.abort();
        let _ = self._mdns.shutdown();
        #[cfg(target_os = "linux")]
        self.bluetooth.abort();
        #[cfg(not(windows))]
        BLE_FEED.lock().unwrap().take();
    }
}

fn mdns_endpoint_id(instance: &str) -> Option<String> {
    use base64::Engine;
    let label = instance.split('.').next()?;
    let raw = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(label).ok()?;
    (raw.len() >= 5 && raw[0] == 0x23).then(|| String::from_utf8_lossy(&raw[1..5]).into_owned())
}

pub fn discover() -> Result<(Discovery, mpsc::UnboundedReceiver<NearbyEvent>)> {
    discover_with(None)
}

#[cfg(windows)]
fn start_bluetooth<S, B>(scanner: impl FnOnce() -> Result<S>, beacon: impl FnOnce() -> Result<B>) -> (Option<B>, Option<S>) {
    let scanner = scanner().inspect_err(|e| tracing::warn!("BLE scanning unavailable; mDNS discovery continues: {e:#}")).ok();
    let beacon = beacon().inspect_err(|e| tracing::warn!("BLE wake beacon unavailable; discovery continues: {e:#}")).ok();
    (beacon, scanner)
}

/// `discover`, also finding trusted Drift phones (no address in their advert) via `resolver`.
pub fn discover_with(resolver: Option<Resolver>) -> Result<(Discovery, mpsc::UnboundedReceiver<NearbyEvent>)> {
    let (out_tx, out_rx) = mpsc::unbounded_channel();
    let mdns = mdns_sd::ServiceDaemon::new()?;
    let mdns_rx = mdns.browse(drift_core::endpoint::SERVICE_TYPE)?;

    #[cfg(windows)]
    let (win, mut ble_rx) = {
        use drift_platform_win::{bt, scan};
        let (tx, rx) = mpsc::unbounded_channel();
        static UUIDS: [u16; 1] = [ble::COPRESENCE_UUID16];
        let win = start_bluetooth(
            || scan::scan_ble(&UUIDS, tx),
            || bt::start_ble(ble::FAST_INIT_UUID16, &ble::fast_init_beacon(ble::FastInitType::Notify, true), false),
        );
        (win, rx)
    };
    #[cfg(not(windows))]
    let mut ble_rx = {
        let (tx, rx) = mpsc::unbounded_channel();
        *BLE_FEED.lock().unwrap() = Some(tx);
        rx
    };

    #[cfg(target_os = "linux")]
    let bluetooth = tokio::spawn(async {
        use drift_platform_linux::bluez;
        // listening first: the beacon makes phones answer
        let scanner = bluez::scan(ble::COPRESENCE_UUID16, |d| feed_ble(d, None)).await;
        let _scanner = scanner.inspect_err(|e| tracing::warn!("BLE scanning unavailable; mDNS discovery continues: {e:#}"));
        let _place = bluez::take_spare().await;
        let beacon = bluez::advertise(ble::FAST_INIT_UUID16, &ble::fast_init_beacon(ble::FastInitType::Notify, true), false).await;
        let _beacon = beacon.inspect_err(|e| tracing::warn!("BLE wake beacon unavailable; discovery continues: {e:#}"));
        std::future::pending::<()>().await
    });

    let task = tokio::spawn(async move {
        let mut roster = Roster::default();
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tokio::select! {
                _ = tick.tick() => {
                    while let Ok(ev) = mdns_rx.try_recv() {
                        if no_mdns() { continue; }
                        if let mdns_sd::ServiceEvent::ServiceResolved(i) = ev {
                            let Some(eid) = mdns_endpoint_id(i.get_fullname()) else { continue };
                            let Some(mut info) = i.get_property_val_str("n").and_then(|n| {
                                use base64::Engine;
                                base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(n).ok()
                            }).and_then(|b| EndpointInfo::decode(&b).ok()) else { continue };
                            // visible to trusted devices only: no name, a hint those devices recognise
                            if info.name.is_none() {
                                info.name = resolver.as_ref().and_then(|r| r(&info)).map(|(name, _)| name);
                            }
                            for ip in i.get_addresses_v4() {
                                let route = Route::Lan { addr: SocketAddr::new(ip.into(), i.get_port()) };
                                if let Some(e) = roster.sighting(eid.clone(), &info, route, Instant::now()) { let _ = out_tx.send(e); }
                            }
                        }
                    }
                    for e in roster.expire(Instant::now()) { let _ = out_tx.send(e); }
                }
                Some(seen) = ble_rx.recv() => {
                    #[cfg(windows)]
                    let (drift_platform_win::scan::Seen::Ble { data, .. }, from) = (seen, None::<[u8; 6]>) else { continue };
                    #[cfg(not(windows))]
                    let (data, from) = seen;
                    let Ok(d) = ble::parse_advertisement(&data) else { continue };
                    let Ok(mut info) = EndpointInfo::decode(&d.endpoint_info) else { continue };
                    let eid = String::from_utf8_lossy(&d.endpoint_id).into_owned();
                    let channel = d.psm.zip(from).map(|(psm, addr)| Route::BleChannel { addr, psm });
                    let route = match (d.bt_mac, channel) {
                        (_, Some(channel)) => {
                            // visible to trusted devices only: no name, a hint those devices recognise
                            if info.name.is_none() {
                                info.name = resolver.as_ref().and_then(|r| r(&info)).map(|(name, _)| name);
                            }
                            channel
                        }
                        (Some(mac), None) => Route::Bluetooth { mac },
                        (None, None) => {
                            // a trusted Drift phone: nameless, addressless advert with our hint
                            let Some((name, Some(mac))) = resolver.as_ref().and_then(|r| r(&info)) else { continue };
                            info.name = Some(name);
                            // a PC takes Drift on Quick Share's own service, a phone on Drift's
                            if info.device_type == DeviceType::Laptop { Route::Bluetooth { mac } } else { Route::DriftBluetooth { mac } }
                        }
                    };
                    if let Some(e) = roster.sighting(eid, &info, route, Instant::now()) { let _ = out_tx.send(e); }
                }
            }
        }
    });

    Ok((
        Discovery {
            _task: task,
            _mdns: mdns,
            #[cfg(windows)]
            _win: win,
            #[cfg(target_os = "linux")]
            bluetooth,
        },
        out_rx,
    ))
}

/// One Bluetooth link at a time per device: a second one to the same service is refused within 0.2 s
/// (and left the first share in trouble). A send waits here for its turn.
static BT_TURNS: std::sync::Mutex<Option<HashMap<[u8; 6], Arc<tokio::sync::Semaphore>>>> = std::sync::Mutex::new(None);

async fn bt_turn(mac: [u8; 6], events: &mpsc::UnboundedSender<SendEvent>) -> Option<Arc<tokio::sync::OwnedSemaphorePermit>> {
    let turns = BT_TURNS.lock().unwrap().get_or_insert_default().entry(mac).or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(1))).clone();
    if let Ok(p) = turns.clone().try_acquire_owned() {
        return Some(Arc::new(p));
    }
    tracing::info!("another send is using the Bluetooth link to this device; waiting for it");
    let _ = events.send(SendEvent::Queued);
    turns.acquire_owned().await.ok().map(Arc::new)
}

#[cfg(windows)]
async fn open_bt(mac: [u8; 6], service: &'static str, turn: Option<Arc<tokio::sync::OwnedSemaphorePermit>>) -> Result<tokio::io::DuplexStream> {
    use drift_platform_win::bt;
    let mut a = [0u8; 8];
    a[2..].copy_from_slice(&mac);
    let addr = u64::from_be_bytes(a);
    // Windows can't abandon a connect half way. A cancelled send leaves it running for some seconds, so it
    // keeps the turn until it's over: the next send met "only one usage of each socket address".
    bt::bridge(tokio::task::spawn_blocking(move || {
        let r = bt::connect_rfcomm_blocking(addr, ble::name_uuid(service));
        drop(turn);
        r
    }).await??)
}

#[cfg(target_os = "linux")]
async fn open_bt(mac: [u8; 6], service: &'static str, turn: Option<Arc<tokio::sync::OwnedSemaphorePermit>>) -> Result<drift_platform_linux::rfcomm::BtStream> {
    use drift_platform_linux::rfcomm;
    // As on Windows, a call can't be taken back half way: a cancelled one keeps its turn until it's over.
    let fd = tokio::task::spawn_blocking(move || {
        let r = rfcomm::call_blocking(mac, ble::name_uuid(service));
        drop(turn);
        r
    })
    .await??;
    Ok(rfcomm::BtStream::new(fd)?)
}

#[cfg(not(any(windows, target_os = "linux")))]
async fn open_bt(mac: [u8; 6], service: &'static str, _turn: Option<Arc<tokio::sync::OwnedSemaphorePermit>>) -> Result<tokio::net::TcpStream> {
    let connector = BT_CONNECTOR.read().unwrap().clone();
    match connector {
        Some(c) => c(mac, ble::name_uuid(service)).await,
        None => bail!("Bluetooth sending not implemented on this platform"),
    }
}

/// Open a BLE channel and get through its greeting.
#[cfg(target_os = "android")]
async fn open_channel(addr: [u8; 6], psm: u16) -> Result<tokio::io::DuplexStream> {
    let connector = CHANNEL_CONNECTOR.read().unwrap().clone();
    let Some(c) = connector else { bail!("no BLE channels on this platform") };
    let hello = async { crate::ble_socket::connect(c(addr, psm).await?, ble::service_id_hash(crate::SERVICE_ID)).await };
    tokio::time::timeout(Duration::from_secs(8), hello).await.map_err(|_| anyhow::anyhow!("the BLE channel didn't answer"))?
}

/// A radio that's busy (its own Wi-Fi, other scans) can miss the first call altogether.
async fn open_channel_twice(addr: [u8; 6], psm: u16) -> Result<tokio::io::DuplexStream> {
    match open_channel(addr, psm).await {
        Err(e) if cfg!(target_os = "android") => {
            tracing::info!("trying the BLE channel again: {e:#}");
            open_channel(addr, psm).await
        }
        r => r,
    }
}

#[cfg(not(target_os = "android"))]
async fn open_channel(_addr: [u8; 6], _psm: u16) -> Result<tokio::io::DuplexStream> {
    bail!("no BLE channels on this platform")
}

/// Marks an error where the other device answered but turned the link down each time. (One that doesn't
/// answer at all takes ~5 s to fail each time: its Bluetooth is stuck, F8.)
pub const BT_REFUSED: &str = "Bluetooth link refused";

/// `open_bt`, up to three times. A quick refusal: the device is still closing its last link. No answer
/// (5 s): often just missed, a radio that has been busy with Wi-Fi answers the next call.
async fn connect_bt(mac: [u8; 6], service: &'static str, turn: &Option<Arc<tokio::sync::OwnedSemaphorePermit>>) -> Result<impl tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static> {
    let mut refused = 0;
    let mut tries = 0;
    loop {
        let t = Instant::now();
        let e = match open_bt(mac, service, turn.clone()).await {
            Ok(s) => return Ok(s),
            Err(e) => e,
        };
        tries += 1;
        let quick = t.elapsed() < Duration::from_millis(1500);
        refused += quick as u32;
        if tries == 3 {
            return Err(if refused == tries { e.context(BT_REFUSED) } else { e });
        }
        tracing::info!(tries, took = ?t.elapsed(), "Bluetooth didn't connect, trying again: {e:#}");
        tokio::time::sleep(Duration::from_millis(if quick { 1200 } else { 300 })).await;
    }
}

/// Send `paths` to `device`, trying its routes in order. `pin_tx` gets the PIN and the
/// route that connected; events report acceptance, medium changes, progress and the outcome.
pub async fn send(
    device: &NearbyDevice,
    paths: Vec<PathBuf>,
    local: LocalIdentity,
    our_name: &str,
    platform: Arc<dyn Platform>,
    health: Arc<Health>,
    allowed: Option<Vec<drift_net::Rung>>,
    pin_tx: tokio::sync::oneshot::Sender<(String, Route)>,
    events: mpsc::UnboundedSender<SendEvent>,
    cancel: Option<Arc<tokio::sync::Notify>>,
) -> Result<()> {
    let items = drift_net::send::expand(&paths)?;
    send_items(device, items, vec![], local, our_name, platform, health, allowed, pin_tx, events, cancel).await
}

/// `send`, plus links/text.
pub async fn send_items(
    device: &NearbyDevice,
    items: Vec<SendItem>,
    texts: Vec<drift_core::send::OutgoingText>,
    local: LocalIdentity,
    our_name: &str,
    platform: Arc<dyn Platform>,
    health: Arc<Health>,
    allowed: Option<Vec<drift_net::Rung>>,
    pin_tx: tokio::sync::oneshot::Sender<(String, Route)>,
    events: mpsc::UnboundedSender<SendEvent>,
    cancel: Option<Arc<tokio::sync::Notify>>,
) -> Result<()> {
    let info = EndpointInfo::new_drift(our_name, crate::DEVICE_TYPE).encode();
    let mut offer = drift_net::send::default_offer();
    if cfg!(target_os = "linux") && !platform.can_join().await {
        offer.retain(|m| *m != drift_core::proto::connections::connection_request_frame::Medium::WifiDirect); // or a phone hosts a group for nobody
    }
    let mut last_err = None;
    let wifi_only = local.mode.unwrap_or_else(drift_net::mode::ours) == drift_net::mode::Mode::WifiOnly;
    for route in &device.routes {
        // a direct link still warm from the last share looks like a network
        if wifi_only && matches!(route, Route::Lan { addr: SocketAddr::V4(a) } if drift_net::upgrade::on_direct_link(*a.ip())) {
            continue;
        }
        let mut slot = None;
        let connecting = async { match route {
            Route::Lan { addr } => match tokio::time::timeout(Duration::from_secs(5), tokio::net::TcpStream::connect(addr)).await {
                Ok(Ok(sock)) => {
                    let sock = drift_net::channel::Link::new(sock);
                    drift_net::send::connect(sock, &local, &info, &offer).await
                }
                Ok(Err(e)) => Err(e.into()),
                Err(_) => Err(anyhow::anyhow!("LAN connect timed out")),
            },
            Route::BleChannel { addr, psm } => match open_channel_twice(*addr, *psm).await {
                Ok(stream) => drift_net::send::connect(stream, &local, &info, &offer).await,
                Err(e) => Err(e),
            },
            Route::Bluetooth { mac } | Route::DriftBluetooth { mac } => {
                let service = if matches!(route, Route::DriftBluetooth { .. }) { DRIFT_BT_SERVICE } else { crate::SERVICE_ID };
                slot = bt_turn(*mac, &events).await;
                match connect_bt(*mac, service, &slot).await {
                    Ok(stream) => drift_net::send::connect(stream, &local, &info, &offer).await,
                    Err(e) => Err(e),
                }
            }
        } };
        // cancelled before there was anyone to tell: stop dialling
        let conn = tokio::select! {
            c = connecting => c,
            _ = async { cancel.as_ref().unwrap().notified().await }, if cancel.is_some() => {
                let _ = events.send(SendEvent::Cancelled);
                bail!("cancelled while connecting");
            }
        };
        match conn {
            Ok(mut c) => {
                c.peer_drift = device.drift;
                c.boot_slot = slot;
                c.bootstrap_lan = matches!(route, Route::Lan { .. });
                let _ = pin_tx.send((c.pin(), route.clone()));
                return drift_net::send::run_items(c, &local, items, texts, platform, health, allowed, events, cancel).await;
            }
            Err(e) => {
                tracing::warn!(?route, "route failed: {e:#}");
                last_err = Some(e);
            }
        }
    }
    match last_err {
        Some(e) => Err(e),
        None => bail!("{} has no reachable route", device.name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn bluetooth_startup_failures_are_optional() {
        let unavailable = || Err::<u8, _>(anyhow::anyhow!("Bluetooth unavailable"));
        assert_eq!(start_bluetooth(unavailable, || Ok(2)), (Some(2), None));
        assert_eq!(start_bluetooth(|| Ok(1), unavailable), (None, Some(1)));
        assert_eq!(start_bluetooth(unavailable, unavailable), (None, None));
        assert_eq!(start_bluetooth(|| Ok(1), || Ok(2)), (Some(2), Some(1)));
    }

    fn info(name: Option<&str>) -> EndpointInfo {
        let mut i = EndpointInfo::new_visible(name.unwrap_or("x"), DeviceType::Phone);
        if name.is_none() {
            i.visible = false;
            i.name = None;
        }
        i
    }

    #[test]
    fn found_updated_lost_and_lan_first() {
        let mut r = Roster::default();
        let t0 = Instant::now();
        let bt = Route::Bluetooth { mac: [1, 2, 3, 4, 5, 6] };
        let lan = Route::Lan { addr: "10.0.0.2:1234".parse().unwrap() };
        assert!(matches!(r.sighting("ABCD".into(), &info(Some("Phone")), bt.clone(), t0), Some(NearbyEvent::Found(_))));
        assert_eq!(r.sighting("ABCD".into(), &info(Some("Phone")), bt.clone(), t0), None, "same route again is not news");
        let Some(NearbyEvent::Updated(d)) = r.sighting("ABCD".into(), &info(Some("Phone")), lan.clone(), t0) else { panic!() };
        assert_eq!(d.routes, vec![lan, bt], "LAN preferred");
        assert!(r.expire(t0 + Duration::from_secs(5)).is_empty());
        assert_eq!(r.expire(t0 + LOST_AFTER), vec![NearbyEvent::Lost { endpoint_id: "ABCD".into() }]);
    }

    #[test]
    fn a_ble_channel_comes_before_classic_and_keeps_up_with_its_address() {
        let mut r = Roster::default();
        let t0 = Instant::now();
        let see = |r: &mut Roster, route| r.sighting("ABCD".into(), &info(Some("PC")), route, t0);
        let (bt, lan) = (Route::Bluetooth { mac: [1; 6] }, Route::Lan { addr: "10.0.0.2:1234".parse().unwrap() });
        see(&mut r, bt.clone());
        see(&mut r, Route::BleChannel { addr: [2; 6], psm: 128 });
        see(&mut r, lan.clone());
        let warm = Route::Lan { addr: "192.168.49.1:1234".parse().unwrap() };
        see(&mut r, warm.clone());
        let now = Route::BleChannel { addr: [3; 6], psm: 129 };
        let Some(NearbyEvent::Updated(d)) = see(&mut r, now.clone()) else { panic!() };
        assert_eq!(d.routes, vec![lan, now, warm, bt], "a link left from the last share is only a last resort");
    }

    #[test]
    fn hidden_receivers_are_not_listed() {
        let mut r = Roster::default();
        assert_eq!(r.sighting("HIDE".into(), &info(None), Route::Bluetooth { mac: [0; 6] }, Instant::now()), None);
    }

    #[test]
    fn mdns_instance_decodes_endpoint_id() {
        let name = drift_core::endpoint::mdns_instance_name(b"WXYZ");
        assert_eq!(mdns_endpoint_id(&format!("{name}._FC9F5ED42C8A._tcp.local.")).as_deref(), Some("WXYZ"));
    }

    /// Cancelling while still connecting stops at once, and the UI hears it.
    #[tokio::test]
    async fn cancel_stops_a_send_that_is_still_connecting() {
        // an address nothing answers on (TEST-NET-1): the connect alone would take 5 s
        let device = NearbyDevice { endpoint_id: "GONE".into(), name: "Gone".into(), device_type: DeviceType::Phone, routes: vec![Route::Lan { addr: "192.0.2.1:9".parse().unwrap() }], drift: true };
        let cancel = Arc::new(tokio::sync::Notify::new());
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (pin, _pin) = tokio::sync::oneshot::channel();
        let local = crate::local_identity(*b"TEST");
        let c = cancel.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            c.notify_one();
        });
        let t = Instant::now();
        let r = send_items(&device, vec![], vec![], local, "Test", Arc::new(drift_net::NoPlatform), Arc::new(Health::default()), None, pin, tx, Some(cancel)).await;
        assert!(r.is_err() && t.elapsed() < Duration::from_secs(2), "took {:?}", t.elapsed());
        assert!(matches!(rx.recv().await, Some(SendEvent::Cancelled)));
    }
}
