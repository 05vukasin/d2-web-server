//! A small deflate encoder (RFC 1951): one block with the fixed Huffman code, and back-references
//! found by a greedy search over a hash chain. docs/PAGE.md, "The state, compressed", explains the
//! code and the bit order with an example.
//!
//! It compresses `HEAD + STATE`, the part of the page that changes with the state, once per
//! change (`gzip::member`), and it is the fallback compressor of `build.rs` for the rest of the
//! page when the `gzip` tool is missing. That is why this file uses nothing but `std` and nothing
//! from the crate: `build.rs` includes it with `#[path = "src/assets/deflate.rs"] mod deflate;`.
//!
//! What it does not do, on purpose: dynamic Huffman codes (a code fitted to the data, sent in the
//! block header), lazy or optimal matching (looking one position ahead, or searching for the
//! cheapest parse). docs/PAGE.md measures what that leaves on the table against `gzip -9`.

/// Collects bits into bytes. Deflate fills each byte from its least significant bit up
/// (RFC 1951 section 3.1.1): the first bit written is bit 0 of the first byte.
struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    /// Bits waiting to fill a byte, the oldest in bit 0.
    acc: u64,
    /// How many bits of `acc` are waiting, always below 8 between calls.
    count: u32,
}

impl<'a> BitWriter<'a> {
    fn new(out: &'a mut Vec<u8>) -> BitWriter<'a> {
        BitWriter { out, acc: 0, count: 0 }
    }

    /// Writes the low `count` bits of `value`, least significant bit first. Used for the block
    /// header and the extra bits of lengths and distances. `count` is at most 13 (the most extra
    /// bits a distance has), so `acc` never holds more than 7 + 13 bits.
    fn bits(&mut self, value: u32, count: u32) {
        self.acc |= (value as u64) << self.count;
        self.count += count;
        while self.count >= 8 {
            self.out.push(self.acc as u8); // the low 8 bits; the cast drops the rest on purpose
            self.acc >>= 8;
            self.count -= 8;
        }
    }

    /// Writes a Huffman code of `count` bits, most significant bit first, as RFC 1951 orders
    /// codes: so the bits are reversed before `bits` writes them low bit first.
    fn code(&mut self, value: u32, count: u32) {
        let mut reversed = 0;
        for i in 0..count {
            reversed = (reversed << 1) | ((value >> i) & 1);
        }
        self.bits(reversed, count);
    }

    /// Pads with zero bits up to the next byte boundary.
    fn align(&mut self) {
        if self.count > 0 {
            self.out.push(self.acc as u8);
            self.acc = 0;
            self.count = 0;
        }
    }
}

/// Lengths 3 to 258 are symbols 257 to 285: the base length of each symbol and how many extra
/// bits follow it (RFC 1951 section 3.2.5). Symbol 257 + k covers BASE[k] up to the next base.
const LENGTH_BASE: [u16; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LENGTH_EXTRA: [u8; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
/// Distances 1 to 32,768 are distance symbols 0 to 29, the same way.
const DISTANCE_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145,
    8193, 12289, 16385, 24577,
];
const DISTANCE_EXTRA: [u8; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// The index of the last base that is not above `value`: which symbol carries `value`.
/// `value` is never below `base[0]` (a length is at least 3, a distance at least 1).
fn symbol(base: &[u16], value: usize) -> usize {
    let mut k = base.len() - 1;
    while base[k] as usize > value {
        k -= 1;
    }
    k
}

/// Writes literal/length symbol `sym` (0 to 287) in the fixed Huffman code (RFC 1951 section
/// 3.2.6). The code is in four ranges; within a range the codes count up from the first one:
///
/// ```text
/// symbols    bits  first code
///   0 - 143    8   0011 0000      literal bytes 0x00 to 0x8f
/// 144 - 255    9   1 1001 0000    literal bytes 0x90 to 0xff (every byte of a UTF-8 letter like ć)
/// 256 - 279    7   000 0000       256 is "end of block", 257 to 279 lengths 3 to 114
/// 280 - 287    8   1100 0000      lengths 115 to 258 (286 and 287 are never used)
/// ```
fn write_symbol(w: &mut BitWriter, sym: u32) {
    if sym < 144 {
        w.code(0b0011_0000 + sym, 8);
    } else if sym < 256 {
        w.code(0b1_1001_0000 + sym - 144, 9);
    } else if sym < 280 {
        w.code(sym - 256, 7);
    } else {
        w.code(0b1100_0000 + sym - 280, 8);
    }
}

/// The size of the hash table: 4,096 heads, one per value of `hash`.
const HASH_SIZE: usize = 4096;
/// How many earlier positions with the same hash are compared, newest first.
const MAX_CHAIN: usize = 8;
/// The longest match deflate can write, and the farthest back it may point.
const MAX_LENGTH: usize = 258;
const WINDOW: usize = 32_768;
/// A match of exactly 3 bytes farther back than this is written as three literals instead:
/// its distance needs 11 or more extra bits, so it would cost about as much as the literals.
const FAR_THREE: usize = 4096;
/// "No earlier position" in the hash chain. Positions are kept as `u32`, half the size of
/// `usize`: the state is at most 60,000 B and the page tail of build.rs about 48 KB.
const NONE: u32 = u32::MAX;

/// The hash of the three bytes at `p`, 12 bits. Equal triples have equal hashes; different
/// triples can share one, which is why every candidate is compared byte by byte.
fn hash(data: &[u8], p: usize) -> usize {
    (((data[p] as usize) << 8) ^ ((data[p + 1] as usize) << 4) ^ (data[p + 2] as usize)) & (HASH_SIZE - 1)
}

/// Appends `data` as one deflate block with the fixed Huffman code (BTYPE = 01).
///
/// `last` marks it as the final block of the stream and pads it to a byte boundary (what
/// `build.rs` needs before the gzip trailer). Otherwise an empty stored block follows it (3 zero
/// header bits, padding to the byte boundary, then LEN = `00 00` and NLEN = `ff ff`), so the
/// output ends on a byte boundary and another byte-aligned block (TAIL_DEFLATE) can follow.
///
/// The search is greedy: at each position the longest match among the last `MAX_CHAIN` positions
/// with the same hash is taken if it is worth it, otherwise the byte is written as a literal.
/// A match may overlap the bytes it produces (distance 1, length 9 after one `a` gives ten `a`):
/// the comparison reads the input, where those bytes already are, so no special case is needed.
pub fn fixed_block(data: &[u8], last: bool, out: &mut Vec<u8>) {
    let n = data.len();
    // head[h]: the newest position whose three bytes hash to h; prev[p]: the position before p
    // with the same hash. Together they are a list per hash, newest first. Both on the heap, not
    // on the stack: a 16 KB array on the stack would stay resident in the thread that runs this.
    assert!(n < NONE as usize, "positions fit in u32");
    let mut head = vec![NONE; HASH_SIZE];
    let mut prev = vec![NONE; n];
    let mut w = BitWriter::new(out);
    w.bits(last as u32, 1); // BFINAL
    w.bits(0b01, 2); // BTYPE 01: fixed Huffman codes

    let mut i = 0;
    while i < n {
        // The longest earlier match for the bytes at i. Positions within 3 bytes of the end
        // have no triple to hash, and are never in the chain either.
        let (mut best_len, mut best_dist) = (0, 0);
        if i + 3 <= n {
            let mut next = head[hash(data, i)];
            let mut tried = 0;
            while next != NONE && tried < MAX_CHAIN && i - next as usize <= WINDOW {
                let candidate = next as usize;
                let limit = MAX_LENGTH.min(n - i);
                let mut len = 0;
                while len < limit && data[candidate + len] == data[i + len] {
                    len += 1;
                }
                if len > best_len {
                    // Strictly longer: on a tie the newer (nearer) candidate, found first, wins.
                    best_len = len;
                    best_dist = i - candidate;
                }
                next = prev[candidate];
                tried += 1;
            }
        }
        let step = if best_len >= 3 && !(best_len == 3 && best_dist > FAR_THREE) {
            let k = symbol(&LENGTH_BASE, best_len);
            write_symbol(&mut w, 257 + k as u32);
            w.bits((best_len - LENGTH_BASE[k] as usize) as u32, LENGTH_EXTRA[k] as u32);
            let k = symbol(&DISTANCE_BASE, best_dist);
            w.code(k as u32, 5); // distance symbols: 5-bit codes 0 to 29, high bit first
            w.bits((best_dist - DISTANCE_BASE[k] as usize) as u32, DISTANCE_EXTRA[k] as u32);
            best_len
        } else {
            write_symbol(&mut w, data[i] as u32);
            1
        };
        // Every position the step covered goes into the chain, so later matches can start there.
        for p in i..i + step {
            if p + 3 <= n {
                let h = hash(data, p);
                prev[p] = head[h];
                head[h] = p as u32; // below NONE, asserted above
            }
        }
        i += step;
    }
    write_symbol(&mut w, 256); // end of block
    if !last {
        w.bits(0b000, 3); // BFINAL 0, BTYPE 00: a stored block ...
    }
    w.align(); // ... which skips to the byte boundary,
    if !last {
        w.out.extend_from_slice(&[0x00, 0x00, 0xff, 0xff]); // ... then LEN 0 and NLEN 0xffff, no data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        fixed_block(data, false, &mut out);
        out
    }

    /// Made by a Python prototype of the same algorithm and decoded back with zlib (issue #72).
    #[test]
    fn fixed_block_vectors() {
        let cases: [(&[u8], &[u8]); 5] = [
            (b"", &[0x02, 0x00, 0x00, 0x00, 0xff, 0xff]),
            (b"a", &[0x4a, 0x04, 0x00, 0x00, 0x00, 0xff, 0xff]),
            (b"abc", &[0x4a, 0x4c, 0x4a, 0x06, 0x00, 0x00, 0x00, 0xff, 0xff]),
            (b"aaaaaaaaaa", &[0x4a, 0x84, 0x03, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff]),
            (b"abcabcabcabc", &[0x4a, 0x4c, 0x4a, 0x86, 0x23, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff]),
        ];
        for (input, expected) in cases {
            assert_eq!(encode(input), expected, "{:?}", String::from_utf8_lossy(input));
        }
    }

    /// `bits` fills from bit 0; `code` puts the high bit of the code first.
    #[test]
    fn bit_writer_orders() {
        let mut out = Vec::new();
        let mut w = BitWriter::new(&mut out);
        w.bits(0b0, 1);
        w.bits(0b01, 2);
        w.code(0, 7);
        w.align();
        assert_eq!(out, [0x02, 0x00]);
        let mut out = Vec::new();
        let mut w = BitWriter::new(&mut out);
        w.code(0b110, 3); // its bits 1, 1, 0, high first, go into bits 0, 1, 2
        w.align();
        assert_eq!(out, [0b011]);
    }

    /// Ten `a`: one literal, then length 9 at distance 1, which overlaps its own output.
    /// 3 header bits + 8 (literal) + 7 (length symbol 263) + 5 (distance symbol 0) + 7 (end of
    /// block) = 30 bits, 4 bytes; the 3 bits of the padding block make it 5.
    #[test]
    fn long_run_uses_overlapping_match() {
        let out = encode(b"aaaaaaaaaa");
        assert_eq!(out.len(), 5 + 4);
        assert_eq!(out[5..], [0x00, 0x00, 0xff, 0xff]);
    }

    #[test]
    fn symbols_at_the_edges_of_the_tables() {
        assert_eq!(symbol(&LENGTH_BASE, 3), 0);
        assert_eq!(symbol(&LENGTH_BASE, 10), 7);
        assert_eq!(symbol(&LENGTH_BASE, 11), 8);
        assert_eq!(symbol(&LENGTH_BASE, 257), 27);
        assert_eq!(symbol(&LENGTH_BASE, 258), 28);
        assert_eq!(symbol(&DISTANCE_BASE, 1), 0);
        assert_eq!(symbol(&DISTANCE_BASE, 4096), 23);
        assert_eq!(symbol(&DISTANCE_BASE, 4097), 24);
        assert_eq!(symbol(&DISTANCE_BASE, 32_768), 29);
    }

    /// A final block ends aligned, with no padding block after it.
    #[test]
    fn last_block_has_no_padding_block() {
        let mut out = Vec::new();
        fixed_block(b"", true, &mut out);
        // BFINAL 1, BTYPE 01, end of block 0000000: bits 1,1,0, then seven 0.
        assert_eq!(out, [0x03, 0x00]);
    }
}
