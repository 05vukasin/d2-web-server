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
//!
//! The one exception to "no body" is the 429 of the rate limits (`rate_limited`): the page shows
//! a visitor its code `rate_limited`, so it carries `{"error":"rate_limited"}` like the other API
//! refusals, but it is just as fixed as the rest: built once, never formatted per request. So is
//! the 403 of a cross-site POST (`cross_site`, `router::route`), for the same reason: the page
//! may get it and reads its code.

use std::sync::LazyLock;

use crate::limit::{self, Class, Rate};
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
    /// 429, one per bucket: they differ only in `Retry-After`.
    limited_read: Vec<u8>,
    limited_write: Vec<u8>,
    limited_login: Vec<u8>,
    /// 403 `{"error":"cross_site"}`: a POST the browser marks as sent by another site.
    cross_site: Vec<u8>,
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
    limited_read: limited(limit::READ),
    limited_write: limited(limit::WRITE),
    limited_login: limited(limit::LOGIN),
    cross_site: cross_site_answer(),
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

/// 429 for a client whose bucket of `rate` is empty: when to come back (`Retry-After`, the
/// seconds until one token is back), `Cache-Control: no-store` (a cache that kept a 429 would
/// hand it to everybody) and the code the page shows. Refusing costs less than any answer it
/// refuses: no lock beyond the bucket's, no allocation, and the same one `send`.
fn limited(rate: Rate) -> Vec<u8> {
    let mut out = Vec::new();
    prepared::begin(&mut out, 429);
    prepared::header(&mut out, "Content-Type", "application/json");
    prepared::header(&mut out, "Retry-After", &limit::retry_secs(rate).to_string());
    prepared::header(&mut out, "Cache-Control", "no-store");
    prepared::end(&mut out, 429, br#"{"error":"rate_limited"}"#);
    out
}

/// The refusal of a cross-site POST: the code as JSON like every API refusal, and nothing else.
/// No `Cache-Control`: a 403 to a POST is not stored by any cache (RFC 9111 section 3).
fn cross_site_answer() -> Vec<u8> {
    let mut out = Vec::new();
    prepared::begin(&mut out, 403);
    prepared::header(&mut out, "Content-Type", "application/json");
    prepared::end(&mut out, 403, br#"{"error":"cross_site"}"#);
    out
}

/// 403 `cross_site`: a POST whose `Sec-Fetch-Site` is not `same-origin` (`router::route`).
pub fn cross_site() -> &'static [u8] {
    &ALL.cross_site
}

/// 429: the client's bucket for this class of request is empty (src/limit.rs).
pub fn rate_limited(class: Class) -> &'static [u8] {
    match class {
        Class::Read => &ALL.limited_read,
        Class::Write => &ALL.limited_write,
        Class::Login => &ALL.limited_login,
    }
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
        let write = rate_limited(Class::Write);
        assert_eq!(
            write,
            &b"HTTP/1.1 429 \r\nConnection:close\r\nContent-Type:application/json\r\nRetry-After:4\r\nCache-Control:no-store\r\nContent-Length:24\r\n\r\n{\"error\":\"rate_limited\"}"[..],
            "{}",
            String::from_utf8_lossy(write)
        );
        assert_eq!(write.len(), 148);
        let has = |answer: &[u8], part: &[u8]| answer.windows(part.len()).any(|w| w == part);
        assert!(has(rate_limited(Class::Read), b"Retry-After:1\r\n"));
        assert!(has(rate_limited(Class::Login), b"Retry-After:10\r\n"));
        assert_eq!(
            cross_site(),
            &b"HTTP/1.1 403 \r\nConnection:close\r\nContent-Type:application/json\r\nContent-Length:22\r\n\r\n{\"error\":\"cross_site\"}"[..],
            "{}",
            String::from_utf8_lossy(cross_site())
        );
    }
}
