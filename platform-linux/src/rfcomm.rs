//! Bluetooth Classic links: the stream, and calling another device by its address.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::pin::Pin;
use std::task::{Context as Cx, Poll, ready};

use anyhow::{Context, Result, bail};
use tokio::io::unix::AsyncFd;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

use crate::sdp;

/// Keep little on its way out: Bluetooth runs at 100-200 KB/s, and what's queued delays the frames that
/// move a share to a faster link (platform-win/src/bt.rs, `bridge`).
const SEND_BUFFER: libc::c_int = 16 * 1024;

pub(crate) fn check(r: libc::c_int) -> io::Result<libc::c_int> {
    if r < 0 { Err(io::Error::last_os_error()) } else { Ok(r) }
}

pub(crate) fn option<T>(fd: &OwnedFd, level: libc::c_int, name: libc::c_int, value: &T) -> io::Result<()> {
    check(unsafe { libc::setsockopt(fd.as_raw_fd(), level, name, (value as *const T).cast(), size_of::<T>() as libc::socklen_t) }).map(drop)
}

pub(crate) fn get_option<T: Default>(fd: &OwnedFd, level: libc::c_int, name: libc::c_int) -> io::Result<T> {
    let (mut value, mut len) = (T::default(), size_of::<T>() as libc::socklen_t);
    check(unsafe { libc::getsockopt(fd.as_raw_fd(), level, name, (&raw mut value).cast(), &mut len) })?;
    Ok(value)
}

/// A connected Bluetooth socket.
pub struct BtStream {
    fd: AsyncFd<OwnedFd>,
    /// BLE channels keep packets apart: the most one may hold, and what's left of the last one read.
    packets: Option<(usize, Vec<u8>, std::ops::Range<usize>)>,
}

impl BtStream {
    pub fn new(fd: OwnedFd) -> io::Result<Self> {
        let flags = check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) })?;
        check(unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) })?;
        let _ = option(&fd, libc::SOL_SOCKET, libc::SO_SNDBUF, &SEND_BUFFER);
        // safe: an OwnedFd always answers with the same open descriptor, until it's dropped with the AsyncFd
        Ok(BtStream { fd: unsafe { AsyncFd::register(fd) }?, packets: None })
    }

    /// A channel that sends packets of at most `send` bytes and gets them of up to `receive`.
    pub(crate) fn packets(fd: OwnedFd, send: usize, receive: usize) -> io::Result<Self> {
        Ok(BtStream { packets: Some((send.max(1), vec![0; receive], 0..0)), ..Self::new(fd)? })
    }

    fn poll_receive(fd: &AsyncFd<OwnedFd>, cx: &mut Cx<'_>, room: &mut [u8]) -> Poll<io::Result<usize>> {
        loop {
            let mut ready = ready!(fd.poll_read_ready(cx))?;
            match ready.try_io(|fd| count(unsafe { libc::recv(fd.as_raw_fd(), room.as_mut_ptr().cast(), room.len(), 0) })) {
                Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(r) => return Poll::Ready(r),
                Err(_not_yet) => {}
            }
        }
    }
}

fn count(n: isize) -> io::Result<usize> {
    if n < 0 { Err(io::Error::last_os_error()) } else { Ok(n as usize) }
}

impl AsyncRead for BtStream {
    fn poll_read(self: Pin<&mut Self>, cx: &mut Cx<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        let Some((_, packet, left)) = &mut me.packets else {
            let n = ready!(Self::poll_receive(&me.fd, cx, buf.initialize_unfilled()))?;
            buf.advance(n);
            return Poll::Ready(Ok(()));
        };
        if left.start >= left.end {
            // whole: what doesn't fit is thrown away by the kernel
            *left = 0..ready!(Self::poll_receive(&me.fd, cx, packet))?;
        }
        let n = left.len().min(buf.remaining());
        buf.put_slice(&packet[left.start..left.start + n]);
        left.start += n;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for BtStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Cx<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        let data = &data[..data.len().min(self.packets.as_ref().map_or(usize::MAX, |p| p.0))];
        loop {
            let mut ready = ready!(self.fd.poll_write_ready(cx))?;
            match ready.try_io(|fd| count(unsafe { libc::send(fd.as_raw_fd(), data.as_ptr().cast(), data.len(), libc::MSG_NOSIGNAL) })) {
                Ok(Err(e)) if e.kind() == io::ErrorKind::Interrupted => {}
                Ok(r) => return Poll::Ready(r),
                Err(_not_yet) => {}
            }
        }
    }
    fn poll_flush(self: Pin<&mut Self>, _: &mut Cx<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
    fn poll_shutdown(self: Pin<&mut Self>, _: &mut Cx<'_>) -> Poll<io::Result<()>> {
        let r = check(unsafe { libc::shutdown(self.fd.as_raw_fd(), libc::SHUT_WR) });
        Poll::Ready(match r {
            Err(e) if e.kind() != io::ErrorKind::NotConnected => Err(e),
            _ => Ok(()), // the other side was faster
        })
    }
}

// ------------------------------------------------------------------ calling

pub(crate) const SOL_BLUETOOTH: libc::c_int = 274;
const BT_SECURITY: libc::c_int = 4;
pub(crate) const BTPROTO_L2CAP: libc::c_int = 0;
const BTPROTO_RFCOMM: libc::c_int = 3;
const SDP_PSM: u16 = 1;

// <bluetooth/l2cap.h>, <bluetooth/rfcomm.h>: the kernel's layout, addresses least significant byte first
#[repr(C)]
pub(crate) struct SockaddrL2 {
    pub family: libc::sa_family_t,
    pub psm: u16,
    pub addr: [u8; 6],
    pub cid: u16,
    pub kind: u8,
}
#[repr(C)]
struct SockaddrRc {
    family: libc::sa_family_t,
    addr: [u8; 6],
    channel: u8,
}
#[repr(C)]
struct Security {
    level: u8,
    key_size: u8,
}

pub(crate) fn socket(kind: libc::c_int, protocol: libc::c_int, seconds: libc::time_t) -> io::Result<OwnedFd> {
    let fd = unsafe { OwnedFd::from_raw_fd(check(libc::socket(libc::AF_BLUETOOTH, kind | libc::SOCK_CLOEXEC, protocol))?) };
    let limit = libc::timeval { tv_sec: seconds, tv_usec: 0 }; // covers connecting too
    option(&fd, libc::SOL_SOCKET, libc::SO_SNDTIMEO, &limit)?;
    option(&fd, libc::SOL_SOCKET, libc::SO_RCVTIMEO, &limit)?;
    Ok(fd)
}

fn connect<A>(fd: &OwnedFd, addr: &A) -> io::Result<()> {
    check(unsafe { libc::connect(fd.as_raw_fd(), (addr as *const A).cast(), size_of::<A>() as libc::socklen_t) }).map(drop)
}

fn reversed(mut mac: [u8; 6]) -> [u8; 6] {
    mac.reverse();
    mac
}

fn channel_of(mac: [u8; 6], uuid: &[u8; 16]) -> Result<u8> {
    let fd = socket(libc::SOCK_SEQPACKET, BTPROTO_L2CAP, 6)?;
    let _ = option(&fd, SOL_BLUETOOTH, BT_SECURITY, &Security { level: 0, key_size: 0 }); // SDP never needs pairing
    connect(&fd, &SockaddrL2 { family: libc::AF_BLUETOOTH as _, psm: SDP_PSM.to_le(), addr: reversed(mac), cid: 0, kind: 0 }).context("no answer over Bluetooth")?;
    let (mut lists, mut more) = (Vec::new(), Vec::new());
    for id in 1..=16u16 {
        let ask = sdp::request(id, uuid, &more);
        count(unsafe { libc::send(fd.as_raw_fd(), ask.as_ptr().cast(), ask.len(), libc::MSG_NOSIGNAL) })?;
        let mut buf = [0u8; 2048];
        let n = count(unsafe { libc::recv(fd.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len(), 0) }).context("its service list")?;
        let Some((part, rest)) = sdp::response(id, &buf[..n]) else { bail!("couldn't read its service list") };
        lists.extend_from_slice(part);
        if rest.is_empty() {
            break;
        }
        more = rest.to_vec();
    }
    sdp::rfcomm_channel(&lists).context("it has no Nearby service over Bluetooth right now")
}

/// Call `uuid` on the device at `mac` (most significant byte first). Blocks for up to some 10 s.
pub fn call_blocking(mac: [u8; 6], uuid: [u8; 16]) -> Result<OwnedFd> {
    #[cfg(feature = "diag")]
    if let Some(path) = std::env::var_os("DRIFT_FAKE_RFCOMM") {
        use std::io::Write;
        let mut s = std::os::unix::net::UnixStream::connect(path)?;
        s.write_all(&mac)?;
        s.write_all(&uuid)?;
        return Ok(s.into());
    }
    let channel = channel_of(mac, &uuid)?;
    let fd = socket(libc::SOCK_STREAM, BTPROTO_RFCOMM, 8)?;
    let _ = option(&fd, SOL_BLUETOOTH, BT_SECURITY, &Security { level: 1, key_size: 0 }); // low: no pairing
    connect(&fd, &SockaddrRc { family: libc::AF_BLUETOOTH as _, addr: reversed(mac), channel }).context("Bluetooth connect")?;
    tracing::info!(channel, "Bluetooth connected");
    Ok(fd)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn addresses_have_the_kernels_layout() {
        assert_eq!((size_of::<SockaddrL2>(), size_of::<SockaddrRc>()), (14, 10));
        assert_eq!(crate::parse_mac("12:34:56:78:9A:BC").map(reversed), Some([0xBC, 0x9A, 0x78, 0x56, 0x34, 0x12]));
        assert_eq!(crate::parse_mac("12:34:56:78:9A"), None);
    }

    /// Both ways at once and more than the buffers hold, then a clean end.
    #[tokio::test]
    async fn the_stream_carries_everything() {
        let (a, b) = std::os::unix::net::UnixStream::pair().unwrap();
        let (a, b) = (BtStream::new(a.into()).unwrap(), BtStream::new(b.into()).unwrap());
        let run = |s: BtStream, seed: u8| async move {
            let (mut r, mut w) = tokio::io::split(s);
            let data: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8 ^ seed).collect();
            let sending = async { w.write_all(&data).await.unwrap(); w.shutdown().await.unwrap() };
            let mut got = Vec::new();
            let (_, n) = tokio::join!(sending, r.read_to_end(&mut got));
            n.unwrap();
            got
        };
        let (x, y) = tokio::join!(run(a, 1), run(b, 2));
        assert!(x.len() == 3_000_000 && x.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8 ^ 2));
        assert!(y.len() == 3_000_000 && y.iter().enumerate().all(|(i, b)| *b == (i % 251) as u8 ^ 1));
    }
}
