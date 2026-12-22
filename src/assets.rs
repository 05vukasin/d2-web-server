//! Static files. They are compiled into the executable, so serving them never touches the disk.
//!
//! The one static file is the page, and it carries the current public state inside it
//! (docs/PAGE.md): `GET /` is rebuilt each time the state changes, from three parts made at
//! build time, and never per request.

mod deflate;
mod gzip;

use std::sync::OnceLock;

use crate::{crypto, csp, wire};
use crate::prepared::{Entry, Set, Wire};

/// The front end, joined from the files in `static/` by `build.rs` before compilation, with an
/// empty state slot. A `static`, not a `const`: a const would be copied into the executable at
/// every place it is used.
pub static INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html"));
/// Everything after the slot's opening tag, compressed once by `build.rs` with `gzip -9 -n`, as
/// a raw deflate stream (no gzip header or trailer). When gzip was missing at build time (or
/// `PAGE_GZIP=off`), build.rs made it with `deflate::fixed_block` instead: larger, but every
/// build has a gzip variant.
static TAIL_DEFLATE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page_tail.deflate"));

/// The opening tag of the state slot. The same text is `SLOT_OPEN` in build.rs, which makes sure
/// the page holds `SLOT_OPEN</script>` exactly once.
const SLOT_OPEN: &[u8] = b"<script id=\"s0\" type=\"text/plain\">";

/// The longest state that is embedded; a longer one leaves the slot empty. Far above the full
/// state of today (about 2 KB). It also keeps HEAD and the state within one stored block of at
/// most 65,535 B, the form `gzip::member` falls back to when compressing would not pay.
const MAX_EMBEDDED: usize = 60_000;

/// `Cache-Control` of the page while the state can change (`page_entry`).
const PAGE_CACHE: &str = "max-age=0, s-maxage=1";

/// `GET /`: the page with `state` (the body of `GET /s`) in its slot. Called by `prepare`
/// (src/store.rs) once at start, after every change of the state and once more at the moment the
/// state becomes final (`is_final`): from then on the page, like every `/s` answer, may be kept by
/// any cache for a day (`wire::CACHE_FINAL`, docs/STATE-PROTOCOL.md "The final state").
pub fn add_prepared(set: &mut Set, state: &[u8], is_final: bool) {
    set.add("/", page_with(state, if is_final { wire::CACHE_FINAL } else { PAGE_CACHE }));
}

/// INDEX cut after the slot's opening tag: (HEAD, TAIL). Found once per process.
fn halves() -> (&'static [u8], &'static [u8]) {
    static AT: OnceLock<usize> = OnceLock::new();
    let at = *AT.get_or_init(|| {
        // build.rs has checked that the slot is there exactly once, so `expect` cannot fail.
        let start = INDEX.windows(SLOT_OPEN.len()).position(|w| w == SLOT_OPEN).expect("the page has a state slot");
        start + SLOT_OPEN.len()
    });
    INDEX.split_at(at)
}

/// May `state` stand between `<script type="text/plain">` and `</script>` as it is?
///
/// The browser reads the slot as raw text up to the first `</script`, and its parser turns CR
/// into LF and NUL into U+FFFD. So the three bytes `<`, NUL and CR are refused, as is anything
/// longer than `MAX_EMBEDDED` or not UTF-8 (the page is). The state is opaque: nothing is
/// escaped, a refused state is simply not embedded and the page fetches `GET /s` instead.
/// The line format already writes every byte below 0x20 as a space (`wire::put`), so in practice
/// only a `<` in a name leaves the slot empty.
fn embeddable(state: &[u8]) -> bool {
    state.len() <= MAX_EMBEDDED
        && !state.iter().any(|&b| b == b'<' || b == 0 || b == b'\r')
        && std::str::from_utf8(state).is_ok()
}

/// The entry for the page with `state` in its slot (or an empty slot, see `embeddable`).
///
/// Work per call, counted in bytes (the page is P bytes with an empty slot, S the state, H the
/// head of the page up to the slot, D the deflated tail; docs/PAGE.md has today's values):
/// - plain: H + S + (P - H) bytes copied into a new buffer, then hashed twice: SHA-256 for the
///   entity tag and CRC-32 for the gzip trailer;
/// - gzip: H + S compressed into one fixed Huffman block (`deflate::fixed_block`: every position
///   hashed once, at most 8 earlier positions compared at each step), D copied after it, 18 B of
///   header and trailer;
/// - `Wire::build` copies each body once more, behind its headers.
///
/// Only the H + S bytes that change are compressed: the tail was compressed by build.rs.
fn page_with(state: &[u8], cache: &str) -> Entry {
    let state = if embeddable(state) { state } else { b"" };
    let (head, tail) = halves();
    let mut plain = Vec::with_capacity(head.len() + state.len() + tail.len());
    plain.extend_from_slice(head);
    plain.extend_from_slice(state);
    plain.extend_from_slice(tail);
    let gz = gzip::member(&plain[..head.len() + state.len()], TAIL_DEFLATE, &plain);
    page_entry(&plain, &gz, cache)
}

/// The three responses for the page: plain, gzip and "304".
///
/// - `Vary: Accept-Encoding` on all three tells every cache that the answer depends on that header.
/// - The entity tag is weak and shared by both variants: they are the same document in different
///   codings (RFC 9110 section 8.8.3.3 would demand two different strong tags). It is taken from
///   the plain page, state included, so it changes with every change of the state and of the build.
/// - `cache` is `PAGE_CACHE` while the state can change. `max-age=0`: a browser keeps the page but
///   asks before reusing it, and gets the "304" if the state has not changed since it took its
///   copy; otherwise the whole new page. `s-maxage=1`: a shared cache may answer for one second,
///   so under a crowd the origin sees about one page request per second per cache. Once the
///   state is final it is `wire::CACHE_FINAL`, a day for every cache.
/// - The 304 repeats ETag, Vary and Cache-Control so a cache can refresh its stored copy
///   (RFC 9110 section 15.4.5).
/// - `Content-Security-Policy` (src/csp.rs, docs/CSP.md) goes with the two 200s only. The 304 does
///   not repeat it: the browser keeps the header fields of its stored copy that a 304 does not
///   carry (RFC 9111 section 4.3.4), so the page it shows still has its policy.
fn page_entry(plain: &[u8], gz: &[u8], cache: &str) -> Entry {
    let tag = format!("W/\"{}\"", &crypto::sha256_hex(plain)[..8]);
    let etag: &str = &tag;
    let vary = ("Vary", "Accept-Encoding");
    let cache = ("Cache-Control", cache);
    let html = ("Content-Type", "text/html; charset=utf-8");
    let gzip = ("Content-Encoding", "gzip");
    let csp = ("Content-Security-Policy", csp::page());
    Entry::new(Wire::build(200, &[html, vary, ("ETag", etag), cache, csp], plain))
        .with_gzip(Wire::build(200, &[html, gzip, vary, ("ETag", etag), cache, csp], gz))
        .with_validator(etag, Wire::build(304, &[vary, ("ETag", etag), cache], b""))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prepared::accepts;

    #[test]
    fn accepts_gzip_header() {
        for value in ["gzip, deflate", "gzip, deflate, br, zstd", "GZIP", "gzip;q=0.5", "br;q=1.0, gzip;q=0.8, *;q=0.1"]
        {
            assert!(accepts(Some(value.as_bytes()), b"gzip"), "{}", value);
        }
        assert!(!accepts(None, b"gzip"));
        for value in ["", "identity", "gzip;q=0", "gzip; q=0.0", "*", "deflate"] {
            assert!(!accepts(Some(value.as_bytes()), b"gzip"), "{}", value);
        }
    }

    fn body(entry: &Entry, accept_encoding: Option<&[u8]>) -> Vec<u8> {
        let w = entry.pick(None, accept_encoding);
        w.bytes()[w.head_len()..].to_vec()
    }

    #[test]
    fn serves_gzip_only_to_clients_that_accept_it() {
        let entry = page_entry(b"<p>plain</p>", b"\x1f\x8b\x08\x00compressed", PAGE_CACHE);
        assert_eq!(body(&entry, Some(b"gzip, deflate")), b"\x1f\x8b\x08\x00compressed");
        assert_eq!(body(&entry, None), b"<p>plain</p>");
        assert_eq!(body(&entry, Some(b"identity")), b"<p>plain</p>");
    }

    fn etag_of(entry: &Entry) -> Vec<u8> {
        let w = entry.pick(None, None);
        let head = &w.bytes()[..w.head_len()];
        let at = head.windows(6).position(|x| x == b"\nETag:").expect("an ETag") + 6;
        head[at..].split(|&b| b == b'\r').next().unwrap().to_vec()
    }

    /// The slot's content in the plain page.
    fn slot(entry: &Entry) -> Vec<u8> {
        let page = body(entry, None);
        let start = page.windows(SLOT_OPEN.len()).position(|w| w == SLOT_OPEN).unwrap() + SLOT_OPEN.len();
        let end = start + page[start..].windows(9).position(|w| w == b"</script>").unwrap();
        page[start..end].to_vec()
    }

    #[test]
    fn page_carries_the_state() {
        let state = b"110\n30,1807945200,120,5\n1010Ana Petrovi\xc4\x87\n";
        let entry = page_with(state, PAGE_CACHE);
        let (head, tail) = halves();
        let mut expected = head.to_vec();
        expected.extend_from_slice(state);
        expected.extend_from_slice(tail);
        assert_eq!(body(&entry, None), expected);
        assert!(head.ends_with(SLOT_OPEN) && tail.starts_with(b"</script>"));
        // An empty state gives the page exactly as build.rs wrote it.
        assert_eq!(body(&page_with(b"", PAGE_CACHE), None), INDEX);
    }

    /// The gzip body, piece by piece: header, HEAD + state as one fixed Huffman block (with its
    /// empty stored block), the tail as build.rs compressed it, CRC-32 and length of the whole
    /// plain page. (test/e2e.py and test/deflate_check.py decode it with independent decoders.)
    #[test]
    fn gzip_page_is_fixed_head_then_compressed_tail() {
        // Every byte the line format can carry and the slot accepts: printable ASCII except `<`,
        // and letters of two and three bytes in UTF-8.
        let mut state = b"110\n".to_vec();
        state.extend((0x20u8..0x7f).filter(|&b| b != b'<'));
        state.extend_from_slice("ćčšđžĆČŠĐŽ€\n".as_bytes());
        let entry = page_with(&state, PAGE_CACHE);
        assert_eq!(slot(&entry), state);
        let plain = body(&entry, None);
        let gz = body(&entry, Some(b"gzip"));
        let dynamic = halves().0.len() + state.len();
        let mut expected = gzip::HEADER.to_vec();
        deflate::fixed_block(&plain[..dynamic], false, &mut expected);
        // The page's head repeats enough that the fixed block is shorter than the stored one.
        assert!(expected.len() - gzip::HEADER.len() < dynamic + 5);
        expected.extend_from_slice(TAIL_DEFLATE);
        expected.extend_from_slice(&crate::crc32::checksum(&plain).to_le_bytes());
        expected.extend_from_slice(&(plain.len() as u32).to_le_bytes());
        assert_eq!(gz, expected);
    }

    /// A small seeded generator (xorshift64), so a failing case can be made again.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }
    }

    /// A state in the line format (docs/STATE-PROTOCOL.md): header, config line, then runners.
    /// Names come from a small list (so they repeat, as real names do), or are made of random
    /// characters of every kind the format carries (printable ASCII but `<`, letters of two,
    /// three and four bytes in UTF-8), sometimes hundreds of characters long.
    fn generated_state(rng: &mut Rng) -> Vec<u8> {
        const NAMES: [&str; 8] =
            ["Ana Petrović", "Marko Jovanović", "Đorđe Perić", "Milica Đorđević", "Uroš Kovačević", "Ana", "Žarko Šćekić", "Jo"];
        const LETTERS: [&str; 14] = ["ć", "č", "š", "đ", "ž", "Ć", "Č", "Š", "Đ", "Ž", "€", "ж", "😀", " "];
        let mut s = format!("11{}\n", rng.next() % 100_000).into_bytes();
        for race in 0..3 {
            if race > 0 {
                s.push(b' ');
            }
            s.extend_from_slice(format!("{},{},120,5", rng.below(200), 1_807_945_200 + rng.below(100_000)).as_bytes());
        }
        s.push(b'\n');
        for _ in 0..rng.below(130) {
            let mut name = String::new();
            if rng.below(3) > 0 {
                name.push_str(NAMES[rng.below(NAMES.len())]);
            } else {
                let len = if rng.below(10) == 0 { 100 + rng.below(400) } else { 1 + rng.below(40) };
                for _ in 0..len {
                    if rng.below(4) == 0 {
                        name.push_str(LETTERS[rng.below(LETTERS.len())]);
                    } else {
                        let c = (0x20 + rng.below(0x5f)) as u8;
                        name.push(if c == b'<' { '>' } else { c as char });
                    }
                }
            }
            crate::wire::put(&mut s, rng.below(1000) as u16, rng.below(8) as u8, &name);
        }
        s
    }

    /// Thousands of inputs, each written as a gzip member with `gzip::member` (or, for the
    /// build.rs fallback, a final fixed block), then decoded by test/deflate_check.py with
    /// Python's zlib and gzip modules and the system's `gzip -t` and `zcat`, and compared byte
    /// for byte. None of them shares code with the encoder. Needs python3 and gzip, like
    /// `./scripts/dev.sh check` itself.
    #[test]
    fn generated_members_decode_in_independent_decoders() {
        let dir = std::env::temp_dir().join(format!("d2-deflate-check-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap(); // a test may panic; the temporary folder is writable
        let (head, tail) = halves();
        let mut cases: Vec<(Vec<u8>, bool)> = Vec::new(); // (HEAD + STATE or any bytes, with the real tail?)
        let with_head = |state: &[u8]| [head, state].concat();
        // The corners: empty state, every character the slot accepts, nothing that repeats
        // (every byte value once; random bytes), long runs (matches of every length up to
        // 258, overlapping their output), and inputs longer than the 32 KB window and than one
        // stored block of 65,535 B (the fallback splits it).
        cases.push((with_head(b""), true));
        let mut every = b"110\n".to_vec();
        every.extend((0x20u8..0x7f).filter(|&b| b != b'<'));
        every.extend_from_slice("ćčšđžĆČŠĐŽ€😀\n".as_bytes());
        cases.push((with_head(&every), true));
        cases.push(((0..=255u8).collect(), false));
        cases.push(((0..=255u8).rev().chain(0..=255u8).collect(), false));
        let mut rng = Rng(0x72_d2_de_f1a7e);
        cases.push(((0..5000).map(|_| rng.next() as u8).collect(), false));
        for len in [1, 2, 3, 4, 257, 258, 259, 260, 516, 1000] {
            cases.push((vec![b'a'; len], false));
            cases.push((b"xy".repeat(len), false));
        }
        cases.push((vec![b'z'; 70_000], false));
        let text: Vec<u8> = (0..50_000).map(|i| b"abcdefghij"[(i * 7 + i / 977) % 10]).collect();
        cases.push((text, false));
        let far: Vec<u8> = (0..40_000).map(|_| rng.next() as u8).collect();
        cases.push(([&far[..], &far[..300]].concat(), false)); // a repeat 40,000 back: out of reach
        cases.push(([&far[..20_000], &far[..300]].concat(), false)); // 20,000 back: in reach
        // The generated states: every tenth with the real tail of the page.
        for k in 0..3000 {
            let state = generated_state(&mut rng);
            cases.push((with_head(&state), k % 10 == 0));
        }
        let c_tail: &[u8] = &[0x73, 0x06, 0x00]; // "C", see gzip::tests::toy_member_fixed
        for (k, (dynamic, real_tail)) in cases.iter().enumerate() {
            let (tail_plain, tail_deflate) = if *real_tail { (tail, TAIL_DEFLATE) } else { (&b"C"[..], c_tail) };
            let plain = [&dynamic[..], tail_plain].concat();
            let gz = gzip::member(dynamic, tail_deflate, &plain);
            std::fs::write(dir.join(format!("{}.gz", k)), &gz).unwrap();
            std::fs::write(dir.join(format!("{}.plain", k)), &plain).unwrap();
        }
        // The fallback of build.rs: the page's tail alone, as one final fixed block.
        let mut gz = gzip::HEADER.to_vec();
        deflate::fixed_block(tail, true, &mut gz);
        gz.extend_from_slice(&crate::crc32::checksum(tail).to_le_bytes());
        gz.extend_from_slice(&(tail.len() as u32).to_le_bytes());
        let k = cases.len();
        std::fs::write(dir.join(format!("{}.gz", k)), &gz).unwrap();
        std::fs::write(dir.join(format!("{}.plain", k)), tail).unwrap();

        let script = concat!(env!("CARGO_MANIFEST_DIR"), "/test/deflate_check.py");
        let run = std::process::Command::new("python3").arg(script).arg(&dir).output().expect("python3");
        let report = String::from_utf8_lossy(&run.stdout).to_string() + &String::from_utf8_lossy(&run.stderr);
        assert!(run.status.success(), "{}", report);
        assert!(report.contains(&format!("{} members", k + 1)), "{}", report);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn unsafe_state_is_not_embedded() {
        for bad in [&b"110\n1010Ana <b>\n"[..], b"110\n1010A\x00na\n", b"110\n1010Ana\r\n", b"110\n\xff\n"] {
            let entry = page_with(bad, PAGE_CACHE);
            assert!(slot(&entry).is_empty(), "{:?}", String::from_utf8_lossy(bad));
            assert_eq!(body(&entry, None), INDEX);
        }
        let long = vec![b'a'; MAX_EMBEDDED + 1];
        assert!(slot(&page_with(&long, PAGE_CACHE)).is_empty());
        let longest = vec![b'a'; MAX_EMBEDDED];
        assert_eq!(slot(&page_with(&longest, PAGE_CACHE)), longest);
    }

    #[test]
    fn etag_follows_state() {
        let a = etag_of(&page_with(b"110\n1010Ana\n", PAGE_CACHE));
        assert_eq!(a, etag_of(&page_with(b"110\n1010Ana\n", PAGE_CACHE)));
        assert_ne!(a, etag_of(&page_with(b"111\n1010Ana\n", PAGE_CACHE)));
        assert_ne!(a, etag_of(&page_with(b"", PAGE_CACHE)));
    }

    #[test]
    fn page_responses_byte_for_byte() {
        let entry = page_entry(b"x", b"gz", PAGE_CACHE);
        // SHA-256 of "x" begins with 2d711642.
        let tag = "W/\"2d711642\"";
        let plain = entry.pick(None, None);
        let expected = format!(
            "HTTP/1.1 200 \r\nConnection:close\r\nContent-Type:text/html; charset=utf-8\r\n\
Vary:Accept-Encoding\r\nETag:{}\r\nCache-Control:max-age=0, s-maxage=1\r\nContent-Security-Policy:{}\r\n\
Content-Length:1\r\n\r\nx",
            tag,
            csp::page()
        );
        assert_eq!(plain.bytes(), expected.as_bytes());
        let gzip = entry.pick(None, Some(b"gzip"));
        let expected = format!(
            "HTTP/1.1 200 \r\nConnection:close\r\nContent-Type:text/html; charset=utf-8\r\n\
Content-Encoding:gzip\r\nVary:Accept-Encoding\r\nETag:{}\r\nCache-Control:max-age=0, s-maxage=1\r\n\
Content-Security-Policy:{}\r\nContent-Length:2\r\n\r\ngz",
            tag,
            csp::page()
        );
        assert_eq!(gzip.bytes(), expected.as_bytes());
        // Both a weak and a strong spelling of the tag get the 304, whatever the client accepts.
        for inm in [&b"W/\"2d711642\""[..], b"\"2d711642\"", b"\"a\", W/\"2d711642\""] {
            let expected = format!(
                "HTTP/1.1 304 \r\nConnection:close\r\nVary:Accept-Encoding\r\nETag:{}\r\n\
Cache-Control:max-age=0, s-maxage=1\r\n\r\n",
                tag
            );
            assert_eq!(entry.pick(Some(inm), Some(b"gzip")).bytes(), expected.as_bytes());
            assert_eq!(expected.len(), 113);
        }
    }
}
