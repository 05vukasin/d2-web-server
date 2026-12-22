//! CRC-32, the checksum at the end of every journal line (src/journal.rs).

/// CRC-32 as used by Ethernet, gzip and PNG (polynomial 0xEDB88320 in reflected form).
///
/// This is the bit-by-bit version: for every byte, eight shift-and-maybe-xor steps. A table of
/// 256 precomputed values would be about eight times faster, but the journal is about 15 KB and
/// is read once at start, so the version that can be explained at a whiteboard wins.
pub fn checksum(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            // Divide by the polynomial one bit at a time: if the bit that falls out is 1,
            // subtract (xor) the polynomial.
            crc = if crc & 1 == 1 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
        }
    }
    !crc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_values() {
        assert_eq!(checksum(b""), 0x0000_0000);
        assert_eq!(checksum(b"123456789"), 0xCBF4_3926);
        // The 34-byte header payload of the journal test vector (src/journal.rs).
        let header = b"H\t1\t5f3a9c0e11d2b7a4\t0\t101\t201\t301";
        assert_eq!(header.len(), 34);
        assert_eq!(checksum(header), 0xc585_1f39);
    }
}
