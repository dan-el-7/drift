//! Linux's radio side of Drift: BlueZ for adverts, scanning and the RFCOMM service, the kernel's
//! Bluetooth sockets for calling a phone. The counterpart of `platform-win`.
#![cfg(target_os = "linux")]

pub mod bluez;
pub mod direct;
pub mod l2cap;
pub mod rfcomm;
pub mod sdp;

/// "12:34:56:78:9A:BC" -> bytes, most significant first.
pub fn parse_mac(s: &str) -> Option<[u8; 6]> {
    let mut out = [0; 6];
    let mut parts = s.split(':');
    for b in &mut out {
        *b = parts.next().filter(|p| p.len() == 2).and_then(|p| u8::from_str_radix(p, 16).ok())?;
    }
    parts.next().is_none().then_some(out)
}
