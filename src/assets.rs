//! Static files. They are compiled into the executable, so serving them never touches the disk.

use std::sync::OnceLock;

use crate::crypto;
use crate::http::{self, Body, Request, Response};

/// The front end, joined from the files in `static/` by `build.rs` before compilation.
/// A `static`, not a `const`: a const would be copied into the executable at every place it is used.
pub static INDEX: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/page.html"));
const QR_JS: &[u8] = include_bytes!("../static/qr.js");

fn index_etag() -> &'static str {
    static ETAG: OnceLock<String> = OnceLock::new();
    ETAG.get_or_init(|| format!("\"{}\"", &crypto::sha256_hex(INDEX)[..16]))
}

/// `GET /`: the whole front end in one HTML document.
pub fn page(req: &Request) -> Response {
    http::revalidated(req, index_etag(), "text/html; charset=utf-8", Body::Static(INDEX))
}

/// `GET /qr.js`: the QR encoder, fetched only when a visitor first opens their QR code.
/// The file never changes, so a browser may keep it for a year without asking again.
pub fn qr_js() -> Response {
    Response::new(200, "text/javascript; charset=utf-8", Body::Static(QR_JS))
        .with_header("Cache-Control", "public, max-age=31536000, immutable".to_string())
}
