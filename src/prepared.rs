//! Prepared responses: a response built once as finished bytes and sent to every visitor as is.
//!
//! Three small functions (`begin`, `header`, `end`) are the only place in the server that knows
//! what an HTTP response looks like. `Wire` is one finished response, status line, headers and body
//! in one shared byte string. `Entry` holds every variant the server can send for one address
//! (plain, gzip, brotli, "304 Not Modified"), and `Entry::pick` chooses among them by the two
//! request headers that matter: `If-None-Match` and `Accept-Encoding`.
//!
//! A response that does not change between two state changes does not need to be assembled again
//! for each visitor: it is built once, and answering is copying a pointer.

// Nothing calls this module until the next http-core task; that task removes this line.
#![allow(dead_code)]

use std::sync::Arc;

// ---------------------------------------------------------------------------------------------
// 1. The response writer
// ---------------------------------------------------------------------------------------------

/// Clears `out`, then writes the status line and `Connection: close`.
pub fn begin(out: &mut Vec<u8>, status: u16) {
    out.clear();
    out.extend_from_slice(b"HTTP/1.1 ");
    push_decimal(out, status as usize);
    out.push(b' ');
    out.extend_from_slice(reason(status).as_bytes());
    out.extend_from_slice(b"\r\nConnection: close\r\n");
}

/// Writes one header line.
///
/// `value` must never contain CR or LF: a line break inside a value would end the header early
/// and let the rest be read as a second header or even a second response ("response splitting").
/// Every caller passes a value made by our own code, never one copied from a request, so this is
/// a programming error and is only checked in debug builds.
pub fn header(out: &mut Vec<u8>, name: &str, value: &str) {
    debug_assert!(!value.as_bytes().contains(&b'\r'), "CR in header value");
    debug_assert!(!value.as_bytes().contains(&b'\n'), "LF in header value");
    out.extend_from_slice(name.as_bytes());
    out.extend_from_slice(b": ");
    out.extend_from_slice(value.as_bytes());
    out.extend_from_slice(b"\r\n");
}

/// Writes Content-Length (when the status may have a body), the empty line and the body.
/// Returns the length of the head: everything before the body.
pub fn end(out: &mut Vec<u8>, status: u16, body: &[u8]) -> usize {
    // RFC 9110 section 8.6: 1xx and 204 responses never carry Content-Length, and a 304 must not
    // announce a length that differs from the full response's, so we leave it out entirely.
    if status >= 200 && status != 204 && status != 304 {
        out.extend_from_slice(b"Content-Length: ");
        push_decimal(out, body.len());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    let head_len = out.len();
    out.extend_from_slice(body);
    head_len
}

/// Appends `n` in decimal by hand, with no formatting machinery: the digits are produced from the last one, so they
/// are written into a small array from the right and the used part is appended.
/// 20 digits are enough for the largest 64-bit number, 18446744073709551615.
fn push_decimal(out: &mut Vec<u8>, n: usize) {
    let mut digits = [0u8; 20];
    let mut start = digits.len();
    let mut rest = n;
    loop {
        start -= 1;
        digits[start] = b'0' + (rest % 10) as u8;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    out.extend_from_slice(&digits[start..]);
}

/// The reason phrase after the status code. Clients ignore it; it is there for people reading
/// the bytes.
fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        304 => "Not Modified",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        505 => "HTTP Version Not Supported",
        _ => "Unknown",
    }
}

// ---------------------------------------------------------------------------------------------
// 2. Wire: one complete response
// ---------------------------------------------------------------------------------------------

/// One complete response as the bytes that go on the wire. Cloning a `Wire` copies a pointer
/// and bumps a counter, not the bytes.
#[derive(Clone)]
pub struct Wire {
    bytes: Arc<[u8]>,
    head_len: usize,
}

impl Wire {
    /// Builds the response once: status line, `headers` in the given order, length and body.
    pub fn build(status: u16, headers: &[(&str, &str)], body: &[u8]) -> Wire {
        let mut out = Vec::new();
        begin(&mut out, status);
        for (name, value) in headers {
            header(&mut out, name, value);
        }
        let head_len = end(&mut out, status, body);
        Wire { bytes: out.into(), head_len }
    }

    /// What a GET is answered with.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// `bytes()[..head_len()]` is what a HEAD is answered with: the same headers, no body.
    pub fn head_len(&self) -> usize {
        self.head_len
    }

    /// For a caller that must keep the bytes alive across a partial write.
    pub fn shared(&self) -> Arc<[u8]> {
        Arc::clone(&self.bytes)
    }
}

// ---------------------------------------------------------------------------------------------
// 3. Entry: everything the server can answer for one request target
// ---------------------------------------------------------------------------------------------

#[derive(Clone)]
pub struct Entry {
    plain: Wire,
    gzip: Option<Wire>,
    brotli: Option<Wire>,
    /// As written in the ETag header, quotes included; empty means there is no validator.
    etag: Vec<u8>,
    not_modified: Option<Wire>,
}

impl Entry {
    pub fn new(plain: Wire) -> Entry {
        Entry { plain, gzip: None, brotli: None, etag: Vec::new(), not_modified: None }
    }

    /// `etag` exactly as it appears in the ETag header (quotes included), and the 304 response
    /// that is sent when the client already has this version.
    pub fn with_validator(mut self, etag: &str, not_modified: Wire) -> Entry {
        self.etag = etag.as_bytes().to_vec();
        self.not_modified = Some(not_modified);
        self
    }

    pub fn with_gzip(mut self, wire: Wire) -> Entry {
        self.gzip = Some(wire);
        self
    }

    pub fn with_brotli(mut self, wire: Wire) -> Entry {
        self.brotli = Some(wire);
        self
    }

    /// The HTTP rules in one place. Both arguments are raw header values.
    ///
    /// 1. If there is a validator and `If-None-Match` matches it: "304 Not Modified".
    /// 2. Otherwise the smallest variant the client accepts: brotli, then gzip, then plain.
    ///
    /// Never allocates. Meant for GET and HEAD only; the caller checks the method.
    pub fn pick(&self, if_none_match: Option<&[u8]>, accept_encoding: Option<&[u8]>) -> &Wire {
        if let (Some(not_modified), Some(value)) = (&self.not_modified, if_none_match) {
            if !self.etag.is_empty() && etag_matches(value, &self.etag) {
                return not_modified;
            }
        }
        if let Some(wire) = &self.brotli {
            if accepts(accept_encoding, b"br") {
                return wire;
            }
        }
        if let Some(wire) = &self.gzip {
            if accepts(accept_encoding, b"gzip") {
                return wire;
            }
        }
        &self.plain
    }
}

// ---------------------------------------------------------------------------------------------
// 4. Two helpers
// ---------------------------------------------------------------------------------------------

/// Does an `If-None-Match` header value name `etag`? The weak comparison of RFC 9110 section
/// 8.8.3.2, which section 13.1.2 prescribes for `If-None-Match`: `W/"abc"` and `"abc"` match.
///
/// This matters behind a CDN: one that compresses a response turns our strong `"abc"` into
/// `W/"abc"`, and the browser sends that back. An exact comparison would never answer 304.
///
/// An ETag may legally contain a comma, which splitting on `,` breaks. Our own tags are
/// hexadecimal, so a foreign tag with a comma only fails to match, which is correct.
pub fn etag_matches(header_value: &[u8], etag: &[u8]) -> bool {
    let etag = strip_weak(etag);
    for member in header_value.split(|&b| b == b',') {
        let member = trim(member);
        if member == b"*" || strip_weak(member) == etag {
            return true;
        }
    }
    false
}

/// Does an `Accept-Encoding` header value allow `coding`? RFC 9110 section 12.5.3.
///
/// A missing header allows nothing but the plain body. A listed coding is allowed unless its
/// weight is zero (`gzip;q=0`). `*` is deliberately not treated as a match: a coding the client
/// did not name is simply not used.
pub fn accepts(header_value: Option<&[u8]>, coding: &[u8]) -> bool {
    let value = match header_value {
        Some(v) => v,
        None => return false,
    };
    for member in value.split(|&b| b == b',') {
        // `gzip;q=0.5` -> name `gzip`, parameters `q=0.5`.
        let (name, params) = match member.iter().position(|&b| b == b';') {
            Some(i) => (&member[..i], &member[i + 1..]),
            None => (member, &member[member.len()..]),
        };
        if !trim(name).eq_ignore_ascii_case(coding) {
            continue;
        }
        let params = trim(params);
        let zero_weight = params.len() >= 2
            && params[..2].eq_ignore_ascii_case(b"q=")
            && params[2..].iter().all(|&b| b == b'0' || b == b'.');
        return !zero_weight;
    }
    false
}

/// Removes the `W/` prefix that marks a weak validator.
fn strip_weak(tag: &[u8]) -> &[u8] {
    tag.strip_prefix(b"W/").unwrap_or(tag)
}

/// Removes spaces and tabs at both ends ("optional white space" in RFC 9110).
fn trim(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_response_byte_for_byte() {
        let mut o = Vec::new();
        begin(&mut o, 304);
        header(&mut o, "ETag", "\"0123456789abcdef\"");
        let head = end(&mut o, 304, b"");
        let expected: &[u8] =
            b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\nETag: \"0123456789abcdef\"\r\n\r\n";
        assert_eq!(o, expected);
        assert_eq!(expected.len(), 74);
        assert_eq!(head, 74);

        // `begin` clears what was there before.
        begin(&mut o, 200);
        header(&mut o, "Content-Type", "text/plain");
        header(&mut o, "Cache-Control", "no-cache");
        let head = end(&mut o, 200, b"hello");
        let expected_head: &[u8] = b"HTTP/1.1 200 OK\r\nConnection: close\r\n\
Content-Type: text/plain\r\nCache-Control: no-cache\r\nContent-Length: 5\r\n\r\n";
        let mut expected = expected_head.to_vec();
        expected.extend_from_slice(b"hello");
        assert_eq!(o, expected);
        assert_eq!(head, expected_head.len());

        begin(&mut o, 204);
        let head = end(&mut o, 204, b"");
        assert_eq!(o, b"HTTP/1.1 204 Unknown\r\nConnection: close\r\n\r\n".to_vec());
        assert_eq!(head, o.len());
        assert!(!o.windows(14).any(|w| w == b"Content-Length"));
    }

    #[test]
    fn decimal_numbers() {
        for (n, text) in [
            (0usize, "0"),
            (7, "7"),
            (10, "10"),
            (35125, "35125"),
            (usize::MAX, "18446744073709551615"),
        ] {
            let mut o = b"x".to_vec();
            push_decimal(&mut o, n);
            assert_eq!(&o[1..], text.as_bytes(), "{}", n);
        }
    }

    #[test]
    fn wire_head_is_the_part_before_the_body() {
        let w = Wire::build(200, &[("Content-Type", "text/plain")], b"body!");
        assert!(w.bytes().ends_with(b"\r\n\r\nbody!"));
        assert_eq!(w.head_len(), w.bytes().len() - 5);
        assert!(w.bytes()[..w.head_len()].ends_with(b"Content-Length: 5\r\n\r\n"));
        assert_eq!(&w.bytes()[w.head_len()..], b"body!");
        // A clone shares the same bytes.
        let c = w.clone();
        assert!(Arc::ptr_eq(&w.shared(), &c.shared()));
    }

    #[test]
    fn etag_comparison_is_weak() {
        let cases: &[(&[u8], &[u8], bool)] = &[
            (b"\"abc\"", b"\"abc\"", true),
            (b"W/\"abc\"", b"\"abc\"", true),
            (b"\"abc\"", b"W/\"abc\"", true),
            (b"\"a\", \"b\"", b"\"b\"", true),
            (b"\"a\",\t\"b\"", b"\"a\"", true),
            (b"*", b"\"abc\"", true),
            (b"\"abd\"", b"\"abc\"", false),
            (b"", b"\"abc\"", false),
            (b"abc", b"\"abc\"", false),
        ];
        for &(value, etag, expected) in cases {
            assert_eq!(
                etag_matches(value, etag),
                expected,
                "{:?} vs {:?}",
                String::from_utf8_lossy(value),
                String::from_utf8_lossy(etag)
            );
        }
    }

    #[test]
    fn accept_encoding() {
        let cases: &[(Option<&[u8]>, &[u8], bool)] = &[
            (Some(&b"gzip, deflate, br, zstd"[..]), b"gzip", true),
            (Some(&b"gzip, deflate, br, zstd"[..]), b"br", true),
            (Some(&b"GZIP"[..]), b"gzip", true),
            (Some(&b"gzip;q=0, br"[..]), b"gzip", false),
            (Some(&b"gzip;q=0, br"[..]), b"br", true),
            (Some(&b"gzip; q=0.0"[..]), b"gzip", false),
            (Some(&b"br;q=0.001"[..]), b"br", true),
            (Some(&b"identity"[..]), b"gzip", false),
            (Some(&b""[..]), b"gzip", false),
            (Some(&b"x-gzip"[..]), b"gzip", false),
            (Some(&b"gzipx"[..]), b"gzip", false),
            (None, b"gzip", false),
        ];
        for &(value, coding, expected) in cases {
            assert_eq!(
                accepts(value, coding),
                expected,
                "{:?} / {:?}",
                value.map(String::from_utf8_lossy),
                String::from_utf8_lossy(coding)
            );
        }
    }

    #[test]
    fn pick_prefers_not_modified_then_the_smallest_encoding() {
        let plain = Wire::build(200, &[], b"plain");
        let gzip = Wire::build(200, &[("Content-Encoding", "gzip")], b"gz");
        let brotli = Wire::build(200, &[("Content-Encoding", "br")], b"b");
        let not_modified = Wire::build(304, &[("ETag", "\"e\"")], b"");
        let full = Entry::new(plain.clone())
            .with_gzip(gzip.clone())
            .with_brotli(brotli.clone())
            .with_validator("\"e\"", not_modified.clone());

        let inm: [Option<&[u8]>; 3] = [None, Some(&b"\"e\""[..]), Some(&b"\"other\""[..])];
        let ae: [Option<&[u8]>; 5] =
            [None, Some(&b"identity"[..]), Some(&b"gzip"[..]), Some(&b"br"[..]), Some(&b"gzip, br"[..])];
        for i in inm {
            for a in ae {
                let expected = if i == Some(b"\"e\"".as_slice()) {
                    &not_modified
                } else {
                    match a {
                        Some(b"br") | Some(b"gzip, br") => &brotli,
                        Some(b"gzip") => &gzip,
                        _ => &plain,
                    }
                };
                assert!(
                    Arc::ptr_eq(&full.pick(i, a).shared(), &expected.shared()),
                    "{:?} {:?}",
                    i.map(String::from_utf8_lossy),
                    a.map(String::from_utf8_lossy)
                );
            }
        }

        // Without a validator, If-None-Match is ignored.
        let bare = Entry::new(plain.clone()).with_gzip(gzip.clone());
        assert!(Arc::ptr_eq(&bare.pick(Some(&b"\"e\""[..]), None).shared(), &plain.shared()));
        assert!(Arc::ptr_eq(&bare.pick(Some(&b"*"[..]), Some(&b"gzip"[..])).shared(), &gzip.shared()));
        // Brotli accepted but not available: gzip.
        assert!(Arc::ptr_eq(&bare.pick(None, Some(&b"br, gzip"[..])).shared(), &gzip.shared()));
    }
}
