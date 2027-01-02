//! Drive one incoming share: session state machine + file output + upgrade ladder.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow};
use drift_core::payload::{self, BwuEvent};
use drift_core::proto::connections as nc;
use drift_core::proto::sharing::DualFrame;
use drift_core::secure;
use drift_core::sharing::{Action, Event, IncomingFile, IncomingText, ReceiveSession, State};
use drift_core::ukey2::Role;
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};

use crate::resume::{self, Interrupted, Kept};
use drift_core::resume::Have;
use crate::channel::{self, BoxRead, spawn_reader, spawn_writer};
use crate::handshake::{Connected, LocalIdentity};
use crate::health::Health;
use crate::mode::Mode;
use crate::upgrade::{Platform, Rung, Timeouts, Upgrader};

/// Whether the app trusts the device with this key.
#[derive(Clone)]
pub struct Trusts(pub Arc<dyn Fn(&drift_core::trust::PeerKey) -> bool + Send + Sync>);

impl Default for Trusts {
    fn default() -> Self {
        Trusts(Arc::new(|_| false))
    }
}

impl std::fmt::Debug for Trusts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Trusts")
    }
}

#[derive(Clone, Debug)]
pub struct ReceiveConfig {
    pub download_dir: PathBuf,
    /// Upgrade rungs, in order. Empty = stay on the bootstrap medium.
    pub ladder: Vec<Rung>,
    /// See `channel::spawn_reader` (coex workaround when bootstrapped over Bluetooth).
    pub hold_after_switch: Option<Duration>,
    /// The app's number for this share.
    pub share: u64,
    /// The share came in over Bluetooth.
    pub bluetooth: bool,
    /// The share came in over a Wi-Fi Direct group the sender hosts, still up from the last one. Hosting our own
    /// would close it under the share, so a phone asks to go on using that one.
    pub on_their_group: bool,
    /// Shared across connections (failure catalogue F6).
    pub health: Arc<Health>,
    pub timeouts: Timeouts,
    /// F4: an upgraded link that carries no file data for this long while a
    /// file is incomplete is declared stalled.
    pub stall_timeout: Duration,
    /// Notified when the user cancels on the PC: the phone is told (sharing CANCEL) and the
    /// connection closes cleanly.
    pub cancel: Option<Arc<tokio::sync::Notify>>,
    /// For a device it trusts, the direct link is set up before the user said yes.
    pub trusts: Trusts,
}

/// Windows: tag a received file as coming from another device (zone 3, "Internet"), like a browser
/// download, so opening a received program goes through SmartScreen. Best effort; no-op elsewhere.
async fn mark_of_the_web(path: &std::path::Path) {
    #[cfg(windows)]
    {
        let mut ads = path.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let _ = tokio::fs::write(std::path::PathBuf::from(ads), b"[ZoneTransfer]\r\nZoneId=3\r\n").await;
    }
    #[cfg(not(windows))]
    let _ = path;
}

/// What the connection is currently running over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Medium {
    /// The medium the phone connected on (Bluetooth, or LAN via mDNS).
    Bootstrap,
    Upgraded(Rung),
    /// LAN over a hotspot one of us hosts (a laptop on the phone's hotspot): one hop, its own name.
    SameHotspot,
}

pub enum ReceiveEvent {
    /// The phone wants to send. Reply on `decision` (true = accept).
    /// `drift`: the sender is Drift. `peer_key`: its device key, proven in this session (trust).
    Request { peer: String, pin: String, files: Vec<IncomingFile>, texts: Vec<IncomingText>, drift: bool, peer_key: Option<drift_core::trust::PeerKey>, decision: oneshot::Sender<bool> },
    MediumChanged { medium: Medium, setup: Option<Duration> },
    Progress { received: u64, total: u64, bytes_per_sec: f64 },
    Text { item: IncomingText, content: String },
    FileSaved { path: PathBuf, bytes: u64, index: usize },
    Completed,
    Declined,
    Cancelled,
    /// This continues the share the app knows by this number, whose link had died: no question to ask.
    Resumed { share: u64, received: u64, total: u64 },
    /// The link died with files still to come. They're kept for `resume::KEEP` in case the sender returns.
    /// The number is the one the app knows the share by.
    Interrupted { share: u64 },
    /// The mode both sides follow in this share.
    Mode(crate::mode::Mode),
    /// F4: the upgraded link stopped carrying data. The partial file is kept;
    /// the medium is benched so a retry uses the next rung.
    Stalled { medium: Medium, after: Duration },
}

struct OpenFile {
    part: PathBuf,
    dest: PathBuf,
    file: tokio::io::BufWriter<tokio::fs::File>,
    bytes: u64,
    started: Instant,
}

fn sanitize(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let cleaned: String = base.chars().map(|c| if c.is_control() || r#"<>:"|?*"#.contains(c) { '_' } else { c }).collect();
    let cleaned = cleaned.trim().trim_matches('.').to_string();
    if cleaned.is_empty() { "file".into() } else { not_reserved(cleaned) }
}

/// Windows device names ("CON", "nul.txt") can't be files.
fn not_reserved(name: String) -> String {
    let stem = name.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (stem.len() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")) && stem.ends_with(|c: char| c.is_ascii_digit()));
    if cfg!(windows) && device { format!("_{name}") } else { name }
}

/// Where a file that came in a folder goes: the folder rebuilt under `dir`, each part cleaned like a
/// file name, so nothing the sender writes ("..", "C:\\", "/etc") leads outside it. The top folder is
/// always a new one for this share ("Trip (1)" if there is a "Trip"): never mixed into an old one.
fn folder_for(dir: &Path, parent: Option<&str>, tops: &mut HashMap<String, String>) -> PathBuf {
    let mut parts = parent.unwrap_or("").split(['/', '\\']).map(str::trim).filter(|p| !p.is_empty() && !p.chars().all(|c| c == '.')).take(32);
    let Some(top) = parts.next() else { return dir.to_path_buf() };
    let top = tops.entry(top.to_owned()).or_insert_with(|| {
        let name = sanitize_kept(top);
        (0..).map(|i| if i == 0 { name.clone() } else { format!("{name} ({i})") }).find(|n| !dir.join(n).exists()).unwrap()
    });
    parts.fold(dir.join(top), |d, p| d.join(sanitize_kept(p)))
}

/// `sanitize`, but ".git" keeps its dot: inside a folder, names have to survive the trip.
fn sanitize_kept(name: &str) -> String {
    let clean = sanitize(name);
    if name.trim().starts_with('.') && !name.trim().starts_with("..") { format!(".{clean}") } else { clean }
}

/// The receive ladder for this peer: for a Drift peer, the phone-hosted Wi-Fi Direct link, then LAN,
/// then whatever else the configured ladder has.
pub(crate) fn drift_ladder(configured: &[Rung], peer: Option<&drift_core::endpoint::EndpointInfo>, single_hop: bool, step: bool) -> Vec<Rung> {
    let Some(info) = peer.filter(|i| i.drift_version().is_some()) else { return configured.to_vec() };
    // The phone's Wi-Fi Direct group first, then LAN hosted by the phone (fails silently where the
    // network keeps devices apart), then the rest. The phone hosts both: it can take inbound
    // connections without a firewall change. Tried LAN first with Direct taking over (Upgrader::
    // improvable, still supported): a busy LAN link starves the Direct setup (Windows holds its
    // scans while the adapter is busy; the phone barely listens), so 200 MB stayed on LAN at
    // 9.8 MB/s (21 s) instead of ~11 s via Direct. NOTES.md.
    let (lan_first, mut direct) = if cfg!(target_os = "android") {
        (Some(Rung::Lan), vec![Rung::PcHostedDirect]) // we are the phone: host LAN, then our group
    } else if info.device_type == drift_core::endpoint::DeviceType::Phone {
        (Some(Rung::PeerHostedLan), vec![Rung::PhoneHosted])
    } else {
        (configured.contains(&Rung::Lan).then_some(Rung::Lan), vec![])
    };
    // Two phones: if the sender can't join ours (Drift before 0.5), it hosts and we join.
    if cfg!(target_os = "android") && info.device_type == drift_core::endpoint::DeviceType::Phone {
        direct.push(Rung::PhoneHosted);
    }
    // From Bluetooth, the network is a step towards the direct link: it's there in a moment and carries
    // data while Windows takes its 5-25 s to find the phone. (Keeping it quiet meanwhile didn't help: 12 s
    // against 13 s to join, NOTES.md.)
    let mut front: Vec<Rung> = if single_hop || step { lan_first.into_iter().chain(direct).collect() } else { direct.into_iter().chain(lan_first).collect() };
    // No prompts between Drift devices: the hotspot rungs make the phone ask before it joins a network
    // (Android's sheet). If Wi-Fi Direct and LAN both fail, the share stays on Bluetooth.
    let rest: Vec<Rung> = configured
        .iter()
        .copied()
        .filter(|r| !front.contains(r) && !matches!(r, Rung::PcHostedHotspot | Rung::PeerHostedHotspot))
        .collect();
    front.extend(rest);
    if step && let Some(lan) = lan_first {
        front.push(lan); // it failed as the first step, and so did the direct link: once more before Bluetooth
    }
    front
}

fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = dir.join(name);
    if !p.exists() && !dir.join(format!("{name}.part")).exists() {
        return p;
    }
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s.to_string(), format!(".{e}")),
        _ => (name.to_string(), String::new()),
    };
    (1..)
        .map(|i| dir.join(format!("{stem} ({i}){ext}")))
        .find(|p| !p.exists() && !PathBuf::from(format!("{}.part", p.display())).exists())
        .unwrap()
}

/// Move a finished file to its name, or to the next free one if something took that meanwhile: never over it.
async fn place(part: &Path, dest: PathBuf) -> Result<PathBuf> {
    let (dir, name) = (dest.parent().unwrap_or(Path::new("")).to_path_buf(), dest.file_name().unwrap_or_default().to_string_lossy().into_owned());
    let mut dest = dest;
    loop {
        // the name is ours once this succeeds; the move then replaces our own empty file
        match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&dest).await {
            Ok(_) => break,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => dest = unique_path(&dir, &name),
            Err(e) => return Err(e).with_context(|| format!("create {}", dest.display())),
        }
    }
    if let Err(e) = tokio::fs::rename(part, &dest).await {
        let _ = tokio::fs::remove_file(&dest).await;
        return Err(e).with_context(|| format!("name {}", dest.display()));
    }
    Ok(dest)
}

/// Dual mode's second link, on this side.
enum Side {
    Open { frames: mpsc::Receiver<Result<nc::OfflineFrame, crate::channel::ReadError>>, _switch: crate::channel::ReaderSwitch },
    /// Offered and not (yet) connected, or closed.
    Over,
}

/// Where the sender can reach us on the network we share.
async fn offer_side(peer: Option<std::net::Ipv4Addr>) -> Result<(tokio::net::TcpListener, std::net::Ipv4Addr, u16)> {
    let ip = peer
        .and_then(|p| crate::upgrade::local_ip_towards(p).ok())
        .filter(|ip| !crate::upgrade::on_mobile_data(*ip) && !crate::upgrade::on_direct_link(*ip))
        .or_else(crate::upgrade::lan_ip)
        .ok_or_else(|| anyhow!("not on a network"))?;
    let l = tokio::net::TcpListener::bind((ip, 0)).await?;
    let port = l.local_addr()?.port();
    Ok((l, ip, port))
}

fn in_order(session: &mut ReceiveSession, frames: Vec<nc::OfflineFrame>) -> Result<Vec<Action>> {
    let mut out = vec![];
    for f in frames {
        out.extend(session.on_frame(&f)?);
    }
    Ok(out)
}

/// Run a connected share to completion. Returns when the phone disconnects,
/// the share finishes, or an error occurs.
pub async fn run(
    conn: Connected,
    local: &LocalIdentity,
    cfg: &ReceiveConfig,
    platform: Arc<dyn Platform>,
    events: mpsc::UnboundedSender<ReceiveEvent>,
) -> Result<()> {
    let pin = conn.pin();
    let peer = conn.peer.clone();
    let conn_auth = conn.handshake.auth_string;
    let conn_keys = conn.handshake.clone();
    let (sealer, opener) = secure::split(&conn.handshake.session_keys(Role::Server));
    let (writer, writer_task) = spawn_writer(conn.wr, sealer);
    let (mut frames, switch) = spawn_reader(conn.rd, opener, cfg.hold_after_switch);

    // Keep-alives: Android drops connections that stay silent.
    let ka_writer = writer.clone();
    let keepalive = tokio::spawn(async move {
        let mut seq = 0u32;
        loop {
            tokio::time::sleep(Duration::from_secs(10)).await;
            seq = seq.wrapping_add(1);
            ka_writer.send(payload::keep_alive(false, seq));
        }
    });

    let platform_for_cleanup = platform.clone();
    // Drift to Drift: the phone hosts a Wi-Fi Direct group first (both keep their Wi-Fi; no prompt
    // after the first pairing; ~35 MB/s phone to PC here vs ~15 on LAN, NOTES.md), then the shared
    // network, then the rest. A phone hosts it itself (offered as WIFI_DIRECT); a PC receiving from
    // a Drift phone asks the phone to host (role switch).
    // One hop between us (a laptop on the phone's hotspot): plain LAN is the fastest link there is.
    let single_hop = peer.ip.is_some_and(|ip| crate::upgrade::on_my_hotspot(ip) || platform.internet_gateway() == Some(ip));
    if single_hop {
        tracing::info!(peer_ip = ?peer.ip, "on the same hotspot as the peer: LAN first");
    }
    // On a LAN start the file is already moving (the sender doesn't hold on LAN), so Wi-Fi Direct is
    // tried alongside and takes over mid-share when it comes up; if it fails, the share stays on LAN.
    let step = cfg.bluetooth
        && !single_hop
        && peer.info.as_ref().and_then(|i| i.drift_version()).is_some_and(|v| v >= 3)
        && cfg.health.lan_first_ok();
    let mut ladder = drift_ladder(&cfg.ladder, peer.info.as_ref(), single_hop, step);
    if ladder.contains(&Rung::PhoneHosted) && !platform.can_join().await {
        ladder.retain(|r| *r != Rung::PhoneHosted);
    }
    if cfg.on_their_group {
        ladder.retain(|r| *r != Rung::PcHostedDirect);
    }
    // the same the other way round: a sender that can't join a direct link doesn't list it
    if cfg!(target_os = "android") && !peer.supports(nc::connection_request_frame::Medium::WifiDirect) {
        ladder.retain(|r| *r != Rung::PcHostedDirect);
    }
    let direct_follows = !single_hop && ladder.iter().any(|r| !r.is_lan());
    let our_mode = local.mode.unwrap_or_else(crate::mode::ours);
    let allow = |m: Mode, l: &[Rung]| -> Vec<Rung> { l.iter().copied().filter(|r| m != Mode::WifiOnly || r.is_lan()).collect() };
    // A Drift sender that says hello tells its mode first (a round trip): nothing is set up before that,
    // or we'd host a group the other side has switched off. Stock and older Drift: our own mode decides.
    let mut awaiting_hello = peer.info.as_ref().and_then(|i| i.drift_version()).is_some_and(|v| v >= 2);
    let connected = Instant::now();
    let (mut upgrader, mut upgrade_events) =
        Upgrader::new(
            if awaiting_hello { vec![] } else { allow(our_mode, &ladder) },
            platform,
            cfg.health.clone(),
            cfg.timeouts,
            peer.ip,
            local.endpoint_id_str(),
            writer.clone(),
            switch,
        );
    upgrader.set_peer_drift(peer.info.as_ref().and_then(|i| i.drift_version()).is_some());
    upgrader.set_single_hop(single_hop);
    upgrader.set_lan_first(step);
    if direct_follows {
        upgrader.keep_trying();
    }
    // Upgrade early: non-disruptive rungs start now, in parallel with the accept prompt.
    upgrader.advance();

    let mut session = ReceiveSession::new();
    let peer_drift = peer.info.as_ref().and_then(|i| i.drift_version()).is_some();
    if let Some(k) = &local.device_key {
        session.set_trust(k.clone(), conn_auth, peer_drift);
    }
    if peer_drift {
        session.set_drift(our_mode, local.zip.unwrap_or_else(crate::compress::ours));
        session.set_direct_follows(direct_follows);
        session.set_resumes();
    }
    let mut order: Vec<i64> = vec![]; // payload ids, as announced
    let mut tops = HashMap::new();
    // for continuing this share on another connection
    let mut share = cfg.share;
    let mut secret = conn_keys.resume_secret();
    let mut announced: Vec<drift_core::sharing::IncomingFile> = vec![];
    let mut has_texts = false;
    let mut kept: HashMap<i64, Kept> = HashMap::new();
    let mut taken_over: Option<Arc<tokio::sync::Notify>> = None;
    let mut reorder = crate::dual::Reorder::default();
    let mut side: Option<Side> = None;
    let (side_tx, mut side_rx) = mpsc::unbounded_channel::<Result<(BoxRead, drift_core::secure::Opener)>>();
    let mut decision: Option<oneshot::Receiver<bool>> = None;
    let mut open: HashMap<i64, OpenFile> = HashMap::new();
    let mut total: u64 = 0;
    let mut received: u64 = 0;
    let mut window = (Instant::now(), 0u64);
    // F4 stall watchdog: last time file bytes arrived while a file was in progress.
    let mut last_data = Instant::now();
    let mut watchdog = tokio::time::interval(Duration::from_millis(500));
    watchdog.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut last_report = Instant::now();

    let result: Result<()> = async {
        loop {
            let actions: Vec<Action> = tokio::select! {
                f = frames.recv() => {
                    let frame = match f {
                        Some(Ok(f)) => f,
                        Some(Err(e)) => {
                            if matches!(session.state(), State::Done | State::Rejected) { return Ok(()); }
                            return Err(anyhow!(e));
                        }
                        None => return Ok(()),
                    };
                    let v1 = frame.v1.as_ref();
                    match payload::frame_type(&frame) {
                        nc::v1_frame::FrameType::KeepAlive => {
                            let ka = v1.and_then(|v| v.keep_alive.clone()).unwrap_or_default();
                            if !ka.ack.unwrap_or(false) {
                                writer.send(payload::keep_alive(true, ka.seq_num.unwrap_or(0)));
                            }
                            vec![]
                        }
                        nc::v1_frame::FrameType::BandwidthUpgradeNegotiation => {
                            let b = v1.and_then(|v| v.bandwidth_upgrade_negotiation.clone()).unwrap_or_default();
                            match BwuEvent::try_from(b.event_type.unwrap_or(0)) {
                                Ok(e @ (BwuEvent::LastWriteToPriorChannel | BwuEvent::SafeToClosePriorChannel)) => {
                                    channel::on_peer_bwu_shutdown(&writer, e);
                                }
                                _ => upgrader.on_peer_frame(&b),
                            }
                            vec![]
                        }
                        nc::v1_frame::FrameType::BandwidthUpgradeRetry => {
                            upgrader.on_peer_retry();
                            vec![]
                        }
                        _ => match payload::index(&frame).filter(|_| session.drift().agreed(our_mode) == Mode::Dual) {
                            Some(i) => in_order(&mut session, reorder.push(i, frame)?)?,
                            None => session.on_frame(&frame)?,
                        },
                    }
                }
                // Dual mode: the sender connected the second link
                Some(r) = side_rx.recv() => {
                    match r {
                        Ok((rd, opener)) => {
                            tracing::info!("second link connected");
                            // (keep the switch: the reader ends without it)
                            let (frames, _switch) = spawn_reader(rd, opener, None);
                            side = Some(Side::Open { frames, _switch });
                        }
                        Err(e) => tracing::info!("no second link: {e:#}"),
                    }
                    vec![]
                }
                f = async { match side.as_mut() { Some(Side::Open { frames, .. }) => frames.recv().await, _ => std::future::pending().await } } => {
                    match f {
                        Some(Ok(frame)) => match payload::index(&frame) {
                            Some(i) => {
                                let mut out = in_order(&mut session, reorder.push(i, frame)?)?;
                                out.extend(session.dual(DualFrame { arrived: vec![i], ..Default::default() }));
                                out
                            }
                            None => vec![],
                        },
                        _ => {
                            tracing::info!("second link closed");
                            side = Some(Side::Over);
                            session.dual(DualFrame { closed: Some(true), ..Default::default() })
                        }
                    }
                }
                _ = watchdog.tick() => {
                    // The bootstrap (Bluetooth) is slow but steady (~3.4 s per 512 KB
                    // chunk), so it gets a 4x longer limit than an upgraded link.
                    if awaiting_hello && connected.elapsed() > Duration::from_secs(3) {
                        awaiting_hello = false; // never came: go by our own mode
                        upgrader.set_ladder(allow(our_mode, &ladder));
                    }
                    let limit = match upgrader.active {
                        // shared Wi-Fi can be weak and pause for longer than a direct link that works
                        Some(Rung::Lan | Rung::PeerHostedLan) => cfg.stall_timeout * if upgrader.busy() { 6 } else { 3 },
                        Some(_) => cfg.stall_timeout,
                        None => cfg.stall_timeout * 4,
                    };
                    let stalled = session.state() == State::Receiving
                        && !open.is_empty()
                        && last_data.elapsed() >= limit;
                    if stalled {
                        let medium = upgrader.active.map(Medium::Upgraded).unwrap_or(Medium::Bootstrap);
                        tracing::warn!(?medium, after = ?last_data.elapsed(), "link stalled");
                        upgrader.on_stall();
                        if session.drift().share().is_none() || has_texts {
                            let _ = events.send(ReceiveEvent::Stalled { medium, after: last_data.elapsed() });
                            // Keep the .part file (don't delete it below), with everything that
                            // arrived: the writer still buffers up to 1 MiB.
                            for (_, mut of) in open.drain() {
                                let _ = of.file.flush().await;
                            }
                        }
                        return Err(anyhow!("link stalled"));
                    }
                    vec![]
                }
                Some(ev) = upgrade_events.recv() => {
                    // Setup time is only known on success; capture it before handing over.
                    let setup = match &ev { crate::upgrade::UpgradeEvent::Ready { setup, .. } => Some(*setup), _ => None };
                    if let Some(rung) = upgrader.on_event(ev) {
                        let medium = if single_hop && matches!(rung, Rung::Lan | Rung::PeerHostedLan) { Medium::SameHotspot } else { Medium::Upgraded(rung) };
                        let _ = events.send(ReceiveEvent::MediumChanged { medium, setup });
                        // a new link gets its full time: the old one may have been slow, or waiting for this
                        last_data = Instant::now();
                    }
                    vec![]
                }
                _ = async { cfg.cancel.as_ref().unwrap().notified().await }, if cfg.cancel.is_some() => {
                    tracing::info!("cancelled on the PC");
                    decision = None;
                    session.cancel_local()
                }
                _ = async { taken_over.as_ref().unwrap().notified().await }, if taken_over.is_some() => {
                    return Err(anyhow!("the sender moved to another connection"));
                }
                d = async { decision.as_mut().unwrap().await }, if decision.is_some() => {
                    decision = None;
                    if d.unwrap_or(false) {
                        upgrader.allow_disruptive();
                        session.accept()
                    } else {
                        session.reject()
                    }
                }
            };

            if let Some(k) = session.peer_key() && (cfg.trusts.0)(k) {
                upgrader.set_trusted();
            }
            if taken_over.is_none() && session.state() == State::Receiving && let Some((id, _)) = session.drift().share() {
                taken_over = Some(resume::running(*id, secret));
            }
            if awaiting_hello && session.drift().greeted() {
                awaiting_hello = false;
                let mode = session.drift().agreed(our_mode);
                tracing::info!(ours = our_mode.name(), used = mode.name(), "connection mode");
                let _ = events.send(ReceiveEvent::Mode(mode));
                upgrader.set_ladder(allow(mode, &ladder));
            }
            // Dual: the direct link is up, so offer the network as a second one
            if side.is_none() && session.state() == State::Receiving && upgrader.settled_on_direct() && session.drift().agreed(our_mode) == Mode::Dual {
                side = Some(Side::Over); // one try per share
                match offer_side(peer.ip).await {
                    Ok((listener, ip, port)) => {
                        tracing::info!(%ip, "offering the network as a second link");
                        for a in session.dual(DualFrame { ip: Some(ip.octets().to_vec()), port: Some(port as i32), ..Default::default() }) {
                            if let Action::Send(f) = a {
                                writer.send(f);
                            }
                        }
                        let (tx, hs) = (side_tx.clone(), conn_keys.clone());
                        tokio::spawn(async move { let _ = tx.send(crate::dual::accept(listener, &hs).await); });
                    }
                    Err(e) => tracing::info!("no second link: {e:#}"),
                }
            }

            // (some actions bring more)
            let mut more: std::collections::VecDeque<Action> = actions.into();
            while let Some(a) = more.pop_front() {
                match a {
                    Action::Send(f) => writer.send(f),
                    Action::Event(Event::Introduction { files, texts }) => {
                        (announced, has_texts) = (files.clone(), !texts.is_empty());
                        // back after its link died? Then carry on: the user said yes to it already
                        if let Some((id, proof)) = session.drift().share().filter(|(_, p)| !p.is_empty() && !has_texts) {
                            resume::take_over(id, &conn_auth, proof).await;
                        }
                        let back = session.drift().share().filter(|(_, proof)| !proof.is_empty()).and_then(|(id, proof)| {
                            Some((*id, resume::take(id, &conn_auth, proof, session.peer_key(), &files)?))
                        });
                        total = files.iter().map(|f| f.size.max(0) as u64).sum::<u64>() + texts.iter().map(|t| t.size.max(0) as u64).sum::<u64>();
                        order = files.iter().map(|f| f.payload_id).collect();
                        if back.as_ref().is_some_and(|(_, i)| i.given_up) {
                            more.extend(session.reject());
                            continue;
                        }
                        if let Some((id, mut i)) = back {
                            let have = i.have();
                            received = have.iter().zip(&files).map(|(h, f)| match h { Have::Saved => f.size.max(0) as u64, Have::Bytes(n) => *n }).sum();
                            window.1 = received;
                            tracing::info!(share = i.share, received, total, "continuing a share whose link died");
                            (share, secret, tops) = (i.share, i.secret, i.tops);
                            kept = order.iter().copied().zip(i.kept).collect();
                            let _ = events.send(ReceiveEvent::Resumed { share, received, total });
                            upgrader.allow_disruptive();
                            let proof = drift_core::resume::proof(&secret, drift_core::resume::RECEIVER, &id, &conn_auth);
                            let have: Vec<(i64, Have)> = order.iter().copied().zip(have).collect();
                            more.extend(session.resume(&have, proof));
                            continue;
                        }
                        let (tx, rx) = oneshot::channel();
                        decision = Some(rx);
                        let _ = events.send(ReceiveEvent::Request { peer: peer.name(), pin: pin.clone(), files, texts, drift: peer_drift, peer_key: session.peer_key().cloned(), decision: tx });
                    }
                    Action::FileOpen(f) => {
                        if let Some(Kept::Part { part, dest, bytes }) = kept.remove(&f.payload_id) {
                            use tokio::io::AsyncSeekExt;
                            let mut file = tokio::fs::OpenOptions::new().write(true).open(&part).await.with_context(|| format!("reopen {}", part.display()))?;
                            file.set_len(bytes).await?;
                            file.seek(std::io::SeekFrom::Start(bytes)).await?;
                            open.insert(f.payload_id, OpenFile { part, dest, file: tokio::io::BufWriter::with_capacity(1 << 20, file), bytes, started: Instant::now() });
                            continue;
                        }
                        let dir = folder_for(&cfg.download_dir, f.parent.as_deref(), &mut tops);
                        tokio::fs::create_dir_all(&dir).await?;
                        let name = if f.parent.is_some() { sanitize_kept(&f.name) } else { sanitize(&f.name) };
                        let dest = unique_path(&dir, &name);
                        let part = PathBuf::from(format!("{}.part", dest.display()));
                        let file = tokio::fs::File::create(&part).await.with_context(|| format!("create {}", part.display()))?;
                        crate::stats::reset();
                        open.insert(f.payload_id, OpenFile { part, dest, file: tokio::io::BufWriter::with_capacity(1 << 20, file), bytes: 0, started: Instant::now() });
                    }
                    Action::FileWrite { payload_id, data, .. } => {
                        let of = open.get_mut(&payload_id).ok_or_else(|| anyhow!("write to unopened file"))?;
                        let t = Instant::now();
                        of.file.write_all(&data).await?;
                        crate::stats::DISK_WRITE.add(t);
                        of.bytes += data.len() as u64;
                        received += data.len() as u64;
                        last_data = Instant::now();
                    }
                    Action::FileClose { payload_id } => {
                        if let Some(mut of) = open.remove(&payload_id) {
                            of.file.flush().await?;
                            crate::stats::report("receive pipeline", of.bytes, of.started.elapsed());
                            drop(of.file);
                            of.dest = place(&of.part, of.dest).await?;
                            mark_of_the_web(&of.dest).await;
                            kept.insert(payload_id, Kept::Saved);
                            let _ = events.send(ReceiveEvent::FileSaved { path: of.dest, bytes: of.bytes, index: order.iter().position(|i| *i == payload_id).unwrap_or(0) });
                            for a in session.file_saved(payload_id) {
                                if let Action::Send(f) = a {
                                    writer.send(f);
                                }
                            }
                        }
                    }
                    Action::FileAbort { payload_id } => {
                        if let Some(of) = open.remove(&payload_id) {
                            drop(of.file);
                            let _ = tokio::fs::remove_file(&of.part).await;
                        }
                    }
                    Action::Event(Event::FileProgress { .. }) => {
                        if last_report.elapsed() >= Duration::from_millis(250) {
                            let dt = window.0.elapsed().as_secs_f64().max(1e-3);
                            let bps = (received - window.1) as f64 / dt;
                            window = (Instant::now(), received);
                            last_report = Instant::now();
                            let _ = events.send(ReceiveEvent::Progress { received, total, bytes_per_sec: bps });
                        }
                    }
                    Action::Event(Event::Text { item, content }) => {
                        received += content.len() as u64;
                        let _ = events.send(ReceiveEvent::Text { item, content });
                    }
                    Action::Event(Event::Completed) => {
                        let _ = events.send(ReceiveEvent::Progress { received, total, bytes_per_sec: 0.0 });
                        let _ = events.send(ReceiveEvent::Completed);
                    }
                    Action::Event(Event::Cancelled) => {
                        let _ = events.send(ReceiveEvent::Cancelled);
                        return Ok(());
                    }
                    Action::Disconnect => {
                        if session.state() == State::Rejected {
                            let _ = events.send(ReceiveEvent::Declined);
                        }
                        // The phone shows "sent" once the receiver disconnects.
                        writer.send(payload::disconnection());
                        // The last bytes can land while we're moving to a new link. "Saved" and the goodbye
                        // are queued for that one: finish the move, or the sender never hears them.
                        let until = tokio::time::Instant::now() + Duration::from_secs(3);
                        while writer.mid_handover() {
                            let Ok(Some(Ok(f))) = tokio::time::timeout_at(until, frames.recv()).await else { break };
                            let event = f.v1.as_ref().and_then(|v| v.bandwidth_upgrade_negotiation.as_ref()).and_then(|b| b.event_type);
                            if let Some(e @ (BwuEvent::LastWriteToPriorChannel | BwuEvent::SafeToClosePriorChannel)) = event.and_then(|e| BwuEvent::try_from(e).ok()) {
                                channel::on_peer_bwu_shutdown(&writer, e);
                            }
                        }
                        return Ok(());
                    }
                }
            }
        }
    }
    .await;

    keepalive.abort();
    let was_joined = upgrader.active == Some(Rung::PhoneHosted);
    // The link died with files still to come (or right after the last one, before the sender could hear so):
    // keep what's there for a while, in case the sender comes back.
    let stop = taken_over;
    let id = session.drift().share().map(|s| s.0).filter(|_| !has_texts && !announced.is_empty());
    match (id, session.state()) {
        (Some(id), state @ (State::Receiving | State::Done)) => {
            for (payload, mut of) in open.drain() {
                let whole = of.file.flush().await.is_ok();
                kept.insert(payload, if whole { Kept::Part { part: of.part, dest: of.dest, bytes: of.bytes } } else { Kept::Nothing });
            }
            let files = Interrupted::describe(&announced);
            let kept = order.iter().map(|p| kept.remove(p).unwrap_or(Kept::Nothing)).collect();
            resume::keep(id, Interrupted { share, secret, peer: session.peer_key().cloned(), files, kept, tops, given_up: false });
            if state == State::Receiving {
                let _ = events.send(ReceiveEvent::Interrupted { share });
            }
        }
        _ => {
            // Abandoned partial files.
            let parts = open.drain().map(|(_, of)| of.part).chain(kept.drain().filter_map(|(_, k)| match k { Kept::Part { part, .. } => Some(part), _ => None }));
            for part in parts.collect::<Vec<_>>() {
                let _ = tokio::fs::remove_file(&part).await;
            }
        }
    }
    if let Some(s) = &stop {
        resume::ended(s); // kept by now: a waiting `take_over` goes on
    }
    drop(upgrader);
    drop(writer);
    let _ = tokio::time::timeout(Duration::from_secs(3), writer_task).await;
    // F5: a P2P-client session can leave a default route behind. Clean up only after we've left the
    // group (dropping the upgrader closes the link and its live route goes with it).
    if was_joined {
        let p = platform_for_cleanup.clone();
        match tokio::task::spawn_blocking(move || p.cleanup_routes()).await {
            Ok(Ok(n)) if n > 0 => tracing::info!(n, "removed stale Wi-Fi Direct routes"),
            Ok(Err(e)) => tracing::warn!("route cleanup failed: {e:#}"),
            _ => {}
        }
    }
    result
}


#[cfg(test)]
mod folder_tests {
    use super::*;

    #[test]
    fn a_sender_cannot_write_outside_the_download_folder() {
        let dir = std::env::temp_dir().join("drift-folder-test-none");
        for parent in ["../../etc", "..\\..\\Windows", "/etc/cron.d", "C:\\Windows", "a/../../b", "...", " .. / .. ", "\\\\host\\share"] {
            let got = folder_for(&dir, Some(parent), &mut HashMap::new());
            assert!(got.starts_with(&dir), "{parent}: {got:?}");
            let rest = got.strip_prefix(&dir).unwrap();
            assert!(rest.components().all(|c| matches!(c, std::path::Component::Normal(_))), "{parent}: {got:?}");
        }
        assert_eq!(folder_for(&dir, None, &mut HashMap::new()), dir);
        assert_eq!(sanitize_kept(".git"), ".git");
        assert_eq!(sanitize_kept("../x"), "x");
    }

    #[tokio::test]
    async fn a_file_that_appeared_meanwhile_is_kept() {
        let dir = std::env::temp_dir().join(format!("drift-place-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (part, dest) = (dir.join("a.txt.part"), dir.join("a.txt"));
        std::fs::write(&part, "new").unwrap();
        std::fs::write(&dest, "theirs").unwrap();
        let got = place(&part, dest.clone()).await.unwrap();
        assert_eq!(got, dir.join("a (1).txt"));
        assert_eq!((std::fs::read(&dest).unwrap(), std::fs::read(&got).unwrap()), (b"theirs".to_vec(), b"new".to_vec()));
        assert!(!part.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn device_names_are_not_files() {
        assert_eq!(sanitize("nul.txt"), "_nul.txt");
        assert_eq!(sanitize("COM1"), "_COM1");
        assert_eq!(sanitize("console.txt"), "console.txt");
    }
}
