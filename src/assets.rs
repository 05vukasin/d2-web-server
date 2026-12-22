//! Static files. They are compiled into the executable, so serving them never touches the disk.
//!
//! The one static file is the page, and it carries the current public state inside it
//! (docs/PAGE.md): `GET /` is rebuilt each time the state changes, from three parts made at
//! build time, and never per request.

mod gzip;

use std::sync::OnceLock;

use crate::crypto;
use crate::prepared::{Entry, Set, Wire};

/// The front end, joined from the files in `static/` by `build.rs` before compilation, with an
/// empty state slot. A `static`, not a `const`: a const would be copied into the executable at
/// every place it is used.
pub static INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html"));
/// Everything after the slot's opening tag, compressed once by `build.rs` with `gzip -9 -n`, as
/// a raw deflate stream (no gzip header or trailer). Empty when gzip was missing at build time
/// (or `PAGE_GZIP=off`): then only the plain page is served.
static TAIL_DEFLATE: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page_tail.deflate"));

/// The opening tag of the state slot. The same text is `SLOT_OPEN` in build.rs, which makes sure
/// the page holds `SLOT_OPEN</script>` exactly once.
const SLOT_OPEN: &[u8] = b"<script id=\"s0\" type=\"text/plain\">";

/// The longest state that is embedded; a longer one leaves the slot empty. Far above the full
/// state of today (about 2 KB): HEAD and the state then always fit in one stored block of at most
/// 65,535 B.
const MAX_EMBEDDED: usize = 60_000;

/// `GET /`: the page with `state` (the body of `GET /s`) in its slot. Called by `prepare`
/// (src/store.rs) once at start and after every change of the state.
pub fn add_prepared(set: &mut Set, state: &[u8]) {
    set.add("/", page_with(state));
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
/// - gzip: H + S copied into a stored block, D copied after it, 18 B of header and trailer;
/// - `Wire::build` copies each body once more, behind its headers.
///
/// No compressor runs: the tail was compressed by build.rs.
fn page_with(state: &[u8]) -> Entry {
    let state = if embeddable(state) { state } else { b"" };
    let (head, tail) = halves();
    let mut plain = Vec::with_capacity(head.len() + state.len() + tail.len());
    plain.extend_from_slice(head);
    plain.extend_from_slice(state);
    plain.extend_from_slice(tail);
    let gz = if TAIL_DEFLATE.is_empty() {
        Vec::new()
    } else {
        gzip::member(&plain[..head.len() + state.len()], TAIL_DEFLATE, &plain)
    };
    page_entry(&plain, &gz)
}

/// The three responses for the page: plain, gzip (only when `gz` is not empty) and "304".
///
/// - `Vary: Accept-Encoding` on all three tells every cache that the answer depends on that header.
/// - The entity tag is weak and shared by both variants: they are the same document in different
///   codings (RFC 9110 section 8.8.3.3 would demand two different strong tags). It is taken from
///   the plain page, state included, so it changes with every change of the state and of the build.
/// - `max-age=0`: a browser keeps the page but asks before reusing it, and gets the "304" if the
///   state has not changed since it took its copy; otherwise the whole new page.
///   `s-maxage=1`: a shared cache may answer for one second, so under a crowd the origin sees
///   about one page request per second per cache.
/// - The 304 repeats ETag, Vary and Cache-Control so a cache can refresh its stored copy
///   (RFC 9110 section 15.4.5).
fn page_entry(plain: &[u8], gz: &[u8]) -> Entry {
    let tag = format!("W/\"{}\"", &crypto::sha256_hex(plain)[..8]);
    let etag: &str = &tag;
    let vary = ("Vary", "Accept-Encoding");
    let cache = ("Cache-Control", "max-age=0, s-maxage=1");
    let html = ("Content-Type", "text/html; charset=utf-8");
    let mut entry = Entry::new(Wire::build(200, &[html, vary, ("ETag", etag), cache], plain));
    if !gz.is_empty() {
        let gzip = ("Content-Encoding", "gzip");
        entry = entry.with_gzip(Wire::build(200, &[html, gzip, vary, ("ETag", etag), cache], gz));
    }
    entry.with_validator(etag, Wire::build(304, &[vary, ("ETag", etag), cache], b""))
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
        let entry = page_entry(b"<p>plain</p>", b"\x1f\x8b\x08\x00compressed");
        assert_eq!(body(&entry, Some(b"gzip, deflate")), b"\x1f\x8b\x08\x00compressed");
        assert_eq!(body(&entry, None), b"<p>plain</p>");
        assert_eq!(body(&entry, Some(b"identity")), b"<p>plain</p>");
    }

    #[test]
    fn falls_back_without_gzip() {
        // What the server builds when gzip was missing at build time: an empty compressed page.
        let entry = page_entry(b"<p>plain</p>", b"");
        let w = entry.pick(None, Some(b"gzip"));
        assert_eq!(&w.bytes()[w.head_len()..], b"<p>plain</p>");
        assert!(!w.bytes().windows(16).any(|x| x == b"Content-Encoding"));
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
        let entry = page_with(state);
        let (head, tail) = halves();
        let mut expected = head.to_vec();
        expected.extend_from_slice(state);
        expected.extend_from_slice(tail);
        assert_eq!(body(&entry, None), expected);
        assert!(head.ends_with(SLOT_OPEN) && tail.starts_with(b"</script>"));
        // An empty state gives the page exactly as build.rs wrote it.
        assert_eq!(body(&page_with(b""), None), INDEX);
    }

    /// The gzip body, piece by piece: header, HEAD + state as one stored block, the tail as
    /// build.rs compressed it, CRC-32 and length of the whole plain page. (The end-to-end test
    /// decodes it with three independent decoders.)
    #[test]
    fn gzip_page_is_stored_head_then_compressed_tail() {
        if TAIL_DEFLATE.is_empty() {
            return; // built without gzip: there is no gzip variant to check
        }
        // Every byte the line format can carry and the slot accepts: printable ASCII except `<`,
        // and letters of two and three bytes in UTF-8.
        let mut state = b"110\n".to_vec();
        state.extend((0x20u8..0x7f).filter(|&b| b != b'<'));
        state.extend_from_slice("ćčšđžĆČŠĐŽ€\n".as_bytes());
        let entry = page_with(&state);
        assert_eq!(slot(&entry), state);
        let plain = body(&entry, None);
        let gz = body(&entry, Some(b"gzip"));
        let dynamic = halves().0.len() + state.len();
        let mut expected = gzip::HEADER.to_vec();
        expected.push(0x00);
        expected.extend_from_slice(&(dynamic as u16).to_le_bytes());
        expected.extend_from_slice(&(!(dynamic as u16)).to_le_bytes());
        expected.extend_from_slice(&plain[..dynamic]);
        expected.extend_from_slice(TAIL_DEFLATE);
        expected.extend_from_slice(&crate::crc32::checksum(&plain).to_le_bytes());
        expected.extend_from_slice(&(plain.len() as u32).to_le_bytes());
        assert_eq!(gz, expected);
    }

    #[test]
    fn unsafe_state_is_not_embedded() {
        for bad in [&b"110\n1010Ana <b>\n"[..], b"110\n1010A\x00na\n", b"110\n1010Ana\r\n", b"110\n\xff\n"] {
            let entry = page_with(bad);
            assert!(slot(&entry).is_empty(), "{:?}", String::from_utf8_lossy(bad));
            assert_eq!(body(&entry, None), INDEX);
        }
        let long = vec![b'a'; MAX_EMBEDDED + 1];
        assert!(slot(&page_with(&long)).is_empty());
        let longest = vec![b'a'; MAX_EMBEDDED];
        assert_eq!(slot(&page_with(&longest)), longest);
    }

    #[test]
    fn etag_follows_state() {
        let a = etag_of(&page_with(b"110\n1010Ana\n"));
        assert_eq!(a, etag_of(&page_with(b"110\n1010Ana\n")));
        assert_ne!(a, etag_of(&page_with(b"111\n1010Ana\n")));
        assert_ne!(a, etag_of(&page_with(b"")));
    }

    #[test]
    fn page_responses_byte_for_byte() {
        let entry = page_entry(b"x", b"gz");
        // SHA-256 of "x" begins with 2d711642.
        let tag = "W/\"2d711642\"";
        let plain = entry.pick(None, None);
        let expected = format!(
            "HTTP/1.1 200 \r\nConnection:close\r\nContent-Type:text/html; charset=utf-8\r\n\
Vary:Accept-Encoding\r\nETag:{}\r\nCache-Control:max-age=0, s-maxage=1\r\nContent-Length:1\r\n\r\nx",
            tag
        );
        assert_eq!(plain.bytes(), expected.as_bytes());
        let gzip = entry.pick(None, Some(b"gzip"));
        let expected = format!(
            "HTTP/1.1 200 \r\nConnection:close\r\nContent-Type:text/html; charset=utf-8\r\n\
Content-Encoding:gzip\r\nVary:Accept-Encoding\r\nETag:{}\r\nCache-Control:max-age=0, s-maxage=1\r\n\
Content-Length:2\r\n\r\ngz",
            tag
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
