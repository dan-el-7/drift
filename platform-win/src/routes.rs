//! Stale default routes on Wi-Fi Direct subnets (failure catalogue F5).
//!
//! After Windows joins a phone's Wi-Fi Direct group as a P2P client it can leave
//! a static `0.0.0.0/0 → 192.168.49.1` on the Wi-Fi Direct virtual adapter. That
//! adapter's interface metric beats the real Wi-Fi, so the next time a group
//! comes up the laptop's internet (and any VPN tunnel) is routed into it. We only
//! ever touch default routes whose next hop is on a Wi-Fi Direct group subnet.

use std::net::Ipv4Addr;

use anyhow::{Result, bail};

use crate::{elevated_powershell, powershell};

/// Group subnets: Android GO (192.168.49.0/24) and Windows ICS/GO (192.168.137.0/24).
const P2P_PREFIXES: [&str; 2] = ["192.168.49.", "192.168.137."];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StaleRoute {
    pub interface: u32,
    pub next_hop: String,
}

/// `interface|next hop|its addresses` per line. Another PC's hotspot is 192.168.137.x too, and there the
/// route is that network's own: an interface with an address of its own beside the next hop is really on
/// that network, and keeps it. What's left of a group has the route but no such address (or *is* the next hop).
fn parse(out: &str) -> Vec<StaleRoute> {
    out.lines()
        .filter_map(|l| {
            let mut f = l.trim().split('|');
            let (iface, hop, addrs) = (f.next()?.parse().ok()?, f.next()?, f.next().unwrap_or(""));
            let prefix = P2P_PREFIXES.iter().find(|p| hop.starts_with(*p))?;
            let on_it = addrs.split(',').any(|a| a.starts_with(prefix) && a != hop);
            (!on_it).then(|| StaleRoute { interface: iface, next_hop: hop.into() })
        })
        .collect()
}

/// Default routes (active or persistent) left behind by a Wi-Fi Direct group.
pub fn find_stale() -> Result<Vec<StaleRoute>> {
    // Routes on ports that ignore default routes stay listed while the group is up but never carry
    // traffic (checked: 1.1.1.1 still goes out the real Wi-Fi), so they aren't a problem: skip them.
    let ps = "Get-NetRoute -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue | \
              Where-Object { (Get-NetIPInterface -InterfaceIndex $_.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue).IgnoreDefaultRoutes -ne 'Enabled' } | \
              ForEach-Object { \"$($_.InterfaceIndex)|$($_.NextHop)|\" + ((Get-NetIPAddress -InterfaceIndex $_.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue).IPAddress -join ',') }";
    let mut routes = parse(&powershell(ps)?);
    routes.dedup();
    Ok(routes)
}

/// Remove them with one elevated call (UAC). Returns how many were found.
pub fn remove_stale() -> Result<usize> {
    if let Err(e) = restore_misguarded() {
        tracing::warn!("default routes on a normal network: {e:#}");
    }
    // A group we just left takes its (DHCP) default route with it a moment later: only routes that
    // outlive the link are stale. Waiting here means no UAC prompt after an ordinary transfer.
    let mut stale = find_stale()?;
    // Windows keeps the P2P connection a little after we close it (seen: >11 s), so be patient.
    for _ in 0..40 {
        if stale.is_empty() {
            return Ok(0);
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
        stale = find_stale()?;
    }
    if stale.is_empty() {
        return Ok(0);
    }
    let inner: String = stale
        .iter()
        .map(|r| {
            format!(
                "foreach ($s in 'ActiveStore','PersistentStore') {{ Get-NetRoute -InterfaceIndex {} -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -NextHop '{}' -PolicyStore $s -ErrorAction SilentlyContinue | Remove-NetRoute -Confirm:$false }}; ",
                r.interface, r.next_hop
            )
        })
        .collect();
    tracing::info!(?stale, "removing stale Wi-Fi Direct default routes (UAC prompt)");
    if !elevated_powershell(&inner)? || !find_stale()?.is_empty() {
        bail!("stale routes were not removed (UAC declined?)");
    }
    Ok(stale.len())
}

/// The port holding `ip`, our address on the group we just joined, if it would still take a default route
/// from it. Only that port: until 0.3.0 every port with a 192.168.137.x address counted, and a PC whose own
/// Wi-Fi was another PC's hotspot lost its internet.
fn port_taking_default_routes(ip: Ipv4Addr) -> Result<Option<u32>> {
    let out = powershell(&format!(
        "Get-NetIPAddress -AddressFamily IPv4 -IPAddress '{ip}' -ErrorAction SilentlyContinue | ForEach-Object {{ \
         $i = Get-NetIPInterface -InterfaceIndex $_.InterfaceIndex -AddressFamily IPv4 -ErrorAction SilentlyContinue; \
         if ($i -and $i.IgnoreDefaultRoutes -eq 'Disabled') {{ $_.InterfaceIndex }} }}"
    ))?;
    Ok(out.lines().find_map(|l| l.trim().parse().ok()))
}

/// F5 at the root: make Windows ignore default routes handed out by Wi-Fi Direct groups (a phone's
/// group gives 192.168.49.1 as gateway, and the Wi-Fi Direct port's metric beats the real Wi-Fi, so
/// internet traffic and VPN tunnels would head into the phone). One UAC prompt per port, then it sticks.
/// `ip` is our address on the group. Returns whether the port had to be changed.
pub fn ensure_ignore_default_routes(ip: &str) -> Result<bool> {
    let ip: Ipv4Addr = ip.parse()?;
    let Some(port) = port_taking_default_routes(ip)? else { return Ok(false) };
    let inner = format!(
        "Set-NetIPInterface -InterfaceIndex {port} -AddressFamily IPv4 -IgnoreDefaultRoutes Enabled -ErrorAction SilentlyContinue; \
         Get-NetRoute -InterfaceIndex {port} -AddressFamily IPv4 -DestinationPrefix '0.0.0.0/0' -ErrorAction SilentlyContinue | Remove-NetRoute -Confirm:$false -ErrorAction SilentlyContinue"
    );
    tracing::info!(port, "the Wi-Fi Direct port would take default routes from groups; fixing (UAC prompt)");
    if !elevated_powershell(&inner)? || port_taking_default_routes(ip)?.is_some() {
        bail!("couldn't set IgnoreDefaultRoutes (UAC declined?)");
    }
    remember_guarded(port);
    Ok(true)
}

/// Put back a port we set to ignore default routes that turns out to be on a normal network: a group never
/// gives an address outside its own subnets. (Drift up to 0.3.0 could do that to a PC's own Wi-Fi.)
fn restore_misguarded() -> Result<()> {
    let Some(path) = guard_file() else { return Ok(()) };
    let guarded: Vec<u32> = std::fs::read_to_string(&path).unwrap_or_default().lines().filter_map(|l| l.trim().parse().ok()).collect();
    if guarded.is_empty() {
        return Ok(());
    }
    let list = guarded.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(",");
    let out = powershell(&format!(
        "foreach ($i in @({list})) {{ if ((Get-NetIPInterface -InterfaceIndex $i -AddressFamily IPv4 -ErrorAction SilentlyContinue).IgnoreDefaultRoutes -eq 'Enabled') \
         {{ \"$i|\" + ((Get-NetIPAddress -InterfaceIndex $i -AddressFamily IPv4 -AddressState Preferred -ErrorAction SilentlyContinue).IPAddress -join ',') }} }}"
    ))?;
    let wrong = on_normal_network(&out);
    if wrong.is_empty() {
        return Ok(());
    }
    tracing::info!(?wrong, "a normal network's port was set to ignore default routes; putting it back (UAC prompt)");
    let inner: String = wrong.iter().map(|i| format!("Set-NetIPInterface -InterfaceIndex {i} -AddressFamily IPv4 -IgnoreDefaultRoutes Disabled; ")).collect();
    if !elevated_powershell(&(inner + "ipconfig /renew | Out-Null"))? {
        bail!("couldn't be put back (UAC declined?)");
    }
    let keep: String = guarded.iter().filter(|i| !wrong.contains(i)).map(|i| format!("{i}\n")).collect();
    std::fs::write(&path, keep)?;
    Ok(())
}

/// `interface|addresses` per line: those with an address no group gives out.
fn on_normal_network(out: &str) -> Vec<u32> {
    out.lines()
        .filter_map(|l| {
            let (i, addrs) = l.trim().split_once('|')?;
            let normal = |a: &str| !a.is_empty() && !a.starts_with("169.254.") && !P2P_PREFIXES.iter().any(|p| a.starts_with(p));
            addrs.split(',').any(normal).then(|| i.parse().ok())?
        })
        .collect()
}

/// The ports we changed, so uninstalling Drift can put them back (ui/windows/Shell/Cleanup.cs reads it).
pub const GUARD_FILE: &str = "route-guard.txt";

fn guard_file() -> Option<std::path::PathBuf> {
    std::env::var_os("APPDATA").map(|a| std::path::PathBuf::from(a).join("Drift").join(GUARD_FILE))
}

fn remember_guarded(port: u32) {
    let Some(path) = guard_file() else { return };
    let mut have = std::fs::read_to_string(&path).unwrap_or_default();
    if have.lines().any(|l| l.trim() == port.to_string()) {
        return;
    }
    have.push_str(&format!("{port}\n"));
    let _ = path.parent().map(std::fs::create_dir_all);
    let _ = std::fs::write(&path, have);
}

/// The next hop Windows would use to reach the internet right now (no PowerShell: GetBestRoute2).
pub fn internet_gateway() -> Option<std::net::Ipv4Addr> {
    use windows::Win32::NetworkManagement::IpHelper::{GetBestRoute2, MIB_IPFORWARD_ROW2};
    use windows::Win32::Networking::WinSock::{AF_INET, SOCKADDR_INET};
    unsafe {
        let mut dest: SOCKADDR_INET = std::mem::zeroed();
        dest.Ipv4.sin_family = AF_INET;
        dest.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes([1, 1, 1, 1]);
        let mut row: MIB_IPFORWARD_ROW2 = std::mem::zeroed();
        let mut src: SOCKADDR_INET = std::mem::zeroed();
        if GetBestRoute2(None, 0, None, &dest, 0, &mut row, &mut src).is_err() {
            return None;
        }
        let hop = std::net::Ipv4Addr::from(row.NextHop.Ipv4.sin_addr.S_un.S_addr.to_ne_bytes());
        (!hop.is_unspecified()).then_some(hop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_internet_gateway() {
        // on any connected PC this is the router; just check it's sane
        if let Some(g) = internet_gateway() {
            assert!(!g.is_loopback());
        }
    }

    #[test]
    fn only_what_a_group_left_behind_is_stale() {
        let out = "3|10.0.0.1|10.0.0.7\r\n7|192.168.49.1|\r\n5|192.168.137.1|192.168.137.1\r\n9|192.168.1.1|192.168.1.5\r\n8|192.168.49.1|169.254.3.4\r\n";
        let hop = |interface, h: &str| StaleRoute { interface, next_hop: h.into() };
        assert_eq!(parse(out), [hop(7, "192.168.49.1"), hop(5, "192.168.137.1"), hop(8, "192.168.49.1")]);
    }

    #[test]
    fn a_pc_on_another_pcs_hotspot_keeps_its_route() {
        assert_eq!(parse("20|192.168.137.1|192.168.137.52"), []);
    }

    #[test]
    fn a_port_on_a_normal_network_is_told_apart() {
        assert_eq!(on_normal_network("7|\r\n5|192.168.49.12\r\n20|192.168.1.14\r\n6|169.254.1.2\r\n4|192.168.137.9,10.1.2.3"), [20, 4]);
    }

    #[test]
    fn this_pcs_ports_can_be_asked() {
        assert!(find_stale().is_ok());
        assert_eq!(port_taking_default_routes(Ipv4Addr::new(192, 168, 49, 254)).unwrap(), None);
    }
}
