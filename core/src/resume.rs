//! Continuing a share on a new connection after its link died, without asking again. Both sides must show
//! they were in the first connection: they hold a secret derived from its handshake, and each proves it
//! against the new connection's auth string. So nobody else can take over a share, on either end.

use hmac::{Hmac, Mac};
use sha2::Sha256;

pub type ShareId = [u8; 16];
pub type Secret = [u8; 32];

pub const SENDER: u8 = 1;
pub const RECEIVER: u8 = 2;

fn mac(secret: &Secret, role: u8, id: &ShareId, auth: &[u8; 32]) -> Hmac<Sha256> {
    let mut m = Hmac::<Sha256>::new_from_slice(secret).expect("any key length");
    m.update(b"drift-resume-v1");
    m.update(&[role]);
    m.update(id);
    m.update(auth);
    m
}

pub fn proof(secret: &Secret, role: u8, id: &ShareId, auth: &[u8; 32]) -> Vec<u8> {
    mac(secret, role, id, auth).finalize().into_bytes().to_vec()
}

pub fn verify(secret: &Secret, role: u8, id: &ShareId, auth: &[u8; 32], proof: &[u8]) -> bool {
    mac(secret, role, id, auth).verify_slice(proof).is_ok()
}

pub fn new_id() -> ShareId {
    rand::random()
}

/// What the receiver has of one announced file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Have {
    /// This many bytes from the start.
    Bytes(u64),
    /// All of it, saved.
    Saved,
}

impl Have {
    pub(crate) fn to_wire(self) -> i64 {
        match self {
            Have::Bytes(n) => n as i64,
            Have::Saved => -1,
        }
    }

    pub(crate) fn from_wire(v: i64) -> Self {
        if v < 0 { Have::Saved } else { Have::Bytes(v as u64) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_proof_fits_one_side_one_share_and_one_connection() {
        let (s, id, auth) = ([7; 32], [1; 16], [2; 32]);
        let p = proof(&s, SENDER, &id, &auth);
        assert!(verify(&s, SENDER, &id, &auth, &p));
        assert!(!verify(&s, RECEIVER, &id, &auth, &p), "can't be sent back");
        assert!(!verify(&s, SENDER, &[9; 16], &auth, &p));
        assert!(!verify(&s, SENDER, &id, &[3; 32], &p), "can't be replayed on another connection");
        assert!(!verify(&[8; 32], SENDER, &id, &auth, &p));
        assert!(!verify(&s, SENDER, &id, &auth, &[]));
    }
}
