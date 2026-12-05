//! The block checksum taps and offline renders compare.

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

/// FNV-1a 64 over each sample's `to_bits()` as little-endian bytes, in order.
pub fn checksum(samples: &[f32]) -> u64 {
    let mut h = FNV_OFFSET;
    for s in samples {
        for byte in s.to_bits().to_le_bytes() {
            h ^= u64::from(byte);
            h = h.wrapping_mul(FNV_PRIME);
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference FNV-1a 64, written byte by byte.
    fn fnv(bytes: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    #[test]
    fn checksum_known_value() {
        assert_eq!(checksum(&[]), 0xcbf2_9ce4_8422_2325);
        assert_eq!(checksum(&[0.0]), fnv(&[0, 0, 0, 0]));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&1.0f32.to_bits().to_le_bytes());
        bytes.extend_from_slice(&(-0.5f32).to_bits().to_le_bytes());
        assert_eq!(checksum(&[1.0, -0.5]), fnv(&bytes));
        assert_ne!(checksum(&[1.0, -0.5]), checksum(&[-0.5, 1.0]));
    }
}
