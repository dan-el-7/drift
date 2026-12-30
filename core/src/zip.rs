//! Compressed file chunks between Drift devices (zstd). Each chunk stands alone, so one that wasn't worth
//! compressing, or wasn't ready in time, simply goes as it is.

/// The largest chunk we unpack. A sender's chunks are 512 KiB; more than this is a broken or hostile one.
pub const MAX_CHUNK: usize = 1024 * 1024;

/// None: it barely shrinks (photos, videos, archives), send it as it is.
pub fn pack(data: &[u8], level: i32) -> Option<Vec<u8>> {
    zstd::bulk::compress(data, level).ok().filter(|z| z.len() * 100 <= data.len() * 97)
}

pub fn unpack(data: &[u8]) -> std::io::Result<Vec<u8>> {
    zstd::bulk::decompress(data, MAX_CHUNK)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packs_what_shrinks_and_refuses_the_rest() {
        let text = b"the same words again and again. ".repeat(4000);
        for level in [-3, 1, 3] {
            let z = pack(&text, level).unwrap();
            assert!(z.len() * 10 < text.len());
            assert_eq!(unpack(&z).unwrap(), text);
        }
        let noise: Vec<u8> = (0..100_000).map(|_| rand::random()).collect();
        assert!(pack(&noise, 1).is_none());
    }

    #[test]
    fn a_tiny_chunk_cannot_unpack_into_a_huge_one() {
        let bomb = zstd::bulk::compress(&vec![0u8; 64 * MAX_CHUNK], 1).unwrap();
        assert!(bomb.len() < 100_000);
        assert!(unpack(&bomb).is_err());
        assert!(unpack(b"not zstd at all").is_err());
    }
}
