//! Sending (PC → phone). The phone is the advertiser, so *it* drives the
//! bandwidth upgrade; we act as the BWU client.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use drift_core::payload::{self, BwuEvent};
use drift_core::proto::connections as nc;
use drift_core::resume::{self, Have};
use drift_core::secure;
use drift_core::send::{Action, OutgoingFile, SendSession, State};
use drift_core::ukey2::{ClientHandshake, HandshakeResult, Role};
use prost::Message;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{Semaphore, mpsc};

use crate::channel::{self, BoxRead, BoxWrite, ReaderSwitch, Writer, read_frame, spawn_reader, spawn_writer, write_frame};
use crate::handshake::LocalIdentity;
use crate::health::Health;
use crate::mode::Mode;
use crate::upgrade::{Platform, Rung, Timeouts, Upgrader};

type Medium = nc::connection_request_frame::Medium;
type UpiMedium = nc::bandwidth_upgrade_negotiation_frame::upgrade_path_info::Medium;

const CHUNK: usize = 512 * 1024;
/// Chunk size on the bootstrap link (Bluetooth, ~200 KB/s). Small, so that at
/// most INFLIGHT × this is buffered when an upgrade hands over: everything
/// already written must drain over Bluetooth before the phone switches.
const SLOW_CHUNK: usize = 32 * 1024;
const INFLIGHT: usize = 8;
/// Nothing heard and nothing sent for this long: the link is dead.
const SILENT: Duration = Duration::from_secs(8);
/// The same while the receiver is being asked: nothing else is on the link then, so a keep-alive's answer takes
/// no time; two of them missing is enough.
const WAITING_SILENT: Duration = Duration::from_secs(15);
/// The error for that (the app then asks again on a new connection).
pub const SILENT_WHILE_ASKING: &str = "the link went silent while the receiver was asked";
/// Chunk size on a network link that turns out slow (weak Wi-Fi, ~1 MB/s): 8 queued full-size chunks
/// would hold every control frame back for seconds.
const WEAK_CHUNK: usize = 64 * 1024;

/// One file to send: where it is, and the folder it belongs to on the other side.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendItem {
    pub path: PathBuf,
    /// "Trip/Day 1" for a file inside a folder that was sent; None for a file on its own.
    pub parent: Option<String>,
    pub size: u64,
}

impl SendItem {
    pub fn name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into())
    }
}

/// Folders become the files inside them (all levels, by name), each remembering its folder. Links to
/// other folders aren't followed (they can loop), and empty folders are left out: the protocol only
/// carries files.
pub fn expand(paths: &[PathBuf]) -> std::io::Result<Vec<SendItem>> {
    fn walk(dir: &std::path::Path, parent: &str, out: &mut Vec<SendItem>) {
        let mut entries: Vec<_> = match std::fs::read_dir(dir) {
            Ok(d) => d.flatten().map(|e| e.path()).collect(),
            Err(e) => return tracing::warn!("folder left out, can't read it: {e}"),
        };
        entries.sort();
        for path in entries {
            let Ok(meta) = std::fs::metadata(&path) else {
                tracing::warn!("file left out, can't read it");
                continue;
            };
            if meta.is_file() {
                out.push(SendItem { path, parent: Some(parent.to_owned()), size: meta.len() });
            } else if meta.is_dir() && !std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_symlink()) {
                let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                walk(&path, &format!("{parent}/{name}"), out);
            }
        }
    }
    let mut out = vec![];
    for p in paths {
        let meta = std::fs::metadata(p)?;
        if meta.is_dir() {
            // a drive ("E:\\") has no name of its own
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| p.to_string_lossy().chars().filter(|c| c.is_alphanumeric()).collect());
            walk(p, &name, &mut out);
        } else {
            out.push(SendItem { path: p.clone(), parent: None, size: meta.len() });
        }
    }
    Ok(out)
}

pub struct ConnectedOut {
    pub handshake: HandshakeResult,
    /// The receiver is Drift (from its advertisement); set by the caller, used for trust.
    pub peer_drift: bool,
    /// We reached the receiver over the local network, not Bluetooth (set by the caller). That link
    /// is already fast: file data goes at once (no F16 hold) and an upgrade, if any, happens mid-way.
    pub bootstrap_lan: bool,
    /// Our turn on the Bluetooth link to this device (set by the caller), given up as soon as the share
    /// has left Bluetooth: two devices can only have one such link at a time.
    pub boot_slot: Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
    pub rd: BoxRead,
    pub wr: BoxWrite,
}

impl ConnectedOut {
    pub fn pin(&self) -> String {
        self.handshake.pin()
    }
}

/// Mediums we offer. A receiving phone answers with an UPGRADE_PATH_REQUEST
/// listing the ones we share, so this is what it may ask us to host. Our
/// MediumRole says hotspot *host* only: the PC never joins the phone's hotspot
/// as a station (that would knock it off its own Wi-Fi).
pub fn default_offer() -> Vec<Medium> {
    vec![Medium::WifiHotspot, Medium::WifiDirect, Medium::WifiLan, Medium::Bluetooth]
}

/// Client side of connection setup: ConnectionRequest → UKEY2 → ConnectionResponse.
pub async fn connect<S>(stream: S, local: &LocalIdentity, endpoint_info: &[u8], offer: &[Medium]) -> Result<ConnectedOut>
where
    S: AsyncRead + AsyncWrite + Send + 'static,
{
    let (rd, wr) = tokio::io::split(stream);
    let (mut rd, mut wr): (BoxRead, BoxWrite) = (Box::new(rd), Box::new(wr));
    let step = |what: &'static str| move |_| anyhow!("timed out waiting for {what}");

    let meta = nc::MediumMetadata {
        supports_5_ghz: Some(true),
        // a Drift receiver uses it to see whether we share one network hop (its hotspot / ours)
        ip_address: crate::upgrade::advertised_ip().map(|i| i.octets().to_vec()),
        medium_role: Some(nc::MediumRole {
            support_wifi_direct_group_owner: Some(true),
            support_wifi_direct_group_client: Some(true),
            support_wifi_hotspot_host: Some(true),
            support_wifi_hotspot_client: Some(false),
            ..Default::default()
        }),
        ..Default::default()
    };
    let req = payload::connection_request(&local.endpoint_id_str(), endpoint_info, offer, meta);
    write_frame(&mut wr, &req.encode_to_vec()).await?;

    let (hs, client_init) = ClientHandshake::new();
    write_frame(&mut wr, &client_init).await?;
    let server_init = tokio::time::timeout(Duration::from_secs(15), read_frame(&mut rd)).await.map_err(step("UKEY2 server init"))??;
    let (handshake, client_finish) = hs.handle_server_init(&server_init).context("UKEY2 server init")?;
    write_frame(&mut wr, &client_finish).await?;

    let ours = payload::connection_response_accept(local.os, local.wifi_direct_device_name.as_deref());
    write_frame(&mut wr, &ours.encode_to_vec()).await?;
    let theirs = tokio::time::timeout(Duration::from_secs(30), read_frame(&mut rd)).await.map_err(step("connection response"))??;
    let theirs = nc::OfflineFrame::decode(theirs.as_slice())?;
    let accepted = theirs
        .v1
        .and_then(|v| v.connection_response)
        .and_then(|r| r.response)
        .is_some_and(|r| r == nc::connection_response_frame::ResponseStatus::Accept as i32);
    if !accepted {
        bail!("phone rejected the connection");
    }
    Ok(ConnectedOut { handshake, peer_drift: false, bootstrap_lan: false, boot_slot: None, rd, wr })
}

#[derive(Debug)]
pub enum SendEvent {
    /// The receiver is a Drift device and proved its device key in this session (trust).
    PeerKey(drift_core::trust::PeerKey),
    /// Waiting for the user to accept on the phone.
    WaitingForAccept,
    /// Another send to this device is still using the Bluetooth link; this one starts after it.
    Queued,
    Accepted,
    /// The file at this position is on its way in full (whether it arrived isn't known yet).
    FileSent { index: usize },
    /// A Drift receiver confirmed it saved the file at this position.
    FileSaved { index: usize },
    /// The mode both sides follow in this share.
    Mode(crate::mode::Mode),
    /// The receiver carries on with a share whose link had died; it has this much already.
    Resumed { sent: u64 },
    /// Dual mode: both links are in use (true), or the second one didn't help and was dropped.
    BothLinks(bool),
    MediumChanged { medium: &'static str, setup: Duration },
    Progress { sent: u64, total: u64, bytes_per_sec: f64 },
    Declined(String),
    Cancelled,
    Completed,
}

/// BWU client: connect to the path the phone offered, introduce ourselves.
async fn join_path(
    info: nc::bandwidth_upgrade_negotiation_frame::UpgradePathInfo,
    eid: String,
    platform: Arc<dyn Platform>,
    // Some for a Drift receiver: on Wi-Fi Direct it connects out to us instead (offer_reverse)
    reverse: Option<Writer>,
    lan_limit: Duration,
) -> Result<(BoxRead, BoxWrite, bool, &'static str, Option<crate::upgrade::Guard>)> {
    let medium = info.medium.and_then(|m| UpiMedium::try_from(m).ok());
    let encrypted = !info.supports_disabling_encryption.unwrap_or(false);
    let mut guard = None;
    let (sock, label) = match medium {
        // a Drift PC receiving from the Android companion hosts on its Wi-Fi Direct adapter
        Some(UpiMedium::WifiHotspot) => {
            let (s, g) = crate::upgrade::join_hotspot(&*platform, &info).await?;
            guard = Some(g);
            (s, "Hotspot")
        }
        // a Drift phone receiving hosts a Wi-Fi Direct group; we join it on our P2P adapter
        Some(UpiMedium::WifiDirect) if reverse.is_some() => {
            let (rd, wr, guard) = crate::upgrade::join_group_reverse(&*platform, &info, reverse.as_ref().unwrap(), &eid).await?;
            return Ok((rd, wr, encrypted, Rung::PhoneHosted.label(), Some(guard)));
        }
        Some(UpiMedium::WifiDirect) => {
            let (s, g) = crate::upgrade::join_direct(&*platform, &info).await?;
            guard = Some(g);
            (s, Rung::PhoneHosted.label())
        }
        Some(UpiMedium::WifiLan) => {
            let s = info.wifi_lan_socket.ok_or_else(|| anyhow!("no WIFI_LAN socket"))?;
            let addr = crate::upgrade::offered_address(s.ip_address.as_deref(), s.wifi_port)?;
            if crate::upgrade::local_ip_towards(addr.0).is_ok_and(crate::upgrade::on_mobile_data) {
                bail!("not on the receiver's network (only mobile data here)"); // don't wait out a timeout
            }
            let s = tokio::time::timeout(lan_limit, TcpStream::connect(addr)).await.map_err(|_| anyhow!("LAN connect timeout"))??;
            (crate::channel::Link::new(s), "Wi-Fi LAN")
        }
        other => bail!("unsupported upgrade medium {other:?}"),
    };
    let (mut rd, mut wr) = tokio::io::split(sock);
    write_frame(&mut wr, &payload::bwu_client_introduction(&eid).encode_to_vec()).await?;
    if info.supports_client_introduction_ack.unwrap_or(false) {
        let ack = tokio::time::timeout(Duration::from_secs(5), read_frame(&mut rd)).await.map_err(|_| anyhow!("no intro ack"))??;
        let ack = nc::OfflineFrame::decode(ack.as_slice())?;
        let ok = ack.v1.and_then(|v| v.bandwidth_upgrade_negotiation).and_then(|b| b.event_type)
            == Some(BwuEvent::ClientIntroductionAck as i32);
        if !ok {
            bail!("expected CLIENT_INTRODUCTION_ACK");
        }
    }
    Ok((Box::new(rd), Box::new(wr), encrypted, label, guard))
}

fn upgrade_failure(medium: Option<i32>) -> nc::OfflineFrame {
    payload::bwu(nc::BandwidthUpgradeNegotiationFrame {
        event_type: Some(BwuEvent::UpgradeFailure as i32),
        upgrade_path_info: Some(nc::bandwidth_upgrade_negotiation_frame::UpgradePathInfo { medium, ..Default::default() }),
        ..Default::default()
    })
}

/// Open a file to send. The Android app hands files over as links to its own open descriptors
/// (`/proc/self/fd/N`, from a content URI it was granted); reopening that path goes back through the
/// file's real location, which the app may not be allowed to open (a file another app made), so use
/// the descriptor itself: a duplicate, read from the start.
async fn open_for_send(path: &std::path::Path) -> std::io::Result<tokio::fs::File> {
    #[cfg(target_os = "android")] // elsewhere such a link is anyone's, and its number one of our own files
    if let Ok(target) = std::fs::read_link(path) {
        if let Some(n) = target.to_str().and_then(|t| t.strip_prefix("/proc/self/fd/")).and_then(|n| n.parse::<i32>().ok()) {
            use std::io::Seek;
            use std::os::fd::BorrowedFd;
            // SAFETY: the app keeps fd N open for the whole send (it closes them when sends end).
            let owned = unsafe { BorrowedFd::borrow_raw(n) }.try_clone_to_owned()?;
            let mut f = std::fs::File::from(owned);
            f.seek(std::io::SeekFrom::Start(0))?;
            return Ok(tokio::fs::File::from_std(f));
        }
    }
    tokio::fs::File::open(path).await
}

/// Medium label for LAN over a hotspot this phone hosts (ffi: "same_hotspot").
pub const SAME_HOTSPOT: &str = "Same hotspot";

/// Stream every file in order with flow control. Returns bytes sent.
async fn stream_files(files: Vec<(PathBuf, OutgoingFile)>, from: Vec<Have>, writer: Writer, sent: Arc<AtomicU64>, fast: Arc<AtomicBool>, hold: Arc<AtomicBool>, events: mpsc::UnboundedSender<SendEvent>, inflight: Arc<Semaphore>, lanes: Option<Arc<crate::dual::Lanes>>, zip: bool) -> Result<()> {
    let mut number = 0i32; // of the next chunk, in Dual mode
    // one chunk on its way: on whichever link has room, or the only one
    let send = async |mut f: nc::OfflineFrame, bytes: u64, number: &mut i32| match &lanes {
        Some(l) => {
            let i = *number;
            *number += 1;
            payload::set_index(&mut f, i);
            l.send(i, f, bytes).await
        }
        None => writer.send_data(f, &inflight).await,
    };
    crate::stats::reset();
    let (t_all, mut all_bytes) = (Instant::now(), 0u64);
    // small chunks until the link shows it's fast
    let (mut weak, mut since, mut since_bytes) = (true, Instant::now(), 0u64);
    let mut wire_bytes = 0u64;
    let mut packer = crate::pack::Packer::new(zip);
    // the chunks whose turn it is, out on the link
    macro_rules! flush {
        ($while:expr) => {
            while $while {
                while hold.load(Ordering::Relaxed) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                // on a slow link packing is always worth the wait
                let idle = async {
                    if fast.load(Ordering::Relaxed) { let _ = inflight.acquire_many(INFLIGHT as u32).await; } else { std::future::pending::<()>().await }
                };
                let Some(o) = packer.next(idle).await else { break };
                if !send(o.frame, o.wire, &mut number).await {
                    bail!("connection closed while sending");
                }
                packer.sent();
                all_bytes += o.bytes;
                wire_bytes += o.wire;
                sent.fetch_add(o.bytes, Ordering::Relaxed);
                if let Some(index) = o.ends {
                    let _ = events.send(SendEvent::FileSent { index });
                }
                let dt = since.elapsed();
                if dt >= Duration::from_millis(500) {
                    let rate = (wire_bytes - since_bytes) as f64 / dt.as_secs_f64();
                    weak = rate < if weak { 10e6 } else { 5e6 };
                    (since, since_bytes) = (Instant::now(), wire_bytes);
                }
            }
        };
    }
    for (index, (path, f)) in files.into_iter().enumerate() {
        let Have::Bytes(start) = from[index] else { continue }; // it's there and saved
        let mut file = open_for_send(&path).await.with_context(|| format!("open {}", path.display()))?;
        if start > 0 {
            file.seek(std::io::SeekFrom::Start(start)).await?;
        }
        let name: Arc<str> = f.name.as_str().into();
        let mut offset = start as i64;
        loop {
            while hold.load(Ordering::Relaxed) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            let mut buf = vec![0u8; match (fast.load(Ordering::Relaxed), weak) {
                (false, _) => SLOW_CHUNK,
                (true, true) => WEAK_CHUNK,
                (true, false) => CHUNK,
            }];
            // Fill the chunk: one read can come back short (Android's storage layer hands out ~128 KB
            // at a time), and every frame costs a seal, an HMAC and a header.
            let mut n = 0;
            while n < buf.len() {
                let t = Instant::now();
                let r = file.read(&mut buf[n..]).await?;
                crate::stats::FILE_READ.add(t);
                if r == 0 {
                    break;
                }
                n += r;
            }
            if n == 0 {
                break;
            }
            buf.truncate(n);
            packer.push(index, f.payload_id, f.size, &name, offset, buf, false).await;
            offset += n as i64;
            flush!(packer.due());
        }
        if offset != f.size {
            bail!("{} changed size while sending ({} != {})", f.name, offset, f.size);
        }
        packer.push(index, f.payload_id, f.size, &name, offset, vec![], true).await;
        flush!(packer.due());
    }
    flush!(!packer.is_empty());
    if let Some(l) = &lanes {
        if !l.finish().await {
            bail!("connection closed while sending");
        }
    }
    // Wait until everything queued has actually been written.
    let _ = inflight.acquire_many(INFLIGHT as u32).await;
    packer.report();
    crate::stats::report("send pipeline", all_bytes, t_all.elapsed());
    Ok(())
}

/// What to host for a phone's UPGRADE_PATH_REQUEST, in our preference order:
/// Hotspot (the phone joins it as a normal network, works with Windows' GO;
/// Windows rejects Android's fast Wi-Fi Direct join, NOTES.md attempt 4), then
/// Direct, then LAN (both on the same network; slower but never disruptive).
///
/// Already on the network with a stock phone, Windows leaves it there: the phone can't join our Wi-Fi
/// Direct group, and hosting one on the radio that carries the share cost the connection after 20 s.
/// The speed to report, `moved` bytes and `took` after the last one: half of it new, or all of it when
/// nothing was moving before (it used to creep up from 0 for seconds). The apps even it out further.
fn speed(before: f64, moved: u64, took: Duration) -> f64 {
    let now = moved as f64 / took.as_secs_f64().max(1e-3);
    if before < 1.0 { now } else { 0.5 * before + 0.5 * now }
}

fn rungs_for_request(req: &nc::bandwidth_upgrade_negotiation_frame::upgrade_path_info::UpgradePathRequest, stock_on_lan: bool) -> Vec<Rung> {
    let direct_works = !(cfg!(windows) && stock_on_lan);
    let wants = |m: UpiMedium| req.mediums.contains(&(m as i32));
    [(UpiMedium::WifiHotspot, Rung::PcHostedHotspot), (UpiMedium::WifiDirect, Rung::PcHostedDirect), (UpiMedium::WifiLan, Rung::Lan)]
        .into_iter()
        .filter(|(m, r)| wants(*m) && (direct_works || *r != Rung::PcHostedDirect) && !(stock_on_lan && *r == Rung::Lan))
        .map(|(_, r)| r)
        .collect()
}

/// Hosting because the receiver asked (a Drift phone): it may have to show Android's "connect to
/// this network?" sheet first, so give a person time to answer.
fn peer_request_timeouts() -> Timeouts {
    Timeouts { hosted: Duration::from_secs(65), ..Timeouts::default() }
}

/// When file data may go on the bootstrap link (F16).
///
/// While an upgrade is being set up, file data stays off Bluetooth: Windows'
/// Bluetooth stack buffers ~0.5 MB we can't shrink, and once we host a network
/// Bluetooth on a shared Wi-Fi/BT chip drops to ~15 KB/s, so every control
/// frame (the offer, LAST_WRITE) would wait seconds behind queued data.
///
/// The hold starts at accept (phones ask for an upgrade ~75 ms later) and lasts
/// as long as any rung is in progress, including the wait for the phone's own
/// UPGRADE_FAILURE (F13), so a fallback rung starts on an empty link. It ends
/// when the upgrade lands, when no upgrade was asked for within `ASK_GRACE`,
/// when every rung failed, or at `MAX` (only if something hangs).
#[derive(Debug, Default)]
struct HoldGate {
    since: Option<Instant>,
    holding: bool,
    small: bool,
}

impl HoldGate {
    const ASK_GRACE: Duration = Duration::from_millis(1500);
    const MAX: Duration = Duration::from_secs(90);
    /// Small sends finish over Bluetooth before an upgrade would help.
    const SMALL: u64 = 256 * 1024;

    fn new(total: u64) -> Self {
        Self { small: total <= Self::SMALL, ..Default::default() }
    }

    /// Begin holding (idempotent). Returns whether data should now be held.
    fn start(&mut self, now: Instant) -> bool {
        if self.small || self.since.is_some() {
            return self.holding;
        }
        self.since = Some(now);
        self.holding = true;
        true
    }

    /// Returns (how long it held, why) once, when the hold ends.
    fn poll(&mut self, now: Instant, upgrading: bool, upgraded: bool) -> Option<(Duration, &'static str)> {
        let since = self.since.filter(|_| self.holding)?;
        let held = now.duration_since(since);
        let why = if upgraded {
            "upgraded"
        } else if !upgrading && held >= Self::ASK_GRACE {
            "no upgrade in progress"
        } else if held >= Self::MAX {
            "hold cap reached"
        } else {
            return None;
        };
        self.holding = false;
        Some((held, why))
    }
}

pub async fn run(
    conn: ConnectedOut,
    local: &LocalIdentity,
    paths: Vec<PathBuf>,
    platform: Arc<dyn Platform>,
    health: Arc<Health>,
    allowed: Option<Vec<Rung>>,
    events: mpsc::UnboundedSender<SendEvent>,
    cancel: Option<Arc<tokio::sync::Notify>>,
) -> Result<()> {
    run_with(conn, local, paths, vec![], platform, health, allowed, events, cancel).await
}

/// `run`, plus links/text to send alongside (or instead of) files. Folders are sent with what's in them.
pub async fn run_with(
    conn: ConnectedOut,
    local: &LocalIdentity,
    paths: Vec<PathBuf>,
    texts: Vec<drift_core::send::OutgoingText>,
    platform: Arc<dyn Platform>,
    health: Arc<Health>,
    allowed: Option<Vec<Rung>>,
    events: mpsc::UnboundedSender<SendEvent>,
    cancel: Option<Arc<tokio::sync::Notify>>,
) -> Result<()> {
    let items = tokio::task::spawn_blocking(move || expand(&paths)).await?.context("read what to send")?;
    run_items(conn, local, items, texts, platform, health, allowed, events, cancel).await
}

pub async fn run_items(
    mut conn: ConnectedOut,
    local: &LocalIdentity,
    items: Vec<SendItem>,
    texts: Vec<drift_core::send::OutgoingText>,
    platform: Arc<dyn Platform>,
    health: Arc<Health>,
    allowed: Option<Vec<Rung>>,
    events: mpsc::UnboundedSender<SendEvent>,
    cancel: Option<Arc<tokio::sync::Notify>>,
) -> Result<()> {
    let mut files = vec![];
    let mut stamps = vec![];
    for i in items {
        let meta = tokio::fs::metadata(&i.path).await.with_context(|| format!("stat {}", i.path.display()))?;
        let name = i.name();
        let f = OutgoingFile::new(&name, meta.len() as i64, drift_core::send::mime_for(&name)).in_folder(i.parent);
        stamps.push((meta.len(), meta.modified().ok()));
        files.push((i.path, f));
    }
    let mut boot_slot = conn.boot_slot.take();
    let total: u64 = files.iter().map(|(_, f)| f.size as u64).sum();

    let (sealer, opener) = secure::split(&conn.handshake.session_keys(Role::Client));
    let (writer, writer_task) = spawn_writer(conn.wr, sealer);
    let (mut frames, switch): (_, ReaderSwitch) = spawn_reader(conn.rd, opener, None);
    // Hosting side of a role-switched upgrade reuses the receive-side ladder.
    let (mut upgrader, mut hosted_events) =
        Upgrader::new(vec![], platform.clone(), health, peer_request_timeouts(), None, local.endpoint_id_str(), writer.clone(), switch.clone());
    let join_platform = platform;
    upgrader.allow_disruptive(); // only ever runs after the user accepted
    upgrader.set_peer_drift(conn.peer_drift);
    let peer_drift = conn.peer_drift;
    let ka = writer.clone();
    let keepalive = tokio::spawn(async move {
        let mut seq = 0u32;
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            seq = seq.wrapping_add(1);
            ka.send(payload::keep_alive(false, seq));
        }
    });

    let our_mode = local.mode.unwrap_or_else(crate::mode::ours);
    let mut lanes: Option<Arc<crate::dual::Lanes>> = None;
    let (side_tx, mut side_rx) = mpsc::unbounded_channel::<Result<Writer>>();
    let mut mode_told = false;
    // this share's id, and its secret if it's coming back after its link died
    let share = local.sending.as_ref().filter(|_| peer_drift && texts.is_empty()).map(|s| s.begin(stamps));
    let mut session = SendSession::with_texts(files.iter().map(|(_, f)| f.clone()).collect(), texts);
    if let Some(k) = &local.device_key {
        session.set_trust(k.clone(), conn.handshake.auth_string, conn.peer_drift);
    }
    if peer_drift {
        session.set_drift(our_mode, local.zip.unwrap_or_else(crate::compress::ours));
        if let Some(s) = &share {
            let proof = s.1.map(|secret| resume::proof(&secret, resume::SENDER, &s.0, &conn.handshake.auth_string)).unwrap_or_default();
            session.set_share(s.0, proof);
        }
    }
    for a in session.start() {
        if let Action::Send(f) = a {
            writer.send(f);
        }
    }

    let sent = Arc::new(AtomicU64::new(0));
    let (done_tx, mut done_rx) = mpsc::unbounded_channel::<Result<()>>();
    let (up_tx, mut up_rx) = mpsc::unbounded_channel::<Result<(BoxRead, BoxWrite, bool, &'static str, Option<crate::upgrade::Guard>, Duration)>>();
    // Joins of a path the receiver offered, still running: file data stays off Bluetooth meanwhile (F16).
    let mut joins = 0usize;
    // The receiver's address, when it told us (path requests): to tell "on our hotspot" apart.
    let mut peer_lan_ip: Option<std::net::Ipv4Addr> = None;
    // the network we joined for the upgrade, if any: left when the share ends
    let mut _joined: Option<crate::upgrade::Guard> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    let mut window = (Instant::now(), 0u64);
    let mut rate = 0.0f64; // smoothed; chunk-sized steps make the raw rate jumpy
    // On a LAN bootstrap the link is fast from the start: no hold, full-size chunks. (Holding there
    // stalled real shares: a Wi-Fi Direct pairing that never completed kept the data back until the
    // phone gave up.)
    let fast = Arc::new(AtomicBool::new(conn.bootstrap_lan));
    let hold = Arc::new(AtomicBool::new(false));
    let mut gate = HoldGate::new(total);
    // (payload id, size) in send order: what to cancel, and where, if the user cancels.
    let order: Vec<(i64, i64)> = files.iter().map(|(_, f)| (f.payload_id, f.size)).collect();
    let mut files_opt = Some(files);
    let eid = local.endpoint_id_str();

    let mut streamer: Option<tokio::task::AbortHandle> = None;
    let mut peer_key_told = false;
    let mut saved = std::collections::HashSet::new();
    let mut last_heard = Instant::now();
    let mut last_moved = (Instant::now(), 0u64);
    let result: Result<()> = async {
        loop {
            let actions = tokio::select! {
                _ = async { cancel.as_ref().unwrap().notified().await }, if cancel.is_some() => {
                    tracing::info!("cancelled on the PC");
                    if let Some(s) = streamer.take() { s.abort(); }
                    // Nearby payload cancel for each unfinished file, then the sharing CANCEL.
                    let mut done = sent.load(Ordering::Relaxed) as i64;
                    for &(id, size) in &order {
                        let at = done.clamp(0, size);
                        done -= size;
                        if at < size && session.state() != State::Done {
                            writer.send(payload::payload_canceled(id, size, at));
                        }
                    }
                    let out = session.cancel();
                    if !out.is_empty() { let _ = events.send(SendEvent::Cancelled); }
                    out
                }
                f = frames.recv() => {
                    last_heard = Instant::now();
                    let frame = match f {
                        Some(Ok(f)) => f,
                        // Everything was written, then the link closed. Stock Quick Share may just hang
                        // up when it's done. Drift always says so first, so from a Drift device this is a
                        // lost link with data still on the way (it used to be shown as sent).
                        Some(Err(_)) if session.state() == State::Sent && (!peer_drift || (total > 0 && saved.len() == order.len())) => return Ok(()),
                        Some(Err(e)) => return Err(anyhow!(e)),
                        None => return Ok(()),
                    };
                    let v1 = frame.v1.as_ref();
                    match payload::frame_type(&frame) {
                        nc::v1_frame::FrameType::KeepAlive => {
                            let k = v1.and_then(|v| v.keep_alive.clone()).unwrap_or_default();
                            if !k.ack.unwrap_or(false) {
                                writer.send(payload::keep_alive(true, k.seq_num.unwrap_or(0)));
                            }
                            vec![]
                        }
                        nc::v1_frame::FrameType::BandwidthUpgradeNegotiation => {
                            let b = v1.and_then(|v| v.bandwidth_upgrade_negotiation.clone()).unwrap_or_default();
                            match BwuEvent::try_from(b.event_type.unwrap_or(0)).unwrap_or(BwuEvent::UnknownEventType) {
                                e @ (BwuEvent::LastWriteToPriorChannel | BwuEvent::SafeToClosePriorChannel) => {
                                    channel::on_peer_bwu_shutdown(&writer, e);
                                }
                                // our hosted group's joiner says where to connect (reverse, Drift peers)
                                BwuEvent::UpgradePathAvailable if upgrader.wants_path() => upgrader.on_peer_frame(&b),
                                // Wi-Fi only: not a direct link, whoever offers it (stock, or an older Drift)
                                BwuEvent::UpgradePathAvailable if session.drift().agreed(our_mode) == Mode::WifiOnly
                                    && b.upgrade_path_info.as_ref().and_then(|i| i.medium) != Some(UpiMedium::WifiLan as i32) => {
                                    tracing::info!("Wi-Fi only: turning down a direct link");
                                    writer.send(upgrade_failure(b.upgrade_path_info.as_ref().and_then(|i| i.medium)));
                                }
                                BwuEvent::UpgradePathAvailable => {
                                    let info = b.upgrade_path_info.clone().unwrap_or_default();
                                    tracing::info!(medium = ?info.medium, "phone offers upgrade path");
                                    joins += 1;
                                    // a step on the way to a direct link: quick or not at all
                                    let lan_limit = if session.drift().direct_follows() { Duration::from_millis(2500) } else { Duration::from_secs(8) };
                                    let (tx, eid, pf, w) = (up_tx.clone(), eid.clone(), join_platform.clone(), writer.clone());
                                    tokio::spawn(async move {
                                        let t0 = Instant::now();
                                        let r = join_path(info, eid, pf, peer_drift.then_some(w), lan_limit).await.map(|(r, w, e, l, g)| (r, w, e, l, g, t0.elapsed()));
                                        let _ = tx.send(r);
                                    });
                                }
                                BwuEvent::UpgradePathRequest => {
                                    let info = b.upgrade_path_info.clone().unwrap_or_default();
                                    let req = info.upgrade_path_request.clone().unwrap_or_default();
                                    let names: Vec<String> = req.mediums.iter()
                                        .map(|m| UpiMedium::try_from(*m).map(|m| format!("{m:?}")).unwrap_or_else(|_| m.to_string()))
                                        .collect();
                                    tracing::info!(medium = ?info.medium, requested = ?names,
                                        role = ?req.medium_meta_data.as_ref().and_then(|m| m.medium_role.clone()),
                                        "phone asks us to host an upgrade path");
                                    let peer_ip = req.medium_meta_data.as_ref().and_then(|m| m.ip_address.as_deref())
                                        .and_then(|b| <[u8; 4]>::try_from(b).ok()).map(std::net::Ipv4Addr::from);
                                    tracing::info!(?peer_ip, "phone's Wi-Fi address");
                                    if let Some(ip) = peer_ip { upgrader.set_peer_ip(ip); peer_lan_ip = Some(ip); }
                                    let mut rungs = rungs_for_request(&req, !peer_drift && conn.bootstrap_lan);
                                    if session.drift().agreed(our_mode) == Mode::WifiOnly { rungs.retain(|r| r.is_lan()); }
                                    if let Some(a) = &allowed { rungs.retain(|r| a.contains(r)); }
                                    if rungs.is_empty() {
                                        writer.send(upgrade_failure(info.medium));
                                    } else if !upgrader.take_request(rungs) {
                                        tracing::info!("already upgrading; ignoring repeat request");
                                    } else {
                                        if !fast.load(Ordering::Relaxed) && gate.start(Instant::now()) {
                                            hold.store(true, Ordering::Relaxed);
                                        }
                                    }
                                }
                                BwuEvent::UpgradeFailure => upgrader.on_peer_frame(&b),
                                other => tracing::debug!(?other, "bwu frame"),
                            }
                            vec![]
                        }
                        nc::v1_frame::FrameType::BandwidthUpgradeRetry => vec![],
                        nc::v1_frame::FrameType::Disconnection if session.state() == State::Streaming => {
                            // The receiver hangs up right after the last chunk; that can
                            // overtake the streaming task's "done" signal. Settle it first.
                            if let Ok(r) = done_rx.try_recv() {
                                r?;
                                session.all_sent();
                            } else if sent.load(Ordering::Relaxed) >= total {
                                session.all_sent();
                            }
                            session.on_frame(&frame)
                        }
                        _ => session.on_frame(&frame),
                    }
                }
                Some(r) = up_rx.recv() => {
                    joins = joins.saturating_sub(1);
                    match r {
                        Ok((rd, wr, enc, label, guard, setup)) => {
                            _joined = guard;
                            tracing::info!(medium = label, ?setup, encrypted = enc, "upgrade channel ready; handing over");
                            switch.switch_to(rd, enc);
                            writer.hand_over(wr, enc);
                            fast.store(true, Ordering::Relaxed);
                            let _ = events.send(SendEvent::MediumChanged { medium: label, setup });
                            (rate, window) = (0.0, (Instant::now(), sent.load(Ordering::Relaxed))); // another link, another speed
                        }
                        Err(e) => {
                            tracing::warn!("upgrade failed: {e:#}");
                            writer.send(upgrade_failure(None));
                        }
                    }
                    vec![]
                }
                Some(ev) = hosted_events.recv() => {
                    let setup = match &ev { crate::upgrade::UpgradeEvent::Ready { setup, .. } => Some(*setup), _ => None };
                    // Hosting what the receiver asked for failed before it was told anything (a phone
                    // can't start a group while its hotspot is on): say so now, or it waits ~10 s.
                    let failed_quietly = matches!(&ev, crate::upgrade::UpgradeEvent::Failed { informed: false, .. });
                    let r = upgrader.on_event(ev);
                    if failed_quietly && !upgrader.busy() {
                        writer.send(upgrade_failure(None));
                    }
                    if let Some(rung) = r {
                        fast.store(true, Ordering::Relaxed);
                        // LAN to a laptop on our own hotspot: say so (one hop, not the shared network)
                        let on_ours = rung == Rung::Lan && peer_lan_ip.is_some_and(crate::upgrade::on_my_hotspot);
                        let label = if on_ours { SAME_HOTSPOT } else { rung.label() };
                        let _ = events.send(SendEvent::MediumChanged { medium: label, setup: setup.unwrap_or_default() });
                        (rate, window) = (0.0, (Instant::now(), sent.load(Ordering::Relaxed))); // another link, another speed
                    }
                    vec![]
                }
                Some(r) = side_rx.recv() => {
                    match (r, &lanes) {
                        (Ok(w), Some(l)) => { tracing::info!("second link connected"); l.add_side(w); }
                        (Err(e), _) => tracing::info!("no second link: {e:#}"),
                        _ => {}
                    }
                    vec![]
                }
                Some(r) = done_rx.recv() => {
                    r?;
                    session.all_sent();
                    vec![]
                }
                _ = tick.tick() => {
                    if let Some((held, why)) = gate.poll(Instant::now(), upgrader.busy() || joins > 0, fast.load(Ordering::Relaxed)) {
                        hold.store(false, Ordering::Relaxed);
                        tracing::info!(?held, why, "resuming file data");
                    }
                    // It answers our keep-alive (every 5 s), whatever the link carries. Silence, and nothing going
                    // out either: the link is dead. The system only says so after 15-20 s.
                    let s = sent.load(Ordering::Relaxed);
                    if s != last_moved.1 {
                        last_moved = (Instant::now(), s);
                    }
                    if peer_drift && matches!(session.state(), State::Streaming | State::Sent) && last_heard.elapsed() > SILENT && last_moved.0.elapsed() > SILENT {
                        bail!("the link went silent");
                    }
                    // the same while it's being asked: it answers our keep-alives whether anyone taps or not
                    if peer_drift && session.state() == State::AwaitingResponse && last_heard.elapsed() > WAITING_SILENT {
                        bail!(SILENT_WHILE_ASKING);
                    }
                    // it sends a keep-alive every 10 s, however slow the link
                    if peer_drift && session.state() == State::Sent && last_heard.elapsed() > Duration::from_secs(60) {
                        bail!("nothing heard from the receiver for a minute");
                    }
                    if boot_slot.is_some() && fast.load(Ordering::Relaxed) {
                        // off Bluetooth: the old link closes within a second, then the next send may use it
                        let slot = boot_slot.take();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_millis(1500)).await;
                            drop(slot);
                        });
                    }
                    if session.state() == State::Streaming {
                        let s = sent.load(Ordering::Relaxed);
                        rate = speed(rate, s.saturating_sub(window.1), window.0.elapsed());
                        window = (Instant::now(), s);
                        let _ = events.send(SendEvent::Progress { sent: s, total, bytes_per_sec: rate });
                    } else {
                        window = (Instant::now(), sent.load(Ordering::Relaxed)); // not the wait before it starts
                    }
                    vec![]
                }
            };
            if !peer_key_told && let Some(k) = session.peer_key() {
                peer_key_told = true;
                let _ = events.send(SendEvent::PeerKey(k.clone()));
            }
            if !mode_told && session.drift().greeted() {
                mode_told = true;
                let _ = events.send(SendEvent::Mode(session.drift().agreed(our_mode)));
            }
            for a in actions {
                match a {
                    Action::Dual(d) => {
                        let Some(l) = &lanes else { continue };
                        if !d.arrived.is_empty() {
                            l.confirmed(&d.arrived);
                        }
                        if d.closed == Some(true) {
                            l.close_side();
                        }
                        if let (Some(ip), Some(port)) = (d.ip.and_then(|b| <[u8; 4]>::try_from(b).ok()), d.port) {
                            let (tx, hs) = (side_tx.clone(), conn.handshake.clone());
                            tokio::spawn(async move { let _ = tx.send(crate::dual::connect(ip, port as u16, &hs).await); });
                        }
                    }
                    Action::Send(f) => {
                        writer.send(f);
                        if session.state() == State::AwaitingResponse {
                            let _ = events.send(SendEvent::WaitingForAccept);
                        }
                    }
                    Action::StartStreaming => {
                        let _ = events.send(SendEvent::Accepted);
                        let mut from = vec![Have::Bytes(0); order.len()];
                        if let (Some(memory), Some((id, secret))) = (&local.sending, &share) {
                            // the receiver has part of it, and is the one we began with
                            let known = secret.zip(session.have()).filter(|(s, (_, proof))| resume::verify(s, resume::RECEIVER, id, &conn.handshake.auth_string, proof));
                            if let Some((_, (have, _))) = known {
                                from = have.iter().zip(&order).map(|(h, (_, size))| match h { Have::Bytes(n) => Have::Bytes((*n).min(*size as u64)), h => *h }).collect();
                                let there: u64 = from.iter().zip(&order).map(|(h, (_, size))| match h { Have::Saved => *size as u64, Have::Bytes(n) => *n }).sum();
                                saved.extend(from.iter().zip(&order).filter(|(h, _)| **h == Have::Saved).map(|(_, (id, _))| *id));
                                sent.store(there, Ordering::Relaxed);
                                window.1 = there;
                                tracing::info!(there, total, "the receiver has part of this already; carrying on");
                                let _ = events.send(SendEvent::Resumed { sent: there });
                                memory.accepted(secret.unwrap(), true);
                            } else {
                                memory.accepted(conn.handshake.resume_secret(), session.drift().resumes());
                            }
                        }
                        if !fast.load(Ordering::Relaxed) && gate.start(Instant::now()) {
                            hold.store(true, Ordering::Relaxed);
                        }
                        let (w, s, d, fa, ho) = (writer.clone(), sent.clone(), done_tx.clone(), fast.clone(), hold.clone());
                        let ev = events.clone();
                        let inflight = Arc::new(Semaphore::new(INFLIGHT));
                        if session.drift().agreed(our_mode) == Mode::Dual {
                            let tell = events.clone();
                            lanes = Some(Arc::new(crate::dual::Lanes::new(writer.clone(), inflight.clone(), Box::new(move |on| { let _ = tell.send(SendEvent::BothLinks(on)); }))));
                        }
                        let two = lanes.clone();
                        let zip = session.drift().zip();
                        let fs = files_opt.take().unwrap_or_default();
                        streamer = Some(tokio::spawn(async move {
                            let _ = d.send(stream_files(fs, from, w, s, fa, ho, ev, inflight, two, zip).await);
                        }).abort_handle());
                    }
                    Action::Declined(status) => {
                        let _ = events.send(SendEvent::Declined(format!("{status:?}")));
                    }
                    Action::Cancelled => {
                        let _ = events.send(SendEvent::Cancelled);
                    }
                    Action::Saved { payload_id } => {
                        if let Some(index) = order.iter().position(|(id, _)| *id == payload_id) && saved.insert(payload_id) {
                            let _ = events.send(SendEvent::FileSaved { index });
                        }
                    }
                    Action::Completed => {
                        let _ = events.send(SendEvent::Progress { sent: total, total, bytes_per_sec: 0.0 });
                        let _ = events.send(SendEvent::Completed);
                        return Ok(());
                    }
                    Action::Disconnect => {
                        writer.send(payload::disconnection());
                        return Ok(());
                    }
                }
            }
        }
    }
    .await;

    keepalive.abort();
    if let Some(s) = &streamer {
        s.abort(); // it may still hold a writer (both links' in Dual mode)
    }
    drop(lanes);
    drop(upgrader); // holds a writer clone; drop it so the writer can finish
    drop(writer);
    let _ = tokio::time::timeout(Duration::from_secs(3), writer_task).await;
    result
}

#[cfg(test)]
mod hold_tests {
    use super::*;

    const BIG: u64 = 20_000_000;

    #[test]
    fn holds_through_a_slow_fallback_until_the_upgrade_lands() {
        let t0 = Instant::now();
        let mut g = HoldGate::new(BIG);
        assert!(g.start(t0));
        // First rung fails after 21 s, phone's failure arrives, next rung starts:
        // the upgrader stays busy the whole time, so we keep holding.
        assert_eq!(g.poll(t0 + Duration::from_secs(21), true, false), None);
        assert_eq!(g.poll(t0 + Duration::from_secs(45), true, false), None);
        assert_eq!(g.poll(t0 + Duration::from_secs(46), true, true).map(|r| r.1), Some("upgraded"));
        assert_eq!(g.poll(t0 + Duration::from_secs(47), true, true), None, "reports once");
    }

    #[test]
    fn releases_when_nothing_is_asked_or_everything_failed() {
        let t0 = Instant::now();
        let mut g = HoldGate::new(BIG);
        g.start(t0);
        assert_eq!(g.poll(t0 + Duration::from_millis(500), false, false), None, "grace for the phone's request");
        assert_eq!(g.poll(t0 + HoldGate::ASK_GRACE, false, false).map(|r| r.1), Some("no upgrade in progress"));
    }

    #[test]
    fn capped_if_an_upgrade_hangs() {
        let t0 = Instant::now();
        let mut g = HoldGate::new(BIG);
        g.start(t0);
        assert_eq!(g.poll(t0 + HoldGate::MAX, true, false).map(|r| r.1), Some("hold cap reached"));
    }

    #[test]
    fn small_sends_never_hold_and_start_is_idempotent() {
        let t0 = Instant::now();
        assert!(!HoldGate::new(1000).start(t0));
        let mut g = HoldGate::new(BIG);
        assert!(g.start(t0));
        assert!(g.start(t0 + Duration::from_secs(5)), "second start keeps the first deadline");
        assert_eq!(g.poll(t0 + HoldGate::MAX, true, false).map(|r| r.1), Some("hold cap reached"));
    }

    #[test]
    fn speed_is_right_from_the_first_moment() {
        let half = Duration::from_millis(500);
        let first = speed(0.0, 40_000_000, half);
        assert_eq!(first, 80e6);
        assert_eq!(speed(first, 40_000_000, half), 80e6);
        assert_eq!(speed(first, 0, half), 40e6, "a pause shows within a second");
    }

    #[test]
    fn a_stock_phone_already_on_the_network_stays_there() {
        let req = nc::bandwidth_upgrade_negotiation_frame::upgrade_path_info::UpgradePathRequest {
            mediums: vec![UpiMedium::WifiDirect as i32, UpiMedium::WifiLan as i32, UpiMedium::Bluetooth as i32],
            ..Default::default()
        };
        assert_eq!(rungs_for_request(&req, false), [Rung::PcHostedDirect, Rung::Lan]);
        if cfg!(windows) {
            assert!(rungs_for_request(&req, true).is_empty(), "nothing better to offer: it's told so and carries on");
        }
    }
}
