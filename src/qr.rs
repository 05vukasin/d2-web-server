//! The QR code for the cash desk: one fixed symbol, encoder and tests.
//!
//! A QR code is a square of dark and light modules. This module draws exactly one kind of it:
//! version 1 (21x21 modules), error correction level M, byte mode, mask pattern 7. The text it
//! carries is "<start number> <payment reference>", at most 14 bytes, and that always fits.
//! Because nothing but the data can change, everything else is a constant in this file.
//!
//! The steps, in the order the code below follows them (ISO/IEC 18004:2015 section numbers):
//!
//! 1. Data codewords (7.4). The text becomes a bit stream: the mode indicator `0100` (byte mode),
//!    the length as 8 bits, the bytes themselves, the terminator `0000`, then the pad bytes
//!    0xEC and 0x11 in turn until there are 16 codewords (bytes).
//! 2. Error correction (7.5). Ten more codewords are computed with a Reed-Solomon code: the
//!    remainder of a polynomial division over GF(256), the field of 256 elements. A reader uses
//!    them to repair up to about 15 % of damaged codewords (that is what "level M" means).
//! 3. Fixed patterns (6.3, 7.9). Three finder squares in the corners, two timing lines, one
//!    always-dark module and two copies of the format information (which level and which mask).
//!    They are the same in every symbol we draw, so they are written out below as `FIXED`.
//! 4. Placement (7.7.3). The 26 codewords = 208 bits fill the remaining modules in a zig-zag of
//!    two-module-wide columns, starting at the bottom right corner.
//! 5. Mask (7.8). Every data module where `((row + column) % 2 + (row * column) % 3) % 2 == 0` is
//!    flipped, so the picture has no large uniform areas that confuse a camera.
//!
//! The result is 21 rows of 21 bits. The tests compare it bit for bit with two independent
//! encoders (qrencode and the qrcode-generator JavaScript library).

/// Modules per side of a version 1 symbol.
pub const SIZE: usize = 21;
/// Bytes that fit: version 1, level M, byte mode (ISO/IEC 18004:2015 Table 7).
pub const MAX_TEXT: usize = 14;

/// The text inside the code: "<start number> <payment reference>", e.g. "101 ABCD1234".
/// The longest one, "65535 FFFFFFFF", is exactly MAX_TEXT bytes.
pub fn payload(num: u16, pay_ref: &str) -> String {
    format!("{} {}", num, pay_ref)
}

/// What the API sends for one registration: hex(matrix(payload(..))), or "" if it does not fit.
/// "" can only happen if someone edits the journal by hand and makes a reference longer than 8.
pub fn code(num: u16, pay_ref: &str) -> String {
    match matrix(payload(num, pay_ref).as_bytes()) {
        Some(rows) => hex(&rows),
        None => String::new(),
    }
}

/// 126 lowercase hex digits: every row as 6 digits, top row first.
pub fn hex(rows: &[u32; SIZE]) -> String {
    rows.iter().map(|row| format!("{:06x}", row)).collect()
}

// ---------------------------------------------------------------------------------------------
// Step 1: data codewords (ISO 7.4.5, 7.4.9, 7.4.10)
// ---------------------------------------------------------------------------------------------

/// The 16 data codewords. 16 bytes are 128 bits, so the whole stream fits in one u128 and is
/// built by shifting left and OR-ing in each part.
///
/// The standard has two more rules: shorten the terminator if fewer than 4 bits are left, and
/// pad with zero bits to a byte boundary. Neither can fire here: the stream is 4 + 8 + 8n + 4
/// bits, always whole bytes, and with n <= 14 there are always at least 4 bits left.
fn data_codewords(text: &[u8]) -> [u8; 16] {
    let mut bits: u128 = 0b0100; // mode indicator: byte mode
    bits = (bits << 8) | text.len() as u128; // character count: 8 bits in versions 1 to 9
    for &b in text {
        bits = (bits << 8) | b as u128;
    }
    bits <<= 4; // terminator
    for i in 0..(MAX_TEXT - text.len()) {
        // pad codewords, alternating
        bits = (bits << 8) | if i % 2 == 0 { 0xEC } else { 0x11 };
    }
    bits.to_be_bytes()
}

// ---------------------------------------------------------------------------------------------
// Step 2: error correction (ISO 7.5.2 and Annex A)
// ---------------------------------------------------------------------------------------------

/// The generator polynomial g(x) = (x - a^0)(x - a^1)...(x - a^9) for 10 error-correction
/// codewords, a = 2, written highest power first without its leading 1:
/// x^10 + a^251 x^9 + a^67 x^8 + a^46 x^7 + a^61 x^6 + a^118 x^5 + a^70 x^4 + a^64 x^3
///      + a^94 x^2 + a^32 x + a^45.
/// A unit test rebuilds it from the ten roots.
const GENERATOR: [u8; 10] = [216, 194, 159, 111, 199, 94, 95, 113, 157, 193];

/// Multiplication in GF(256) with the field polynomial x^8 + x^4 + x^3 + x^2 + 1 (0x11D):
/// shift and add (addition is XOR), and whenever a bit falls off the top, reduce by
/// x^8 = x^4 + x^3 + x^2 + 1 (0x1D). No tables.
fn gf_mul(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0;
    while b != 0 {
        if b & 1 != 0 {
            product ^= a;
        }
        let carry = a & 0x80 != 0;
        a <<= 1;
        if carry {
            a ^= 0x1D;
        }
        b >>= 1;
    }
    product
}

/// The remainder of data(x) * x^10 divided by g(x): polynomial long division, one data codeword
/// at a time. `rem` holds the running remainder, highest power first.
fn error_correction(data: &[u8; 16]) -> [u8; 10] {
    let mut rem = [0u8; 10];
    for &d in data {
        let factor = d ^ rem[0];
        rem.rotate_left(1);
        rem[9] = 0;
        for i in 0..10 {
            rem[i] ^= gf_mul(GENERATOR[i], factor);
        }
    }
    rem
}

// ---------------------------------------------------------------------------------------------
// Step 3: fixed patterns (ISO 6.3.3 to 6.3.5, 7.9, Annex C)
// ---------------------------------------------------------------------------------------------

/// Everything that is not data, as it looks in every symbol we draw. Bit 20 is column 0.
/// - the three 7x7 finder patterns (top left, top right, bottom left) with their light
///   one-module separators,
/// - the timing patterns on row 6 and column 6, dark on even indexes,
/// - the module at row 13, column 8, which is always dark,
/// - both copies of the format information 0x4AA0 = level M, mask 7 (on row 8 and column 8).
const FIXED: [u32; SIZE] = [
    0b111111100000001111111,
    0b100000100000001000001,
    0b101110100000001011101,
    0b101110100000001011101,
    0b101110100000001011101,
    0b100000101000001000001,
    0b111111101010101111111,
    0b000000000000000000000,
    0b100101101000010100000,
    0b000000000000000000000,
    0b000000100000000000000,
    0b000000000000000000000,
    0b000000100000000000000,
    0b000000001000000000000,
    0b111111100000000000000,
    0b100000101000000000000,
    0b101110100000000000000,
    0b101110101000000000000,
    0b101110100000000000000,
    0b100000100000000000000,
    0b111111101000000000000,
];

/// A 1 wherever a module is not a data module. 233 ones leave 441 - 233 = 208 data modules,
/// exactly 26 codewords of 8 bits.
const RESERVED: [u32; SIZE] = [
    0b111111111000011111111, // rows 0 to 5
    0b111111111000011111111,
    0b111111111000011111111,
    0b111111111000011111111,
    0b111111111000011111111,
    0b111111111000011111111,
    0b111111111111111111111, // row 6: horizontal timing pattern
    0b111111111000011111111,
    0b111111111000011111111, // row 8: format information
    0b000000100000000000000, // rows 9 to 12: only the vertical timing pattern
    0b000000100000000000000,
    0b000000100000000000000,
    0b000000100000000000000,
    0b111111111000000000000, // rows 13 to 20
    0b111111111000000000000,
    0b111111111000000000000,
    0b111111111000000000000,
    0b111111111000000000000,
    0b111111111000000000000,
    0b111111111000000000000,
    0b111111111000000000000,
];

// ---------------------------------------------------------------------------------------------
// Steps 4 and 5: placement and mask (ISO 7.7.3, 7.8.2)
// ---------------------------------------------------------------------------------------------

/// The symbol as 21 rows. Bit 20 of a row is the leftmost module, bit 0 the rightmost; 1 = dark.
/// None if the text is longer than MAX_TEXT bytes.
pub fn matrix(text: &[u8]) -> Option<[u32; SIZE]> {
    if text.len() > MAX_TEXT {
        return None;
    }
    // One block, so there is no interleaving (ISO 7.6): data codewords, then error correction.
    let data = data_codewords(text);
    let mut codewords = [0u8; 26];
    codewords[..16].copy_from_slice(&data);
    codewords[16..].copy_from_slice(&error_correction(&data));

    // Bits go most significant first, in column pairs from the right edge: the first pair
    // upwards, the next downwards, and so on. Inside a pair the right module comes first.
    // Reserved modules are skipped. RESERVED leaves exactly 208 free modules, so `bit` never
    // runs past the 26 codewords (the test `fixed_patterns_are_consistent` checks the count).
    let mut rows = FIXED;
    let mut bit = 0; // index into the 208 bits
    let mut col = SIZE - 1; // right column of the current pair: 20, 18, .., 8, then 5, 3, 1
    let mut upward = true;
    loop {
        for step in 0..SIZE {
            let row = if upward { SIZE - 1 - step } else { step };
            for c in [col, col - 1] {
                let here = 1u32 << (SIZE - 1 - c);
                if RESERVED[row] & here != 0 {
                    continue;
                }
                let dark = (codewords[bit / 8] >> (7 - bit % 8)) & 1 == 1;
                // Mask 7: flip where this is true. Dark XOR flip decides the module.
                let flip = ((row + c) % 2 + (row * c) % 3) % 2 == 0;
                if dark != flip {
                    rows[row] |= here;
                }
                bit += 1;
            }
        }
        if col == 1 {
            break;
        }
        upward = !upward;
        col -= 2;
        if col == 6 {
            col = 5; // the vertical timing pattern owns column 6
        }
    }
    Some(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generator_is_the_product_of_ten_roots() {
        // Multiply (x + 2^i) for i = 0..9; coefficients highest power first.
        // In GF(256) subtraction is XOR, so x - a^i and x + a^i are the same polynomial.
        let mut poly: Vec<u8> = vec![1];
        let mut root = 1u8; // 2^0
        for _ in 0..10 {
            let mut next = vec![0u8; poly.len() + 1];
            for (k, &p) in poly.iter().enumerate() {
                next[k] ^= p; // p * x
                next[k + 1] ^= gf_mul(p, root); // p * root
            }
            poly = next;
            root = gf_mul(root, 2);
        }
        assert_eq!(poly[0], 1);
        assert_eq!(&poly[1..], &GENERATOR[..]);
    }

    #[test]
    fn error_correction_matches_the_published_example() {
        // The 1-M example at https://www.thonky.com/qr-code-tutorial/error-correction-coding
        let data = [32, 91, 11, 120, 209, 114, 220, 77, 67, 64, 236, 17, 236, 17, 236, 17];
        assert_eq!(
            error_correction(&data),
            [196, 35, 39, 119, 235, 215, 231, 226, 93, 23]
        );
    }

    #[test]
    fn worked_example() {
        let text = b"101 ABCD1234";
        let data = data_codewords(text);
        assert_eq!(
            data,
            [
                0x40, 0xC3, 0x13, 0x03, 0x12, 0x04, 0x14, 0x24, 0x34, 0x43, 0x13, 0x23, 0x33,
                0x40, 0xEC, 0x11
            ]
        );
        assert_eq!(
            error_correction(&data),
            [0x17, 0xDF, 0xAB, 0x83, 0x4E, 0x25, 0xAC, 0x3E, 0x14, 0x71]
        );
        assert_eq!(
            matrix(text).map(|rows| hex(&rows)),
            Some(
                "1fca7f10444117495d17465d17475d105c411fd57f00080012dba01aae2901c2e70ba9d105ca99\
                 00163b1fc7b41056ba174700175be31741351045101fdfde"
                    .to_string()
            )
        );
    }

    /// Reads the module at (row, column) of a 21-row matrix: 1 if dark.
    fn module(rows: &[u32; SIZE], row: usize, col: usize) -> u32 {
        (rows[row] >> (SIZE - 1 - col)) & 1
    }

    #[test]
    fn fixed_patterns_are_consistent() {
        let ones: u32 = RESERVED.iter().map(|r| r.count_ones()).sum();
        assert_eq!(ones, 233);
        assert_eq!(SIZE * SIZE - ones as usize, 26 * 8);
        for r in 0..SIZE {
            assert_eq!(FIXED[r] & !RESERVED[r], 0, "row {}", r);
            assert!(RESERVED[r] < 1 << SIZE, "row {}", r);
        }

        // Format information: level M = 00, mask 7 = 111, then 10 BCH(15,5) check bits
        // (generator 10100110111 = 0x537), then XOR with 0x5412.
        let data: u32 = 0b00_111;
        let mut rem = data << 10;
        for i in (10..15).rev() {
            if rem & (1 << i) != 0 {
                rem ^= 0x537 << (i - 10);
            }
        }
        let format = ((data << 10) | rem) ^ 0x5412;
        assert_eq!(format, 0x4AA0);

        // Both copies, bit 0 first, as (row, column).
        let first = [
            (0, 8), (1, 8), (2, 8), (3, 8), (4, 8), (5, 8), (7, 8), (8, 8),
            (8, 7), (8, 5), (8, 4), (8, 3), (8, 2), (8, 1), (8, 0),
        ];
        let second = [
            (8, 20), (8, 19), (8, 18), (8, 17), (8, 16), (8, 15), (8, 14), (8, 13),
            (14, 8), (15, 8), (16, 8), (17, 8), (18, 8), (19, 8), (20, 8),
        ];
        for copy in [first, second] {
            let mut read = 0;
            for (i, &(r, c)) in copy.iter().enumerate() {
                read |= module(&FIXED, r, c) << i;
            }
            assert_eq!(read, 0x4AA0);
        }
    }

    #[test]
    fn matches_reference_encoders() {
        let vectors = include_str!("../test/qr_vectors.txt");
        let mut checked = 0;
        for line in vectors.lines() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (text, expected) = match line.split_once('\t') {
                Some(parts) => parts,
                None => panic!("no TAB in line {:?}", line),
            };
            assert_eq!(
                matrix(text.as_bytes()).map(|rows| hex(&rows)).as_deref(),
                Some(expected),
                "text {:?}",
                text
            );
            checked += 1;
        }
        assert_eq!(checked, 17);
    }

    #[test]
    fn limits() {
        assert!(matrix(b"12345678901234").is_some());
        assert!(matrix(b"123456789012345").is_none());
        assert_eq!(code(65535, "FFFFFFFF").len(), 126);
        assert_eq!(payload(101, "ABCD1234"), "101 ABCD1234");
        assert_eq!(code(1, "123456789012345"), "");
    }
}
