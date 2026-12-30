//! Nearby's connection over a BLE channel (L2CAP, `BLE_L2CAP` in its protocol), as a plain stream.
//!
//! The receiver puts a channel number (PSM) at the end of its advert; a sender that can, connects there
//! before trying Bluetooth Classic. After a one-byte question and answer, everything travels in packets
//! that start with the service's hash: `[hash 3][length 4][frame]`, or `[0 0 0][SocketControlFrame]`.
//! From google/nearby (Apache-2.0): `mediums/ble/{ble_l2cap_packet,ble_packet,ble_socket}.cc`, `ble_frames.proto`.

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::sync::mpsc;

const REQUEST_ADVERTISEMENT: u8 = 1;
const REQUEST_ADVERTISEMENT_FINISH: u8 = 2;
const REQUEST_DATA_CONNECTION: u8 = 3;
const SERVICE_ID_NOT_FOUND: u8 = 22;
const DATA_CONNECTION_READY: u8 = 23;

const CONTROL: [u8; 3] = [0; 3];
const DISCONNECTION: u8 = 2;
const MAX_FRAME: usize = 8 * 1024 * 1024;

/// "Got it": SocketControlFrame { type: PACKET_ACKNOWLEDGEMENT, packet_acknowledgement: { hash, size } }.
fn acknowledgement(hash: [u8; 3], size: usize) -> Vec<u8> {
    let mut inner = vec![0x0A, 3, hash[0], hash[1], hash[2], 0x10];
    let mut n = size;
    while n >= 0x80 {
        inner.push(n as u8 | 0x80);
        n >>= 7;
    }
    inner.push(n as u8);
    let mut out = [&CONTROL[..], &[0x08, 3, 0x22, inner.len() as u8]].concat();
    out.extend(inner);
    out
}

/// Reads what a sender puts on the channel. Android wraps every packet in its length (`[length 4][packet]`),
/// which google/nearby's desktop code doesn't: there a question is a bare byte and a data packet always holds
/// exactly one `[length 4][frame]`. The first byte tells them apart.
struct Packets<R> {
    r: R,
    wrapped: bool,
    first: Option<u8>,
}

impl<R: AsyncRead + Unpin> Packets<R> {
    async fn start(mut r: R) -> Result<Self> {
        let first = r.read_u8().await.context("the sender hung up")?;
        Ok(Packets { r, wrapped: first == 0, first: Some(first) })
    }

    async fn byte(&mut self) -> std::io::Result<u8> {
        match self.first.take() {
            Some(b) => Ok(b),
            None => self.r.read_u8().await,
        }
    }

    async fn bytes(&mut self, n: usize) -> Result<Vec<u8>> {
        if n > MAX_FRAME {
            bail!("a packet of {n} bytes");
        }
        let mut b = vec![0; n];
        self.r.read_exact(&mut b).await?;
        Ok(b)
    }

    async fn next(&mut self) -> Result<Vec<u8>> {
        let b = self.byte().await?;
        if self.wrapped {
            let rest = self.bytes(3).await?;
            let n = u32::from_be_bytes([b, rest[0], rest[1], rest[2]]) as usize;
            return self.bytes(n).await;
        }
        let mut p = vec![b];
        match b {
            REQUEST_ADVERTISEMENT => {
                p.extend(self.bytes(2).await?);
                p.extend(self.bytes(u16::from_be_bytes([p[1], p[2]]) as usize).await?);
            }
            REQUEST_ADVERTISEMENT_FINISH | REQUEST_DATA_CONNECTION => {}
            _ => {
                // hash or zeros, then a frame's length or a control frame's first four bytes
                p.extend(self.bytes(6).await?);
                let n = if p[..3] == CONTROL { p[6] as usize } else { u32::from_be_bytes([p[3], p[4], p[5], p[6]]) as usize };
                p.extend(self.bytes(n).await?);
            }
        }
        Ok(p)
    }
}

/// Answer a sender on a new channel. What comes back carries the frames alone (`[length 4][frame]`), as TCP
/// and RFCOMM do.
pub async fn accept<S: AsyncRead + AsyncWrite + Send + 'static>(channel: S, hash: [u8; 3]) -> Result<DuplexStream> {
    let (r, mut w) = tokio::io::split(channel);
    let mut r = Packets::start(r).await?;
    let wrapped = r.wrapped;
    loop {
        let p = r.next().await?;
        match p.first() {
            Some(&REQUEST_DATA_CONNECTION) => break w.write_all(&wrap(wrapped, vec![DATA_CONNECTION_READY])).await?,
            // our advert already says it all; it's only asked for when that was too short
            Some(&REQUEST_ADVERTISEMENT) => w.write_all(&wrap(wrapped, vec![SERVICE_ID_NOT_FOUND])).await?,
            Some(&REQUEST_ADVERTISEMENT_FINISH) => {}
            other => bail!("unknown question {other:?}"),
        }
    }
    Ok(carry(r, w, hash))
}

/// Connect as the sender on a new channel, the way Android's Quick Share does.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub async fn connect<S: AsyncRead + AsyncWrite + Send + 'static>(channel: S, hash: [u8; 3]) -> Result<DuplexStream> {
    let (r, mut w) = tokio::io::split(channel);
    w.write_all(&[0, 0, 0, 1, REQUEST_DATA_CONNECTION]).await?;
    let mut r = Packets::start(r).await?;
    let answer = r.next().await?;
    if answer != [DATA_CONNECTION_READY] || !r.wrapped {
        bail!("the receiver answered {answer:?}");
    }
    // SocketControlFrame { type: INTRODUCTION, introduction: { hash, version: V2 } }
    w.write_all(&[0, 0, 0, 14, 0, 0, 0, 0x08, 1, 0x12, 7, 0x0A, 3, hash[0], hash[1], hash[2], 0x10, 2]).await?;
    Ok(carry(r, w, hash))
}

fn wrap(wrapped: bool, p: Vec<u8>) -> Vec<u8> {
    if wrapped { [&(p.len() as u32).to_be_bytes()[..], &p].concat() } else { p }
}

/// Both ways until either side ends.
fn carry<R, W>(mut r: Packets<R>, mut w: W, hash: [u8; 3]) -> DuplexStream
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let wrapped = r.wrapped;
    // Small, as every byte in here is ahead of what matters (see platform-win's `bridge`).
    let (ours, theirs) = tokio::io::duplex(32 * 1024);
    let (mut from_us, mut to_us) = tokio::io::split(theirs);
    let (packets, mut outbox) = mpsc::channel::<Vec<u8>>(4);

    let acks = packets.clone();
    tokio::spawn(async move {
        let r = async {
            loop {
                let p = r.next().await?;
                if p.len() < 3 {
                    bail!("a packet of {} bytes", p.len());
                }
                let (h, data) = p.split_at(3);
                if h == CONTROL {
                    tracing::debug!(kind = data.get(1), "BLE channel control frame");
                    if data.get(1) == Some(&DISCONNECTION) {
                        return anyhow::Ok(());
                    }
                    continue;
                }
                if h != hash {
                    bail!("a packet for another service");
                }
                if !wrapped {
                    let _ = acks.send(acknowledgement(hash, data.len().saturating_sub(4))).await;
                }
                to_us.write_all(data).await?;
            }
        };
        if let Err(e) = r.await {
            tracing::debug!("BLE channel ended: {e:#}");
        }
        let _ = to_us.shutdown().await;
    });
    tokio::spawn(async move {
        while let Ok(n) = from_us.read_u32().await {
            let mut p = [&hash[..], &n.to_be_bytes()].concat();
            p.resize(7 + (n as usize).min(MAX_FRAME), 0);
            if n as usize > MAX_FRAME || from_us.read_exact(&mut p[7..]).await.is_err() || packets.send(p).await.is_err() {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(p) = outbox.recv().await {
            if w.write_all(&wrap(wrapped, p)).await.is_err() {
                break;
            }
        }
        let _ = w.shutdown().await;
    });
    ours
}

#[cfg(test)]
mod tests {
    use super::*;

    const HASH: [u8; 3] = [0xFC, 0x9F, 0x5E];

    #[tokio::test]
    async fn a_senders_packets_become_frames_and_back() {
        let (mut phone, pc) = tokio::io::duplex(1 << 16);
        let answer = tokio::spawn(accept(pc, HASH));
        phone.write_all(&[REQUEST_DATA_CONNECTION]).await.unwrap();
        assert_eq!(phone.read_u8().await.unwrap(), DATA_CONNECTION_READY);
        let mut pc = answer.await.unwrap().unwrap();
        // an introduction, then a frame
        phone.write_all(&[0, 0, 0, 0x08, 1, 0x12, 7, 0x0A, 3, 0xFC, 0x9F, 0x5E, 0x10, 2]).await.unwrap();
        phone.write_all(&[&HASH[..], &[0, 0, 0, 5], b"hello"].concat()).await.unwrap();
        let mut got = [0; 9];
        pc.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"\0\0\0\x05hello");
        let mut ack = [0; 14];
        phone.read_exact(&mut ack).await.unwrap();
        assert_eq!(ack, [0, 0, 0, 0x08, 3, 0x22, 7, 0x0A, 3, 0xFC, 0x9F, 0x5E, 0x10, 5]);
        // and one of ours
        pc.write_all(b"\0\0\0\x02yo").await.unwrap();
        let mut got = [0; 9];
        phone.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"\xFC\x9F\x5E\0\0\0\x02yo");
        // goodbye
        phone.write_all(&[0, 0, 0, 0x08, 2, 0x1A, 5, 0x0A, 3, 0xFC, 0x9F, 0x5E]).await.unwrap();
        assert_eq!(pc.read(&mut [0; 1]).await.unwrap(), 0);
    }

    /// Captured from Quick Share on Android 17: `00 00 00 01 03`.
    #[tokio::test]
    async fn android_wraps_every_packet_in_its_length() {
        let (mut phone, pc) = tokio::io::duplex(1 << 16);
        phone.write_all(&[0, 0, 0, 1, REQUEST_DATA_CONNECTION]).await.unwrap();
        let mut pc = accept(pc, HASH).await.unwrap();
        let mut got = [0; 5];
        phone.read_exact(&mut got).await.unwrap();
        assert_eq!(got, [0, 0, 0, 1, DATA_CONNECTION_READY]);
        // one frame in two packets, with a control frame between them
        phone.write_all(&[&[0, 0, 0, 9][..], &HASH, &[0, 0, 0, 5], b"he"].concat()).await.unwrap();
        phone.write_all(&[0, 0, 0, 7, 0, 0, 0, 0x08, 1, 0x12, 0]).await.unwrap();
        phone.write_all(&[&[0, 0, 0, 6][..], &HASH, b"llo"].concat()).await.unwrap();
        let mut got = [0; 9];
        pc.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"\0\0\0\x05hello");
        pc.write_all(b"\0\0\0\x02yo").await.unwrap();
        let mut got = [0; 13];
        phone.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"\0\0\0\x09\xFC\x9F\x5E\0\0\0\x02yo");
    }

    /// Our own two ends, over a channel that cuts everything into small pieces.
    #[tokio::test]
    async fn drift_to_drift() {
        let (a, b) = tokio::io::duplex(7);
        let (a, b) = tokio::join!(connect(a, HASH), accept(b, HASH));
        let (mut a, mut b) = (a.unwrap(), b.unwrap());
        let frame: Vec<u8> = [&100_000u32.to_be_bytes()[..], &vec![5; 100_000]].concat();
        for (x, y) in [(&mut a, &mut b)] {
            let (mut got, mut back) = (vec![0; frame.len()], vec![0; frame.len()]);
            let (r1, r2) = tokio::join!(async { x.write_all(&frame).await?; x.read_exact(&mut back).await }, async { y.read_exact(&mut got).await?; y.write_all(&frame).await });
            r1.unwrap();
            r2.unwrap();
            assert!(got == frame && back == frame);
        }
    }

    #[tokio::test]
    async fn strangers_are_turned_away() {
        let (mut other, pc) = tokio::io::duplex(64);
        other.write_all(&[99, 1, 2, 3, 0, 0, 0, 0]).await.unwrap();
        assert!(accept(pc, HASH).await.is_err());
        let (mut other, pc) = tokio::io::duplex(64);
        other.write_all(&[0, 255, 255, 255]).await.unwrap();
        assert!(accept(pc, HASH).await.is_err(), "not that much memory for a stranger");
        assert_eq!(acknowledgement(HASH, 300)[12..], [0x10, 0xAC, 2]);
    }
}
