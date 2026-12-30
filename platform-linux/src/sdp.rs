//! Just enough of Bluetooth's service discovery (SDP) to ask a device which RFCOMM channel a service is on.
//! BlueZ only does this for devices it has met; a phone's own address comes from its advert instead.

const L2CAP: u32 = 0x0100;
const RFCOMM: u32 = 0x0003;

/// "Services with this UUID: their protocol list (attribute 4), please."
pub fn request(id: u16, uuid: &[u8; 16], continuation: &[u8]) -> Vec<u8> {
    let mut p = vec![0x35, 17, 0x1C];
    p.extend_from_slice(uuid);
    p.extend_from_slice(&1024u16.to_be_bytes()); // most bytes per answer
    p.extend_from_slice(&[0x35, 3, 0x09, 0x00, 0x04]);
    p.push(continuation.len() as u8);
    p.extend_from_slice(continuation);
    let mut out = vec![0x06];
    out.extend_from_slice(&id.to_be_bytes());
    out.extend_from_slice(&(p.len() as u16).to_be_bytes());
    out.extend_from_slice(&p);
    out
}

/// One answer: its part of the attribute lists, and how to ask for the rest (empty: that was all).
pub fn response(id: u16, b: &[u8]) -> Option<(&[u8], &[u8])> {
    let (head, body) = b.split_at_checked(5)?;
    let len = u16::from_be_bytes([head[3], head[4]]) as usize;
    if head[0] != 0x07 || head[1..3] != id.to_be_bytes() || body.len() < len {
        return None;
    }
    let (count, rest) = body[..len].split_at_checked(2)?;
    let (lists, rest) = rest.split_at_checked(u16::from_be_bytes([count[0], count[1]]) as usize)?;
    let (n, rest) = rest.split_first()?;
    Some((lists, rest.get(..*n as usize)?))
}

enum Element<'a> {
    Number(u32),
    Uuid(u32),
    List(&'a [u8]),
    Other,
}

/// Take one data element off the front.
fn element<'a>(b: &mut &'a [u8]) -> Option<Element<'a>> {
    let (head, mut rest) = b.split_first()?;
    let len = match head & 7 {
        _ if *head == 0 => 0, // nil
        n @ 0..=4 => 1usize << n,
        n => {
            let (l, r) = rest.split_at_checked(1 << (n - 5))?;
            rest = r;
            l.iter().try_fold(0usize, |a, x| a.checked_mul(256)?.checked_add(*x as usize))?
        }
    };
    let (data, rest) = rest.split_at_checked(len)?;
    *b = rest;
    let number = |d: &[u8]| d.iter().take(4).fold(0u32, |a, x| a << 8 | *x as u32);
    Some(match head >> 3 {
        1 if len <= 4 => Element::Number(number(data)),
        3 => Element::Uuid(number(data)), // the long form starts with the short one
        6 | 7 => Element::List(data),
        _ => Element::Other,
    })
}

/// The first RFCOMM channel in the attribute lists: [.. [L2CAP], [RFCOMM, channel] ..].
pub fn rfcomm_channel(lists: &[u8]) -> Option<u8> {
    fn search(mut b: &[u8], depth: u8) -> Option<u8> {
        let mut after_rfcomm = false;
        while !b.is_empty() {
            match element(&mut b)? {
                Element::Uuid(RFCOMM) => after_rfcomm = true,
                Element::Uuid(L2CAP) => after_rfcomm = false,
                Element::Number(n) if after_rfcomm => return u8::try_from(n).ok().filter(|c| (1..=30).contains(c)),
                Element::List(l) if depth < 8 => {
                    if let Some(c) = search(l, depth + 1) {
                        return Some(c);
                    }
                }
                _ => after_rfcomm = false,
            }
        }
        None
    }
    search(lists, 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [ [ 0x0004, [ [L2CAP], [RFCOMM, 7] ] ] ]
    const ANSWER: [u8; 19] = [0x35, 17, 0x35, 15, 0x09, 0, 4, 0x35, 10, 0x35, 3, 0x19, 1, 0, 0x35, 3, 0x19, 0, 3];

    fn lists(channel: &[u8]) -> Vec<u8> {
        let mut v = ANSWER.to_vec();
        v.extend_from_slice(channel);
        for i in [1, 3, 8, 15] {
            v[i] += channel.len() as u8;
        }
        v
    }

    #[test]
    fn finds_the_channel() {
        assert_eq!(rfcomm_channel(&lists(&[0x08, 7])), Some(7));
        assert_eq!(rfcomm_channel(&lists(&[0x08, 0])), None, "no such channel");
        assert_eq!(rfcomm_channel(&[0x35, 0]), None, "the service isn't there");
        // L2CAP with a PSM first (an OBEX-like record): its number isn't the channel
        assert_eq!(rfcomm_channel(&[0x35, 14, 0x35, 6, 0x19, 1, 0, 0x09, 0x10, 5, 0x35, 5, 0x19, 0, 3, 0x08]), None, "cut short");
        assert_eq!(rfcomm_channel(&[0x35, 15, 0x35, 6, 0x19, 1, 0, 0x09, 0x10, 5, 0x35, 5, 0x19, 0, 3, 0x08, 9]), Some(9));
    }

    #[test]
    fn asks_and_reads_answers() {
        let r = request(9, &[0xAB; 16], &[]);
        assert_eq!(&r[..8], &[0x06, 0, 9, 0, 27, 0x35, 17, 0x1C]);
        assert_eq!(r.len(), 32);
        assert!(request(9, &[0; 16], &[1, 2]).ends_with(&[0x09, 0, 4, 2, 1, 2]), "carries on where it stopped");
        assert_eq!(response(9, &[0x07, 0, 9, 0, 6, 0, 2, 0xAA, 0xBB, 1, 5]), Some((&[0xAA, 0xBB][..], &[5][..])));
        assert_eq!(response(8, &[0x07, 0, 9, 0, 6, 0, 2, 0xAA, 0xBB, 1, 5]), None, "someone else's answer");
    }

    /// Whatever a stranger's device sends, no panic.
    #[test]
    fn nonsense_is_harmless() {
        let good = lists(&[0x08, 7]);
        for i in 0..good.len() {
            for v in 0..=255 {
                let mut b = good.clone();
                b[i] = v;
                let _ = (rfcomm_channel(&b), response(1, &b), rfcomm_channel(&b[..i]), response(1, &b[..i]));
            }
        }
        let _ = rfcomm_channel(&[0x35; 4000]);
        assert_eq!(rfcomm_channel(&[0x37, 255, 255, 255, 255, 255, 255, 255, 255]), None);
    }
}
