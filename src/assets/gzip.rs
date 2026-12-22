//! A gzip stream assembled without a compressor: the page with the current state inside it.
//!
//! `docs/PAGE.md` explains the format and why this is valid; in short (RFC 1952, RFC 1951):
//!
//! ```text
//! 10 B   header        1f 8b 08 00 00000000 02 ff
//!        deflate data  a chain of blocks; each block says whether it is the last one
//!          stored block(s): 00, LEN, NLEN, LEN raw bytes      <- HEAD + STATE, made per change
//!          TAIL_DEFLATE: the rest of the page, compressed once by build.rs, ends with the last block
//! 4 B    CRC-32 of the whole plain page, little endian
//! 4 B    length of the whole plain page mod 2^32, little endian
//! ```
//!
//! A submodule of `assets` (the file is `src/assets/gzip.rs`) because only the page uses it.

use crate::crc32;

/// The gzip header: magic `1f 8b`, method 8 (deflate), no flags (no name, comment or extra
/// field), no time stamp, XFL 2 ("maximum compression", what `gzip -9` writes), OS 255 (unknown).
pub const HEADER: [u8; 10] = [0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff];

/// The most a stored block can hold: its length field has 16 bits.
const STORED_MAX: usize = 65_535;

/// Appends `data` as stored (uncompressed) deflate blocks, none of them marked last.
///
/// One block is the byte `00`, the length in two bytes little endian (LEN), the same length with
/// every bit inverted (NLEN, a check), then the bytes themselves. The `00` holds BFINAL = 0 (not
/// the last block) and BTYPE = 00 (stored) in its three low bits; a stored block then skips to
/// the next byte boundary, so the other five bits are padding. That is why a stored block both
/// starts and ends on a byte boundary when the stream before it does.
///
/// Empty input writes nothing: a deflate stream needs no empty block.
pub fn stored_blocks(data: &[u8], out: &mut Vec<u8>) {
    for chunk in data.chunks(STORED_MAX) {
        let len = chunk.len() as u16; // at most 65,535 by `chunks`, so it fits
        out.push(0x00);
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(!len).to_le_bytes());
        out.extend_from_slice(chunk);
    }
}

/// One gzip member whose content is `plain`.
///
/// `dynamic` must be the start of `plain` (HEAD + STATE), and `tail_deflate` the raw deflate
/// stream of the rest of `plain`, compressed on its own and ending with a final block. The
/// result decodes to `plain`: the stored blocks give `dynamic`, the tail gives the rest, and the
/// trailer is computed over the whole of `plain`, as any decoder checks it.
pub fn member(dynamic: &[u8], tail_deflate: &[u8], plain: &[u8]) -> Vec<u8> {
    debug_assert!(plain.starts_with(dynamic), "the stored part is the start of the page");
    // 5 B of block header per 65,535 B of stored data.
    let blocks = dynamic.len() / STORED_MAX + 1;
    let mut out = Vec::with_capacity(HEADER.len() + 5 * blocks + dynamic.len() + tail_deflate.len() + 8);
    out.extend_from_slice(&HEADER);
    stored_blocks(dynamic, &mut out);
    out.extend_from_slice(tail_deflate);
    out.extend_from_slice(&crc32::checksum(plain).to_le_bytes());
    out.extend_from_slice(&(plain.len() as u32).to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stored_block_bytes() {
        let mut out = Vec::new();
        stored_blocks(b"AB", &mut out);
        assert_eq!(out, [0x00, 0x02, 0x00, 0xfd, 0xff, 0x41, 0x42]);
        let mut empty = Vec::new();
        stored_blocks(b"", &mut empty);
        assert!(empty.is_empty());
    }

    #[test]
    fn stored_blocks_split_long_input() {
        let data = vec![b'x'; 70_000];
        let mut out = Vec::new();
        stored_blocks(&data, &mut out);
        assert_eq!(out.len(), 70_000 + 2 * 5);
        // First block: 65,535 = ff ff, NLEN 00 00.
        assert_eq!(out[..5], [0x00, 0xff, 0xff, 0x00, 0x00]);
        // Second block: 4,465 = 0x1171, NLEN 0xee8e.
        let second = 5 + 65_535;
        assert_eq!(out[second..second + 5], [0x00, 0x71, 0x11, 0x8e, 0xee]);
    }

    /// HEAD + STATE = "AB", TAIL = "C". `73 06 00` is "C" compressed by `gzip -9 -n` with its
    /// header and trailer cut off: one final block with fixed Huffman codes. The 28 bytes were
    /// checked with Python's gzip and zlib modules and with `gzip -t`.
    #[test]
    fn toy_member() {
        let got = member(b"AB", &[0x73, 0x06, 0x00], b"ABC");
        let expected = [
            0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0xff, // header
            0x00, 0x02, 0x00, 0xfd, 0xff, 0x41, 0x42, // stored block "AB"
            0x73, 0x06, 0x00, // "C", the final block
            0x48, 0x03, 0x83, 0xa3, // CRC-32 of "ABC", 0xa3830348
            0x03, 0x00, 0x00, 0x00, // length 3
        ];
        assert_eq!(got, expected);
        assert_eq!(got.len(), 28);
    }
}
