//! A pretend BlueZ on a private bus: one adapter, adverts that anyone scanning hears, and Bluetooth links as
//! plain sockets. Whole shares run over "Bluetooth" with it, and no radio is touched. It is as strict as
//! the real one where that has mattered: bluetoothd reads an advert back from the program that registers it,
//! and forgets a program's things when it leaves the bus.
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::os::unix::net::UnixListener;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use zbus::message::Header;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy, interface};

pub const MAC: &str = "02:00:00:00:00:01";
const HCI: &str = "/org/bluez/hci0";

#[derive(Default)]
pub struct State {
    pub off: bool,
    /// owner -> service data (uuid, bytes)
    pub adverts: HashMap<String, (String, Vec<u8>)>,
    pub scanning: HashSet<String>,
    /// owner, path, uuid
    pub profiles: Vec<(String, OwnedObjectPath, String)>,
    /// registered agents (owner, path), and those that asked to be the default: the last one answers
    pub agents: Vec<(String, OwnedObjectPath)>,
    pub defaults: Vec<(String, OwnedObjectPath)>,
    pub connectable: bool,
    /// callers want to pair for real: a question with a code to compare
    pub pairing: bool,
}
pub type Shared = Arc<Mutex<State>>;

struct Root(Shared);
struct Hci(Shared);
struct Adverts(Shared);
struct Profiles(Shared);
struct Agents(Shared);

fn who(h: &Header<'_>) -> String {
    h.sender().map(|s| s.to_string()).unwrap_or_default()
}

fn own(v: Value<'_>) -> OwnedValue {
    v.try_to_owned().unwrap()
}

#[interface(name = "org.freedesktop.DBus.ObjectManager")]
impl Root {
    fn get_managed_objects(&self) -> HashMap<OwnedObjectPath, HashMap<String, HashMap<String, OwnedValue>>> {
        let adapter = HashMap::from([("Address".into(), own(MAC.into())), ("Powered".into(), own((!self.0.lock().unwrap().off).into()))]);
        let adverts = HashMap::from([("SupportedSecondaryChannels".into(), own(vec!["1M", "2M"].into()))]);
        let i = HashMap::from([("org.bluez.Adapter1".into(), adapter), ("org.bluez.LEAdvertisingManager1".into(), adverts)]);
        HashMap::from([(OwnedObjectPath::try_from(HCI).unwrap(), i)])
    }
}

#[interface(name = "org.bluez.Adapter1")]
impl Hci {
    fn set_discovery_filter(&self, f: HashMap<String, OwnedValue>) -> zbus::fdo::Result<()> {
        let le = f.get("Transport").is_some_and(|t| **t == Value::from("le"));
        if le { Ok(()) } else { Err(zbus::fdo::Error::InvalidArgs("the test wants an LE-only scan".into())) }
    }
    #[zbus(property)]
    fn connectable(&self) -> bool {
        self.0.lock().unwrap().connectable
    }
    #[zbus(property)]
    fn set_connectable(&self, on: bool) {
        self.0.lock().unwrap().connectable = on;
    }
    #[zbus(property)]
    fn discoverable(&self) -> bool {
        false
    }
    fn start_discovery(&self, #[zbus(header)] h: Header<'_>) {
        self.0.lock().unwrap().scanning.insert(who(&h));
    }
}

#[interface(name = "org.bluez.LEAdvertisingManager1")]
impl Adverts {
    async fn register_advertisement(&self, #[zbus(connection)] c: &Connection, #[zbus(header)] h: Header<'_>, path: OwnedObjectPath, _o: HashMap<String, OwnedValue>) -> zbus::fdo::Result<()> {
        let bad = |e: &str| zbus::fdo::Error::InvalidArgs(e.into());
        let owner = who(&h);
        let p = Proxy::new(c, owner.clone(), path, "org.freedesktop.DBus.Properties").await?;
        let props: HashMap<String, OwnedValue> = p.call("GetAll", &("org.bluez.LEAdvertisement1",)).await?;
        if props.get("Type").is_none_or(|t| **t != Value::from("broadcast") && **t != Value::from("peripheral")) {
            return Err(bad("Type"));
        }
        let data: HashMap<String, OwnedValue> = props.get("ServiceData").ok_or(bad("ServiceData"))?.try_clone().unwrap().try_into().map_err(|_| bad("ServiceData"))?;
        let (uuid, bytes) = data.into_iter().next().ok_or(bad("empty"))?;
        let bytes: Vec<u8> = bytes.try_into().map_err(|_| bad("bytes"))?;
        if bytes.len() > 247 {
            return Err(bad("too long"));
        }
        self.0.lock().unwrap().adverts.insert(owner, (uuid, bytes));
        Ok(())
    }
}

#[interface(name = "org.bluez.ProfileManager1")]
impl Profiles {
    fn register_profile(&self, #[zbus(header)] h: Header<'_>, path: OwnedObjectPath, uuid: String, o: HashMap<String, OwnedValue>) -> zbus::fdo::Result<()> {
        let ok = o.get("Channel").is_some_and(|c| **c == Value::from(0u16)) && o.get("RequireAuthentication").is_some_and(|c| **c == Value::from(false));
        if !ok {
            return Err(zbus::fdo::Error::InvalidArgs("needs a free channel and no pairing".into()));
        }
        self.0.lock().unwrap().profiles.push((who(&h), path, uuid));
        Ok(())
    }
}

#[interface(name = "org.bluez.AgentManager1")]
impl Agents {
    fn register_agent(&self, #[zbus(header)] h: Header<'_>, path: OwnedObjectPath, _capability: String) {
        self.0.lock().unwrap().agents.push((who(&h), path));
    }
    fn request_default_agent(&self, #[zbus(header)] h: Header<'_>, path: OwnedObjectPath) -> zbus::fdo::Result<()> {
        let me = (who(&h), path);
        let mut s = self.0.lock().unwrap();
        if !s.agents.contains(&me) {
            return Err(zbus::fdo::Error::Failed("no such agent".into()));
        }
        s.defaults.retain(|a| *a != me);
        s.defaults.push(me);
        Ok(())
    }
    fn unregister_agent(&self, #[zbus(header)] h: Header<'_>, path: OwnedObjectPath) {
        let me = (who(&h), path);
        let mut s = self.0.lock().unwrap();
        s.agents.retain(|a| *a != me);
        s.defaults.retain(|a| *a != me);
    }
}

/// Take the name on `bus` and serve; links come in on the socket at `calls` (see DRIFT_FAKE_RFCOMM).
pub async fn start(bus: &str, calls: &std::path::Path) -> zbus::Result<(Connection, Shared)> {
    let st = Shared::default();
    let c = zbus::connection::Builder::address(bus)?
        .serve_at("/", Root(st.clone()))?
        .serve_at(HCI, Hci(st.clone()))?
        .serve_at(HCI, Adverts(st.clone()))?
        .serve_at("/org/bluez", Profiles(st.clone()))?
        .serve_at("/org/bluez", Agents(st.clone()))?
        .name("org.bluez")?
        .build()
        .await?;

    // who leaves the bus takes their things along
    let mut gone = zbus::fdo::DBusProxy::new(&c).await?.receive_name_owner_changed().await?;
    let s = st.clone();
    tokio::spawn(async move {
        while let Some(m) = gone.next().await {
            let Ok(a) = m.args() else { continue };
            if a.new_owner().is_none() {
                let mut s = s.lock().unwrap();
                let name = a.name().to_string();
                s.adverts.remove(&name);
                s.scanning.remove(&name);
                s.profiles.retain(|p| p.0 != name);
                s.agents.retain(|a| a.0 != name);
                s.defaults.retain(|a| a.0 != name);
            }
        }
    });

    // everything on the air reaches whoever scans: once as a new device, then as changes
    let (s, bus) = (st.clone(), c.clone());
    tokio::spawn(async move {
        let mut met = HashSet::new();
        loop {
            tokio::time::sleep(Duration::from_millis(200)).await;
            let air: Vec<_> = {
                let s = s.lock().unwrap();
                if s.scanning.is_empty() || s.off { vec![] } else { s.adverts.iter().map(|(k, v)| (k.clone(), v.clone())).collect() }
            };
            for (owner, (uuid, bytes)) in air {
                let dev = format!("{HCI}/dev_{}", owner.replace([':', '.'], "_"));
                let data = HashMap::from([(uuid, Value::from(bytes))]);
                let props = HashMap::from([("ServiceData", Value::from(data))]);
                let _ = if met.insert(owner) {
                    let path = OwnedObjectPath::try_from(dev).unwrap();
                    bus.emit_signal(None::<&str>, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded", &(path, HashMap::from([("org.bluez.Device1", props)]))).await
                } else {
                    bus.emit_signal(None::<&str>, dev, "org.freedesktop.DBus.Properties", "PropertiesChanged", &("org.bluez.Device1", props, Vec::<&str>::new())).await
                };
            }
        }
    });

    let listener = UnixListener::bind(calls).map_err(|e| zbus::Error::InputOutput(Arc::new(e)))?;
    let (s, bus, rt) = (st.clone(), c.clone(), tokio::runtime::Handle::current());
    std::thread::spawn(move || {
        for mut sock in listener.incoming().flatten() {
            let mut ask = [0u8; 22];
            if sock.read_exact(&mut ask).is_err() {
                continue;
            }
            let h: String = ask[6..].iter().map(|b| format!("{b:02x}")).collect();
            let uuid = format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]);
            if !s.lock().unwrap().connectable {
                eprintln!("the adapter takes no calls");
                continue;
            }
            let profiles: Vec<_> = s.lock().unwrap().profiles.iter().filter(|p| p.2 == uuid).map(|p| (p.0.clone(), p.1.clone())).collect();
            let (bus, s) = (bus.clone(), s.clone());
            rt.spawn(async move {
                // the last to offer it, as a caller's own service isn't who it means
                let Some((owner, path)) = profiles.into_iter().next_back() else { return };
                let Ok(p) = Proxy::new(&bus, owner, path, "org.bluez.Profile1").await else { return };
                let dev = OwnedObjectPath::try_from(format!("{HCI}/dev_02_00_00_00_00_02")).unwrap();
                // as with a real phone: the link comes up, and 0.4 s later the security question goes to
                // whoever is the default agent then. Nobody there, or a no: that's the end of it.
                let props = HashMap::from([("Connected", Value::from(true)), ("Paired", Value::from(false))]);
                let _ = bus.emit_signal(None::<&str>, "/", "org.freedesktop.DBus.ObjectManager", "InterfacesAdded", &(&dev, HashMap::from([("org.bluez.Device1", props)]))).await;
                tokio::time::sleep(Duration::from_millis(400)).await;
                let (agent, pairing) = {
                    let s = s.lock().unwrap();
                    (s.defaults.last().cloned(), s.pairing)
                };
                let Some((who, at)) = agent else { return eprintln!("nobody answered the security question") };
                let Ok(a) = Proxy::new(&bus, who, at, "org.bluez.Agent1").await else { return };
                let r: zbus::Result<()> = if pairing { a.call("RequestConfirmation", &(&dev, 123456u32)).await } else { a.call("RequestAuthorization", &(&dev,)).await };
                if let Err(e) = r {
                    return eprintln!("refused: {e}");
                }
                let fd = zbus::zvariant::Fd::from(std::os::fd::OwnedFd::from(sock));
                let r: zbus::Result<()> = p.call("NewConnection", &(dev, fd, HashMap::<&str, Value>::new())).await;
                if let Err(e) = r {
                    eprintln!("NewConnection: {e}");
                }
            });
        }
    });
    Ok((c, st))
}
