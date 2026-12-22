//! The error answers that never change: a status, `Connection: close`, `Content-Length: 0` and,
//! on 405, the `Allow` header. No body and no `Content-Type` (RFC 9110 section 8.3: a type
//! describes a body, and there is none). Nothing reads an error body: the page looks only at the
//! status, and the errors it shows to a visitor come as JSON codes from `router::fail`, which
//! stay JSON.
//!
//! Each answer is built once per process, by the same writer as every other response
//! (`prepared::begin`, `header`, `end`), so the style switches there apply here too. After that,
//! answering a wrong request is sending bytes that already exist: no formatting and no
//! allocation, which matters when the wrong requests come from a scanner.

use std::sync::LazyLock;

use crate::prepared;

/// Every fixed answer, built on first use and kept for the life of the process.
struct All {
    bad_request: Vec<u8>,
    forbidden: Vec<u8>,
    not_found: Vec<u8>,
    get_only: Vec<u8>,
    post_only: Vec<u8>,
    too_large: Vec<u8>,
    head_too_large: Vec<u8>,
    internal: Vec<u8>,
    not_implemented: Vec<u8>,
    version: Vec<u8>,
}

static ALL: LazyLock<All> = LazyLock::new(|| All {
    bad_request: bodiless(400, None),
    forbidden: bodiless(403, None),
    not_found: bodiless(404, None),
    // RFC 9110 section 15.5.6: a 405 MUST name the methods the target does support.
    get_only: bodiless(405, Some("GET, HEAD")),
    post_only: bodiless(405, Some("POST")),
    too_large: bodiless(413, None),
    head_too_large: bodiless(431, None),
    internal: bodiless(500, None),
    not_implemented: bodiless(501, None),
    version: bodiless(505, None),
});

/// One answer with an empty body. `end` writes `Content-Length: 0` for it: without a length the
/// client could only take the closing of the connection as the end, and could not tell a whole
/// answer from a cut one.
fn bodiless(status: u16, allow: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    prepared::begin(&mut out, status);
    if let Some(methods) = allow {
        prepared::header(&mut out, "Allow", methods);
    }
    prepared::end(&mut out, status, b"");
    out
}

/// 403: the request is understood but this client may not have the answer.
pub fn forbidden() -> &'static [u8] {
    &ALL.forbidden
}

/// 404: no such target.
pub fn not_found() -> &'static [u8] {
    &ALL.not_found
}

/// 405 for a target that answers only GET and HEAD.
pub fn get_only() -> &'static [u8] {
    &ALL.get_only
}

/// 405 for a target that answers only POST.
pub fn post_only() -> &'static [u8] {
    &ALL.post_only
}

/// The answer to a request that `request::parse` refused with `status`: 400, 413, 431, 501 or
/// 505. Any other status would be a mistake in the parser, and gets 500.
pub fn for_status(status: u16) -> &'static [u8] {
    match status {
        400 => &ALL.bad_request,
        413 => &ALL.too_large,
        431 => &ALL.head_too_large,
        501 => &ALL.not_implemented,
        505 => &ALL.version,
        _ => &ALL.internal,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_constants_are_well_formed() {
        let all: [(&[u8], &[u8]); 10] = [
            (for_status(400), b"400"),
            (forbidden(), b"403"),
            (not_found(), b"404"),
            (get_only(), b"405"),
            (post_only(), b"405"),
            (for_status(413), b"413"),
            (for_status(431), b"431"),
            (for_status(500), b"500"),
            (for_status(501), b"501"),
            (for_status(505), b"505"),
        ];
        let has = |answer: &[u8], part: &[u8]| answer.windows(part.len()).any(|w| w == part);
        for (answer, code) in all {
            let text = String::from_utf8_lossy(answer);
            assert!(answer.starts_with(b"HTTP/1.1 "), "{}", text);
            assert_eq!(&answer[9..12], code, "{}", text);
            // RFC 9112 section 4: the space after the code is required even without a phrase.
            assert_eq!(answer[12], b' ', "{}", text);
            assert!(answer.ends_with(b"\r\n\r\n"), "{}", text);
            // Header names are written by `prepared::header`, which may or may not put a space
            // after the colon (its `COLON` switch); the checks accept both.
            assert!(has(answer, b"\r\nConnection:close\r\n") || has(answer, b"\r\nConnection: close\r\n"), "{}", text);
            assert!(has(answer, b"\r\nContent-Length:0\r\n") || has(answer, b"\r\nContent-Length: 0\r\n"), "{}", text);
            assert!(!has(answer, b"Content-Type"), "{}", text);
            // Exactly one empty line, at the end: nothing after the head.
            assert_eq!(answer.windows(4).filter(|w| *w == b"\r\n\r\n").count(), 1, "{}", text);
        }
        // Unknown statuses fall back to 500.
        assert_eq!(for_status(418), for_status(500));
        // The two 405 answers name their methods.
        assert!(has(get_only(), b"Allow:GET, HEAD\r\n") || has(get_only(), b"Allow: GET, HEAD\r\n"));
        assert!(has(post_only(), b"Allow:POST\r\n") || has(post_only(), b"Allow: POST\r\n"));
    }

    /// The bytes as the writer's current style produces them, pinned, so that a change of style
    /// shows up here with the new sizes.
    #[test]
    fn error_answers_byte_for_byte() {
        assert_eq!(not_found(), b"HTTP/1.1 404 \r\nConnection:close\r\nContent-Length:0\r\n\r\n");
        assert_eq!(not_found().len(), 53);
        assert_eq!(get_only(), b"HTTP/1.1 405 \r\nConnection:close\r\nAllow:GET, HEAD\r\nContent-Length:0\r\n\r\n");
        assert_eq!(get_only().len(), 70);
        assert_eq!(post_only(), b"HTTP/1.1 405 \r\nConnection:close\r\nAllow:POST\r\nContent-Length:0\r\n\r\n");
        assert_eq!(post_only().len(), 65);
    }
}
