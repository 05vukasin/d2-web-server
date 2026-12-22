//! Random bytes from the kernel, SHA-256, HMAC-SHA256 and PBKDF2, without external libraries.

use std::fs::File;
use std::io::{self, Read};
use std::sync::OnceLock;

/// `/dev/urandom`, opened once at start-up by `init`. Opening it on every call would need a free
/// file descriptor at that moment, and a server flooded with idle connections has none; the
/// registration would then fail although nothing is wrong with it.
static URANDOM: OnceLock<File> = OnceLock::new();

/// Opens `/dev/urandom`. `main` calls this before anything else, so a machine without it fails
/// at start-up with a clear message instead of at the first registration.
pub fn init() -> io::Result<()> {
    let file = File::open("/dev/urandom")?;
    // A second call keeps the first file; the extra one is closed when `file` is dropped here.
    let _ = URANDOM.set(file);
    Ok(())
}

/// `n` cryptographically random bytes, read from the kernel.
pub fn random_bytes(n: usize) -> io::Result<Vec<u8>> {
    let Some(file) = URANDOM.get() else {
        return Err(io::Error::other("crypto::init was not called"));
    };
    let mut buf = vec![0u8; n];
    // `Read` is implemented for `&File`, so every thread can read through a shared reference.
    // Reads from /dev/urandom have no file position, so the threads do not disturb each other.
    (&*file).read_exact(&mut buf)?;
    Ok(buf)
}

/// `n` cryptographically random bytes as a hex string (2n characters).
pub fn random_hex(n: usize) -> io::Result<String> {
    Ok(hex(&random_bytes(n)?))
}

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{:02x}", b)).collect()
}

/// A comparison that always takes the same time, wherever the strings differ,
/// so an attacker cannot guess a token by measuring response times.
pub fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// The starting state of SHA-256 (FIPS 180-4, section 5.3.3).
const IV: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

/// Mixes one 64-byte block into the state `h`. SHA-256 is this step repeated once per block.
fn compress(h: &mut [u32; 8], block: &[u8]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = *h;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let t2 = s0.wrapping_add(maj);
        hh = g;
        g = f;
        f = e;
        e = d.wrapping_add(t1);
        d = c;
        c = b;
        b = a;
        a = t1.wrapping_add(t2);
    }
    for (x, y) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
        *x = x.wrapping_add(y);
    }
}

/// The state written out as the 32-byte digest.
fn state_bytes(h: &[u32; 8]) -> [u8; 32] {
    let mut out = [0u8; 32];
    for (i, v) in h.iter().enumerate() {
        out[4 * i..4 * i + 4].copy_from_slice(&v.to_be_bytes());
    }
    out
}

/// SHA-256 as specified in FIPS 180-4.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = IV;

    // Padding: a single 1 bit, zeros, then the message length in bits (64 bits),
    // up to a whole number of 64-byte blocks.
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    msg.push(0x80);
    while msg.len() % 64 != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.chunks(64) {
        compress(&mut h, block);
    }
    state_bytes(&h)
}

/// The two key blocks of HMAC (RFC 2104): the key, zero-padded to 64 bytes, XOR 0x36 (inner)
/// and XOR 0x5c (outer). A key longer than one block is first replaced by its SHA-256.
fn pads(key: &[u8]) -> ([u8; 64], [u8; 64]) {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..32].copy_from_slice(&sha256(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = [0u8; 64];
    let mut outer = [0u8; 64];
    for i in 0..64 {
        inner[i] = block[i] ^ 0x36;
        outer[i] = block[i] ^ 0x5c;
    }
    (inner, outer)
}

/// HMAC-SHA256 (RFC 2104): a hash with a key, `sha256(outer || sha256(inner || msg))`.
pub fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let (inner, outer) = pads(key);
    let mut first = inner.to_vec();
    first.extend_from_slice(msg);
    let mut second = outer.to_vec();
    second.extend_from_slice(&sha256(&first));
    sha256(&second)
}

/// Finishes a SHA-256 whose state already holds one 64-byte block and whose message ends with
/// the 32 bytes `tail`. The last block is the tail, 0x80, zeros, and the length of the whole
/// message (64 + 32 bytes = 768 bits, not just the tail) as a big-endian u64.
fn finish(mut state: [u32; 8], tail: &[u8; 32]) -> [u8; 32] {
    let mut block = [0u8; 64];
    block[..32].copy_from_slice(tail);
    block[32] = 0x80;
    block[56..].copy_from_slice(&768u64.to_be_bytes());
    compress(&mut state, &block);
    state_bytes(&state)
}

/// PBKDF2-HMAC-SHA256 (RFC 8018), one 32-byte output block. `rounds` below 1 counts as 1.
///
/// `U1 = HMAC(password, salt || 00 00 00 01)`, `Un = HMAC(password, Un-1)`, and the result is
/// the XOR of all `U`. The two key blocks are the same in every round, so they are compressed
/// once here and each round costs only two calls of `compress`, with no allocation.
pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], rounds: u32) -> [u8; 32] {
    let (inner_pad, outer_pad) = pads(password);
    let mut inner0 = IV;
    compress(&mut inner0, &inner_pad);
    let mut outer0 = IV;
    compress(&mut outer0, &outer_pad);

    let mut first = salt.to_vec();
    first.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &first);
    let mut out = u;
    for _ in 1..rounds.max(1) {
        u = finish(outer0, &finish(inner0, &u));
        for (o, x) in out.iter_mut().zip(u) {
            *o ^= x;
        }
    }
    out
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex(&sha256(data))
}

/// Base64 with the standard alphabet and `=` padding (RFC 4648, section 4): every 3 bytes become
/// 4 characters of 6 bits each; a last group of 1 or 2 bytes is padded with zero bits and
/// written as 2 or 3 characters plus `==` or `=`. The content security policy names the page's
/// script by its SHA-256 in this form (src/csp.rs).
pub fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for group in bytes.chunks(3) {
        // The group as one 24-bit number, missing bytes as zero.
        let n = (group[0] as u32) << 16 | (*group.get(1).unwrap_or(&0) as u32) << 8 | *group.get(2).unwrap_or(&0) as u32;
        // 1 byte gives 2 characters, 2 give 3, 3 give 4; the rest is padding.
        for k in 0..4 {
            if k <= group.len() {
                out.push(ALPHABET[(n >> (18 - 6 * k) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_digests() {
        assert_eq!(sha256_hex(b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }

    /// RFC 4231, test cases 1, 2 and 6.
    #[test]
    fn hmac_vectors() {
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        assert_eq!(
            hex(&hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First")),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    /// The commonly cited PBKDF2-HMAC-SHA256 vectors, the first 32 bytes of the RFC 7914 one,
    /// and a password longer than one block.
    #[test]
    fn pbkdf2_vectors() {
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
        assert_eq!(
            hex(&pbkdf2_sha256(b"passwd", b"salt", 1)),
            "55ac046e56e3089fec1691c22544b605f94185216dde0465e68b9d57c20dacbc"
        );
        let salt: Vec<u8> = (0u8..16).collect();
        assert_eq!(
            hex(&pbkdf2_sha256(&[b'a'; 65], &salt, 3)),
            "7aaa1dd92e5fc6254f1c77b7aa7c0cb8e7a4d073fc662914f0b3422d779215ab"
        );
    }

    #[test]
    fn random_hex_has_the_right_length_and_changes() {
        init().unwrap(); // every Linux machine has /dev/urandom
        let a = random_hex(16).unwrap();
        let b = random_hex(16).unwrap();
        assert_eq!(a.len(), 32);
        assert!(a.bytes().all(|c| c.is_ascii_hexdigit()));
        // Two equal draws of 128 random bits would mean the bytes are not random.
        assert_ne!(a, b);
        assert_eq!(random_hex(4).unwrap().len(), 8);
    }

    /// RFC 4648, section 10.
    #[test]
    fn base64_known_vectors() {
        for (input, expected) in
            [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")]
        {
            assert_eq!(base64(input.as_bytes()), expected);
        }
        // Every 6-bit value once, so the last two characters of the alphabet are checked too.
        assert_eq!(base64(&[0xfb, 0xff, 0xbf]), "+/+/");
        // The SHA-256 of "abc" as a policy names a script.
        assert_eq!(base64(&sha256(b"abc")), "ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=");
    }

    #[test]
    fn constant_time_comparison() {
        assert!(same("abc", "abc"));
        assert!(!same("abc", "abd"));
        assert!(!same("abc", "ab"));
    }
}
