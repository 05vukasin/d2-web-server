//! Prepared responses: a response built once as finished bytes and sent to every visitor as is.
//!
//! Three small functions (`begin`, `header`, `end`) are the only place in the server that knows
//! what an HTTP response looks like. `Wire` is one finished response, status line, headers and body
//! in one shared byte string. `Entry` holds every variant the server can send for one address
//! (plain, gzip, brotli, the 304 "nothing changed"), and `Entry::pick` chooses among them by the two
//! request headers that matter: `If-None-Match` and `Accept-Encoding`.
//!
//! A response that does not change between two state changes does not need to be assembled again
//! for each visitor: it is built once, and answering is copying a pointer.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

// ---------------------------------------------------------------------------------------------
// 1. The response writer
// ---------------------------------------------------------------------------------------------

// The style of every head the server sends, in two switches. Both shortenings are allowed by
// RFC 9112, and each saves bytes on every answer, the most frequent one ("nothing new") included.
// Each can be undone by changing its one line, and every response of the server follows, the
// fixed error answers of `src/errors.rs` too, because they are built by these same functions.
//
// 1. The reason phrase. RFC 9112 section 4: `status-line = HTTP-version SP status-code SP
//    [ reason-phrase ]`; the phrase is optional, a client must ignore it, and HTTP/2 has none.
//    The space after the code stays: the grammar requires it. `true` puts `OK`,
//    and the others back.
const REASON_PHRASE: bool = false;
// 2. What separates a header's name from its value. RFC 9112 section 5: `field-name ":" OWS
//    field-value`, and OWS (optional white space) may be empty. `b": "` puts the space back.
const COLON: &[u8] = b":";

/// Clears `out`, then writes the status line and `Connection: close`.
///
/// `Connection: close` is required: RFC 9112 section 9.6 says a server that does not keep the
/// connection open MUST send it.
pub fn begin(out: &mut Vec<u8>, status: u16) {
    out.clear();
    out.extend_from_slice(b"HTTP/1.1 ");
    push_decimal(out, status as usize);
    out.push(b' ');
    if REASON_PHRASE {
        out.extend_from_slice(reason(status).as_bytes());
    }
    out.extend_from_slice(b"\r\n");
    header(out, "Connection", "close");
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
    out.extend_from_slice(COLON);
    out.extend_from_slice(value.as_bytes());
    out.extend_from_slice(b"\r\n");
}

/// Writes Content-Length (when the status may have a body), the empty line and the body.
/// Returns the length of the head: everything before the body.
pub fn end(out: &mut Vec<u8>, status: u16, body: &[u8]) -> usize {
    // RFC 9110 section 8.6: 1xx and 204 responses never carry Content-Length, and a 304 must not
    // announce a length that differs from the full response's, so we leave it out entirely.
    if status >= 200 && status != 204 && status != 304 {
        out.extend_from_slice(b"Content-Length");
        out.extend_from_slice(COLON);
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

/// The reason phrase after the status code, sent only while `REASON_PHRASE` is `true` (it is
/// not). Clients ignore it; it is kept so that the switch above is all it takes to send it again.
fn reason(code: u16) -> &'static str {
    match code {
        200 => "OK",
        201 => "Created",
        204 => "No Content",
        304 => "Not Modified",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        429 => "Too Many Requests",
        413 => "Payload Too Large",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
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
    // Nothing answers HEAD yet (#98 adds it); until then only the tests call this.
    #[allow(dead_code)]
    pub fn head_len(&self) -> usize {
        self.head_len
    }

    /// For a caller that must keep the bytes alive across a partial write: the event loop.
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

    // No brotli variant is published (browsers offer it only over HTTPS, #69); only the tests
    // call this.
    #[allow(dead_code)]
    pub fn with_brotli(mut self, wire: Wire) -> Entry {
        self.brotli = Some(wire);
        self
    }

    /// The HTTP rules in one place. Both arguments are raw header values.
    ///
    /// 1. If there is a validator and `If-None-Match` matches it: the 304.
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

// ---------------------------------------------------------------------------------------------
// 5. Set, Published, Reader: all prepared responses of one state, shared by every thread
// ---------------------------------------------------------------------------------------------

/// All prepared responses that belong to one state of the application. Immutable once published:
/// a change of state builds a whole new `Set` and publishes it, it never edits this one.
pub struct Set {
    /// The version of the state these responses were built from: the journal's sequence number
    /// (`Journal::seq`). `prepare` in the store sets it; a new set starts at 0. The answers to
    /// "anything new since N?" are published under `/s/<N>`, so serving needs no other copy.
    // Only the tests read it.
    #[allow(dead_code)]
    pub version: u64,
    /// True when these responses carry the final state (`model::final_at` has passed): every
    /// `/s` answer has the FINAL flag and may be cached for a day. Set by `prepare`; the store
    /// reads it to know whether the final set is already published.
    pub is_final: bool,
    /// Sorted by target, so `find` is a binary search.
    routes: Vec<(Vec<u8>, Entry)>,
}

impl Set {
    pub fn new() -> Set {
        Set { version: 0, is_final: false, routes: Vec::new() }
    }

    /// `target` is the exact request target, e.g. "/api/state". Adding the same target twice
    /// replaces it.
    pub fn add(&mut self, target: &str, entry: Entry) {
        match self.position(target.as_bytes()) {
            Ok(i) => self.routes[i].1 = entry,
            Err(i) => self.routes.insert(i, (target.as_bytes().to_vec(), entry)),
        }
    }

    /// Looks for the whole target first, then for the part before `?`. Binary search, no
    /// allocation.
    pub fn find(&self, target: &[u8]) -> Option<&Entry> {
        if let Ok(i) = self.position(target) {
            return Some(&self.routes[i].1);
        }
        let question = target.iter().position(|&b| b == b'?')?;
        let i = self.position(&target[..question]).ok()?;
        Some(&self.routes[i].1)
    }

    /// `Ok(index)` of `target`, or `Err(index)` where it would have to be inserted.
    fn position(&self, target: &[u8]) -> Result<usize, usize> {
        self.routes.binary_search_by(|(t, _)| t.as_slice().cmp(target))
    }
}

/// The current set, shared by all threads.
///
/// `current` holds the set itself; `generation` counts the publishes. A reader compares the
/// generation with the one it saw last, and only when they differ does it take the mutex.
/// Readers therefore write nothing to this shared memory on an ordinary request.
pub struct Published {
    generation: AtomicU64,
    current: Mutex<Arc<Set>>,
}

impl Published {
    pub fn new(set: Set) -> Published {
        Published { generation: AtomicU64::new(0), current: Mutex::new(Arc::new(set)) }
    }

    /// True when a thread panicked while holding the lock of the current set (see
    /// `App::poisoned`).
    pub fn poisoned(&self) -> bool {
        self.current.is_poisoned()
    }

    /// Replaces the whole set at once. Call it while holding the lock that serialises state
    /// changes, so that two changes can never publish in the wrong order.
    pub fn publish(&self, set: Set) {
        // The allocation happens before the lock, so the critical section is a pointer swap.
        let set = Arc::new(set);
        // The critical section below copies a pointer and adds 1 to a counter; it cannot panic,
        // so the mutex is never poisoned and `unwrap` cannot fail.
        let mut current = self.current.lock().unwrap();
        let old = std::mem::replace(&mut *current, set);
        // Still under the lock: a reader that sees the new generation and then takes the lock
        // is sure to find the new set.
        self.generation.fetch_add(1, Ordering::SeqCst);
        drop(current);
        // The old set is freed here, outside the lock, if no reader still holds it.
        drop(old);
    }
}

/// One per event loop (and one per helper job): its own pointer to the set it last saw.
///
/// A loop that serves nothing keeps its old set alive until its next request. So at most
/// (loops + helpers + 1) sets exist at once; one set is about 40 KB today (the page 35 KB, the state up
/// to 2.8 KB; the page is shared between sets, so most sets are much smaller).
pub struct Reader {
    seen: u64,
    set: Arc<Set>,
}

impl Reader {
    pub fn new(published: &Published) -> Reader {
        // The lock is held while both are read, so `seen` belongs to `set`. Pointer copy only:
        // cannot panic, the mutex is never poisoned.
        let current = published.current.lock().unwrap();
        Reader { seen: published.generation.load(Ordering::SeqCst), set: Arc::clone(&current) }
    }

    /// The current set. One atomic read when nothing changed.
    pub fn current(&mut self, published: &Published) -> &Set {
        if published.generation.load(Ordering::SeqCst) != self.seen {
            // Pointer copy only: cannot panic, the mutex is never poisoned.
            let current = published.current.lock().unwrap();
            let old = std::mem::replace(&mut self.set, Arc::clone(&current));
            // Read again under the lock: a publish between the load above and the lock would
            // otherwise leave `seen` one behind, which costs only an extra lock next time, but
            // this way `seen` always names exactly the set we hold.
            self.seen = published.generation.load(Ordering::SeqCst);
            drop(current);
            drop(old);
        }
        &self.set
    }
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
        let expected: &[u8] = b"HTTP/1.1 304 \r\nConnection:close\r\nETag:\"0123456789abcdef\"\r\n\r\n";
        assert_eq!(o, expected);
        assert_eq!(expected.len(), 60);
        assert_eq!(head, 60);

        // `begin` clears what was there before.
        begin(&mut o, 200);
        header(&mut o, "Content-Type", "text/plain");
        header(&mut o, "Cache-Control", "no-cache");
        let head = end(&mut o, 200, b"hello");
        let expected_head: &[u8] =
            b"HTTP/1.1 200 \r\nConnection:close\r\nContent-Type:text/plain\r\nCache-Control:no-cache\r\nContent-Length:5\r\n\r\n";
        let mut expected = expected_head.to_vec();
        expected.extend_from_slice(b"hello");
        assert_eq!(o, expected);
        assert_eq!(head, expected_head.len());

        begin(&mut o, 204);
        let head = end(&mut o, 204, b"");
        assert_eq!(o, b"HTTP/1.1 204 \r\nConnection:close\r\n\r\n".to_vec());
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
        assert!(w.bytes()[..w.head_len()].ends_with(b"Content-Length:5\r\n\r\n"));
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

    fn text_entry(body: &str) -> Entry {
        Entry::new(Wire::build(200, &[("Content-Type", "text/plain")], body.as_bytes()))
    }

    fn body_of(entry: Option<&Entry>) -> Option<Vec<u8>> {
        entry.map(|e| {
            let w = e.pick(None, None);
            w.bytes()[w.head_len()..].to_vec()
        })
    }

    #[test]
    fn set_finds_whole_target_then_path() {
        let mut set = Set::new();
        set.add("/api/state", text_entry("state"));
        set.add("/", text_entry("page"));
        set.add("/a?b=1", text_entry("exact"));
        set.add("/b.js", text_entry("b"));
        assert_eq!(body_of(set.find(b"/")), Some(b"page".to_vec()));
        assert_eq!(body_of(set.find(b"/api/state")), Some(b"state".to_vec()));
        assert_eq!(body_of(set.find(b"/api/state?t=123")), Some(b"state".to_vec()));
        assert_eq!(body_of(set.find(b"/?x")), Some(b"page".to_vec()));
        // The whole target wins over the part before `?`.
        assert_eq!(body_of(set.find(b"/a?b=1")), Some(b"exact".to_vec()));
        assert_eq!(body_of(set.find(b"/a?b=2")), None);
        assert_eq!(body_of(set.find(b"/api")), None);
        assert_eq!(body_of(set.find(b"/api/state/")), None);
        assert_eq!(body_of(set.find(b"")), None);
        assert_eq!(body_of(Set::new().find(b"/")), None);
    }

    #[test]
    fn set_add_replaces_a_target() {
        let mut set = Set::new();
        set.add("/x", text_entry("one"));
        set.add("/y", text_entry("y"));
        set.add("/x", text_entry("two"));
        assert_eq!(set.routes.len(), 2);
        assert_eq!(body_of(set.find(b"/x")), Some(b"two".to_vec()));
        assert_eq!(body_of(set.find(b"/y")), Some(b"y".to_vec()));
    }

    fn one(body: &str) -> Set {
        let mut set = Set::new();
        set.add("/", text_entry(body));
        set
    }

    #[test]
    fn reader_returns_the_same_set_until_a_publish() {
        let published = Published::new(one("first"));
        let mut reader = Reader::new(&published);
        let a: *const Set = reader.current(&published);
        let b: *const Set = reader.current(&published);
        assert_eq!(a, b);
        assert_eq!(body_of(reader.current(&published).find(b"/")), Some(b"first".to_vec()));

        published.publish(one("second"));
        let c: *const Set = reader.current(&published);
        assert_ne!(a, c);
        assert_eq!(body_of(reader.current(&published).find(b"/")), Some(b"second".to_vec()));
        let d: *const Set = reader.current(&published);
        assert_eq!(c, d);
    }

    #[test]
    fn a_panic_under_the_lock_is_detected() {
        let published = Published::new(one("0"));
        assert!(!published.poisoned());
        std::thread::scope(|scope| {
            let _ = scope.spawn(|| {
                let _current = published.current.lock().unwrap();
                panic!("a test panics while holding the lock of the current set");
            }).join();
        });
        assert!(published.poisoned());
    }

    #[test]
    fn publish_is_seen_by_a_reader_on_another_thread() {
        let published = Arc::new(Published::new(one("0")));
        let (to_reader, from_main) = std::sync::mpsc::channel::<u32>();
        let (to_main, from_reader) = std::sync::mpsc::channel::<Vec<u8>>();
        let shared = Arc::clone(&published);
        let reader_thread = std::thread::spawn(move || {
            let mut reader = Reader::new(&shared);
            // Each message means "the main thread has published this number": the reader must
            // see exactly that set on its very next request.
            for _ in from_main {
                let body = body_of(reader.current(&shared).find(b"/")).unwrap();
                to_main.send(body).unwrap();
            }
        });
        for n in 1..=50u32 {
            published.publish(one(&n.to_string()));
            to_reader.send(n).unwrap();
            assert_eq!(from_reader.recv().unwrap(), n.to_string().into_bytes());
        }
        drop(to_reader);
        reader_thread.join().unwrap();
    }
}
