//! The part of Wi-Fi Direct that needs root, as a system bus service:
//! `Join(ssid, passphrase, MHz) -> (our address, the phone's)`, and `Check`, which says if it could.
//! `Firewall` says whether this PC's firewall hides phones: only root may look.
//!
//! What keeps it small and safe: only names a phone gives its groups (`DIRECT-xx…`), only for whoever
//! sits at the PC (polkit), nothing is saved, and the group lasts no longer than the caller's bus
//! connection. It runs only while it's needed.
//!
//! How it joins, and why like this (NetworkManager 1.56, wpa_supplicant 2.11):
//! - NetworkManager can only pair by push button, and it closes any group it didn't start. wpa_supplicant can
//!   join by passphrase, with no question on the phone.
//! - So NetworkManager starts connecting to that phone (stage "config", where it takes the next group that
//!   appears), we cancel its push-button attempt, and have wpa_supplicant join by passphrase. NetworkManager takes that
//!   group as its own: it sets the address, and cleans up afterwards.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use tokio::sync::Mutex;
use zbus::message::Header;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, fdo, interface};

const NAME: &str = "io.github.dan_el_7.Drift.Direct";
const PATH: &str = "/io/github/dan_el_7/Drift/Direct";
/// Raised when Drift needs a newer helper than before (platform-linux/src/direct.rs says which).
/// 2: `Firewall`.
const VERSION: u32 = 2;

const WPA: &str = "fi.w1.wpa_supplicant1";
const WPA_PATH: &str = "/fi/w1/wpa_supplicant1";
const WPA_IFACE: &str = "fi.w1.wpa_supplicant1.Interface";
const WPA_BSS: &str = "fi.w1.wpa_supplicant1.BSS";
const WPA_PEER: &str = "fi.w1.wpa_supplicant1.Peer";
const WPA_P2P: &str = "fi.w1.wpa_supplicant1.Interface.P2PDevice";
const NM: &str = "org.freedesktop.NetworkManager";
const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_DEVICE: &str = "org.freedesktop.NetworkManager.Device";
const NM_ACTIVE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";
/// polkit action: allowed for the active local user, see packaging/linux/helper.
const ACTION: &str = "io.github.dan_el_7.Drift.direct";

const NM_WIFI_P2P: u32 = 30;
const NM_DISCONNECTED: u32 = 30;
const NM_CONFIG: u32 = 50;
const NM_ACTIVATED: u32 = 100;
const NM_FAILED: u32 = 120;

/// Android's address in every group it hosts.
const HOST: &str = "192.168.49.1";
/// The phone answers within 0.3 s or not at all (it's on its other channel just then): ask again soon.
const KNOCK: Duration = Duration::from_secs(1);
const KNOCKS: usize = 8;
/// Gone after this long with nothing to do; the bus starts it again.
const IDLE: Duration = Duration::from_secs(30);

type Dict<'a> = HashMap<&'a str, Value<'a>>;

struct Group {
    ssid: String,
    local_ip: String,
    active: OwnedObjectPath,
    /// Bus connections using it.
    users: Vec<String>,
}

#[derive(Default)]
struct State {
    group: Option<Group>,
    /// Set whenever the last thing to do ended.
    idle_since: Option<Instant>,
}

struct Direct {
    state: Arc<Mutex<State>>,
}

#[interface(name = "io.github.dan_el_7.Drift.Direct1")]
impl Direct {
    /// Our version, and why joining can't work here: "" (it can), "unsupported" or "off".
    async fn check(&self, #[zbus(connection)] bus: &Connection) -> (u32, &'static str) {
        let mut st = self.state.lock().await;
        if st.group.is_none() {
            st.idle_since = Some(Instant::now());
        }
        let why = match nm_device(bus).await {
            Err(_) => "unsupported", // no NetworkManager, or a card without Wi-Fi Direct
            Ok((dev, name)) => match wpa_interface(bus, &name).await {
                _ if get::<u32>(bus, NM, &dev, NM_DEVICE, "State").await.is_ok_and(|s| s < NM_DISCONNECTED) => "off",
                Err(_) => "unsupported", // iwd
                Ok(_) => "",
            },
        };
        (VERSION, why)
    }

    /// "blocked" if firewalld drops phones' answers to a search (mDNS) on every network we're on, else "".
    /// (ufw lets mDNS in by itself.)
    async fn firewall(&self, #[zbus(connection)] bus: &Connection) -> &'static str {
        let mut st = self.state.lock().await;
        if st.group.is_none() {
            st.idle_since = Some(Instant::now());
        }
        match hides_phones(bus).await {
            Ok(true) => "blocked",
            Ok(false) => "",
            Err(e) => {
                eprintln!("couldn't look at the firewall: {e:#}");
                ""
            }
        }
    }

    async fn join(&self, #[zbus(header)] h: Header<'_>, #[zbus(connection)] bus: &Connection, ssid: String, passphrase: String, frequency: u32) -> fdo::Result<(String, String)> {
        let user = h.sender().ok_or_else(|| fdo::Error::AccessDenied("who's asking?".into()))?.to_string();
        if !allowed(bus, &user).await.unwrap_or(false) {
            return Err(fdo::Error::AccessDenied("only for the person using this PC".into()));
        }
        if !valid(&ssid, &passphrase, frequency) {
            return Err(fdo::Error::InvalidArgs("not a Wi-Fi Direct group".into()));
        }
        let mut st = self.state.lock().await; // one join at a time
        st.idle_since = None;
        let r = enter(bus, &mut st, &user, &ssid, &passphrase, frequency).await;
        // it may have gone while we joined, before there was a group to let go of
        let gone = !matches!(fdo::DBusProxy::new(bus).await?.name_has_owner(user.as_str().try_into().map_err(zbus::Error::from)?).await, Ok(true));
        if gone {
            leave(bus, &mut st, &user).await;
        }
        if st.group.is_none() {
            st.idle_since = Some(Instant::now());
        }
        r.map(|local| (local, HOST.to_string())).map_err(|e| {
            eprintln!("couldn't join: {e:#}");
            fdo::Error::Failed(format!("{e:#}"))
        })
    }
}

async fn hides_phones(bus: &Connection) -> Result<bool> {
    const FW: &str = "org.fedoraproject.FirewallD1";
    const FW_PATH: &str = "/org/fedoraproject/FirewallD1";
    const FW_ZONE: &str = "org.fedoraproject.FirewallD1.zone";
    // asking must not start a firewall that's off
    if !fdo::DBusProxy::new(bus).await?.name_has_owner(FW.try_into()?).await? {
        return Ok(false);
    }
    let default: String = bus.call_method(Some(FW), FW_PATH, Some(FW), "getDefaultZone", &()).await?.body().deserialize()?;
    let mut hidden = false;
    for d in get::<Vec<OwnedObjectPath>>(bus, NM, NM_PATH, NM, "AllDevices").await? {
        let kind = get::<u32>(bus, NM, d.as_str(), NM_DEVICE, "DeviceType").await.unwrap_or(0);
        if !matches!(kind, 1 | 2) || get::<u32>(bus, NM, d.as_str(), NM_DEVICE, "State").await.ok() != Some(NM_ACTIVATED) {
            continue; // only cable and Wi-Fi in use
        }
        let name: String = get(bus, NM, d.as_str(), NM_DEVICE, "Interface").await?;
        let zone: String = bus.call_method(Some(FW), FW_PATH, Some(FW_ZONE), "getZoneOfInterface", &(name,)).await?.body().deserialize()?;
        let zone = if zone.is_empty() { &default } else { &zone };
        let all: HashMap<String, OwnedValue> = bus.call_method(Some(FW), FW_PATH, Some(FW_ZONE), "getZoneSettings2", &(zone,)).await?.body().deserialize()?;
        let trusted = all.get("target").and_then(|t| <&str>::try_from(t).ok()) == Some("ACCEPT");
        let service: bool = bus.call_method(Some(FW), FW_PATH, Some(FW_ZONE), "queryService", &(zone, "mdns")).await?.body().deserialize()?;
        let port: bool = bus.call_method(Some(FW), FW_PATH, Some(FW_ZONE), "queryPort", &(zone, "5353", "udp")).await?.body().deserialize()?;
        if trusted || service || port {
            return Ok(false); // phones can answer there
        }
        hidden = true;
    }
    Ok(hidden)
}

/// A phone's group, and nothing that could mean something else to anyone.
fn valid(ssid: &str, passphrase: &str, mhz: u32) -> bool {
    let name = ssid.strip_prefix("DIRECT-").is_some_and(|n| n.len() >= 2) && ssid.len() <= 32 && ssid.bytes().all(|b| (0x20..0x7f).contains(&b));
    let pass = (8..=63).contains(&passphrase.len()) && passphrase.bytes().all(|b| (0x20..0x7f).contains(&b));
    name && pass && (mhz == 0 || (2412..=7125).contains(&mhz))
}

async fn allowed(bus: &Connection, user: &str) -> Result<bool> {
    let subject = ("system-bus-name", HashMap::from([("name", Value::from(user))]));
    let none: HashMap<&str, &str> = HashMap::new();
    let r = bus
        .call_method(Some("org.freedesktop.PolicyKit1"), "/org/freedesktop/PolicyKit1/Authority", Some("org.freedesktop.PolicyKit1.Authority"), "CheckAuthorization", &(subject, ACTION, none, 0u32, ""))
        .await?;
    let (ok, _, _): (bool, bool, HashMap<String, String>) = r.body().deserialize()?;
    Ok(ok)
}

async fn get<T>(bus: &Connection, dest: &str, path: &str, iface: &str, prop: &str) -> Result<T>
where
    T: TryFrom<OwnedValue>,
    T::Error: std::error::Error + Send + Sync + 'static,
{
    let v: OwnedValue = bus.call_method(Some(dest), path, Some(PROPERTIES), "Get", &(iface, prop)).await?.body().deserialize()?;
    T::try_from(v).with_context(|| format!("{prop} has another type"))
}

async fn enter(bus: &Connection, st: &mut State, user: &str, ssid: &str, passphrase: &str, mhz: u32) -> Result<String> {
    if let Some(g) = &mut st.group {
        let up = get::<u32>(bus, NM, g.active.as_str(), NM_ACTIVE, "State").await.is_ok_and(|s| s == 2);
        if up && g.ssid == ssid {
            g.users.push(user.to_string());
            return Ok(g.local_ip.clone());
        }
        if up {
            bail!("already linked to another phone");
        }
        st.group = None; // the phone ended it
    }
    let (local_ip, active) = join(bus, ssid, passphrase, mhz).await?;
    st.group = Some(Group { ssid: ssid.to_string(), local_ip: local_ip.clone(), active, users: vec![user.to_string()] });
    Ok(local_ip)
}

async fn leave(bus: &Connection, st: &mut State, user: &str) {
    let Some(g) = &mut st.group else { return };
    g.users.retain(|u| u != user);
    if g.users.is_empty() {
        let _ = bus.call_method(Some(NM), NM_PATH, Some(NM), "DeactivateConnection", &g.active).await;
        eprintln!("left {}", g.ssid);
        st.group = None;
        st.idle_since = Some(Instant::now());
    }
}

/// Undoes what a failed join left half done.
async fn join(bus: &Connection, ssid: &str, passphrase: &str, mhz: u32) -> Result<(String, OwnedObjectPath)> {
    // our own link would hide behind a home network with the same addresses
    if std::fs::read_to_string("/proc/net/route").is_ok_and(|r| r.lines().any(|l| l.split('\t').nth(1) == Some("0031A8C0"))) {
        bail!("192.168.49.x is in use on this PC");
    }
    let (nm_dev, nm_name) = nm_device(bus).await?;
    if get::<u32>(bus, NM, &nm_dev, NM_DEVICE, "State").await? != NM_DISCONNECTED {
        bail!("Wi-Fi Direct is off or in use on this PC"); // a wireless display, say
    }
    let wpa = wpa_interface(bus, &nm_name).await?;
    let stored: OwnedObjectPath =
        bus.call_method(Some(WPA), wpa.as_str(), Some(WPA_P2P), "AddPersistentGroup", &(Dict::from([("ssid", ssid.into()), ("psk", passphrase.into())]),)).await?.body().deserialize()?;
    let mut active = None;
    let r = join_stored(bus, &wpa, &stored, &nm_dev, ssid, mhz, &mut active).await;
    let _ = bus.call_method(Some(WPA), wpa.as_str(), Some(WPA_P2P), "RemovePersistentGroup", &(&stored,)).await;
    match (r, active) {
        (Ok(ip), Some(a)) => Ok((ip, a)),
        (r, a) => {
            if let Some(a) = a {
                let _ = bus.call_method(Some(NM), NM_PATH, Some(NM), "DeactivateConnection", &(a,)).await;
            }
            Err(r.err().unwrap_or_else(|| anyhow!("no connection")))
        }
    }
}

async fn join_stored(bus: &Connection, wpa: &str, stored: &OwnedObjectPath, nm_dev: &str, ssid: &str, mhz: u32, active: &mut Option<OwnedObjectPath>) -> Result<String> {
    let t = Instant::now();
    let p2p = |method: &'static str| bus.call_method(Some(WPA), wpa.to_string(), Some(WPA_P2P), method, &());
    let host = find_host(bus, wpa, ssid, mhz).await;
    let _ = p2p("StopFind").await;
    let host = host?;
    let found = t.elapsed();

    let local_ip = format!("192.168.49.{}", 150 + rand_below(100));
    let mac = host.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":");
    let address = HashMap::from([("address", Value::from(local_ip.as_str())), ("prefix", Value::from(24u32))]);
    let settings: HashMap<&str, Dict> = HashMap::from([
        ("connection", Dict::from([("id", "Drift direct link".into()), ("type", "wifi-p2p".into()), ("autoconnect", false.into())])),
        ("wifi-p2p", Dict::from([("peer", mac.as_str().into())])),
        // our own address: the phone's DHCP takes 3 s. Never a way to the internet.
        ("ipv4", Dict::from([("method", "manual".into()), ("never-default", true.into()), ("dad-timeout", 0i32.into()), ("address-data", vec![address].into())])),
        ("ipv6", Dict::from([("method", "disabled".into())])),
    ]);
    // never saved, and gone with us if we crash
    let options = Dict::from([("persist", "volatile".into()), ("bind-activation", "dbus-client".into())]);
    let nm_dev_path = zbus::zvariant::ObjectPath::try_from(nm_dev)?;
    let root = zbus::zvariant::ObjectPath::try_from("/")?;
    let (_, act, _): (OwnedObjectPath, OwnedObjectPath, HashMap<String, OwnedValue>) =
        bus.call_method(Some(NM), NM_PATH, Some(NM), "AddAndActivateConnection2", &(settings, nm_dev_path, root, options)).await?.body().deserialize()?;
    *active = Some(act);
    wait_state(bus, nm_dev, &[NM_CONFIG], Duration::from_secs(3)).await.context("NetworkManager didn't start")?;

    let started = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender(WPA)?.interface(WPA_P2P)?.build();
    let mut signals = MessageStream::for_match_rule(started, bus, None).await?;
    let mut group = Dict::from([("persistent_group_object", Value::from(stored.as_ref()))]);
    if mhz > 0 {
        group.insert("frequency", (mhz as i32).into());
    }
    let mut knocks = 0;
    loop {
        knocks += 1;
        // the push-button attempt, or our last knock
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = p2p("Cancel").await;
        bus.call_method(Some(WPA), wpa, Some(WPA_P2P), "GroupAdd", &(&group,)).await?;
        let in_ = async {
            while let Some(Ok(m)) = signals.next().await {
                if m.header().member().is_some_and(|m| m.as_str() == "GroupStarted") {
                    return true;
                }
            }
            false
        };
        match tokio::time::timeout(KNOCK, in_).await {
            Ok(true) => break,
            Ok(false) => bail!("the system bus closed"),
            Err(_) if knocks < KNOCKS => {}
            Err(_) => {
                let _ = p2p("Cancel").await;
                bail!("the phone didn't let us in");
            }
        }
    }
    wait_state(bus, nm_dev, &[NM_ACTIVATED], Duration::from_secs(5)).await.context("NetworkManager didn't take the link")?;
    eprintln!("joined {ssid} in {:.2} s (phone found after {:.2} s, {knocks} knocks)", t.elapsed().as_secs_f32(), found.as_secs_f32());
    Ok(local_ip)
}

async fn wait_state(bus: &Connection, dev: &str, want: &[u32], patience: Duration) -> Result<()> {
    let until = Instant::now() + patience;
    loop {
        let s = get::<u32>(bus, NM, dev, NM_DEVICE, "State").await?;
        if want.contains(&s) {
            return Ok(());
        }
        if s == NM_FAILED || s == NM_DISCONNECTED && until - Instant::now() < patience / 2 || Instant::now() >= until {
            bail!("it's in state {s}");
        }
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
}

/// NetworkManager's Wi-Fi Direct device, and its name.
async fn nm_device(bus: &Connection) -> Result<(String, String)> {
    let all: Vec<OwnedObjectPath> = get(bus, NM, NM_PATH, NM, "AllDevices").await.context("NetworkManager isn't running")?;
    for d in all {
        if get::<u32>(bus, NM, d.as_str(), NM_DEVICE, "DeviceType").await.is_ok_and(|t| t == NM_WIFI_P2P) {
            return Ok((d.to_string(), get(bus, NM, d.as_str(), NM_DEVICE, "Interface").await?));
        }
    }
    bail!("this PC's Wi-Fi has no Wi-Fi Direct")
}

/// wpa_supplicant's side of the same device: NetworkManager calls it "p2p-dev-wlan0", which is only a
/// real interface with some drivers. With the others it's "wlan0" itself.
async fn wpa_interface(bus: &Connection, nm_name: &str) -> Result<String> {
    let all: Vec<OwnedObjectPath> = get(bus, WPA, WPA_PATH, WPA, "Interfaces").await.context("wpa_supplicant isn't running")?;
    let wifi = nm_name.strip_prefix("p2p-dev-").unwrap_or(nm_name);
    let mut found = None;
    for i in all {
        let name: String = get(bus, WPA, i.as_str(), WPA_IFACE, "Ifname").await.unwrap_or_default();
        if name == nm_name {
            return Ok(i.to_string());
        }
        if name == wifi {
            found = Some(i.to_string());
        }
    }
    found.context("wpa_supplicant doesn't know this Wi-Fi device")
}

/// The phone's Wi-Fi Direct address, once wpa_supplicant lists it as a peer (NetworkManager connects to peers).
async fn find_host(bus: &Connection, wpa: &str, ssid: &str, mhz: u32) -> Result<[u8; 6]> {
    let until = Instant::now() + Duration::from_secs(7);
    let mut host = None;
    while Instant::now() < until {
        // only on the group's channel: quick, and the PC's own Wi-Fi hardly notices
        let mut how = Dict::from([("Timeout", 5i32.into())]);
        if mhz > 0 {
            how.insert("freq", mhz.into());
        }
        let _ = bus.call_method(Some(WPA), wpa, Some(WPA_P2P), "Find", &(how,)).await?;
        for _ in 0..12 {
            tokio::time::sleep(Duration::from_millis(80)).await;
            if host.is_none() {
                host = host_address(bus, wpa, ssid).await;
            }
            if let Some(h) = host
                && is_peer(bus, wpa, &h).await
            {
                return Ok(h);
            }
        }
    }
    bail!("the phone's group isn't in range")
}

async fn host_address(bus: &Connection, wpa: &str, ssid: &str) -> Option<[u8; 6]> {
    for b in get::<Vec<OwnedObjectPath>>(bus, WPA, wpa, WPA_IFACE, "BSSs").await.ok()? {
        if get::<Vec<u8>>(bus, WPA, b.as_str(), WPA_BSS, "SSID").await.is_ok_and(|s| s == ssid.as_bytes())
            && let Ok(ies) = get::<Vec<u8>>(bus, WPA, b.as_str(), WPA_BSS, "IEs").await
            && let Some(a) = p2p_device_address(&ies)
        {
            return Some(a);
        }
    }
    None
}

async fn is_peer(bus: &Connection, wpa: &str, address: &[u8; 6]) -> bool {
    for p in get::<Vec<OwnedObjectPath>>(bus, WPA, wpa, WPA_P2P, "Peers").await.unwrap_or_default() {
        if get::<Vec<u8>>(bus, WPA, p.as_str(), WPA_PEER, "DeviceAddress").await.is_ok_and(|a| a == address) {
            return true;
        }
    }
    false
}

/// From a group's beacon or probe response (Wi-Fi Direct spec, 4.1): vendor elements 50-6F-9A/9 together hold
/// attributes `[id][length le16][body]`; Device ID (3) and Device Info (13) both begin with the owner's address.
fn p2p_device_address(ies: &[u8]) -> Option<[u8; 6]> {
    let (mut attrs, mut rest) = (Vec::new(), ies);
    while let [id, len, tail @ ..] = rest {
        let body = tail.get(..*len as usize)?;
        if *id == 221 && let Some(p) = body.strip_prefix(&[0x50, 0x6f, 0x9a, 9]) {
            attrs.extend_from_slice(p);
        }
        rest = &tail[body.len()..];
    }
    let mut rest = &attrs[..];
    while let [id, lo, hi, tail @ ..] = rest {
        let body = tail.get(..u16::from_le_bytes([*lo, *hi]) as usize)?;
        if matches!(id, 3 | 13) {
            return body.first_chunk().copied();
        }
        rest = &tail[body.len()..];
    }
    None
}

fn rand_below(n: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    std::collections::hash_map::RandomState::new().build_hasher().finish() % n
}

pub fn run() -> Result<()> {
    tokio::runtime::Builder::new_current_thread().enable_all().build()?.block_on(serve())
}

async fn serve() -> Result<()> {
    let state = Arc::new(Mutex::new(State { group: None, idle_since: Some(Instant::now()) }));
    let bus = zbus::connection::Builder::system()?.serve_at(PATH, Direct { state: state.clone() })?.build().await?;
    // before taking the name, so nobody's leaving is missed
    let owners = MatchRule::builder().msg_type(zbus::message::Type::Signal).sender("org.freedesktop.DBus")?.member("NameOwnerChanged")?.arg(2, "")?.build();
    let mut owners = MessageStream::for_match_rule(owners, &bus, Some(256)).await?;
    bus.request_name(NAME).await.context("taking our name on the system bus")?;
    let mut tick = tokio::time::interval(Duration::from_secs(5));
    loop {
        tokio::select! {
            m = owners.next() => {
                let Some(Ok(m)) = m else { bail!("the system bus closed") };
                let Ok((name, _, _)) = m.body().deserialize::<(String, String, String)>() else { continue };
                let mut st = state.lock().await;
                leave(&bus, &mut st, &name).await;
            }
            _ = tick.tick() => {
                // busy joining: not idle
                let Ok(st) = state.try_lock() else { continue };
                if st.group.is_none() && st.idle_since.is_some_and(|t| t.elapsed() > IDLE) {
                    return Ok(());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_phones_group_gets_through() {
        assert!(valid("DIRECT-ab-Drift", "correcthorse", 5220));
        assert!(valid("DIRECT-ab", "12345678", 0));
        assert!(!valid("HomeWifi", "correcthorse", 5220), "a network, not a group");
        assert!(!valid("DIRECT-", "correcthorse", 5220));
        assert!(!valid("DIRECT-ab-Drift\n", "correcthorse", 5220));
        assert!(!valid(&format!("DIRECT-{}", "a".repeat(30)), "correcthorse", 5220));
        assert!(!valid("DIRECT-ab-Drift", "short", 5220));
        assert!(!valid("DIRECT-ab-Drift", &"p".repeat(64), 5220));
        assert!(!valid("DIRECT-ab-Drift", "correcthorse", 99));
    }

    #[test]
    fn the_owners_address_is_read_from_its_beacon() {
        let mac = [2, 1, 2, 3, 4, 5];
        let mut p2p = vec![0x50, 0x6f, 0x9a, 9, 2, 2, 0, 0x25, 0]; // capability first
        p2p.extend([3, 6, 0]);
        p2p.extend(mac);
        let mut ies = vec![0, 3, b'a', b'b', b'c', 221, 4, 0, 0x50, 0xf2, 1]; // SSID, someone else's vendor element
        ies.extend([221, p2p.len() as u8]);
        ies.extend(&p2p);
        assert_eq!(p2p_device_address(&ies), Some(mac));
        assert_eq!(p2p_device_address(&ies[..ies.len() - 1]), None, "cut short");
        assert_eq!(p2p_device_address(&[]), None);
        // split over two elements
        let (a, b) = p2p[4..].split_at(5);
        let mut two = vec![221, 4 + a.len() as u8, 0x50, 0x6f, 0x9a, 9];
        two.extend(a);
        two.extend([221, 4 + b.len() as u8, 0x50, 0x6f, 0x9a, 9]);
        two.extend(b);
        assert_eq!(p2p_device_address(&two), Some(mac));
    }
}
