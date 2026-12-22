//! Static files. They are compiled into the executable, so serving them never touches the disk.

use std::sync::OnceLock;

use crate::crypto;
use crate::prepared::{Entry, Set, Wire};

/// The front end, joined from the files in `static/` by `build.rs` before compilation.
/// A `static`, not a `const`: a const would be copied into the executable at every place it is used.
pub static INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html"));
/// The same page compressed once by `build.rs` with `gzip -9 -n`. Empty when gzip was missing
/// at build time (or `PAGE_GZIP=off`): then only the plain page is served.
static INDEX_GZ: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html.gz"));
const QR_JS: &[u8] = include_bytes!("../static/qr.js");

/// Adds `GET /` and `GET /qr.js` to a new set. Each response is built once per process; every
/// set gets a clone of it, which copies pointers, not the 35 KB page.
pub fn add_prepared(set: &mut Set) {
    set.add("/", page().clone());
    set.add("/qr.js", qr_js().clone());
}

/// `GET /`: the whole front end in one HTML document, plain or gzip-compressed.
fn page() -> &'static Entry {
    static PAGE: OnceLock<Entry> = OnceLock::new();
    PAGE.get_or_init(|| page_entry(INDEX, INDEX_GZ))
}

/// The three responses for the page: plain, gzip (only when `gz` is not empty) and "304".
///
/// - `Vary: Accept-Encoding` on all three tells every cache that the answer depends on that header.
/// - The entity tag is weak and shared by both variants: they are the same document in different
///   codings (RFC 9110 section 8.8.3.3 would demand two different strong tags).
/// - `max-age=0`: a browser keeps the page but asks before reusing it, and usually gets the "304".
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

/// `GET /qr.js`: the QR encoder. The file never changes, so a browser may keep it for a year
/// without asking again, and it needs no validator.
fn qr_js() -> &'static Entry {
    static QR: OnceLock<Entry> = OnceLock::new();
    QR.get_or_init(|| {
        Entry::new(Wire::build(
            200,
            &[
                ("Content-Type", "text/javascript; charset=utf-8"),
                ("Cache-Control", "public, max-age=31536000, immutable"),
            ],
            QR_JS,
        ))
    })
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

    #[test]
    fn page_responses_byte_for_byte() {
        let entry = page_entry(b"x", b"gz");
        // SHA-256 of "x" begins with 2d711642.
        let tag = "W/\"2d711642\"";
        let plain = entry.pick(None, None);
        let expected = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html; charset=utf-8\r\n\
Vary: Accept-Encoding\r\nETag: {}\r\nCache-Control: max-age=0, s-maxage=1\r\nContent-Length: 1\r\n\r\nx",
            tag
        );
        assert_eq!(plain.bytes(), expected.as_bytes());
        let gzip = entry.pick(None, Some(b"gzip"));
        let expected = format!(
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/html; charset=utf-8\r\n\
Content-Encoding: gzip\r\nVary: Accept-Encoding\r\nETag: {}\r\nCache-Control: max-age=0, s-maxage=1\r\n\
Content-Length: 2\r\n\r\ngz",
            tag
        );
        assert_eq!(gzip.bytes(), expected.as_bytes());
        // Both a weak and a strong spelling of the tag get the 304, whatever the client accepts.
        for inm in [&b"W/\"2d711642\""[..], b"\"2d711642\"", b"\"a\", W/\"2d711642\""] {
            let expected = format!(
                "HTTP/1.1 304 Not Modified\r\nConnection: close\r\nVary: Accept-Encoding\r\nETag: {}\r\n\
Cache-Control: max-age=0, s-maxage=1\r\n\r\n",
                tag
            );
            assert_eq!(entry.pick(Some(inm), Some(b"gzip")).bytes(), expected.as_bytes());
            assert_eq!(expected.len(), 129);
        }
    }
}
