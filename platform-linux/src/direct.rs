//! Wi-Fi Direct: joining a group the phone hosts, next to the PC's own Wi-Fi.
//!
//! Only root may ask wpa_supplicant to join a group by name and passphrase, so a small helper does it
//! (direct-helper/, started by the system bus). It's optional: without it Drift uses the
//! network or Bluetooth, and doesn't ask the phone to host.

use std::time::Duration;

use anyhow::{Context, Result};
use drift_net::upgrade::{BoxFuture, GroupOffer, JoinedGroup};
use zbus::Connection;

pub const NAME: &str = "io.github.dan_el_7.Drift.Direct";
const PATH: &str = "/io/github/dan_el_7/Drift/Direct";
const INTERFACE: &str = "io.github.dan_el_7.Drift.Direct1";
/// The oldest helper this Drift works with.
const NEEDS: u32 = 1;
/// The helper that came out with this Drift (`VERSION` in direct-helper/src/helper.rs). An older one that
/// still works is flagged, not refused.
pub const LATEST: u32 = 2;

/// Can this PC join a phone's direct link?
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Status {
    Ready,
    /// Yes, but there's a newer helper.
    Outdated,
    /// The helper isn't installed.
    Missing,
    /// It is, but too old for this Drift.
    Old,
    /// The card has no Wi-Fi Direct, or NetworkManager and wpa_supplicant don't run the Wi-Fi here.
    Unsupported,
    /// Wi-Fi is off just now.
    Off,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Ready => "ready",
            Status::Outdated => "outdated",
            Status::Missing => "missing",
            Status::Old => "old",
            Status::Unsupported => "unsupported",
            Status::Off => "off",
        }
    }

    fn from_check(version: u32, why: &str) -> Self {
        match why {
            _ if version < NEEDS => Status::Old,
            "" if version < LATEST => Status::Outdated,
            "" => Status::Ready,
            "off" => Status::Off,
            _ => Status::Unsupported,
        }
    }
}

/// Asks the helper (the bus starts it if it's installed).
pub async fn status() -> Status {
    let ask = async {
        let bus = Connection::system().await?;
        let r = bus.call_method(Some(NAME), PATH, Some(INTERFACE), "Check", &()).await?;
        let (version, why): (u32, String) = r.body().deserialize()?;
        zbus::Result::Ok(Status::from_check(version, &why))
    };
    match tokio::time::timeout(Duration::from_secs(3), ask).await {
        Ok(Ok(s)) => s,
        Ok(Err(e)) => {
            tracing::debug!("no Wi-Fi Direct helper: {e}");
            Status::Missing
        }
        Err(_) => Status::Off, // there, and busy joining for someone
    }
}

/// Does this PC's firewall hide phones? Only known with the helper (from version 2 on).
pub async fn firewall_hides_phones() -> bool {
    let ask = async {
        let bus = Connection::system().await?;
        let r = bus.call_method(Some(NAME), PATH, Some(INTERFACE), "Firewall", &()).await?;
        zbus::Result::Ok(r.body().deserialize::<String>()? == "blocked")
    };
    matches!(tokio::time::timeout(Duration::from_secs(3), ask).await, Ok(Ok(true)))
}

pub struct LinuxPlatform;

impl drift_net::Platform for LinuxPlatform {
    fn can_join(&self) -> BoxFuture<'_, bool> {
        Box::pin(async { matches!(status().await, Status::Ready | Status::Outdated) })
    }

    /// The link lasts as long as our bus connection (the guard): dropped, or Drift gone, and the helper leaves.
    fn join_group(&self, offer: GroupOffer) -> BoxFuture<'_, Result<JoinedGroup>> {
        Box::pin(async move {
            let bus = Connection::system().await.context("system bus")?;
            let args = (offer.ssid, offer.password, offer.frequency.max(0) as u32);
            let call = bus.call_method(Some(NAME), PATH, Some(INTERFACE), "Join", &args);
            let reply = tokio::time::timeout(Duration::from_secs(25), call).await.context("the Wi-Fi Direct helper didn't answer")??;
            let (local_ip, remote_ip): (String, String) = reply.body().deserialize()?;
            Ok(JoinedGroup { local_ip, remote_ip, guard: Box::new(bus) })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{LATEST, NEEDS, Status};

    #[test]
    fn what_the_helper_says() {
        assert_eq!(Status::from_check(LATEST, ""), Status::Ready);
        assert_eq!(Status::from_check(LATEST + 1, ""), Status::Ready, "a newer helper than this Drift knows");
        assert_eq!(Status::from_check(1, ""), Status::Outdated, "still joins, but is flagged");
        const { assert!(NEEDS <= LATEST) };
        assert_eq!(Status::from_check(0, ""), Status::Old);
        assert_eq!(Status::from_check(LATEST, "off"), Status::Off);
        assert_eq!(Status::from_check(9, "something new"), Status::Unsupported);
    }
}
