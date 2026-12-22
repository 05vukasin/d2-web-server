//! Static files. They are compiled into the executable, so serving them never touches the disk.

use std::sync::OnceLock;

use crate::crypto;
use crate::prepared::{Entry, Set, Wire};

/// The front end, joined from the files in `static/` by `build.rs` before compilation.
/// A `static`, not a `const`: a const would be copied into the executable at every place it is used.
pub static INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html"));
const QR_JS: &[u8] = include_bytes!("../static/qr.js");

/// Adds `GET /` and `GET /qr.js` to a new set. Each response is built once per process; every
/// set gets a clone of it, which copies pointers, not the 35 KB page.
pub fn add_prepared(set: &mut Set) {
    set.add("/", page().clone());
    set.add("/qr.js", qr_js().clone());
}

/// `GET /`: the whole front end in one HTML document. The browser asks again every time
/// (`no-cache`) and usually gets the 74-byte "304 Not Modified".
fn page() -> &'static Entry {
    static PAGE: OnceLock<Entry> = OnceLock::new();
    PAGE.get_or_init(|| {
        let etag = format!("\"{}\"", &crypto::sha256_hex(INDEX)[..16]);
        let ok = Wire::build(
            200,
            &[("Content-Type", "text/html; charset=utf-8"), ("ETag", &etag), ("Cache-Control", "no-cache")],
            INDEX,
        );
        Entry::new(ok).with_validator(&etag, Wire::build(304, &[("ETag", &etag)], b""))
    })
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
