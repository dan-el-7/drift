//! Windows platform services for Drift: Bluetooth (BLE advertising, RFCOMM
//! bootstrap), Wi-Fi Direct (host a legacy group, or join a phone's group as a
//! P2P client), firewall rule management and Bluetooth radio recovery.
#![cfg(windows)]

pub mod bt;
pub mod firewall;
pub mod protect;
pub mod radio;
pub mod routes;
pub mod scan;
pub mod wfd;

use std::time::Duration;

use anyhow::Result;
use drift_net::upgrade::{BoxFuture, HostedGroup, JoinedGroup, Platform};

/// Our Wi-Fi Direct device name as Windows advertises it (the computer name).
pub fn wifi_direct_device_name() -> Option<String> {
    std::env::var("COMPUTERNAME").ok()
}

/// A Windows program by its full path (not whatever goes by that name on the PATH), without a console window.
fn system(exe: &str) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut c = std::process::Command::new(std::path::Path::new(&root).join("System32").join(exe));
    c.creation_flags(0x0800_0000);
    c
}

const POWERSHELL: &str = r"WindowsPowerShell\v1.0\powershell.exe";

/// Run a script; what it printed.
fn powershell(script: &str) -> Result<String> {
    let out = system(POWERSHELL).args(["-NoProfile", "-NonInteractive", "-Command", script]).output()?;
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Run a program as administrator (one UAC prompt) and wait for it. False: declined, or it failed.
fn elevated(exe: &std::path::Path, args: &str) -> Result<bool> {
    let quote = |s: &str| s.replace('\'', "''"); // in a single-quoted PowerShell string
    let ps = format!(
        "$p = Start-Process -FilePath '{}' -ArgumentList '{}' -Verb RunAs -WindowStyle Hidden -Wait -PassThru; exit $p.ExitCode",
        quote(&exe.to_string_lossy()),
        quote(args)
    );
    Ok(system(POWERSHELL).args(["-NoProfile", "-NonInteractive", "-Command", &ps]).status()?.success())
}

/// `powershell`, as administrator. No double quotes in `script`.
fn elevated_powershell(script: &str) -> Result<bool> {
    elevated(system(POWERSHELL).get_program().as_ref(), &format!("-NoProfile -Command \"{script}\""))
}

#[derive(Default)]
pub struct WinPlatform;

impl Platform for WinPlatform {
    fn host_group(&self) -> BoxFuture<'_, Result<HostedGroup>> {
        Box::pin(async {
            // Starting a group right after the previous one was torn down makes the
            // publisher abort (seen 2026-11-13); back off and retry a couple of times.
            let mut attempt = 0;
            let g = loop {
                match wfd::start_group().await {
                    Ok(g) => break g,
                    Err(e) if attempt < 2 => {
                        attempt += 1;
                        tracing::warn!("Wi-Fi Direct group start failed ({e:#}); retrying");
                        tokio::time::sleep(Duration::from_millis(1500)).await;
                    }
                    Err(e) => return Err(e),
                }
            };
            Ok(HostedGroup { ssid: g.ssid.clone(), password: g.password.clone(), ip: g.ip, device_name: None, frequency: -1, guard: Box::new(g) })
        })
    }

    fn join_group(&self, offer: drift_net::upgrade::GroupOffer) -> BoxFuture<'_, Result<JoinedGroup>> {
        Box::pin(async move {
            let using = InUse::new(); // from now on, no idle timer may close this phone's link
            let link = wfd::join_group(&offer.device_name, &offer.pin, Duration::from_secs(30)).await?;
            // the group's gateway must never become our default route (F5): fix the port once, off
            // the transfer's path
            let ip = link.local_ip.clone();
            tokio::task::spawn_blocking(move || match routes::ensure_ignore_default_routes(&ip) {
                Ok(true) => tracing::info!("the Wi-Fi Direct port now ignores group default routes"),
                Ok(false) => {}
                Err(e) => tracing::warn!("default-route guard: {e:#}"),
            });
            Ok(JoinedGroup { remote_ip: link.remote_ip.clone(), local_ip: link.local_ip.clone(), guard: Box::new(WarmLink(Some(link), using)) })
        })
    }

    fn ensure_firewall(&self) -> Result<()> {
        firewall::ensure()
    }

    fn cleanup_routes(&self) -> Result<usize> {
        routes::remove_stale()
    }

    fn drop_dead_links(&self) {
        if WARM.lock().unwrap().1 == 0 {
            close_warm_links();
        }
    }

    fn internet_gateway(&self) -> Option<std::net::Ipv4Addr> {
        routes::internet_gateway()
    }
}


/// Keeps a phone's Wi-Fi Direct link up for a minute after the share is done with it: the next share
/// to that phone reopens it at once (0.2 s) instead of waiting for Windows to find the phone (5–10 s).
///
/// Closing any handle to a phone's link takes the link down for every share on it, so nothing is closed
/// while a share is joining or using one (a retry used to lose its link to the first attempt's timer).
struct WarmLink(Option<wfd::ClientLink>, InUse);

/// Idle links kept warm, and how many shares are joining or using one.
static WARM: std::sync::Mutex<(Vec<wfd::ClientLink>, usize)> = std::sync::Mutex::new((Vec::new(), 0));
static WARM_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct InUse;

impl InUse {
    fn new() -> Self {
        WARM.lock().unwrap().1 += 1;
        InUse
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        WARM.lock().unwrap().1 -= 1;
        let generation = WARM_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(60));
            let mut w = WARM.lock().unwrap();
            // the last share to end closes them; a newer one restarts the minute
            if w.1 == 0 && !w.0.is_empty() && WARM_GEN.load(std::sync::atomic::Ordering::Relaxed) == generation {
                tracing::info!("closing the idle Wi-Fi Direct link");
                w.0.clear();
            }
        });
    }
}

/// Drift is quitting: close the links kept warm now. Their timers would run into a core, and a WinRT, that
/// are gone (seen once: the process hung for the minute, then crashed on "closing the idle link").
pub fn close_warm_links() {
    WARM_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed); // whatever is still counting down gives up
    let links = std::mem::take(&mut WARM.lock().unwrap().0);
    if !links.is_empty() {
        tracing::info!(n = links.len(), "closing the Wi-Fi Direct links kept warm");
    }
}

/// Keep WinRT loaded for as long as the process lives: links are opened on the core's threads but may be
/// closed on another one, after those have ended.
pub fn keep_winrt() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    // SAFETY: no preconditions; the usage count is never given back, on purpose.
    ONCE.call_once(|| unsafe {
        let _ = windows::Win32::System::Com::CoIncrementMTAUsage();
    });
}

impl Drop for WarmLink {
    fn drop(&mut self) {
        if let Some(link) = self.0.take() {
            WARM.lock().unwrap().0.push(link); // `InUse` drops next and starts the minute
        }
    }
}
