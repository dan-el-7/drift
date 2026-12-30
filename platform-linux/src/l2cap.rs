//! BLE channels (L2CAP credit-based): a phone connects to one straight from our advert. No paging, no pairing
//! and no change of roles, which is where Bluetooth Classic goes wrong (see bluez.rs and rfcomm.rs).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use tokio::io::unix::AsyncFd;
use tokio::sync::mpsc;

use crate::rfcomm::{BTPROTO_L2CAP, BtStream, SOL_BLUETOOTH, SockaddrL2, check, get_option, option, socket};

const BT_SNDMTU: libc::c_int = 12;
const BT_RCVMTU: libc::c_int = 13;
const LE_PUBLIC: u8 = 1;
/// The most a phone may put into one packet.
const RECEIVE: u16 = 4096;

/// Channels are taken for as long as this is held. Running links outlive it.
pub struct Listener {
    /// The number to advertise.
    pub psm: u16,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Take a free channel on the adapter at `mac`; links arrive on `tx` with the caller's address.
pub fn listen(mac: [u8; 6], tx: mpsc::UnboundedSender<(BtStream, String)>) -> io::Result<Listener> {
    let fd = socket(libc::SOCK_SEQPACKET, BTPROTO_L2CAP, 0)?;
    let mut addr = mac;
    addr.reverse();
    // 0x80-0xFF are for anyone to use; someone else may have some
    let psm = (0x80..=0xFFu16)
        .find(|psm| {
            let a = SockaddrL2 { family: libc::AF_BLUETOOTH as _, psm: psm.to_le(), addr, cid: 0, kind: LE_PUBLIC };
            check(unsafe { libc::bind(fd.as_raw_fd(), (&raw const a).cast(), size_of::<SockaddrL2>() as _) }).is_ok()
        })
        .ok_or_else(io::Error::last_os_error)?;
    option(&fd, SOL_BLUETOOTH, BT_RCVMTU, &RECEIVE)?;
    check(unsafe { libc::listen(fd.as_raw_fd(), 4) })?;
    let flags = check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) })?;
    check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
    // safe: an OwnedFd always answers with the same open descriptor
    let fd = unsafe { AsyncFd::register(fd) }?;
    let task = tokio::spawn(async move {
        loop {
            let Ok(mut ready) = fd.readable().await else { break };
            let mut a = SockaddrL2 { family: 0, psm: 0, addr: [0; 6], cid: 0, kind: 0 };
            let taken = ready.try_io(|fd| {
                let mut len = size_of::<SockaddrL2>() as libc::socklen_t;
                check(unsafe { libc::accept4(fd.as_raw_fd(), (&raw mut a).cast(), &mut len, libc::SOCK_CLOEXEC) }).map(|c| unsafe { OwnedFd::from_raw_fd(c) })
            });
            match taken {
                Ok(Ok(link)) => {
                    a.addr.reverse();
                    let peer = a.addr.map(|b| format!("{b:02X}")).join(":");
                    let mtu = get_option::<u16>(&link, SOL_BLUETOOTH, BT_SNDMTU).unwrap_or(23);
                    tracing::info!(%peer, mtu, "BLE channel");
                    if let Ok(s) = BtStream::packets(link, mtu as usize, RECEIVE as usize) {
                        let _ = tx.send((s, peer));
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!("BLE channel: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
                }
                Err(_not_yet) => {}
            }
        }
    });
    Ok(Listener { psm, task })
}
