//! Reading one HTTP/1.1 request out of a byte buffer, without copying and without allocating.
//!
//! `parse` is a function from bytes to one of three answers: "not all of it is here yet", "here is
//! the request" or "this is wrong, answer with this status". It keeps no state between calls and
//! does no I/O, so the event loop can call it again after every piece of a request, and it
//! can be tested without opening a socket. Every field of a `Request` is a slice of the caller's
//! buffer: nothing is copied and nothing is stored for headers the server does not look at.
//!
//! The caller appends whatever it receives to one buffer and calls `parse` on the whole buffer
//! again. Rescanning from the start is cheap because the head is at most `MAX_HEAD` bytes.

/// The request line, the headers and the empty line that ends them, together.
pub const MAX_HEAD: usize = 4096;
/// The largest body we accept (a registration form is a few hundred bytes).
pub const MAX_BODY: usize = 2048;
/// A buffer this large always holds a whole acceptable request.
pub const REQUEST_BUFFER: usize = MAX_HEAD + MAX_BODY;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Get,
    Head,
    Post,
    Other,
}

/// One parsed request. Every field is a view into the caller's buffer; nothing is copied.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Request<'a> {
    pub method: Method,
    /// Exactly as sent, e.g. `b"/api/state?v=17"`; always starts with `/`.
    pub target: &'a [u8],
    /// The target before the first `?`.
    pub path: &'a str,
    /// The target after the first `?`, or `""`.
    pub query: &'a str,
    pub if_none_match: Option<&'a [u8]>,
    pub accept_encoding: Option<&'a [u8]>,
    pub cookie: Option<&'a [u8]>,
    /// `X-Forwarded-Proto: https`: a proxy in front of us received the request over TLS.
    pub forwarded_https: bool,
    /// `CF-Connecting-IP`: the visitor's address as a Cloudflare tunnel writes it. Any client can
    /// send this header too, so only `client::address` reads it, and believes it only when the
    /// connection comes from the trusted proxy. The first value; see `connecting_ip_count`.
    pub connecting_ip: Option<&'a [u8]>,
    /// How many `CF-Connecting-IP` lines the request had (counting stops at 255). A proxy writes
    /// exactly one; two mean that one of them came from somebody else.
    pub connecting_ip_count: u8,
    /// `Sec-Fetch-Site`: where the browser says the request comes from (`same-origin`,
    /// `same-site`, `cross-site`, `none`). The browser writes it itself and page script cannot
    /// set or change it; `router::route` refuses a POST whose value is not `same-origin`. The
    /// first value counts. `None` for a client that does not send it (curl, an old browser).
    pub fetch_site: Option<&'a [u8]>,
    pub body: &'a [u8],
    /// Head plus body: how much of the buffer this request used.
    pub consumed: usize,
}

impl<'a> Request<'a> {
    /// All cookies as (name, value) pairs: `Cookie: a=1; b=2`. Empty if there is no `Cookie`
    /// header or it is not UTF-8. Of several `Cookie` headers only the first counts (browsers
    /// send one).
    ///
    /// Allocates the list; only the handlers built for one request call it, never the hot path.
    pub fn cookies(&self) -> Vec<(&'a str, &'a str)> {
        let Some(Ok(header)) = self.cookie.map(std::str::from_utf8) else {
            return Vec::new();
        };
        header.split(';').filter_map(|c| c.trim().split_once('=')).collect()
    }

    /// One field of a form body such as `name=Ana&race=21`, URL-decoded. Empty if missing.
    /// Allocates; only the handlers built for one request call it.
    pub fn form_value(&self, name: &str) -> String {
        String::from_utf8_lossy(self.body)
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(k, _)| url_decode(k) == name)
            .map(|(_, v)| url_decode(v))
            .unwrap_or_default()
    }
}

/// `%C4%87` -> `ć`, `+` -> space.
fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(hi), Some(lo)) => {
                    out.push(hi * 16 + lo);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[derive(PartialEq, Eq, Debug)]
pub enum Parsed<'a> {
    /// Not all of the request has arrived. Read more and call again with the longer buffer.
    Incomplete,
    Complete(Request<'a>),
    /// The request is not acceptable. Answer with this status and close.
    Invalid(u16),
}

/// `buf` holds every byte received on this connection so far.
///
/// The contract the caller relies on:
/// - `Incomplete` is returned only while `buf.len() < REQUEST_BUFFER`, so a caller with a buffer of
///   `REQUEST_BUFFER` bytes always has room to read more when asked to.
/// - Any other result is final: appending bytes and calling again gives the same result. Bytes
///   after `consumed` are ignored (one request per connection).
/// - No input makes it panic or allocate.
pub fn parse(buf: &[u8]) -> Parsed<'_> {
    let Some(&first_byte) = buf.first() else {
        return Parsed::Incomplete;
    };
    // Every method is upper-case letters. A request that starts with anything else (a TLS
    // handshake sent to the plain port starts with 0x16) can never become valid, so there is no
    // reason to wait for the end of the line.
    if !first_byte.is_ascii_uppercase() {
        return Parsed::Invalid(400);
    }
    // The head must end within the first MAX_HEAD bytes; we never look further for it.
    let window = &buf[..buf.len().min(MAX_HEAD)];

    // Fields of the request, filled in as the lines are read.
    let mut method = Method::Other;
    let mut target: &[u8] = b"";
    let mut if_none_match = None;
    let mut accept_encoding = None;
    let mut cookie = None;
    let mut forwarded_proto: Option<&[u8]> = None;
    let mut connecting_ip = None;
    let mut connecting_ip_count: u8 = 0;
    let mut fetch_site = None;
    let mut content_length: Option<usize> = None;

    let mut pos = 0; // start of the next line
    let mut first = true;
    loop {
        // `pos` only ever moves just past an LF that was found inside `window`, so it is at most
        // `window.len()` and this slice is always in bounds.
        let rest = &window[pos..];
        let Some(lf) = rest.iter().position(|&b| b == b'\n') else {
            // No complete line left in the window. If the window is already full, the head is
            // too long; otherwise the rest of it simply has not arrived yet.
            return if buf.len() >= MAX_HEAD { Parsed::Invalid(431) } else { Parsed::Incomplete };
        };
        let mut line = &rest[..lf];
        pos += lf + 1;
        // A line ends with LF; one CR right before it is dropped (clients send CRLF).
        if let Some((&b'\r', without_cr)) = line.split_last() {
            line = without_cr;
        }
        // A CR anywhere else could make two programs disagree on where a line ends.
        if line.contains(&b'\r') {
            return Parsed::Invalid(400);
        }

        if first {
            first = false;
            match request_line(line) {
                Ok((m, t)) => {
                    method = m;
                    target = t;
                }
                Err(status) => return Parsed::Invalid(status),
            }
            continue;
        }
        if line.is_empty() {
            break; // the empty line ends the head; `pos` is now the length of the head
        }

        let (name, value) = match header_line(line) {
            Ok(header) => header,
            Err(status) => return Parsed::Invalid(status),
        };
        // Only a handful of headers matter. Comparing lengths first dismisses most of the others
        // without looking at a single letter. Of repeated headers the first one counts.
        match name.len() {
            6 if name.eq_ignore_ascii_case(b"Cookie") => {
                if cookie.is_none() {
                    cookie = Some(value);
                }
            }
            13 if name.eq_ignore_ascii_case(b"If-None-Match") => {
                if if_none_match.is_none() {
                    if_none_match = Some(value);
                }
            }
            14 if name.eq_ignore_ascii_case(b"Content-Length") => {
                // Two lengths could be read differently by a proxy and by us: refuse.
                if content_length.is_some() {
                    return Parsed::Invalid(400);
                }
                match body_length(value) {
                    Ok(n) => content_length = Some(n),
                    Err(status) => return Parsed::Invalid(status),
                }
            }
            14 if name.eq_ignore_ascii_case(b"Sec-Fetch-Site") => {
                if fetch_site.is_none() {
                    fetch_site = Some(value);
                }
            }
            15 if name.eq_ignore_ascii_case(b"Accept-Encoding") => {
                if accept_encoding.is_none() {
                    accept_encoding = Some(value);
                }
            }
            // Counted as well as kept: `client::address` must tell "once" from "twice".
            16 if name.eq_ignore_ascii_case(b"CF-Connecting-IP") => {
                if connecting_ip.is_none() {
                    connecting_ip = Some(value);
                }
                connecting_ip_count = connecting_ip_count.saturating_add(1);
            }
            17 if name.eq_ignore_ascii_case(b"X-Forwarded-Proto") => {
                if forwarded_proto.is_none() {
                    forwarded_proto = Some(value);
                }
            }
            // Chunked request bodies are not supported.
            17 if name.eq_ignore_ascii_case(b"Transfer-Encoding") => return Parsed::Invalid(501),
            _ => {} // any other header is skipped without being stored
        }
    }
    let head_len = pos;

    // The target was checked to be visible ASCII, so it is valid UTF-8 and these cannot fail;
    // answering 400 instead of unwrapping keeps a bad client from ever taking the server down.
    let (path, query) = match target.iter().position(|&b| b == b'?') {
        Some(q) => (&target[..q], &target[q + 1..]),
        None => (target, &b""[..]),
    };
    let (Ok(path), Ok(query)) = (std::str::from_utf8(path), std::str::from_utf8(query)) else {
        return Parsed::Invalid(400);
    };

    // Body: exactly Content-Length bytes after the head. head_len <= MAX_HEAD and
    // n <= MAX_BODY, so waiting here only happens while buf.len() < REQUEST_BUFFER.
    let n = content_length.unwrap_or(0);
    let Some(body) = buf.get(head_len..head_len + n) else {
        return Parsed::Incomplete;
    };

    Parsed::Complete(Request {
        method,
        target,
        path,
        query,
        if_none_match,
        accept_encoding,
        cookie,
        forwarded_https: forwarded_proto == Some(&b"https"[..]),
        connecting_ip,
        connecting_ip_count,
        fetch_site,
        body,
        consumed: head_len + n,
    })
}

/// `METHOD TARGET VERSION`, split at the first and at the last space.
fn request_line(line: &[u8]) -> Result<(Method, &[u8]), u16> {
    let first_space = line.iter().position(|&b| b == b' ');
    let last_space = line.iter().rposition(|&b| b == b' ');
    let (Some(first_space), Some(last_space)) = (first_space, last_space) else {
        return Err(400);
    };
    if first_space == last_space {
        return Err(400); // only one space: a part is missing
    }
    let method = &line[..first_space];
    let target = &line[first_space + 1..last_space];
    let version = &line[last_space + 1..];

    if method.is_empty() || !method.iter().all(u8::is_ascii_uppercase) {
        return Err(400);
    }
    // Only origin-form (`/path?query`) is served; `*` and `http://host/` are refused. Visible
    // ASCII only, so a space or a byte above 0x7E can never sneak into a path.
    if target.first() != Some(&b'/') || !target.iter().all(|&b| is_visible(b)) {
        return Err(400);
    }
    if version != b"HTTP/1.1" && version != b"HTTP/1.0" {
        // An HTTP version we do not speak has its own status; anything else is just malformed.
        return Err(if version.starts_with(b"HTTP/") { 505 } else { 400 });
    }

    let method = match method {
        b"GET" => Method::Get,
        b"HEAD" => Method::Head,
        b"POST" => Method::Post,
        _ => Method::Other,
    };
    Ok((method, target))
}

/// `Name: value` -> (name, value with spaces and tabs trimmed at both ends).
fn header_line(line: &[u8]) -> Result<(&[u8], &[u8]), u16> {
    // A line starting with white space continues the previous one ("obsolete line folding").
    // RFC 9112 lets a server reject it, which is simpler and safer than joining lines.
    if matches!(line.first(), Some(b' ' | b'\t')) {
        return Err(400);
    }
    let Some(colon) = line.iter().position(|&b| b == b':') else {
        return Err(400);
    };
    let name = &line[..colon];
    // This also refuses `Host : x`: a space before the colon is not allowed (RFC 9112 5.1).
    if name.is_empty() || !name.iter().all(|&b| is_visible(b)) {
        return Err(400);
    }
    Ok((name, trim(&line[colon + 1..])))
}

/// Content-Length: 1 to 7 ASCII digits, at most MAX_BODY.
/// Folded by hand because `str::parse` would also accept a leading `+`.
fn body_length(value: &[u8]) -> Result<usize, u16> {
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return Err(400);
    }
    if value.len() > 7 {
        return Err(413); // a well-formed number, just far too large; also rules out overflow
    }
    let n = value.iter().fold(0usize, |n, &d| n * 10 + usize::from(d - b'0'));
    if n > MAX_BODY {
        return Err(413);
    }
    Ok(n)
}

/// Visible ASCII: the bytes allowed in a target and in a header name.
fn is_visible(b: u8) -> bool {
    (0x21..=0x7E).contains(&b)
}

fn trim(mut value: &[u8]) -> &[u8] {
    while let Some((&(b' ' | b'\t'), rest)) = value.split_first() {
        value = rest;
    }
    while let Some((&(b' ' | b'\t'), rest)) = value.split_last() {
        value = rest;
    }
    value
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A body of exactly MAX_BODY bytes, for the row that tests the limit.
    static FULL_BODY: [u8; MAX_BODY] = [b'x'; MAX_BODY];

    /// The request most rows differ from only in a few fields.
    fn get(target: &'static [u8], path: &'static str, query: &'static str, consumed: usize) -> Request<'static> {
        Request {
            method: Method::Get,
            target,
            path,
            query,
            if_none_match: None,
            accept_encoding: None,
            cookie: None,
            forwarded_https: false,
            connecting_ip: None,
            connecting_ip_count: 0,
            fetch_site: None,
            body: b"",
            consumed,
        }
    }

    /// `GET / HTTP/1.1` with one `X-Pad` header, padded so the whole head is `len` bytes.
    fn padded_head(len: usize) -> Vec<u8> {
        let start = b"GET / HTTP/1.1\r\nX-Pad: ";
        let end = b"\r\n\r\n";
        let mut bytes = start.to_vec();
        bytes.resize(len - end.len(), b'a');
        bytes.extend_from_slice(end);
        assert_eq!(bytes.len(), len);
        bytes
    }

    /// (name, bytes, the request they must parse to).
    fn valid_rows() -> Vec<(&'static str, Vec<u8>, Request<'static>)> {
        let full_body_head = b"POST /api/register HTTP/1.1\r\nContent-Length: 2048\r\n\r\n";
        let mut full_body = full_body_head.to_vec();
        full_body.extend_from_slice(&FULL_BODY);

        vec![
            (
                "state poll with an ETag",
                b"GET /api/state HTTP/1.1\r\nHost: x\r\nIf-None-Match: \"abc\"\r\n\r\n".to_vec(),
                Request { if_none_match: Some(b"\"abc\""), ..get(b"/api/state", "/api/state", "", 58) },
            ),
            (
                "form post, lower-case header name",
                b"POST /api/lookup HTTP/1.1\r\ncontent-length: 3\r\n\r\na=b".to_vec(),
                Request { method: Method::Post, body: b"a=b", ..get(b"/api/lookup", "/api/lookup", "", 51) },
            ),
            (
                "form post followed by extra bytes",
                b"POST /api/lookup HTTP/1.1\r\ncontent-length: 3\r\n\r\na=bXYZ".to_vec(),
                Request { method: Method::Post, body: b"a=b", ..get(b"/api/lookup", "/api/lookup", "", 51) },
            ),
            (
                "bare LF and a query",
                b"GET /?fbclid=Iw HTTP/1.1\n\n".to_vec(),
                get(b"/?fbclid=Iw", "/", "fbclid=Iw", 26),
            ),
            (
                "HEAD over HTTP/1.0",
                b"HEAD / HTTP/1.0\r\nAccept-Encoding: gzip, br\r\n\r\n".to_vec(),
                Request { method: Method::Head, accept_encoding: Some(b"gzip, br"), ..get(b"/", "/", "", 46) },
            ),
            (
                "all five interesting headers, later duplicates ignored",
                b"POST /api/register?x=1 HTTP/1.1\r\n\
                  Host: example.org\r\n\
                  If-None-Match: W/\"7\"\r\n\
                  Accept-Encoding: br\r\n\
                  Cookie: p101=abc\r\n\
                  X-Forwarded-Proto: https\r\n\
                  Content-Length: 2\r\n\
                  Cookie: p102=def\r\n\
                  If-None-Match: \"8\"\r\n\
                  Accept-Encoding: gzip\r\n\
                  X-Forwarded-Proto: http\r\n\
                  \r\nok"
                    .to_vec(),
                Request {
                    method: Method::Post,
                    if_none_match: Some(b"W/\"7\""),
                    accept_encoding: Some(b"br"),
                    cookie: Some(b"p101=abc"),
                    forwarded_https: true,
                    body: b"ok",
                    ..get(b"/api/register?x=1", "/api/register", "x=1", 248)
                },
            ),
            (
                "header names in upper, lower and mixed case",
                b"GET / HTTP/1.1\r\nIF-NONE-MATCH: \"1\"\r\naccept-encoding: gzip\r\ncOoKiE: a=1\r\nx-forwarded-proto: https\r\n\r\n"
                    .to_vec(),
                Request {
                    if_none_match: Some(b"\"1\""),
                    accept_encoding: Some(b"gzip"),
                    cookie: Some(b"a=1"),
                    forwarded_https: true,
                    ..get(b"/", "/", "", 100)
                },
            ),
            (
                "values trimmed of spaces and tabs; https only when exact",
                b"GET /a?b?c HTTP/1.1\r\nCookie: \t p101=x; y=z \t\r\nX-Forwarded-Proto: HTTPS\r\n\r\n".to_vec(),
                Request { cookie: Some(b"p101=x; y=z"), ..get(b"/a?b?c", "/a", "b?c", 74) },
            ),
            (
                "CF-Connecting-IP: the first value is kept and every line counted",
                b"GET / HTTP/1.1\r\nCF-Connecting-IP: 198.51.100.7\r\ncf-connecting-ip: \t2001:db8::1 \r\n\r\n".to_vec(),
                Request {
                    connecting_ip: Some(b"198.51.100.7"),
                    connecting_ip_count: 2,
                    ..get(b"/", "/", "", 83)
                },
            ),
            (
                "Sec-Fetch-Site: the first value is kept, next to a Content-Length of the same length",
                b"POST /api/lookup HTTP/1.1\r\nsec-fetch-site: cross-site\r\nContent-Length: 1\r\nSec-Fetch-Site: same-origin\r\n\r\nx"
                    .to_vec(),
                Request {
                    method: Method::Post,
                    fetch_site: Some(b"cross-site"),
                    body: b"x",
                    ..get(b"/api/lookup", "/api/lookup", "", 106)
                },
            ),
            (
                "unknown method",
                b"DELETE /api/x HTTP/1.1\r\n\r\n".to_vec(),
                Request { method: Method::Other, ..get(b"/api/x", "/api/x", "", 26) },
            ),
            (
                "body of exactly MAX_BODY bytes",
                full_body,
                Request {
                    method: Method::Post,
                    body: &FULL_BODY,
                    ..get(b"/api/register", "/api/register", "", full_body_head.len() + MAX_BODY)
                },
            ),
            ("head of exactly MAX_HEAD bytes", padded_head(MAX_HEAD), get(b"/", "/", "", MAX_HEAD)),
        ]
    }

    #[test]
    fn parses_valid_requests() {
        for (name, bytes, expected) in valid_rows() {
            assert_eq!(parse(&bytes), Parsed::Complete(expected), "{name}");
        }
    }

    #[test]
    fn every_prefix_of_a_valid_request_is_incomplete() {
        for (name, bytes, expected) in valid_rows() {
            for k in 0..expected.consumed {
                assert_eq!(parse(&bytes[..k]), Parsed::Incomplete, "{name}, first {k} bytes");
            }
        }
    }

    #[test]
    fn bytes_after_the_request_are_ignored() {
        for (name, bytes, expected) in valid_rows() {
            for junk in [1, 10, 5000] {
                let mut longer = bytes.clone();
                longer.resize(bytes.len() + junk, b'J');
                assert_eq!(parse(&longer), Parsed::Complete(expected), "{name}, {junk} junk bytes");
            }
        }
    }

    #[test]
    fn rejects_invalid_requests() {
        let mut long_header = b"GET / HTTP/1.1\r\nX: ".to_vec();
        long_header.resize(long_header.len() + 5000, b'a');
        let mut too_long_body = b"POST / HTTP/1.1\r\nContent-Length: 2049\r\n\r\n".to_vec();
        too_long_body.resize(too_long_body.len() + MAX_BODY + 1, b'x');

        let rows: Vec<(&str, Vec<u8>, u16)> = vec![
            ("no spaces in the request line", b"GARBAGE\r\n\r\n".to_vec(), 400),
            ("TLS handshake", vec![0x16], 400),
            ("5,000-byte header", long_header, 431),
            ("head of MAX_HEAD + 1 bytes", padded_head(MAX_HEAD + 1), 431),
            ("huge Content-Length", b"POST /api/register HTTP/1.1\r\nContent-Length: 999999\r\n\r\n".to_vec(), 413),
            ("body of MAX_BODY + 1 bytes", too_long_body, 413),
            (
                "20-digit Content-Length",
                b"POST / HTTP/1.1\r\nContent-Length: 99999999999999999999\r\n\r\n".to_vec(),
                413,
            ),
            ("Content-Length +5", b"POST / HTTP/1.1\r\nContent-Length: +5\r\n\r\nhello".to_vec(), 400),
            ("Content-Length 5 5", b"POST / HTTP/1.1\r\nContent-Length: 5 5\r\n\r\nhello".to_vec(), 400),
            ("empty Content-Length", b"POST / HTTP/1.1\r\nContent-Length: \r\n\r\n".to_vec(), 400),
            ("Content-Length 1e3", b"POST / HTTP/1.1\r\nContent-Length: 1e3\r\n\r\n".to_vec(), 400),
            (
                "two Content-Length lines",
                b"POST / HTTP/1.1\r\nContent-Length: 1\r\nContent-Length: 1\r\n\r\nx".to_vec(),
                400,
            ),
            ("chunked body", b"POST / HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec(), 501),
            ("HTTP/2.0", b"GET / HTTP/2.0\r\n\r\n".to_vec(), 505),
            ("header without a colon", b"GET / HTTP/1.1\r\nHost\r\n\r\n".to_vec(), 400),
            ("space before the colon", b"GET / HTTP/1.1\r\nHost : x\r\n\r\n".to_vec(), 400),
            ("empty header name", b"GET / HTTP/1.1\r\n: x\r\n\r\n".to_vec(), 400),
            ("folded header line", b"GET / HTTP/1.1\r\nHost: x\r\n continued\r\n\r\n".to_vec(), 400),
            ("lower-case method", b"get / HTTP/1.1\r\n\r\n".to_vec(), 400),
            ("mixed-case method", b"Get / HTTP/1.1\r\n\r\n".to_vec(), 400),
            ("target nope", b"GET nope HTTP/1.1\r\n\r\n".to_vec(), 400),
            ("target *", b"OPTIONS * HTTP/1.1\r\n\r\n".to_vec(), 400),
            ("absolute target", b"GET http://x/ HTTP/1.1\r\n\r\n".to_vec(), 400),
            ("space in the target", b"GET /a b HTTP/1.1\r\n\r\n".to_vec(), 400),
            ("byte 0x80 in the target", b"GET /\x80 HTTP/1.1\r\n\r\n".to_vec(), 400),
            ("missing version", b"GET /\r\n\r\n".to_vec(), 400),
            ("version FTP/1.1", b"GET / FTP/1.1\r\n\r\n".to_vec(), 400),
            ("CR in the middle of a line", b"GET / HTTP/1.1\r\nHost: a\rb\r\n\r\n".to_vec(), 400),
        ];
        for (name, bytes, status) in rows {
            assert_eq!(parse(&bytes), Parsed::Invalid(status), "{name}");
            // The answer is final: more bytes do not change it.
            let mut longer = bytes.clone();
            longer.resize(bytes.len() + 5000, b'\n');
            assert_eq!(parse(&longer), Parsed::Invalid(status), "{name}, with more bytes");
        }
    }

    #[test]
    fn decodes_form_values() {
        assert_eq!(url_decode("Ana+Petrovi%C4%87"), "Ana Petrović");
        assert_eq!(url_decode("100%"), "100%");
        assert_eq!(url_decode("%zz"), "%zz");
    }

    const SEED: u64 = 0x9E37_79B9_7F4A_7C15;

    /// xorshift64: a tiny deterministic generator, so a failure can be reproduced exactly.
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
        fn byte(&mut self) -> u8 {
            self.next() as u8
        }
    }

    fn fail(generator: &str, case: usize, buf: &[u8], why: &str) -> ! {
        panic!(
            "seed {SEED:#x}, generator {generator}, case {case}: {why}\nbuffer: b\"{}\"",
            buf.escape_ascii()
        );
    }

    /// The properties every input must have, whatever it is.
    fn check(rng: &mut Rng, generator: &str, case: usize, buf: &[u8]) {
        let result = match std::panic::catch_unwind(|| parse(buf)) {
            Ok(result) => result,
            Err(_) => fail(generator, case, buf, "parse panicked"),
        };
        match &result {
            Parsed::Complete(r) => {
                if r.consumed > buf.len() || r.consumed > REQUEST_BUFFER {
                    fail(generator, case, buf, "consumed is too large");
                }
                if r.body.len() > MAX_BODY {
                    fail(generator, case, buf, "body is too large");
                }
                if r.target.first() != Some(&b'/') {
                    fail(generator, case, buf, "target does not start with /");
                }
                if parse(&buf[..r.consumed]) != result {
                    fail(generator, case, buf, "the consumed bytes alone parse differently");
                }
            }
            Parsed::Incomplete => {
                if buf.len() >= REQUEST_BUFFER {
                    fail(generator, case, buf, "Incomplete although the buffer is full");
                }
            }
            Parsed::Invalid(_) => {}
        }
        let k = rng.below(buf.len() + 1);
        let early = parse(&buf[..k]);
        if early != Parsed::Incomplete && early != result {
            fail(generator, case, buf, &format!("first {k} bytes gave {early:?}, all gave {result:?}"));
        }
    }

    #[test]
    fn garbage_never_panics() {
        let mut rng = Rng(SEED);

        // (a) Random bytes.
        for case in 0..20_000 {
            let len = rng.below(8_193);
            let buf: Vec<u8> = (0..len).map(|_| rng.byte()).collect();
            check(&mut rng, "random bytes", case, &buf);
        }

        // (b) Valid requests with a few random edits.
        let rows = valid_rows();
        for case in 0..100_000 {
            let mut buf = rows[rng.below(rows.len())].1.clone();
            for _ in 0..1 + rng.below(8) {
                match rng.below(4) {
                    0 if !buf.is_empty() => {
                        let i = rng.below(buf.len());
                        buf[i] = rng.byte();
                    }
                    1 => {
                        let i = rng.below(buf.len() + 1);
                        let b = rng.byte();
                        buf.insert(i, b);
                    }
                    2 if !buf.is_empty() => {
                        let i = rng.below(buf.len());
                        buf.remove(i);
                    }
                    3 => {
                        let len = rng.below(buf.len() + 1);
                        buf.truncate(len);
                    }
                    _ => {}
                }
            }
            check(&mut rng, "mutations", case, &buf);
        }

        // (c) Pieces of HTTP glued together at random.
        let many_a = [b'a'; 300];
        let pieces: [&[u8]; 30] = [
            b"GET", b"POST", b"HEAD", b" ", b"/", b"?", b"\r\n", b"\n", b"\r", b":", b"HTTP/1.1",
            b"HTTP/9.9", b"Content-Length", b"0", b"7", b"99999999999999999999", b"Transfer-Encoding",
            b"chunked", b"Cookie", b"p101=", b";", b"If-None-Match", b"\"", b"W/", b",", b"*", b"\x00",
            b"\xFF", &many_a, b"CF-Connecting-IP",
        ];
        for case in 0..100_000 {
            let mut buf = Vec::new();
            for _ in 0..1 + rng.below(40) {
                buf.extend_from_slice(pieces[rng.below(pieces.len())]);
            }
            check(&mut rng, "dictionary", case, &buf);
        }
    }
}
